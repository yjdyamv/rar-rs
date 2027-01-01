//! Collect and filter inputs for all five write commands before assigning
//! catalog slots. The write plan owns editing, publication and source cleanup.

use crate::args::{CreateArgs, collect_inputs, store_type_matches};
use crate::error::{CliError, CliResult, EXIT_NO_FILES};
use crate::filters::{TimeBound, TimeKind, bound_matches, parse_date_filter, parse_period_filter};
use crate::name_policy::{CaseKind, Collected, NamePolicy};
use crate::parse::MiscSwitches;
use crate::runtime::CliContext;
use crate::transaction::Target;
use crate::write::{Inputs, Policy, Selection, WritePlan};
use rar_cli::info;
use std::collections::HashSet;
use std::path::Path;

pub(crate) fn cmd_create(
    args: &CreateArgs,
    misc: &MiscSwitches,
    ctx: &mut CliContext,
) -> CliResult<()> {
    add_members(args, misc, AddMode::Add, ctx)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AddMode {
    Add,
    Move,
    MoveFiles,
    Update,
    Freshen,
}

impl AddMode {
    pub(crate) fn refresh(self) -> bool {
        matches!(self, Self::Update | Self::Freshen)
    }
}

pub(crate) fn add_members(
    args: &CreateArgs,
    misc: &MiscSwitches,
    mode: AddMode,
    ctx: &mut CliContext,
) -> CliResult<()> {
    let moving = matches!(mode, AddMode::Move | AddMode::MoveFiles);
    if args.sync_archive && (mode != AddMode::Add || args.stdin_name.is_some()) {
        return Err("-as requires a disk file selection with the add command".into());
    }
    if args.stdin_name.is_some() && misc.comment_file.as_deref() == Some("") {
        return Err("-si cannot share stdin with an archive comment".into());
    }
    if let Some(threads) = args.threads {
        rar_rs::set_compression_threads(threads);
        rar_rs::set_extraction_threads(threads);
    }
    if args.wipe {
        return Err("-dw/--wipe is not supported; no source files were deleted".into());
    }
    crate::progress::banner();
    let policy = Policy::parse(args, misc)?;
    let archive = archive_name(args, mode);
    let path = Path::new(&archive);
    // Recover before even expanding a wildcard: parked originals, half a
    // set and the transaction directory must not become input members.
    let (target, reader) = Target::inspect(path, policy.password.as_deref(), ctx)?;
    let existing = reader.is_some();
    if mode == AddMode::Freshen && !existing {
        return Err(crate::update::missing_archive(path));
    }
    let names = name_policy(args);
    // A stream label is a catalog name, never a path to stat or delete.
    let stream = args.stdin_name.as_deref().map(|label| {
        let label = if label.is_empty() { "stdin" } else { label };
        names.stored_name(&label.replace('\\', "/"))
    });
    let collection = if stream.is_some() {
        Default::default()
    } else {
        // An implicit `@...` move input is not permission to read and
        // delete paths listed in that file.
        let files = if args.files.is_empty() {
            vec!["*.*".to_string()]
        } else if moving {
            args.files.clone()
        } else {
            crate::listfile::expand(&args.files, misc.list_files.as_deref())?
        };
        collect_inputs(
            names,
            &files,
            args.level,
            &archive,
            args.store_links || moving,
            misc,
        )?
    };
    crate::log::protect_inputs(ctx, misc, path, &collection.members);
    let mut collected = collection.members;
    filter_members(args, &mut collected)?;
    let mut skipped = HashSet::new();
    let mut refresh = None;
    if let Some(reader) = reader.as_ref() {
        crate::args::exclude_volume_sources(&mut collected, target.inputs())?;
        let never = args.overwrite.as_deref() == Some("never");
        if let Some(name) = stream.as_deref() {
            if !crate::update::select_stream(reader, name, mode, never) {
                info!("WARNING: No files");
                return Err(CliError::silent(EXIT_NO_FILES));
            }
        } else if mode.refresh() {
            let (selected, replacements) = crate::update::select(
                reader,
                collected,
                args,
                mode == AddMode::Freshen,
                misc.skip_links,
            )?;
            collected = selected;
            refresh = Some(replacements);
        } else if never {
            let archived: HashSet<_> = reader
                .entries()
                .map(|entry| entry.metadata().name())
                .collect();
            collected.retain(|item| {
                if archived.contains(item.name.as_str()) {
                    skipped.insert(item.name.clone());
                    false
                } else {
                    true
                }
            });
        }
    }
    let sync_only = args.sync_archive
        && !skipped.is_empty()
        && reader
            .as_ref()
            .is_some_and(|r| r.entries().any(|e| !skipped.contains(e.name())));
    if refresh.is_none()
        && !sync_only
        && collected.is_empty()
        && collection.missing_args.is_empty()
        && args.stdin_name.is_none()
    {
        if skipped.is_empty() {
            info!("No files to add");
        } else {
            info!("Updating archive {archive}");
            info!("\nWARNING: No files");
        }
        return Err(CliError::silent(EXIT_NO_FILES));
    }
    let selection = match refresh {
        Some(items) => Selection::Refresh(items),
        None => Selection::Add {
            mode,
            sync_keep: args.sync_archive.then_some(skipped),
            flattened: collection.flattened_dirs,
        },
    };
    let plan = WritePlan {
        path,
        target,
        reader,
        policy,
        selection,
        inputs: match stream {
            Some(name) => Inputs::Stream(name),
            None => Inputs::Disk(collected),
        },
    };
    let result = plan.execute(ctx);
    if !collection.missing_args.is_empty()
        && (result.is_ok()
            || result
                .as_ref()
                .is_err_and(|e| e.exit_code() == EXIT_NO_FILES))
    {
        // RAR 7.30 records missing plain-path arguments even on partial success.
        if let Some(log) = misc.log_errors.as_deref() {
            let lines = collection
                .missing_args
                .iter()
                .map(|arg| format!("Cannot open {arg}"))
                .collect::<Vec<_>>()
                .join("\n");
            crate::log::append_error(Some(log), &ctx.protected_log_paths, &lines);
        }
    }
    let Some(summary) = result? else {
        return Ok(());
    };
    if existing && mode.refresh() {
        let verb = if mode == AddMode::Freshen {
            "Freshened"
        } else {
            "Updated"
        };
        info!("{verb} {archive} ({} file(s))", summary.files);
    } else if moving {
        info!("Moved {} file(s) to {archive}", summary.files);
    } else if !args.volume_sizes.is_empty() {
        info!(
            "Created {} volume(s) ({} file(s), level {})",
            summary.volumes, summary.files, args.level
        );
    } else if existing {
        info!(
            "Updated {archive} ({} file(s), level {})",
            summary.files, args.level
        );
    } else {
        info!(
            "Created {archive} ({} file(s), level {})",
            summary.files, args.level
        );
    }
    // A partial success still warns and exits 10 (RAR 7.30).
    if !collection.missing_args.is_empty() {
        return Err(CliError::silent(EXIT_NO_FILES));
    }
    Ok(())
}

fn archive_name(args: &CreateArgs, mode: AddMode) -> String {
    let mut name = args.archive.clone();
    if let Some(fmt) = &args.auto_name {
        let (y, mo, d, hour, minute, second) = rar_rs::internal::time::local_civil_now();
        let stamp = crate::time::format_auto_name(fmt, y, mo, d, hour, minute, second);
        if name.contains('*') {
            name = name.replace('*', &stamp);
        } else {
            // A dot in a parent directory is not an extension separator.
            let start = name.rfind(std::path::is_separator).map_or(0, |i| i + 1);
            let pos = name[start..].rfind('.').map_or(name.len(), |i| start + i);
            name.insert_str(pos, &stamp);
        }
    }
    if mode.refresh() {
        return crate::archive_ops::resolve_archive_path(&name);
    }
    if mode == AddMode::Add && Path::new(&name).extension().is_none() {
        name.push_str(".rar");
    }
    name
}

fn name_policy(args: &CreateArgs) -> NamePolicy {
    NamePolicy {
        path_prefix: args.path_prefix.clone(),
        exclude_prefix: args.exclude_prefix.clone(),
        basename_only: args.basename_only,
        strip_base: args.strip_base,
        full_paths: args.full_paths,
        full_paths_drive: args.full_paths_drive,
        no_recurse: args.no_recurse,
        // `-r0` recurses exactly like `-r` for `a` (RAR 7.30).
        recurse: args.recurse || args.recurse_zero,
        case: match (args.lowercase, args.uppercase) {
            (true, false) => Some(CaseKind::Lower),
            (false, true) => Some(CaseKind::Upper),
            _ => None,
        },
        ..Default::default()
    }
}

fn filter_members(args: &CreateArgs, collected: &mut Vec<Collected>) -> CliResult<()> {
    if !args.store_types.is_empty() {
        let masks: Vec<_> = args
            .store_types
            .iter()
            .flat_map(|l| l.split(';'))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        for item in collected.iter_mut() {
            if !item.is_dir && masks.iter().any(|m| store_type_matches(m, &item.name)) {
                item.level = 0;
            }
        }
    }
    if args.size_less.is_some() || args.size_more.is_some() {
        collected.retain(|item| {
            if item.is_dir {
                return true;
            }
            let Ok(meta) = item.path.metadata() else {
                return false;
            };
            let size = meta.len();
            args.size_less.is_none_or(|s| size < s) && args.size_more.is_none_or(|s| size > s)
        });
    }
    filter_times(args, collected)?;
    // `-ed` drops every directory record, `-ed1` drops empty subtrees.
    if args.no_empty_dirs {
        collected.retain(|c| !c.is_dir);
    } else if args.no_empty_dirs1 {
        let files: Vec<_> = collected
            .iter()
            .filter(|c| !c.is_dir)
            .map(|c| c.path.clone())
            .collect();
        collected.retain(|c| !c.is_dir || files.iter().any(|file| file.starts_with(&c.path)));
    }
    Ok(())
}

fn filter_times(args: &CreateArgs, collected: &mut Vec<Collected>) -> CliResult<()> {
    // A later switch naming the same time kind replaces its bound. Plain
    // filters must all pass; `o` filters form one OR group.
    let mut slots: [Option<(TimeBound, bool)>; 3] = [None, None, None];
    let mut set = |kinds: &[TimeKind], or: bool, bound: TimeBound| {
        for kind in kinds {
            slots[kind.index()] = Some((bound, or));
        }
    };
    if let Some(spec) = args.after.as_deref() {
        let (kinds, or, date) = parse_date_filter(spec)?;
        set(&kinds, or, TimeBound::After(date));
    }
    if let Some(spec) = args.before.as_deref() {
        let (kinds, or, date) = parse_date_filter(spec)?;
        set(&kinds, or, TimeBound::Before(date));
    }
    for spec in &args.tn_filters {
        let (kinds, or, period) = parse_period_filter(spec)?;
        set(&kinds, or, TimeBound::Newer(period));
    }
    for spec in &args.to_filters {
        let (kinds, or, period) = parse_period_filter(spec)?;
        set(&kinds, or, TimeBound::Older(period));
    }
    if slots.iter().all(Option::is_none) {
        return Ok(());
    }
    // Whole seconds would drop same-second files for a bare `-to`.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i128::try_from(d.as_nanos()).unwrap_or(i128::MAX))
        .unwrap_or(0);
    collected.retain(|item| {
        if item.is_dir {
            return true;
        }
        let Ok(meta) = item.path.metadata() else {
            return false;
        };
        let mut or_seen = false;
        let mut or_ok = false;
        for kind in [TimeKind::Modified, TimeKind::Created, TimeKind::Accessed] {
            let Some((bound, or)) = slots[kind.index()] else {
                continue;
            };
            let pass = bound_matches(kind, bound, &meta, now);
            if or {
                or_seen = true;
                or_ok |= pass;
            } else if !pass {
                return false;
            }
        }
        !or_seen || or_ok
    });
    Ok(())
}
