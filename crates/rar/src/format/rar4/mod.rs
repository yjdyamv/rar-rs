//! RAR 1.5–4.x container family: block scanning, file-header parsing, and
//! member decode.
//!
//! This is the legacy `Rar!\x1a\x07\x00` family (WinRAR 1.5 through 4.x),
//! distinct from the RAR5 container in [`crate::format::rar5`]. Headers are
//! fixed-width (not vint-encoded) and carry a 16-bit CRC over the header
//! body. Member decoding dispatches on the member's [`LegacyCodec`]
//! (folded from `unp_ver`: 15 → Unpack15, 20/26 → Unpack20, 29/36 →
//! Unpack29) and on the `method` byte.
//!
//! [`LegacyCodec`]: crate::version::LegacyCodec
//!
//! STORE members pass through directly; compressed members dispatch to the
//! implemented Unpack15, Unpack20, Unpack29, and PPMd-compatible paths.
//!
//! Header parsing and serialisation contain portions ported from the `rars`
//! project (Apache-2.0) `rar15_40.rs`; see NOTICE and THIRD_PARTY_LICENSES.md.

pub(crate) mod comment;
pub(crate) mod headers;

pub(crate) mod read;
pub(crate) mod write;
use crate::engine::EntryMetadata;
use crate::error::{RarError, RarResult};
use crate::format::dispatch::split_member::{SplitMerge, SplitMergeError};
use crate::format::legacy_names::decode_system_ansi;
use crate::model::{DataChunk, FileHeader};
use crate::options::MAX_METADATA_BYTES;
pub(crate) use headers::envelope::{EnvelopePolicy, Rar4Block, read_block, resync_block};
pub(crate) use read::decode::{
    MemberDecodeOptions, decode_member_bytes, decode_member_bytes_to, member_crc,
};
use std::io::{Read, Seek, SeekFrom};

// ── Block types ────────────────────────────────────────────────────────────

pub(crate) const MARK_HEAD: u8 = 0x72;
pub(crate) const MAIN_HEAD: u8 = 0x73;
pub(crate) const FILE_HEAD: u8 = 0x74;
pub(crate) const ENDARC_HEAD: u8 = 0x7b;

/// NEWSUB: sub-block (the RAR 3.x/4.x recovery record `RR` and the archive
/// comment `CMT` are both NEWSUB blocks).
pub(crate) const NEWSUB_HEAD: u8 = 0x7a;

/// PROTECT_HEAD: the RAR 2.5-era inline recovery record. Superseded by the
/// NEWSUB `RR` block but still read and rebuilt.
pub(crate) const PROTECT_HEAD: u8 = 0x78;

/// COMM_HEAD: the *legacy* per-member comment block. RAR 1.5–2.9 nested it
/// inside the `FILE_HEAD` (flagged `FHD_COMMENT`); RAR 3.x/4.x replaced it
/// with a `CMT` [`NEWSUB_HEAD`] block after the member data (see
/// [`comment::build_member_comment_block`]). Accepted on read for old
/// archives and for the `-hp` RAR 2.x writer path, never emitted for a
/// RAR 3.x/4.x member comment.
pub(crate) const COMM_HEAD: u8 = 0x75;

/// Whether `head_type` is one of the RAR 1.5–4.x block types: `MARK_HEAD`
/// (0x72) through `ENDARC_HEAD` (0x7b). A byte outside the range starts no
/// block header, so the resync and recovery walks share this probe.
pub(crate) fn is_head_type(head_type: u8) -> bool {
    (MARK_HEAD..=ENDARC_HEAD).contains(&head_type)
}

// ── Header flags ───────────────────────────────────────────────────────────

pub(crate) const LONG_BLOCK: u16 = 0x8000;

pub(crate) const FHD_PASSWORD: u16 = 0x0004;
pub(crate) const FHD_COMMENT: u16 = 0x0008;
pub(crate) const FHD_SOLID: u16 = 0x0010;
pub(crate) const FHD_LARGE: u16 = 0x0100;
pub(crate) const FHD_UNICODE: u16 = 0x0200;
pub(crate) const FHD_SALT: u16 = 0x0400;
pub(crate) const FHD_EXTTIME: u16 = 0x1000;

/// Persistent decoder state for legacy solid chains.
///
/// Defined in [`crate::engine`] (the shared vocabulary layer) so the engine
/// state never names a family module; re-exported here because this is the
/// family that drives it.
pub(crate) use crate::engine::LegacyDecoder;

/// RAR4 compression method value for the STORE (uncompressed) method.
pub(crate) const RAR4_METHOD_STORE: u8 = 0x30;

// Normalized model values previously imported from `rar50`; these local
// compatibility constants preserve the existing RAR4 mapping without coupling
// the legacy format implementation to RAR5 wire definitions.
const MODEL_HASH_NONE: u8 = 0;
const MODEL_FILE_FLAG_CRC32: u64 = 0x0004;

/// RAR4 header minimum size for the fixed fields before the variable tail.
const FILE_HEADER_FIXED: usize = 32;

/// File header flag: data continues from the previous volume (SPLIT_BEFORE)
/// or into the next volume (SPLIT_AFTER).
pub(crate) const FHD_SPLIT_BEFORE: u16 = 0x0001;
pub(crate) const FHD_SPLIT_AFTER: u16 = 0x0002;

/// Main header flag: every block after the main header is encrypted (the
/// legacy `-hp` header encryption of RAR 3.x/4.x). Each encrypted block is
/// `[8-byte salt][AES-128-CBC ciphertext of head_size bytes, padded to a
/// 16-byte multiple]`; the 7-byte block prefix lives inside the ciphertext.
pub(crate) const MHD_PASSWORD: u16 = 0x0080;

/// Main header flag: this is a multi-volume archive.
pub(crate) const MHD_VOLUME: u16 = 0x0001;

/// Main header flag: the main header carries an embedded comment block.
/// Only RAR 1.5/2.x (`unp_ver < 29`) writers do this; RAR 3.0+ moved the
/// comment into a separate NEWSUB `CMT` block.
pub(crate) const MHD_COMMENT: u16 = 0x0002;

/// Main header flag: this is the first volume of a multi-volume set.
pub(crate) const MHD_FIRSTVOLUME: u16 = 0x0100;

/// Main header flag: archive is solid (all members share one LZ window).
pub(crate) const MHD_SOLID: u16 = 0x0008;

/// Main header flag: the archive is locked (read-only); any edit is
/// refused until the flag is cleared (which never happens — `rar k` is
/// irreversible).
pub(crate) const MHD_LOCK: u16 = 0x0004;

/// Main header flag: the archive carries an inline recovery record (the
/// NEWSUB `RR` block written before the end-of-archive block). WinRAR's
/// repair looks for this bit before scanning for the record.
pub(crate) const MHD_RECOVERY: u16 = 0x0040;
/// Main header flag: the volume set uses the newer `.partN.rar` numbering
/// (WinRAR's `-vn`); only affects the listing's volume annotations.
pub(crate) const MHD_NEWNUMBERING: u16 = 0x0010;

/// Cross-volume RAR4 block scan. A member split across volumes reappears as
/// continuation file headers (FHD_SPLIT_BEFORE) in later volumes; the scan
/// merges them into one entry with one chunk per volume segment
/// ([`SplitMerge`] owns the ordering guards and the completion fields).
#[derive(Default)]
pub(crate) struct Rar4VolumeScan {
    merge: SplitMerge,
    /// The main header of the first volume carried MHD_SOLID: the archive is
    /// a solid run. Members of pre-RAR3 codecs (anything but the RAR29 codec)
    /// this archive-level flag plus position, NOT by the per-file FHD_SOLID
    /// bit (which those codecs never write); RAR3+ members use FHD_SOLID.
    pub archive_solid: bool,
    /// The main header of the first volume carried MHD_NEWNUMBERING (a
    /// `.partN.rar` legacy set).
    pub new_numbering: bool,
    /// A volume main header carried MHD_PASSWORD: every later block header is
    /// encrypted (`-hp`).
    pub header_encrypted: bool,
    /// The main header of the first volume carried MHD_VOLUME: the container
    /// is a volume set, whether or not every part is on disk.
    pub volume_set: bool,
    pub confirmed_volumes: usize,
    pub protected_volumes: usize,
    first_volume_index: u64,
    expects_next: Option<bool>,
    /// Set when a salvage scan had to resync past a corrupt block.
    pub damaged: bool,
    /// Set when the main header's CRC16 failed but its body parsed: official
    /// answers 3 with `Main archive header is corrupt`.
    pub main_damaged: bool,
    /// Set when the end-of-archive block's CRC16 failed: official answers 3
    /// with no message at all.
    pub end_damaged: bool,
    /// Set when a RAR 3.x/4.x end-of-archive block terminated a volume.
    pub saw_endarc: bool,
    /// Set when the walk ran out of file where more was promised: a member's
    /// declared data area overruns the volume. A stream that simply ends
    /// after the last complete block — every RAR 1.5/2.x archive, or a RAR
    /// 3.x/4.x one whose ENDARC was cut off — is *not* truncated: official
    /// accepts it silently (and our own `-ma2`/`-ma15` output ends that way),
    /// so `!saw_endarc` is the wrong criterion.
    pub truncated_tail: bool,
    /// Set when the trailing bytes cannot form a complete block header
    /// (fewer than 7 bytes remain, or the declared header crosses EOF).
    /// WinRAR reports this as `Corrupt header is found` (exit 3), not as a
    /// mid-payload `Unexpected end of archive` warning.
    pub trailing_header_damaged: bool,
    /// Set once a main header has been seen. A stream carrying only the
    /// signature (no `MAIN_HEAD`) is not a valid archive; without this the
    /// scan published an empty catalog and `t`/`l` reported success.
    pub saw_main: bool,
}

/// Map the shared merge error to the RAR4 texts.
fn map_rar4_split_error(error: SplitMergeError) -> RarError {
    match error {
        SplitMergeError::MissingFinal { pending } => RarError::missing_volume(
            pending.clone(),
            format!("RAR4: split member {pending} is missing its final volume"),
        ),
        SplitMergeError::ContinuationWithoutStart { fragment } => RarError::format(format!(
            "RAR4: {fragment}: split continuation without a start"
        )),
        SplitMergeError::Overlapping { .. } => RarError::format("RAR4: overlapping split members"),
        SplitMergeError::Interrupted { pending } => RarError::format(format!(
            "RAR4: {pending}: split member is interrupted by a regular entry"
        )),
        SplitMergeError::PackedSizeOverflow { pending } => {
            RarError::format(format!("RAR4: {pending}: split packed size overflow"))
        }
        SplitMergeError::ChunkCountExceeded { pending, max } => RarError::format(format!(
            "RAR4: {pending}: split member exceeds the {max}-chunk ceiling"
        )),
    }
}

impl Rar4VolumeScan {
    /// Scan one volume. `stream` must be positioned right after the 7-byte
    /// signature (the caller handles the first volume's SFX offset and
    /// signature; later volumes open fresh). Completed entries are pushed to
    /// `out`; an entry whose data continues into the next volume stays
    /// pending here. `password` decrypts `-hp` encrypted headers.
    ///
    /// With `salvage`, a corrupt plaintext block header does not abort the
    /// walk: the scanner resyncs to the next structurally valid block and
    /// keeps whatever still parses. Header-encrypted volumes (where a wrong
    /// password is indistinguishable from damage) and real I/O errors still
    /// abort.
    pub(crate) fn scan_volume(
        &mut self,
        stream: &mut (impl Read + Seek),
        primary: &std::path::Path,
        volume_index: usize,
        password: Option<&str>,
        out: &mut Vec<EntryMetadata>,
        salvage: bool,
    ) -> RarResult<()> {
        // Older containers have no ENDARC: only a split member links volumes.
        let expected = volume_index == 0
            || self
                .expects_next
                .take()
                .unwrap_or_else(|| self.merge.pending_mut().is_some());
        // Set when this volume's main header carries MHD_PASSWORD: every
        // later block is header-encrypted. Resets per volume (each volume
        // starts with its own plaintext marker + main header).
        let mut header_encrypted = false;
        let mut password_bytes: Option<&[u8]> = None;
        // Distance to the end of this volume, for the "data area overruns the
        // file" test below: the walk itself seeks over member data, so a cut
        // inside the last member's payload is otherwise invisible.
        let volume_start = stream.stream_position()?;
        let volume_len = stream.seek(SeekFrom::End(0))?;
        stream.seek(SeekFrom::Start(volume_start))?;
        loop {
            let block_start = stream.stream_position()?;
            // A salvage walk keeps a plaintext file header whose CRC failed
            // but whose fields still parse: that is damage to report, not a
            // member to drop (official lists it and exits 3).
            let policy = if salvage {
                EnvelopePolicy::SALVAGE
            } else {
                EnvelopePolicy::SCAN
            };
            let block = match read_block(stream, header_encrypted, password_bytes, policy) {
                Ok(Some(block)) => block,
                Ok(None) => break,
                Err(error) => {
                    if matches!(&error, RarError::Format(message)
                        if message.contains("truncated block header"))
                    {
                        // A trailing partial header is corrupt, not a member
                        // payload cut short: official prints `Corrupt header
                        // is found` and exits 3, and still lists/extracts the
                        // complete members before it.
                        self.trailing_header_damaged = true;
                        break;
                    }
                    let salvageable =
                        salvage && !header_encrypted && !matches!(error, RarError::Io(_));
                    if !salvageable {
                        return Err(error);
                    }
                    self.damaged = true;
                    // A corrupt block invalidates any pending split fragment.
                    self.merge = SplitMerge::default();
                    match headers::envelope::resync_block(stream, block_start + 1)? {
                        Some(block) => block,
                        None => break,
                    }
                }
            };
            match block.head_type {
                MARK_HEAD | MAIN_HEAD => {
                    if block.head_type == MAIN_HEAD {
                        self.saw_main = true;
                        if block.damaged {
                            // The header parsed, so the walk can continue, but
                            // official reports the damage and exits 3.
                            self.main_damaged = true;
                            self.damaged = true;
                        }
                    }
                    // A header that failed its own checksum cannot be trusted
                    // to switch the walk into encrypted mode: flipped bits in
                    // `flags` are far more likely than a plaintext main header
                    // that just happens to look encrypted (a real `-hp`
                    // archive never parses as a plaintext block at all).
                    if block.head_type == MAIN_HEAD
                        && block.flags & MHD_PASSWORD != 0
                        && !block.damaged
                    {
                        header_encrypted = true;
                        self.header_encrypted = true;
                        if self.protected_volumes == volume_index {
                            self.protected_volumes += 1;
                        }
                        let Some(password) = password else {
                            return Err(RarError::encrypted(
                                "RAR4: header-encrypted archive, a password is required to list it",
                            ));
                        };
                        password_bytes = Some(password.as_bytes());
                    }
                    if block.head_type == MAIN_HEAD && block.flags & MHD_SOLID != 0 {
                        self.archive_solid = true;
                    }
                    if block.head_type == MAIN_HEAD && block.flags & MHD_NEWNUMBERING != 0 {
                        self.new_numbering = true;
                    }
                    if block.head_type == MAIN_HEAD && block.flags & MHD_VOLUME != 0 {
                        if volume_index == 0 {
                            self.first_volume_index =
                                crate::engine::first_volume_index(primary, self.new_numbering);
                        }
                        self.volume_set = true;
                        if expected
                            && !block.damaged
                            && self.confirmed_volumes == volume_index
                            && (volume_index == 0 || block.flags & MHD_FIRSTVOLUME == 0)
                        {
                            self.confirmed_volumes += 1;
                        }
                    }
                }
                FILE_HEAD => {
                    let split_before = block.flags & FHD_SPLIT_BEFORE != 0;
                    let split_after = block.flags & FHD_SPLIT_AFTER != 0;
                    let fh = parse_file_header(&block)?;
                    // `end()` already spans the data area. Split fragments
                    // repeat the whole member's pack size in every volume, so
                    // only a self-contained member can prove the file short.
                    if !split_before && !split_after && block.end() > volume_len {
                        self.truncated_tail = true;
                    }
                    let chunk = DataChunk {
                        volume_index,
                        data_offset: fh.data_offset,
                        packed_size: fh.packed_size,
                        crc32_val: fh.crc32_val,
                        is_final: !split_after,
                        extra_data: Vec::new(),
                    };
                    let entry = EntryMetadata {
                        header: fh,
                        chunks: vec![chunk],
                        damaged: block.damaged,
                        leading_chunk_missing: false,
                    };
                    if block.damaged {
                        self.damaged = true;
                    }
                    let merged = if salvage {
                        self.merge.push_salvage(entry, split_before, split_after)
                    } else {
                        self.merge.push(entry, split_before, split_after)
                    }
                    .map_err(map_rar4_split_error)?;
                    if let Some(done) = merged {
                        out.push(done);
                    }
                }
                ENDARC_HEAD => {
                    self.saw_endarc = true;
                    const EARC_NEXT_VOLUME: u16 = 0x0001;
                    const EARC_DATACRC: u16 = 0x0002;
                    const EARC_VOLNUMBER: u16 = 0x0008;
                    // Even complete, independent members must not let a wrong
                    // volume through. A matching number alone proves nothing.
                    if self.volume_set && block.flags & EARC_VOLNUMBER != 0 {
                        let offset = if block.flags & EARC_DATACRC != 0 {
                            11
                        } else {
                            7
                        };
                        let bytes = block.header.get(offset..offset + 2).ok_or_else(|| {
                            RarError::format("RAR4: missing ENDARC volume number")
                        })?;
                        let number = u16::from_le_bytes([bytes[0], bytes[1]]);
                        let expected = self.first_volume_index.saturating_add(volume_index as u64);
                        if u64::from(number) != expected {
                            return Err(RarError::format(format!(
                                "RAR4: ENDARC volume number {number}, expected {expected}"
                            )));
                        }
                    }
                    self.expects_next = Some(!block.damaged && block.flags & EARC_NEXT_VOLUME != 0);
                    if block.damaged {
                        // No message for this one — official only sets exit 3.
                        self.end_damaged = true;
                        self.damaged = true;
                    }
                    break;
                }
                COMM_HEAD => {
                    // Standalone per-member comment block (RAR 3.x/4.x
                    // layout): it follows the member's data. Attach it to
                    // the entry that was just completed, or to the pending
                    // split member when a volume ends mid-member.
                    if let (Some(comment), _) = parse_file_comment(&block.header, 0) {
                        let entry = self.merge.pending_mut().or_else(|| out.last_mut());
                        if let Some(entry) = entry
                            && entry.header.comment.is_none()
                        {
                            entry.header.comment = Some(comment);
                        }
                    }
                }
                NEWSUB_HEAD => {
                    // A member comment is a `CMT` block flagged with the
                    // member bit, placed after the member's data (the same
                    // shape as an archive comment; `attr` tells them apart).
                    // Its data area is bounded by the metadata limit like
                    // every other comment payload.
                    if block.header.len() >= 32
                        && crate::format::rar4::comment::comment_block_name_is_cmt(&block.header)
                        && crate::format::rar4::comment::comment_block_is_member(&block.header)
                        && block.add_size <= MAX_METADATA_BYTES
                    {
                        // The data area was skipped by `read_block`; read it
                        // back for decode.
                        let data_len = block.add_size as usize;
                        let mut data = vec![0u8; data_len];
                        stream.seek(SeekFrom::Start(block.data_offset()))?;
                        stream.read_exact(&mut data)?;
                        let method = block.header[25];
                        let unp = u32::from_le_bytes(block.header[11..15].try_into().unwrap());
                        let unicode =
                            u32::from_le_bytes(block.header[28..32].try_into().unwrap()) & 1 != 0;
                        let payload = if block.flags & FHD_SALT != 0 {
                            // Two cipher layers: the header was decrypted by
                            // `read_block`, the data area is its own AES-128
                            // stream keyed by the header-tail salt. Without
                            // the password the comment stays unreadable.
                            match password_bytes {
                                Some(password) => {
                                    let head_size =
                                        u16::from_le_bytes([block.header[5], block.header[6]])
                                            as usize;
                                    let salt: Option<[u8; 8]> = head_size
                                        .checked_sub(8)
                                        .and_then(|start| block.header.get(start..head_size))
                                        .and_then(|bytes| bytes.try_into().ok());
                                    match salt {
                                        Some(salt) => {
                                            match crate::crypto::Rar30Cipher::new(
                                                password,
                                                Some(salt),
                                            )
                                            .and_then(|mut cipher| {
                                                cipher.decrypt_in_place(&mut data)
                                            }) {
                                                Ok(()) => Some(data),
                                                Err(_) => None,
                                            }
                                        }
                                        None => None,
                                    }
                                }
                                None => None,
                            }
                        } else {
                            Some(data)
                        };
                        let payload = match payload {
                            Some(mut payload) => {
                                if method == RAR4_METHOD_STORE {
                                    payload.truncate((unp as usize).min(payload.len()));
                                    Some(payload)
                                } else {
                                    crate::format::rar4::comment::decode_comment_stream(
                                        &mut std::io::Cursor::new(payload.as_slice()),
                                        0,
                                        payload.len() as u64,
                                        method,
                                        29,
                                        unp as usize,
                                    )
                                    .ok()
                                }
                            }
                            None => None,
                        };
                        if let Some(payload) = payload {
                            let comment = crate::format::rar4::comment::decode_comment_payload(
                                &payload, unicode,
                            );
                            let comment =
                                crate::format::rar4::comment::trim_comment_terminator(&comment);
                            let entry = self.merge.pending_mut().or_else(|| out.last_mut());
                            if let Some(entry) = entry
                                && entry.header.comment.is_none()
                            {
                                entry.header.comment = Some(comment);
                            }
                        }
                    }
                }
                _ => {
                    // Unknown block types (comment, protect, auth, subblock):
                    // skip over their data area when present.
                }
            }
        }
        Ok(())
    }

    /// Finish: any member still pending is truncated (its last volume is
    /// missing).
    ///
    /// Strict scans report it; salvaged ones publish the entry so `l` can list
    /// what the present volumes carry (official does that and exits 0, while
    /// `t`/`x` refuse through the CLI's missing-volume check).
    pub(crate) fn finish(self, out: &mut Vec<EntryMetadata>, salvage: bool) -> RarResult<()> {
        match self.merge.take_pending() {
            Some(entry) if salvage => {
                out.push(entry);
                Ok(())
            }
            Some(entry) => Err(map_rar4_split_error(SplitMergeError::MissingFinal {
                pending: entry.header.name,
            })),
            None => Ok(()),
        }
    }
}

/// Deterministic byte length of a `FHD_EXTTIME` area (not counting the
/// caller's fixed/name/salt prefix). The area opens with a 16-bit flags
/// word whose four nibbles — mtime, ctime, atime, arctime from the top —
/// each carry a PRESENT bit (`0x8`) and a 0..=3 sub-second byte count in
/// the low bits. This mirrors unrar's `ReadExtTime`: mtime reuses the
/// header's own DOS field, ctime and atime carry a 4-byte DOS time before
/// their bytes, and arctime is never materialized (`tbl[3] == NULL`).
/// Returns `None` when the flags word itself does not fit.
fn ext_time_area_len(ext: &[u8]) -> Option<usize> {
    let flags = ext
        .get(..2)
        .and_then(|bytes| <[u8; 2]>::try_from(bytes).ok())
        .map(u16::from_le_bytes)?;
    let mut len = 2;
    for (index, shift) in [12u32, 8, 4, 0].into_iter().enumerate() {
        let nibble = ((flags >> shift) & 0xf) as usize;
        if nibble & 0x8 == 0 {
            continue;
        }
        len += match index {
            // mtime reuses the fixed DOS field; arctime is never stored.
            0 | 3 => nibble & 0x3,
            // ctime/atime: 4-byte DOS time, then the sub-second bytes.
            _ => 4 + (nibble & 0x3),
        };
    }
    Some(len)
}

/// End offset of the `FHD_EXTTIME` area starting at `ext_start`, capped at
/// `head_end`. Without a parseable flags word the area is empty.
fn ext_time_area_end(header: &[u8], ext_start: usize, head_end: usize) -> usize {
    match ext_time_area_len(&header[ext_start..head_end]) {
        Some(len) => (ext_start + len).min(head_end),
        None => ext_start,
    }
}

/// Parse the nested `COMM_HEAD` (0x75) comment envelope at `start`
/// (header-relative), returning `(block_start, payload_start, payload_end)`.
/// `None` when the bytes there are not a comment envelope that fits inside
/// `header`.
fn comment_block_at(header: &[u8], start: usize) -> Option<(usize, usize, usize)> {
    let tail = header.get(start..)?;
    if tail.len() < 7 || tail[2] != COMM_HEAD {
        return None;
    }
    let flags = u16::from_le_bytes([tail[3], tail[4]]);
    let head_size = u16::from_le_bytes([tail[5], tail[6]]) as usize;
    // CommentHeader body (unp_size, unp_ver, method, comm_crc) is 6 bytes
    // after the 7-byte block prefix; a LONG_BLOCK inserts a 4-byte ADD_SIZE
    // before it (verified against a genuine comment block: HEAD_SIZE 38 with
    // a 10-byte payload).
    let (data_start, data_end) = if flags & LONG_BLOCK != 0 {
        if tail.len() < 11 {
            return None;
        }
        let add = u32::from_le_bytes(tail[7..11].try_into().unwrap()) as usize;
        // `add` is a parsed 4-byte length: `start + 17 + add` can overflow
        // `usize` on a 32-bit host (a crafted ADD_SIZE near 2^32). A comment
        // body that does not fit is not a usable envelope.
        let data_start = start + 17;
        (data_start, data_start.checked_add(add)?)
    } else {
        (start + 13, start + head_size)
    };
    (data_start <= data_end && data_end <= header.len()).then_some((start, data_start, data_end))
}

/// Where the header CRC coverage ends for a FILE_HEAD: the fixed/name/salt
/// prefix plus the extended-time area, stopping at the nested comment
/// subblock when one is present (the comment has its own CRC).
///
/// The extended-time length is derived from its flags word and the comment
/// envelope is parsed at that exact offset — no byte scanning: ext-time
/// tick bytes are arbitrary and can contain the `0x75` type byte, which a
/// scanner would mistake for the comment start and shift the CRC coverage.
pub(crate) fn file_header_crc_end(header: &[u8]) -> usize {
    // Named blocks end at name (+ salt + large high sizes), before the
    // trailing extended-time/comment area.
    let mut end = FILE_HEADER_FIXED;
    if header.len() < FILE_HEADER_FIXED {
        return header.len();
    }
    let flags = u16::from_le_bytes([header[3], header[4]]);
    if flags & FHD_LARGE != 0 {
        end += 8;
    }
    let name_size = u16::from_le_bytes([header[26], header[27]]) as usize;
    end += name_size;
    if flags & FHD_SALT != 0 {
        end += 8;
    }
    if end > header.len() {
        return header.len();
    }
    let ext_end = if flags & FHD_EXTTIME != 0 {
        ext_time_area_end(header, end, header.len())
    } else {
        end
    };
    // With a trailing comment the covered region runs up to where the
    // comment subblock starts: immediately after the fixed/ext area. When
    // no comment envelope is there, fall back to the whole fixed/ext area
    // (tolerant: a missing comment must not reject the header).
    if flags & FHD_COMMENT != 0 && comment_block_at(header, ext_end).is_some() {
        return ext_end;
    }
    ext_end
}

/// Whether a RAR4 header marks a directory.
///
/// RAR 2.x/3.x/4.x flag a directory through the header flags word: every
/// window/dictionary bit (bits 5–7) set, the value `7` that files never carry
/// (they hold a 0..=6 dictionary-size value instead). This is what UnRAR,
/// WinRAR and python-rarfile (`RAR_FILE_DIRECTORY = 0x00e0`) all read, and it is
/// host-independent — a Unix file's `st_mode` word can coincidentally include
/// the DOS `FILE_ATTRIBUTE_DIRECTORY` bit (`0o100664` = `attr & 0x10 != 0`),
/// so consulting the attribute word misreads such plain files as directories.
///
/// The old code looked at the attribute word (host-switched), so it both
/// misread Unix regular files whose mode had bit `0x10` set and missed OS/2
/// and Mac directories (read as 0-byte files); a later "union" fix kept the
/// attribute test, which reintroduced the Unix misread (Debian bug 1156755).
///
/// Only RAR 1.5 (`unp_ver < 20`), written before the window-bits marker
/// existed, flags a directory through the DOS attribute bit instead (UnRAR's
/// RAR15 exception).
fn rar4_is_directory(flags: u16, unp_ver: u8, attr: u32) -> bool {
    flags & 0x00e0 == 0x00e0 || (unp_ver < 20 && attr & 0x10 != 0)
}

/// Parse a RAR4 FILE_HEAD block body into the format-neutral `FileHeader`,
/// mapping fields to the common model (`format_version: 4`). File data offsets are
/// absolute within the stream.
fn parse_file_header(block: &Rar4Block) -> RarResult<FileHeader> {
    let h = &block.header;
    let start = 0usize;
    let head_end = h.len();
    if head_end < FILE_HEADER_FIXED {
        return Err(RarError::format("RAR4: file header too short"));
    }
    if block.flags & LONG_BLOCK == 0 {
        return Err(RarError::format("RAR4: file header missing data size"));
    }

    let pack_low = u32::from_le_bytes(h[start + 7..start + 11].try_into().unwrap()) as u64;
    let unp_low = u32::from_le_bytes(h[start + 11..start + 15].try_into().unwrap()) as u64;
    let host_os = h[start + 15];
    let file_crc = u32::from_le_bytes(h[start + 16..start + 20].try_into().unwrap());
    let file_time = u32::from_le_bytes(h[start + 20..start + 24].try_into().unwrap());
    let unp_ver = h[start + 24];
    let method = h[start + 25];
    let name_size = u16::from_le_bytes([h[start + 26], h[start + 27]]) as usize;
    let attr = u32::from_le_bytes(h[start + 28..start + 32].try_into().unwrap());
    let mut pos = start + 32;

    let (pack_size, unp_size) = if block.flags & FHD_LARGE != 0 {
        // The 64-bit high halves extend the fixed area; a crafted header can
        // set FHD_LARGE while head_size stops at the fixed 32 bytes, so check
        // the extent before slicing instead of relying on `name_end` below.
        if pos + 8 > head_end {
            return Err(RarError::format(
                "RAR4: FHD_LARGE header too short for 64-bit sizes",
            ));
        }
        let high_pack = u32::from_le_bytes(h[pos..pos + 4].try_into().unwrap()) as u64;
        let high_unp = u32::from_le_bytes(h[pos + 4..pos + 8].try_into().unwrap()) as u64;
        pos += 8;
        ((high_pack << 32) | pack_low, (high_unp << 32) | unp_low)
    } else {
        (pack_low, unp_low)
    };

    let name_end = pos
        .checked_add(name_size)
        .ok_or_else(|| RarError::format("RAR4: name size overflow"))?;
    if name_end > head_end {
        return Err(RarError::format("RAR4: file name extends past header"));
    }
    let name = decode_file_name(&h[pos..name_end], block.flags);
    // RAR4 stores the host's own separator (a Windows archive uses `\`); the
    // model keeps the portable `/` so names compare and extract uniformly.
    let name = name.replace('\\', "/");
    pos = name_end;

    let salt = if block.flags & FHD_SALT != 0 {
        let salt_end = pos
            .checked_add(8)
            .ok_or_else(|| RarError::format("RAR4: salt overflow"))?;
        if salt_end > head_end {
            return Err(RarError::format("RAR4: salt extends past header"));
        }
        let s: [u8; 8] = h[pos..salt_end].try_into().unwrap();
        pos = salt_end;
        Some(s)
    } else {
        None
    };

    // The extended-time area's deterministic extent marks where the nested
    // comment must start; no scanning (ext-time tick bytes can contain the
    // COMM_HEAD type byte).
    let ext_end = if block.flags & FHD_EXTTIME != 0 {
        ext_time_area_end(h, pos, head_end)
    } else {
        pos
    };

    // File comment: a nested COMM_HEAD (0x75) subblock set by the `FHD_COMMENT`
    // flag, sitting immediately after the extended-time area. Its own 16-bit
    // CRC covers the comment data and the outer file-header CRC stops before
    // it (see `header_crc_end`). The payload is decoded as UTF-8; an
    // even-length non-UTF-8 payload is read as UTF-16LE. `pos` is left
    // unchanged: the extended-time region is read from `pos` below.
    let comment = if block.flags & FHD_COMMENT != 0 {
        parse_file_comment(h, ext_end).0
    } else {
        None
    };

    // Extended time: four nibbles (mtime, ctime, atime, arctime) with
    // sub-second precision. The raw area is kept in `extra_data` (the edit
    // path copies it verbatim) and decoded into the three timestamps.
    let ext_time = if block.flags & FHD_EXTTIME != 0 {
        h[pos..head_end].to_vec()
    } else {
        Vec::new()
    };

    let ext = decode_ext_time(&ext_time);
    // The DOS field has 2-second resolution; an odd second is flagged in the
    // ext-time word.
    let mtime = dos_time_to_unix(file_time).wrapping_add(u32::from(ext.mtime_add_second));
    let mtime_ns = ext.mtime_ns;

    let is_directory = rar4_is_directory(block.flags, unp_ver, attr);

    // RAR4 host OS: 0 = MS-DOS, 1 = OS/2, 2 = Windows, 3 = Unix, 4 = Mac.
    // The writer stamps the running platform (`platform::rar4_host_os`),
    // so 2 and 3 are the pair our own archives carry. The model keeps the raw
    // byte so display can distinguish DOS/OS/2 from Windows;
    // `EntryMetadata::host_os` normalizes it onto the shared axis.
    let host_os_u64 = u64::from(host_os);

    // Data offset = where this block's data area starts on disk: past the
    // header's real on-disk size (head_size for plaintext blocks, or
    // 8 + align16(head_size) when the block was stored header-encrypted).
    let data_offset = block.header_end;

    let dict_bits = ((block.flags >> 5) & 7) as u8;
    if crate::tuning::present("RAR_RS_MTTIME") {
        eprintln!(
            "MTTIME rar4 header name={name} method=0x{method:02x} dict_bits={dict_bits} dict_bytes={}",
            if dict_bits >= 7 {
                0
            } else {
                (64u64 * 1024) << dict_bits
            }
        );
    }
    let fh = FileHeader {
        name,
        unpacked_size: unp_size,
        packed_size: pack_size,
        attributes: attr as u64,
        mtime,
        crc32_val: Some(file_crc),
        hash_type: MODEL_HASH_NONE,
        hash_value: None,
        // RAR4 methods are 0x30..=0x35 on disk; the shared model uses 0..=5.
        comp_method: method.wrapping_sub(RAR4_METHOD_STORE),
        comp_version: 0,
        comp_solid: block.flags & FHD_SOLID != 0,
        // Window-bits field (bits 5–7 of the flags word): `log2(window/64 KiB)`,
        // with 7 marking a directory block.
        comp_dict_size: dict_bits,
        host_os: host_os_u64,
        flags: block.flags as u64,
        file_flags: MODEL_FILE_FLAG_CRC32,
        extra_data: ext_time,
        is_directory,
        data_offset,
        format_version: 4,
        dict_size_bytes: None,
        mtime_ns,
        // RAR 3.x/4.x carry ctime/atime in the extended-time area (host Unix
        // uses true ctime; Windows the creation time), like the RAR5 records.
        ctime: ext.ctime.map(|(secs, ns)| (i64::from(secs), ns)),
        atime: ext.atime.map(|(secs, ns)| (i64::from(secs), ns)),
        owner: None,
        group: None,
        version: None,
        unp_ver,
        salt,
        legacy_head_crc: Some(block.head_crc),
        comment,
    };
    Ok(fh)
}

/// Decode a RAR4 member name, honoring the `FHD_UNICODE` extension when the
/// name carries the legacy-encoded UTF-16 payload.
pub(crate) fn decode_file_name(raw: &[u8], flags: u16) -> String {
    if flags & FHD_UNICODE == 0 {
        let end = raw
            .iter()
            .rposition(|b| *b != 0)
            .map(|i| i + 1)
            .unwrap_or(0);
        let bytes = &raw[..end];
        // Valid UTF-8 keeps the historical byte-identical pass-through;
        // otherwise Windows decodes with the system ANSI code page (e.g.
        // CP936) before falling back to the lossy replacement text.
        return match std::str::from_utf8(bytes) {
            Ok(text) => text.to_string(),
            Err(_) => decode_system_ansi(bytes)
                .unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned()),
        };
    }

    let Some(zero_pos) = raw.iter().position(|b| *b == 0) else {
        return String::from_utf8_lossy(raw).into_owned();
    };
    if zero_pos + 1 >= raw.len() {
        return String::from_utf8_lossy(&raw[..zero_pos]).into_owned();
    }

    let fallback = &raw[..zero_pos];
    let high_byte = raw[zero_pos + 1];
    let encoded = &raw[zero_pos + 2..];
    let mut pos = 0usize;
    let mut flag_byte = 0u8;
    let mut flag_bits = 0u8;
    let mut dst_pos = 0usize;
    let mut units = Vec::new();

    while pos < encoded.len() {
        if flag_bits == 0 {
            flag_byte = encoded[pos];
            pos += 1;
            flag_bits = 8;
        }
        let mode = flag_byte >> 6;
        flag_byte <<= 2;
        flag_bits -= 2;

        match mode {
            0 => {
                let Some(&low) = encoded.get(pos) else {
                    return String::from_utf8_lossy(raw).into_owned();
                };
                pos += 1;
                units.push(u16::from(low));
                dst_pos += 1;
            }
            1 => {
                let Some(&low) = encoded.get(pos) else {
                    return String::from_utf8_lossy(raw).into_owned();
                };
                pos += 1;
                units.push((u16::from(high_byte) << 8) | u16::from(low));
                dst_pos += 1;
            }
            2 => {
                let Some((&low, &high)) = encoded.get(pos).zip(encoded.get(pos + 1)) else {
                    return String::from_utf8_lossy(raw).into_owned();
                };
                pos += 2;
                units.push((u16::from(high) << 8) | u16::from(low));
                dst_pos += 1;
            }
            3 => {
                let Some(&length_byte) = encoded.get(pos) else {
                    return String::from_utf8_lossy(raw).into_owned();
                };
                pos += 1;
                let (count, correction, high) = if length_byte & 0x80 != 0 {
                    let Some(&correction) = encoded.get(pos) else {
                        return String::from_utf8_lossy(raw).into_owned();
                    };
                    pos += 1;
                    ((length_byte & 0x7f) as usize + 2, correction, high_byte)
                } else {
                    (length_byte as usize + 2, 0, 0)
                };
                for _ in 0..count {
                    let low = fallback
                        .get(dst_pos)
                        .copied()
                        .unwrap_or(b'?')
                        .wrapping_add(correction);
                    units.push((u16::from(high) << 8) | u16::from(low));
                    dst_pos += 1;
                }
            }
            _ => unreachable!("2-bit filename mode"),
        }
    }

    char::decode_utf16(units)
        .map(|u| u.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// Convert a RAR4 MS-DOS date/time (10/6/6 packed fields) to a Unix
/// timestamp. The conversion is shared with RAR 1.3/1.4; see
/// [`crate::format::dispatch::dos_time::dos_time_to_unix`].
pub(crate) use crate::format::dispatch::dos_time::dos_time_to_unix;

/// Whether a RAR4 member's payload uses the STORE method.
pub(crate) fn is_stored(comp_method: u8) -> bool {
    comp_method == 0
}

/// The timestamps decoded from an `FHD_EXTTIME` area (see [`decode_ext_time`]).
struct ExtTimes {
    /// The header's DOS mtime is an even second; this adds the odd one.
    mtime_add_second: bool,
    mtime_ns: Option<u32>,
    /// ctime/atime as `(seconds, nanoseconds)`; `None` when absent.
    ctime: Option<(u32, u32)>,
    atime: Option<(u32, u32)>,
}

/// Decode the RAR4 extended-time area. The 16-bit flags word holds four
/// nibbles — mtime, ctime, atime, arctime from the top — each encoding PRESENT
/// (`0x8`), ADD_SECOND (`0x4`) and a 0..=3 sub-second byte count. A field's
/// sub-second bytes arrive high-end first into a 24-bit 100-ns tick
/// accumulator; mtime reuses the header's own DOS field, ctime and atime carry
/// a 4-byte DOS time of their own before their bytes (with their own
/// ADD_SECOND), and arctime is never materialized. Mirrors unrar's
/// `ReadExtTime`; verified against WinRAR 6.23 `-ma4 -tsc -tsa`.
fn decode_ext_time(ext_time: &[u8]) -> ExtTimes {
    const PRESENT: u8 = 0x8;
    const ADD_SECOND: u8 = 0x4;
    const TICK_NANOSECONDS: u32 = 100;

    let mut out = ExtTimes {
        mtime_add_second: false,
        mtime_ns: None,
        ctime: None,
        atime: None,
    };
    let Some(flags) = ext_time
        .get(..2)
        .and_then(|bytes| <[u8; 2]>::try_from(bytes).ok())
        .map(u16::from_le_bytes)
    else {
        return out;
    };
    let mut pos = 2usize;
    for (index, shift) in [12u32, 8, 4, 0].into_iter().enumerate() {
        let nibble = ((flags >> shift) & 0xf) as u8;
        if nibble & PRESENT == 0 {
            continue;
        }
        let add_second = nibble & ADD_SECOND != 0;
        // ctime/atime carry their own 4-byte DOS time; mtime reuses the
        // header's field and arctime is never materialized.
        let secs = match index {
            1 | 2 => {
                let Some(bytes) = ext_time.get(pos..pos + 4) else {
                    return out;
                };
                pos += 4;
                let raw = u32::from_le_bytes(bytes.try_into().unwrap());
                Some(dos_time_to_unix(raw).wrapping_add(u32::from(add_second)))
            }
            0 => {
                out.mtime_add_second = add_second;
                None
            }
            _ => None,
        };
        let count = usize::from(nibble & 0x3);
        let Some(bytes) = ext_time.get(pos..pos + count) else {
            return out;
        };
        pos += count;
        let mut ticks = 0u32;
        for &byte in bytes {
            ticks = (u32::from(byte) << 16) | (ticks >> 8);
        }
        let ns = ticks * TICK_NANOSECONDS;
        match index {
            0 => out.mtime_ns = Some(ns),
            1 => out.ctime = Some((secs.unwrap_or_default(), ns)),
            2 => out.atime = Some((secs.unwrap_or_default(), ns)),
            _ => {}
        }
    }
    out
}

/// Locate the nested `COMM_HEAD` (0x75) file-comment subblock in a `FILE_HEAD`'s
/// trailing area, byte by byte. `tail` must start at the first byte that can
/// begin a comment block (i.e. the extended-time region). Returns
/// `(block_start, data_start, data_end)` as offsets relative to `tail`, or
/// `None` when no comment block is present.
///
/// The reader no longer uses this: the comment sits immediately after the
/// extended-time area, whose length is derived from its flags word (see
/// [`file_header_crc_end`]). This scan remains for the edit path, where a
/// header is rewritten in place and the comment may sit anywhere.
pub(crate) fn find_comment_block_start(tail: &[u8]) -> Option<(usize, usize, usize)> {
    let mut i = 0;
    while i + 7 <= tail.len() {
        if tail[i + 2] == COMM_HEAD
            && let Some(found) = comment_block_at(tail, i)
        {
            return Some(found);
        }
        i += 1;
    }
    None
}

/// Locate and decode a RAR 3.x/4.x per-file comment (`FHD_COMMENT`). The
/// comment envelope must begin at `start`, the byte just past the
/// extended-time area. Returns the decoded text and the byte length the
/// comment block occupies (`0` when absent).
fn parse_file_comment(header: &[u8], start: usize) -> (Option<Vec<u8>>, usize) {
    match comment_block_at(header, start) {
        Some((i, data_start, data_end)) => {
            // WinRAR stores file comments uncompressed (method 0x30); other
            // methods are rare and best-effort (raw bytes) here.
            let raw = &header[data_start..data_end];
            (Some(decode_comment_text(raw)), data_end - i)
        }
        None => (None, 0),
    }
}

/// Decode a comment payload to raw text bytes. UTF-8 is kept as-is; an
/// even-length non-UTF-8 payload is treated as UTF-16LE (WinRAR's comment
/// encoding for non-ASCII content).
fn decode_comment_text(payload: &[u8]) -> Vec<u8> {
    if std::str::from_utf8(payload).is_ok() || !payload.len().is_multiple_of(2) {
        return payload.to_vec();
    }
    let (units, _) = payload.as_chunks::<2>();
    let units: Vec<u16> = units
        .iter()
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .collect();
    if units.iter().any(|u| (0xD800..=0xDFFF).contains(u)) {
        return payload.to_vec();
    }
    String::from_utf16_lossy(&units).into_bytes()
}

pub(crate) mod policy;

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a COMM_HEAD (0x75) file-comment subblock wrapping `payload`.
    /// Layout verified against a genuine RAR2 comment block.
    fn comm_block(payload: &[u8]) -> Vec<u8> {
        let head_size = 13 + payload.len();
        let mut b = vec![0u8; 13];
        b[2] = COMM_HEAD; // head type
        b[5..7].copy_from_slice(&(head_size as u16).to_le_bytes());
        b[7..9].copy_from_slice(&(payload.len() as u16).to_le_bytes()); // unp_size
        b[9] = 29; // unp ver
        b[10] = 0x30; // method (store)
        b.extend_from_slice(payload);
        b
    }

    /// Valid UTF-8 names stay byte-identical through the decoder (the ANSI
    /// or lossy fallbacks must not engage).
    #[test]
    fn decode_file_name_passes_valid_utf8_through() {
        let name = "目录/中文文件.txt";
        assert_eq!(decode_file_name(name.as_bytes(), 0), name);
    }

    #[test]
    fn decode_ext_time_applies_add_second() {
        // mtime PRESENT|ADD_SECOND, one 100-ns tick.
        let times = decode_ext_time(&[0x00u8, 0xF0, 0x01, 0x00, 0x00]);
        assert!(times.mtime_add_second);
        assert_eq!(times.mtime_ns, Some(100));
        assert_eq!((times.ctime, times.atime), (None, None));

        // ADD_SECOND without ticks is still a present refinement.
        let times = decode_ext_time(&[0x00, 0xC0]);
        assert!(times.mtime_add_second);
        assert_eq!(times.mtime_ns, Some(0));

        // No PRESENT bit: nothing to apply.
        let times = decode_ext_time(&[0x00, 0x00]);
        assert!(!times.mtime_add_second);
        assert_eq!(
            (times.mtime_ns, times.ctime, times.atime),
            (None, None, None)
        );
    }

    /// The exact `FHD_EXTTIME` area WinRAR 6.23 writes for `-ma4 -tsc -tsa`
    /// on a file with mtime `…:01.123456`, ctime `…:35.198231` and
    /// atime `…:41.5` decodes to those timestamps.
    #[test]
    fn decode_ext_time_matches_a_winrar_vector() {
        let ext = [
            0xf0, 0xff, // mtime|ctime|atime all PRESENT|ADD_SECOND, 3 tick bytes
            0x80, 0xd6, 0x12, // mtime ticks 1_234_560
            0x71, 0x95, 0x76, 0x5d, // ctime DOS 0x5d76_9571
            0x66, 0x3f, 0x1e, // ctime ticks 1_982_310
            0x54, 0xa3, 0x2d, 0x51, // atime DOS 0x512d_a354
            0x40, 0x4b, 0x4c, // atime ticks 5_000_000
        ];
        let times = decode_ext_time(&ext);
        assert!(times.mtime_add_second);
        assert_eq!(times.mtime_ns, Some(123_456_000));
        assert_eq!(
            times.ctime,
            Some((dos_time_to_unix(0x5d76_9571).wrapping_add(1), 198_231_000))
        );
        assert_eq!(
            times.atime,
            Some((dos_time_to_unix(0x512d_a354).wrapping_add(1), 500_000_000))
        );
    }

    #[test]
    fn parses_ascii_file_comment() {
        let tail = comm_block(b"release notes");
        let (c, len) = parse_file_comment(&tail, 0);
        assert_eq!(c.unwrap(), b"release notes");
        assert_eq!(len, tail.len());
    }

    #[test]
    fn parses_utf16_file_comment() {
        let payload: Vec<u8> = "注".encode_utf16().fold(Vec::new(), |mut v, u| {
            v.extend_from_slice(&u.to_le_bytes());
            v
        });
        let tail = comm_block(&payload);
        let (c, _) = parse_file_comment(&tail, 0);
        assert_eq!(c.unwrap(), "注".as_bytes());
    }

    #[test]
    fn no_comment_returns_none() {
        // A FILE_HEAD (0x74) with no trailing COMM_HEAD subblock.
        let tail = [0u8, 1, FILE_HEAD, 0, 0, 0, 0];
        assert!(parse_file_comment(&tail, 0).0.is_none());
    }

    /// A nested COMM_HEAD with LONG_BLOCK and a crafted ADD_SIZE near 2^32 must
    /// not overflow `usize` in `start + 17 + add` on a 32-bit host: the
    /// envelope is rejected (no comment), not panicked.
    #[test]
    fn comment_block_rejects_add_size_overflow() {
        let mut tail = vec![0u8; 11];
        tail[2] = COMM_HEAD;
        tail[3..5].copy_from_slice(&LONG_BLOCK.to_le_bytes());
        tail[5..7].copy_from_slice(&11u16.to_le_bytes()); // head_size
        tail[7..11].copy_from_slice(&u32::MAX.to_le_bytes()); // ADD_SIZE
        assert_eq!(comment_block_at(&tail, 0), None);
    }

    #[test]
    fn long_block_comment_is_located() {
        // LONG_BLOCK: prefix + 4-byte add_size, then the 6-byte comment body.
        let payload = b"long form";
        let add_size = payload.len() as u32;
        let head_size = 17 + payload.len();
        let mut b = vec![0u8; 11];
        b[2] = COMM_HEAD;
        b[3..5].copy_from_slice(&LONG_BLOCK.to_le_bytes());
        b[5..7].copy_from_slice(&(head_size as u16).to_le_bytes());
        b[7..11].copy_from_slice(&add_size.to_le_bytes());
        b.extend_from_slice(&[0, 0, 29, 0x30, 0, 0]); // unp_size, unp_ver, method, comm_crc
        b.extend_from_slice(payload);
        let (c, len) = parse_file_comment(&b, 0);
        assert_eq!(c.unwrap(), payload);
        assert_eq!(len, b.len());
    }

    /// The directory marker is host-independent: every window bit (0x00e0) of
    /// the header flags, with a RAR 1.5 (`unp_ver < 20`) fallback to the DOS
    /// attribute bit. Unix plain-file modes must NOT classify as directories,
    /// even when a low bit like 0x10 is set (Debian bug 1156755).
    #[test]
    fn directory_flag_is_host_independent() {
        // RAR 2.x+ directory: all window bits set (unp_ver >= 20).
        assert!(rar4_is_directory(0x00e0, 20, 0));
        // The flags word carries LONG_BLOCK etc. alongside the window bits.
        assert!(rar4_is_directory(0x80e0, 29, 0o100644));
        // A plain file: window bits hold a dictionary size (< 7) even when
        // the Unix st_mode word has a mode bit (`0x10` = group-write of
        // `0o664`) set.
        assert!(!rar4_is_directory(0x0080, 20, 0o100664));
        assert!(!rar4_is_directory(0x0020, 20, 0o100664));
        // Unix S_IFDIR mode in the high word is not what marks a dir.
        assert!(!rar4_is_directory(0x0000, 20, 0o040755 << 16));
        // RAR 1.5 fallback: unp_ver < 20 uses the DOS attribute bit.
        assert!(rar4_is_directory(0x0000, 15, 0x10)); // DOS directory bit
        // A Unix mode in the attribute word is not the RAR 1.5 marker; only
        // the DOS `0x10` bit counts (0o040755 = 0x81ed has it clear).
        assert!(!rar4_is_directory(0x0001, 15, 0o040755));
        assert!(!rar4_is_directory(0x0000, 15, 0x20)); // archive bit, a file
        // The fallback must not leak past unp_ver 20.
        assert!(!rar4_is_directory(0x0000, 20, 0x10));
    }

    #[test]
    fn ext_time_length_follows_the_nibble_word() {
        // mtime PRESENT + 3 tick bytes.
        assert_eq!(ext_time_area_len(&[0x00, 0xF0, 0, 0, 0]), Some(5));
        // mtime PRESENT + 0 tick bytes (ADD_SECOND only).
        assert_eq!(ext_time_area_len(&[0x00, 0xC0]), Some(2));
        // mtime + ctime (4-byte DOS time + 2 tick bytes).
        assert_eq!(ext_time_area_len(&[0x00, 0xBA, 0, 0, 0, 0, 0, 0]), Some(11));
        // No nibbles set: just the flags word.
        assert_eq!(ext_time_area_len(&[0x00, 0x00]), Some(2));
        // An absent flags word has no length.
        assert_eq!(ext_time_area_len(&[0x00]), None);
    }

    /// An ext-time area whose tick bytes contain `0x75` at the offset the old
    /// byte scanner keyed on must not shift the comment boundary: the extent
    /// comes from the flags nibbles, so the header CRC (which covers the
    /// ext-time area) still validates and the real comment is found after it.
    #[test]
    fn ext_time_0x75_byte_does_not_shift_the_comment_boundary() {
        let name = b"t.bin";
        let flags = LONG_BLOCK | FHD_EXTTIME | FHD_COMMENT;
        let mut header = vec![0u8; FILE_HEADER_FIXED];
        header[2] = FILE_HEAD;
        header[3..5].copy_from_slice(&flags.to_le_bytes());
        header[26..28].copy_from_slice(&(name.len() as u16).to_le_bytes());
        header.extend_from_slice(name);
        // Ext-time flags word 0xB800: mtime PRESENT with 3 tick bytes and
        // ctime PRESENT with none -> 2 + 3 + 4 = 9 bytes. The first mtime
        // tick byte is 0x75 and the ctime DOS bytes [13, 0] look like a
        // plausible non-LONG_BLOCK comment at offset 0 to the old scanner.
        let ext = [0x00u8, 0xB8, 0x75, 0x00, 0x00, 0x0D, 0x00, 0x00, 0x00];
        header.extend_from_slice(&ext);
        let ext_end = header.len();
        let comment = comm_block(b"real comment");
        header.extend_from_slice(&comment);
        let head_size = header.len() as u16;
        header[5..7].copy_from_slice(&head_size.to_le_bytes());
        // HEAD_CRC covers fixed + name + ext-time, stopping at the comment.
        let crc = (crate::crc32::crc32(&header[2..ext_end]) & 0xffff) as u16;
        header[..2].copy_from_slice(&crc.to_le_bytes());

        assert_eq!(
            file_header_crc_end(&header),
            ext_end,
            "the ext-time nibbles locate the comment, not the 0x75 byte"
        );
        let block = headers::envelope::read_envelope(0, header, u64::from(head_size), true, false)
            .expect("valid envelope and header CRC");
        let fh = parse_file_header(&block).expect("parse");
        assert_eq!(fh.comment.as_deref(), Some(&b"real comment"[..]));
    }

    /// The shared envelope reader rejects a bad HEAD_CRC when asked to
    /// verify, and a `head_size`-7 block with LONG_BLOCK (no room for the
    /// 4-byte ADD_SIZE) either way instead of slicing past the buffer.
    #[test]
    fn read_envelope_rejects_bad_crc_and_short_long_block() {
        // A well-formed 13-byte MAIN header with its CRC corrupted.
        let mut main = crate::format::rar4::write::build_main_header(0).to_vec();
        main[0] ^= 0xff;
        let err = headers::envelope::read_envelope(0, main, 13, true, false).unwrap_err();
        assert!(matches!(err, RarError::Crc { .. }), "got {err}");

        // head_size 7 + LONG_BLOCK: the ADD_SIZE field is out of bounds.
        let mut short = vec![0u8; 7];
        short[0..2].copy_from_slice(&0xFFFFu16.to_le_bytes()); // "no CRC" sentinel
        short[2] = FILE_HEAD;
        short[3..5].copy_from_slice(&LONG_BLOCK.to_le_bytes());
        short[5..7].copy_from_slice(&7u16.to_le_bytes());
        for verify in [true, false] {
            let err =
                headers::envelope::read_envelope(0, short.clone(), 7, verify, false).unwrap_err();
            assert!(
                matches!(err, RarError::Format(_)),
                "verify={verify}: expected a format error, got {err}"
            );
        }
    }

    /// A crafted FILE_HEAD can set FHD_LARGE while `head_size` stops at the
    /// fixed 32 bytes; the parser must reject it instead of slicing past the
    /// header for the 64-bit high halves.
    #[test]
    fn fhd_large_header_without_high_sizes_is_rejected() {
        let flags = LONG_BLOCK | FHD_LARGE;
        let mut header = vec![0u8; FILE_HEADER_FIXED];
        header[2] = FILE_HEAD;
        header[3..5].copy_from_slice(&flags.to_le_bytes());
        header[5..7].copy_from_slice(&(FILE_HEADER_FIXED as u16).to_le_bytes());
        let block = Rar4Block {
            head_crc: 0,
            head_type: FILE_HEAD,
            flags,
            offset: 0,
            header_end: FILE_HEADER_FIXED as u64,
            total_size: FILE_HEADER_FIXED as u64,
            add_size: 0,
            header,
            raw_header: None,
            damaged: false,
        };
        let err = parse_file_header(&block).unwrap_err();
        assert!(
            matches!(err, RarError::Format(_)),
            "expected a format error, got {err}"
        );
    }

    /// A wrong password (or a crafted block) can decrypt to `head_size = 7`
    /// with LONG_BLOCK set: there is no room for the data-size field, so the
    /// helper must reject the block instead of slicing `[7..11]`. A plaintext
    /// block reports the structural error; an encrypted one collapses to
    /// `WrongPassword` (RAR4 has no password check value).
    #[test]
    fn header_with_long_block_but_short_head_size_is_rejected() {
        let mut header = vec![0u8; 7];
        header[2] = FILE_HEAD;
        header[3..5].copy_from_slice(&LONG_BLOCK.to_le_bytes());
        header[5..7].copy_from_slice(&7u16.to_le_bytes());

        let err = read_block(
            &mut std::io::Cursor::new(header.clone()),
            false,
            None,
            EnvelopePolicy::REPAIR,
        )
        .unwrap_err();
        assert!(
            matches!(err, RarError::Format(_)),
            "expected a format error, got {err}"
        );

        let (encrypted, _) =
            crate::format::rar4::write::encrypt_block_header(&header, "pw").unwrap();
        let err = read_block(
            &mut std::io::Cursor::new(encrypted),
            true,
            Some(b"pw"),
            EnvelopePolicy::REPAIR,
        )
        .unwrap_err();
        assert!(matches!(err, RarError::WrongPassword), "got {err}");
    }
}
