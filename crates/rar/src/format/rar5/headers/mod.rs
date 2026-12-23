#![deny(clippy::cast_possible_truncation)] // the RAR5 header parse/serialize boundary: untrusted vints become sizes; no silent narrowing
/// The outer RAR5 block envelope is shared by every header:
/// ```text
/// [Header CRC32]  4 bytes LE
/// [Header Size]   vint -- bytes after this field
/// [Header Type]   vint
/// [Header Flags]  vint
/// [Extra Size]    vint -- if BLOCK_FLAG_EXTRA_DATA
/// [Data Size]     vint -- if BLOCK_FLAG_DATA_AREA
/// ... type-specific fields ...
/// [Extra Area]    bytes -- if present
/// ```
///
/// Read-side parsing lives in [`parse`]; write-side serialization in
/// [`serialize`]. RAR5 wire structs and the block envelope stay here, while
/// shared model types are re-exported for compatibility.
pub(crate) mod encrypt;
pub(crate) mod locator;
pub(crate) mod parse;
pub(crate) mod quick_open;
pub(crate) mod serialize;

/// The most a RAR5 block header (its 4-byte CRC32, size vint and `HEAD_SIZE`
/// body) may occupy, per the official reader. A larger size field is corrupt,
/// so the streaming parser rejects it and the recovery walk stops there.
pub(crate) const MAX_HEADER_SIZE: u64 = 2 * 1024 * 1024;

pub use crate::model::{DataChunk, FileHeader};
pub(crate) use encrypt::{
    build_archive_encrypt_header_block, derive_header_key, parse_archive_encrypt_header,
};
pub(crate) use locator::build_main_header;
pub use parse::read_block;
pub(crate) use parse::read_block_tolerant;
pub(crate) use parse::{
    BlockCursor, block_extra_area, extra_records, locator_offsets, locator_quick_open_offset,
    main_header_locator_fields, parse_block_bytes, parse_redirect_record, parse_service_block_name,
    parse_service_recovery_percent, parse_service_subdata, parse_stream_params, resync_plain_block,
    retain_extra_records, signed_file_times, split_main_extra,
};
#[cfg(unix)]
pub(crate) use serialize::build_owner_extra_record;
pub(crate) use serialize::build_stream_block;
pub use serialize::hash_extra_record;
pub(crate) use serialize::{
    archive_metadata_record, build_comment_block, build_service_block, file_time_extra_record,
    file_time_extra_record_windows, frame_block, parse_archive_metadata, redirect_extra_bytes,
    version_extra_record, vint_fixed,
};

/// A raw, unparsed RAR5 block as read from the archive stream.
pub struct RawBlock {
    pub header_crc: u32,
    pub header_data: Vec<u8>,
    pub data_size: u64,
    pub data_offset: u64,
    pub block_type: u64,
    pub flags: u64,
}

/// Byte span of one block in an archive being read or rewritten, with its
/// parsed (plaintext) header and the exact on-disk header bytes.
pub struct BlockMeta {
    pub block_type: u64,
    pub flags: u64,
    /// Absolute offset where the block starts (the CRC32 field; for
    /// header-encrypted archives, the IV).
    pub block_start: u64,
    /// Absolute offset where the data area starts (right after the header;
    /// for header-encrypted archives after the IV + ciphertext).
    pub data_offset: u64,
    /// Absolute offset one past the end of the block.
    pub data_end: u64,
    /// Exact bytes of the header as stored on disk: `[CRC32][size vint]
    /// [body]`, or `[IV][ciphertext]` for header-encrypted archives.
    pub header_bytes: Vec<u8>,
    /// Length of the size vint inside the plaintext header.
    pub hsize_vint_len: usize,
    /// Set by a salvage scan when the header's CRC32 did not match but the
    /// header body still parsed (see `read_block_tolerant`). The block stays
    /// usable so the damaged member can be reported instead of vanishing;
    /// strict scans never set it.
    pub damaged: bool,
    pub raw: RawBlock,
}

/// The decrypted/plaintext pieces of one block header plus its exact
/// on-disk bytes.
struct RawHeader {
    stored_crc: u32,
    vint_bytes: Vec<u8>,
    body: Vec<u8>,
    on_disk: Vec<u8>,
}

/// RAR5 Main Archive Header (block type 0x01).
pub struct ArchiveHeader {
    pub flags: u64,
    pub extra_data: Vec<u8>,
    pub volume_number: Option<u64>,
    /// Original archive name from the metadata extra record (`-ams`).
    pub original_name: Option<String>,
    /// Original archive creation time from that record, as signed Unix
    /// `(seconds, nanoseconds)`; a pre-1970 Windows FILETIME stays negative.
    pub original_time: Option<(i64, u32)>,
}

// ── End of Archive Header ──────────────────────────────────────────────────

/// RAR5 End of Archive Header (block type 0x05).
pub struct EndOfArchiveHeader {
    pub flags: u64,
}
