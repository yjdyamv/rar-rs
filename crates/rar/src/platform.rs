//! Platform metadata style for RAR5 and RAR 1.5–4.x members.
//!
//! WinRAR stores the metadata of the host it runs on, and its readers
//! interpret the member header through that marker: a Windows archive carries
//! `host_os = 0`, DOS attribute bits and Windows FILETIME in the FILE_TIME
//! record; a Unix archive carries `host_os = 1`, the raw `st_mode` and Unix
//! seconds. `model::FileHeader::host_attributes` reads the attribute field
//! through exactly this marker, and a Windows `UnRAR` derives the restored
//! attributes (and its name handling) from it too.
//!
//! RAR 1.5–4.x use the same idea with its own numbering and its own word
//! shape: `host_os` is `2` for Windows and `3` for Unix ([`rar4_host_os`]),
//! and the attribute field is the raw `st_mode` (type bits included) for a
//! Unix host against DOS attribute bits for a Windows one. Service blocks that
//! are shaped like a file header — the archive comment's `NEWSUB CMT` — carry
//! the same marker, so they follow the writer too.
//!
//! So matching WinRAR means writing the running platform's style rather than a
//! single fixed one: on Windows a read-only/hidden/system file keeps its bits
//! across extraction instead of flattening to `ARCHIVE`, and WinRAR stops
//! NFC-composing our decomposed member names. This module is the one place
//! that decides those values; `engine` may name it (it is a leaf, like
//! `time`), which is why it lives at the crate root and not under `format`.

/// DOS attribute bits WinRAR stores in the RAR5 attribute field for a
/// Windows-host member (the subset of `FILE_ATTRIBUTE_*` that survives the
/// round trip; `FILE_ATTRIBUTE_NORMAL` is not stored). Measured against
/// WinRAR 6.23/7.23: of the bits `attrib` can set, only
/// `NOT_CONTENT_INDEXED` joins read-only/hidden/system/archive — WinRAR drops
/// offline, pinned, unpinned and no-scrub too, so those stay out on purpose.
#[cfg(windows)]
const STORED_DOS_ATTRIBUTES: u32 = 0x0001 // READONLY
    | 0x0002 // HIDDEN
    | 0x0004 // SYSTEM
    | 0x0010 // DIRECTORY
    | 0x0020 // ARCHIVE
    | 0x0400 // REPARSE_POINT
    | 0x2000; // NOT_CONTENT_INDEXED

/// RAR5 `host_os` for the running platform: `0` = Windows, `1` = Unix, like
/// WinRAR. Readers interpret the attribute field and the time form through it.
pub(crate) const fn host_os() -> u64 {
    if cfg!(windows) { 0 } else { 1 }
}

/// Whether member times go into the FILE_TIME record as Windows FILETIME
/// (100 ns ticks since 1601) with the record's Unix-format bit clear, instead
/// of Unix seconds. WinRAR does this on Windows whenever it is not truncating
/// to whole seconds (`-ts1`), and clears `FILE_FLAG_TIME_UNIX` on the header
/// so the 4-byte Unix mtime field is absent.
pub(crate) const fn file_time_is_windows() -> bool {
    cfg!(windows)
}

/// Attributes WinRAR stores for a member with `-ai` (ignore attributes):
/// the DOS Archive bit for a file and Directory bit for a directory on
/// Windows, and the usual `0644`/`0755` modes for a Unix-host archive.
pub(crate) const fn predefined_file_attributes() -> u64 {
    if cfg!(windows) { 0x20 } else { 0o100_644 }
}

/// Directory counterpart of [`predefined_file_attributes`].
pub(crate) const fn predefined_directory_attributes() -> u64 {
    if cfg!(windows) { 0x10 } else { 0o040_755 }
}

/// Stored attributes for a regular file. With `ignore`, the predefined
/// `-ai` value is stored instead of the filesystem's own attributes.
pub(crate) fn file_attributes(meta: &std::fs::Metadata, ignore: bool) -> u64 {
    if ignore {
        return predefined_file_attributes();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.mode() as u64
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        u64::from(meta.file_attributes() & STORED_DOS_ATTRIBUTES)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = meta;
        0o100644
    }
}

/// Stored attributes for a directory.
pub(crate) fn directory_attributes(meta: &std::fs::Metadata, ignore: bool) -> u64 {
    if ignore {
        return predefined_directory_attributes();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.mode() as u64
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        u64::from(meta.file_attributes() & STORED_DOS_ATTRIBUTES)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = meta;
        0o040755
    }
}

/// Stored attributes for a member written without filesystem metadata (a
/// `-si` stdin member or an in-memory `add_bytes`).
pub(crate) const fn memory_attributes() -> u64 {
    if cfg!(windows) { 0x0020 } else { 0o100644 }
}

/// Stored attributes for a redirect member, by its redirect type (1 = Unix
/// symlink, 2 = Windows symlink, 3 = junction, 4 = hardlink, 5 = file copy).
/// WinRAR on Windows marks a *link* as a reparse point (directory for a
/// junction) but stores a hardlink or file copy as a plain archive-only file;
/// elsewhere the attribute field is left at the model default (redirects carry
/// no data and Unix readers ignore the mode).
pub(crate) const fn redirect_attributes(redir_type: u64) -> u64 {
    #[cfg(windows)]
    {
        match redir_type {
            3 => 0x0410,     // junction: reparse point | directory
            1 | 2 => 0x0420, // symlink: reparse point | archive
            _ => 0x0020,     // hardlink / file copy: a plain archive-only file
        }
    }
    #[cfg(not(windows))]
    {
        let _ = redir_type;
        0o100644
    }
}

/// RAR 1.5–4.x `host_os`: `2` = Windows, `3` = Unix. Anything that is not
/// Windows takes the Unix code, which lines the two RAR4 shapes up with
/// [`host_os`]'s rule (a `wasm32-wasi` build stamps Unix, like the RAR5 side
/// already does).
pub(crate) const fn rar4_host_os() -> u8 {
    if cfg!(windows) { 2 } else { 3 }
}

/// RAR 1.5–4.x stores host ID and attributes together. The Unix host
/// uses the raw st_mode, while Windows uses DOS attribute bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rar4Attributes {
    pub host_os: u8,
    pub value: u32,
}

pub(crate) const fn rar4_default_attributes(directory: bool) -> Rar4Attributes {
    Rar4Attributes {
        host_os: rar4_host_os(),
        value: if cfg!(windows) {
            if directory { 0x10 } else { 0x20 }
        } else if directory {
            0o040755
        } else {
            0o100644
        },
    }
}

/// Filesystem metadata for a legacy regular member. On Unix the full mode
/// is stored in the low bits of the 32-bit attribute word, not shifted.
pub(crate) fn rar4_file_attributes(meta: &std::fs::Metadata, ignore: bool) -> Rar4Attributes {
    if ignore {
        return rar4_default_attributes(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Rar4Attributes {
            host_os: 3,
            value: meta.mode(),
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        Rar4Attributes {
            host_os: 2,
            value: meta.file_attributes() & STORED_DOS_ATTRIBUTES,
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = meta;
        rar4_default_attributes(false)
    }
}

/// Filesystem metadata for a legacy directory member.
pub(crate) fn rar4_dir_attributes(meta: &std::fs::Metadata, ignore: bool) -> Rar4Attributes {
    if ignore {
        return rar4_default_attributes(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Rar4Attributes {
            host_os: 3,
            value: meta.mode(),
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        Rar4Attributes {
            host_os: 2,
            value: meta.file_attributes() & STORED_DOS_ATTRIBUTES,
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = meta;
        rar4_default_attributes(true)
    }
}
