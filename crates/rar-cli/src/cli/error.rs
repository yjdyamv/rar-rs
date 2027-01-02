//! CLI error type carrying the process exit code.
//!
//! Both binaries print the message and exit with the code from the library's
//! [`rar_rs::ErrorCode`] where one is available, so scripts can distinguish a
//! wrong password from a CRC failure or a locked archive instead of seeing
//! every failure as exit 1.

// The exit-code table below is the documented WinRAR contract; several codes
// are not emitted yet (no path distinguishes them), so the unused ones are
// kept for reference rather than deleted.
#![allow(dead_code)]

use std::fmt;

use clap::FromArgMatches;
use clap::error::ErrorKind;
use rar_rs::{ErrorCode, RarError};

/// WinRAR-compatible process exit codes.
pub const EXIT_SUCCESS: i32 = 0;
pub const EXIT_WARNING: i32 = 1;
pub const EXIT_FATAL: i32 = 2;
pub const EXIT_CRC: i32 = 3;
pub const EXIT_LOCKED: i32 = 4;
pub const EXIT_WRITE: i32 = 5;
pub const EXIT_OPEN: i32 = 6;
pub const EXIT_BAD_COMMAND: i32 = 7;
pub const EXIT_MEMORY: i32 = 8;
pub const EXIT_CREATE: i32 = 9;
pub const EXIT_NO_FILES: i32 = 10;
pub const EXIT_WRONG_PASSWORD: i32 = 11;
/// A password is required but none was supplied (WinRAR 7.30 exits 12 here,
/// distinct from the wrong-password code 11).
pub const EXIT_PASSWORD_REQUIRED: i32 = 12;
/// The file is not a RAR archive at all (official 7.30: "Bad archive", 13).
pub const EXIT_BAD_ARCHIVE: i32 = 13;
pub const EXIT_DELETE: i32 = 14;
pub const EXIT_TIMEOUT: i32 = 15;
pub const EXIT_USER_BREAK: i32 = 255;

/// Where a failure happened; the one place that knows how the site changes
/// WinRAR's exit code (a denied open is 6 for read/edit commands and 9 for
/// create/update commands, an open-time non-archive is 13, ...).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureSite {
    Default,
    OpenRead,
    OpenCreate,
}

/// Structured archive-open failure retained alongside the user-facing text so
/// callers do not have to parse messages to tell "not RAR archive" from
/// "Bad archive".
#[derive(Debug, Clone, PartialEq, Eq)]
enum ArchiveFailure {
    NotRarArchive(String),
    BadArchive(String),
}

/// Which WinRAR resource-limit refusal a [`CliError`] carries: both report
/// exit 15 with a dedicated diagnostic, but with different wording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResourceLimitKind {
    DiskWrite,
    MemoryUsage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResourceLimit {
    kind: ResourceLimitKind,
    limit: u64,
    current: u64,
}

/// A user-facing failure together with the process exit code it maps to.
#[derive(Debug)]
pub struct CliError {
    message: String,
    exit_code: i32,
    missing_volume_member: Option<String>,
    resource_limit: Option<ResourceLimit>,
    /// Set when the command site must not reclassify the exit code (for
    /// example a `-z<file>` open error inside a create stays exit 6).
    fixed_code: bool,
    archive_failure: Option<ArchiveFailure>,
}

pub type CliResult<T> = Result<T, CliError>;

impl CliError {
    /// A generic fatal error (exit 2), the fallback for unclassified failures.
    pub fn fatal(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            exit_code: EXIT_FATAL,
            missing_volume_member: None,
            resource_limit: None,
            fixed_code: false,
            archive_failure: None,
        }
    }

    /// An error with an explicit exit code.
    pub fn with_code(message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            message: message.into(),
            exit_code,
            missing_volume_member: None,
            resource_limit: None,
            fixed_code: false,
            archive_failure: None,
        }
    }

    /// An explicit exit code that later command-site reclassification must
    /// preserve.
    pub fn with_fixed_code(message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            message: message.into(),
            exit_code,
            missing_volume_member: None,
            resource_limit: None,
            fixed_code: true,
            archive_failure: None,
        }
    }

    /// A non-RAR input: `"{path} is not RAR archive"`, exit 10, for read/test/
    /// print commands whose suffix is not `.rar`.
    pub fn not_rar_archive(path: &std::path::Path) -> Self {
        let label = path.display().to_string();
        Self {
            message: format!("{label} is not RAR archive"),
            exit_code: EXIT_NO_FILES,
            missing_volume_member: None,
            resource_limit: None,
            fixed_code: false,
            archive_failure: Some(ArchiveFailure::NotRarArchive(label)),
        }
    }

    /// A corrupt archive input: `"Bad archive {path}"`, exit 13.
    pub fn bad_archive(path: &std::path::Path) -> Self {
        let label = path.display().to_string();
        Self {
            message: format!("Bad archive {label}"),
            exit_code: EXIT_BAD_ARCHIVE,
            missing_volume_member: None,
            resource_limit: None,
            fixed_code: false,
            archive_failure: Some(ArchiveFailure::BadArchive(label)),
        }
    }

    /// Whether this error is a classified archive-open failure.
    pub fn is_archive_failure(&self) -> bool {
        self.archive_failure.is_some()
    }

    /// Whether this error is the non-RAR `"is not RAR archive"` outcome.
    pub fn is_not_rar_archive(&self) -> bool {
        matches!(self.archive_failure, Some(ArchiveFailure::NotRarArchive(_)))
    }

    /// The path label carried by a classified archive failure.
    pub fn archive_failure_path(&self) -> Option<&str> {
        self.archive_failure.as_ref().map(|failure| match failure {
            ArchiveFailure::NotRarArchive(path) | ArchiveFailure::BadArchive(path) => path.as_str(),
        })
    }

    /// An exit-code-only outcome: the caller already reported the human
    /// message (stdout summary), so the top-level handler prints nothing.
    pub fn silent(exit_code: i32) -> Self {
        Self {
            message: String::new(),
            exit_code,
            missing_volume_member: None,
            resource_limit: None,
            fixed_code: false,
            archive_failure: None,
        }
    }

    /// A WinRAR `-limd` refusal: exit 15 and a dedicated diagnostic printed by
    /// the top-level handler (without a generic `rar:`/`unrar:` prefix).
    pub fn disk_write_limit_error(limit: u64, current: u64) -> Self {
        Self {
            message: String::new(),
            exit_code: EXIT_TIMEOUT,
            missing_volume_member: None,
            resource_limit: Some(ResourceLimit {
                kind: ResourceLimitKind::DiskWrite,
                limit,
                current,
            }),
            fixed_code: false,
            archive_failure: None,
        }
    }

    /// A WinRAR `-limm` refusal: exit 15 and a dedicated diagnostic printed
    /// by the top-level handler (without a generic `rar:`/`unrar:` prefix).
    pub fn memory_usage_limit_error(limit: u64, current: u64) -> Self {
        Self {
            message: String::new(),
            exit_code: EXIT_TIMEOUT,
            missing_volume_member: None,
            resource_limit: Some(ResourceLimit {
                kind: ResourceLimitKind::MemoryUsage,
                limit,
                current,
            }),
            fixed_code: false,
            archive_failure: None,
        }
    }

    /// Prefix the message with operation context while keeping the code, e.g.
    /// `extract a.bin: <mismatch>`.
    #[must_use]
    pub fn context(mut self, context: impl AsRef<str>) -> Self {
        // WinRAR prints a bad container as just `ERROR: Bad archive <name>`;
        // the opener already formatted it, so a command-level "open:" prefix
        // would only diverge from the official wording.
        if self.exit_code == EXIT_BAD_ARCHIVE && self.message.starts_with("Bad archive ") {
            return self;
        }
        // A silent error already explained itself on stderr (or has nothing
        // to add): a bare `open: ` prefix would be noise.
        if self.message.is_empty() {
            return self;
        }
        self.message = format!("{}: {}", context.as_ref(), self.message);
        self
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn exit_code(&self) -> i32 {
        self.exit_code
    }

    pub fn missing_volume_member(&self) -> Option<&str> {
        self.missing_volume_member.as_deref()
    }

    pub fn disk_write_limit(&self) -> Option<(u64, u64)> {
        self.resource_limit
            .filter(|limit| limit.kind == ResourceLimitKind::DiskWrite)
            .map(|limit| (limit.limit, limit.current))
    }

    pub fn memory_usage_limit(&self) -> Option<(u64, u64)> {
        self.resource_limit
            .filter(|limit| limit.kind == ResourceLimitKind::MemoryUsage)
            .map(|limit| (limit.limit, limit.current))
    }
}

/// Print WinRAR's `-limd` diagnostic without a program-name prefix and flush
/// both streams before the process exits. Callers that support `-ilog` append
/// the same text to the log separately.
pub fn report_disk_write_limit(limit: u64, current: u64) {
    if !crate::cli::output::silent() {
        crate::cli::conout::print_stderr(format_args!(
            "\r\nDisk write limit exceeded. Allowed {limit} bytes, current {current} bytes."
        ));
    }
    flush_streams();
}

/// Print WinRAR's `-limm` diagnostic without a program-name prefix and flush
/// both streams before the process exits.
pub fn report_memory_usage_limit(limit: u64, current: u64) {
    if !crate::cli::output::silent() {
        crate::cli::conout::print_stderr(format_args!(
            "\r\nMemory usage limit exceeded. Allowed {limit} bytes, current {current} bytes."
        ));
    }
    flush_streams();
}

fn flush_streams() {
    use std::io::Write as _;
    let _ = std::io::stderr().flush();
    let _ = std::io::stdout().flush();
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

impl From<String> for CliError {
    fn from(message: String) -> Self {
        Self::fatal(message)
    }
}

impl From<&str> for CliError {
    fn from(message: &str) -> Self {
        Self::fatal(message.to_string())
    }
}

impl From<std::io::Error> for CliError {
    fn from(error: std::io::Error) -> Self {
        if error.kind() == std::io::ErrorKind::BrokenPipe {
            // `rar p big.rar | head` is a normal way to stop reading; official
            // tools exit 0 without a diagnostic.
            return Self::silent(0);
        }
        Self::fatal(error.to_string())
    }
}

impl CliError {
    /// Map a library error at a known command boundary. `OpenRead` applies the
    /// archive-open table (missing file 10, denied 6, non-archive 13);
    /// `OpenCreate` uses 9 for a denied/shared open; everything else keeps the
    /// stable `ErrorCode` table.
    pub fn from_rar(error: RarError, site: FailureSite) -> Self {
        if let Some((limit, current)) = error.disk_write_limit() {
            return Self::disk_write_limit_error(limit, current);
        }
        if let Some((limit, current)) = error.memory_usage_limit() {
            return Self::memory_usage_limit_error(limit, current);
        }
        if let Some(io) = error.io_error()
            && io.kind() == std::io::ErrorKind::BrokenPipe
        {
            return Self::silent(0);
        }
        let missing_volume_member = error.missing_volume_member().map(str::to_owned);
        let mut out = match site {
            FailureSite::OpenCreate
                if error.io_error().is_some_and(open_denied)
                    || error.code() == ErrorCode::MissingVolume =>
            {
                Self::with_code(error.to_string(), EXIT_CREATE)
            }
            FailureSite::OpenRead
                if error
                    .io_error()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
            {
                Self::with_code(error.to_string(), EXIT_NO_FILES)
            }
            FailureSite::OpenRead if error.io_error().is_some_and(open_denied) => {
                Self::with_code(error.to_string(), EXIT_OPEN)
            }
            FailureSite::OpenRead | FailureSite::OpenCreate
                if matches!(error, RarError::Format(_)) =>
            {
                Self::with_code(error.to_string(), EXIT_BAD_ARCHIVE)
            }
            _ => Self {
                exit_code: exit_code_for(error.code()),
                message: error.to_string(),
                missing_volume_member: None,
                resource_limit: None,
                fixed_code: false,
                archive_failure: None,
            },
        };
        if out.missing_volume_member.is_none() {
            out.missing_volume_member = missing_volume_member;
        }
        out
    }

    /// Reclassify an already-mapped error for a create/update command: an
    /// "Open error" (6) is WinRAR's create error (9) there.
    pub fn at_site(mut self, site: FailureSite) -> Self {
        if site == FailureSite::OpenCreate && self.exit_code == EXIT_OPEN && !self.fixed_code {
            self.exit_code = EXIT_CREATE;
        }
        self
    }
}

impl From<RarError> for CliError {
    fn from(error: RarError) -> Self {
        Self::from_rar(error, FailureSite::Default)
    }
}

/// Map a library error category onto the WinRAR-compatible exit code.
pub fn exit_code_for(code: ErrorCode) -> i32 {
    match code {
        ErrorCode::WrongPassword => EXIT_WRONG_PASSWORD,
        // An encrypted archive opened with no `-p` (no interactive prompt to
        // answer): WinRAR 7.30 exits 12, not 11.
        ErrorCode::Encrypted => EXIT_PASSWORD_REQUIRED,
        ErrorCode::CrcMismatch | ErrorCode::HashMismatch => EXIT_CRC,
        ErrorCode::ArchiveLocked => EXIT_LOCKED,
        ErrorCode::Cancelled => EXIT_USER_BREAK,
        ErrorCode::InvalidOption => EXIT_BAD_COMMAND,
        ErrorCode::MemberNotFound | ErrorCode::AmbiguousMember => EXIT_NO_FILES,
        ErrorCode::Create => EXIT_CREATE,
        ErrorCode::LimitExceeded => EXIT_MEMORY,
        ErrorCode::MissingVolume => EXIT_OPEN,
        ErrorCode::NoRecoveryRecord => EXIT_FATAL,
        ErrorCode::Format
        | ErrorCode::InvalidState
        | ErrorCode::Unsupported
        | ErrorCode::Security
        | ErrorCode::StaleEntryId
        | ErrorCode::Io => EXIT_FATAL,
        // `ErrorCode` is `#[non_exhaustive]`: future categories fall back to a
        // generic fatal error until they get a dedicated code here.
        _ => EXIT_FATAL,
    }
}

/// Whether an open failed because this process may not touch the archive:
/// a denied ACL (`PermissionDenied`) or another program holding it without
/// read sharing. Windows reports the latter as `ERROR_SHARING_VIOLATION`
/// (32), whose `ErrorKind` is not `PermissionDenied`, so the raw code is
/// checked there too. On Unix 32 is `EPIPE`, not a denied open.
fn open_denied(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::PermissionDenied
        || (cfg!(windows) && error.raw_os_error() == Some(32))
}

fn print_clap_error(error: &clap::Error) {
    match error.kind() {
        ErrorKind::DisplayHelp
        | ErrorKind::DisplayVersion
        | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
            let _ = error.print();
        }
        _ => {
            let rendered = error.render().to_string();
            let text = crate::cli::help::translate_cli_text(&rendered);
            if error.use_stderr() {
                eprint!("{text}");
            } else {
                print!("{text}");
            }
        }
    }
}

/// Parse a clap command line, matching WinRAR's exit codes: help and version
/// print and exit 0, while any other command-line error (an unknown switch,
/// a missing value) exits 7 (`EXIT_BAD_COMMAND`). Clap's own default for a
/// parse error is 2; official 7.30 exits 7 for `-j` / `--verbose`.
pub fn parse_args<T: FromArgMatches>(
    args: impl IntoIterator<Item = String>,
    mut command: clap::Command,
) -> T {
    let mut matches = match command.try_get_matches_from_mut(args) {
        Ok(matches) => matches,
        Err(error) => {
            let code = match error.kind() {
                ErrorKind::DisplayHelp
                | ErrorKind::DisplayVersion
                | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => EXIT_SUCCESS,
                _ => EXIT_BAD_COMMAND,
            };
            print_clap_error(&error);
            std::process::exit(code);
        }
    };
    match T::from_arg_matches_mut(&mut matches) {
        Ok(parsed) => parsed,
        Err(error) => {
            let code = match error.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => EXIT_SUCCESS,
                _ => EXIT_BAD_COMMAND,
            };
            print_clap_error(&error);
            std::process::exit(code);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_categories_map_to_distinct_exit_codes() {
        assert_eq!(CliError::from(RarError::WrongPassword).exit_code(), 11);
        assert_eq!(CliError::from(RarError::crc(1, 2, "x")).exit_code(), 3);
        assert_eq!(CliError::from(RarError::ArchiveLocked).exit_code(), 4);
        assert_eq!(CliError::from(RarError::Cancelled).exit_code(), 255);
        assert_eq!(CliError::from(RarError::invalid_option("x")).exit_code(), 7);
        assert_eq!(
            CliError::from(RarError::member_not_found("x")).exit_code(),
            10
        );
        assert_eq!(CliError::from(RarError::format("x")).exit_code(), 2);
    }

    #[test]
    fn archive_failures_keep_a_typed_classification() {
        let not_rar = CliError::not_rar_archive(std::path::Path::new("bad.txt"));
        assert_eq!(not_rar.exit_code(), EXIT_NO_FILES);
        assert!(not_rar.is_not_rar_archive());
        assert!(not_rar.is_archive_failure());
        assert_eq!(not_rar.archive_failure_path(), Some("bad.txt"));

        let bad = CliError::bad_archive(std::path::Path::new("bad.rar"));
        assert_eq!(bad.exit_code(), EXIT_BAD_ARCHIVE);
        assert!(!bad.is_not_rar_archive());
        assert!(bad.is_archive_failure());
        assert_eq!(bad.archive_failure_path(), Some("bad.rar"));

        let generic = CliError::with_code("Bad archive bad.rar", EXIT_BAD_ARCHIVE);
        assert!(!generic.is_archive_failure());
    }

    #[test]
    fn context_keeps_the_code_and_prefixes_the_message() {
        let error = CliError::from(RarError::WrongPassword).context("extract a.bin");
        assert_eq!(error.exit_code(), 11);
        assert!(error.message().starts_with("extract a.bin: "));
    }

    #[test]
    fn a_missing_archive_is_no_files_and_a_denied_one_is_open_error() {
        let missing = RarError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no such file",
        ));
        assert_eq!(
            CliError::from_rar(missing, FailureSite::OpenRead).exit_code(),
            EXIT_NO_FILES
        );

        // A locked or ACL-blocked archive: official answers "Open error" (6)
        // for reads, so the generic fatal code would be wrong here. On
        // Windows the sharing violation arrives as raw code 32, not as a
        // permission kind; on Unix that code is EPIPE.
        let mut denied = vec![std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        )];
        if cfg!(windows) {
            denied.push(std::io::Error::from_raw_os_error(32));
        }
        for denied in denied {
            assert_eq!(
                CliError::from_rar(RarError::Io(denied), FailureSite::OpenRead).exit_code(),
                EXIT_OPEN
            );
        }

        // Anything else keeps the generic fatal code.
        let other = RarError::Io(std::io::Error::other("boom"));
        assert_eq!(
            CliError::from_rar(other, FailureSite::OpenRead).exit_code(),
            EXIT_FATAL
        );
    }

    #[test]
    fn create_site_retags_open_error_as_create_error() {
        let denied = CliError::with_code("Cannot open", EXIT_OPEN);
        assert_eq!(
            denied.at_site(FailureSite::OpenCreate).exit_code(),
            EXIT_CREATE
        );
        let missing_volume = RarError::missing_volume("a", "missing part");
        assert_eq!(
            CliError::from_rar(missing_volume, FailureSite::OpenCreate).exit_code(),
            EXIT_CREATE
        );
    }
}
