//! Packed-data assembly and member decoding.
//!
//! `read_packed_data` gathers (and decrypts) the member payload across
//! volumes; `decode_file_at`/`decode_file_to` drive the RAR5 decoder.
//! `IntegritySink` is the streaming output wrapper that computes
//! CRC32/BLAKE2sp on the fly.

use super::*;

use std::io::{self, Write};

use crate::codec::lzss_huff::DecoderState;
use crate::engine::DecryptedPayload;
use crate::engine::ReadEngine;
use crate::error::{RarError, RarResult};
use crate::format::dispatch::stream_mut;
/// Write sink that computes CRC32 and optional BLAKE2sp over streamed
/// output.
struct IntegritySink<'a> {
    inner: &'a mut dyn Write,
    crc: crc32fast::Hasher,
    blake: Option<crate::format::rar5::blake2sp::Hasher>,
}

impl<'a> IntegritySink<'a> {
    fn new(inner: &'a mut dyn Write, want_blake: bool) -> Self {
        Self {
            inner,
            crc: crc32fast::Hasher::new(),
            blake: want_blake.then(crate::format::rar5::blake2sp::Hasher::new),
        }
    }

    fn verify(
        self,
        hdr: &FileHeader,
        params: Option<&crate::crypto::EncryptionParams>,
        keys: Option<&crate::crypto::DerivedKeys>,
    ) -> RarResult<VerifiedChecksums> {
        let crc = self.crc.finalize();
        let blake = self.blake.map(|h| h.finalize());
        verify::verify_integrity_for(hdr, crc, blake, params, keys)?;
        Ok(VerifiedChecksums { crc, blake })
    }
}

impl Write for IntegritySink<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.crc.update(&buf[..n]);
        if let Some(h) = self.blake.as_mut() {
            h.update(&buf[..n]);
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Decrypt (when the stream block carries an ENCR record) and decode one
/// "STM" alternate-data-stream payload, verifying the stored CRC32 over the
/// decoded bytes.
#[cfg_attr(not(windows), allow(dead_code))]
fn decode_stream_payload(
    record: &crate::engine::StreamRecord,
    packed: &[u8],
    keys: Option<&crate::crypto::DerivedKeys>,
) -> RarResult<Vec<u8>> {
    let mut packed = match (record.params.as_ref(), keys) {
        (Some(params), Some(keys)) => crate::crypto::decrypt_data(packed, &keys.key, &params.iv)?,
        _ => packed.to_vec(),
    };
    let data = if record.method == crate::format::rar5::COMP_METHOD_STORE {
        // Encrypted STORE payloads carry AES zero-fill padding; the
        // unpacked size trims it back to the real stream bytes.
        let len = usize::try_from(record.unpacked_size)
            .unwrap_or(usize::MAX)
            .min(packed.len());
        packed.truncate(len);
        packed
    } else {
        crate::codec::decode_standalone(
            &packed,
            record.unpacked_size,
            record.dict_size_log,
            None,
            crate::version::ArchiveVersion::V50,
        )
        .map_err(|e| RarError::format(format!("stream decode: {e}")))?
    };
    if let Some(expected) = record.crc32 {
        let actual = crc32fast::hash(&data);
        if actual != expected {
            return Err(RarError::crc(
                expected,
                actual,
                format!("NTFS stream {}", record.name),
            ));
        }
    }
    Ok(data)
}

/// Read, decrypt and decode every record in `records`, fetching the packed
/// bytes through `reader`. Returns `(name, bytes, was_encrypted)` in archive
/// order.
///
/// Both the packed and the unpacked size are capped before they can drive an
/// allocation (a crafted "STM" header could otherwise request a multi-TiB
/// decode window), and the packed size is narrowed with `try_from` so 32-bit
/// targets report an error instead of truncating.
pub(crate) fn read_streams_with<R: crate::format::rar5::read::payload::ChunkReader + ?Sized>(
    records: &[crate::engine::StreamRecord],
    reader: &mut R,
    password: Option<&str>,
    limit: u64,
    max_dict_size: Option<u64>,
    max_kdf_strength: u8,
) -> RarResult<Vec<(String, Vec<u8>, bool)>> {
    let mut out = Vec::with_capacity(records.len());
    for s in records {
        if s.data_size > limit {
            return Err(RarError::limit_exceeded(
                limit,
                format!(
                    "NTFS stream {:?} declares {} packed bytes",
                    s.name, s.data_size
                ),
            ));
        }
        let declared = usize::try_from(s.data_size).map_err(|_| {
            RarError::limit_exceeded(
                limit,
                format!("NTFS stream {:?} packed size does not fit in usize", s.name),
            )
        })?;
        if s.unpacked_size > limit {
            return Err(RarError::limit_exceeded(
                limit,
                format!(
                    "NTFS stream {:?} declares {} unpacked bytes",
                    s.name, s.unpacked_size
                ),
            ));
        }
        // A compressed stream allocates the same LZ window a member
        // would, and its 4-bit dictionary field can declare up to 4 GiB.
        // Enforce the extraction dictionary cap (`-mdx`) exactly like
        // `member_dict_window` does for members.
        let dict_bytes = (128u64 * 1024) << s.dict_size_log;
        crate::format::rar5::read::enforce_dict_cap(
            &format!("NTFS stream {:?}", s.name),
            dict_bytes,
            max_dict_size,
        )?;
        // Same KDF-strength ceiling as a member's ENCR record: the stream's
        // own record carries a header-declared strength, and deriving keys at
        // 2^24 iterations would stall the extraction before any bytes are
        // read.
        if let Some(params) = s.params.as_ref()
            && params.strength > max_kdf_strength
        {
            return Err(RarError::limit_exceeded(
                u64::from(max_kdf_strength),
                format!(
                    "NTFS stream {:?} key derivation strength {} exceeds the extraction cap",
                    s.name, params.strength
                ),
            ));
        }
        let packed = reader.read_chunk(s.volume_index, s.data_offset, s.data_size)?;
        if packed.len() != declared {
            return Err(RarError::format(format!(
                "NTFS stream {:?} is truncated: {} of {declared} bytes",
                s.name,
                packed.len()
            )));
        }
        // Encrypted streams carry a per-stream ENCR record (own salt),
        // so the password is checked and the keys are derived here
        // rather than at open time. Service records accept the all-zero
        // `PswCheck` RAR <= 5.21 wrote for "STM" items.
        let keys = match s.params.as_ref() {
            Some(params) => {
                let password = password.ok_or_else(|| {
                    RarError::encrypted(format!(
                        "{}: encrypted NTFS stream, no password set",
                        s.name
                    ))
                })?;
                Some(
                    params
                        .derive_and_verify_service(password)?
                        .ok_or(RarError::WrongPassword)?,
                )
            }
            None => None,
        };
        out.push((
            s.name.clone(),
            decode_stream_payload(s, &packed, keys.as_ref())?,
            s.params.is_some(),
        ));
    }
    Ok(out)
}

/// Read, decrypt and decode every "STM" stream record owned by member
/// `idx`, returning `(name, bytes)` pairs in archive order.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn read_member_streams(
    cx: &mut dyn ReadEngine,
    idx: usize,
    spec: &crate::options::DecodeSpec,
) -> RarResult<Vec<(String, Vec<u8>)>> {
    // Gather everything owned first: the reader below borrows the engine
    // mutably, so the options and the record list must not come from it.
    let (records, limit, max_dict_size, max_kdf_strength, password) = {
        let p = cx.parts();
        let records: Vec<crate::engine::StreamRecord> = p
            .read_ctx()
            .streams
            .iter()
            .filter(|s| s.owner_index == idx)
            .cloned()
            .collect();
        (
            records,
            spec.metadata_limit(),
            spec.limits.max_dict_size,
            spec.limits.max_kdf_strength,
            p.password.map(str::to_owned),
        )
    };
    let p = cx.parts();
    let mut reader = crate::format::rar5::read::payload::StreamReader {
        stream: stream_mut(p.stream)?,
        volume_paths: p.volume_paths,
        sibling: None,
    };
    let streams = read_streams_with(
        &records,
        &mut reader,
        password.as_deref(),
        limit,
        max_dict_size,
        max_kdf_strength,
    )?;
    Ok(streams
        .into_iter()
        .map(|(name, data, _encrypted)| (name, data))
        .collect())
}

/// Read packed data for an entry, potentially across multiple volumes.
///
/// The returned payload is decrypted (when applicable) together with
/// the derived keys needed for integrity verification.
pub(crate) fn read_packed_data(
    cx: &mut dyn ReadEngine,
    idx: usize,
    spec: &crate::options::DecodeSpec,
) -> RarResult<DecryptedPayload> {
    let p = cx.parts();
    let entry = &p.entries[idx];
    let mut reader = payload::StreamReader {
        stream: stream_mut(p.stream)?,
        volume_paths: p.volume_paths,
        sibling: None,
    };
    payload::read_packed(
        &mut reader,
        &entry.header,
        &entry.chunks,
        p.password,
        payload_limits(spec),
        p.cancel,
    )
}

fn payload_limits(spec: &crate::options::DecodeSpec) -> payload::PayloadLimits {
    payload::PayloadLimits {
        max_packed: spec.max_packed_bytes(),
        max_kdf_strength: spec.limits.max_kdf_strength,
        allow_truncated: spec.allow_truncated,
    }
}

/// STORE never touches the solid window. Read in aligned blocks of the
/// continuous packed stream, not one block per old volume. Check the
/// fragment on ciphertext and the member on exactly the bytes emitted.
fn copy_store(
    cx: &mut dyn ReadEngine,
    idx: usize,
    writer: &mut dyn Write,
    spec: &crate::options::DecodeSpec,
    max_packed: u64,
) -> RarResult<u64> {
    let p = cx.parts();
    let entry = &p.entries[idx];
    let hdr = &entry.header;
    let mut reader = payload::StreamReader {
        stream: stream_mut(p.stream)?,
        volume_paths: p.volume_paths,
        sibling: None,
    };
    let limits = payload::PayloadLimits {
        max_packed,
        ..payload_limits(spec)
    };
    let input = payload::PackedInput::new(&mut reader, &entry.chunks, &hdr.name, limits, p.cancel)?;
    decode_streamed(input, hdr, limits, p.password, writer, None)?;
    Ok(hdr.unpacked_size)
}

/// Strict Solid rewrites and STORE reads share the same fragment checks,
/// continuous decryption and integrity sink. Filtered data crosses codec
/// block boundaries; encrypted blocks may also span volume boundaries.
pub(crate) fn decode_streamed<R: payload::ChunkReader + ?Sized>(
    mut input: payload::PackedInput<'_, R>,
    hdr: &FileHeader,
    limits: payload::PayloadLimits,
    password: Option<&str>,
    writer: &mut dyn Write,
    state: Option<&mut DecoderState>,
) -> RarResult<VerifiedChecksums> {
    let credentials = payload::unlock(hdr, password, limits.max_kdf_strength)?;
    let mut cipher = credentials
        .as_ref()
        .map(|(params, keys)| crate::crypto::Aes256CbcStream::new(&keys.key, &params.iv));
    let mut sink = IntegritySink::new(writer, hdr.hash_value.is_some());
    let mut buf = input.buffer();
    if hdr.comp_method == crate::format::rar5::COMP_METHOD_STORE {
        let mut written = 0u64;
        loop {
            let mut n = input.fill(&mut buf)?;
            if n == 0 {
                break;
            }
            if let Some(cipher) = &mut cipher {
                // Salvage every *complete* AES block before reporting a cut.
                if limits.allow_truncated {
                    n -= n % 16;
                }
                cipher.decrypt_in_place(&mut buf[..n])?;
            }
            let take = (n as u64).min(hdr.unpacked_size - written) as usize;
            sink.write_all(&buf[..take])?;
            written += take as u64;
        }
        input.require_complete()?;
        if written != hdr.unpacked_size {
            return Err(RarError::format(format!(
                "member {}: decoded {written} bytes, header declares {}",
                hdr.name, hdr.unpacked_size
            )));
        }
        payload::check_store_length(hdr, input.len(), cipher.is_some())?;
    } else {
        let state = state.ok_or_else(|| RarError::invalid_state("missing Solid decoder"))?;
        let mut pending = 0..0;
        crate::codec::lzss_huff::decode_blocks(
            &mut |mut dst| {
                while !dst.is_empty() {
                    if pending.is_empty() {
                        let n = input.fill(&mut buf)?;
                        if n == 0 {
                            return Err(RarError::format("truncated RAR5 compressed block"));
                        }
                        if let Some(cipher) = &mut cipher {
                            cipher.decrypt_in_place(&mut buf[..n])?;
                        }
                        pending = 0..n;
                    }
                    let take = pending.len().min(dst.len());
                    dst[..take].copy_from_slice(&buf[pending.start..pending.start + take]);
                    pending.start += take;
                    dst = &mut dst[take..];
                }
                Ok(())
            },
            hdr.unpacked_size,
            state,
            crate::version::ArchiveVersion::v50_or_v70(hdr.comp_version == 1),
            &mut sink,
        )?;
        // Reaching the declared output size is not proof we consumed the
        // final fragment. Drain even trailing padding and validate its extent.
        while input.fill(&mut buf)? != 0 {}
        input.require_complete()?;
        if cipher.is_some() && !input.len().is_multiple_of(16) {
            return Err(RarError::format("misaligned encrypted RAR5 stream"));
        }
    }
    let (params, keys) = credentials.as_ref().map(|(p, k)| (p, k)).unzip();
    sink.verify(hdr, params, keys)
}

/// Verify the stored checksums of a zero-size member without decoding
/// a payload: CRC32 of empty, BLAKE2sp of empty when a hash record
/// exists, and their hash-key MAC equivalents when the member is
/// encrypted. The parallel extraction path verifies empty members the
/// same way; returning early without this check would let a crafted
/// zero-size header bypass integrity verification.
fn verify_empty_member(
    cx: &mut dyn ReadEngine,
    idx: usize,
    spec: &crate::options::DecodeSpec,
) -> RarResult<()> {
    let payload = read_packed_data(cx, idx, spec)?;
    decode_verified(cx, idx, &payload, None, &mut io::sink()).map(|_| ())
}

/// Before a decode path touches payload bytes: the per-entry limits, the
/// extraction dictionary cap (`-mdx`), and the empty case. Returns whether
/// there is nothing to decode — a directory, or an empty member whose hash was
/// just checked over zero bytes.
fn prepare_member(
    cx: &mut dyn ReadEngine,
    idx: usize,
    spec: &crate::options::DecodeSpec,
) -> RarResult<bool> {
    crate::format::dispatch::read::members::validate_entry_limits(cx, idx, spec)?;
    let _ = member_dict_window(cx, idx, spec)?; // enforces the -mdx cap
    let header = &cx.entries()[idx].header;
    if header.packed_size != 0 || header.unpacked_size != 0 {
        return Ok(false);
    }
    if !cx.entries()[idx].is_dir() {
        verify_empty_member(cx, idx, spec)?;
    }
    Ok(true)
}

/// Reject a payload cut short by a truncated volume. With `-kb` the readable
/// prefix has already reached the caller's sink, so this reports the cut
/// volume instead of the generic length mismatch — the caller then prints
/// WinRAR's `Unexpected end` diagnostics.
fn reject_truncated(payload: &DecryptedPayload, name: &str) -> RarResult<()> {
    let Some((got, declared)) = payload.truncated else {
        return Ok(());
    };
    Err(RarError::format(format!(
        "{name}: packed payload is truncated (read {got} of {declared} bytes)"
    )))
}

/// Decode a single file into memory, optionally with a shared
/// DecoderState (solid archives), verifying CRC32/BLAKE2sp.
pub(crate) fn decode_file_at(
    cx: &mut dyn ReadEngine,
    idx: usize,
    spec: &crate::options::DecodeSpec,
    state: Option<&mut DecoderState>,
) -> RarResult<Vec<u8>> {
    // Empty files and directories are verified here and never reach the codec.
    if prepare_member(cx, idx, spec)? {
        return Ok(Vec::new());
    }

    let mut raw_data = Vec::new();
    if cx.entries()[idx].header.comp_method == crate::format::rar5::COMP_METHOD_STORE {
        copy_store(cx, idx, &mut raw_data, spec, spec.max_packed_bytes())?;
        return Ok(raw_data);
    }
    let payload = read_packed_data(cx, idx, spec)?;
    decode_verified(cx, idx, &payload, state, &mut raw_data)?;
    Ok(raw_data)
}

/// Actual dictionary size of a member in bytes: RAR5 uses
/// `128 KiB << comp_dict_size`, RAR7 carries the byte count directly
/// (possibly non-power-of-two). The sliding window rounds up to a
/// power of two. Enforces the extraction dictionary cap
/// (`ExtractOptions::max_dict_size`, WinRAR's `-mdx`).
pub(crate) fn member_dict_window(
    cx: &dyn ReadEngine,
    idx: usize,
    spec: &crate::options::DecodeSpec,
) -> RarResult<usize> {
    let hdr = &cx.entries()[idx].header;
    let bytes = capped_dict_bytes(hdr, spec.limits.max_dict_size)?;
    crate::codec::lzss_huff::checked_dict_size(hdr.comp_dict_size, Some(bytes))
}

/// Decode a single file, streaming output to `writer` (bounded memory),
/// verifying CRC32/BLAKE2sp over the written bytes.
pub(crate) fn decode_file_to(
    cx: &mut dyn ReadEngine,
    idx: usize,
    writer: &mut dyn Write,
    spec: &crate::options::DecodeSpec,
    state: Option<&mut DecoderState>,
) -> RarResult<u64> {
    if prepare_member(cx, idx, spec)? {
        return Ok(0);
    }

    if cx.entries()[idx].header.comp_method == crate::format::rar5::COMP_METHOD_STORE {
        return copy_store(cx, idx, writer, spec, spec.max_stream_packed_bytes());
    }
    let payload = read_packed_data(cx, idx, spec)?;
    decode_verified(cx, idx, &payload, state, writer)?;
    // decode_member checks the exact output count before success.
    Ok(cx.entries()[idx].header.unpacked_size)
}

/// Plaintext checksums, before applying an encrypted member's MAC. A
/// re-encoder can reuse these after the original checksums have passed.
pub(crate) struct VerifiedChecksums {
    pub crc: u32,
    pub blake: Option<[u8; 32]>,
}

/// Verify an assembled payload. Solid rewrites use `decode_streamed`
/// instead, with the same integrity sink and no whole-member allocation.
fn decode_verified(
    cx: &dyn ReadEngine,
    idx: usize,
    payload: &DecryptedPayload,
    state: Option<&mut DecoderState>,
    writer: &mut dyn Write,
) -> RarResult<VerifiedChecksums> {
    let hdr = &cx.entries()[idx].header;
    let mut sink = IntegritySink::new(writer, hdr.hash_value.is_some());
    if hdr.packed_size != 0 || hdr.unpacked_size != 0 {
        let decoded = payload::decode_member(hdr, payload, state, &mut sink);
        reject_truncated(payload, &hdr.name)?;
        decoded?;
    }
    sink.verify(hdr, payload.params.as_ref(), payload.keys.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::RarArchive;
    use crate::format::rar5::headers::{ArchiveHeader, EndOfArchiveHeader};
    use crate::format::rar5::{
        BLOCK_FLAG_DATA_AREA, BLOCK_FLAG_DEPENDS_PREV, BLOCK_FLAG_EXTRA_DATA,
        BLOCK_TYPE_SERVICE_HEADER, COMP_INFO_DICT_SHIFT, COMP_INFO_METHOD_SHIFT,
        COMP_METHOD_NORMAL, COMP_METHOD_STORE, EXTRA_SERVICE_SUBDATA, FILE_FLAG_CRC32, OS_WINDOWS,
        RAR5_SIGNATURE,
    };
    use crate::vint;

    /// Build a minimal single-member RAR5 archive whose member owns one
    /// "STM" service block. The stream's compression info carries `method`
    /// and `dict_log` (the low four bits WinRAR reserves for the LZ
    /// dictionary); `payload` becomes the block's data area.
    fn archive_with_stream(method: u8, dict_log: u8, payload: &[u8], unpacked: u64) -> Vec<u8> {
        let mut out = RAR5_SIGNATURE.to_vec();
        out.extend_from_slice(
            &ArchiveHeader {
                flags: 0,
                extra_data: Vec::new(),
                volume_number: None,
                original_name: None,
                original_time: None,
            }
            .to_bytes(),
        );
        let member = FileHeader {
            name: "owner.bin".into(),
            ..Default::default()
        };
        out.extend_from_slice(&member.to_bytes());

        let stream_name = b":ads";
        let mut extra = Vec::new();
        extra.extend(vint::encode((1 + stream_name.len()) as u64));
        extra.extend(vint::encode(EXTRA_SERVICE_SUBDATA));
        extra.extend_from_slice(stream_name);

        let mut body = Vec::new();
        body.extend(vint::encode(BLOCK_TYPE_SERVICE_HEADER));
        body.extend(vint::encode(
            BLOCK_FLAG_EXTRA_DATA | BLOCK_FLAG_DATA_AREA | BLOCK_FLAG_DEPENDS_PREV,
        ));
        body.extend(vint::encode(extra.len() as u64)); // extra area size
        body.extend(vint::encode(payload.len() as u64)); // data size
        body.extend(vint::encode(FILE_FLAG_CRC32));
        body.extend(vint::encode(unpacked));
        body.extend(vint::encode(0u64)); // attributes
        body.extend(crc32fast::hash(payload).to_le_bytes());
        body.extend(vint::encode(
            (u64::from(dict_log) << COMP_INFO_DICT_SHIFT)
                | (u64::from(method) << COMP_INFO_METHOD_SHIFT),
        ));
        body.extend(vint::encode(OS_WINDOWS));
        body.extend(vint::encode(3u64)); // name length
        body.extend(b"STM");
        body.extend_from_slice(&extra);

        let mut content = vint::encode(body.len() as u64);
        content.extend(body);
        out.extend_from_slice(&crc32fast::hash(&content).to_le_bytes());
        out.extend(content);
        out.extend_from_slice(payload);
        out.extend_from_slice(&EndOfArchiveHeader { flags: 0 }.to_bytes());
        out
    }

    fn open_archive(bytes: &[u8]) -> (tempfile::TempDir, RarArchive) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stream-cap.rar");
        std::fs::write(&path, bytes).unwrap();
        let archive = RarArchive::open(&path).unwrap();
        (dir, archive)
    }

    /// A "STM" record with dictionary bits 0xF declares a 4 GiB window; a
    /// lowered `max_dict_size` must reject it before any allocation.
    #[test]
    fn stream_dictionary_cap_is_enforced() {
        let bytes = archive_with_stream(COMP_METHOD_NORMAL, 0x0F, &[0xFF; 4], 4);
        let (_dir, mut archive) = open_archive(&bytes);
        let mut spec = crate::options::DecodeSpec::default();
        spec.limits.max_dict_size = Some(128 * 1024);
        let err = crate::format::rar5::read::decode::read_member_streams(&mut archive, 0, &spec)
            .unwrap_err();
        assert!(
            matches!(err, RarError::LimitExceeded { .. }),
            "unexpected: {err:?}"
        );
    }

    /// Positive control: a STORE stream with dictionary bits 0xF (exactly
    /// the default 4 GiB cap) passes the check and decodes.
    #[test]
    fn stream_dictionary_at_the_default_cap_decodes() {
        let payload = b"stream bytes";
        let bytes = archive_with_stream(COMP_METHOD_STORE, 0x0F, payload, payload.len() as u64);
        let (_dir, mut archive) = open_archive(&bytes);
        assert_eq!(
            crate::format::rar5::read::decode::read_member_streams(
                &mut archive,
                0,
                &crate::options::DecodeSpec::default()
            )
            .unwrap(),
            vec![(":ads".to_string(), payload.to_vec())]
        );
    }
}
