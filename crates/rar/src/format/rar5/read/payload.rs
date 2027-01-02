//! Decoding members: the read-a-chunk / verify / decrypt / decode / verify
//! core shared by the single-volume, multi-volume and rewrite read paths.
//!
//! The only thing that differs between those paths is *where* the bytes come
//! from, so the chunk-reading source is pushed behind a [`ChunkReader`] seam
//! and the read+decrypt and decode+verify cores live here once.

use crate::codec::lzss_huff::DecoderState;
use crate::crypto;
use crate::engine::DecryptedPayload;
use crate::error::{RarError, RarResult};
use crate::format::rar5::COMP_METHOD_STORE;
use crate::model::{DataChunk, FileHeader};

use std::io::{Read, SeekFrom};
use std::path::PathBuf;

mod cursor;
pub(crate) use cursor::PackedInput;

/// Select an input volume. The cursor seeks once per original fragment;
/// subsequent reads on the same volume must retain the stream position.
pub(crate) trait ChunkReader {
    fn volume(&mut self, vol: usize) -> RarResult<&mut dyn crate::engine::ArchiveStream>;

    /// Service records have a separate metadata limit and decoder.
    fn read_chunk(&mut self, vol: usize, offset: u64, len: u64) -> RarResult<Vec<u8>> {
        let stream = self.volume(vol)?;
        stream.seek(SeekFrom::Start(offset))?;
        let mut buf = Vec::new();
        stream.take(len).read_to_end(&mut buf)?;
        Ok(buf)
    }
}

/// Chunk source over an archive's primary stream (volume 0) plus the
/// sibling volume files — the extract path's reader.
pub(crate) struct StreamReader<'a> {
    pub stream: &'a mut Box<dyn crate::engine::ArchiveStream>,
    pub volume_paths: &'a [PathBuf],
    pub sibling: Option<(usize, std::fs::File)>,
}

impl ChunkReader for StreamReader<'_> {
    fn volume(&mut self, vol: usize) -> RarResult<&mut dyn crate::engine::ArchiveStream> {
        if vol == 0 {
            return Ok(self.stream.as_mut());
        }
        if self.sibling.as_ref().is_none_or(|(index, _)| *index != vol) {
            let path = self.volume_paths.get(vol).ok_or_else(|| {
                RarError::format(format!("member data references missing volume {vol}"))
            })?;
            self.sibling = Some((vol, std::fs::File::open(path)?));
        }
        Ok(&mut self.sibling.as_mut().unwrap().1)
    }
}

/// Chunk source over a single seekable file — the rewrite path's reader for
/// single-volume members.
pub(crate) struct SingleFileReader<'a> {
    pub reader: &'a mut std::fs::File,
}

impl ChunkReader for SingleFileReader<'_> {
    fn volume(&mut self, vol: usize) -> RarResult<&mut dyn crate::engine::ArchiveStream> {
        if vol != 0 {
            return Err(RarError::format(format!(
                "unexpected volume {vol} in a single file"
            )));
        }
        Ok(self.reader)
    }
}

/// Convert a declared payload size to `usize`, rejecting lengths that do not
/// fit the host address space: on 32-bit targets `as usize` would silently
/// truncate them and defeat the surrounding size limits.
fn size_to_usize(size: u64, name: &str, what: &str) -> RarResult<usize> {
    usize::try_from(size).map_err(|_| {
        RarError::limit_exceeded(size, format!("{name}: {what} overflows host address space"))
    })
}

/// Ceilings applied while reading one member's packed payload: the packed byte
/// budget (`ExtractOptions::max_packed_bytes`) and the RAR5 key-derivation
/// strength ceiling (`ExtractOptions::max_kdf_strength`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct PayloadLimits {
    pub(crate) max_packed: u64,
    pub(crate) max_kdf_strength: u8,
    /// Keep the bytes that did arrive when the payload runs past its volume
    /// (`-kb`); the caller reports the truncation after writing them.
    pub(crate) allow_truncated: bool,
}

/// STORE has no codec framing: the only permitted excess is the final
/// partial AES block (some writers encode an empty file as one block).
pub(crate) fn check_store_length(hdr: &FileHeader, packed: u64, encrypted: bool) -> RarResult<()> {
    let size = hdr.unpacked_size;
    let valid = if encrypted {
        packed.is_multiple_of(16)
            && (size.checked_next_multiple_of(16) == Some(packed) || (size == 0 && packed == 16))
    } else {
        packed == size
    };
    if !valid {
        return Err(RarError::format(format!(
            "member {}: stored payload has {packed} bytes, header declares {size}",
            hdr.name
        )));
    }
    Ok(())
}

/// Validate the original member credentials even when a rewrite can
/// forward the ciphertext without decrypting it.
pub(crate) fn unlock(
    hdr: &FileHeader,
    password: Option<&str>,
    max_kdf_strength: u8,
) -> RarResult<Option<(crypto::EncryptionParams, crypto::DerivedKeys)>> {
    let name = &hdr.name;
    let Some(params) = crypto::parse_encryption_extra(&hdr.extra_data)? else {
        return Ok(None);
    };
    if params.strength > max_kdf_strength {
        return Err(RarError::limit_exceeded(
            u64::from(max_kdf_strength),
            format!(
                "{name}: key derivation strength {} exceeds the extraction cap",
                params.strength
            ),
        ));
    }
    let password = password
        .ok_or_else(|| RarError::encrypted(format!("{name}: encrypted, no password set")))?;
    let keys = params
        .derive_and_verify(password)?
        .ok_or(RarError::WrongPassword)?;
    Ok(Some((params, keys)))
}

/// Compressed decoders and pre-read workers still need an owned input.
/// Gather directly from the same checked cursor as the streaming paths,
/// without allocating a second member-sized fragment or decryption buffer.
pub(crate) fn read_packed<R: ChunkReader + ?Sized>(
    reader: &mut R,
    hdr: &FileHeader,
    chunks: &[DataChunk],
    password: Option<&str>,
    limits: PayloadLimits,
    cancel: Option<&crate::hooks::CancelToken>,
) -> RarResult<DecryptedPayload> {
    let name = &hdr.name;
    let mut input = PackedInput::new(reader, chunks, name, limits, cancel)?;
    let packed_len = size_to_usize(input.len(), name, "packed size")?;
    let mut packed = Vec::new();
    packed.try_reserve_exact(packed_len).map_err(|_| {
        RarError::limit_exceeded(
            limits.max_packed,
            format!("{name}: cannot allocate packed data"),
        )
    })?;
    let mut buf = input.buffer();
    loop {
        let n = input.fill(&mut buf)?;
        packed.extend_from_slice(&buf[..n]);
        if n == 0 {
            break;
        }
    }
    let truncated = input
        .short()
        .map(|(got, want)| (got as usize, want as usize));
    let (params, keys) = unlock(hdr, password, limits.max_kdf_strength)?.unzip();
    if let (Some(p), Some(keys)) = (&params, &keys) {
        if limits.allow_truncated {
            packed.truncate(packed.len() - packed.len() % 16);
        }
        crypto::Aes256CbcStream::new(&keys.key, &p.iv).decrypt_in_place(&mut packed)?;
        if hdr.comp_method == COMP_METHOD_STORE {
            if !limits.allow_truncated {
                check_store_length(hdr, input.len(), true)?;
            }
            packed.truncate(size_to_usize(hdr.unpacked_size, name, "unpacked size")?);
        }
    }

    Ok(DecryptedPayload {
        data: packed,
        params,
        keys,
        truncated,
    })
}

/// Decode a member's decoded payload into `out` (STORE passes through,
/// compressed members go through the shared `DecoderState` window).
/// Returns the number of bytes written to `out`. Integrity (CRC32 and
/// BLAKE2sp, hash-key MAC'd when the encryption record requests it) is
/// verified by the caller over the written bytes / materialized buffer.
pub(crate) fn decode_member(
    hdr: &FileHeader,
    payload: &DecryptedPayload,
    state: Option<&mut DecoderState>,
    out: &mut dyn std::io::Write,
) -> RarResult<u64> {
    let written = if hdr.comp_method == COMP_METHOD_STORE {
        // Never emit more than the declared unpacked size: a crafted STORE
        // member whose packed area is larger than its unpacked size would
        // otherwise stream the excess to the caller before the mismatch
        // error below. A short payload still fails the size check.
        let declared = size_to_usize(hdr.unpacked_size, &hdr.name, "unpacked size")?;
        let take = payload.data.len().min(declared);
        out.write_all(&payload.data[..take]).map_err(RarError::Io)?;
        if payload.data.len() > declared {
            return Err(RarError::format(format!(
                "member {}: stored payload has {} bytes, header declares {}",
                hdr.name,
                payload.data.len(),
                hdr.unpacked_size
            )));
        }
        take as u64
    } else {
        crate::codec::decode_to_writer(
            &payload.data,
            hdr.unpacked_size,
            crate::codec::DecodeOptions {
                dict_size_log: hdr.comp_dict_size,
                dict_size_bytes: hdr.dict_size_bytes,
                variant: crate::version::ArchiveVersion::v50_or_v70(hdr.comp_version == 1),
                state,
                ..Default::default()
            },
            out,
        )?
    };
    if written != hdr.unpacked_size {
        // A short STORE payload (or a packed stream that stopped early) must
        // not surface as a silently truncated member even when the stored CRC
        // was recomputed over the truncated data.
        return Err(RarError::format(format!(
            "member {}: decoded {written} bytes, header declares {}",
            hdr.name, hdr.unpacked_size
        )));
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_payload_longer_than_declared_does_not_emit_excess() {
        let hdr = FileHeader {
            name: "long.bin".into(),
            unpacked_size: 4,
            comp_method: COMP_METHOD_STORE,
            ..Default::default()
        };
        let payload = DecryptedPayload {
            data: b"abcdefgh".to_vec(),
            params: None,
            keys: None,
            truncated: None,
        };
        let mut out = Vec::new();
        let err = decode_member(&hdr, &payload, None, &mut out).unwrap_err();
        assert!(matches!(err, RarError::Format(_)), "got {err}");
        assert!(
            out.len() <= 4,
            "excess bytes reached the writer: {} bytes",
            out.len()
        );
    }

    #[test]
    fn store_payload_padded_to_declared_size_writes_declared_bytes() {
        // The encrypted-read path trims AES zero-fill padding to the
        // declared unpacked size; the STORE branch must copy it through
        // unchanged (padding bytes included) and report the full size.
        let hdr = FileHeader {
            name: "padded.bin".into(),
            unpacked_size: 4,
            comp_method: COMP_METHOD_STORE,
            ..Default::default()
        };
        let payload = DecryptedPayload {
            data: b"ab\0\0".to_vec(),
            params: None,
            keys: None,
            truncated: None,
        };
        let mut out = Vec::new();
        let written = decode_member(&hdr, &payload, None, &mut out).unwrap();
        assert_eq!(written, 4);
        assert_eq!(out, b"ab\0\0");
    }

    #[test]
    fn store_payload_shorter_than_declared_is_rejected() {
        let hdr = FileHeader {
            name: "short.bin".into(),
            unpacked_size: 4,
            comp_method: COMP_METHOD_STORE,
            ..Default::default()
        };
        let payload = DecryptedPayload {
            data: b"ab".to_vec(),
            params: None,
            keys: None,
            truncated: None,
        };
        let mut out = Vec::new();
        let err = decode_member(&hdr, &payload, None, &mut out).unwrap_err();
        assert!(matches!(err, RarError::Format(_)), "got {err}");
    }

    #[test]
    fn declared_sizes_must_fit_the_host_address_space() {
        assert_eq!(size_to_usize(4096, "m", "packed size").unwrap(), 4096);
        let over_32_bit = u64::from(u32::MAX) + 1;
        if cfg!(target_pointer_width = "64") {
            // 64-bit hosts can represent the value; only 32-bit targets can
            // execute the rejection arm below.
            assert_eq!(
                size_to_usize(over_32_bit, "m", "packed size").unwrap(),
                usize::try_from(over_32_bit).unwrap()
            );
        } else {
            let err = size_to_usize(over_32_bit, "m", "packed size").unwrap_err();
            assert!(matches!(err, RarError::LimitExceeded { .. }), "got {err}");
        }
    }
}
