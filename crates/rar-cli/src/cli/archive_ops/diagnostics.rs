//! Archive damage/truncation diagnostics and the exit-code policy they feed.

use rar_rs::ArchiveReader;

use crate::cli::error::{CliError, CliResult};

/// Warnings and damage accumulated during one CLI run.
///
/// Values are returned from the opener and updated by the report helpers; the
/// top-level finish helpers map them to WinRAR's exit codes without any
/// process-global flags.
#[derive(Clone, Copy, Debug, Default)]
pub struct ArchiveDiagnostics {
    damaged: usize,
    /// Header errors WinRAR counts as one `t` error instead of the doubled
    /// per-member-header count.
    single_errors: usize,
    truncated_service: bool,
    truncated_catalog: bool,
}

impl ArchiveDiagnostics {
    /// Capture the truncation facts already known from an opened reader.
    pub fn from_reader(rar: &ArchiveReader) -> Self {
        Self {
            damaged: 0,
            single_errors: 0,
            truncated_service: rar.truncated_service().is_some(),
            truncated_catalog: rar.catalog_truncated(),
        }
    }

    /// Merge diagnostics from another opened archive in the same run.
    pub fn absorb(&mut self, other: Self) {
        self.damaged = self.damaged.saturating_add(other.damaged);
        self.single_errors = self.single_errors.saturating_add(other.single_errors);
        self.truncated_service |= other.truncated_service;
        self.truncated_catalog |= other.truncated_catalog;
    }

    pub fn add_damaged(&mut self, count: usize) {
        self.damaged = self.damaged.saturating_add(count);
    }

    pub fn add_single_errors(&mut self, count: usize) {
        self.single_errors = self.single_errors.saturating_add(count);
    }

    pub fn damaged(&self) -> usize {
        self.damaged + self.single_errors
    }

    pub fn service_truncated(&self) -> bool {
        self.truncated_service
    }

    /// Finish a read command that already printed its results: damage is a
    /// warning (exit 3) and truncation is a non-fatal error (exit 1).
    pub fn finish_read(&self) -> CliResult<()> {
        if self.truncated_service || self.truncated_catalog {
            return Err(CliError::silent(crate::cli::error::EXIT_WARNING));
        }
        if self.damaged == 0 && self.single_errors == 0 {
            return Ok(());
        }
        Err(CliError::silent(crate::cli::error::EXIT_CRC))
    }

    /// Finish `t`: official counts two extra errors per damaged header, and
    /// one for a trailing corrupt header / damaged legacy end block.
    pub fn finish_test(&self) -> CliResult<()> {
        if self.damaged == 0 && self.single_errors == 0 {
            return Ok(());
        }
        println!("Total errors: {}", self.damaged * 2 + self.single_errors);
        Err(CliError::silent(crate::cli::error::EXIT_CRC))
    }
}

/// Print WinRAR's service-truncation notice and remember it for the exit
/// code. Returns 1 when a notice was printed (or suppressed by `-inul`).
pub fn report_truncated_service(
    rar: &ArchiveReader,
    final_notice: bool,
    diagnostics: &mut ArchiveDiagnostics,
) -> usize {
    let Some(name) = rar.truncated_service() else {
        return 0;
    };
    diagnostics.truncated_service = true;
    if crate::cli::output::SILENT.load(std::sync::atomic::Ordering::Relaxed) {
        return 1;
    }
    crate::cli::archive_ops::start_diagnostics();
    crate::cli::conout::print_stderr(format_args!("Unexpected end of archive\r\n"));
    if final_notice {
        // The official notice ends without a newline; the next message is
        // expected to continue the line.
        crate::cli::conout::print_stderr(format_args!("Truncated at the service block: {name}"));
    } else {
        crate::cli::conout::print_stderr(format_args!(
            "Truncated at the service block: {name}\r\n"
        ));
    }
    1
}

/// Print WinRAR's `Unexpected end of archive` notice for a truncated catalog
/// and remember it for the exit code. Returns 1 when a notice was printed (or
/// suppressed by `-inul`).
pub fn report_truncated_catalog(
    rar: &ArchiveReader,
    diagnostics: &mut ArchiveDiagnostics,
) -> usize {
    if !rar.catalog_truncated() {
        return 0;
    }
    report_truncated_notice(rar.family(), diagnostics)
}

/// The notice alone, for callers that hold an editor rather than a reader.
pub fn report_truncated_notice(
    family: rar_rs::detect::ArchiveFamily,
    diagnostics: &mut ArchiveDiagnostics,
) -> usize {
    diagnostics.truncated_catalog = true;
    if crate::cli::output::SILENT.load(std::sync::atomic::Ordering::Relaxed) {
        return 1;
    }
    crate::cli::archive_ops::start_diagnostics();
    match family {
        rar_rs::detect::ArchiveFamily::Rar5Plus => {
            crate::cli::conout::print_stderr(format_args!(
                "Unexpected end of archive\r\nUnexpected end of archive"
            ));
        }
        _ => crate::cli::conout::print_stderr(format_args!("Unexpected end of archive")),
    }
    1
}

/// Print WinRAR's damage report for corrupt headers and record the count.
pub fn report_damage(rar: &ArchiveReader, diagnostics: &mut ArchiveDiagnostics) -> usize {
    let family = rar.family();
    let damaged: Vec<String> = rar
        .entries()
        .filter(|entry| entry.damaged())
        .map(|entry| entry.name().to_string())
        .collect();
    let main_damaged = rar.main_header_damaged();
    let end_damaged = rar.end_header_damaged();
    let trailing_header_damaged = rar.trailing_header_damaged();
    if damaged.is_empty() && !main_damaged && !end_damaged && !trailing_header_damaged {
        return 0;
    }
    if trailing_header_damaged && damaged.is_empty() && !main_damaged && !end_damaged {
        diagnostics.add_single_errors(1);
        if crate::cli::output::SILENT.load(std::sync::atomic::Ordering::Relaxed) {
            return 1;
        }
        crate::cli::conout::print_stderr(format_args!("\r\n"));
        crate::cli::conout::print_stderr(format_args!("Corrupt header is found"));
        return 1;
    }
    let count = damaged.len().max(1);
    diagnostics.add_damaged(count);
    if crate::cli::output::SILENT.load(std::sync::atomic::Ordering::Relaxed) {
        // `-inul` silences every message, but the exit code still reports
        // the damage.
        return count;
    }
    let rar5 = family == rar_rs::detect::ArchiveFamily::Rar5Plus;
    if damaged.is_empty() && !main_damaged && !rar5 {
        // A corrupt RAR4 end-of-archive block: official only sets exit 3 and
        // prints nothing at all. RAR5 does print `Corrupt header is found`.
        return count;
    }
    // The report opens a new line first, like the official tool, so the
    // notice never continues the line the command was writing.
    crate::cli::conout::print_stderr(format_args!("\r\n"));
    if rar5 {
        // The end-of-archive case prints this line alone, with no trailing
        // newline, exactly like official.
        if damaged.is_empty() && !main_damaged {
            crate::cli::conout::print_stderr(format_args!("Corrupt header is found"));
        } else {
            crate::cli::conout::print_stderr(format_args!("Corrupt header is found\r\n"));
        }
    }
    if main_damaged {
        crate::cli::conout::print_stderr(format_args!("Main archive header is corrupt"));
        return count;
    }
    // An empty list reaches here only for a corrupt RAR5 end-of-archive block,
    // whose notice is the `Corrupt header is found` line printed above.
    let last = damaged.len().saturating_sub(1);
    for (index, name) in damaged.iter().enumerate() {
        if index < last {
            crate::cli::conout::print_stderr(format_args!(
                "{name} - the file header is corrupt\r\n"
            ));
        } else {
            crate::cli::conout::print_stderr(format_args!("{name} - the file header is corrupt"));
        }
    }
    count
}

/// Refuse to rewrite a damaged archive, like WinRAR's update and append
/// commands: the damage report first, then `Corrupt archive - use 'Repair'
/// command` and `Program aborted` (exit 3). The archive is left untouched.
#[allow(dead_code)] // `unrar` has no command that rewrites an archive
pub fn refuse_damaged(rar: &ArchiveReader) -> CliResult<()> {
    let mut diagnostics = ArchiveDiagnostics::default();
    if report_damage(rar, &mut diagnostics) == 0 {
        return Ok(());
    }
    eprintln!("Corrupt archive - use 'Repair' command");
    crate::info!("Program aborted");
    Err(CliError::silent(crate::cli::error::EXIT_CRC))
}
