//! `rar a` — create or append with the full switch surface.

use crate::archive_ops;
use crate::args::RecoveryVolumes;
use crate::args::archive_version;
use crate::args::resolve_dict_switch;
use crate::args::{CreateArgs, collect_inputs, store_type_matches};
use crate::edit::editor_delete_plan;
use crate::edit::open_editor;
use crate::error;
use crate::error::CliError;
use crate::error::CliResult;
use crate::filters::TimeBound;
use crate::filters::TimeKind;
use crate::filters::bound_matches;
use crate::filters::parse_date_filter;
use crate::filters::parse_period_filter;
use crate::filters::read_mask_file;
use crate::input;
use crate::list::apply_rarfiles_order;
use crate::parse;
use crate::runtime::CliContext;
use crate::time;
use rar_cli::info;
use std::process;
fn with_cli_writer_progress(
    mut options: rar_rs::WriterOptions,
    pause_volumes: bool,
) -> rar_rs::WriterOptions {
    options = options.with_member_progress(crate::progress::member_progress);
    if pause_volumes {
        options = options.with_volume_start(crate::progress::pause_before_volume);
    }
    options
}

fn with_cli_append_progress(
    mut options: rar_rs::AppendOptions,
    pause_volumes: bool,
) -> rar_rs::AppendOptions {
    options = options.with_member_progress(crate::progress::member_progress);
    if pause_volumes {
        options = options.with_volume_start(crate::progress::pause_before_volume);
    }
    options
}

pub(crate) fn cmd_create(
    args: &CreateArgs,
    misc: &parse::MiscSwitches,
    ctx: &mut CliContext,
) -> CliResult<()> {
    if let Some(threads) = args.threads {
        rar_rs::set_compression_threads(threads);
        rar_rs::set_extraction_threads(threads);
    }
    if args.wipe {
        return Err("-dw/--wipe is not supported; no source files were deleted".into());
    }
    crate::recycle::require_windows_recycle_bin(args.recycle_bin)?;
    // Official tools print the banner before they start scanning inputs, so
    // "Cannot open <file>" follows it even when every argument is missing.
    crate::progress::banner();
    let mut password = args.password.password.clone();
    // `-p-` normalizes to an empty value and explicitly disables password
    // use. Bare `-p` was rejected before clap parsing.
    if password.as_deref() == Some("") {
        password = None;
    }
    let mut recovery_volumes_percent = None;
    let mut recovery_volume_count = None;
    if let Some(rv) = args.recovery_volumes {
        match rv {
            RecoveryVolumes::Count(n) => recovery_volume_count = Some(n),
            RecoveryVolumes::Percent(p) => recovery_volumes_percent = Some(p),
        }
    }
    let case = match (args.lowercase, args.uppercase) {
        (false, false) => None,
        (true, false) => Some(crate::name_policy::CaseKind::Lower),
        (false, true) => Some(crate::name_policy::CaseKind::Upper),
        (true, true) => None,
    };
    let header_encrypt = args.header_encrypt.is_some();
    if let Some(pw) = &args.header_encrypt
        && !pw.is_empty()
    {
        password = Some(rar_rs::Password::from(pw.as_str()));
    }
    let ts = time::parse_ts_specs(&args.ts_specs)?;

    let mut archive_path = args.archive.clone();
    // -ag: generate the archive name from the current date (default format
    // YYYYMMDDHHMMSS, like WinRAR): `*` in the name is replaced, otherwise
    // the stamp is inserted before the extension.
    if let Some(fmt) = &args.auto_name {
        // WinRAR stamps the archive name with the current *local* time.
        let (y, mo, d, hour, minute, second) = rar_rs::internal::time::local_civil_now();
        let stamp = time::format_auto_name(fmt, y, mo, d, hour, minute, second);
        archive_path = if archive_path.contains('*') {
            archive_path.replace('*', &stamp)
        } else {
            // Only the file name's extension matters: a dot in a parent
            // directory (`out.dir/archive`) is not an extension separator.
            let name_start = archive_path
                .rfind(std::path::is_separator)
                .map_or(0, |index| index + 1);
            match archive_path[name_start..].rfind('.') {
                Some(dot) => {
                    archive_path.insert_str(name_start + dot, &stamp);
                    archive_path
                }
                None => {
                    archive_path.push_str(&stamp);
                    archive_path
                }
            }
        };
    }
    // WinRAR appends `.rar` when the archive name carries no extension.
    if std::path::Path::new(&archive_path).extension().is_none() {
        archive_path.push_str(".rar");
    }
    let archive_path = &archive_path;
    let mut files = crate::listfile::expand(&args.files, misc.list_files.as_deref())?;
    // WinRAR implies `*.*` when neither files nor listfiles are given
    // (`-si` supplies its own member instead).
    if args.files.is_empty() && args.stdin_name.is_none() {
        files = vec!["*.*".to_string()];
    }
    let files = &files;

    let (dict_size_log, dict_size_bytes) = match args.dict_size.as_deref() {
        Some(s) => resolve_dict_switch(s, args.archive_format.as_deref())?,
        None => (None, None),
    };
    let (version, v70_dict_bytes) = archive_version(
        args.archive_format.as_deref(),
        dict_size_log,
        dict_size_bytes,
    )?;
    // A `-ma4` `-md<size>` sets the fixed-width RAR4 window (FHD bits 5–7)
    // instead of the RAR5 dictionary log the modern container uses.
    let rar4_dict_bits =
        crate::args::rar4_dict_bits(args.archive_format.as_deref(), args.dict_size.as_deref())?;
    // A modern SFX module in front of a DOS-era archive makes it unreadable
    // to WinRAR/UnRAR: the official tools locate RAR 1.3/1.4 only through
    // the legacy DOS stub, never by scanning for the `RE~^` signature.
    if args.sfx_module.is_some() && version.is_rar13() {
        return Err(
            "-sfx is not supported for RAR 1.3/1.4 archives (official tools only accept the DOS-era stub)"
                .into(),
        );
    }
    // `-k`/`--lock` on header-encrypted (`-hp`) RAR5 archives is supported:
    // the lock patch stages the archive with a freshly encrypted main header,
    // so unlike an in-place fixed-size patch it can grow. RAR 1.3/1.4 rejects
    // `-hp`; the RAR4 editor supports `-hp` comments. `-z`/`--comment-file` is
    // supported for `-hp` (the comment is attached after creation through the
    // editor).    // The version table is the single write knob: `-ma4` selects v29 (the
    // legacy RAR4 pipeline), `-ma7` v70 (every member v70, 32 MiB default
    // dictionary), and `-ma5`/default v50 — a > 4 GiB `-md` keeps the
    // legacy auto mode (v70 members only when a member's effective
    // dictionary exceeds 4 GiB — exactly the bytes the writer produced
    // before).
    // The `-md` dictionary in bytes. The legacy v29 pipeline never
    // receives one: its writer picks the per-member window internally,
    // and the legacy CLI silently ignored `-md` there.
    let dictionary = if version.is_rar13_to40() {
        None
    } else {
        v70_dict_bytes
            .or(dict_size_bytes)
            .or_else(|| dict_size_log.map(|log| (128u64 * 1024) << log))
            .map(|bytes| {
                rar_rs::DictionarySize::try_from(bytes)
                    .map_err(|e| CliError::from(e).context("dictionary"))
            })
            .transpose()?
    };
    // `--solid-reset` implies solid mode unless `-s-` explicitly disables it;
    // `-sd`/`-sv`/`-se` all enable solid creation.
    let solid_mode = match (
        misc.solid_reset.as_str(),
        crate::args::solid_enabled(
            args.solid,
            args.no_solid,
            args.solid_params.is_some(),
            &misc.solid_reset,
        ),
    ) {
        (_, false) => rar_rs::SolidMode::Disabled,
        // Stored members cannot form a solid chain, so a bare `-s`/`-sd -m0` is
        // not solid (WinRAR leaves ARCHIVE_FLAG_SOLID clear). An explicit
        // `-s=v`/`-se` reset keeps its mode so the format can still reject an
        // unrepresentable reset (e.g. `-ma4 -s=v`).
        _ if args.level == 0 && !matches!(misc.solid_reset.as_str(), "volume" | "extension") => {
            rar_rs::SolidMode::Disabled
        }
        ("volume", _) => rar_rs::SolidMode::PerVolume,
        ("extension", _) => rar_rs::SolidMode::PerExtension,
        _ => rar_rs::SolidMode::Continuous,
    };
    let opts = rar_rs::WriterOptions::new()
        .compression(version)
        .solid_mode(solid_mode)
        .quick_open(args.quick_open && !args.no_quick_open)
        // WinRAR's default is the automatic rule; `-qo+` forces the record and
        // `-qo-` (or `-hp`, which cannot carry one) turns it off entirely. A
        // bare `-qo` spells out the default, so it turns the automatic rule on
        // where the format could express it — which also keeps
        // `-ma4`/`-ma14` `-qo` rejected by the format's own validation.
        .quick_open_automatic(
            args.quick_open_auto
                || (!args.no_quick_open
                    && !args.quick_open
                    && !header_encrypt
                    && version.is_rar50_plus()),
        )
        .blake2(args.blake2)
        .encrypt_headers(header_encrypt)
        .filters(match args.mc_params.as_deref() {
            Some(spec) => crate::args::parse_mc_params(spec),
            None => Default::default(),
        });
    let opts = if let Some(pw) = &password {
        opts.password(pw.clone())
    } else {
        opts
    };
    let opts = match (args.recovery_percent, args.recovery_sectors) {
        (Some(percent), None) => opts.recovery_percent(percent),
        // A bare `-rr<N>` is the legacy RAR4 record's native unit: exactly N
        // parity sectors (measured against 6.23, size-independent). A RAR5
        // record is sized by percent only, and WinRAR reads the same number
        // there as that percent (`-rr10` and `-rr10%` write identical RAR5
        // records), so it maps onto the percent option.
        (None, Some(sectors)) if version.is_rar15_to40() => opts.recovery_sectors(sectors),
        (None, Some(sectors)) => {
            let percent = u8::try_from(sectors).map_err(|_| {
                error::CliError::from(format!("invalid recovery percent: -rr{sectors}"))
            })?;
            opts.recovery_percent(percent)
        }
        // Both were given: the library rejects the combination.
        (Some(percent), Some(_)) => opts.recovery_percent(percent),
        (None, None) => opts,
    };
    let opts = if let Some(percent) = recovery_volumes_percent {
        opts.recovery_volumes_percent(percent)
    } else {
        opts
    };
    let opts = if let Some(count) = recovery_volume_count {
        opts.recovery_volume_count(count)
    } else {
        opts
    };
    // Official rar clamps a positive `-v` request below 1000 bytes to 1000
    // (sub_435150 in rar 7.30: `max(requested, 0x3E8)` before subtracting
    // header/tail reserves, with a 512-byte floor). Small archives then fit
    // in one volume, while a large member still splits.
    let volumes: Vec<u64> = args
        .volume_sizes
        .iter()
        .copied()
        .filter(|s| *s > 0)
        .map(|s| s.max(1000))
        .collect();
    let opts = if volumes.is_empty() {
        opts
    } else {
        opts.volume_sizes(volumes)
    };
    let opts = if args.old_numbering {
        opts.old_numbering(true)
    } else {
        opts
    };
    let opts = if let Some(size) = dictionary {
        opts.dictionary_size(size)
    } else {
        opts
    };
    let opts = if let Some(bits) = rar4_dict_bits {
        opts.rar4_dictionary_bits(bits)
    } else {
        opts
    };
    let opts = if let Some(threads) = args.threads {
        opts.thread_count(rar_rs::ThreadCount::from(threads))
    } else {
        opts
    };
    let opts = opts
        .save_ctime(ts.save_ctime)
        .save_atime(ts.save_atime)
        .save_mtime(ts.save_mtime)
        .save_owner(misc.owner)
        .save_streams(misc.save_streams)
        .ignore_attributes(misc.ignore_attr)
        .save_archive_origin(misc.saves_archive_metadata())
        .time_precision(if ts.precision_seconds {
            rar_rs::TimePrecision::Seconds
        } else {
            rar_rs::TimePrecision::Nanoseconds
        });

    // A set is often addressed by its base name (`rar a set.rar …`) while the
    // volumes on disk are `set.part1.rar` …; treat that as an existing archive
    // so the append goes through the volume-set transaction instead of
    // creating a fresh single-volume `set.rar` beside the parts.
    let existing = std::path::Path::new(archive_path).exists()
        || rar_rs::discover_volumes(std::path::Path::new(archive_path)).len() > 1;
    // -tk: keep the archive's original modification time on update, or set
    // the archive time to the given local date.
    let keep_original_time = args.keep_time.as_deref() == Some("");
    let tk_date = match args.keep_time.as_deref() {
        Some(spec) if !spec.is_empty() => {
            Some(time::parse_tk_date(spec).map_err(|e| CliError::from(e).context("-tk"))?)
        }
        _ => None,
    };
    let orig_mtime = if keep_original_time && existing {
        std::fs::metadata(archive_path)
            .and_then(|m| m.modified())
            .ok()
    } else {
        None
    };
    // The writer is opened lazily, after the candidate list is final: for an
    // existing archive the same-named members are replaced (deleted) first,
    // so the append handle is only opened after that rewrite; a new archive
    // is created just before the first add. This also keeps `-oi3`/`-oi4`
    // (identical-file listings) from creating an archive at all.

    let mut include_masks = misc.include_masks.clone();
    let mut exclude_masks = misc.exclude_masks.clone();
    for file in &misc.include_list_files {
        include_masks.extend(read_mask_file(file)?);
    }
    for file in &misc.exclude_list_files {
        exclude_masks.extend(read_mask_file(file)?);
    }
    let policy = crate::name_policy::NamePolicy {
        path_prefix: args.path_prefix.clone(),
        exclude_prefix: args.exclude_prefix.clone(),
        basename_only: args.basename_only,
        strip_base: args.strip_base,
        full_paths: args.full_paths,
        full_paths_drive: args.full_paths_drive,
        no_recurse: args.no_recurse,
        // `-r0` recurses exactly like `-r` for the `a` command (measured
        // against 7.30: `-r0 *` and `-r0 d1/*` match at every depth).
        recurse: args.recurse || args.recurse_zero,
        case: case.map(|c| match c {
            crate::name_policy::CaseKind::Lower => crate::name_policy::CaseKind::Lower,
            crate::name_policy::CaseKind::Upper => crate::name_policy::CaseKind::Upper,
        }),
        include_masks,
        exclude_masks,
    };
    let collection = collect_inputs(
        &policy,
        files,
        args.level,
        archive_path,
        args.store_links,
        misc.skip_links,
    )?;
    let missing_args = collection.missing_args;
    let mut collected = collection.members;
    // `-e[+]<attr>` / `-ao`: attribute masks select what is added, before the
    // name masks and directory pruning below run.
    let attr_filter = crate::attrs::AttrFilter::from_switches(&misc.exclude_attrs)?;
    crate::attrs::retain_collected(&mut collected, attr_filter, misc.archive_attr);
    // `-o-` on an existing archive keeps the existing member untouched: new
    // members are still appended, but a source whose name is already archived
    // is skipped (WinRAR exits 10 when that leaves nothing to add).
    let mut skipped_existing = false;
    if existing && args.overwrite.as_deref() == Some("never") && !collected.is_empty() {
        let archived = crate::edit::existing_member_names(
            ctx,
            std::path::Path::new(&archive_path),
            password.as_deref(),
        )?;
        let before = collected.len();
        collected.retain(|item| !archived.contains(&item.name));
        skipped_existing = collected.len() < before;
    }
    if collected.is_empty() && missing_args.is_empty() && args.stdin_name.is_none() {
        if skipped_existing {
            rar_cli::info!("Updating archive {archive_path}");
            rar_cli::info!("\nWARNING: No files");
        } else {
            rar_cli::info!("No files to add");
        }
        return Err(crate::error::CliError::silent(crate::error::EXIT_NO_FILES));
    }
    // -ms<list>: files matching one of the listed types (extensions or
    // wildcard masks, semicolon-separated, repeatable) are stored without
    // compression (level 0), like WinRAR.
    if !args.store_types.is_empty() {
        let masks: Vec<String> = args
            .store_types
            .iter()
            .flat_map(|l| l.split(';'))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        for c in collected.iter_mut() {
            if !c.is_dir && masks.iter().any(|m| store_type_matches(m, &c.name)) {
                c.level = 0;
            }
        }
    }

    // -sl / -sm: size filters (files only; directories pass).
    if args.size_less.is_some() || args.size_more.is_some() {
        collected.retain(|c| {
            if c.is_dir {
                return true;
            }
            let size = std::fs::metadata(&c.path).map(|m| m.len()).unwrap_or(0);
            let less_ok = args.size_less.is_none_or(|s| size < s);
            let more_ok = args.size_more.is_none_or(|s| size > s);
            less_ok && more_ok
        });
    }
    // `-ed` stores no directory records at all; `-ed1` drops only the
    // directories whose subtree holds no (surviving) file — a directory with
    // files keeps its record, so its times/attributes survive (WinRAR 7.30).
    if args.no_empty_dirs {
        collected.retain(|c| !c.is_dir);
    } else if args.no_empty_dirs1 {
        let files: Vec<std::path::PathBuf> = collected
            .iter()
            .filter(|c| !c.is_dir)
            .map(|c| c.path.clone())
            .collect();
        collected.retain(|c| !c.is_dir || files.iter().any(|file| file.starts_with(&c.path)));
    }
    // Time filters (-ta / -tb absolute dates, -tn / -to relative periods):
    // only members whose time falls in the window are added (directories
    // always pass). `-tn<period>` keeps files with time >= now - period
    // (exact match included), `-to<period>` keeps time < now - period
    // (exact match excluded); WinRAR treats an unparsable/empty period as 0
    // seconds. Multiple -tn/-to switches combine with AND logic.
    if args.after.is_some()
        || args.before.is_some()
        || !args.tn_filters.is_empty()
        || !args.to_filters.is_empty()
    {
        // WinRAR keeps one filter per time kind: a later switch naming the
        // same kind replaces the earlier one (`-tnm1d -tnmc30d` ends up with
        // a 30-day mtime bound), while different kinds are kept. Plain
        // filters must all pass; the `o` filters form one OR group.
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
        // Compare in nanosecond precision (like WinRAR): whole-second
        // truncation would wrongly drop files created within the same
        // second as the run, e.g. `-to` with an empty period.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| i128::try_from(d.as_nanos()).unwrap_or(i128::MAX))
            .unwrap_or(0);
        collected.retain(|c| {
            if c.is_dir {
                return true;
            }
            let meta = match std::fs::metadata(&c.path) {
                Ok(m) => m,
                Err(_) => return false,
            };
            let mut plain_ok = true;
            let mut or_seen = false;
            let mut or_ok = false;
            for (index, slot) in slots.iter().enumerate() {
                let Some((bound, or)) = slot else { continue };
                let kind = match index {
                    0 => TimeKind::Modified,
                    1 => TimeKind::Created,
                    _ => TimeKind::Accessed,
                };
                let pass = bound_matches(kind, *bound, &meta, now);
                if *or {
                    or_seen = true;
                    or_ok |= pass;
                } else {
                    plain_ok &= pass;
                }
            }
            plain_ok && (!or_seen || or_ok)
        });
    }
    // -ol / -oh: symbolic links and hard links are stored as redirect
    // records instead of their data. The data member of a hard-link group
    // (first occurrence) is archived normally; the rest reference it.
    // RAR4 has no redirect records, and WinRAR's `-ma4 -oh` likewise stores
    // the files in full, so `-oh` is a no-op for the legacy pipeline.
    let (mut collected, mut redirects) = crate::links::split_link_redirects(
        collected,
        args.store_links,
        args.store_hardlinks && !version.is_rar15_to40(),
        misc.skip_links,
    );
    // -oi: identical-file references. The listing modes (-oi3/-oi4) print
    // the groups and create no archive at all; the dedup modes store the
    // first file and redirect the rest (RAR4 has no redirect records, and
    // WinRAR's `-ma4 -oi` likewise stores the files in full).
    let identical = crate::links::parse_identical(misc.identical.as_deref())?;
    if let Some(spec) = identical.as_ref() {
        if matches!(
            spec.mode,
            crate::links::IdenticalMode::List | crate::links::IdenticalMode::ListBare
        ) {
            crate::links::print_identical_groups(&collected, spec);
            return Ok(());
        }
        if !version.is_rar15_to40() {
            let (kept, mut copies) = crate::links::apply_identical_redirects(collected, spec);
            collected = kept;
            redirects.append(&mut copies);
        }
    }
    // WinRAR aborts with "WARNING: No files" (exit code 10) and leaves the
    // archive untouched when every candidate was filtered out; since the
    // writer opens lazily, nothing has been created at this point. The
    // `Cannot open` warnings still reach `-ilog` (official 7.30 writes them).
    if collected.is_empty() && args.stdin_name.is_none() && redirects.is_empty() {
        log_missing_args(misc, &missing_args);
        info!("WARNING: No files");
        process::exit(10);
    }
    // WinRAR sizes the main header's locator offset fields from an estimate of
    // the input size. Measured against 6.23: a 600-byte input still gets
    // 4-byte fields when it compresses to 103 bytes, a 100 000-byte input gets
    // 5 when it compresses to 161, and a 200 000-byte input split into 20 KiB
    // volumes still gets 5 — so the volume size plays no part and the input
    // total is the whole rule. Compression only shrinks the archive, which
    // makes the input total a safe upper bound for the fields.
    let input_total: u64 = collected
        .iter()
        .filter(|c| !c.is_dir)
        .filter_map(|c| std::fs::metadata(&c.path).ok())
        .map(|m| m.len())
        .sum();
    // `estimated_size` must be positive, but a directory-only or empty input
    // (0 bytes) still picks WinRAR's smallest locator width, so clamp to 1.
    let opts = if version.is_rar50_plus() {
        opts.estimated_size(input_total.max(1))
    } else {
        opts
    };
    // -log: capture the member names before the candidate list is reordered
    // for writing.
    let logs = crate::log::specs_from(misc)?;
    let log_files: Vec<String> = if logs.is_empty() {
        Vec::new()
    } else {
        collected
            .iter()
            .map(|c| c.name.clone())
            .chain(redirects.iter().map(|redirect| redirect.name.clone()))
            .chain(args.stdin_name.iter().cloned())
            .collect()
    };
    let created: Option<rar_rs::ArchiveWriter> = if existing {
        None
    } else {
        Some(ctx.create_writer(
            archive_path,
            with_cli_writer_progress(opts.clone(), misc.pause_volumes),
        )?)
    };
    // Directory entries always come after the files, like WinRAR, deepest
    // first (see `sort_directories_deepest_first`).
    let (file_entries, dir_entries): (Vec<_>, Vec<_>) =
        collected.into_iter().partition(|c| !c.is_dir);
    let mut collected: Vec<_> = file_entries;
    // `-se` (reset the solid chain on a file-extension change) is handled
    // per-member inside the writer via `reset_solid_chain_on_extension_change`, so
    // WinRAR's input order is preserved (we do NOT reorder by extension here
    // — WinRAR keeps order and resets only when the extension changes).
    // rarfiles.lst: user-defined add order for solid archives (mask list
    // with optional `$default`); matched files are grouped by the
    // highest-priority mask, where a mask whose matches are a subset of
    // another mask's wins regardless of position (WinRAR semantics).
    // Without a list, WinRAR groups the members by extension and sorts each
    // group by name (`sort_solid_by_extension`). Both are skipped for stored
    // archives (`-m0`), which WinRAR leaves in collection order, and for
    // `-ds`.
    let sorted_solid = crate::args::solid_enabled(
        args.solid,
        args.no_solid,
        args.solid_params.is_some(),
        &misc.solid_reset,
    ) && !args.no_sort
        && args.level > 0;
    if sorted_solid {
        let masks = input::read_rarfiles_lst();
        if masks.is_empty() {
            crate::list::sort_solid_by_extension(&mut collected);
        } else {
            apply_rarfiles_order(&mut collected, &masks);
        }
    }
    // Directory entries follow the same group order when it applies, then
    // go deepest first.
    let mut dir_entries = dir_entries;
    if sorted_solid {
        crate::list::sort_solid_by_extension(&mut dir_entries);
    }
    crate::list::sort_directories_deepest_first(&mut dir_entries);
    collected.extend(dir_entries);
    // -tsp: snapshot source access times before reading the files.
    #[cfg(unix)]
    let ts_preserve_atimes: Vec<(std::path::PathBuf, std::time::SystemTime)> =
        if misc.ts_preserve || ts.preserve_atime {
            collected
                .iter()
                .filter(|c| !c.is_dir)
                .filter_map(|c| {
                    let m = std::fs::metadata(&c.path).ok()?;
                    Some((c.path.clone(), m.accessed().ok()?))
                })
                .collect()
        } else {
            Vec::new()
        };
    #[cfg(not(unix))]
    let ts_preserve_atimes: Vec<(std::path::PathBuf, std::time::SystemTime)> = Vec::new();
    let mut write_entries: Vec<rar_rs::WriteEntry<'_>> = Vec::with_capacity(collected.len());
    for c in &collected {
        let options = rar_rs::EntryWriteOptions::new().compression_level(
            rar_rs::CompressionLevel::try_from(c.level)
                .map_err(|e| CliError::from(e).context("level"))?,
        );
        if c.is_dir {
            write_entries.push(rar_rs::WriteEntry::Directory {
                path: &c.path,
                name: Some(&c.name),
            });
        } else {
            write_entries.push(rar_rs::WriteEntry::Path {
                path: &c.path,
                name: Some(&c.name),
                options,
            });
        }
    }
    // The member write sequence is shared by the fresh-create and the
    // transactional replace paths.
    let write_members = |mut writer: rar_rs::ArchiveWriter| -> CliResult<rar_rs::WriteReport> {
        // WinRAR prints the operation line before the members, then one
        // padded line per member. The batch indices the writer reports are
        // exactly the positions of `write_entries`, followed by the
        // redirects and the `-si` member.
        let operation = format!(
            "{} archive {}",
            if existing { "Updating" } else { "Creating" },
            archive_path
        );
        // WinRAR labels the member lines with the operation verb: an append
        // says `Updating` there too, not `Adding`.
        crate::progress::begin(if existing { "Updating" } else { "Adding" }, &operation);
        let guard = crate::progress::FinishGuard::new("Done");
        let mut members: Vec<(usize, String)> = collected
            .iter()
            .enumerate()
            .map(|(index, entry)| (index, entry.name.clone()))
            .collect();
        for redirect in &redirects {
            members.push((members.len(), redirect.name.clone()));
        }
        let stdin_member = args.stdin_name.as_ref().map(|name| {
            if name.is_empty() {
                "stdin".to_string()
            } else {
                name.replace('\\', "/")
            }
        });
        if let Some(name) = &stdin_member {
            members.push((members.len(), name.clone()));
        }
        crate::progress::set_members(members);
        // RAR 1.3/1.4 and RAR 1.5/2.x keep the comment inside the main
        // header, which is written before the first member: `-z` has to be
        // queued here. RAR 3.0+ (and RAR5) attach it after creation through
        // the editor below.
        if (version.is_rar13() || version.embeds_archive_comment())
            && let Some(comment_file) = &misc.comment_file
        {
            // A bare `-z` (empty value) reads the comment from stdin,
            // like WinRAR.
            let data = if comment_file.is_empty() {
                use std::io::Read;
                let mut data = Vec::new();
                std::io::stdin()
                    .read_to_end(&mut data)
                    .map_err(|e| CliError::from(e).context("stdin"))?;
                data
            } else {
                crate::comment::read_comment_file(comment_file)?
            };
            let data = crate::charset::comment_input(data);
            writer
                .set_archive_comment(data)
                .map_err(|e| CliError::from(e).context("comment"))?;
        }
        writer
            .add_batch(&write_entries)
            .map_err(|e| CliError::from(e).context("add"))?;
        // Link redirects are recorded after their data members (the
        // reference target name is what matters, not the order).
        for redirect in &redirects {
            writer
                .add_redirect(
                    rar_rs::RedirectMember::new(&redirect.name, redirect.kind, &redirect.target)
                        .with_size(redirect.size)
                        .with_mtime(
                            redirect.mtime,
                            (redirect.mtime_ns != 0).then_some(redirect.mtime_ns),
                        ),
                )
                .map_err(|e| CliError::from(e).context(format!("link {}", redirect.name)))?;
        }
        // -si<name>: one member read from stdin. A bare `-si` names it
        // `stdin`, like WinRAR.
        if let Some(name) = &args.stdin_name {
            use std::io::Read;
            let mut data = Vec::new();
            std::io::stdin()
                .read_to_end(&mut data)
                .map_err(|e| CliError::from(e).context("stdin"))?;
            let name = if name.is_empty() {
                "stdin".to_string()
            } else {
                name.replace('\\', "/")
            };
            let stdin_options = rar_rs::EntryWriteOptions::new().compression_level(
                rar_rs::CompressionLevel::try_from(args.level)
                    .map_err(|e| CliError::from(e).context("level"))?,
            );
            writer
                .add_bytes_with(&name, &data, stdin_options)
                .map_err(|e| CliError::from(e).context("add stdin"))?;
        }
        let report = writer
            .finish()
            .map_err(|e| CliError::from(e).context("close"))?;
        guard.disarm();
        crate::progress::finish("Done", true);
        if misc.clear_attr {
            for item in collected.iter().filter(|item| !item.is_dir) {
                crate::attrs::clear_archive_bit(&item.path);
            }
        }
        Ok(report)
    };
    // WinRAR `rar a` semantics on an existing archive: members with the
    // same name as an incoming file are replaced — deleted first through
    // the editor role, then re-added through the typed append; every other
    // member is preserved verbatim. Delete and append share one staged copy
    // of the archive and the original is replaced only when both succeed
    // (the update path's transaction), so a failed append never loses the
    // old member.
    let write_report = if existing {
        use std::collections::HashSet;
        // Official tools ignore `-v` when modifying an existing archive: a
        // single file stays single and a set keeps its original volume size
        // and numbering (measured on 6.23 and 7.30), so `-v` only applies to
        // creation here too.
        let requested_volume_size: Option<u64> = None;
        let incoming: HashSet<String> = collected
            .iter()
            .map(|c| c.name.clone())
            .chain(args.stdin_name.iter().cloned())
            .collect();
        // `-ver` keeps the replaced member as an old version; the sort keeps
        // the per-name version walk deterministic.
        let mut incoming_names: Vec<String> = incoming.iter().cloned().collect();
        incoming_names.sort();
        let version_spec = misc.version_control.clone();
        let apply = |staged_path: &std::path::Path| {
            // Capture the set's shape and the archive-level metadata before
            // the delete. Replacing the last remaining member erases the
            // staged archive, so the recreate below has to put back the
            // volume size, format, solid flag, header encryption, comment and
            // recovery record the original carried.
            let staged_volumes = rar_rs::discover_volumes(staged_path);
            // Capture every part's length so a scheduled set (`-v100k -v200k`)
            // is rebuilt with the same per-volume sizes; the last length also
            // covers any parts added later.
            let set_volume_sizes: Vec<u64> = if staged_volumes.len() > 1 {
                let mut lengths: Vec<u64> = staged_volumes
                    .iter()
                    .filter_map(|volume| std::fs::metadata(volume).ok())
                    .map(|metadata| metadata.len())
                    .collect();
                // The final part was not filled to its limit, so its length
                // is not the limit the set was built with; give it slack so
                // the replayed data and the end block still fit.
                if let Some(last) = lengths.last_mut() {
                    *last = last.saturating_add(1 << 20);
                }
                lengths
            } else {
                Vec::new()
            };
            let set_recovery_volumes = staged_volumes
                .first()
                .map(|first| crate::archive_ops::recovery_volumes_of(first).len())
                .unwrap_or(0);
            let old_numbering = staged_volumes.len() > 1
                && staged_volumes.iter().skip(1).all(|volume| {
                    !volume
                        .file_name()
                        .map(|name| {
                            name.to_string_lossy()
                                .to_ascii_lowercase()
                                .contains(".part")
                        })
                        .unwrap_or(false)
                });
            // A repacked set can be renamed to `part01`, so address the
            // staged set by its base name from here on.
            let staged_base = {
                let name = staged_path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let stem = name.split(".part").next().unwrap_or(&name);
                let stem = stem.strip_suffix(".rar").unwrap_or(stem);
                staged_path.with_file_name(format!("{stem}.rar"))
            };
            let (original_version, original_solid, headers_encrypted, archive_comment, recovery) = {
                let opened = ctx
                    .open(
                        staged_path,
                        password.as_deref(),
                        archive_ops::OpenPurpose::CreateSource,
                    )
                    .map_err(|e| {
                        if e.is_archive_failure() {
                            CliError::bad_archive(std::path::Path::new(archive_path))
                        } else {
                            e.context("replace")
                        }
                    })?;
                let mut source = opened.reader;
                // Appending to a damaged archive would rewrite members whose
                // headers could not be verified: official prints the damage
                // report, tells the user to run Repair and aborts (exit 3).
                archive_ops::refuse_damaged(&source)?;
                let version = Some(source.container_version());
                let solid = source.is_solid();
                let headers = source.headers_encrypted();
                let comment = source
                    .comment()
                    .map_err(|e| CliError::from(e).context("replace"))?;
                let recovery = source
                    .recovery_record()
                    .map_err(|e| CliError::from(e).context("replace"))?;
                (version, solid, headers, comment, recovery)
            };
            let mut editor = open_editor(staged_path, password.as_deref(), ctx)?;
            if let Some(spec) = &version_spec {
                let edits = crate::edit::version_edits(&editor, &incoming_names, spec)
                    .map_err(|e| CliError::from(e).context("replace"))?;
                crate::edit::apply_version_edits(&mut editor, edits)
                    .map_err(|e| e.context("replace"))?;
            } else {
                let to_drop: Vec<String> = editor
                    .entries()
                    .map(|entry| entry.name().to_string())
                    .filter(|n| incoming.contains(n))
                    .collect();
                if !to_drop.is_empty() {
                    let refs: Vec<&str> = to_drop.iter().map(|s| s.as_str()).collect();
                    let plan = editor_delete_plan(&editor, &refs)
                        .map_err(|e| CliError::from(e).context("replace"))?;
                    editor
                        .apply(plan)
                        .map_err(|e| CliError::from(e).context("replace"))?;
                }
            }
            // Deleting every member erases the staged archive (like
            // `rar d`); when the replacement removed the only members,
            // recreate it instead of appending to a file that no longer
            // exists.
            let (report, recreated) = if staged_path.exists() {
                let mut append_opts = rar_rs::AppendOptions::new();
                if let Some(pw) = &password {
                    append_opts = append_opts.password(pw.clone());
                }
                if let Some(size) = dictionary {
                    append_opts = append_opts.dictionary_size(size);
                }
                if let Some(size) = requested_volume_size {
                    append_opts = append_opts.volume_size(size);
                }
                append_opts = append_opts
                    .save_archive_origin(misc.saves_archive_metadata())
                    .save_ctime(ts.save_ctime)
                    .save_atime(ts.save_atime)
                    .save_mtime(ts.save_mtime)
                    .save_owner(misc.owner)
                    .save_streams(misc.save_streams)
                    .ignore_attributes(misc.ignore_attr)
                    .blake2(args.blake2)
                    .filters(match args.mc_params.as_deref() {
                        Some(spec) => crate::args::parse_mc_params(spec),
                        None => Default::default(),
                    })
                    .time_precision(if ts.precision_seconds {
                        rar_rs::TimePrecision::Seconds
                    } else {
                        rar_rs::TimePrecision::Nanoseconds
                    });
                let writer = ctx
                    .append_writer(
                        staged_path,
                        with_cli_append_progress(append_opts, misc.pause_volumes),
                    )
                    .map_err(|e| CliError::from(e).context("open"))?;
                (write_members(writer)?, false)
            } else {
                // Rebuild with the shape and metadata captured above; plain
                // `rar a` never changes an existing archive's format, volume
                // size, solid flag or encryption.
                let mut recreate = match original_version {
                    // The legacy writer rejects RAR5-only knobs (quick-open,
                    // dictionaries, Blake2) that `opts` carries when the CLI
                    // defaulted to a RAR5 format, so build a minimal option
                    // set from what actually applies.
                    Some(version) if version.is_rar13_to40() => {
                        let mut minimal = rar_rs::WriterOptions::new().compression(version);
                        if let Some(pw) = &password {
                            minimal = minimal.password(pw.clone());
                        }
                        minimal
                    }
                    Some(version) => opts.clone().compression(version),
                    None => opts.clone(),
                };
                if !set_volume_sizes.is_empty() {
                    recreate = recreate.volume_sizes(set_volume_sizes.clone());
                }
                if old_numbering && original_version.is_some_and(|version| version.is_rar15_to40())
                {
                    recreate = recreate.old_numbering(true);
                }
                if original_solid && solid_mode == rar_rs::SolidMode::Disabled {
                    recreate = recreate.solid_mode(rar_rs::SolidMode::Continuous);
                }
                if headers_encrypted {
                    recreate = recreate
                        .encrypt_headers(true)
                        // Quick-open records live outside the encrypted
                        // header and cannot accompany it.
                        .quick_open(false)
                        .quick_open_automatic(false);
                }
                // Same for `-rv`: the commit retires the old `.rev` files,
                // so a rebuild that lost them would silently drop the set's
                // ability to replace a lost volume. An explicit `-rv` wins.
                if args.recovery_volumes.is_none() && set_recovery_volumes > 0 {
                    recreate = recreate.recovery_volume_count(
                        u32::try_from(set_recovery_volumes).unwrap_or(u32::MAX),
                    );
                }
                // An explicit `-rr` on the command line wins over the record
                // the erased archive carried.
                if args.recovery_percent.is_none() && args.recovery_sectors.is_none() {
                    match recovery {
                        Some(rar_rs::RecoveryRecord::Percent(percent)) => {
                            recreate = recreate.recovery_percent(percent);
                        }
                        Some(rar_rs::RecoveryRecord::Sectors(sectors)) => {
                            recreate = recreate.recovery_sectors(sectors);
                        }
                        None => {}
                    }
                }
                let writer = ctx.create_writer(
                    staged_path,
                    with_cli_writer_progress(recreate, misc.pause_volumes),
                )?;
                (write_members(writer)?, true)
            };
            if recreated && let Some(comment) = archive_comment {
                // The writer only queues comments for the formats whose
                // comment lives in the main header; everything else attaches
                // it through the editor role. The recreated set's first
                // volume may be named `part1`/`part01`, and the editor opens
                // a concrete path (unlike the reader, it does not resolve a
                // base name), so discover it first.
                let first = rar_rs::discover_volumes(&staged_base)
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| staged_base.clone());
                let mut editor = open_editor(&first, password.as_deref(), ctx)?;
                editor
                    .apply(rar_rs::EditPlan::new().set_comment(comment))
                    .map_err(|e| CliError::from(e).context("replace"))?;
            }
            Ok(report)
        };
        // A requested `-v` can turn a single file into a set, so stage through
        // the volume-set transaction then (it installs a changed volume count).
        let volume_set = rar_rs::discover_volumes(std::path::Path::new(archive_path)).len() > 1
            || requested_volume_size.is_some();
        if volume_set {
            crate::transaction::update_volume_set_transactionally_with(
                std::path::Path::new(archive_path),
                apply,
            )?
        } else {
            crate::transaction::update_archive_transactionally_with(
                std::path::Path::new(archive_path),
                apply,
            )?
        }
    } else {
        write_members(created.expect("new archive opened above"))?
    };
    // WinRAR rewrites the main header on an append, so an `-ams` record is
    // refreshed (and one without `-ams` disappears). The rewrite must run on
    // the committed archive, not the staged copy the transaction replaced.
    if existing {
        let first = rar_rs::discover_volumes(std::path::Path::new(archive_path))
            .into_iter()
            .next()
            .unwrap_or_else(|| std::path::PathBuf::from(archive_path));
        crate::edit::refresh_archive_metadata(
            &first.to_string_lossy(),
            password.as_deref(),
            misc.saves_archive_metadata(),
            ctx,
        )?;
    }
    let was_existing = existing;
    // The replace path's report still names the staged copy the commit
    // consumed; re-discover the final volumes from the archive path (a `-v`
    // reshape can rename the first volume, e.g. `x.rar` → `x.part1.rar`).
    let mut report_volumes: Vec<std::path::PathBuf> = if was_existing {
        let discovered = rar_rs::discover_volumes(std::path::Path::new(archive_path));
        if discovered.is_empty() {
            vec![std::path::PathBuf::from(archive_path)]
        } else {
            discovered
        }
    } else {
        write_report.volume_paths().to_vec()
    };
    // -sfx[name]: prepend the SFX module to the (first) archive volume. The
    // replace path wrote through a staged copy that was installed over the
    // archive on commit, so the original path is the final one there.
    // A created SFX archive is named like WinRAR names it: the first volume
    // takes the platform's executable extension (`{base}.exe`/`.part1.exe` on
    // Windows, `{base}.sfx`/`.part1.sfx` elsewhere), while the remaining
    // volumes keep their `.partN.rar` names.
    if let Some(module) = &args.sfx_module {
        let target = if was_existing {
            std::path::Path::new(archive_path)
        } else {
            write_report.primary_path()
        };
        crate::sfx::prepend_module_in_place(target, Some(module.as_str()))?;
        if !was_existing {
            let base = std::path::Path::new(archive_path)
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| "archive".to_string());
            let first = report_volumes
                .first()
                .cloned()
                .expect("a created archive always has a first volume");
            let exe = if report_volumes.len() > 1 {
                let width = first
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| {
                        let lower = name.to_ascii_lowercase();
                        let digits = lower.rsplit_once(".part")?.1.trim_end_matches(".rar");
                        digits
                            .bytes()
                            .all(|byte| byte.is_ascii_digit())
                            .then_some(digits.len())
                    })
                    .unwrap_or(1)
                    .max(1);
                first.with_file_name(format!(
                    "{base}.part{:0width$}.{}",
                    1,
                    crate::sfx::sfx_extension()
                ))
            } else {
                first.with_file_name(format!("{base}.{}", crate::sfx::sfx_extension()))
            };
            if exe != first {
                std::fs::rename(&first, &exe)
                    .map_err(|error| CliError::from(error).context("sfx"))?;
            }
            report_volumes[0] = exe;
        }
    }
    crate::log::write_logs(&logs, &report_volumes, &log_files)?;
    // -tsp: restore the source files' access times that were recorded
    // before archiving (reading the files may have refreshed them).
    if misc.ts_preserve || ts.preserve_atime {
        #[cfg(unix)]
        for (path, atime) in &ts_preserve_atimes {
            warn_on_time_error(
                "restore the access time of",
                path,
                std::fs::File::options()
                    .write(true)
                    .open(path)
                    .and_then(|f| f.set_times(std::fs::FileTimes::new().set_accessed(*atime))),
            );
        }
        #[cfg(not(unix))]
        {
            let _ = misc;
            let _ = &ts_preserve_atimes;
        }
    }
    // -tk: restore the archive's original modification time.
    if let Some(t) = orig_mtime {
        let path = std::path::Path::new(archive_path);
        warn_on_time_error(
            "restore the archive time of",
            path,
            std::fs::File::options()
                .write(true)
                .open(path)
                .and_then(|f| f.set_times(std::fs::FileTimes::new().set_modified(t))),
        );
    }
    // -tl: set the archive's modification time to the newest member.
    if args.latest_time && !collected.is_empty() {
        let latest = collected
            .iter()
            .filter(|c| !c.is_dir)
            .filter_map(|c| std::fs::metadata(&c.path).ok()?.modified().ok())
            .max();
        if let Some(t) = latest {
            let path = report_volumes
                .first()
                .map(std::path::PathBuf::as_path)
                .unwrap_or_else(|| std::path::Path::new(archive_path));
            warn_on_time_error(
                "set the archive time of",
                path,
                std::fs::File::options()
                    .write(true)
                    .open(path)
                    .and_then(|f| f.set_times(std::fs::FileTimes::new().set_modified(t))),
            );
        }
    }
    // -tk<date>: assign the requested archive modification time.
    if let Some(t) = tk_date {
        let path = report_volumes
            .first()
            .map(std::path::PathBuf::as_path)
            .unwrap_or_else(|| std::path::Path::new(archive_path));
        warn_on_time_error(
            "set the archive time of",
            path,
            time::set_file_mtime(path, t),
        );
    }
    // -t: test the archive right after creating it without materializing
    // member contents or extracting to a temporary directory. Runs before
    // -df so a failed post-test never destroys the source files.
    if args.test_after {
        let test_path = report_volumes
            .first()
            .cloned()
            .unwrap_or_else(|| std::path::PathBuf::from(archive_path));
        let opened = ctx
            .open(
                &test_path,
                password.as_deref(),
                archive_ops::OpenPurpose::Read,
            )
            .map_err(|e| e.context("open"))?;
        let mut ar = opened.reader;
        let report: rar_rs::VerificationReport = ar
            .verify_with(archive_ops::verify_options(None, None))
            .map_err(|e| error::CliError::from(e).context("test failed"))?;
        if report.failed() != 0 {
            return Err(format!("test failed: {} member(s) failed", report.failed()).into());
        }
    }
    // -df: delete the source files after archiving (the archive keeps them),
    // then the source directories WinRAR also removes — deepest first, warning
    // only when one still holds files the archive did not take. Failures to
    // delete a file surface as a warning: a locked or read-only source must
    // not look like a success.
    let mut undeleted = 0usize;
    // `-dr` implies deletion: WinRAR sends the sources to the Recycle Bin
    // without requiring `-df`.
    if args.delete_after || args.recycle_bin {
        let files: Vec<std::path::PathBuf> = collected
            .iter()
            .filter(|c| !c.is_dir)
            .map(|c| c.path.clone())
            .collect();
        for (path, error) in crate::recycle::delete_files(&files, args.recycle_bin) {
            eprintln!("rar: cannot delete {}: {error}", path.display());
            undeleted += 1;
        }
        crate::parse::delete_empty_source_dirs(
            collected
                .iter()
                .filter(|c| c.is_dir)
                .map(|c| c.path.as_path()),
        );
    }
    if undeleted > 0 {
        return Err(error::CliError::with_code(
            format!("-df: {undeleted} source file(s) could not be deleted"),
            error::EXIT_DELETE,
        ));
    }
    // -as: synchronize the archive contents — drop members that are not
    // part of the file list (only meaningful when appending to an
    // existing archive; a freshly created archive only holds the list).
    if args.sync_archive && was_existing {
        use std::collections::HashSet;
        let keep: HashSet<String> = collected
            .iter()
            .map(|c| c.name.clone())
            .chain(args.stdin_name.iter().cloned())
            .collect();
        let mut editor = open_editor(archive_path, password.as_deref(), ctx)?;
        let stale: Vec<String> = editor
            .entries()
            .map(|entry| entry.name().to_string())
            .filter(|n| !keep.contains(n))
            .collect();
        if !stale.is_empty() {
            let refs: Vec<&str> = stale.iter().map(|s| s.as_str()).collect();
            let plan = editor_delete_plan(&editor, &refs)
                .map_err(|e| CliError::from(e).context("sync"))?;
            editor
                .apply(plan)
                .map_err(|e| CliError::from(e).context("sync"))?;
        }
    }
    if !args.volume_sizes.is_empty() {
        info!(
            "Created {} volume(s) ({} file(s), level {})",
            write_report.volume_paths().len(),
            files.len(),
            args.level
        );
    } else if was_existing {
        info!(
            "Updated {archive_path} ({} file(s), level {})",
            files.len(),
            args.level
        );
    } else {
        info!(
            "Created {archive_path} ({} file(s), level {})",
            files.len(),
            args.level
        );
    }
    // A created SFX archive is the renamed first volume (`{base}.exe` /
    // `.part1.exe`), so the comment and lock steps must target the final path,
    // not the pre-rename `.rar` that no longer exists.
    let final_first: String = report_volumes
        .first()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| archive_path.clone());
    // -z<file>: attach an archive comment through the editor role (the RAR
    // 1.3/1.4 and RAR 1.5/2.x comments were already queued before the first
    // member above).
    // The resolved password includes a `-hp<password>` value, unlike the raw
    // `args.password` (an `-hp`-encrypted archive needs it here).
    if !version.is_rar13() && !version.embeds_archive_comment() && misc.comment_file.is_some() {
        crate::comment::cmd_comment_set(
            &crate::args::CommentArgs {
                password: crate::password::PasswordArgs {
                    password: password.clone(),
                },
                archive: final_first.clone(),
            },
            misc,
            ctx,
        )?;
    }
    // -k: lock the archive after a successful create.
    if misc.lock {
        crate::recovery::cmd_lock(
            &crate::args::ArchiveArgs {
                password: crate::password::PasswordArgs {
                    password: password.clone(),
                },
                archive: final_first,
            },
            ctx,
        )?;
    }
    // A plain-path argument that named nothing still exits 10 after the
    // archive is written: official `a f1.txt nosuch` stores `f1.txt`, warns
    // `Cannot open nosuch` (also into `-ilog`) and exits 10 (measured
    // against 7.30).
    if !missing_args.is_empty() {
        log_missing_args(misc, &missing_args);
        process::exit(10);
    }
    Ok(())
}

/// Append one `Cannot open <name>` line per missing plain-path argument to
/// the `-ilog` file (official 7.30 records them there; best-effort).
fn log_missing_args(misc: &parse::MiscSwitches, missing_args: &[String]) {
    let Some(log) = &misc.log_errors else {
        return;
    };
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .and_then(|mut f| {
            use std::io::Write;
            let lines: String = missing_args
                .iter()
                .map(|arg| format!("Cannot open {arg}\n"))
                .collect();
            f.write_all(lines.as_bytes())
        });
}

/// Report a failed best-effort time restoration without failing the create:
/// `-tsp`/`-tk`/`-tl` only move metadata, but a silent failure hid a
/// filesystem that refused it.
fn warn_on_time_error(what: &str, path: &std::path::Path, result: std::io::Result<()>) {
    if let Err(error) = result {
        eprintln!("rar: cannot {what} {}: {error}", path.display());
    }
}
