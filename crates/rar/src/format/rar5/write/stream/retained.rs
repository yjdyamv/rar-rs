//! Re-split a retained member without interpreting or buffering its payload.

use super::{FragmentWriter, SplitPhase};
use crate::engine::{EntryMetadata, WriteEngine};
use crate::error::{RarError, RarResult};
use crate::format::rar5::COMP_METHOD_STORE;
use crate::format::rar5::read::payload::{self, ChunkReader, PackedInput, PayloadLimits};
use crate::format::rar5::write::emit::write_split_member;
use std::io::Write;

/// Only for unchanged payloads: the ENCR record, member checksums, and
/// packed bytes (including any padding) must travel together. Old fragment
/// checks are independent of the checksums for the new volume boundaries.
pub(crate) fn write_retained_member(
    cx: &mut dyn WriteEngine,
    reader: &mut impl ChunkReader,
    entry: EntryMetadata,
    limits: PayloadLimits,
) -> RarResult<()> {
    let volume_size = cx
        .write_ctx()
        .output
        .volume_size
        .ok_or_else(|| RarError::invalid_state("retained member requires a volume budget"))?;
    let reference = entry.is_redirect() && entry.header.packed_size == 0;
    let mut hdr = entry.header;
    let name = hdr.name.clone();
    let cancel = cx.cancel_token();
    let mut input = PackedInput::new(reader, &entry.chunks, &name, limits, cancel.as_ref())?;
    if input.len() != hdr.packed_size
        || entry.leading_chunk_missing
        || entry.chunks.last().is_some_and(|c| !c.is_final)
    {
        return Err(RarError::format(format!(
            "{}: incomplete packed member",
            hdr.name
        )));
    }
    let encrypted = payload::unlock(&hdr, cx.password(), limits.max_kdf_strength)?.is_some();
    if encrypted && !input.len().is_multiple_of(16) {
        return Err(RarError::format(format!(
            "{}: incomplete ciphertext block",
            hdr.name
        )));
    }
    if hdr.comp_method == COMP_METHOD_STORE && !reference {
        payload::check_store_length(&hdr, input.len(), encrypted)?;
    }
    // Rebuild framing flags; the original first header may be a split head.
    hdr.flags = 0;
    let mut buf = input.buffer();
    if buf.is_empty() {
        input.fill(&mut [])?;
    }
    let mut fragment_crc = 0;
    write_split_member(
        cx,
        volume_size,
        hdr,
        true,
        |cx, header, phase, _, len, last| match phase {
            SplitPhase::Crc(_) => unreachable!("forwarded bytes use deferred fragment checks"),
            SplitPhase::Write(hash) => {
                let stream = cx.stream_mut()?;
                let offset = stream.stream_position()?;
                let mut fragment = FragmentWriter::new(stream, hash);
                let mut left = len;
                while left > 0 {
                    let want = left.min(buf.len() as u64) as usize;
                    let got = input.fill(&mut buf[..want])?;
                    if got != want {
                        return Err(RarError::format("short retained member payload"));
                    }
                    fragment.write_all(&buf[..got])?;
                    left -= got as u64;
                }
                fragment_crc = fragment.finish();
                Ok(offset)
            }
            SplitPhase::DeferredCrc => Ok(u64::from(if last {
                header.crc32_val.unwrap_or(0)
            } else {
                fragment_crc
            })),
        },
    )?;
    input.require_complete()
}
