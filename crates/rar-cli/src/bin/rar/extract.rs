//! `rar x` / `rar e` / `rar p` — extraction and printing.

use crate::archive_ops;
use crate::args::{ExtractArgs, PrintArgs};
use crate::error;
use crate::error::CliResult;
use crate::parse;
use crate::runtime::CliContext;
use rar_cli::info;

/// Print a member to stdout (like `rar p`).
pub(crate) fn cmd_print(
    args: &PrintArgs,
    misc: &parse::MiscSwitches,
    ctx: &mut CliContext,
) -> CliResult<()> {
    let max_dict_size = dict_cap(args.dict_extract.as_deref(), args.dict_size.as_deref())?;
    let limits = archive_ops::ExtractLimits::from_cli(
        args.max_unpacked,
        args.max_total_unpacked,
        misc.disk_write_limit,
        misc.memory_limit,
    )?;
    let opened = ctx.open(
        std::path::Path::new(&args.archive),
        args.password.read_password(),
        archive_ops::OpenPurpose::Print,
    )?;
    let mut rar = opened.reader;
    let missing_volume = opened.missing_volume;
    archive_ops::report_damage(&rar, &mut ctx.diagnostics);
    archive_ops::report_truncated_catalog(&rar, &mut ctx.diagnostics);
    // A cut service block still leaves the member's bytes intact, so `p`
    // prints them and then reports the truncation like extraction does.
    archive_ops::report_truncated_service(&rar, true, &mut ctx.diagnostics);
    archive_ops::print_members(
        &mut rar,
        &args.files,
        max_dict_size,
        missing_volume.as_deref(),
        limits,
        ctx.cancel(),
    )?;
    ctx.finish_read()
}

/// `-mdx`/`-md`: extraction dictionary cap. `-mdx` defaults to GiB and
/// `-md` to MiB, like WinRAR; when both are given the larger cap wins.
pub(crate) fn dict_cap(
    dict_extract: Option<&str>,
    dict_size: Option<&str>,
) -> CliResult<Option<u64>> {
    archive_ops::dictionary_cap(dict_extract, dict_size)
}

/// `--max-unpacked` / `--max-total-unpacked` / `-limd` as library extract limits.
fn size_limits(
    args: &ExtractArgs,
    misc: &parse::MiscSwitches,
) -> Result<archive_ops::ExtractLimits, String> {
    archive_ops::ExtractLimits::from_cli(
        args.max_unpacked,
        args.max_total_unpacked,
        misc.disk_write_limit,
        misc.memory_limit,
    )
}

/// Inline `-n`/`-x` masks plus the ones read from their `@list` files, which
/// WinRAR treats as one combined set.
fn masks_with_files(inline: &[String], files: &[String]) -> CliResult<Vec<String>> {
    let mut masks = inline.to_vec();
    for file in files {
        masks.extend(crate::filters::read_mask_file(file).map_err(error::CliError::from)?);
    }
    Ok(masks)
}

/// Extract with full paths (like `rar x`).
pub(crate) fn cmd_extract(
    args: &ExtractArgs,
    misc: &parse::MiscSwitches,
    assume_yes: bool,
    ctx: &mut CliContext,
) -> CliResult<()> {
    extract_archive(args, misc, assume_yes, false, ctx)
}

/// Extract without archived paths (like `rar e`).
pub(crate) fn cmd_extract_flat(
    args: &ExtractArgs,
    misc: &parse::MiscSwitches,
    assume_yes: bool,
    ctx: &mut CliContext,
) -> CliResult<()> {
    extract_archive(args, misc, assume_yes, true, ctx)
}

/// Shared body of `x` and `e`: the only difference is whether archived paths
/// are kept (`flat`). Keeping both commands on one body prevents their
/// diagnostics and exit-code policy from drifting apart.
fn extract_archive(
    args: &ExtractArgs,
    misc: &parse::MiscSwitches,
    assume_yes: bool,
    flat: bool,
    ctx: &mut CliContext,
) -> CliResult<()> {
    let max_dict_size = dict_cap(args.dict_extract.as_deref(), args.dict_size.as_deref())?;
    let limits = size_limits(args, misc)?;
    let ts = crate::time::parse_ts_specs(&args.ts_specs)?;
    let (names, dest) = resolve_target(args, misc)?;
    let request = archive_ops::ExtractRequest {
        names,
        include_masks: masks_with_files(&misc.include_masks, &misc.include_list_files)?,
        exclude_masks: masks_with_files(&misc.exclude_masks, &misc.exclude_list_files)?,
        skip_encrypted: misc.skip_encrypted,
        attr_filter: crate::attrs::AttrFilter::from_switches(&misc.exclude_attrs)?,
        ignore_attributes: misc.ignore_attr,
        dest,
        stdout: args.stdout,
        threads: args.threads,
        max_dict_size,
        max_unpacked_bytes: limits.max_unpacked_bytes,
        max_total_unpacked_bytes: limits.max_total_unpacked_bytes,
        disk_write_limit: limits.disk_write_limit,
        memory_limit: limits.memory_limit,
        cancel: ctx.cancel().cloned(),
        mark_web: parse::mark_web(misc.mark_web.as_deref())?,
        overwrite: args.overwrite.clone(),
        assume_yes,
        auto_rename: args.auto_rename,
        freshen: misc.freshen,
        update: misc.update_files,
        keep_broken: args.keep_broken,
        skip_links: misc.skip_links,
        allow_unsafe_links: misc.unsafe_links,
        allow_names: misc.allow_names,
        set_mtime: ts.save_mtime,
        set_creation_time: ts.save_ctime,
        set_access_time: ts.save_atime,
        quiet_answers_yes: true,
        version: parse::version_selection(misc.version_control.as_deref())?,
        flat,
        strip_path_prefix: args.archive_path.clone(),
    };
    // `-si`: the real bytes come from stdin; the ARCHIVE argument is only a
    // label. Spool first so the reader has a seekable source.
    let stdin_archive = if args.stdin_name.is_some() {
        Some(archive_ops::StdinArchive::read()?)
    } else {
        None
    };
    let source = stdin_archive.as_ref().map_or_else(
        || std::path::PathBuf::from(&args.archive),
        |spool| spool.path().to_path_buf(),
    );
    let opened = ctx.open(
        &source,
        args.password.read_password(),
        archive_ops::OpenPurpose::Read,
    )?;
    let mut rar = opened.reader;
    archive_ops::report_damage(&rar, &mut ctx.diagnostics);
    archive_ops::report_truncated_catalog(&rar, &mut ctx.diagnostics);
    let service_truncated =
        archive_ops::report_truncated_service(&rar, false, &mut ctx.diagnostics) > 0;
    if !args.stdout {
        crate::progress::begin("Extracting", &format!("Extracting from {}", args.archive));
    }
    if service_truncated {
        // WinRAR extracts nothing when the file ends inside a service record
        // and reports it as a non-fatal error.
        if !args.stdout {
            // Official extraction prints the notice twice: once with the
            // opening line and once when it gives up.
            crate::archive_ops::report_truncated_service(&rar, true, &mut ctx.diagnostics);
            rar_cli::info!("No files to extract");
        }
        return Err(error::CliError::silent(error::EXIT_WARNING));
    }
    let cleanup = (args.delete_archive && stdin_archive.is_none())
        .then(|| crate::cleanup::ArchiveCleanup::snapshot(&rar));
    let extracted = match archive_ops::extract(&mut rar, &request) {
        Ok(extracted) => extracted,
        Err(error) => {
            if !args.stdout {
                // Close the unterminated member line before the error text.
                crate::progress::finish("All OK", false);
            }
            if error.exit_code() == error::EXIT_WRONG_PASSWORD {
                let names: Vec<String> = rar
                    .entries()
                    .filter(|entry| {
                        !entry.is_dir()
                            && (request.names.is_empty()
                                || crate::name_policy::member_matches(
                                    entry.name(),
                                    &request.names,
                                    &[],
                                ))
                    })
                    .map(|entry| entry.name().to_string())
                    .collect();
                crate::archive_ops::start_diagnostics();
                if !crate::output::silent() {
                    for name in names
                        .iter()
                        .map(String::as_str)
                        .chain(names.is_empty().then_some(args.archive.as_str()))
                    {
                        crate::conout::print_stderr(format_args!(
                            "Incorrect password for {name}\r\n"
                        ));
                    }
                }
                return Err(error::CliError::silent(error::EXIT_WRONG_PASSWORD));
            }
            if let Some((name, truncated)) = archive_ops::checksum_failure(&error) {
                if !crate::output::silent() {
                    crate::archive_ops::start_diagnostics();
                    crate::conout::print_stderr(format_args!("{name:<21}- checksum error\r\n"));
                    if truncated {
                        crate::conout::print_stderr(format_args!("Unexpected end of archive\r\n"));
                    }
                }
                info!("Total errors: {}", if truncated { 2 } else { 1 });
                return Err(error::CliError::silent(error::EXIT_CRC));
            }
            if !args.stdout
                && (error.disk_write_limit().is_some() || error.memory_usage_limit().is_some())
            {
                crate::progress::abandon_next_member();
                crate::progress::program_aborted();
            }
            return Err(error);
        }
    };
    if let Some(report) = extracted {
        if misc.ntfs_compressed {
            crate::attrs::compress_extracted(report.written());
        }
        write_extract_logs(misc, &rar, args, &request.names, report.written())?;
        if !args.stdout {
            // `All OK` is a claim about the whole run: a partially failed
            // extraction must not print it (WinRAR only says it when every
            // member verified).
            let complete = report.failed_count() == 0 && report.written_count() > 0;
            crate::progress::finish("All OK", complete);
        }
        if report.failed_count() > 0 {
            let code = archive_ops::report_member_failures(
                report
                    .failures()
                    .iter()
                    .map(|failure| (failure.name().to_string(), failure.error())),
            );
            return Err(error::CliError::silent(code));
        }
        info!("{}", extract_summary(report.written_count(), &request.dest));
        if let Some(cleanup) = cleanup {
            cleanup.delete(report.written())?;
        }
        if report.written_count() == 0 && report.skipped_count() > 0 {
            // Every selected member was left untouched: official `Rar.exe
            // 6.23/7.30 x -o-` and `UnRAR.exe x -o-` both report "No files to
            // extract" and exit 10, whether the skip came from `-o-` or from
            // `-f`/`-u` narrowing the set down to nothing.
            return Err(error::CliError::silent(error::EXIT_NO_FILES));
        }
        archive_ops::refused_link_exit(&report)?;
        archive_ops::create_refused_exit(&report)?;
        archive_ops::create_corrected_exit(&report)?;
        // A damaged header still lets the members extract; the report above
        // already explained why the exit code is 3.
        ctx.finish_read()?;
    }
    Ok(())
}

/// Final extraction line; when every file was left alone (all existing and
/// `-o-`, or an empty archive) WinRAR prints "No files to extract".
fn extract_summary(count: usize, dest: &std::path::Path) -> String {
    if count == 0 {
        "No files to extract".to_string()
    } else {
        format!("Extracted {count} file(s) to {}", dest.display())
    }
}

/// `-log` for extraction: archive name plus every extracted member (the
/// requested names, or all members when the selection is empty).
fn write_extract_logs(
    misc: &parse::MiscSwitches,
    rar: &rar_rs::ArchiveReader,
    args: &ExtractArgs,
    names: &[String],
    written: &[std::path::PathBuf],
) -> CliResult<()> {
    let logs = crate::log::specs_from(misc)?;
    if logs.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = if names.is_empty() {
        rar.entries()
            .map(|entry| entry.name().to_string())
            .collect()
    } else {
        names.to_vec()
    };
    // A log must not replace the only extracted copy before `-da` runs.
    let mut protected = crate::log::archive_paths(rar);
    for path in written {
        if path.symlink_metadata()?.is_file() {
            protected.push(path.clone());
        }
    }
    crate::log::write_protected_logs(
        &logs,
        &[std::path::PathBuf::from(&args.archive)],
        &names,
        &protected,
    )
}

/// Expand `@listfiles` and resolve the extraction target through the shared
/// `ops` helper.
fn resolve_target(
    args: &ExtractArgs,
    misc: &parse::MiscSwitches,
) -> CliResult<(Vec<String>, std::path::PathBuf)> {
    archive_ops::extract_names_and_dest(
        &args.names,
        misc.list_files.as_deref(),
        args.dest.as_deref(),
        args.output_path.as_deref(),
        args.append_dir.as_deref(),
        &args.archive,
    )
}
