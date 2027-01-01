//! `rar u` / `rar f` — transactional update and freshen.

use crate::archive_ops;
use crate::args::archive_version;
use crate::args::resolve_dict_switch;
use crate::args::{FilesArgs, collect_inputs};
use crate::edit::open_editor;
use crate::error::CliError;
use crate::error::CliResult;
use crate::parse;
use crate::runtime::CliContext;
use crate::time;
use crate::transaction::{update_archive_transactionally, update_volume_set_transactionally_with};
use rar_cli::info;
/// Update an archive: add files not present, replace files whose source
/// is newer (like `rar u`).
pub(crate) fn cmd_update(
    args: &FilesArgs,
    misc: &parse::MiscSwitches,
    ctx: &mut CliContext,
) -> CliResult<()> {
    cmd_update_freshen(args, false, "Updated", misc, ctx)
}

/// Freshen the archive (like `rar f`): update members that already exist
/// when the source is newer; never add new members.
pub(crate) fn cmd_freshen(
    args: &FilesArgs,
    misc: &parse::MiscSwitches,
    ctx: &mut CliContext,
) -> CliResult<()> {
    cmd_update_freshen(args, true, "Freshened", misc, ctx)
}

/// Shared transactional update/freshen implementation. Source arguments are
/// expanded with the create command's collector. Every mutation is applied to
/// a same-directory copy and the original is atomically replaced only after
/// the complete delete/rename/append/close sequence succeeds.
fn cmd_update_freshen(
    args: &FilesArgs,
    freshen: bool,
    verb: &str,
    misc: &parse::MiscSwitches,
    ctx: &mut CliContext,
) -> CliResult<()> {
    let resolved_archive = crate::archive_ops::resolve_archive_path(&args.archive);
    let archive_path = std::path::Path::new(&resolved_archive);
    let password = &args.password.password;
    // `rar u set.rar …` names the set by its base while the volumes on disk
    // are `set.part1.rar` …; accept that spelling like the create path does.
    let candidates = rar_rs::discover_volumes(archive_path);
    if !archive_path.exists() && candidates.len() <= 1 {
        // WinRAR creates the archive for `u`; `f` only reports the missing
        // members and exits 10 without writing anything.
        if !freshen {
            return crate::create::cmd_create(&crate::args::as_create_args(args), misc, ctx);
        }
        // Freshen does not create the archive, but WinRAR still reports an
        // unusable output path as the create error (exit 9) instead of
        // pretending there was simply nothing to freshen.
        if let Some(parent) = archive_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            && !parent.is_dir()
        {
            return Err(CliError::with_fixed_code(
                format!(
                    "Cannot create {}: no such directory",
                    archive_path.display()
                ),
                crate::error::EXIT_CREATE,
            ));
        }
        rar_cli::info!("Creating archive {}", archive_path.display());
        rar_cli::info!("WARNING: No files");
        return Err(crate::error::CliError::silent(crate::error::EXIT_NO_FILES));
    }

    // Validate all operation options before allocating the staged copy.
    let (dict_size_log, dict_size_bytes) = match args.dict_size.as_deref() {
        Some(spec) => resolve_dict_switch(spec, args.archive_format.as_deref())?,
        None => (None, None),
    };
    let (version, v70_dict_bytes) = archive_version(
        args.archive_format.as_deref(),
        dict_size_log,
        dict_size_bytes,
    )?;
    let rar4_dict_bits =
        crate::args::rar4_dict_bits(args.archive_format.as_deref(), args.dict_size.as_deref())?;
    // The version table is the single write knob: `-ma7` selects v70
    // (every member v70); `-ma5`/default keep v50 with the legacy auto
    // v50/v70 semantics for > 4 GiB `-md` requests; `-ma4` selects v29.
    // The legacy v29 pipeline never takes a dictionary.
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
    let ts = time::parse_ts_specs(&args.ts_specs)?;
    // -tk: keep the original archive time (bare) or set the given date.
    let tk_date = match args.keep_time.as_deref() {
        Some(spec) if !spec.is_empty() => {
            Some(time::parse_tk_date(spec).map_err(|error| CliError::from(error).context("-tk"))?)
        }
        _ => None,
    };
    let original_mtime = if args.keep_time.as_deref() == Some("") {
        Some(
            std::fs::metadata(if archive_path.exists() {
                archive_path
            } else {
                &candidates[0]
            })
            .and_then(|metadata| metadata.modified())
            .map_err(|error| CliError::from(error).context("read archive modification time"))?,
        )
    } else {
        None
    };

    // Like `a`, `u`/`f` with no file arguments imply `*.*`.
    let source_specs = if args.files.is_empty() {
        vec!["*.*".to_string()]
    } else {
        args.files.clone()
    };
    let collection = collect_inputs(
        args.name_policy(),
        &crate::listfile::expand(&source_specs, misc.list_files.as_deref())?,
        args.level,
        &resolved_archive,
        args.store_links,
        misc,
    )?;
    let missing_args = collection.missing_args;
    let mut collected = collection.members;
    let opened = ctx
        .open(
            archive_path,
            password.as_deref(),
            archive_ops::OpenPurpose::CreateSource,
        )
        .map_err(|error| error.context("open"))?;
    let mut archive = opened.reader;
    let version = archive.container_version();
    crate::edit::require_mutable(version)?;
    let original_solid = archive.is_solid();
    if archive
        .is_locked()
        .map_err(|error| CliError::from(error).context("open"))?
    {
        return Err(CliError::from(rar_rs::RarError::ArchiveLocked).context("update"));
    }
    // Official refuses to rewrite an archive whose header checksum failed:
    // the damage report first, then the "use Repair" advisory (exit 3).
    archive_ops::refuse_damaged(&archive)?;
    // Discovery can overestimate the set (e.g. a standalone archive beside
    // an unrelated .r00). Never turn such a neighbour into a size schedule.
    let (original_volumes, recovery_count) = if candidates.len() > 1 {
        let ownership = archive.volume_ownership_report();
        crate::args::exclude_volume_sources(&mut collected, ownership.confirmed_paths())?;
        (
            ownership.confirmed_data_paths().to_vec(),
            ownership.confirmed_recovery_paths().len(),
        )
    } else {
        (candidates.clone(), 0)
    };
    let volume_set = original_volumes.len() > 1;
    let old_numbering =
        volume_set && archive.container_version().is_rar15_to40() && !archive.is_new_numbering();
    let mut replacements = Vec::new();
    let mut remaining = std::collections::HashMap::new();
    let mut replaced_sources = std::collections::HashSet::new();
    let mut to_add = Vec::new();
    for item in &collected {
        if misc.skip_links && crate::name_policy::is_link_like(&item.path) {
            continue;
        }
        let metadata = if args.store_links {
            std::fs::symlink_metadata(&item.path)
        } else {
            std::fs::metadata(&item.path)
        };
        let since = metadata
            .and_then(|metadata| metadata.modified())
            .map_err(|error| {
                CliError::from(error)
                    .context(format!("read source metadata {}", item.path.display()))
            })?
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let source_mtime = u32::try_from(since.as_secs()).unwrap_or(u32::MAX);
        // RAR 7.30 pairs each source with the next same-name slot, even if
        // this source turns out to be older. IDs are reader-scoped, so keep
        // the occurrence number to resolve against the staged editor.
        let slots = remaining
            .entry(item.name.as_str())
            .or_insert_with(|| archive.entries_named(&item.name).enumerate());
        if let Some((slot, entry)) = slots.next() {
            // `-o-` never replaces an existing member (new members are still
            // added by `u`; `f` ignores them as usual).
            if args.overwrite.as_deref() == Some("never") {
                continue;
            }
            // Legacy headers store local wall-clock time; the source's Unix
            // instant must be compared in that same civil space (RAR5 stores
            // an instant directly).
            let version = entry.version();
            let source_mtime = if version.is_rar13_to40() {
                rar_rs::internal::time::epoch_to_local_civil(source_mtime)
            } else {
                source_mtime
            };
            // Compare the source against the archived stamp at the finest
            // precision the archive carries. WinRAR compares the full
            // timestamp, so a source that changed within the same second is
            // still newer (measured: archived `…:00.100`, source
            // `…:00.900` → `Rar.exe u` updates; the second-only comparison
            // reported "no files" and kept the old member). `mtime_ns()` is
            // `None` when the archive stored one-second precision.
            let source_ns = since.subsec_nanos();
            let newer = match entry.raw_mtime_ns() {
                Some(archived_ns) => {
                    source_mtime > entry.raw_mtime()
                        || (source_mtime == entry.raw_mtime() && source_ns > archived_ns)
                }
                None => source_mtime > entry.raw_mtime(),
            };
            if newer {
                replacements.push((item, slot));
                replaced_sources.insert((&item.path, &item.name));
                to_add.push(item.clone());
            }
        } else if !freshen {
            to_add.push(item.clone());
        }
    }
    drop(remaining);
    drop(archive);

    // -ol / -oh: symlinks and hard links become redirect members (RAR4 has
    // no redirect records, and WinRAR's `-ma4 -oh` stores full files).
    let (mut to_add, mut redirects) = crate::links::split_link_redirects(
        to_add,
        args.store_links,
        args.store_hardlinks && !version.is_rar15_to40(),
        misc.skip_links,
    );
    // -oi: identical-file references over the files being added. The listing
    // modes print the groups and change nothing.
    let identical = crate::links::parse_identical(misc.identical.as_deref())?;
    if let Some(spec) = identical.as_ref() {
        if matches!(
            spec.mode,
            crate::links::IdenticalMode::List | crate::links::IdenticalMode::ListBare
        ) {
            crate::links::print_identical_groups(&to_add, spec);
            return Ok(());
        }
        if !version.is_rar15_to40() {
            let (kept, mut copies) = crate::links::apply_identical_redirects(to_add, spec);
            to_add = kept;
            redirects.append(&mut copies);
        }
    }

    if replacements.is_empty() && to_add.is_empty() && redirects.is_empty() {
        // Nothing needs updating: WinRAR prints the operation line and
        // `WARNING: No files` on stdout, then exits 10 (`u` and `f` alike).
        crate::progress::banner();
        rar_cli::info!("Updating archive {}", archive_path.display());
        rar_cli::info!("\nWARNING: No files");
        return Err(CliError::silent(crate::error::EXIT_NO_FILES));
    }
    // -log: capture the names before the transactional closure consumes the
    // candidate lists.
    let logs = crate::log::specs_from(misc)?;
    let log_files: Vec<String> = if logs.is_empty() {
        Vec::new()
    } else {
        to_add
            .iter()
            .map(|c| c.name.clone())
            .chain(redirects.iter().map(|redirect| redirect.name.clone()))
            .collect()
    };

    // WinRAR sorts the members it appends to an existing archive by
    // extension and name, exactly like a fresh solid archive does, with the
    // directory entries last. Unlike creation this happens for stored (`-m0`)
    // and non-solid updates too, and it never consults `rarfiles.lst`
    // (measured against `rar u`; `-ds` turns off the file sort, while
    // directory entries still go last, deepest first, like `rar a -ds`).
    let (files, mut dirs): (Vec<_>, Vec<_>) = to_add.into_iter().partition(|c| !c.is_dir);
    to_add = files;
    if !args.no_sort {
        crate::list::sort_solid_by_extension(&mut to_add);
    }
    crate::list::sort_directories_deepest_first(&mut dirs);
    to_add.extend(dirs);

    let updated_count = to_add.len();
    // -tsp: snapshot source access times before the update reads them.
    #[cfg(unix)]
    let ts_preserve_atimes: Vec<(std::path::PathBuf, std::time::SystemTime)> =
        if misc.ts_preserve || ts.preserve_atime {
            collected
                .iter()
                .filter(|item| !item.is_dir)
                .filter_map(|item| {
                    let meta = std::fs::metadata(&item.path).ok()?;
                    Some((item.path.clone(), meta.accessed().ok()?))
                })
                .collect()
        } else {
            Vec::new()
        };
    // A recreate must reproduce the set's shape: the delete path can erase the
    // last member, and rebuilding from the CLI arguments alone would collapse
    // the set into a single volume.
    let volume_lengths: Vec<u64> = if volume_set {
        original_volumes
            .iter()
            .map(|path| std::fs::metadata(path).map(|meta| meta.len()))
            .collect::<std::io::Result<_>>()?
    } else {
        Vec::new()
    };
    let apply = |staged_path: &std::path::Path| -> CliResult<()> {
        // A delete may erase the last member. Read the staged metadata once
        // and fail rather than silently dropping encryption or recovery on
        // a scan error. Pure additions take the append path unconditionally.
        let (container_version, headers_encrypted, archived_comment, carried_recovery) =
            if replacements.is_empty() {
                (version, false, None, None)
            } else {
                let mut source = ctx
                    .open(
                        staged_path,
                        password.as_deref(),
                        archive_ops::OpenPurpose::Read,
                    )?
                    .reader;
                (
                    source.container_version(),
                    source.headers_encrypted(),
                    source.comment()?,
                    source.recovery_record()?,
                )
            };

        // Refresh members in place when possible. A delete + append must
        // use the same slots, including gaps left by older source files.
        let mut replaced_in_place = false;
        let mut order = crate::slots::LegacyOrder::default();
        let mut recreated = false;
        let prefix = crate::sfx::existing_prefix(staged_path)?;
        if prefix.is_some() && volume_set {
            return Err("cannot update a multi-volume SFX archive".into());
        }
        let mut current_path = staged_path.to_path_buf();
        if !replacements.is_empty() {
            let mut editor = open_editor(staged_path, password.as_deref(), ctx)
                .map_err(|error| error.context("open staged archive"))?;
            let mut slots = Vec::with_capacity(replacements.len());
            for &(item, occurrence) in &replacements {
                let entry = editor
                    .entries_named(&item.name)
                    .nth(occurrence)
                    .ok_or_else(|| rar_rs::RarError::member_not_found(item.name.clone()))?;
                slots.push((item, entry.id()));
            }
            let mut plan = rar_rs::EditPlan::new();
            let mut usable = !volume_set
                && misc.version_control.is_none()
                && redirects.is_empty()
                && editor.is_rar50_plus();
            if usable {
                for &(item, id) in &slots {
                    if !editor.member_is_replaceable(id).unwrap_or(false) {
                        usable = false;
                        break;
                    }
                    if item.is_dir {
                        usable = false;
                        break;
                    }
                    plan = crate::slots::replace_file(plan, id, item, ts.precision_seconds)?;
                }
            }
            if usable && !plan.is_empty() {
                // WinRAR u/f writes the new input with the caller's password
                // (or none), even when the old member was encrypted.
                let options = rar_rs::EditOptions::new().allow_replacement_password_change(true);
                editor
                    .apply_with(plan, options)
                    .map_err(|error| CliError::from(error).context("replace staged members"))?;
                replaced_in_place = true;
            } else if let Some(version_spec) = &misc.version_control {
                // Version control chains renames inside one call with
                // map-aware resolution (a.txt -> a.txt;1 -> a.txt;2), then
                // drops versions above the cap. Both run through the editor
                // role in two atomic rewrites — renames re-emit only the
                // headers (never recompressing), while the drop may
                // recompress the solid chain, so they stay split exactly
                // like the legacy sequential calls.
                let mut to_delete: Vec<_> =
                    slots.iter().map(|(item, _)| item.name.clone()).collect();
                to_delete.sort();
                to_delete.dedup();
                let edits = crate::edit::version_edits(&editor, &to_delete, version_spec)
                    .map_err(|error| CliError::from(error).context("version staged members"))?;
                crate::edit::apply_version_edits(&mut editor, edits)
                    .map_err(|error| error.context("version staged members"))?;
            } else {
                if !editor.is_rar50_plus() {
                    let positions: std::collections::HashMap<_, _> = to_add
                        .iter()
                        .enumerate()
                        .map(|(i, item)| ((&item.path, &item.name), i))
                        .collect();
                    let replaced = slots
                        .iter()
                        .filter_map(|(item, id)| {
                            positions.get(&(&item.path, &item.name)).map(|&i| (*id, i))
                        })
                        .collect();
                    let deleted = slots.iter().map(|(_, id)| *id).collect();
                    order = crate::slots::LegacyOrder::capture(
                        &editor,
                        &replaced,
                        &deleted,
                        to_add.len() + redirects.len(),
                    );
                }
                let mut plan = rar_rs::EditPlan::new();
                for (_, id) in slots {
                    plan = plan.delete(id);
                }
                let report = editor
                    .apply(plan)
                    .map_err(|error| CliError::from(error).context("delete staged members"))?;
                recreated = report.deleted() != 0 && editor.entries().len() == 0;
            }
            if !recreated {
                current_path = editor.path().to_path_buf();
            }
        }

        // Append the brand-new members (and any redirects). When members were
        // replaced in place, the refreshed ones are already in their slots, so
        // only the genuinely new members are appended here.
        let write_items: Vec<&_> = if replaced_in_place {
            to_add
                .iter()
                .filter(|item| !replaced_sources.contains(&(&item.path, &item.name)))
                .collect()
        } else {
            to_add.iter().collect()
        };
        if !write_items.is_empty() || !redirects.is_empty() {
            let mut staged = if !recreated {
                let mut append_opts = rar_rs::AppendOptions::new();
                if let Some(value) = password {
                    append_opts = append_opts.password(value.clone());
                }
                if let Some(size) = dictionary {
                    append_opts = append_opts.dictionary_size(size);
                }
                append_opts = append_opts
                    .save_archive_origin(misc.saves_archive_metadata())
                    .save_ctime(ts.save_ctime)
                    .save_atime(ts.save_atime)
                    .save_mtime(ts.save_mtime)
                    .save_owner(misc.owner)
                    .save_streams(misc.save_streams)
                    .ignore_attributes(misc.ignore_attr)
                    .filters(match args.mc_params.as_deref() {
                        Some(spec) => crate::args::parse_mc_params(spec),
                        None => Default::default(),
                    })
                    .time_precision(if ts.precision_seconds {
                        rar_rs::TimePrecision::Seconds
                    } else {
                        rar_rs::TimePrecision::Nanoseconds
                    });
                ctx.append_writer(&current_path, append_opts)
                    .map_err(|error| {
                        CliError::from(error).context("open staged archive for append")
                    })?
            } else {
                let mut writer_opts = rar_rs::WriterOptions::new()
                    .compression(container_version)
                    .volume_sizes(volume_lengths.clone())
                    .old_numbering(old_numbering)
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
                if original_solid {
                    writer_opts = writer_opts.solid_mode(rar_rs::SolidMode::Continuous);
                }
                if let Some(value) = password {
                    writer_opts = writer_opts.password(value.clone());
                }
                if let Some(size) = dictionary {
                    writer_opts = writer_opts.dictionary_size(size);
                }
                if headers_encrypted {
                    writer_opts = writer_opts
                        .encrypt_headers(true)
                        // Quick-open records live outside the encrypted
                        // header and cannot accompany it.
                        .quick_open(false)
                        .quick_open_automatic(false);
                }
                if let Some(bits) = rar4_dict_bits {
                    writer_opts = writer_opts.rar4_dictionary_bits(bits);
                }
                // Legacy multi-volume rebuilds replay the captured sizes,
                // but the legacy splitter reserves parity space per volume
                // from the carried strength, so exact replay rolls an extra
                // volume out (measured: 150 KB at 5% produced 3 parts where
                // creation gives 2). A uniform size from the first volume
                // reproduces the creation layout.
                let legacy_multi_volume =
                    volume_set && container_version.is_rar15_to40() && carried_recovery.is_some();
                if legacy_multi_volume
                    && let Some(first) = original_volumes.first()
                    && let Ok(meta) = std::fs::metadata(first)
                {
                    writer_opts = writer_opts.volume_sizes([meta.len()]);
                }
                match carried_recovery {
                    Some(rar_rs::RecoveryRecord::Percent(percent)) => {
                        writer_opts = writer_opts.recovery_percent(percent);
                    }
                    Some(rar_rs::RecoveryRecord::Sectors(sectors)) => {
                        writer_opts = writer_opts.recovery_sectors(sectors);
                    }
                    None => {}
                }
                // Rebuild the set's `.rev` parity volumes with the count the
                // old set carried: the commit retires the stale files, so a
                // rebuild that dropped them would silently downgrade a set
                // that could lose a volume back to one that cannot.
                if recovery_count > 0 {
                    writer_opts = writer_opts
                        .recovery_volume_count(u32::try_from(recovery_count).unwrap_or(u32::MAX));
                }
                if misc.pause_volumes {
                    writer_opts =
                        writer_opts.with_volume_start(crate::progress::pause_before_volume);
                }
                ctx.create_with_prefix(staged_path, writer_opts, prefix)?
            };
            let mut write_entries: Vec<rar_rs::WriteEntry<'_>> =
                Vec::with_capacity(write_items.len());
            for item in write_items {
                let options = rar_rs::EntryWriteOptions::new().compression_level(
                    rar_rs::CompressionLevel::try_from(item.level)
                        .map_err(|error| CliError::from(error).context("level"))?,
                );
                if item.is_dir {
                    write_entries.push(rar_rs::WriteEntry::Directory {
                        path: &item.path,
                        name: Some(&item.name),
                    });
                } else {
                    write_entries.push(rar_rs::WriteEntry::Path {
                        path: &item.path,
                        name: Some(&item.name),
                        options,
                    });
                }
            }
            staged
                .add_batch(&write_entries)
                .map_err(|error| CliError::from(error).context("append staged members"))?;
            for redirect in &redirects {
                staged
                    .add_redirect(
                        rar_rs::RedirectMember::new(
                            &redirect.name,
                            redirect.kind,
                            &redirect.target,
                        )
                        .with_size(redirect.size)
                        .with_mtime(
                            redirect.mtime,
                            (redirect.mtime_ns != 0).then_some(redirect.mtime_ns),
                        ),
                    )
                    .map_err(|error| {
                        CliError::from(error).context(format!("link {}", redirect.name))
                    })?;
            }
            let report = staged
                .finish()
                .map_err(|error| CliError::from(error).context("close staged archive"))?;
            current_path = report.primary_path().to_path_buf();
            order.restore(&current_path, password.as_deref())?;
            if recreated && let Some(comment) = archived_comment {
                let mut editor = open_editor(&current_path, password.as_deref(), ctx)
                    .map_err(|error| error.context("restore comment"))?;
                editor
                    .apply(rar_rs::EditPlan::new().set_comment(comment))
                    .map_err(|error| CliError::from(error).context("restore comment"))?;
            }
        }

        if let Some(modified) = tk_date.or(original_mtime) {
            std::fs::File::options()
                .write(true)
                .open(&current_path)
                .and_then(|file| file.set_times(std::fs::FileTimes::new().set_modified(modified)))
                .map_err(|error| CliError::from(error).context("restore staged archive time"))?;
        }
        Ok(())
    };
    let outputs = if candidates.len() > 1 {
        update_volume_set_transactionally_with(archive_path, password.as_deref(), apply)?.1
    } else {
        update_archive_transactionally(archive_path, apply)?;
        vec![archive_path.to_path_buf()]
    };
    // An append rewrites the main header: without `-ams` the saved
    // original-name record disappears, with `-ams` it is refreshed. The
    // rewrite runs on the committed archive so it records the final name.
    let first = &outputs[0];
    crate::edit::refresh_archive_metadata(
        &first.to_string_lossy(),
        password.as_deref(),
        misc.saves_archive_metadata(),
        ctx,
    )?;
    crate::log::write_protected_logs(&logs, &[archive_path.to_path_buf()], &log_files, &outputs)?;
    if misc.lock {
        crate::recovery::cmd_lock(
            &crate::args::ArchiveArgs {
                password: args.password.clone(),
                archive: first.to_string_lossy().into_owned(),
            },
            ctx,
        )?;
    }
    // `-tsp`: restore the source access times the update's reads refreshed
    // (before `-df` removes any of the sources).
    #[cfg(unix)]
    if misc.ts_preserve || ts.preserve_atime {
        for (path, atime) in &ts_preserve_atimes {
            if let Err(error) = std::fs::File::options()
                .write(true)
                .open(path)
                .and_then(|file| file.set_times(std::fs::FileTimes::new().set_accessed(*atime)))
                && error.kind() != std::io::ErrorKind::NotFound
            {
                eprintln!(
                    "rar: cannot restore the access time of {}: {error}",
                    path.display()
                );
            }
        }
    }
    #[cfg(not(unix))]
    let _ = misc.ts_preserve;
    // `-t`: test the updated archive before `-df` removes the sources.
    if args.test_after {
        let opened = ctx
            .open(
                first,
                password.as_deref(),
                archive_ops::OpenPurpose::CreateSource,
            )
            .map_err(|error| error.context("open"))?;
        let mut ar = opened.reader;
        let report: rar_rs::VerificationReport = ar
            .verify_with(archive_ops::verify_options(None, None))
            .map_err(|error| crate::error::CliError::from(error).context("test failed"))?;
        if report.failed() != 0 {
            return Err(format!("test failed: {} member(s) failed", report.failed()).into());
        }
    }
    if args.delete_after || args.recycle_bin {
        crate::recycle::require_windows_recycle_bin(args.recycle_bin)?;
        crate::cleanup::delete_sources(
            &to_add,
            redirects.into_iter().map(|redirect| redirect.source_path),
            Vec::new(),
            args.recycle_bin,
            &outputs,
        )?;
    }

    info!(
        "{verb} {} ({updated_count} file(s))",
        archive_path.display()
    );
    if !missing_args.is_empty() {
        return Err(CliError::silent(crate::error::EXIT_NO_FILES));
    }
    Ok(())
}
