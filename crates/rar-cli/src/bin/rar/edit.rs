//! Archive editing: delete, rename, move and parameter changes.

use crate::args::FilesArgs;
use crate::args::archive_version;
use crate::args::resolve_dict_switch;
use crate::args::{ChangeArgs, DeleteArgs, RenameArgs};
use crate::error::CliError;
use crate::error::CliResult;
use crate::name_policy::arg_to_name;
use crate::parse;
use crate::runtime::CliContext;
use crate::time;
use rar_cli::info;
/// Open a [`rar_rs::ArchiveEditor`] for the CLI, honoring the password switch.
/// Errors keep their library category, so a wrong password or a locked
/// archive reaches the caller as exit 11 / 4 instead of a generic fatal 2.
pub(crate) fn open_editor(
    path: impl AsRef<std::path::Path>,
    password: Option<&str>,
    ctx: &CliContext,
) -> CliResult<rar_rs::ArchiveEditor> {
    open_editor_or(path, password, crate::error::EXIT_FATAL, ctx)
}

/// Like [`open_editor`], but a missing archive exits with `missing_code`
/// instead of the generic 2: WinRAR answers `d` with 6 ("Program aborted")
/// and `ch`/`cw`/`c`/`rn` with 10.
pub(crate) fn open_editor_or(
    path: impl AsRef<std::path::Path>,
    password: Option<&str>,
    missing_code: i32,
    ctx: &CliContext,
) -> CliResult<rar_rs::ArchiveEditor> {
    open_editor_with(path, password, missing_code, BadArchivePolicy::Fail, ctx)
        .map(|editor| editor.expect("Fail policy never returns None"))
}

/// Like [`open_editor_or`], but a non-RAR input maps to exit 13 (`Bad archive`)
/// as `d` does.
pub(crate) fn open_editor_bad_archive(
    path: impl AsRef<std::path::Path>,
    password: Option<&str>,
    missing_code: i32,
    ctx: &CliContext,
) -> CliResult<rar_rs::ArchiveEditor> {
    open_editor_with(
        path,
        password,
        missing_code,
        BadArchivePolicy::BadArchive,
        ctx,
    )
    .map(|editor| editor.expect("BadArchive policy never returns None"))
}

/// Like [`open_editor_or`], but a non-RAR archive reports `ERROR: Bad archive`
/// and yields `None` (command exit 0) for the edit commands that treat it as
/// a no-op.
pub(crate) fn open_editor_or_optional(
    path: impl AsRef<std::path::Path>,
    password: Option<&str>,
    missing_code: i32,
    ctx: &CliContext,
) -> CliResult<Option<rar_rs::ArchiveEditor>> {
    open_editor_with(path, password, missing_code, BadArchivePolicy::NoOp, ctx)
}

enum BadArchivePolicy {
    Fail,
    BadArchive,
    NoOp,
}

fn open_editor_with(
    path: impl AsRef<std::path::Path>,
    password: Option<&str>,
    missing_code: i32,
    bad_archive: BadArchivePolicy,
    ctx: &CliContext,
) -> CliResult<Option<rar_rs::ArchiveEditor>> {
    let path = path.as_ref();
    match try_open_editor(path, password, ctx) {
        Ok(editor) => Ok(Some(editor)),
        Err(error) if error.is_not_rar_archive() => match bad_archive {
            BadArchivePolicy::Fail => Err(map_open_error(error, missing_code)),
            BadArchivePolicy::BadArchive => Err(CliError::bad_archive(path)),
            BadArchivePolicy::NoOp => {
                report_bad_archive_noop(path)?;
                Ok(None)
            }
        },
        Err(error) if report_missing_open(path, &error) => Err(CliError::silent(missing_code)),
        Err(error) => Err(map_open_error(error, missing_code)),
    }
}

/// Report WinRAR's missing-archive open error and tell the caller whether it
/// was a NotFound. Official tools print `Cannot open <path>` even under
/// `-idq`; only `-inul` suppresses it.
fn report_missing_open(path: &std::path::Path, error: &rar_rs::RarError) -> bool {
    let Some(io) = error
        .io_error()
        .filter(|io| io.kind() == std::io::ErrorKind::NotFound)
    else {
        return false;
    };
    crate::archive_ops::report_cannot_open(path, Some(io));
    true
}

/// Report WinRAR's bad-archive line for the no-op edit commands and return
/// success (exit 0), matching `ch`/`rn`/`k`/`rr`/`c` on a non-RAR file.
pub(crate) fn report_bad_archive_noop(path: &std::path::Path) -> CliResult<()> {
    if !crate::output::silent() {
        eprintln!("ERROR: Bad archive {}", path.display());
    }
    Ok(())
}

/// Map a raw open failure onto the CLI's exit codes: a missing archive exits
/// with `missing_code` (6 for `d`, 10 for `ch`/`cw`/`c`/`rn`), and a set with
/// a missing part is refused as "cannot modify volume" because the rebuild
/// paths need every part.
fn map_open_error(error: rar_rs::RarError, missing_code: i32) -> CliError {
    if error
        .io_error()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return CliError::silent(missing_code);
    }
    // A set with a missing part cannot be edited: the whole set is repacked,
    // so the gap is not damage to work around. `d` answers 6 (Program
    // aborted) and `ch`/`cw`/`c`/`rn` 10, matching official 6.23/7.30.
    if error.missing_volume_member().is_some() {
        return crate::archive_ops::cannot_modify_volume();
    }
    CliError::from(error).context("open")
}

/// Open an editor without the CLI's error mapping: `ch -rr` needs the raw
/// error to tell a set with a missing part (which the volume surgery can still
/// handle) from a real open failure.
fn try_open_editor(
    path: &std::path::Path,
    password: Option<&str>,
    ctx: &CliContext,
) -> Result<rar_rs::ArchiveEditor, rar_rs::RarError> {
    let mut options = rar_rs::OpenOptions::new();
    if let Some(pw) = password.filter(|pw| !pw.is_empty()) {
        options = options.password(pw);
    }
    if let Some(token) = ctx.cancel() {
        options = options.with_cancel(token.clone());
    }
    rar_rs::ArchiveEditor::open_with(path, options)
}

/// Member names already present in an existing archive, for `-o-` skips.
pub(crate) fn existing_member_names(
    ctx: &mut CliContext,
    archive_path: &std::path::Path,
    password: Option<&str>,
) -> CliResult<std::collections::HashSet<String>> {
    let opened = ctx.open(
        archive_path,
        password,
        crate::archive_ops::OpenPurpose::Read,
    )?;
    Ok(opened
        .reader
        .entries()
        .map(|entry| entry.name().to_string())
        .collect())
}

/// Insert an inline recovery record into one volume, choosing the family and
/// password-aware entry point in one place.
fn insert_volume_recovery_record(
    archive_path: impl AsRef<std::path::Path>,
    percent: u8,
    password: Option<&str>,
    rar5: bool,
) -> rar_rs::RarResult<()> {
    if !rar5 {
        return rar_rs::wire::insert_legacy_volume_recovery_record(archive_path, percent);
    }
    match password {
        Some(password) => rar_rs::wire::insert_volume_recovery_record_with_password(
            archive_path,
            percent,
            password,
        ),
        None => rar_rs::wire::insert_volume_recovery_record(archive_path, percent),
    }
}

/// Read the `-z` comment input: a bare `-z` reads stdin, `-z<file>` reads the
/// named file (the same rule `rar c` follows). The bytes stay unencoded; the
/// caller runs WinRAR's charset conversion.
fn read_comment_switch(misc: &parse::MiscSwitches) -> CliResult<Vec<u8>> {
    use std::io::Read;
    let file = misc.comment_file.as_deref().unwrap_or_default();
    let mut comment = Vec::new();
    if file.is_empty() {
        std::io::stdin()
            .read_to_end(&mut comment)
            .map_err(|e| format!("stdin: {e}"))?;
    } else {
        comment = crate::comment::read_comment_file(file)?;
    }
    Ok(comment)
}

/// Resolve delete names onto an [`rar_rs::EditPlan`] by exact stored name.
/// Used by the internal replacement paths, which already know the exact
/// members to drop: every name deletes the first matching member that is not
/// already selected, and a missing name fails the whole plan.
pub(crate) fn editor_delete_plan(
    editor: &rar_rs::ArchiveEditor,
    names: &[&str],
) -> Result<rar_rs::EditPlan, rar_rs::RarError> {
    let mut plan = rar_rs::EditPlan::new();
    let mut chosen: Vec<rar_rs::EntryId> = Vec::new();
    for name in names {
        let id = editor
            .entries_named(name)
            .map(|entry| entry.id())
            .find(|id| !chosen.contains(id))
            .ok_or_else(|| rar_rs::RarError::member_not_found((*name).to_string()))?;
        chosen.push(id);
        plan = plan.delete(id);
    }
    Ok(plan)
}

/// Answer to WinRAR's `ch -amr` overwrite question.
enum OverwriteAnswer {
    Yes,
    No,
    /// Closed stdin: official tools print `Program aborted` and exit 12.
    Abort,
}

/// Ask WinRAR's `ch -amr` overwrite question. The question itself is only
/// shown on a console; a redirected stdin still consumes one answer line, and
/// EOF aborts like the official tools.
fn confirm_archive_overwrite(name: &str) -> CliResult<OverwriteAnswer> {
    if crate::output::interactive() {
        crate::conout::println_stdout(format_args!("\nOverwrite {name} ?"));
        crate::conout::println_stdout(format_args!("[Y]es, [N]o, [A]ll, n[E]ver, [Q]uit "));
    }
    let mut answer = String::new();
    let read = std::io::stdin().read_line(&mut answer);
    if read.is_err() {
        return Ok(OverwriteAnswer::No);
    }
    if answer.is_empty() {
        return Ok(OverwriteAnswer::Abort);
    }
    let answer = answer.trim().to_ascii_lowercase();
    Ok(if matches!(answer.as_str(), "y" | "yes" | "a" | "all") {
        OverwriteAnswer::Yes
    } else {
        OverwriteAnswer::No
    })
}

/// Resolve the `d` command's names the way WinRAR does: every name is a
/// *member selector*, so a `*`/`?` mask matches across the whole tree, a
/// plain name deletes the member together with everything under it, and `\`
/// works as a separator. Names that match nothing are skipped — WinRAR only
/// fails, with "No files to delete", when no name matched at all.
pub(crate) fn editor_delete_selector_plan(
    editor: &rar_rs::ArchiveEditor,
    names: &[&str],
) -> Result<rar_rs::EditPlan, rar_rs::RarError> {
    let mut plan = rar_rs::EditPlan::new();
    let mut chosen: Vec<rar_rs::EntryId> = Vec::new();
    let mut missing: Vec<&str> = Vec::new();
    for name in names {
        let mut matched = false;
        for entry in editor.entries() {
            let id = entry.id();
            if chosen.contains(&id) || !crate::selector::name_matches(entry.name(), name) {
                continue;
            }
            matched = true;
            chosen.push(id);
            plan = plan.delete(id);
        }
        if !matched {
            missing.push(name);
        }
    }
    if chosen.is_empty() && !names.is_empty() {
        return Err(rar_rs::RarError::member_not_found(missing.join(", ")));
    }
    Ok(plan)
}

/// Refresh (or drop) the `-ams` main-header metadata record on an archive
/// that was just appended to. WinRAR rewrites the main header on every
/// append: without `-am` the original-name record disappears, with `-ams` it
/// is refreshed to the archive's current name and time.
///
/// The rewrite goes through the editor (a self-rename gives it a non-empty
/// plan), so the transaction path applies the strip/refresh rule. Volume
/// sets are skipped here: their append carries the flag into the staged
/// rewrite, which stamps every part with its own record.
pub(crate) fn refresh_archive_metadata(
    path: &str,
    password: Option<&str>,
    keep: bool,
    ctx: &CliContext,
) -> CliResult<()> {
    if rar_rs::discover_volumes(std::path::Path::new(path)).len() > 1 {
        return Ok(());
    }
    let mut editor = open_editor(path, password, ctx)?;
    let had = editor
        .archive_origin()
        .map_err(|e| CliError::from(e).context("archive metadata"))?
        .is_some();
    if !keep && !had {
        return Ok(());
    }
    let Some((id, name)) = editor
        .entries()
        .next()
        .map(|entry| (entry.id(), entry.name().to_string()))
    else {
        return Ok(());
    };
    let mut plan = rar_rs::EditPlan::new().rename(id, name);
    if keep || editor.is_rar50_plus() {
        plan = plan.set_archive_origin(keep);
    }
    editor
        .apply(plan)
        .map_err(|e| CliError::from(e).context("archive metadata"))?;
    Ok(())
}

/// Resolve rename pairs onto an [`rar_rs::EditPlan`]. A pair whose old name
/// matches nothing is skipped — WinRAR's `rn` treats the list as a filter, not
/// as an assertion, so `rn arc.rar gone.txt new.txt` succeeds and leaves the
/// archive alone. Names are compared with both separators folded, so the
/// `dir\file.txt` spelling our own `lb` prints can be pasted straight back.
/// Renaming a directory renames the directory member and every descendant
/// under it (the rewrite core expands that).
pub(crate) fn editor_rename_plan(
    editor: &rar_rs::ArchiveEditor,
    pairs: &[(&str, &str)],
) -> Result<(rar_rs::EditPlan, Vec<(String, String)>), rar_rs::RarError> {
    let mut plan = rar_rs::EditPlan::new();
    let mut chosen: Vec<rar_rs::EntryId> = Vec::new();
    let mut matched = Vec::new();
    for (old, new) in pairs {
        let old_norm = normalized_name(old);
        let Some(id) = editor
            .entries()
            .find(|entry| {
                normalized_name(entry.name()) == old_norm && !chosen.contains(&entry.id())
            })
            .map(|entry| entry.id())
        else {
            continue;
        };
        chosen.push(id);
        matched.push(((*old).to_string(), (*new).to_string()));
        plan = plan.rename(id, (*new).to_string());
    }
    Ok((plan, matched))
}

/// Fold `\` to `/` and drop trailing separators: the spelling WinRAR accepts
/// on the old side of a rename pair.
fn normalized_name(name: &str) -> String {
    let name = name.trim_end_matches(['/', '\\']);
    if name.contains('\\') {
        name.replace('\\', "/")
    } else {
        name.to_string()
    }
}

/// Resolve chained rename pairs onto an [`rar_rs::EditPlan`] mirroring the
/// legacy name-based `rename` resolution exactly: each old name targets the
/// first member whose stored name — or already-planned rename in this call —
/// equals it, so version chains (`a.txt -> a.txt;1 -> a.txt;2`) and repeated
/// old names resolve like the legacy sequential rewrite while staying
/// index-addressed.
pub(crate) fn editor_chained_rename_plan(
    editor: &rar_rs::ArchiveEditor,
    pairs: &[(&str, &str)],
) -> Result<rar_rs::EditPlan, rar_rs::RarError> {
    let mut plan = rar_rs::EditPlan::new();
    let mut planned: std::collections::HashMap<rar_rs::EntryId, String> =
        std::collections::HashMap::new();
    for (old, new) in pairs {
        let old_norm = normalized_name(old);
        let Some(id) = editor
            .entries()
            .find(|entry| {
                normalized_name(
                    planned
                        .get(&entry.id())
                        .map(String::as_str)
                        .unwrap_or_else(|| entry.name()),
                ) == old_norm
            })
            .map(|entry| entry.id())
        else {
            continue;
        };
        planned.insert(id, (*new).to_string());
        plan = plan.rename(id, (*new).to_string());
    }
    Ok(plan)
}

/// Non-RAR5 members keep versions in the name (`name;N`); RAR5 marks them
/// with a VERSION extra record.
pub(crate) enum VersionEdits {
    /// RAR5: one plan carrying every version marking and cap drop.
    Rar5(rar_rs::EditPlan),
    /// RAR 1.5–4.x: rename old versions to `name;N`, then drop the overflow.
    Legacy {
        renames: Vec<(String, String)>,
        drops: Vec<String>,
    },
}

/// Build the WinRAR `-ver[n]` edits for the existing members named by
/// `names`: every version of each member shifts up by one (the current
/// member becomes version 1), and a `-verN` cap drops the overflow. The
/// archive family decides whether the version lives in the header (RAR5) or
/// in the name (RAR 1.5–4.x).
pub(crate) fn version_edits(
    editor: &rar_rs::ArchiveEditor,
    names: &[String],
    spec: &str,
) -> Result<VersionEdits, String> {
    let max_versions = if spec.is_empty() {
        None
    } else {
        spec.parse::<u32>().ok().filter(|count| *count > 0)
    };
    let legacy = editor.entries().next().is_some_and(|entry| {
        let version = entry.version();
        version.is_rar13_to40()
    });
    let mut plan = rar_rs::EditPlan::new();
    let mut renames: Vec<(String, String)> = Vec::new();
    let mut drops: Vec<String> = Vec::new();
    for name in names {
        let mut members: Vec<(u64, rar_rs::EntryId, String)> = Vec::new();
        for entry in editor.entries() {
            let member = entry.name();
            let version = if member == name {
                Some(entry.file_version().unwrap_or(0))
            } else if legacy {
                member
                    .strip_prefix(&format!("{name};"))
                    .and_then(|suffix| suffix.parse::<u64>().ok())
            } else {
                None
            };
            if let Some(version) = version {
                members.push((version, entry.id(), member.to_string()));
            }
        }
        // Stored members age from `;1` up; the unversioned member is the
        // newest of the old chain (it is the one being replaced). WinRAR
        // renumbers the surviving chain on every update, so the slot that
        // holds the oldest data always carries `;1` (measured with 7.30:
        // four updates under `-ver2` keep `;1`/`;2` and drop the oldest,
        // where adding one to each member's number would rotate them).
        members.sort_by_key(|(version, _, _)| if *version == 0 { u64::MAX } else { *version });
        let total = members.len();
        let dropped = max_versions.map_or(0, |limit| total.saturating_sub(limit as usize));
        for (position, (_, id, member)) in members.iter().enumerate() {
            if position < dropped {
                if legacy {
                    drops.push(member.clone());
                } else {
                    plan = plan.delete(*id);
                }
                continue;
            }
            let new_version = u64::try_from(position - dropped + 1)
                .map_err(|_| format!("version number overflow for {member}"))?;
            if legacy {
                renames.push((member.clone(), format!("{name};{new_version}")));
            } else {
                plan = plan.set_file_version(*id, new_version);
            }
        }
    }
    if legacy {
        Ok(VersionEdits::Legacy { renames, drops })
    } else {
        Ok(VersionEdits::Rar5(plan))
    }
}

/// Apply [`version_edits`] to the staged archive in order (the RAR5 header
/// rewrite, then the legacy name-based drop).
pub(crate) fn apply_version_edits(
    editor: &mut rar_rs::ArchiveEditor,
    edits: VersionEdits,
) -> CliResult<()> {
    match edits {
        VersionEdits::Rar5(plan) => {
            if !plan.is_empty() {
                editor
                    .apply(plan)
                    .map_err(|error| CliError::from(error).context("mark staged versions"))?;
            }
        }
        VersionEdits::Legacy { renames, drops } => {
            if !renames.is_empty() {
                let pairs: Vec<(&str, &str)> = renames
                    .iter()
                    .map(|(old, new)| (old.as_str(), new.as_str()))
                    .collect();
                let plan = editor_chained_rename_plan(editor, &pairs)
                    .map_err(|error| CliError::from(error).context("rename staged members"))?;
                editor
                    .apply(plan)
                    .map_err(|error| CliError::from(error).context("rename staged members"))?;
            }
            if !drops.is_empty() {
                let names: Vec<&str> = drops.iter().map(String::as_str).collect();
                let plan = editor_delete_plan(editor, &names)
                    .map_err(|error| CliError::from(error).context("delete staged versions"))?;
                editor
                    .apply(plan)
                    .map_err(|error| CliError::from(error).context("delete staged versions"))?;
            }
        }
    }
    Ok(())
}

/// Delete members from an archive without rebuilding it (mirrors `rar d`).
/// Report that the archive the edit read was cut, and turn a successful edit
/// into exit 1 like official does (`d`/`rn` still rewrite the file).
fn warn_if_truncated(
    family: Option<rar_rs::detect::ArchiveFamily>,
    ctx: &mut CliContext,
) -> CliResult<()> {
    let Some(family) = family else {
        return Ok(());
    };
    crate::archive_ops::report_truncated_notice(family, &mut ctx.diagnostics);
    Err(crate::error::CliError::silent(crate::error::EXIT_WARNING))
}

pub(crate) fn cmd_delete(
    args: &DeleteArgs,
    misc: &parse::MiscSwitches,
    ctx: &mut CliContext,
) -> CliResult<()> {
    let archive_path = crate::archive_ops::resolve_archive_path(&args.archive);
    let archive_path = &archive_path;
    let logs = crate::log::specs_from(misc)?;
    let expanded = crate::listfile::expand(&args.names, misc.list_files.as_deref())?;
    let names: Vec<&str> = expanded.iter().map(|s| s.as_str()).collect();
    let mut editor = open_editor_bad_archive(
        archive_path,
        args.password.password.as_deref(),
        crate::error::EXIT_OPEN,
        ctx,
    )?;
    // No member list means "every member": the official `d` deletes all of
    // them and removes the archive once it is empty (measured on 6.23).
    let plan = if names.is_empty() {
        let mut plan = rar_rs::EditPlan::new();
        for entry in editor.entries() {
            plan = plan.delete(entry.id());
        }
        plan
    } else {
        editor_delete_selector_plan(&editor, &names)
            .map_err(|e| crate::error::CliError::from(e).context("delete"))?
    };
    // A truncated archive is rewritten into a valid one, but official still
    // warns that the input was cut and exits 1.
    let truncated = editor.truncated_family();
    let deleted = editor
        .apply(plan)
        .map_err(|e| crate::error::CliError::from(e).context("delete"))?
        .deleted();
    info!("Deleted {deleted} file(s) from {archive_path}");
    if !logs.is_empty() {
        crate::log::write_logs(&logs, &[std::path::PathBuf::from(archive_path)], &expanded)?;
    }
    warn_if_truncated(truncated, ctx)?;
    Ok(())
}

/// Rename archived members (like `rar rn`): pairs of old/new names.
pub(crate) fn cmd_rename(args: &RenameArgs, ctx: &mut CliContext) -> CliResult<()> {
    let archive_path = crate::archive_ops::resolve_archive_path(&args.archive);
    let archive_path = &archive_path;
    let pairs: Vec<(&str, &str)> = args
        .pairs
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| (c[0].as_str(), c[1].as_str()))
        .collect();
    // A `-hp` archive needs its password: the rename rewrites the encrypted
    // FILE_HEAD. WinRAR still opens the archive when no complete pair was
    // given (missing archive -> exit 10), then simply does no processing.
    let Some(mut editor) = open_editor_or_optional(
        archive_path,
        args.password.password.as_deref(),
        crate::error::EXIT_NO_FILES,
        ctx,
    )?
    else {
        return Ok(());
    };
    if pairs.is_empty() {
        return Ok(());
    }
    info!("Processing archive {archive_path}");
    let (plan, matched) = editor_rename_plan(&editor, &pairs)
        .map_err(|e| crate::error::CliError::from(e).context("rename"))?;
    for (old, new) in &matched {
        info!("Renaming {old} to {new}");
    }
    // WinRAR treats a pair list that matches nothing as a no-op, not a
    // failure: `rar rn arc.rar gone.txt new.txt` prints Done and exits 0.
    if !plan.is_empty() {
        let truncated = editor.truncated_family();
        editor
            .apply(plan)
            .map_err(|e| crate::error::CliError::from(e).context("rename"))?;
        warn_if_truncated(truncated, ctx)?;
    }
    info!("Done");
    Ok(())
}

/// Move files into the archive (like `rar m`): add them through the typed
/// writer, then erase the sources after a successful commit. `files_only`
/// (`rar mf`) skips directory entries and removes only files.
pub(crate) fn cmd_move(
    args: &FilesArgs,
    misc: &parse::MiscSwitches,
    files_only: bool,
    ctx: &mut CliContext,
) -> CliResult<()> {
    // `m`/`mf` delete the sources of exactly what they archived. Silently
    // ignoring an include/exclude mask or @listfile would archive (and then
    // delete) files the caller asked to leave alone, so reject them instead.
    if !misc.include_masks.is_empty()
        || !misc.exclude_masks.is_empty()
        || !misc.include_list_files.is_empty()
        || !misc.exclude_list_files.is_empty()
    {
        return Err(CliError::with_code(
            "m/mf does not support -n/-x include/exclude masks; expand the file list first",
            crate::error::EXIT_BAD_COMMAND,
        ));
    }
    if crate::listfile::enabled(misc.list_files.as_deref())
        && args.files.iter().any(|file| file.starts_with('@'))
    {
        return Err(CliError::with_code(
            "m/mf does not support @listfiles; pass the files directly",
            crate::error::EXIT_BAD_COMMAND,
        ));
    }
    let resolved_archive = crate::archive_ops::resolve_archive_path(&args.archive);
    let archive_path = &resolved_archive;
    let password = &args.password.password;
    // `m`/`mf` with no file arguments imply `*.*` in the current directory.
    let source_specs = if args.files.is_empty() {
        let archive_name = std::path::Path::new(archive_path)
            .file_name()
            .map(std::ffi::OsStr::to_os_string);
        let mut names: Vec<String> = std::fs::read_dir(".")
            .map(|entries| {
                entries
                    .flatten()
                    .filter_map(|entry| {
                        let name = entry.file_name();
                        let text = name.to_str()?.to_string();
                        (entry.path().is_file() && Some(name) != archive_name).then_some(text)
                    })
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    } else {
        args.files.clone()
    };
    let mut present: Vec<String> = Vec::with_capacity(source_specs.len());
    let mut missing: Vec<String> = Vec::new();
    for file in &source_specs {
        if std::path::Path::new(file).exists() {
            present.push(file.clone());
        } else {
            if !crate::output::silent() {
                eprintln!("Cannot open {file}");
            }
            missing.push(file.clone());
        }
    }
    if present.is_empty() {
        return Err(CliError::silent(crate::error::EXIT_NO_FILES));
    }
    // `-o-` skips sources whose names are already in the existing archive,
    // leaving those sources on disk (WinRAR exits 10 when none remain).
    let active;
    let files = if std::path::Path::new(archive_path).exists()
        && args.overwrite.as_deref() == Some("never")
    {
        let archived =
            existing_member_names(ctx, std::path::Path::new(archive_path), password.as_deref())?;
        active = present
            .iter()
            .filter(|file| !archived.contains(&arg_to_name(file)))
            .cloned()
            .collect::<Vec<_>>();
        if active.is_empty() {
            return Err(CliError::silent(crate::error::EXIT_NO_FILES));
        }
        &active
    } else {
        &present
    };
    let (dict_size_log, dict_size_bytes) = match args.dict_size.as_deref() {
        Some(s) => resolve_dict_switch(s, args.archive_format.as_deref())?,
        None => (None, None),
    };
    let (version, v70_dict_bytes) = archive_version(
        args.archive_format.as_deref(),
        dict_size_log,
        dict_size_bytes,
    )?;
    let rar4_dict_bits =
        crate::args::rar4_dict_bits(args.archive_format.as_deref(), args.dict_size.as_deref())?;
    let dictionary = if version.is_rar15_to40() {
        None
    } else {
        v70_dict_bytes
            .or(dict_size_bytes)
            .or_else(|| dict_size_log.map(|log| (128u64 * 1024) << log))
            .map(|bytes| {
                rar_rs::DictionarySize::try_from(bytes)
                    .map_err(|error| CliError::from(error).context("dictionary"))
            })
            .transpose()?
    };
    // `-s` enables solid compression when the move has to create the
    // archive; appending to an existing archive keeps its own mode.
    let solid_mode = match (
        misc.solid_reset.as_str(),
        crate::args::solid_enabled(args.solid, args.no_solid, false, &misc.solid_reset),
    ) {
        (_, false) => rar_rs::SolidMode::Disabled,
        ("volume", _) => rar_rs::SolidMode::PerVolume,
        ("extension", _) => rar_rs::SolidMode::PerExtension,
        _ => rar_rs::SolidMode::Continuous,
    };
    let mut writer = if std::path::Path::new(archive_path).exists() {
        let mut append_opts = rar_rs::AppendOptions::new();
        if let Some(pw) = password {
            append_opts = append_opts.password(pw.clone());
        }
        if let Some(size) = dictionary {
            append_opts = append_opts.dictionary_size(size);
        }
        ctx.append_writer(archive_path, append_opts)
            .map_err(|error| {
                if error.is_not_rar_archive() {
                    CliError::bad_archive(std::path::Path::new(archive_path))
                } else {
                    CliError::from(error).context("open")
                }
            })?
    } else {
        let ts = time::parse_ts_specs(&args.ts_specs)?;
        let mut writer_opts = rar_rs::WriterOptions::new()
            .compression(version)
            .solid_mode(solid_mode)
            // `a` defaults quick-open to automatic and reserves the main
            // header's locator; `m` creates the same archive shape.
            .quick_open_automatic(true)
            .save_ctime(ts.save_ctime)
            .save_atime(ts.save_atime)
            .save_mtime(ts.save_mtime)
            .save_owner(misc.owner)
            .save_streams(misc.save_streams)
            .ignore_attributes(misc.ignore_attr)
            .save_archive_origin(misc.saves_archive_metadata())
            .filters(match args.mc_params.as_deref() {
                Some(spec) => crate::args::parse_mc_params(spec),
                None => Default::default(),
            })
            .time_precision(if ts.precision_seconds {
                rar_rs::TimePrecision::Seconds
            } else {
                rar_rs::TimePrecision::Nanoseconds
            });
        if let Some(pw) = password {
            writer_opts = writer_opts.password(pw.clone());
        }
        if let Some(size) = dictionary {
            writer_opts = writer_opts.dictionary_size(size);
        }
        if let Some(bits) = rar4_dict_bits {
            writer_opts = writer_opts.rar4_dictionary_bits(bits);
        }
        // WinRAR sizes the main header's locator offset fields from the input
        // total (the packed size only shrinks it; see `create.rs`). The same
        // rule applies when `m` has to create the archive.
        let input_total: u64 = files
            .iter()
            .map(|file| source_size(std::path::Path::new(file)))
            .sum();
        if version.is_rar50_plus() {
            writer_opts = writer_opts.estimated_size(input_total.max(1));
        }
        ctx.create_writer(archive_path, writer_opts)?
    };
    let options = rar_rs::EntryWriteOptions::new().compression_level(
        rar_rs::CompressionLevel::try_from(args.level)
            .map_err(|e| CliError::from(e).context("level"))?,
    );
    // Both `m` and `mf` archive the full tree (directory entries included);
    // they differ only in what is removed from disk afterwards.
    let mut moved = 0usize;
    for file in files {
        let name = arg_to_name(file);
        writer
            .add_path_as_with(file, &name, options)
            .map_err(|e| CliError::from(e).context(format!("add {file}")))?;
        moved += 1;
    }
    writer
        .finish()
        .map_err(|e| CliError::from(e).context("close"))?;
    for file in files {
        let path = std::path::Path::new(file);
        // `symlink_metadata`, not `is_dir()`: the latter follows the link, so a
        // symbolic link to a directory would turn `m`/`mf` into a recursive
        // delete, and `remove_dir_all` on a link path is an error that the
        // swallowed result turned into "nothing was removed". A link is
        // removed as the link itself, which is what was archived.
        let is_dir = std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
        if is_dir {
            if files_only {
                remove_files_leaving_dirs(path);
            } else {
                let _ = std::fs::remove_dir_all(path);
            }
        } else {
            let _ = std::fs::remove_file(path);
        }
    }
    info!("Moved {moved} file(s) to {archive_path}");
    if !missing.is_empty() {
        return Err(CliError::silent(crate::error::EXIT_NO_FILES));
    }
    Ok(())
}

/// Total size of `path` — the file's length, or the recursive sum of its
/// descendants for a directory. Feeds the locator-width estimate when `m`
/// creates the archive (WinRAR bases that width on the input total).
fn source_size(path: &std::path::Path) -> u64 {
    // `symlink_metadata` keeps a symbolic link (and, crucially, a link loop)
    // out of the recursion: following links here would recurse until the stack
    // dies, and the number is only a width estimate anyway.
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => meta.len(),
        Ok(meta) if meta.is_dir() => std::fs::read_dir(path)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| source_size(&entry.path()))
                    .sum()
            })
            .unwrap_or(0),
        _ => 0,
    }
}

/// Remove every file under `dir` (recursively) but leave the directory tree
/// itself in place — `rar mf` archives the tree like `m` but only moves the
/// files.
fn remove_files_leaving_dirs(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // `DirEntry::file_type` reports the link's own type, so a symbolic link
        // to a directory is unlinked here instead of being walked into: `mf`
        // only ever removes files that were archived from inside `dir`.
        let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if is_dir {
            remove_files_leaving_dirs(&path);
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Open `ch`'s archive and handle the incomplete-volume and bad-archive
/// paths. Returns `None` when the command already finished (gap-volume
/// surgery, bad-archive no-op, or missing directory mask).
fn open_change_editor(
    args: &ChangeArgs,
    misc: &parse::MiscSwitches,
    archive_path: &std::path::Path,
    recovery_only: bool,
    comment_only: bool,
    ctx: &CliContext,
) -> CliResult<Option<rar_rs::ArchiveEditor>> {
    match try_open_editor(archive_path, args.password.password.as_deref(), ctx) {
        Ok(editor) => Ok(Some(editor)),
        Err(error) if comment_only && error.missing_volume_member().is_some() => {
            info!("Processing archive {}", args.archive);
            let comment = crate::charset::comment_input(read_comment_switch(misc)?);
            match args.password.password.as_deref() {
                Some(password) => {
                    rar_rs::set_volume_comment_with_password(archive_path, &comment, password)
                }
                None => rar_rs::set_volume_comment(archive_path, &comment),
            }
            .map_err(|error| match error {
                rar_rs::RarError::Unsupported(_) => crate::archive_ops::cannot_modify_volume(),
                other => CliError::from(other).context("ch"),
            })?;
            info!("Done");
            Ok(None)
        }
        Err(error) if recovery_only && error.missing_volume_member().is_some() => {
            info!("Processing archive {}", args.archive);
            let percent = args.recovery_percent.unwrap_or(0);
            // Zero means "remove the record"; the in-place single-volume
            // surgery only inserts, so let the rebuild path handle removal.
            if percent == 0 {
                return Err(crate::archive_ops::cannot_modify_volume());
            }
            let inserted = insert_volume_recovery_record(
                archive_path,
                percent,
                args.password.password.as_deref(),
                crate::archive_ops::volume_is_rar5(archive_path),
            );
            match inserted {
                Ok(()) => info!("Done"),
                Err(_) => return Err(crate::archive_ops::cannot_modify_volume()),
            };
            Ok(None)
        }
        Err(error) if error.is_not_rar_archive() => {
            report_bad_archive_noop(archive_path)?;
            Ok(None)
        }
        Err(error) if report_missing_open(archive_path, &error) => {
            Err(CliError::silent(crate::error::EXIT_NO_FILES))
        }
        Err(error) => Err(map_open_error(error, crate::error::EXIT_NO_FILES)),
    }
}

/// Change archive parameters (like `rar ch`): member name case conversion
/// with `-cl` / `-cu`.
pub(crate) fn cmd_change(
    args: &ChangeArgs,
    misc: &parse::MiscSwitches,
    assume_yes: bool,
    ctx: &mut CliContext,
) -> CliResult<()> {
    use std::io::Read;
    use std::time::{Duration, UNIX_EPOCH};

    let resolved_archive = crate::archive_ops::resolve_archive_path(&args.archive);
    if std::path::Path::new(&args.archive).is_dir()
        && !std::path::Path::new(&resolved_archive).exists()
    {
        // A directory argument whose inferred `<dir>.rar` is absent is treated
        // as an archive mask that matched nothing: banner, `Done`, exit 0.
        info!("Done");
        return Ok(());
    }
    let archive_path = std::path::Path::new(&resolved_archive);
    let original_mtime = std::fs::metadata(archive_path)
        .and_then(|meta| meta.modified())
        .ok();
    // `ch -rr` only ever rewrites the volume it is given: the record is
    // spliced in front of that volume's end block and the set's other volumes
    // stay byte-identical. A missing part therefore does not block it, and
    // `Rar.exe` rewrites the opened volume even when the set is incomplete.
    let recovery_only = !args.lowercase
        && !args.uppercase
        && misc.comment_file.is_none()
        && args.recovery_percent.is_some()
        && args.recovery_sectors.is_none()
        && !misc.restores_archive_metadata();
    // `ch -z` rewrites the comment the same way: the `CMT` block lives in one
    // volume, so a set with a missing part is still editable (official 6.23/
    // 7.30 rewrite the given volume and exit 0). Combining it with `-rr` falls
    // through to the whole-set rebuild, which owns the record rebuild.
    let comment_only = !args.lowercase
        && !args.uppercase
        && misc.comment_file.is_some()
        && args.recovery_percent.is_none()
        && args.recovery_sectors.is_none()
        && !misc.restores_archive_metadata();
    let Some(mut editor) =
        open_change_editor(args, misc, archive_path, recovery_only, comment_only, ctx)?
    else {
        return Ok(());
    };
    info!("Processing archive {}", args.archive);
    if editor
        .is_locked()
        .map_err(|e| CliError::from(e).context("ch"))?
    {
        return Err(CliError::from(rar_rs::RarError::ArchiveLocked).context("ch"));
    }
    if misc.restores_archive_metadata() {
        // `-amr` restores the saved name/time and ignores every other
        // archive modification switch (Rar.txt, `-am[s,r]`).
        let saved = editor
            .archive_origin()
            .map_err(|e| CliError::from(e).context("ch"))?;
        drop(editor);
        let Some(metadata) = saved else {
            return Ok(());
        };
        let saved_name = metadata.name;
        let time = metadata.time;
        let target = archive_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."))
            .join(&saved_name);
        let mut final_path = archive_path.to_path_buf();
        // Renaming one part of a set would break it; official tools only
        // restore the time there.
        let volume_set = rar_rs::discover_volumes(archive_path).len() > 1;
        if !volume_set
            && target != *archive_path
            && final_path.file_name() != Some(std::ffi::OsStr::new(&saved_name))
        {
            if target.exists() {
                // `-o+`/`-o-` answer the question up front; otherwise one
                // stdin line decides, and EOF aborts (official exit 12).
                match args.overwrite.as_deref() {
                    Some("never") => return Ok(()),
                    _ if assume_yes => {}
                    Some("always") => {}
                    _ => match confirm_archive_overwrite(&saved_name)? {
                        OverwriteAnswer::Yes => {}
                        OverwriteAnswer::No => return Ok(()),
                        OverwriteAnswer::Abort => {
                            info!("Program aborted");
                            return Err(CliError::silent(crate::error::EXIT_PASSWORD_REQUIRED));
                        }
                    },
                }
            }
            std::fs::rename(archive_path, &target)
                .map_err(|e| format!("rename {archive}: {e}", archive = args.archive))?;
            info!(
                "{old} is renamed to {new}",
                old = args.archive,
                new = saved_name
            );
            final_path = target;
        }
        crate::time::set_file_mtime(&final_path, time)
            .map_err(|e| format!("set archive time: {e}"))?;
        crate::attrs::set_created_time(&final_path, time)
            .map_err(|e| format!("set archive creation time: {e}"))?;
        return Ok(());
    }
    let rar5 = editor.is_rar50_plus();
    // `-tl` uses the newest member time. RAR 1.5–4.x stores DOS local civil
    // time, which the catalog keeps as civil seconds; RAR5 already stores a
    // Unix timestamp.
    let newest = editor
        .entries()
        .map(|entry| {
            let secs = if rar5 {
                u64::from(entry.raw_mtime())
            } else {
                u64::from(rar_rs::internal::time::local_civil_to_epoch(
                    entry.raw_mtime(),
                ))
            };
            UNIX_EPOCH
                + Duration::from_secs(secs)
                + Duration::from_nanos(u64::from(entry.raw_mtime_ns().unwrap_or(0)))
        })
        .max();

    let kind = match (args.lowercase, args.uppercase) {
        (true, false) => Some(crate::name_policy::CaseKind::Lower),
        (false, true) => Some(crate::name_policy::CaseKind::Upper),
        _ => None,
    };
    // WinRAR's `ch -rr` rewrites only the volume it was opened on: the main
    // header gains the recovery flag and an RR offset, the body shifts, and
    // the record lands between the data and the end block. Other volumes of a
    // set are untouched. When no other parameter changes, do that surgery
    // instead of rebuilding the archive.
    if kind.is_none()
        && misc.comment_file.is_none()
        && let Some(percent) = args.recovery_percent
        && percent > 0
        && args.recovery_sectors.is_none()
    {
        // Header-encrypted archives (and anything the surgery cannot parse
        // yet) fall through to the rebuild path, which re-encrypts headers.
        let inserted = insert_volume_recovery_record(
            archive_path,
            percent,
            args.password.password.as_deref(),
            rar5,
        );
        if inserted.is_ok() {
            drop(editor);
            info!("Done");
            return Ok(());
        }
    }
    let mut plan = rar_rs::EditPlan::new();
    if let Some(kind) = kind {
        for name in editor
            .entries()
            .map(|entry| entry.name().to_string())
            .collect::<Vec<_>>()
        {
            let converted = match kind {
                crate::name_policy::CaseKind::Lower => name.to_lowercase(),
                crate::name_policy::CaseKind::Upper => name.to_uppercase(),
            };
            if converted != name {
                let id = editor
                    .unique_entry(&name)
                    .map_err(|e| CliError::from(e).context("ch"))?;
                plan = plan.rename(id, converted);
            }
        }
    }
    // `-z[file]`: a bare `-z` reads the comment from stdin, like `rar c`.
    if let Some(file) = misc.comment_file.as_deref() {
        let mut comment = Vec::new();
        if file.is_empty() {
            std::io::stdin()
                .read_to_end(&mut comment)
                .map_err(|e| format!("stdin: {e}"))?;
        } else {
            comment = crate::comment::read_comment_file(file)?;
        }
        plan = plan.set_comment(crate::charset::comment_input(comment));
    }
    if let Some(percent) = args.recovery_percent {
        plan = plan.set_recovery(percent);
    }
    if let Some(sectors) = args.recovery_sectors {
        // Like `rr`: a bare `-rr<N>` is a parity-sector count for legacy
        // RAR4 records, while a percent-sized RAR5 record reads the same
        // number as that percent. Zero removes the record; official RAR5
        // also accepts strengths above 100 up to the byte stored in the RR
        // service record.
        plan = if rar5 {
            let percent = u8::try_from(sectors)
                .map_err(|_| format!("invalid recovery percent: -rr{sectors}"))?;
            plan.set_recovery(percent)
        } else if sectors == 0 {
            // Zero removes the legacy record; the sector-count edit op itself
            // requires a positive count.
            plan.set_recovery(0)
        } else {
            plan.set_recovery_sectors(sectors)
        };
    }
    let mut metadata_only = false;
    if plan.is_empty() && misc.saves_archive_metadata() {
        metadata_only = true;
        // `ch -ams` with no other switch still rewrites the archive so the
        // metadata record is refreshed; a self-rename gives the editor a
        // non-empty plan without changing a member name.
        if let Some((id, name)) = editor
            .entries()
            .next()
            .map(|entry| (entry.id(), entry.name().to_string()))
        {
            plan = plan.rename(id, name);
        }
    }
    let save_origin = misc.saves_archive_metadata();
    if save_origin || !plan.is_empty() {
        // RAR4 has no origin record: asking to write it is refused explicitly
        // instead of silently ignored, while a no-op `ch` without `-ams` still
        // copies bytes and preserves whatever is there.
        if rar5 || save_origin {
            plan = plan.set_archive_origin(save_origin);
        }
    }
    let report = if plan.is_empty() {
        // WinRAR's `ch` without modification switches copies the archive
        // data; the editor's rewrite path rejects an empty plan, so copy the
        // bytes (and let the timestamp handling below apply).
        drop(editor);
        crate::temp::replace_with_copy(archive_path, archive_path, "ch")
            .map_err(|e| format!("copy {archive}: {e}", archive = args.archive))?;
        rar_rs::EditReport::default()
    } else {
        editor
            .apply(plan)
            .map_err(|e| CliError::from(e).context("ch"))?
    };

    // A plain `ch` still rewrites the archive (WinRAR copies the data), so
    // the file time moves to now unless `-tk`/`-tl` says otherwise.
    if args.set_latest_time {
        if let Some(time) = newest {
            crate::time::set_file_mtime(archive_path, time)
                .map_err(|e| format!("set archive time: {e}"))?;
        }
    } else if let Some(spec) = args.keep_time.as_deref() {
        let time = if spec.is_empty() {
            original_mtime
        } else {
            Some(crate::time::parse_tk_date(spec)?)
        };
        if let Some(time) = time {
            crate::time::set_file_mtime(archive_path, time)
                .map_err(|e| format!("set archive time: {e}"))?;
        }
    } else {
        // A plain `ch` (or one with only `-cl`/`-cu`) rewrites the archive,
        // so WinRAR leaves it with the current time; copying preserved the
        // source stamp, so set it explicitly.
        crate::time::set_file_mtime(archive_path, std::time::SystemTime::now())
            .map_err(|e| format!("set archive time: {e}"))?;
    }
    if report.renamed() > 0 && !metadata_only {
        info!(
            "Converted {renamed} name(s) in {archive}",
            renamed = report.renamed(),
            archive = args.archive
        );
    }
    Ok(())
}
