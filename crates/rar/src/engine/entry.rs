//! Public archive entry types: the metadata view returned by listing and
//! the input description used by batch addition.

use crate::codec::lzss_huff::method_name;
use crate::model::{DataChunk, FileHeader, RedirectType};
use crate::version::ArchiveVersion;
use std::path::Path;

/// Which kind of member an entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum EntryKind {
    /// A regular file.
    File,
    /// A real directory member.
    Directory,
    /// A link/copy redirect member of the given kind.
    Redirect(RedirectType),
}

/// The raw timestamp fields stored in a member header, before any
/// normalization to [`std::time::SystemTime`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RawTimes {
    /// Raw modification-time seconds (Unix timestamp for RAR5, DOS civil
    /// seconds for legacy members).
    pub mtime: u32,
    /// Modification-time nanosecond component, when stored.
    pub mtime_ns: Option<u32>,
    /// Raw creation/change time `(seconds, nanoseconds)`.
    pub ctime: Option<(u64, u32)>,
    /// Raw last access time `(seconds, nanoseconds)`.
    pub atime: Option<(u64, u32)>,
}

/// Stored content checksum of a member.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Checksum {
    /// CRC32 of the uncompressed content (RAR5 and RAR 1.5–4.x).
    Crc32(u32),
    /// BLAKE2sp hash of the uncompressed content (`-htb`).
    Blake2sp([u8; 32]),
    /// 16-bit rolling checksum (RAR 1.3/1.4).
    Rar13(u16),
}

/// A single entry in the archive (public API).
///
/// The underlying header and chunk-list fields are `pub(crate)`: external
/// code reads metadata through the curated accessors rather than reaching
/// into the wire representation, so the archive layer is free to change how
/// a member's data is located.
#[derive(Clone, Debug)]
pub struct EntryMetadata {
    pub(crate) header: FileHeader,
    pub(crate) chunks: Vec<DataChunk>,
    /// Set when the member was recovered from an archive whose own file
    /// header failed its CRC: the metadata is what the damaged bytes still
    /// said, and the member's data may or may not read back. Only a salvage
    /// scan produces such entries; every other constructor sets `false`.
    pub(crate) damaged: bool,
}

/// Migration alias for [`EntryMetadata`].
pub type ArchiveEntry = EntryMetadata;

/// One entry to add through the batch paths: the facade's
/// [`ArchiveWriter::add_batch`](crate::ArchiveWriter::add_batch) accepts
/// [`WriteEntry`](crate::WriteEntry) values and converts them into this type.
///
/// Borrowed views only: byte payloads are copied by the library during
/// preparation, and file entries are read (up to the batch member cap)
/// before compression.
#[derive(Debug, Clone, Copy)]
pub(crate) enum BatchEntry<'a> {
    /// In-memory payload added under `name`.
    Bytes {
        /// Archive entry name.
        name: &'a str,
        /// Raw member content.
        data: &'a [u8],
        /// Compression level 0..=5.
        level: u8,
    },
    /// File from disk; `name` overrides the archive entry name when set.
    File {
        /// Path on disk.
        path: &'a Path,
        /// Optional archive name override.
        name: Option<&'a str>,
        /// Compression level 0..=5.
        level: u8,
    },
    /// Directory header only (no recursion).
    Directory {
        /// Path on disk.
        path: &'a Path,
        /// Optional archive name override (basename when `None`).
        name: Option<&'a str>,
    },
}

/// A fully prepared member: the emission plan plus its packed (and
/// encrypted) payload, ready to be written in archive order.
///
/// Only the parallel batch writer prepares members off-thread, so this lives
/// behind the same gate as the wave that fills it.
#[cfg(feature = "parallel")]
pub(crate) struct PreparedEntry {
    pub(crate) plan: crate::engine::MemberPlan,
    pub(crate) payload: Vec<u8>,
}

/// Immutable snapshot of the writer settings needed to prepare a member
/// off-thread. `Sync`-safe where `&RarArchive` is not (the progress
/// callback is a `FnMut` trait object).
#[cfg(feature = "parallel")]
pub(crate) struct BatchPrepareCtx<'a> {
    pub(crate) password: Option<&'a str>,
    /// RAR5 KDF strength for the per-member encryption records this batch
    /// writes (salted from the archive's `CreateOptions`).
    pub(crate) kdf_strength: u8,
    pub(crate) blake2: bool,
    pub(crate) dict_size_log: Option<u8>,
    pub(crate) dict_size_bytes: Option<u64>,
    pub(crate) force_v70: bool,
    /// Compression filter policy (`-mc`) for this batch.
    pub(crate) filters: crate::options::FilterOptions,
    pub(crate) save_ctime: bool,
    pub(crate) save_atime: bool,
    pub(crate) save_mtime: bool,
    pub(crate) save_owner: bool,
    pub(crate) ignore_attributes: bool,
    pub(crate) time_precision_seconds: bool,
    /// Compression worker count for this batch (per-file MT slicing).
    pub(crate) threads: usize,
    /// Members in this wave. The wave already runs one member per worker, so
    /// a member only has spare workers to hand its MT slices to when the wave
    /// is smaller than `threads`; slicing anyway nests MT in a saturated pool.
    pub(crate) wave_len: usize,
    /// Caller-owned cancellation flag, checked per chunk in the parallel
    /// prepare loop; `None` = never cancelled.
    pub(crate) cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl EntryMetadata {
    /// Archive member name (forward-slash separated, UTF-8).
    pub fn name(&self) -> &str {
        &self.header.name
    }

    /// Uncompressed size in bytes.
    pub fn unpacked_size(&self) -> u64 {
        self.header.unpacked_size
    }

    /// On-disk (packed) size in bytes.
    pub fn packed_size(&self) -> u64 {
        self.header.packed_size
    }

    /// Alias for [`Self::unpacked_size`].
    #[deprecated(
        note = "use `unpacked_size()` instead; the `size()` alias is kept for one release and will be removed in the next breaking release"
    )]
    pub fn size(&self) -> u64 {
        self.unpacked_size()
    }

    /// Alias for [`Self::packed_size`].
    #[deprecated(
        note = "use `packed_size()` instead; the `compressed_size()` alias is kept for one release and will be removed in the next breaking release"
    )]
    pub fn compressed_size(&self) -> u64 {
        self.packed_size()
    }

    /// Whether this member's packed payload is encrypted.
    ///
    /// RAR 1.3–4.x flags encrypted members with `LHD_PASSWORD`/`FHD_PASSWORD`
    /// (0x0004), and RAR 3+ also stores a per-file salt; RAR5 marks them with a
    /// per-file encryption record in the extra area instead. Header-encrypted
    /// archives (`-hp`) encrypt every header, but a member can still be
    /// unencrypted, so this asks about the payload only.
    pub fn is_encrypted(&self) -> bool {
        if self.header.format_version == 3 || self.header.format_version == 4 {
            return self.header.flags & 0x0004 != 0;
        }
        crate::crypto::parse_encryption_extra(&self.header.extra_data)
            .ok()
            .flatten()
            .is_some()
    }

    /// Whether this member was recovered from a corrupt file header (see
    /// [`ArchiveReader::open_salvage`](crate::ArchiveReader::open_salvage)).
    ///
    /// The metadata reflects what the damaged header still parsed, so it can
    /// be incomplete (an empty name, or a zero size); the member's data may
    /// still read back intact.
    pub fn damaged(&self) -> bool {
        self.damaged
    }

    /// Stored CRC32, when the member carries one.
    ///
    /// RAR5 and RAR 1.5–4.x store a CRC32 here; RAR 1.3/1.4 use the field
    /// for a 16-bit rolling checksum, which is exposed through
    /// [`Self::checksum`] as [`Checksum::Rar13`] and returns `None` here so
    /// it cannot be mistaken for a CRC32.
    pub fn crc32(&self) -> Option<u32> {
        (self.header.format_version != 3)
            .then_some(self.header.crc32_val)
            .flatten()
    }

    /// Stored BLAKE2sp content hash (writer `blake2(true)` / WinRAR `-htb`),
    /// when the member header carries a hash record.
    pub fn blake2sp_hash(&self) -> Option<[u8; 32]> {
        (self.header.hash_type == 0)
            .then_some(self.header.hash_value)
            .flatten()
    }

    /// The member's stored content checksum, typed by algorithm.
    pub fn checksum(&self) -> Option<Checksum> {
        if self.header.format_version == 3 {
            return self
                .header
                .crc32_val
                .map(|value| Checksum::Rar13(value as u16));
        }
        if self.header.hash_type == 0
            && let Some(hash) = self.header.hash_value
        {
            return Some(Checksum::Blake2sp(hash));
        }
        self.header.crc32_val.map(Checksum::Crc32)
    }

    /// Human-readable compression method name ("Store", "Normal", etc.).
    pub fn method_name(&self) -> &'static str {
        method_name(self.header.comp_method)
    }

    /// Numeric compression method (0 = store, 1..=5 = level).
    pub fn method(&self) -> u8 {
        self.header.comp_method
    }

    /// All raw timestamp header fields at once.
    pub fn raw_times(&self) -> RawTimes {
        RawTimes {
            mtime: self.header.mtime,
            mtime_ns: self.header.mtime_ns,
            ctime: self.header.ctime,
            atime: self.header.atime,
        }
    }

    /// Raw modification-time seconds (format-dependent).
    ///
    /// RAR5 members carry a Unix timestamp (seconds since epoch). For
    /// RAR 1.3–4.x the header stores DOS local wall-clock time, and the
    /// catalog preserves it as civil seconds (the stored date/time fields
    /// interpreted as UTC). Prefer [`Self::modified_time`] for a normalized
    /// [`std::time::SystemTime`].
    pub fn raw_mtime(&self) -> u32 {
        self.header.mtime
    }

    /// Raw modification-time nanosecond component (`None` when stored at
    /// 1-second precision or when the archive has no FILE_TIME record).
    pub fn raw_mtime_ns(&self) -> Option<u32> {
        self.header.mtime_ns
    }

    /// Raw creation/change time `(seconds, nanoseconds)` from the header
    /// (`None` when absent). Prefer [`Self::created_time`] for a normalized
    /// [`std::time::SystemTime`].
    pub fn raw_ctime(&self) -> Option<(u64, u32)> {
        self.header.ctime
    }

    /// Raw last access time `(seconds, nanoseconds)` from the header (`None`
    /// when absent). Prefer [`Self::accessed_time`] for a normalized
    /// [`std::time::SystemTime`].
    pub fn raw_atime(&self) -> Option<(u64, u32)> {
        self.header.atime
    }

    /// Host OS identifier on the shared axis (0 = Windows, 1 = Unix).
    /// RAR 1.5–4.x transmit the raw DOS/OS2/Win32/Unix/Mac code; it is
    /// normalized here (the raw byte stays available through
    /// [`Self::host_os_raw`] and [`Self::host_os_name`]).
    pub fn host_os(&self) -> u64 {
        match self.header.format_version {
            3 | 4 => match self.header.host_os {
                0 | 2 => 0,
                _ => 1,
            },
            _ => self.header.host_os,
        }
    }

    /// The raw host code from the header (RAR4's DOS/OS2/Win32/Unix/Mac
    /// table, RAR5's 0 = Windows / 1 = Unix).
    pub fn host_os_raw(&self) -> u64 {
        self.header.host_os
    }

    /// Display name for the `Host OS:` column, matching WinRAR.
    pub fn host_os_name(&self) -> &'static str {
        match self.header.format_version {
            4 => match self.header.host_os {
                0 => "DOS",
                1 => "OS/2",
                2 => "Windows",
                3 => "Unix",
                _ => "Mac",
            },
            _ => {
                if self.header.host_os == 1 {
                    "Unix"
                } else {
                    "Windows"
                }
            }
        }
    }

    /// File attributes (OS-specific).
    pub fn attributes(&self) -> u64 {
        self.header.attributes
    }

    /// Codec version this member was compressed with: `0` = RAR5 (v50),
    /// `1` = RAR7 (v70).
    pub fn comp_version(&self) -> u8 {
        self.header.comp_version
    }

    /// The member compression version in the unified version table. Legacy
    /// RAR 1.5–4.x members map their `unp_ver` (`15`/`20`/`26`/`29`/`36`)
    /// onto [`ArchiveVersion`]; RAR5 members map `comp_version` to v50/v70.
    pub fn version(&self) -> ArchiveVersion {
        match self.header.format_version {
            3 => ArchiveVersion::V14,
            4 => ArchiveVersion::from_unp_ver(self.header.unp_ver).unwrap_or(ArchiveVersion::V29),
            _ => ArchiveVersion::v50_or_v70(self.header.comp_version == 1),
        }
    }

    /// File version from the VERSION extra record (WinRAR `-ver[n]`): `None`
    /// for the current version, `Some(n)` for an older one, which WinRAR
    /// renders as `name;n` and skips on a default extraction.
    pub fn file_version(&self) -> Option<u64> {
        self.header.version
    }

    /// Dictionary setting: `log2(size/128KiB)` for RAR5 members (RAR7
    /// members carry the byte count via
    /// [`dict_size_bytes`](Self::dict_size_bytes)), or the RAR 1.5–4.x
    /// window-bits field (`log2(window/64KiB)`, 7 = directory).
    pub fn comp_dict_size(&self) -> u8 {
        self.header.comp_dict_size
    }

    /// Actual dictionary size in bytes for RAR7 members, `None` for RAR5.
    pub fn dict_size_bytes(&self) -> Option<u64> {
        self.header.dict_size_bytes
    }

    /// Owner record (OWNER extra) from the file header, when present.
    pub fn owner(&self) -> Option<&str> {
        self.header.owner.as_deref()
    }

    /// Group record (OWNER extra) from the file header, when present.
    pub fn group(&self) -> Option<&str> {
        self.header.group.as_deref()
    }

    /// Whether this member is part of a solid chain (shares the LZ window
    /// with its neighbours).
    pub fn comp_solid(&self) -> bool {
        self.header.comp_solid
    }

    /// Byte offset of this member's packed data within its volume (the
    /// [`data_offset`](Self::data_offset) of the first data chunk).
    pub fn data_offset(&self) -> u64 {
        self.header.data_offset
    }

    /// Read-only view of the member's data chunks (one per volume for
    /// multi-volume members).
    pub fn chunks(&self) -> &[DataChunk] {
        &self.chunks
    }

    /// Per-member (file) comment for RAR 3.x/4.x archives (a `COMM_HEAD`
    /// block after the member data; nested in the header for RAR 1.5–2.9),
    /// if the member carries one. Returns raw text bytes (UTF-8 when the
    /// comment was ASCII, UTF-16LE decoded otherwise).
    pub fn comment(&self) -> Option<&[u8]> {
        self.header.comment.as_deref()
    }
}

/// Metadata for one NTFS alternate data stream (`-os`) attached to a member:
/// enough for listing without decoding the payload.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct StreamInfo {
    /// Catalog index of the owning member.
    pub owner_index: usize,
    /// Stream name including the leading `:` (e.g. `:stream1`).
    pub name: String,
    /// Packed (stored) size in bytes, matching [`EntryMetadata::packed_size`].
    pub compressed_size: u64,
    /// Unpacked stream size in bytes.
    pub unpacked_size: u64,
    /// Compression method code (`0` = STORE).
    pub method: u8,
    /// Dictionary size log2, as stored in the stream block.
    pub dict_size_log: u8,
    /// Stored CRC32 over the decoded stream payload.
    pub crc32: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::EntryMetadata;
    use crate::model::FileHeader;

    fn entry(header: FileHeader) -> EntryMetadata {
        EntryMetadata {
            header,
            chunks: Vec::new(),
            damaged: false,
        }
    }

    #[test]
    fn encryption_flag_covers_rar13_and_rar4_members() {
        for format_version in [3, 4] {
            let plain = entry(FileHeader {
                format_version,
                ..Default::default()
            });
            assert!(!plain.is_encrypted(), "format {format_version} plain");
            let encrypted = entry(FileHeader {
                format_version,
                flags: 0x0004,
                ..Default::default()
            });
            assert!(
                encrypted.is_encrypted(),
                "format {format_version} encrypted"
            );
        }
    }

    #[test]
    fn owner_group_and_blake2sp_hash_are_exposed() {
        let hash = [0x5a; 32];
        let owned = entry(FileHeader {
            owner: Some("alice".into()),
            group: Some("staff".into()),
            hash_type: 0,
            hash_value: Some(hash),
            ..Default::default()
        });
        assert_eq!(owned.owner(), Some("alice"));
        assert_eq!(owned.group(), Some("staff"));
        assert_eq!(owned.blake2sp_hash(), Some(hash));

        let crc_only = entry(FileHeader::default());
        assert_eq!(crc_only.owner(), None);
        assert_eq!(crc_only.group(), None);
        assert_eq!(crc_only.blake2sp_hash(), None);
    }

    #[test]
    fn rar13_rolling_checksum_is_not_exposed_as_crc32() {
        let entry = entry(FileHeader {
            format_version: 3,
            crc32_val: Some(0x1234_5678),
            ..Default::default()
        });
        assert_eq!(entry.crc32(), None);
        assert_eq!(
            entry.checksum(),
            Some(super::Checksum::Rar13(0x5678)),
            "the rolling checksum stays available through checksum()"
        );
    }
}
