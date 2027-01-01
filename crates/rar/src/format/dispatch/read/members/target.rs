//! Destination resolution and pre-write member handling.
//!
//! Shared by the serial and parallel replay paths so `-e`, `-o-`, `-or`,
//! overwrite prompts, directories, and redirect members behave identically.

use std::fs;
use std::path::{Path, PathBuf};

use crate::engine::EntryMetadata;
use crate::error::{RarError, RarResult};
use crate::format::dispatch::read::dest;
use crate::fs::safe_path::sanitize_archive_path_corrected;
use crate::options::ExtractPlan;

use super::report::MemberOutcome;

/// Destination resolution outcome for one member; the serial and parallel
/// extraction paths share it so `-e`, `-o-` and `-or` behave identically.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Destination {
    /// Extract the member to this path. `corrected` records that a Windows
    /// reserved device name was rewritten (WinRAR warns about that case);
    /// `create_corrected` records that the literal name was rejected by the
    /// host (invalid characters) and every invalid character became `_` —
    /// official counts that as a create error (exit 9 through the CLI).
    Extract {
        /// Where the member is written.
        path: PathBuf,
        /// Whether a device name was corrected during sanitization.
        corrected: bool,
        /// The literal member name when the host rejected it, else `None`.
        create_corrected: Option<String>,
    },
    /// `-o-`: the destination already exists and must be left untouched.
    Skip(PathBuf),
    /// The destination name is occupied by a directory, so the member cannot
    /// be created (`-o+` / `-y` plain-overwrite mode). Official Rar/UnRAR
    /// print "Cannot create `<name>`" and keep going with the remaining
    /// members, ending the run with the create-error code (9) — measured
    /// against 7.30.
    CreateRefused(PathBuf),
}

/// Whether an outcome for `entry` belongs in an [`ExtractionReport`](crate::ExtractionReport):
/// directories (their creation is silent) and `-ol-`-skipped links do not.
fn reports_outcome(entry: &EntryMetadata, plan: &ExtractPlan) -> bool {
    !is_directory_entry(entry) && !(plan.skip_links && entry.is_redirect())
}

/// Whether the member is a real directory, not a redirect that merely carries
/// WinRAR's DIRECTORY flag. WinRAR sets that flag on a junction (a directory
/// reparse point), but the member is still materialized as a link, so it must
/// never take the directory path — not in destination resolution (flat mode
/// folds directories into the destination root) and not in extraction.
fn is_directory_entry(entry: &EntryMetadata) -> bool {
    entry.is_dir() && !entry.is_redirect()
}

/// Create a directory member's destination, replacing a non-directory in the
/// way.
///
/// WinRAR replaces a file with a directory member once the overwrite policy
/// allowed the write (the mirror of the file-over-empty-directory case in
/// [`super::install_member_file`]). `create_dir_all` alone fails with `EEXIST`/
/// `ERROR_ALREADY_EXISTS` and would abort the run, so a plain file at the
/// destination is removed first.
fn materialize_directory(dest_path: &Path) -> RarResult<()> {
    match fs::symlink_metadata(dest_path) {
        // A junction or symlink standing in for the directory is replaced the
        // way WinRAR does it: the link goes, a real directory takes its
        // place, and nothing is written through it.
        Ok(_) if dest::is_directory_link(dest_path) => dest::remove_directory_link(dest_path)
            .map_err(|error| RarError::create(dest_path, error.to_string()))?,
        // Removing the file in the way is part of creating the directory, so
        // its failure is a create error (exit 9), the way official reports
        // `Cannot create <name>: Access denied` for a read-only file and for a
        // locked one. Raw I/O would end the run as a fatal error (2).
        Ok(meta) if !meta.is_dir() => fs::remove_file(dest_path)
            .map_err(|error| RarError::create(dest_path, error.to_string()))?,
        _ => {}
    }
    fs::create_dir_all(dest_path)
        .map_err(|error| RarError::create(dest_path, error.to_string()))?;
    Ok(())
}

/// Normalize a `-ap<prefix>` value into a slash-separated prefix without
/// trailing separators, so it can be compared against stored member names.
pub(crate) fn strip_prefix_shape(prefix: &str) -> String {
    prefix.replace('\\', "/").trim_matches('/').to_string()
}

/// The characters Windows file-name components reject outright (the create
/// fails with `ERROR_INVALID_NAME` even through `\\?\` paths): quote, the
/// two wildcards, and the angle/pipe trio. The colon is handled by the
/// safe-path policy's own rule.
#[cfg(windows)]
const HOST_INVALID_NAME_CHARS: &[char] = &['*', '?', '"', '<', '>', '|'];

/// The member name with every host-invalid character replaced by `_`
/// (official 7.30's correction: `*.txt` → `_.txt`, `f?.rar` → `f_.rar`),
/// or `None` when the name is acceptable as-is. Unix hosts accept every
/// one of these characters, so this is a no-op there.
#[cfg(not(windows))]
fn correct_host_invalid_name(name: &str) -> Option<String> {
    let _ = name;
    None
}

#[cfg(windows)]
fn correct_host_invalid_name(name: &str) -> Option<String> {
    if !name.contains(HOST_INVALID_NAME_CHARS) {
        return None;
    }
    Some(
        name.chars()
            .map(|c| {
                if HOST_INVALID_NAME_CHARS.contains(&c) {
                    '_'
                } else {
                    c
                }
            })
            .collect(),
    )
}

/// Resolve the destination path for one member, applying the shared
/// extraction policies: flat extraction (`-e`), `-o-` (skip existing)
/// and `-or` (auto rename).
///
/// Flat extraction (`rar e` / `unrar e`) lands members in the
/// destination directory under their basename. The safe-path policy
/// always applies — the full member name is sanitized (which rejects
/// `..`/absolute/drive names) before its basename is used, so
/// traversal-shaped names cannot escape the destination. A directory
/// in flat mode resolves to the destination directory itself.
///
/// `Skip` means the destination exists and `skip_existing` is set, so
/// the caller must leave it untouched. Both the serial ([`extract_entry`](super::extract_entry))
/// and parallel (phase 3) paths call this, so they stay identical.
///
pub(crate) fn resolve_dest_path_with(
    entry: &EntryMetadata,
    dest_dir: &Path,
    options: &ExtractPlan,
) -> RarResult<Destination> {
    // `-ver` without a number extracts every version and keeps the version in
    // the file name (`name;N`), like WinRAR.
    let mut member_name = entry.header.name.clone();
    if options.file_version_suffix
        && let Some(version) = entry.file_version()
        && version > 0
    {
        member_name = format!("{member_name};{version}");
    }
    // `-ap<prefix>`: the prefix is removed from member names when extracting
    // (measured against 7.30: `x -apsrc` stores `src\f1.txt` as `f1.txt`; a
    // member that does not carry the prefix keeps its full name, and one
    // named exactly the prefix contributes nothing — the destination root is
    // already there). Directory members collapse the same way, so an
    // archive's `src` entry creates no `src` directory in the destination.
    if let Some(prefix) = options
        .strip_path_prefix
        .as_deref()
        .map(strip_prefix_shape)
        .filter(|prefix| !prefix.is_empty())
    {
        if member_name == prefix {
            return Ok(Destination::Skip(dest_dir.to_path_buf()));
        }
        let with_slash = format!("{prefix}/");
        if let Some(rest) = member_name.strip_prefix(&with_slash) {
            member_name = rest.to_string();
        }
    }
    // Members whose name carries characters the host filesystem rejects
    // (`* ? " < > |` on Windows): official attempts the literal name (fails),
    // prints "Cannot create <name>", corrects every invalid character to `_`
    // and extracts under the corrected name (measured against 7.30). The
    // substitution is a pure name transform applied before everything else,
    // so the corrected name flows through the same safe-path policy, the
    // overwrite modes and the collision handling as any other member. Unix
    // hosts accept these names verbatim. The literal name is threaded to the
    // report ("Cannot create <literal>"); the extraction outcome decides
    // whether the correction is reported at all.
    let mut create_corrected = None;
    if let Some(corrected) = correct_host_invalid_name(&member_name) {
        let literal = std::mem::take(&mut member_name);
        member_name = corrected;
        create_corrected = Some(literal);
    }
    let (dest_path, corrected) = if options.path_layout == crate::options::PathLayout::Flat {
        if is_directory_entry(entry) {
            return Ok(Destination::Extract {
                path: dest_dir.to_path_buf(),
                corrected: false,
                create_corrected: None,
            });
        }
        let (safe_name, corrected) =
            sanitize_archive_path_corrected(&member_name, options.allow_incompatible_names)?;
        let base = safe_name.rsplit('/').next().unwrap_or(&safe_name);
        (dest_dir.join(base), corrected)
    } else {
        crate::format::dispatch::read::dest::safe_dest_path_with_correction(
            dest_dir,
            &member_name,
            options.safe_paths,
            options.allow_incompatible_names,
        )?
    };

    // `-o-` (skip existing): members whose destination already exists
    // are left untouched.
    if options.existing_files == crate::options::ExistingFilePolicy::Skip && dest_path.exists() {
        return Ok(Destination::Skip(dest_path));
    }

    // Interactive overwrite prompt (WinRAR's console mode): ask about each
    // existing file. Directories never prompt (an existing directory is a
    // no-op). Without answering overwrite, the destination is left alone.
    if let crate::options::ExistingFilePolicy::Ask(prompt) = &options.existing_files
        && !is_directory_entry(entry)
        && dest_path.exists()
    {
        match prompt(&dest_path) {
            crate::options::OverwriteChoice::Overwrite
            | crate::options::OverwriteChoice::OverwriteAll => {}
            crate::options::OverwriteChoice::Skip => {
                return Ok(Destination::Skip(dest_path));
            }
            crate::options::OverwriteChoice::Rename => {
                return Ok(Destination::Extract {
                    path: next_free_name(&dest_path),
                    corrected,
                    create_corrected: create_corrected.clone(),
                });
            }
            crate::options::OverwriteChoice::Quit => return Err(RarError::Cancelled),
        }
    }

    // `-f` / `-u` (freshen/update): only replace a destination that is
    // older than the archived member. A missing destination is skipped
    // by freshen and extracted by update.
    let freshen = matches!(
        options.existing_files,
        crate::options::ExistingFilePolicy::Freshen
    );
    let update = matches!(
        options.existing_files,
        crate::options::ExistingFilePolicy::Update
    );
    if !is_directory_entry(entry) && (freshen || update) {
        match fs::metadata(&dest_path) {
            Ok(meta) => {
                let newer = match (
                    crate::format::dispatch::entry_view::file_header_modified_time(&entry.header),
                    meta.modified().ok(),
                ) {
                    (Some(archived), Some(dest_time)) => archived > dest_time,
                    _ => false,
                };
                if !newer {
                    return Ok(Destination::Skip(dest_path));
                }
            }
            Err(_) => {
                if freshen && !update {
                    return Ok(Destination::Skip(dest_path));
                }
            }
        }
    }

    // `-or` (auto rename): when the destination exists, insert `(N)`
    // before the extension (like WinRAR: a.txt -> a(1).txt).
    // Before that: a plain-overwrite run (`-o+` / `-y`) whose destination
    // name is occupied by a *non-empty* directory cannot create the member.
    // Official Rar/UnRAR report it per member ("Cannot create <name>") and
    // keep going with the rest, ending the run with the create-error code
    // (9); aborting there would lose every remaining member to one
    // collision. An *empty* directory keeps the replace-on-install behavior
    // (WinRAR swaps it for the file), which is why the emptiness matters.
    let occupied_by_directory = dest_path.is_dir()
        && std::fs::read_dir(&dest_path)
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(false);
    if !is_directory_entry(entry)
        && !entry.is_redirect()
        && occupied_by_directory
        && options.existing_files == crate::options::ExistingFilePolicy::Overwrite
    {
        return Ok(Destination::CreateRefused(dest_path));
    }
    let mut dest_path = dest_path;
    if options.existing_files == crate::options::ExistingFilePolicy::Rename
        && !is_directory_entry(entry)
    {
        dest_path = next_free_name(&dest_path);
    }
    Ok(Destination::Extract {
        path: dest_path,
        corrected,
        create_corrected,
    })
}

/// The first free sibling of `path` in the `name(N).ext` numbering WinRAR
/// uses for `-or` and the interactive "Rename" answer (`a.txt` ->
/// `a(1).txt`, then `a(2).txt`, ...).
fn next_free_name(path: &Path) -> PathBuf {
    // The stem and extension come from the *original* name: re-deriving them
    // from each renamed candidate would nest the suffix (`a(1)(2).txt`
    // instead of `a(2).txt`).
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (stem, ext) = match file_name.rfind('.') {
        Some(dot) if dot > 0 => (&file_name[..dot], &file_name[dot..]),
        _ => (file_name.as_str(), ""),
    };
    let mut dest = path.to_path_buf();
    let mut n = 1;
    while dest.exists() {
        dest = path.with_file_name(format!("{stem}({n}){ext}"));
        n += 1;
    }
    dest
}

/// The pre-write outcome for one member: either it is fully handled (a
/// directory created, a redirect written, a skipped/refused member) or there
/// is a file destination left to write.
pub(super) enum MemberTarget {
    /// Nothing left to write; the outcome carries its report bucket.
    Done(MemberOutcome),
    /// A regular file destination to materialize, with any name corrections.
    File {
        path: PathBuf,
        corrected: Option<String>,
        create_corrected: Option<String>,
    },
}

/// Resolve one member's destination and handle the cases that carry no file
/// payload: a directory entry, a redirect member, and the skip/refuse
/// policies. Shared by the serial ([`extract_entry`](super::extract_entry)) and parallel replay
/// paths so the directory/redirect/`-ol-` policy cannot drift between them.
pub(super) fn resolve_member_target(
    entry: &EntryMetadata,
    dest_dir: &Path,
    plan: &ExtractPlan,
) -> RarResult<MemberTarget> {
    // One read of the policy: all branches below must agree on whether a
    // member reports its outcome, so the guard is computed once here instead
    // of once per branch, where one could drift.
    let reports = reports_outcome(entry, plan);
    let (dest_path, corrected, create_corrected) =
        match resolve_dest_path_with(entry, dest_dir, plan)? {
            Destination::Extract {
                path,
                corrected,
                create_corrected,
            } => {
                let corrected = (reports && corrected).then(|| entry.name().to_string());
                let create_corrected = if reports { create_corrected } else { None };
                (path, corrected, create_corrected)
            }
            Destination::Skip(path) => {
                let outcome = if reports {
                    MemberOutcome::Skipped(path)
                } else if plan.track_outputs
                    && is_directory_entry(entry)
                    && path.is_dir()
                    && !dest::is_directory_link(&path)
                {
                    // A child written earlier may already have created this
                    // directory. Preserve its identity for complete-set checks
                    // without counting a directory as a written file.
                    MemberOutcome::Directory(path)
                } else {
                    MemberOutcome::Ignored(path)
                };
                return Ok(MemberTarget::Done(outcome));
            }
            Destination::CreateRefused(path) => {
                let outcome = if reports {
                    MemberOutcome::CreateRefused(path)
                } else {
                    MemberOutcome::Ignored(path)
                };
                return Ok(MemberTarget::Done(outcome));
            }
        };

    if is_directory_entry(entry) {
        materialize_directory(&dest_path)?;
        // Flat extraction resolves directories to the destination root
        // itself; the archived mode must not be applied to the caller's
        // directory.
        if dest_path.as_path() != dest_dir {
            crate::format::dispatch::read::dest::apply_member_attributes(
                &entry.header,
                &dest_path,
                plan,
            );
        }
        return Ok(MemberTarget::Done(MemberOutcome::Directory(dest_path)));
    }

    // RAR5 redirect records (symlinks, hardlinks, file copies): the entry
    // carries no data, only the target reference. `-ol-` skips them entirely.
    if let Some(redir) = crate::format::dispatch::entry_view::redirect_of(entry) {
        if plan.skip_links {
            return Ok(MemberTarget::Done(MemberOutcome::Ignored(dest_path)));
        }
        return match crate::format::dispatch::read::dest::extract_redirection(
            dest_dir, &dest_path, &redir, plan,
        )? {
            Some(path) => Ok(MemberTarget::Done(MemberOutcome::Written {
                path,
                receipt: None,
                corrected,
                create_corrected,
            })),
            // Refused link target: skip just this member, like WinRAR.
            None => Ok(MemberTarget::Done(MemberOutcome::Refused(dest_path))),
        };
    }

    if let Some(parent) = dest_path.parent() {
        // The member cannot be created when its parent path is held by a
        // file (or is otherwise unusable); official reports that per member
        // as `Cannot create <name>` and ends with exit 9, not as a fatal
        // I/O error.
        fs::create_dir_all(parent)
            .map_err(|error| RarError::create(&dest_path, error.to_string()))?;
    }
    Ok(MemberTarget::File {
        path: dest_path,
        corrected,
        create_corrected,
    })
}
