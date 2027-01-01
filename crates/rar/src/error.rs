//! Error types for RAR archive operations.
use std::fmt;
use std::io;

/// Stable, machine-readable category for a [`RarError`].
///
/// Unlike formatted error messages, these values are suitable for logs,
/// bindings, telemetry, and command-line exit-code mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorCode {
    /// Malformed archive bytes: a header, block or field the format cannot
    /// produce.
    Format,
    /// The call is invalid for the archive's current mode (writing an archive
    /// opened read-only, finishing twice, ...).
    InvalidState,
    /// An option value or combination the writer/reader refuses.
    InvalidOption,
    /// A stored CRC32 does not match the decoded bytes.
    CrcMismatch,
    /// A stored BLAKE2sp (or other file hash) does not match.
    HashMismatch,
    /// Encrypted content was reached without a usable password.
    Encrypted,
    /// The archive uses a valid RAR feature this crate does not implement.
    Unsupported,
    /// A security policy refused the operation (path escape, unsafe link,
    /// set-ID owner, ...).
    Security,
    /// A configured size, dictionary or resource limit was exceeded.
    LimitExceeded,
    /// `unique_entry` (or an extractor selector) found no such member.
    MemberNotFound,
    /// A name expected to identify one member matched several entries.
    AmbiguousMember,
    /// An [`EntryId`](crate::EntryId) came from an older catalog generation
    /// (see [`ArchiveEditor::apply`](crate::ArchiveEditor::apply)).
    StaleEntryId,
    /// The archive carries the lock bit and cannot be rewritten.
    ArchiveLocked,
    /// The caller's cancellation flag was signalled.
    Cancelled,
    /// Header-encrypted archive opened with the wrong password.
    WrongPassword,
    /// A destination file could not be created: a directory is in the way, or
    /// the host refused the name (WinRAR's exit 9).
    Create,
    /// The archive (or its recovery record) does not carry the required
    /// recovery information.
    NoRecoveryRecord,
    /// The volume set is incomplete: a member continues into a missing part.
    MissingVolume,
    /// Underlying I/O failure.
    Io,
}

impl ErrorCode {
    /// Return the stable snake-case representation of this error category.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Format => "format",
            Self::InvalidState => "invalid_state",
            Self::InvalidOption => "invalid_option",
            Self::CrcMismatch => "crc_mismatch",
            Self::HashMismatch => "hash_mismatch",
            Self::Encrypted => "encrypted",
            Self::Unsupported => "unsupported",
            Self::Security => "security",
            Self::LimitExceeded => "limit_exceeded",
            Self::MemberNotFound => "member_not_found",
            Self::AmbiguousMember => "ambiguous_member",
            Self::StaleEntryId => "stale_entry_id",
            Self::ArchiveLocked => "archive_locked",
            Self::Cancelled => "cancelled",
            Self::WrongPassword => "wrong_password",
            Self::Create => "create",
            Self::NoRecoveryRecord => "no_recovery_record",
            Self::MissingVolume => "missing_volume",
            Self::Io => "io",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Every failure this crate reports, with a structured payload where the
/// caller can act on it (compare a CRC, retry a password, name the member).
///
/// [`RarError::code`] maps a value to the stable, machine-readable
/// [`ErrorCode`] used by bindings, logs and exit-code mapping. The enum is
/// `#[non_exhaustive]`, so match with a trailing `_` arm.
#[derive(Debug)]
#[non_exhaustive]
pub enum RarError {
    /// Invalid or unexpected archive format.
    Format(String),
    /// The requested operation is not valid for the archive's current mode.
    InvalidState(String),
    /// An API option is invalid or uses an unsupported value combination.
    InvalidOption(String),
    /// CRC32 checksum mismatch.
    Crc {
        /// The CRC32 the archive stored for the member.
        expected: u32,
        /// The CRC32 computed from the decoded bytes.
        actual: u32,
        /// What was being decoded, for the error message.
        context: String,
    },
    /// BLAKE2sp (or other file hash) mismatch.
    HashMismatch {
        /// The hash the archive stored.
        expected: [u8; 32],
        /// The hash computed from the decoded bytes.
        actual: [u8; 32],
        /// What was being decoded, for the error message.
        context: String,
    },
    /// Encrypted content encountered without a password.
    Encrypted(String),
    /// Valid RAR feature not yet implemented.
    Unsupported(String),
    /// Security policy violation (path traversal, unsafe member names, etc.).
    Security(String),
    /// A configured size or resource limit was exceeded.
    LimitExceeded {
        /// The configured limit (bytes, iterations, etc.).
        limit: u64,
        /// What was being done when the limit was hit.
        context: String,
    },
    /// The total bytes written to disk during extraction would exceed the
    /// configured disk-write limit (`-limd`).
    DiskWriteLimitExceeded {
        /// The configured limit (bytes).
        limit: u64,
        /// The cumulative total that would have been reached (bytes).
        current: u64,
    },
    /// A member's decoding dictionary would exceed the configured memory
    /// usage limit (`-limm`).
    MemoryUsageLimitExceeded {
        /// The configured limit (bytes).
        limit: u64,
        /// The dictionary size the member would allocate (bytes).
        current: u64,
    },
    /// The requested member does not exist in the archive.
    MemberNotFound {
        /// The member name (or selector) that matched nothing.
        name: String,
    },
    /// A name expected to identify one member matched multiple entries.
    AmbiguousMember {
        /// The duplicate archive member name.
        name: String,
        /// Number of entries carrying `name`.
        matches: usize,
    },
    /// An opaque entry ID belongs to another or outdated archive catalog.
    StaleEntryId,
    /// The archive is locked (read-only).
    ArchiveLocked,
    /// The operation was cancelled through the caller's [`CancelToken`](crate::CancelToken).
    Cancelled,
    /// An encrypted archive was opened with the wrong password.
    WrongPassword,
    /// A destination file could not be created (a directory is in the way,
    /// or the host refused the name). Carries the ready-to-print message.
    Create(String),
    /// The archive has no usable recovery record to repair with.
    NoRecoveryRecord(String),
    /// The volume set is missing a part needed for `member`. Carries the
    /// structured member name and the ready-to-print message.
    MissingVolume {
        /// The member whose data needs the missing volume.
        member: String,
        /// Ready-to-print description.
        message: String,
    },
    /// Underlying I/O error.
    Io(io::Error),
    /// A failure annotated with the file or member it happened on.
    ///
    /// [`RarError::code`] and [`RarError::io_error`] look through the
    /// wrapper, so callers keep branching on the stable category while
    /// `Display` names the path or member.
    Context {
        /// What was being done, usually including the path (for example
        /// `open /tmp/x.rar`).
        context: String,
        /// The failure being annotated.
        source: Box<RarError>,
    },
}

/// Constructor functions: the single place that builds a [`RarError`].
///
/// Every fallible path should build its error through one of these rather
/// than a variant literal, so message style stays uniform and a future
/// change (a family prefix, a context field) lands once. Match arms and
/// `matches!` keep using the variants directly — only *construction* goes
/// through here.
///
/// Message style: lowercase, no trailing period, and a container-family
/// prefix (`"RAR4: "`, `"RAR 1.3: "`, `"RAR5: "`, `"RARVM: "`) when the site
/// is family-specific. Interpolating messages use `format!`.
impl RarError {
    /// Malformed archive bytes: a header, block or field the format cannot
    /// produce.
    pub fn format(message: impl Into<String>) -> Self {
        Self::Format(message.into())
    }

    /// The call is invalid for the archive's current mode (writing a
    /// read-only archive, finishing twice, ...).
    pub fn invalid_state(message: impl Into<String>) -> Self {
        Self::InvalidState(message.into())
    }

    /// An option value or combination the writer/reader refuses.
    pub fn invalid_option(message: impl Into<String>) -> Self {
        Self::InvalidOption(message.into())
    }

    /// Encrypted content was reached without a usable password.
    pub fn encrypted(message: impl Into<String>) -> Self {
        Self::Encrypted(message.into())
    }

    /// The archive uses a valid RAR feature this crate does not implement.
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::Unsupported(message.into())
    }

    /// A security policy refused the operation (path escape, unsafe link,
    /// set-ID owner, ...).
    pub fn security(message: impl Into<String>) -> Self {
        Self::Security(message.into())
    }

    /// The archive has no usable recovery record to repair with.
    pub fn no_recovery_record(message: impl Into<String>) -> Self {
        Self::NoRecoveryRecord(message.into())
    }

    /// A member's data continues into a volume that is not present.
    pub fn missing_volume(member: impl Into<String>, message: impl Into<String>) -> Self {
        Self::MissingVolume {
            member: member.into(),
            message: message.into(),
        }
    }

    /// A stored CRC32 does not match the decoded bytes.
    pub fn crc(expected: u32, actual: u32, context: impl Into<String>) -> Self {
        Self::Crc {
            expected,
            actual,
            context: context.into(),
        }
    }

    /// A stored BLAKE2sp (or other file hash) does not match.
    pub fn hash_mismatch(expected: [u8; 32], actual: [u8; 32], context: impl Into<String>) -> Self {
        Self::HashMismatch {
            expected,
            actual,
            context: context.into(),
        }
    }

    /// A configured size, dictionary or resource limit was exceeded.
    pub fn limit_exceeded(limit: u64, context: impl Into<String>) -> Self {
        Self::LimitExceeded {
            limit,
            context: context.into(),
        }
    }

    /// The total bytes written to disk during extraction exceeded `limit`.
    pub fn disk_write_limit_exceeded(limit: u64, current: u64) -> Self {
        Self::DiskWriteLimitExceeded { limit, current }
    }

    /// A member's decoding dictionary exceeds the memory usage `limit`.
    pub fn memory_usage_limit_exceeded(limit: u64, current: u64) -> Self {
        Self::MemoryUsageLimitExceeded { limit, current }
    }

    /// Annotate `source` with what was being done, usually including the
    /// file path (for example `open /tmp/x.rar`).
    ///
    /// Contexts compose: wrapping an already wrapped error keeps the
    /// outermost description first.
    pub fn context(context: impl Into<String>, source: RarError) -> Self {
        Self::Context {
            context: context.into(),
            source: Box::new(source),
        }
    }

    /// Annotate an I/O failure that happened while opening `path`.
    pub fn io_context(path: &std::path::Path, source: io::Error) -> Self {
        Self::io_context_with("open", path, source)
    }

    /// Annotate an I/O failure that happened while performing `operation` on
    /// `path` (for example `"open"`, `"create"` or `"remove"`).
    pub fn io_context_with(operation: &str, path: &std::path::Path, source: io::Error) -> Self {
        Self::context(format!("{operation} {}", path.display()), Self::Io(source))
    }

    /// A destination file could not be created (WinRAR's exit 9): a
    /// final-component directory is in the way, or the host refused the name.
    pub fn create(path: &std::path::Path, reason: impl Into<String>) -> Self {
        Self::Create(format!(
            "cannot create {}: {}",
            path.display(),
            reason.into()
        ))
    }

    /// `unique_entry` (or an extractor selector) found no such member.
    pub fn member_not_found(name: impl Into<String>) -> Self {
        Self::MemberNotFound { name: name.into() }
    }

    /// A name expected to identify one member matched several entries.
    pub fn ambiguous_member(name: impl Into<String>, matches: usize) -> Self {
        Self::AmbiguousMember {
            name: name.into(),
            matches,
        }
    }
}

impl RarError {
    /// Return the stable machine-readable category for this error.
    pub const fn code(&self) -> ErrorCode {
        match self {
            Self::Format(_) => ErrorCode::Format,
            Self::InvalidState(_) => ErrorCode::InvalidState,
            Self::InvalidOption(_) => ErrorCode::InvalidOption,
            Self::Crc { .. } => ErrorCode::CrcMismatch,
            Self::HashMismatch { .. } => ErrorCode::HashMismatch,
            Self::Encrypted(_) => ErrorCode::Encrypted,
            Self::Unsupported(_) => ErrorCode::Unsupported,
            Self::Security(_) => ErrorCode::Security,
            Self::LimitExceeded { .. }
            | Self::DiskWriteLimitExceeded { .. }
            | Self::MemoryUsageLimitExceeded { .. } => ErrorCode::LimitExceeded,
            Self::MemberNotFound { .. } => ErrorCode::MemberNotFound,
            Self::AmbiguousMember { .. } => ErrorCode::AmbiguousMember,
            Self::StaleEntryId => ErrorCode::StaleEntryId,
            Self::ArchiveLocked => ErrorCode::ArchiveLocked,
            Self::Cancelled => ErrorCode::Cancelled,
            Self::WrongPassword => ErrorCode::WrongPassword,
            Self::Create(_) => ErrorCode::Create,
            Self::NoRecoveryRecord(_) => ErrorCode::NoRecoveryRecord,
            Self::MissingVolume { .. } => ErrorCode::MissingVolume,
            Self::Io(_) => ErrorCode::Io,
            Self::Context { source, .. } => source.code(),
        }
    }
}

impl fmt::Display for RarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RarError::Format(msg) => write!(f, "RAR format error: {msg}"),
            RarError::InvalidState(msg) => write!(f, "invalid archive state: {msg}"),
            RarError::InvalidOption(msg) => write!(f, "invalid option: {msg}"),
            RarError::Crc {
                expected,
                actual,
                context,
            } => write!(
                f,
                "CRC mismatch in {context}: expected {expected:#010X}, got {actual:#010X}"
            ),
            RarError::HashMismatch {
                expected,
                actual,
                context,
            } => write!(
                f,
                "hash mismatch in {context}: expected {}, got {}",
                hex32(expected),
                hex32(actual)
            ),
            RarError::Encrypted(msg) => write!(f, "encrypted: {msg}"),
            RarError::Unsupported(msg) => write!(f, "unsupported: {msg}"),
            RarError::Security(msg) => write!(f, "security: {msg}"),
            RarError::LimitExceeded { limit, context } => {
                write!(f, "limit exceeded ({limit}): {context}")
            }
            RarError::DiskWriteLimitExceeded { limit, current } => write!(
                f,
                "disk write limit exceeded: allowed {limit} bytes, current {current} bytes"
            ),
            RarError::MemoryUsageLimitExceeded { limit, current } => write!(
                f,
                "memory usage limit exceeded: allowed {limit} bytes, current {current} bytes"
            ),
            RarError::MemberNotFound { name } => write!(f, "member not found: {name}"),
            RarError::AmbiguousMember { name, matches } => {
                write!(f, "member name is ambiguous: {name} ({matches} matches)")
            }
            RarError::StaleEntryId => write!(f, "entry ID belongs to another or outdated catalog"),
            RarError::ArchiveLocked => write!(f, "archive is locked"),
            RarError::Cancelled => write!(f, "operation cancelled"),
            RarError::WrongPassword => write!(f, "encrypted: wrong password"),
            RarError::Create(msg) => write!(f, "{msg}"),
            RarError::NoRecoveryRecord(msg) => write!(f, "{msg}"),
            RarError::MissingVolume { message, .. } => write!(f, "{message}"),
            RarError::Io(e) => write!(f, "I/O error: {e}"),
            RarError::Context { context, source } => write!(f, "{context}: {source}"),
        }
    }
}

fn hex32(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

impl RarError {
    /// The member whose data needs a volume that is not there, looking through
    /// [`RarError::Context`] annotations.
    #[must_use]
    pub fn missing_volume_member(&self) -> Option<&str> {
        match self {
            Self::MissingVolume { member, .. } => Some(member),
            Self::Context { source, .. } => source.missing_volume_member(),
            _ => None,
        }
    }

    /// The configured disk-write limit and prospective cumulative total when
    /// extraction was refused, looking through [`RarError::Context`] annotations.
    #[must_use]
    pub fn disk_write_limit(&self) -> Option<(u64, u64)> {
        match self {
            Self::DiskWriteLimitExceeded { limit, current } => Some((*limit, *current)),
            Self::Context { source, .. } => source.disk_write_limit(),
            _ => None,
        }
    }

    /// The configured memory usage limit and dictionary size when decoding
    /// was refused, looking through [`RarError::Context`] annotations.
    #[must_use]
    pub fn memory_usage_limit(&self) -> Option<(u64, u64)> {
        match self {
            Self::MemoryUsageLimitExceeded { limit, current } => Some((*limit, *current)),
            Self::Context { source, .. } => source.memory_usage_limit(),
            _ => None,
        }
    }

    /// Whether this is the opener's "not a RAR archive" format failure,
    /// looking through [`RarError::Context`] annotations.
    #[must_use]
    pub fn is_not_rar_archive(&self) -> bool {
        match self {
            Self::Format(message) => message.contains("not a RAR archive"),
            Self::Context { source, .. } => source.is_not_rar_archive(),
            _ => false,
        }
    }

    /// Whether this is "no recovery volumes found", looking through
    /// [`RarError::Context`] annotations.
    #[must_use]
    pub fn is_no_recovery_volumes(&self) -> bool {
        match self {
            Self::Format(message) => message.contains("no recovery volumes found"),
            Self::Context { source, .. } => source.is_no_recovery_volumes(),
            _ => false,
        }
    }

    /// The underlying [`io::Error`], looking through [`RarError::Context`]
    /// annotations.
    ///
    /// Use this instead of matching [`RarError::Io`] directly when a caller
    /// classifies I/O failures: an archive open error is wrapped in a
    /// `Context` that names the archive.
    #[must_use]
    pub fn io_error(&self) -> Option<&io::Error> {
        match self {
            Self::Io(error) => Some(error),
            Self::Context { source, .. } => source.io_error(),
            _ => None,
        }
    }
}

impl std::error::Error for RarError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RarError::Io(e) => Some(e),
            RarError::Context { source, .. } => Some(source.as_ref()),
            _ => None,
        }
    }
}

impl From<io::Error> for RarError {
    fn from(e: io::Error) -> Self {
        RarError::Io(e)
    }
}

/// Result type of every fallible entry point in this crate.
pub type RarResult<T> = Result<T, RarError>;

#[cfg(test)]
mod tests {
    use super::{ErrorCode, RarError};

    #[test]
    fn error_codes_are_stable_and_machine_readable() {
        let cases = [
            (RarError::Format(String::new()), ErrorCode::Format, "format"),
            (
                RarError::ambiguous_member("duplicate", 2),
                ErrorCode::AmbiguousMember,
                "ambiguous_member",
            ),
            (
                RarError::StaleEntryId,
                ErrorCode::StaleEntryId,
                "stale_entry_id",
            ),
            (
                RarError::Io(std::io::Error::other("disk")),
                ErrorCode::Io,
                "io",
            ),
            (
                RarError::io_context(std::path::Path::new("x.rar"), std::io::Error::other("disk")),
                ErrorCode::Io,
                "io",
            ),
        ];

        for (error, expected, text) in cases {
            assert_eq!(error.code(), expected);
            assert_eq!(expected.as_str(), text);
            assert_eq!(expected.to_string(), text);
        }
    }

    #[test]
    fn archive_failure_predicates_look_through_context() {
        let not_rar = RarError::context(
            "open bad.rar",
            RarError::format("not a RAR archive (signature not found)"),
        );
        assert!(not_rar.is_not_rar_archive());
        assert!(!not_rar.is_no_recovery_volumes());

        let no_rev = RarError::format("set.rar: no recovery volumes found");
        assert!(no_rev.is_no_recovery_volumes());
        assert!(!no_rev.is_not_rar_archive());
    }

    #[test]
    fn io_context_names_the_path_and_exposes_the_operation_error() {
        let error = RarError::io_context(
            std::path::Path::new("a.rar"),
            std::io::Error::new(std::io::ErrorKind::NotFound, "gone"),
        );
        assert_eq!(error.to_string(), "open a.rar: I/O error: gone");
        assert_eq!(error.code(), ErrorCode::Io);
        assert_eq!(
            error.io_error().map(std::io::Error::kind),
            Some(std::io::ErrorKind::NotFound)
        );
        assert!(std::error::Error::source(&error).is_some());
    }

    #[test]
    fn memory_usage_limit_is_a_structured_limit_error() {
        let error = RarError::context(
            "extract a.rar",
            RarError::memory_usage_limit_exceeded(1024, 131_072),
        );
        assert_eq!(error.code(), ErrorCode::LimitExceeded);
        assert_eq!(error.memory_usage_limit(), Some((1024, 131_072)));
        assert!(error.disk_write_limit().is_none());
        assert!(
            error
                .to_string()
                .contains("memory usage limit exceeded: allowed 1024 bytes, current 131072 bytes")
        );
    }

    #[test]
    fn context_wraps_any_error_and_keeps_its_code() {
        let error = RarError::context("extract a.rar", RarError::Format("bad header".into()));
        assert_eq!(
            error.to_string(),
            "extract a.rar: RAR format error: bad header"
        );
        assert_eq!(error.code(), ErrorCode::Format);
        assert!(error.io_error().is_none());
        assert!(std::error::Error::source(&error).is_some());
    }
}
