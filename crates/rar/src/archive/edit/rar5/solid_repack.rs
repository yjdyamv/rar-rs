//! Shared solid-chain rewrite: read → decode → verify → recompress →
//! emit, behind the [`ChunkReader`] seam.
//!
//! The single-volume (plan-driven) and multi-volume (re-split) rewrites
//! differ only in where the original bytes come from and what name the
//! rebuilt member carries, so the pipeline lives here once and each caller
//! supplies its reader adapter (a single archive file or a lazy set of
//! volume files).

use super::Replacement;
use crate::archive::{DecryptedPayload, RarArchive};
use crate::codec::lzss_huff::{self as compression, DecoderState, EncoderState};
use crate::engine::MemberPlan;
use crate::error::RarResult;
use crate::format::rar5::COMP_METHOD_STORE;
use crate::format::rar5::headers::retain_extra_records;
use crate::format::rar5::read::payload::ChunkReader;
use crate::format::rar5::{
    EXTRA_FILE_ENCRYPTION, EXTRA_FILE_HASH, EXTRA_FILE_OWNER, EXTRA_FILE_TIME,
};

/// Shared window/encoder state of the solid chain being rewritten.
///
/// Created at the chain's first member from its dictionary size; the
/// STORE fallback resets the encoder and clears the solid flag exactly like
/// the sequential writer, so a rewritten member's solid bit always matches
/// the state the next member will decode against.
pub(crate) struct SolidChainState {
    dec: DecoderState,
    enc: EncoderState,
    /// The active encoder's dictionary and codec. A replacement may start a
    /// new run without resetting the decoder for the original chain.
    encoded_window: Option<(u8, Option<u64>)>,
}

impl SolidChainState {
    /// Start a chain at the window the head member declares (already
    /// resolved through `member_dict_window`: RAR5's 4-bit log, RAR7's byte
    /// count, rounded up to a power of two and capped by `-mdx`).
    pub(crate) fn start(window: usize) -> RarResult<Self> {
        Ok(Self {
            dec: DecoderState::try_new(window)?,
            enc: EncoderState::default(),
            encoded_window: None,
        })
    }

    /// Grow the decoder window when the member about to be decoded declares
    /// a dictionary larger than the chain head's (official archives do this;
    /// the extraction path grows the same way). Without it, distances in the
    /// existing packed stream exceed the ring and the member decodes to
    /// wrong bytes.
    fn grow_to_member_dict(&mut self, archive: &RarArchive, idx: usize) -> RarResult<()> {
        let window = crate::format::rar5::read::decode::member_dict_window(
            archive,
            idx,
            &crate::options::DecodeSpec::default(),
        )?;
        if window > self.dec.window_capacity() {
            self.dec.try_grow_window(window)?;
        }
        Ok(())
    }

    /// Decode member `idx` with the shared decoder window, verifying its
    /// integrity and advancing the chain without emitting anything. Deleted
    /// members use this so the following members still decode against the
    /// right window.
    pub(crate) fn decode_member<R: ChunkReader + ?Sized>(
        &mut self,
        archive: &mut RarArchive,
        reader: &mut R,
        idx: usize,
    ) -> RarResult<Vec<u8>> {
        self.grow_to_member_dict(archive, idx)?;
        let hdr = &archive.entries[idx].header;
        if hdr.packed_size == 0 && hdr.unpacked_size == 0 {
            return Ok(Vec::new());
        }
        let payload = archive.read_member_packed(reader, idx)?;
        let mut raw_data = Vec::new();
        crate::format::rar5::read::payload::decode_member(
            hdr,
            &payload,
            Some(&mut self.dec),
            &mut raw_data,
        )?;
        let crc = crc32fast::hash(&raw_data);
        let blake = hdr
            .hash_value
            .map(|_| crate::format::rar5::blake2sp::hash(&raw_data));
        crate::format::rar5::read::verify::verify_integrity(
            archive,
            idx,
            crc,
            blake,
            payload.params.as_ref(),
            payload.keys.as_ref(),
        )?;
        Ok(raw_data)
    }

    /// Decode and recompress member `idx` (a kept chain member), emitting
    /// the rebuilt file entry under `name` (the original name or a rename).
    pub(crate) fn recompress_member<R: ChunkReader + ?Sized>(
        &mut self,
        archive: &mut RarArchive,
        reader: &mut R,
        idx: usize,
        name: &str,
    ) -> RarResult<()> {
        let data = self.decode_member(archive, reader, idx)?;
        self.emit_encoded(archive, idx, name, &data, None)
    }

    /// Advance the original decoder before encoding the new content, so
    /// successors can still refer back to the replaced member's old bytes.
    pub(super) fn replace_solid_member<R: ChunkReader + ?Sized>(
        &mut self,
        archive: &mut RarArchive,
        reader: &mut R,
        idx: usize,
        replacement: &Replacement,
    ) -> RarResult<()> {
        self.decode_member(archive, reader, idx)?;
        self.emit_replacement(archive, idx, replacement)
    }

    fn emit_replacement(
        &mut self,
        archive: &mut RarArchive,
        idx: usize,
        replacement: &Replacement,
    ) -> RarResult<()> {
        let name = archive.entries[idx].header.name.clone();
        self.emit_encoded(archive, idx, &name, &replacement.data, Some(replacement))
    }

    /// Recompression preserves the original FILE_TIME records; a replacement
    /// supplies a new modification time and discards the previous records.
    fn emit_encoded(
        &mut self,
        archive: &mut RarArchive,
        idx: usize,
        name: &str,
        data: &[u8],
        replacement: Option<&Replacement>,
    ) -> RarResult<()> {
        let new_time = replacement.map(|r| (r.mtime, r.mtime_ns));
        // Cloned so the header borrow does not outlive the encoding below.
        let hdr = archive.entries[idx].header.clone();

        let plain_crc = crc32fast::hash(data);
        let incoming = replacement.and_then(|r| r.incoming.as_ref());
        let encoding = incoming.map(|file| file.encoding);
        let blake = encoding.map_or(hdr.hash_value.is_some(), |e| e.blake2);
        let plain_blake = blake.then(|| crate::format::rar5::blake2sp::hash(data));
        let (level, window) = if let Some(e) = encoding {
            use crate::format::rar5::write::layout::{DICT_BASE_FLOOR, dict_params_for};
            let level = e.level.get();
            (
                level,
                dict_params_for(
                    data.len(),
                    e.dict_size_log,
                    e.dict_size_bytes,
                    level,
                    e.force_v70,
                    DICT_BASE_FLOOR,
                ),
            )
        } else {
            (
                hdr.comp_method,
                (encoder_dict_log(&hdr), hdr.dict_size_bytes),
            )
        };
        if self.encoded_window.is_some_and(|old| old != window) {
            self.enc.reset();
            self.encoded_window = None;
        }
        let variant = crate::version::ArchiveVersion::v50_or_v70(window.1.is_some());
        let packed = compression::encode_chunked(
            data,
            compression::EncodeOptions {
                chunk_size: crate::codec::DEFAULT_CHUNK_SIZE,
                state: Some(&mut self.enc),
                is_final: true,
                variant,
                ..compression::EncodeOptions::new(level, window.0)
            },
        )?;

        // The solid bit describes the window on entry, not the one this
        // member leaves for its successor. STORE uses neither window.
        let has_predecessor = self.encoded_window.is_some();
        let (method, dict_size_log, dict_size_bytes, payload) = if packed.len() >= data.len() {
            // Compression is a net loss: STORE resets the chain, matching
            // the sequential add_file path.
            self.enc.reset();
            self.encoded_window = None;
            (COMP_METHOD_STORE, 0u8, None, data.to_vec())
        } else {
            self.encoded_window = Some(window);
            (level, window.0, window.1, packed)
        };
        // A read credential alone must not encrypt plain members. Only an
        // explicit write requirement overrides that rule, and only for the
        // replacement itself, never the rest of its solid chain.
        let member_encrypted = crate::crypto::parse_encryption_extra(&hdr.extra_data)?.is_some();
        let password = if member_encrypted || replacement.is_some_and(|r| r.encrypt) {
            archive.password.as_deref()
        } else {
            None
        };
        let (header_crc, mut extra_data, stored_hash, encr) =
            crate::format::rar5::write::emit::payload_extra_and_crc(
                password,
                archive.kdf_strength,
                plain_crc,
                plain_blake,
            );
        // Carry the member's own metadata records (nanosecond/ctime/atime
        // FILE_TIME, OWNER, ...) over to the rebuilt header; the ENCR/HASH
        // records just rebuilt are dropped from the old set (a fresh
        // encryption session invalidates the old ENCR), and a content replace
        // also drops the stale FILE_TIME record.
        let mut drop_records = vec![EXTRA_FILE_ENCRYPTION, EXTRA_FILE_HASH];
        if new_time.is_some() {
            drop_records.push(EXTRA_FILE_TIME);
        }
        if incoming.is_some() {
            drop_records.push(EXTRA_FILE_OWNER);
        }
        let kept = retain_extra_records(&hdr.extra_data, &drop_records);
        extra_data.extend_from_slice(&kept);
        // On Windows (and for sub-second times) the time travels in a
        // FILE_TIME record, not the 4-byte Unix field, so the reader would
        // otherwise see mtime 0; rebuild the record from the new mtime.
        if let Some(file) = incoming {
            extra_data.extend_from_slice(file.metadata.time_extra.as_deref().unwrap_or_default());
            extra_data.extend_from_slice(file.metadata.owner_extra.as_deref().unwrap_or_default());
        } else if let Some((mtime, mtime_ns)) = new_time
            && (crate::format::rar5::write::emit::time_uses_windows_record() || mtime_ns != 0)
        {
            extra_data.extend_from_slice(
                &crate::format::rar5::headers::file_time_extra_record_windows(
                    Some((i64::from(mtime), mtime_ns as u32)),
                    None,
                    None,
                ),
            );
        }
        let payload =
            crate::format::rar5::write::emit::encrypt_payload_with(encr.as_ref(), &payload);
        crate::format::rar5::write::emit::write_file_entry(
            archive,
            &MemberPlan {
                name: name.to_string(),
                unpacked_size: data.len() as u64,
                file_crc: header_crc,
                method,
                dict_size_log,
                dict_size_bytes,
                extra_data,
                attrs: incoming.map_or(hdr.attributes, |file| file.metadata.attrs),
                mtime: new_time.map_or(hdr.mtime, |(mtime, _)| mtime),
                solid: has_predecessor && self.encoded_window.is_some(),
                stored_hash,
            },
            &payload,
        )?;
        Ok(())
    }
}

impl RarArchive {
    /// Read the full packed (and decrypted, when applicable) payload of a
    /// member through any [`ChunkReader`], with the archive's password and
    /// packed-size bound. Shared by the chain rewrite and the verbatim
    /// re-split path.
    pub(crate) fn read_member_packed<R: ChunkReader + ?Sized>(
        &self,
        reader: &mut R,
        idx: usize,
    ) -> RarResult<DecryptedPayload> {
        let entry = &self.entries[idx];
        let hdr = &entry.header;
        crate::format::rar5::read::payload::read_packed(
            reader,
            hdr,
            &entry.chunks,
            &hdr.name,
            self.password.as_deref(),
            crate::format::rar5::read::payload::PayloadLimits {
                max_packed: crate::options::DecodeSpec::default().max_packed_bytes(),
                max_kdf_strength: self.read_ctx().read_limits.max_kdf_strength,
                allow_truncated: false,
            },
            || Ok(()),
        )
    }

    /// The planner has verified this member needs no shared window.
    pub(super) fn emit_standalone_replacement(
        &mut self,
        idx: usize,
        replacement: &Replacement,
    ) -> RarResult<()> {
        let window = crate::format::rar5::read::decode::member_dict_window(
            self,
            idx,
            &crate::options::DecodeSpec::default(),
        )?;
        let mut state = SolidChainState::start(window)?;
        state.emit_replacement(self, idx, replacement)
    }
}

/// The dictionary log the encoder window is sized from when a member is
/// recompressed. RAR7 carries the dictionary as a byte count (possibly
/// non-power-of-two) whose 5-bit log does not fit the 4-bit
/// `comp_dict_size`; use the byte count when present and cap at the
/// writer's 4 GiB window (log 15).
fn encoder_dict_log(hdr: &crate::model::FileHeader) -> u8 {
    let Some(bytes) = hdr.dict_size_bytes else {
        return hdr.comp_dict_size;
    };
    let mut log = 0u8;
    while log < 15 && (128u64 * 1024) << (log + 1) <= bytes {
        log += 1;
    }
    log
}
