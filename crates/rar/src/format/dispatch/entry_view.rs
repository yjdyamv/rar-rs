//! Format-side accessors on the public entry type.
//!
//! `EntryMetadata` itself is format-neutral data and lives in
//! [`crate::engine`]. These two accessors are not: `redirect` reads an RAR5
//! extra record, and `has_mtime` switches on RAR5 file flags and the FILE_TIME
//! record. As inherent impls they stay public API wherever they are written.

use crate::engine::{EntryKind, EntryMetadata};
use crate::model::{FileHeader, Redirect, RedirectType};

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

impl EntryMetadata {
    /// Link/copy redirect kind and target for redirect members (RAR5
    /// `EXTRA_FILE_REDIRECT`); `None` for regular members or unknown codes.
    pub fn redirect(&self) -> Option<Redirect> {
        let spec = crate::format::rar5::headers::parse_redirect_record(&self.header.extra_data)?;
        let kind = RedirectType::from_code(spec.redir_type)?;
        Some(Redirect {
            kind,
            target: spec.target,
        })
    }

    /// Whether this member is a link/copy redirect with a known kind.
    pub fn is_redirect(&self) -> bool {
        self.redirect().is_some()
    }

    /// What kind of member this is.
    pub fn kind(&self) -> EntryKind {
        if let Some(redirect) = self.redirect() {
            EntryKind::Redirect(redirect.kind)
        } else if self.header.is_directory {
            EntryKind::Directory
        } else {
            EntryKind::File
        }
    }

    /// Whether this is a real directory member. Redirects that also carry the
    /// directory flag (Windows junctions) report `false`; use [`Self::kind`].
    pub fn is_dir(&self) -> bool {
        matches!(self.kind(), EntryKind::Directory)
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
    /// Unlike [`Self::raw_mtime`], this normalizes the legacy RAR 1.3–4.x local
    /// civil-time field to a real Unix instant and includes the stored
    /// nanosecond component. Returns `None` when the header carries no usable
    /// modification time.
    pub fn modified_time(&self) -> Option<std::time::SystemTime> {
        file_header_modified_time(&self.header)
    }

    /// The member's creation/change time as a [`std::time::SystemTime`].
    ///
    /// Unlike [`Self::raw_ctime`], this normalizes legacy local civil time like
    /// [`Self::modified_time`] and returns `None` when the header carries no
    /// creation/change time or it is outside `SystemTime`'s range. RAR5
    /// Windows FILETIME values before 1970 are preserved as negative times.
    pub fn created_time(&self) -> Option<std::time::SystemTime> {
        file_header_created_time(&self.header)
    }

    /// The member's last access time as a [`std::time::SystemTime`].
    ///
    /// Unlike [`Self::raw_atime`], this normalizes legacy local civil time like
    /// [`Self::modified_time`] and returns `None` when the header carries no
    /// access time or it is outside `SystemTime`'s range. RAR5 Windows
    /// FILETIME values before 1970 are preserved as negative times.
    pub fn accessed_time(&self) -> Option<std::time::SystemTime> {
        file_header_accessed_time(&self.header)
    }
}

/// Convert Unix seconds and nanoseconds to a [`std::time::SystemTime`], or
/// `None` when the instant is outside the platform's representable range.
pub(crate) fn unix_time(secs: u64, nanos: u32) -> Option<std::time::SystemTime> {
    let duration = std::time::Duration::from_secs(secs)
        .checked_add(std::time::Duration::from_nanos(u64::from(nanos)))?;
    std::time::UNIX_EPOCH.checked_add(duration)
}

/// Normalize a stored timestamp's seconds field: legacy RAR 1.3–4.x headers
/// store local civil seconds rather than a Unix instant.
fn normalized_unix_secs(header: &FileHeader, secs: u64) -> u64 {
    if header.uses_local_civil_time() {
        let civil = u32::try_from(secs).unwrap_or(u32::MAX);
        u64::from(crate::civil_time::local_civil_to_epoch(civil))
    } else {
        secs
    }
}

/// Convert signed Unix seconds and nanoseconds to a [`std::time::SystemTime`],
/// or `None` when the instant is outside the platform's representable range.
pub(crate) fn signed_unix_time(secs: i64, nanos: u32) -> Option<std::time::SystemTime> {
    crate::civil_time::system_time_from_unix(secs, i64::from(nanos))
}

/// Header-level view of [`EntryMetadata::modified_time`], for the decode paths
/// that only hold a [`FileHeader`].
pub(crate) fn file_header_modified_time(header: &FileHeader) -> Option<std::time::SystemTime> {
    if !file_header_has_mtime(header) {
        return None;
    }
    if header.format_version >= 5
        && let Some((secs, nanos)) =
            crate::format::rar5::headers::signed_file_times(&header.extra_data)
                .and_then(|times| times.mtime)
    {
        return signed_unix_time(secs, nanos);
    }
    let secs = normalized_unix_secs(header, u64::from(header.mtime));
    unix_time(secs, header.mtime_ns.unwrap_or(0))
}

/// Header-level view of [`EntryMetadata::created_time`].
pub(crate) fn file_header_created_time(header: &FileHeader) -> Option<std::time::SystemTime> {
    let (secs, nanos) = header.ctime?;
    if header.uses_local_civil_time() {
        let civil = u32::try_from(secs).ok()?;
        return unix_time(
            u64::from(crate::civil_time::local_civil_to_epoch(civil)),
            nanos,
        );
    }
    signed_unix_time(secs, nanos)
}

/// Header-level view of [`EntryMetadata::accessed_time`].
pub(crate) fn file_header_accessed_time(header: &FileHeader) -> Option<std::time::SystemTime> {
    let (secs, nanos) = header.atime?;
    if header.uses_local_civil_time() {
        let civil = u32::try_from(secs).ok()?;
        return unix_time(
            u64::from(crate::civil_time::local_civil_to_epoch(civil)),
            nanos,
        );
    }
    signed_unix_time(secs, nanos)
}

/// Header-level view of [`EntryMetadata::has_mtime`], for the decode paths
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
pub(crate) fn redirect_of(entry: &EntryMetadata) -> Option<RedirectSpec> {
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
