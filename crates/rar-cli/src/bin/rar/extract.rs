//! `rar x` / `rar e` / `rar p` — extraction and printing.

use crate::args::{ExtractArgs, PrintArgs};
use crate::common;
use crate::error;
use crate::error::CliResult;
use crate::info;
use crate::ops;
/// Print a member to stdout (like `rar p`).
pub(crate) fn cmd_print(args: &PrintArgs) -> CliResult<()> {
    let max_dict_size = dict_cap(args.dict_extract.as_deref())?;
    let (mut rar, missing_volume) =
        ops::open_reader_for_print(&args.archive, args.password.password.as_deref())?;
    let damaged = ops::report_damage(&rar);
    ops::report_truncated_catalog(&rar);
    // A cut service block still leaves the member's bytes intact, so `p`
    // prints them and then reports the truncation like extraction does.
    ops::report_truncated_service(&rar, true);
    ops::print_members(
        &mut rar,
        &args.files,
        max_dict_size,
        missing_volume.as_deref(),
    )?;
    ops::finish_read(damaged)
}

/// `-mdx`: extraction dictionary cap; no unit means GiB (WinRAR).
fn dict_cap(spec: Option<&str>) -> Result<Option<u64>, String> {
    spec.map(common::parse_mdx_size).transpose()
}

/// `--max-unpacked` / `--max-total-unpacked` as library extract limits.
fn size_limits(args: &ExtractArgs) -> Result<ops::ExtractLimits, String> {
    ops::ExtractLimits {
        max_unpacked_bytes: args.max_unpacked,
        max_total_unpacked_bytes: args.max_total_unpacked,
    }
    .validate()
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
    misc: &common::MiscSwitches,
    assume_yes: bool,
) -> CliResult<()> {
    let max_dict_size = dict_cap(args.dict_extract.as_deref())?;
    let limits = size_limits(args)?;
    let ts = crate::time::parse_ts_specs(&args.ts_specs)?;
    let (names, dest) = resolve_target(args, misc)?;
    let request = ops::ExtractRequest {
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
        mark_web: common::mark_web(misc.mark_web.as_deref())?,
        overwrite: args.overwrite.clone(),
        assume_yes,
        explicit_overwrite_never: args.overwrite.as_deref() == Some("never"),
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
        version: common::version_selection(misc.version_control.as_deref())?,
        flat: false,
        strip_path_prefix: args.archive_path.clone(),
    };
    // `-si`: the real bytes come from stdin; the ARCHIVE argument is only a
    // label. Spool first so the reader has a seekable source.
    let stdin_archive = if args.stdin_name.is_some() {
        Some(ops::StdinArchive::read()?)
    } else {
        None
    };
    let source = stdin_archive.as_ref().map_or_else(
        || std::path::PathBuf::from(&args.archive),
        |spool| spool.path().to_path_buf(),
    );
    let mut rar = ops::open_reader(&source, args.password.password.as_deref())?;
    let damaged = ops::report_damage(&rar);
    ops::report_truncated_catalog(&rar);
    let service_truncated = ops::report_truncated_service(&rar, false) > 0;
    if !args.stdout {
        crate::progress::begin("Extracting", &format!("Extracting from {}", args.archive));
    }
    if service_truncated {
        // WinRAR extracts nothing when the file ends inside a service record
        // and reports it as a non-fatal error.
        if !args.stdout {
            // Official extraction prints the notice twice: once with the
            // opening line and once when it gives up.
            crate::ops::report_truncated_service(&rar, true);
            crate::info!("No files to extract");
        }
        return Err(error::CliError::silent(error::EXIT_WARNING));
    }
    let extracted = match ops::extract(&mut rar, &request) {
        Ok(extracted) => extracted,
        Err(error) => {
            if !args.stdout {
                // Close the unterminated member line before the error text.
                crate::progress::finish("All OK", false);
            }
            if error
                .message()
                .to_ascii_lowercase()
                .contains("wrong password")
            {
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
                crate::ops::start_diagnostics();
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
            if let Some((name, truncated)) = ops::checksum_failure(&error) {
                if !crate::output::silent() {
                    crate::ops::start_diagnostics();
                    crate::conout::print_stderr(format_args!("{name:<21}- checksum error\r\n"));
                    if truncated {
                        crate::conout::print_stderr(format_args!("Unexpected end of archive\r\n"));
                    }
                }
                info!("Total errors: {}", if truncated { 2 } else { 1 });
                return Err(error::CliError::silent(error::EXIT_CRC));
            }
            return Err(error);
        }
    };
    if let Some(report) = extracted {
        if misc.ntfs_compressed {
            crate::attrs::compress_extracted(report.written());
        }
        write_extract_logs(misc, &rar, args, &request.names)?;
        if !args.stdout {
            // `All OK` is a claim about the whole run: a partially failed
            // extraction must not print it (WinRAR only says it when every
            // member verified).
            let complete = report.failed_count() == 0 && report.written_count() > 0;
            crate::progress::finish("All OK", complete);
        }
        if report.failed_count() > 0 {
            let code = ops::report_member_failures(
                report
                    .failures()
                    .iter()
                    .map(|failure| (failure.name().to_string(), failure.error())),
            );
            return Err(error::CliError::silent(code));
        }
        info!("{}", extract_summary(report.written_count(), &request.dest));
        if args.delete_archive && stdin_archive.is_none() {
            common::delete_archive_set(&args.archive)?;
        }
        if report.written_count() == 0 && report.skipped_count() > 0 {
            // Every selected member was left untouched: official `Rar.exe
            // 6.23/7.23 x -o-` and `UnRAR.exe x -o-` both report "No files to
            // extract" and exit 10, whether the skip came from `-o-` or from
            // `-f`/`-u` narrowing the set down to nothing.
            return Err(error::CliError::silent(error::EXIT_NO_FILES));
        }
        ops::refused_link_exit(&report)?;
        ops::create_refused_exit(&report)?;
        ops::create_corrected_exit(&report)?;
        // A damaged header still lets the members extract; the report above
        // already explained why the exit code is 3.
        ops::finish_read(damaged)?;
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
    misc: &common::MiscSwitches,
    rar: &rar_rs::ArchiveReader,
    args: &ExtractArgs,
    names: &[String],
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
    crate::log::write_logs(&logs, &[std::path::PathBuf::from(&args.archive)], &names)?;
    Ok(())
}

/// Expand `@listfiles` and resolve the extraction target through the shared
/// `ops` helper.
fn resolve_target(
    args: &ExtractArgs,
    misc: &common::MiscSwitches,
) -> Result<(Vec<String>, std::path::PathBuf), String> {
    ops::extract_names_and_dest(
        &args.names,
        misc.list_files.as_deref(),
        args.dest.as_deref(),
        args.output_path.as_deref(),
        args.append_dir.as_deref(),
        &args.archive,
    )
}

/// Extract without archived paths (like `rar e`).
pub(crate) fn cmd_extract_flat(
    args: &ExtractArgs,
    misc: &common::MiscSwitches,
    assume_yes: bool,
) -> CliResult<()> {
    let max_dict_size = dict_cap(args.dict_extract.as_deref())?;
    let limits = size_limits(args)?;
    let ts = crate::time::parse_ts_specs(&args.ts_specs)?;
    let (names, dest) = resolve_target(args, misc)?;
    let include_masks = masks_with_files(&misc.include_masks, &misc.include_list_files)?;
    let exclude_masks = masks_with_files(&misc.exclude_masks, &misc.exclude_list_files)?;
    let skip_encrypted = misc.skip_encrypted;
    let request = ops::ExtractRequest {
        names,
        include_masks,
        exclude_masks,
        skip_encrypted,
        attr_filter: crate::attrs::AttrFilter::from_switches(&misc.exclude_attrs)?,
        ignore_attributes: misc.ignore_attr,
        dest,
        flat: true,
        stdout: args.stdout,
        threads: args.threads,
        max_dict_size,
        max_unpacked_bytes: limits.max_unpacked_bytes,
        max_total_unpacked_bytes: limits.max_total_unpacked_bytes,
        mark_web: common::mark_web(misc.mark_web.as_deref())?,
        overwrite: args.overwrite.clone(),
        assume_yes,
        explicit_overwrite_never: args.overwrite.as_deref() == Some("never"),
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
        version: common::version_selection(misc.version_control.as_deref())?,
        strip_path_prefix: args.archive_path.clone(),
    };
    // `-si`: the real bytes come from stdin; the ARCHIVE argument is only a
    // label. Spool first so the reader has a seekable source.
    let stdin_archive = if args.stdin_name.is_some() {
        Some(ops::StdinArchive::read()?)
    } else {
        None
    };
    let source = stdin_archive.as_ref().map_or_else(
        || std::path::PathBuf::from(&args.archive),
        |spool| spool.path().to_path_buf(),
    );
    let mut rar = ops::open_reader(&source, args.password.password.as_deref())?;
    let damaged = ops::report_damage(&rar);
    ops::report_truncated_catalog(&rar);
    let service_truncated = ops::report_truncated_service(&rar, false) > 0;
    if !args.stdout {
        crate::progress::begin("Extracting", &format!("Extracting from {}", args.archive));
    }
    if service_truncated {
        // WinRAR extracts nothing when the file ends inside a service record
        // and reports it as a non-fatal error.
        if !args.stdout {
            // Official extraction prints the notice twice: once with the
            // opening line and once when it gives up.
            crate::ops::report_truncated_service(&rar, true);
            crate::info!("No files to extract");
        }
        return Err(error::CliError::silent(error::EXIT_WARNING));
    }
    let extracted = match ops::extract(&mut rar, &request) {
        Ok(extracted) => extracted,
        Err(error) => {
            if !args.stdout {
                // Close the unterminated member line before the error text.
                crate::progress::finish("All OK", false);
            }
            if error
                .message()
                .to_ascii_lowercase()
                .contains("wrong password")
            {
                let name = rar
                    .entries()
                    .find(|entry| !entry.is_dir())
                    .map(|entry| entry.name().to_string())
                    .unwrap_or_else(|| args.archive.clone());
                crate::ops::start_diagnostics();
                if !crate::output::silent() {
                    crate::conout::print_stderr(format_args!("Incorrect password for {name}\r\n"));
                }
                return Err(error::CliError::silent(error::EXIT_WRONG_PASSWORD));
            }
            if let Some((name, truncated)) = ops::checksum_failure(&error) {
                if !crate::output::silent() {
                    crate::ops::start_diagnostics();
                    crate::conout::print_stderr(format_args!("{name:<21}- checksum error\r\n"));
                    if truncated {
                        crate::conout::print_stderr(format_args!("Unexpected end of archive\r\n"));
                    }
                }
                info!("Total errors: {}", if truncated { 2 } else { 1 });
                return Err(error::CliError::silent(error::EXIT_CRC));
            }
            return Err(error);
        }
    };
    if let Some(report) = extracted {
        if misc.ntfs_compressed {
            crate::attrs::compress_extracted(report.written());
        }
        write_extract_logs(misc, &rar, args, &request.names)?;
        if !args.stdout {
            // `All OK` is a claim about the whole run: a partially failed
            // extraction must not print it (WinRAR only says it when every
            // member verified).
            let complete = report.failed_count() == 0 && report.written_count() > 0;
            crate::progress::finish("All OK", complete);
        }
        if report.failed_count() > 0 {
            let code = ops::report_member_failures(
                report
                    .failures()
                    .iter()
                    .map(|failure| (failure.name().to_string(), failure.error())),
            );
            return Err(error::CliError::silent(code));
        }
        info!("{}", extract_summary(report.written_count(), &request.dest));
        if args.delete_archive && stdin_archive.is_none() {
            common::delete_archive_set(&args.archive)?;
        }
        if report.written_count() == 0 && report.skipped_count() > 0 {
            // Every selected member was left untouched: official `Rar.exe
            // 6.23/7.23 x -o-` and `UnRAR.exe x -o-` both report "No files to
            // extract" and exit 10, whether the skip came from `-o-` or from
            // `-f`/`-u` narrowing the set down to nothing.
            return Err(error::CliError::silent(error::EXIT_NO_FILES));
        }
        ops::refused_link_exit(&report)?;
        ops::create_refused_exit(&report)?;
        ops::create_corrected_exit(&report)?;
        // A damaged header still lets the members extract; the report above
        // already explained why the exit code is 3.
        ops::finish_read(damaged)?;
    }
    Ok(())
}
