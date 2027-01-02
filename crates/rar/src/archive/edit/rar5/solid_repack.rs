//! Shared solid-chain rewrite: read → decode → verify → recompress →
//! emit, behind the [`ChunkReader`] seam.
//!
//! The single-volume (plan-driven) and multi-volume (re-split) rewrites
//! differ only in where the original bytes come from and what name the
//! rebuilt member carries, so the pipeline lives here once and each caller
//! supplies its reader adapter (a single archive file or a lazy set of
//! volume files).

mod stream;

use super::Replacement;
use crate::archive::RarArchive;
use crate::codec::lzss_huff::{self as compression, DecoderState, EncoderState};
use crate::engine::MemberPlan;
use crate::error::RarResult;
use crate::format::rar5::COMP_METHOD_STORE;
use crate::format::rar5::headers::retain_extra_records;
use crate::format::rar5::read::decode::{VerifiedChecksums, decode_streamed};
use crate::format::rar5::read::payload::{ChunkReader, PackedInput};
use crate::format::rar5::{EXTRA_FILE_ENCRYPTION, EXTRA_FILE_HASH, EXTRA_FILE_TIME};

enum Payload<'a> {
    Memory(&'a [u8]),
    Scratch(std::fs::File, u64),
}

struct Encoded<'a> {
    payload: Payload<'a>,
    unpacked: u64,
    checksums: VerifiedChecksums,
    new_time: Option<(u32, u64)>,
}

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

    fn decode_to<R: ChunkReader + ?Sized>(
        dec: &mut DecoderState,
        archive: &RarArchive,
        reader: &mut R,
        idx: usize,
        out: &mut dyn std::io::Write,
    ) -> RarResult<VerifiedChecksums> {
        let entry = &archive.entries[idx];
        let limits = archive.rewrite_payload_limits();
        let input = PackedInput::new(
            reader,
            &entry.chunks,
            &entry.header.name,
            limits,
            archive.cancel.as_ref(),
        )?;
        let result = decode_streamed(
            input,
            &entry.header,
            limits,
            archive.password.as_deref(),
            out,
            Some(dec),
        );
        archive.check_cancel()?;
        result
    }

    fn begin_member(&mut self, hdr: &crate::model::FileHeader) {
        let window = (encoder_dict_log(hdr), hdr.dict_size_bytes);
        if self.encoded_window.is_some_and(|old| old != window) {
            self.enc.reset();
            self.encoded_window = None;
        }
        self.enc.begin_member();
    }

    /// The caller has emitted an unchanged header. Verify the old window
    /// while forwarding its original (possibly encrypted) packed bytes.
    pub(super) fn copy_prefix<R: ChunkReader + ?Sized>(
        &mut self,
        archive: &mut RarArchive,
        reader: &mut R,
        idx: usize,
    ) -> RarResult<()> {
        self.grow_to_member_dict(archive, idx)?;
        let entry = &archive.entries[idx];
        let limits = archive.rewrite_payload_limits();
        let input = PackedInput::new(
            reader,
            &entry.chunks,
            &entry.header.name,
            limits,
            archive.cancel.as_ref(),
        )?
        .forward_to(archive.stream.as_mut().unwrap());
        decode_streamed(
            input,
            &entry.header,
            limits,
            archive.password.as_deref(),
            &mut std::io::sink(),
            Some(&mut self.dec),
        )?;
        archive.check_cancel()
    }

    /// A successor may still depend on deleted or replaced bytes. Advance
    /// and verify the old decoder without retaining that member's plaintext.
    pub(super) fn advance<R: ChunkReader + ?Sized>(
        &mut self,
        archive: &RarArchive,
        reader: &mut R,
        idx: usize,
    ) -> RarResult<()> {
        self.grow_to_member_dict(archive, idx)?;
        Self::decode_to(&mut self.dec, archive, reader, idx, &mut std::io::sink())?;
        Ok(())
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
        self.grow_to_member_dict(archive, idx)?;
        let hdr = &archive.entries[idx].header;
        if hdr.unpacked_size > crate::codec::DEFAULT_CHUNK_SIZE as u64 {
            if !(1..=5).contains(&hdr.comp_method) {
                return Err(crate::error::RarError::unsupported(
                    "unknown Solid compression method",
                ));
            }
            self.begin_member(hdr);
            let mut sink = stream::RepackSink::new(archive, &mut self.enc, hdr)?;
            let decoded = Self::decode_to(&mut self.dec, archive, reader, idx, &mut sink);
            let (checksums, file, len) = sink.finish(decoded)?;
            let encoded = Encoded {
                payload: Payload::Scratch(file, len),
                unpacked: hdr.unpacked_size,
                checksums,
                new_time: None,
            };
            return self.emit(archive, idx, name, encoded);
        }
        let mut data = Vec::new();
        let checksums = Self::decode_to(&mut self.dec, archive, reader, idx, &mut data)?;
        self.emit_encoded(archive, idx, name, &data, checksums, None)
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
        self.advance(archive, reader, idx)?;
        self.emit_replacement(archive, idx, replacement)
    }

    fn emit_replacement(
        &mut self,
        archive: &mut RarArchive,
        idx: usize,
        replacement: &Replacement,
    ) -> RarResult<()> {
        let name = archive.entries[idx].header.name.clone();
        match replacement {
            Replacement::Bytes {
                data,
                mtime,
                mtime_ns,
            } => self.emit_encoded(
                archive,
                idx,
                &name,
                data,
                VerifiedChecksums {
                    crc: crc32fast::hash(data),
                    blake: archive.entries[idx]
                        .header
                        .hash_value
                        .map(|_| crate::format::rar5::blake2sp::hash(data)),
                },
                Some((*mtime, *mtime_ns)),
            ),
            Replacement::File(file) => {
                self.enc.reset();
                self.encoded_window = None;
                file.emit(archive, &name)
            }
        }
    }

    /// Recompression preserves the original FILE_TIME records; a replacement
    /// supplies a new modification time and discards the previous records.
    fn emit_encoded(
        &mut self,
        archive: &mut RarArchive,
        idx: usize,
        name: &str,
        data: &[u8],
        checksums: VerifiedChecksums,
        new_time: Option<(u32, u64)>,
    ) -> RarResult<()> {
        let hdr = &archive.entries[idx].header;
        self.begin_member(hdr);
        let level = hdr.comp_method;
        let window = (encoder_dict_log(hdr), hdr.dict_size_bytes);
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

        let encoded = Encoded {
            payload: Payload::Memory(if packed.len() < data.len() {
                &packed
            } else {
                data
            }),
            unpacked: data.len() as u64,
            checksums,
            new_time,
        };
        self.emit(archive, idx, name, encoded)
    }

    fn emit(
        &mut self,
        archive: &mut RarArchive,
        idx: usize,
        name: &str,
        encoded: Encoded<'_>,
    ) -> RarResult<()> {
        let Encoded {
            payload,
            unpacked,
            checksums,
            new_time,
        } = encoded;
        let hdr = &archive.entries[idx].header;
        let stored = match &payload {
            Payload::Memory(bytes) => bytes.len() as u64 == unpacked,
            Payload::Scratch(_, len) => *len == unpacked,
        };
        // The solid bit describes the window on entry, not the one this
        // member leaves for its successor. STORE uses neither window.
        let has_predecessor = self.encoded_window.is_some();
        let (method, dict_size_log, dict_size_bytes) = if stored {
            self.enc.reset();
            self.encoded_window = None;
            (COMP_METHOD_STORE, 0u8, None)
        } else {
            let window = (encoder_dict_log(hdr), hdr.dict_size_bytes);
            self.encoded_window = Some(window);
            (hdr.comp_method, window.0, window.1)
        };
        // A read credential alone must not encrypt plaintext neighbors.
        let member_encrypted = crate::crypto::parse_encryption_extra(&hdr.extra_data)?.is_some();
        let password = if member_encrypted {
            archive.password.as_deref()
        } else {
            None
        };
        let (header_crc, mut extra_data, stored_hash, encr) =
            crate::format::rar5::write::emit::payload_extra_and_crc(
                password,
                archive.kdf_strength,
                checksums.crc,
                checksums.blake,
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
        let kept = retain_extra_records(&hdr.extra_data, &drop_records);
        extra_data.extend_from_slice(&kept);
        // On Windows (and for sub-second times) the time travels in a
        // FILE_TIME record, not the 4-byte Unix field, so the reader would
        // otherwise see mtime 0; rebuild the record from the new mtime.
        if let Some((mtime, mtime_ns)) = new_time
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
        let plan = MemberPlan {
            name: name.to_string(),
            unpacked_size: unpacked,
            file_crc: header_crc,
            method,
            dict_size_log,
            dict_size_bytes,
            extra_data,
            attrs: hdr.attributes,
            mtime: new_time.map_or(hdr.mtime, |(mtime, _)| mtime),
            solid: has_predecessor && self.encoded_window.is_some(),
            stored_hash,
        };
        use crate::format::rar5::write::{emit, stream};
        match payload {
            Payload::Memory(data) => {
                let bytes = emit::encrypt_payload_with(encr.as_ref(), data);
                emit::write_file_entry(archive, &plan, &bytes)
            }
            Payload::Scratch(mut file, len) => {
                stream::write_streamed_payload(archive, &plan, &mut file, len, encr.as_ref())
            }
        }
    }
}

impl RarArchive {
    pub(super) fn rewrite_payload_limits(
        &self,
    ) -> crate::format::rar5::read::payload::PayloadLimits {
        crate::format::rar5::read::payload::PayloadLimits {
            max_packed: crate::options::DecodeSpec::default().max_packed_bytes(),
            max_kdf_strength: self.read_ctx().read_limits.max_kdf_strength,
            allow_truncated: false,
        }
    }

    /// The planner has verified this member needs no shared window.
    pub(super) fn emit_standalone_replacement(
        &mut self,
        idx: usize,
        replacement: &Replacement,
    ) -> RarResult<()> {
        if let Replacement::File(file) = replacement {
            return file.emit(self, &self.entries[idx].header.name.clone());
        }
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
