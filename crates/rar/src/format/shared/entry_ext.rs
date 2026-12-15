//! Format-side accessors on the public entry type.
//!
//! `ArchiveEntry` itself is format-neutral data and lives in
//! [`crate::engine`]. These two accessors are not: `redirect` reads an RAR5
//! extra record, and `has_mtime` switches on RAR5 file flags and the FILE_TIME
//! record. As inherent impls they stay public API wherever they are written.

use crate::engine::ArchiveEntry;
use crate::model::{FileHeader, RedirectType};

/// Redirect type codes, as stored in [`RedirectSpec::redir_type`].
///
/// The writer picks one and the extractor switches on it, so a code that
/// means different things on the two sides is a link that unpacks as the wrong
/// kind of link.
pub(crate) const REDIR_UNIX_SYMLINK: u64 = 0x01;
pub(crate) const REDIR_WINDOWS_SYMLINK: u64 = 0x02;
pub(crate) const REDIR_WINDOWS_JUNCTION: u64 = 0x03;
pub(crate) const REDIR_HARDLINK: u64 = 0x04;
pub(crate) const REDIR_FILE_COPY: u64 = 0x05;

/// Everything a redirect (link/copy) member carries: the type is one of the
/// `REDIR_*` codes and `target` is the referenced member name.
///
/// Family-neutral vocabulary: the RAR5 header parser constructs it and the
/// shared extractor consumes it, so it lives here rather than in the RAR5
/// header module.
pub(crate) struct RedirectSpec {
    pub redir_type: u64,
    pub target: String,
}

impl ArchiveEntry {
    /// Redirection kind and target for link/copy members (RAR5
    /// `EXTRA_FILE_REDIRECT`); `None` for regular members or unknown codes.
    pub fn redirect_type(&self) -> Option<(RedirectType, String)> {
        let spec = crate::format::rar5::headers::parse_redirect_record(&self.header.extra_data)?;
        let kind = RedirectType::from_code(spec.redir_type)?;
        Some((kind, spec.target))
    }

    /// Raw redirection record `(type code, target)` for link/copy members.
    ///
    /// Prefer [`Self::redirect_type`], which names the kind instead of
    /// exposing a numeric wire code.
    #[deprecated(note = "use `redirect_type()` for the named redirect kind")]
    pub fn redirect(&self) -> Option<(u64, String)> {
        crate::format::rar5::headers::parse_redirect_record(&self.header.extra_data)
            .map(|spec| (spec.redir_type, spec.target))
    }

    /// Whether the member carries a usable modification time. RAR5 stores
    /// it in the header's `FILE_FLAG_TIME_UNIX` field or in a FILE_TIME
    /// extra record; regular members without either default to the Unix
    /// epoch (like WinRAR's own reader), while link redirects show
    /// `????-??-??`. The legacy formats always carry DOS time, where the
    /// all-zero value means "unknown".
    pub fn has_mtime(&self) -> bool {
        file_header_has_mtime(&self.header)
    }

    /// The member's modification time as a [`std::time::SystemTime`].
    ///
    /// Unlike [`Self::mtime`], this normalizes the legacy RAR 1.3–4.x local
    /// civil-time field to a real Unix instant and includes the stored
    /// nanosecond component. Returns `None` when the header carries no usable
    /// modification time.
    pub fn modified_time(&self) -> Option<std::time::SystemTime> {
        if !self.has_mtime() {
            return None;
        }
        let secs = if self.header.uses_local_civil_time() {
            crate::time::local_civil_to_epoch(self.header.mtime)
        } else {
            self.header.mtime
        };
        let nanos = self.header.mtime_ns.unwrap_or(0);
        Some(std::time::UNIX_EPOCH + std::time::Duration::new(u64::from(secs), nanos))
    }
}

/// Header-level view of [`ArchiveEntry::has_mtime`], for the decode paths
/// that only hold a [`FileHeader`].
pub(crate) fn file_header_has_mtime(header: &FileHeader) -> bool {
    match header.format_version {
        3 | 4 => header.mtime != 0,
        _ => {
            header.file_flags & crate::format::rar5::FILE_FLAG_TIME_UNIX != 0
                || header.mtime_ns.is_some()
                || header.mtime != 0
                || has_file_time_extra(&header.extra_data)
        }
    }
}

/// The redirect record for `entry`, when it is a link/copy member. The
/// shared extractor uses this instead of reaching into the RAR5 header
/// parser itself.
pub(crate) fn redirect_of(entry: &ArchiveEntry) -> Option<RedirectSpec> {
    crate::format::rar5::headers::parse_redirect_record(&entry.header.extra_data)
}

/// Whether the RAR5 extra area carries a FILE_TIME (HTIME) record. A record
/// with all-zero seconds still marks the time as explicitly stored (WinRAR
/// shows 1970 for it), unlike a member with no time information at all
/// (`-ts-`, which WinRAR renders as `????-??-??`).
fn has_file_time_extra(extra: &[u8]) -> bool {
    crate::format::rar5::headers::extra_records(extra)
        .any(|record| record.record_type == crate::format::rar5::EXTRA_FILE_TIME)
}
