//! `rar u/f` — select newer occurrences. The shared write plan resolves
//! their staged IDs and runs the same transaction as `a/m/mf`.

use crate::args::{FilesArgs, as_create_args, collect_inputs};
use crate::error::{CliError, CliResult, EXIT_CREATE, EXIT_NO_FILES};
use crate::name_policy::Collected;
use crate::parse::MiscSwitches;
use crate::runtime::CliContext;
use crate::slots::Replacement;
use crate::transaction::Target;
use crate::write::{Policy, Selection, WritePlan};
use rar_cli::info;
use std::path::Path;

pub(crate) fn cmd_update(
    args: &FilesArgs,
    misc: &MiscSwitches,
    ctx: &mut CliContext,
) -> CliResult<()> {
    cmd_update_freshen(args, false, misc, ctx)
}

pub(crate) fn cmd_freshen(
    args: &FilesArgs,
    misc: &MiscSwitches,
    ctx: &mut CliContext,
) -> CliResult<()> {
    cmd_update_freshen(args, true, misc, ctx)
}

fn cmd_update_freshen(
    args: &FilesArgs,
    freshen: bool,
    misc: &MiscSwitches,
    ctx: &mut CliContext,
) -> CliResult<()> {
    let archive = crate::archive_ops::resolve_archive_path(&args.archive);
    let path = Path::new(&archive);
    let write_args = as_create_args(args);
    // A set addressed by its base need not have a literal `set.rar`.
    if !path.exists() && rar_rs::discover_volumes(path).len() <= 1 {
        if !freshen {
            return crate::create::cmd_create(&write_args, misc, ctx);
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
            && !parent.is_dir()
        {
            return Err(CliError::with_fixed_code(
                format!("Cannot create {archive}: no such directory"),
                EXIT_CREATE,
            ));
        }
        info!("Creating archive {archive}");
        info!("WARNING: No files");
        return Err(CliError::silent(EXIT_NO_FILES));
    }
    let policy = Policy::parse(&write_args, misc)?;
    let specs = if args.files.is_empty() {
        vec!["*.*".to_owned()]
    } else {
        args.files.clone()
    };
    let mut collection = collect_inputs(
        args.name_policy(),
        &crate::listfile::expand(&specs, misc.list_files.as_deref())?,
        args.level,
        &archive,
        args.store_links,
        misc,
    )?;
    crate::log::protect_inputs(ctx, misc, path, &collection.members);
    let (target, reader) = Target::inspect(path, policy.password.as_deref(), ctx)?;
    crate::args::exclude_volume_sources(&mut collection.members, target.inputs())?;
    let (files, replacements) =
        select(&reader, collection.members, args, freshen, misc.skip_links)?;
    let plan = WritePlan {
        path,
        target,
        reader: Some(reader),
        policy,
        selection: Selection::Refresh(replacements),
        files,
    };
    let Some(summary) = plan.execute(ctx)? else {
        return Ok(());
    };
    let verb = if freshen { "Freshened" } else { "Updated" };
    info!("{verb} {archive} ({} file(s))", summary.files);
    if !collection.missing_args.is_empty() {
        return Err(CliError::silent(EXIT_NO_FILES));
    }
    Ok(())
}

fn select(
    reader: &rar_rs::ArchiveReader,
    candidates: Vec<Collected>,
    args: &FilesArgs,
    freshen: bool,
    skip_links: bool,
) -> CliResult<(Vec<Collected>, Vec<Replacement>)> {
    // Index the catalog once; restarting entries_named for every distinct
    // source made a full update quadratic in the number of members.
    let mut remaining = std::collections::HashMap::<_, std::collections::VecDeque<_>>::new();
    for entry in reader.entries() {
        let slots = remaining.entry(entry.metadata().name()).or_default();
        slots.push_back((slots.len(), entry));
    }
    let mut replacements = Vec::new();
    let mut files = Vec::new();
    for item in candidates {
        if skip_links && crate::name_policy::is_link_like(&item.path) {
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
                CliError::from(e).context(format!("read source metadata {}", item.path.display()))
            })?
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        // Each input consumes the next same-name slot, even when it is too
        // old. Keep the occurrence, not an ID belonging to this reader.
        if let Some((occurrence, entry)) = remaining
            .get_mut(item.name.as_str())
            .and_then(|slots| slots.pop_front())
        {
            if args.overwrite.as_deref() == Some("never") {
                continue;
            }
            // Legacy headers use local civil seconds, RAR5 stores an instant.
            let secs = u32::try_from(since.as_secs()).unwrap_or(u32::MAX);
            let secs = if entry.version().is_rar13_to40() {
                rar_rs::internal::time::epoch_to_local_civil(secs)
            } else {
                secs
            };
            // Compare fractions only if the archived timestamp carries them.
            let newer = secs > entry.raw_mtime()
                || (secs == entry.raw_mtime()
                    && entry
                        .raw_mtime_ns()
                        .is_some_and(|ns| since.subsec_nanos() > ns));
            if !newer {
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
