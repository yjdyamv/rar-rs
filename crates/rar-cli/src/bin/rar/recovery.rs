//! Lock, recovery records, recovery volumes, repair and rebuild.

use crate::args::{ArchiveArgs, RecoveryArgs, RecoveryVolumesArgs, RepairArgs};
use crate::error;
use crate::error::CliError;
use crate::error::CliResult;
use crate::output;
use crate::runtime::CliContext;
use rar_cli::info;

/// Lock the archive (like `rar k`).
pub(crate) fn cmd_lock(args: &ArchiveArgs, ctx: &CliContext) -> CliResult<()> {
    let resolved_archive = crate::archive_ops::resolve_archive_path(&args.archive);
    let Some(mut editor) = crate::edit::open_editor_or_optional(
        &resolved_archive,
        args.password.password.as_deref(),
        error::EXIT_NO_FILES,
        ctx,
    )?
    else {
        return Ok(());
    };
    // Official `rar k` on an already-locked archive fails with exit 4
    // (`Locked archive`); the library call itself stays idempotent.
    if editor
        .is_locked()
        .map_err(|e| CliError::from(e).context("lock"))?
    {
        return Err(CliError::with_code("Locked archive", error::EXIT_LOCKED));
    }
    editor
        .lock()
        .map_err(|e| CliError::from(e).context("lock"))?;
    info!("Locked {archive}", archive = resolved_archive);
    Ok(())
}

/// Add an inline recovery record (like `rar rr`).
///
/// WinRAR's `rr` ignores every requested strength — the `-rr` switch in any
/// form, a trailing argument, even a stronger record already in the archive —
/// and always writes its 3% default (measured on 6.23 and 7.30). We take the
/// 3% default but honor an explicit strength: the same forms as `a` (`-rr<N>`,
/// `-rr<N>%`, bare `-rr`) plus a trailing percent, which is our own extension.
pub(crate) fn cmd_rr(args: &RecoveryArgs, ctx: &CliContext) -> CliResult<()> {
    let resolved_archive = crate::archive_ops::resolve_archive_path(&args.archive);
    let path = std::path::Path::new(&resolved_archive);
    // Our trailing-strength extension: `20` or `20%`. WinRAR treats an
    // unrecognized trailing token as ignored, so a malformed one falls back
    // to the default instead of failing the command.
    let trailing = args
        .percent
        .as_deref()
        .and_then(|spec| spec.strip_suffix('%').unwrap_or(spec).parse::<u8>().ok());
    let rar4 = crate::list::is_rar4_file(path);
    // Conflicting strength spellings prefer the percent form, like `a`.
    let (label, plan) = if rar4 {
        if let Some(count) = args.recovery_sectors {
            let plan = if count == 0 {
                rar_rs::EditPlan::new().set_recovery(0)
            } else {
                rar_rs::EditPlan::new().set_recovery_sectors(count)
            };
            (format!("{count} parity sectors"), plan)
        } else {
            let percent = args.recovery_percent.or(trailing).unwrap_or(3);
            (
                format!("{percent}%"),
                rar_rs::EditPlan::new().set_recovery(percent),
            )
        }
    } else {
        let percent = if let Some(percent) = args.recovery_percent {
            percent
        } else if let Some(sectors) = args.recovery_sectors {
            u8::try_from(sectors).map_err(|_| {
                error::CliError::from(format!("invalid recovery percent: -rr{sectors}"))
            })?
        } else {
            trailing.unwrap_or(3)
        };
        (
            format!("{percent}%"),
            rar_rs::EditPlan::new().set_recovery(percent),
        )
    };
    // A set with a missing part cannot be repacked, and official answers 10
    // (`Cannot open <name>`) rather than the generic 2.
    let Some(mut editor) = crate::edit::open_editor_or_optional(
        &resolved_archive,
        args.password.password.as_deref(),
        crate::error::EXIT_NO_FILES,
        ctx,
    )?
    else {
        return Ok(());
    };
    editor
        .apply(plan)
        .map_err(|e| CliError::from(e).context("rr"))?;
    info!(
        "Recovery record {label} added to {archive}",
        archive = resolved_archive
    );
    Ok(())
}

enum RecoveryInput {
    Archive,
    DamagedRar5Header,
    NotArchive,
}

/// Only `rc` can use a RAR5 signature without a valid main header: REV5
/// checks the raw volume bytes. An SFX still needs a validated header.
fn recovery_input(path: &std::path::Path) -> RecoveryInput {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return RecoveryInput::NotArchive;
    };
    let mut head = [0u8; 8];
    let Ok(read) = file.read(&mut head) else {
        return RecoveryInput::NotArchive;
    };
    let head = &head[..read];
    if head.starts_with(rar_rs::detect::RAR13_SIGNATURE) {
        return RecoveryInput::Archive;
    }
    match rar_rs::detect::sfx_offset_of_reader(&mut file) {
        Ok(Some(_)) => RecoveryInput::Archive,
        Ok(None) if head == rar_rs::detect::RAR5_SIGNATURE => RecoveryInput::DamagedRar5Header,
        _ => RecoveryInput::NotArchive,
    }
}

/// Create recovery volumes for an existing multi-volume set (like
/// `rar rv[N]`): `N` is the number of `.rev` files, or `N%` the percent
/// of data volumes (default 10%). The count is capped at 10x the data
/// volume count and the `.rev` files are named with the set's padding,
/// matching WinRAR. Only the raw volume bytes are read, so encrypted
/// sets need no password.
pub(crate) fn cmd_recovery_volumes(args: &RecoveryVolumesArgs) -> CliResult<()> {
    let resolved_archive = crate::archive_ops::resolve_archive_path(&args.archive);
    let first = std::path::Path::new(&resolved_archive);
    if !first.exists() {
        return Err(crate::archive_ops::missing_archive_error(first));
    }
    if !matches!(recovery_input(first), RecoveryInput::Archive) {
        crate::edit::report_bad_archive_noop(first)?;
        return Ok(());
    }
    let volumes = rar_rs::discover_volumes(first);
    let nd = volumes.len();
    if nd <= 1 {
        // WinRAR answers a single-volume (or missing) archive with a stderr
        // note and exit 0 instead of failing.
        if !output::silent() {
            crate::conout::print_stderr(format_args!("{} is not volume\r\n", first.display()));
        }
        return Ok(());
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
    error::CliError::from(error).context("repair")
}

/// The library may commit a repair before we know whether the command needs
/// `fixed.*`, `rebuilt.*`, or neither. Stage it first so only the destination
/// actually produced participates in overwrite decisions and validation.
struct RepairOutput {
    staged: std::path::PathBuf,
    mode: RepairMode,
}

struct RepairDestination {
    name: String,
    overwrite: bool,
}

enum RepairMode {
    Skip,
    Rename,
    Overwrite,
    Ask,
}

impl Drop for RepairOutput {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.staged);
    }
}

impl RepairOutput {
    fn new(args: &RepairArgs, yes: bool) -> CliResult<Self> {
        let (staged, _) = crate::temp::create_in(std::path::Path::new("."), ".repair", "tmp")?;
        let mode = match args.overwrite.as_deref() {
            Some("never") => RepairMode::Skip,
            _ if args.auto_rename => RepairMode::Rename,
            Some("always") => RepairMode::Overwrite,
            _ if yes => RepairMode::Overwrite,
            _ => RepairMode::Ask,
        };
        Ok(Self { staged, mode })
    }

    fn destination(&self, name: String) -> CliResult<Option<RepairDestination>> {
        // A dangling symlink is an occupied name too.
        let available = |path: &str| match std::fs::symlink_metadata(path) {
            Ok(_) => Ok(false),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
            Err(e) => Err(e),
        };
        if available(&name)? {
            return Ok(Some(RepairDestination {
                name,
                overwrite: matches!(self.mode, RepairMode::Overwrite),
            }));
        }
        match self.mode {
            RepairMode::Skip => return Ok(None),
            RepairMode::Overwrite => {
                return Ok(Some(RepairDestination {
                    name,
                    overwrite: true,
                }));
            }
            RepairMode::Rename => {
                let (stem, extension) = name.split_at(name.rfind('.').unwrap_or(name.len()));
                for index in 1.. {
                    let candidate = format!("{stem}({index}){extension}");
                    if available(&candidate)? {
                        return Ok(Some(RepairDestination {
                            name: candidate,
                            overwrite: false,
                        }));
                    }
                }
            }
            RepairMode::Ask => {}
        }
        loop {
            if !output::silent() {
                crate::conout::print_stderr(format_args!(
                    "Overwrite {name}?\r\n[Y]es, [N]o, [A]ll, n[E]ver, [Q]uit "
                ));
            }
            let mut answer = String::new();
            if std::io::stdin().read_line(&mut answer).unwrap_or(0) == 0 {
                crate::progress::program_aborted();
                return Err(CliError::with_code(
                    "Read error in the file stdin",
                    error::EXIT_PASSWORD_REQUIRED,
                ));
            }
            match answer.trim().to_ascii_lowercase().as_str() {
                "y" | "yes" | "a" | "all" => {
                    return Ok(Some(RepairDestination {
                        name,
                        overwrite: true,
                    }));
                }
                "n" | "no" | "e" | "never" => return Ok(None),
                "q" | "quit" => {
                    crate::progress::program_aborted();
                    return Err(CliError::silent(error::EXIT_USER_BREAK));
                }
                _ => continue,
            }
        }
    }

    fn install(&self, destination: &RepairDestination) -> CliResult<()> {
        // Never replace a name that appeared while reconstruction was running.
        if destination.overwrite {
            std::fs::rename(&self.staged, &destination.name)
        } else {
            std::fs::hard_link(&self.staged, &destination.name)
        }
        .map_err(|e| {
            CliError::with_code(
                format!("Cannot create {}: {e}", destination.name),
                error::EXIT_CREATE,
            )
        })
    }
}

/// Repair an archive with its inline recovery record (like `rar r`); when the
/// archive carries no record, reconstruct a fresh archive from the members
/// that still decode, like WinRAR. Writes `fixed.<name>` when damage was
/// repaired and `rebuilt.<name>` when there was no record to repair with.
pub(crate) fn cmd_repair(args: &RepairArgs, yes: bool, ctx: &CliContext) -> CliResult<()> {
    let resolved_archive = crate::archive_ops::resolve_archive_path(&args.source.archive);
    let archive_path = &resolved_archive;
    if !std::path::Path::new(archive_path).exists() {
        return Err(crate::archive_ops::missing_archive_error(
            std::path::Path::new(archive_path),
        ));
    }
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
        .source
        .password
        .password
        .as_deref()
        .filter(|pw| !pw.is_empty());
    let output = RepairOutput::new(args, yes)?;
    let mut options = rar_rs::RecoveryOptions::new();
    if let Some(password) = password {
        options = options.password(password);
    }
    if let Some(token) = ctx.cancel() {
        options = options.with_cancel(token.clone());
    }
    let report = match rar_rs::repair_archive_with(archive_path, &output.staged, options) {
        Ok(report) => report,
        // Nothing to repair *with*: rebuild from the members that still
        // decode, the way WinRAR does.
        Err(rar_rs::RarError::NoRecoveryRecord(_)) => {
            return reconstruct(
                std::path::Path::new(archive_path),
                &name,
                password,
                Some("Data recovery record not found"),
                &output,
                ctx,
            );
        }
        Err(other) if other.is_not_rar_archive() => {
            if !output::silent() {
                eprintln!("Unexpected end of archive");
                eprintln!("Corrupt header is found");
                eprintln!("No files found");
            }
            return Err(error::CliError::silent(error::EXIT_NO_FILES));
        }
        Err(other) => return Err(repair_failure(other)),
    };
    match report.outcome {
        rar_rs::RepairOutcome::Repaired => {
            let Some(fixed_path) = output.destination(format!("fixed.{name}"))? else {
                info!("Done");
                return Ok(());
            };
            report_sectors(&report.damaged_sectors);
            // The official tool refuses an obviously truncated archive with a
            // clear error; validate the repaired bytes with our own reader. A
            // `-hp` archive must be opened with its password, or the open
            // fails before we even reach the members.
            let mut options = rar_rs::OpenOptions::new();
            if let Some(pw) = password {
                options = options.password(pw);
            }
            if let Err(e) = rar_rs::ArchiveReader::open_with(&output.staged, options) {
                return Err(
                    error::CliError::from(e).context("repair produced an unreadable archive")
                );
            }
            output.install(&fixed_path)?;
            info!("Repaired {archive_path} -> {}", fixed_path.name);
            Ok(())
        }
        // The members are intact but the record that protects them is not: the
        // archive kept its data and lost its protection. WinRAR reports this and
        // exits 3 rather than calling the archive healthy, and so do we — an `r`
        // that says "All OK" here would leave the user thinking the archive is
        // still protected when it can no longer be repaired.
        rar_rs::RepairOutcome::RecordDamaged => {
            eprintln!("Recovery record is damaged; the archive can no longer be repaired");
            Err(error::CliError::silent(error::EXIT_CRC))
        }
        rar_rs::RepairOutcome::Intact if report.damaged_sectors.is_empty() => {
            info!("All OK");
            Ok(())
        }
        // Nothing rebuilt: damaged where the record cannot reach (WinRAR
        // reports the sector and offers a structural rebuild instead of
        // calling the archive healthy).
        rar_rs::RepairOutcome::Intact | rar_rs::RepairOutcome::Unrecoverable => {
            report_sectors(&report.damaged_sectors);
            // WinRAR asks before rebuilding the structure, and rebuilds when it
            // cannot ask (`-idq`, no console). A declined or unreadable answer
            // leaves only the report.
            let rebuild = if !yes && output::interactive() && !output::quiet() {
                output::confirm("Reconstruct archive structure ? [Y]es, [N]o ") == Some(true)
            } else {
                true
            };
            if rebuild {
                reconstruct(
                    std::path::Path::new(archive_path),
                    &name,
                    password,
                    None,
                    &output,
                    ctx,
                )?;
            }
            // The record could not repair the damage: this is a data error even
            // when the rebuild succeeded (WinRAR exits 3 here).
            Err(error::CliError::silent(error::EXIT_CRC))
        }
        _ => Err(error::CliError::from(rar_rs::RarError::invalid_state(
            "unknown repair outcome",
        ))),
    }
}

/// WinRAR's per-sector diagnosis: `Sector 5 (offsets A00...C00) damaged -
/// data recovered`, where the offsets are the damaged sector's byte range in
/// hexadecimal.
fn report_sectors(sectors: &[rar_rs::DamagedSector]) {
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
    output: &RepairOutput,
    ctx: &CliContext,
) -> CliResult<()> {
    if let Some(reason) = reason {
        info!("{reason}");
    }
    let Some(rebuilt) = output.destination(format!("rebuilt.{name}"))? else {
        info!("Done");
        return Ok(());
    };
    info!("Reconstructing {}", archive.display());
    info!("Building {}", rebuilt.name);
    let mut options = rar_rs::RecoveryOptions::new();
    if let Some(password) = password {
        options = options.password(password);
    }
    if let Some(token) = ctx.cancel() {
        options = options.with_cancel(token.clone());
    }
    let report = rar_rs::reconstruct_archive_with(archive, &output.staged, options)
        .map_err(|e| error::CliError::from(e).context("reconstruct"))?;
    output.install(&rebuilt)?;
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
pub(crate) fn cmd_rebuild_volumes(args: &ArchiveArgs, ctx: &CliContext) -> CliResult<()> {
    let resolved_archive = crate::archive_ops::resolve_archive_path(&args.archive);
    let first = std::path::Path::new(&resolved_archive);
    if !first.exists() {
        return Err(crate::archive_ops::missing_archive_error(first));
    }
    // Recovery volumes have their own signature (REV5) or a legacy
    // parity trailer, not an archive header. Let the codec validate them.
    let is_rev = first
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("rev"));
    let damaged_header = if is_rev {
        false
    } else {
        match recovery_input(first) {
            RecoveryInput::Archive => false,
            RecoveryInput::DamagedRar5Header => true,
            RecoveryInput::NotArchive => return crate::edit::report_bad_archive_noop(first),
        }
    };
    let mut options = rar_rs::RecoveryOptions::new();
    if let Some(token) = ctx.cancel() {
        options = options.with_cancel(token.clone());
    }
    match rar_rs::rebuild_missing_volumes_with(first, options) {
        Ok(rebuilt) if rebuilt.is_empty() => info!("All volumes present"),
        Ok(rebuilt) => {
            for path in &rebuilt {
                info!("Rebuilt {}", path.display());
            }
        }
        // No `.rev` set is not itself an error for a data volume.
        Err(error) if !is_rev && error.is_no_recovery_volumes() => {}
        Err(error) => return Err(CliError::from(error).context("rc")),
    }
    // RAR 7.30 reports the input header error even after a successful rebuild.
    if damaged_header {
        return Err(CliError::with_code(
            "Main archive header is corrupt",
            error::EXIT_CRC,
        ));
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn repair_ask_does_not_overwrite_a_late_destination() {
    let dir = tempfile::tempdir().unwrap();
    let staged = dir.path().join("staged");
    let target = dir.path().join("rebuilt.a.rar");
    std::fs::write(&staged, b"recovered").unwrap();
    let output = RepairOutput {
        staged,
        mode: RepairMode::Ask,
    };
    let decision = output
        .destination(target.to_str().unwrap().to_string())
        .unwrap()
        .unwrap();
    std::fs::write(&target, b"concurrent").unwrap();
    let error = output.install(&decision).unwrap_err();
    assert_eq!(error.exit_code(), error::EXIT_CREATE);
    assert_eq!(std::fs::read(target).unwrap(), b"concurrent");
    assert_eq!(std::fs::read(&output.staged).unwrap(), b"recovered");
}
