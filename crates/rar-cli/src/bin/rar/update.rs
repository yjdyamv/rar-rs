//! `rar u/f` — select newer occurrences from the already filtered inputs.

use crate::args::CreateArgs;
use crate::error::{CliError, CliResult, EXIT_CREATE, EXIT_NO_FILES};
use crate::name_policy::Collected;
use crate::parse::MiscSwitches;
use crate::runtime::CliContext;
use crate::slots::Replacement;
use rar_cli::info;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) fn cmd_update(
    args: &CreateArgs,
    misc: &MiscSwitches,
    ctx: &mut CliContext,
) -> CliResult<()> {
    crate::create::add_members(args, misc, crate::create::AddMode::Update, ctx)
}

pub(crate) fn cmd_freshen(
    args: &CreateArgs,
    misc: &MiscSwitches,
    ctx: &mut CliContext,
) -> CliResult<()> {
    crate::create::add_members(args, misc, crate::create::AddMode::Freshen, ctx)
}

pub(crate) fn missing_archive(path: &Path) -> CliError {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
        && !parent.is_dir()
    {
        return CliError::with_fixed_code(
            format!("Cannot create {}: no such directory", path.display()),
            EXIT_CREATE,
        );
    }
    info!("Creating archive {}", path.display());
    info!("WARNING: No files");
    CliError::silent(EXIT_NO_FILES)
}

fn newer(since: Duration, entry: rar_rs::Entry<'_>) -> bool {
    // Legacy headers use local civil seconds, RAR5 stores an instant.
    let secs = u32::try_from(since.as_secs()).unwrap_or(u32::MAX);
    let secs = if entry.version().is_rar13_to40() {
        rar_rs::internal::time::epoch_to_local_civil(secs)
    } else {
        secs
    };
    secs > entry.raw_mtime()
        || (secs == entry.raw_mtime()
            && entry
                .raw_mtime_ns()
                .is_some_and(|ns| since.subsec_nanos() > ns))
}

/// A stream has no source metadata. Compare the current time, never the
/// timestamp of a disk file that happens to share its label.
pub(crate) fn select_stream(
    reader: &rar_rs::ArchiveReader,
    name: &str,
    mode: crate::create::AddMode,
    never: bool,
) -> bool {
    use crate::create::AddMode;
    match crate::slots::current(reader.entries()).find(|e| e.name() == name) {
        None => mode != AddMode::Freshen,
        Some(entry) => {
            !never
                && (!mode.refresh()
                    || newer(
                        SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default(),
                        entry,
                    ))
        }
    }
}

pub(crate) fn select(
    reader: &rar_rs::ArchiveReader,
    candidates: Vec<Collected>,
    args: &CreateArgs,
    freshen: bool,
    skip_links: bool,
) -> CliResult<(Vec<Collected>, Vec<Replacement>)> {
    // Index the catalog once. Each input consumes one same-name slot, even
    // when too old. Keep the occurrence, not a reader-scoped ID.
    let mut remaining = std::collections::HashMap::<_, std::collections::VecDeque<_>>::new();
    for entry in crate::slots::current(reader.entries()) {
        let slots = remaining.entry(entry.metadata().name()).or_default();
        slots.push_back((slots.len(), entry));
    }
    let mut replacements = Vec::new();
    let mut files = Vec::new();
    for item in candidates {
        if skip_links && crate::name_policy::is_link_like(&item.path) {
            continue;
        }
        if let Some((occurrence, entry)) = remaining
            .get_mut(item.name.as_str())
            .and_then(|slots| slots.pop_front())
        {
            if args.overwrite.as_deref() == Some("never") {
                continue;
            }
            let metadata = if args.store_links {
                item.path.symlink_metadata()
            } else {
                item.path.metadata()
            };
            let since = metadata
                .and_then(|m| m.modified())
                .map_err(|e| {
                    CliError::from(e)
                        .context(format!("read source metadata {}", item.path.display()))
                })?
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            if !newer(since, entry) {
                continue;
            }
            replacements.push(Replacement {
                path: item.path.clone(),
                name: item.name.clone(),
                occurrence,
            });
        } else if freshen {
            continue;
        }
        files.push(item);
    }
    Ok((files, replacements))
}
