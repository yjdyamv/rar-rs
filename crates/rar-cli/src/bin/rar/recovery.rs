//! Lock, recovery records, recovery volumes, repair and rebuild.

use crate::args::{ArchiveArgs, RecoveryArgs, RecoveryVolumesArgs};
use crate::edit::open_editor;
use crate::edit::open_editor_or;
use crate::error;
use crate::error::CliError;
use crate::error::CliResult;
use crate::info;
use crate::list::is_rar4_file;
use crate::output;
/// Lock the archive (like `rar k`).
pub(crate) fn cmd_lock(args: &ArchiveArgs) -> CliResult<()> {
    let mut editor = open_editor(&args.archive, args.password.password.as_deref())
        .map_err(|e| e.context("open"))?;
    editor
        .lock()
        .map_err(|e| CliError::from(e).context("lock"))?;
    info!("Locked {archive}", archive = args.archive);
    Ok(())
}

/// Add an inline recovery record (like `rar rr`).
///
/// WinRAR's `rr` ignores every requested strength — the `-rr` switch in any
/// form, a trailing argument, even a stronger record already in the archive —
/// and always writes its 3% default (measured on 6.23 and 7.23). We take the
/// 3% default but honor an explicit strength: the same forms as `a` (`-rr<N>`,
/// `-rr<N>%`, bare `-rr`) plus a trailing percent, which is our own extension.
pub(crate) fn cmd_rr(args: &RecoveryArgs) -> CliResult<()> {
    let path = std::path::Path::new(&args.archive);
    let strength = match (
        args.recovery_sectors,
        args.recovery_percent.or(args.percent),
    ) {
        (Some(_), Some(_)) => {
            return Err(
                "give the recovery strength once: -rr<N>, -rr<N>% or a trailing percent".into(),
            );
        }
        // A bare `-rr<N>` is the legacy RAR4 record's parity-sector count; the
        // formats sized by percent only (RAR5) read the same number as that
        // percent, exactly like `a` (and WinRAR).
        (Some(count), None) if crate::list::is_rar4_file(path) => (count, None),
        (Some(percent), None) => {
            let percent = u8::try_from(percent)
                .ok()
                .filter(|value| *value <= 100)
                .ok_or_else(|| {
                    error::CliError::from(format!("invalid recovery percent: -rr{percent}"))
                })?;
            (0, Some(percent))
        }
        (None, Some(percent)) => (0, Some(percent)),
        // WinRAR's default strength.
        (None, None) => (0, Some(3)),
    };
    let (label, plan) = match strength {
        (count, None) => (
            format!("{count} parity sectors"),
            rar_rs::EditPlan::new().set_recovery_sectors(count),
        ),
        (_, Some(percent)) => (
            format!("{percent}%"),
            rar_rs::EditPlan::new().set_recovery(percent),
        ),
    };
    // A set with a missing part cannot be repacked, and official answers 10
    // (`Cannot open <name>`) rather than the generic 2.
    let mut editor = open_editor_or(
        &args.archive,
        args.password.password.as_deref(),
        crate::error::EXIT_NO_FILES,
    )?;
    editor
        .apply(plan)
        .map_err(|e| CliError::from(e).context("rr"))?;
    info!(
        "Recovery record {label} added to {archive}",
        archive = args.archive
    );
    Ok(())
}

/// Create recovery volumes for an existing multi-volume set (like
/// `rar rv[N]`): `N` is the number of `.rev` files, or `N%` the percent
/// of data volumes (default 10%). The count is capped at 10x the data
/// volume count and the `.rev` files are named with the set's padding,
/// matching WinRAR. Only the raw volume bytes are read, so encrypted
/// sets need no password.
pub(crate) fn cmd_recovery_volumes(args: &RecoveryVolumesArgs) -> CliResult<()> {
    let first = std::path::Path::new(&args.archive);
    let volumes = rar_rs::discover_volumes(first);
    let nd = volumes.len();
    if nd <= 1 {
        return Err(format!("rv: {} is not part of a multi-volume set", first.display()).into());
    }
    let spec = args.count_spec.trim();
    let rec_count = if let Some(pct) = spec.strip_suffix('%') {
        let pct: u64 = pct
            .parse()
            .map_err(|_| error::CliError::from(format!("invalid recovery percent: {spec}")))?;
        rar_rs::plan_recovery_volume_count(nd, pct)
            .map_err(|e| error::CliError::from(e).context("rv"))?
    } else {
        spec.parse::<usize>()
            .map_err(|_| error::CliError::from(format!("invalid recovery volume count: {spec}")))?
    };

    let written = rar_rs::wire::build_recovery_volumes_for_set(&volumes, rec_count)
        .map_err(|e| error::CliError::from(e).context("rv"))?;
    for path in &written {
        info!("Creating {}", path.display());
    }
    info!("{} recovery volume(s) created", written.len());
    Ok(())
}

/// Render a repair failure.
///
/// `Unsupported` from the repair entry points means "this archive has no
/// recovery record" (the RAR5 and legacy scanners both report it that way),
/// so it is printed as `repair: <message>` instead of `unsupported: …`;
/// everything else gets the operation as context. Neither branch repeats the
/// `repair: ` prefix the library used to add as well, which produced
/// `repair: RAR format error: repair: …`.
fn repair_failure(error: rar_rs::RarError) -> error::CliError {
    match error {
        rar_rs::RarError::Unsupported(message) => format!("repair: {message}").into(),
        other => error::CliError::from(other).context("repair"),
    }
}

/// Repair an archive with its inline recovery record (like `rar r`); when the
/// archive carries no record, reconstruct a fresh archive from the members
/// that still decode, like WinRAR. Writes `fixed.<name>` when damage was
/// repaired and `rebuilt.<name>` when there was no record to repair with.
pub(crate) fn cmd_repair(args: &ArchiveArgs) -> CliResult<()> {
    let archive_path = &args.archive;
    let name = std::path::Path::new(archive_path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive.rar".to_string());
    // RAR 1.3/1.4 has no recovery records and no tolerant walk. WinRAR prints
    // the reconstruct banner, refuses in one line and produces nothing; we
    // print the same lines but report the failure: a repair that produced
    // nothing is a data error, not a success (WinRAR exits 0 here).
    if crate::list::is_rar13_file(std::path::Path::new(archive_path)) {
        info!("Data recovery record not found");
        info!("Reconstructing {archive_path}");
        info!("Building rebuilt.{name}");
        eprintln!("Cannot repair archive with old format");
        info!("Done");
        return Err(error::CliError::silent(error::EXIT_CRC));
    }
    // A `-hp` archive needs the password to read its headers; `-p-` (empty)
    // means "no password".
    let password = args
        .password
        .password
        .as_deref()
        .filter(|pw| !pw.is_empty());
    let fixed_path = format!("fixed.{name}");
    // Streaming repair: bounded memory regardless of archive size; the
    // repaired archive is staged and renamed atomically by the library. A
    // legacy repair reports per sector (WinRAR's `Sector N (offsets ...)`
    // lines); the RAR5 record has no such report.
    let repaired: rar_rs::RarResult<(rar_rs::RepairOutcome, Vec<rar_rs::LegacyDamagedSector>)> =
        if is_rar4_file(std::path::Path::new(archive_path)) {
            // `-hp`: the recovery record's header is encrypted, so locating it
            // needs the archive password (the protected bytes are not).
            let report = match password {
                Some(password) => rar_rs::repair_legacy_archive_path_with_password(
                    archive_path,
                    &fixed_path,
                    password,
                ),
                None => rar_rs::repair_legacy_archive_path(archive_path, &fixed_path),
            };
            report.map(|report| {
                let outcome = if report.repaired {
                    rar_rs::RepairOutcome::Repaired
                } else {
                    rar_rs::RepairOutcome::Intact
                };
                (outcome, report.sectors)
            })
        } else {
            rar_rs::repair_archive_path_report(
                std::path::Path::new(archive_path),
                std::path::Path::new(&fixed_path),
            )
            .map(|outcome| (outcome, Vec::new()))
        };
    match repaired {
        Ok((rar_rs::RepairOutcome::Repaired, sectors)) => {
            report_sectors(&sectors);
            // The official tool refuses an obviously truncated archive with a
            // clear error; validate the repaired bytes with our own reader. A
            // `-hp` archive must be opened with its password, or the open
            // fails before we even reach the members.
            let mut options = rar_rs::OpenOptions::new();
            if let Some(pw) = password {
                options = options.password(pw);
            }
            if let Err(e) = rar_rs::ArchiveReader::open_with(&fixed_path, options) {
                let _ = std::fs::remove_file(&fixed_path);
                return Err(
                    error::CliError::from(e).context("repair produced an unreadable archive")
                );
            }
            info!("Repaired {archive_path} -> {fixed_path}");
            Ok(())
        }
        // The members are intact but the record that protects them is not: the
        // archive kept its data and lost its protection. WinRAR reports this and
        // exits 3 rather than calling the archive healthy, and so do we — an `r`
        // that says "All OK" here would leave the user thinking the archive is
        // still protected when it can no longer be repaired.
        Ok((rar_rs::RepairOutcome::RecordDamaged, _)) => {
            eprintln!("Recovery record is damaged; the archive can no longer be repaired");
            Err(error::CliError::silent(error::EXIT_CRC))
        }
        // Nothing rebuilt: either the archive is intact, or it is damaged
        // where the record cannot reach (WinRAR reports the sector and offers
        // a structural rebuild instead of calling the archive healthy).
        Ok((rar_rs::RepairOutcome::Intact, sectors)) if sectors.is_empty() => {
            info!("All OK");
            Ok(())
        }
        Ok((rar_rs::RepairOutcome::Intact, sectors)) => {
            report_sectors(&sectors);
            // WinRAR asks before rebuilding the structure, and rebuilds when it
            // cannot ask (`-idq`, no console). A declined or unreadable answer
            // leaves only the report.
            let rebuild = if output::interactive() && !output::quiet() {
                output::confirm("Reconstruct archive structure ? [Y]es, [N]o ") == Some(true)
            } else {
                true
            };
            if rebuild {
                reconstruct(std::path::Path::new(archive_path), &name, password, None)?;
            }
            // The record could not repair the damage: this is a data error even
            // when the rebuild succeeded (WinRAR exits 3 here).
            Err(error::CliError::silent(error::EXIT_CRC))
        }
        // Nothing to repair *with*: rebuild from the members that still
        // decode, the way WinRAR does.
        Err(rar_rs::RarError::Unsupported(_)) => reconstruct(
            std::path::Path::new(archive_path),
            &name,
            password,
            Some("Data recovery record not found"),
        ),
        Err(other) => Err(repair_failure(other)),
    }
}

/// WinRAR's per-sector diagnosis: `Sector 5 (offsets A00...C00) damaged -
/// data recovered`, where the offsets are the damaged sector's byte range in
/// hexadecimal.
fn report_sectors(sectors: &[rar_rs::LegacyDamagedSector]) {
    for sector in sectors {
        let outcome = if sector.recovered {
            "data recovered"
        } else {
            "cannot recover data"
        };
        info!(
            "Sector {} (offsets {:X}...{:X}) damaged - {outcome}",
            sector.index,
            sector.offset,
            sector.offset + 512
        );
    }
}

/// `rar r`'s rebuild fallback: decode every member, keep only the ones that
/// verify, and write them into `rebuilt.<name>`, like WinRAR. `reason` is an
/// optional banner's first line — WinRAR's `Data recovery record not found`
/// — omitted when the caller already reported why it is rebuilding.
fn reconstruct(
    archive: &std::path::Path,
    name: &str,
    password: Option<&str>,
    reason: Option<&str>,
) -> CliResult<()> {
    let rebuilt = format!("rebuilt.{name}");
    if let Some(reason) = reason {
        info!("{reason}");
    }
    info!("Reconstructing {}", archive.display());
    info!("Building {rebuilt}");
    let report = match password {
        Some(password) => {
            rar_rs::reconstruct_archive_path_with_password(archive, &rebuilt, password)
        }
        None => rar_rs::reconstruct_archive_path(archive, &rebuilt),
    }
    .map_err(|e| error::CliError::from(e).context("reconstruct"))?;
    for member in report.recovered() {
        info!("Found  {member}");
    }
    for member in report.dropped() {
        info!("{member} - the member is damaged and was skipped");
    }
    if report.skipped_damage() {
        info!("Corrupt headers were found; members with unreadable headers were skipped");
    }
    info!("Done");
    // The exit code reports what happened, not which container it happened in:
    // a member that could not be salvaged is a data error. WinRAR answers 3
    // for a RAR5 header glitch but 0 for the same loss in a legacy archive —
    // a container fork we deliberately do not copy.
    if report.skipped_damage() || !report.dropped().is_empty() {
        Err(error::CliError::silent(error::EXIT_CRC))
    } else {
        Ok(())
    }
}

/// Rebuild missing volumes from the `.rev` recovery volumes (like `rar rc`).
pub(crate) fn cmd_rebuild_volumes(args: &ArchiveArgs) -> CliResult<()> {
    let first = &args.archive;
    let rebuilt = rar_rs::rebuild_missing_volumes(std::path::Path::new(first))
        .map_err(|e| CliError::from(e).context("rc"))?;
    if rebuilt.is_empty() {
        info!("All volumes present");
    } else {
        for path in &rebuilt {
            info!("Rebuilt {}", path.display());
        }
    }
    Ok(())
}
