//! Payload emission, volume boundaries and member catalog publication.

use std::io::{SeekFrom, Write};

use super::header::{MemberHeader, build_file_header};
use crate::engine::{EntryMetadata, Rar13TailPatch, WriteEngine};
use crate::error::{RarError, RarResult};
use crate::format::rar13::{LHD_COMMENT, LHD_PASSWORD, LHD_SPLIT_AFTER, LHD_SPLIT_BEFORE};
use crate::model::DataChunk;

/// Emit one member: a single fragment when the archive is single-volume,
/// otherwise the volume split driver. Encrypted payloads are encrypted
/// whole before the split (the RAR13 cipher is one stream over the
/// member's packed data; volume fragments continue it).
pub(super) fn write_rar13_member(
    cx: &mut dyn WriteEngine,
    member: &MemberHeader<'_>,
    mut data: Vec<u8>,
) -> RarResult<()> {
    if member.flags & LHD_PASSWORD != 0 {
        let password = cx
            .password()
            .ok_or_else(|| RarError::encrypted("encrypted member, no password provided"))?;
        crate::crypto::Rar13Cipher::new(password.as_bytes()).encrypt_in_place(&mut data);
    }
    match cx.write_ctx().output.volume_size {
        Some(volume_size) => {
            write_rar13_split_member(cx, member, volume_size, |_, start, len, buf| {
                buf.extend_from_slice(&data[start as usize..(start + len) as usize]);
                Ok(())
            })
        }
        None => {
            let header = build_file_header(member)?;
            let (volume_index, data_offset) = write_rar13_bytes(cx, &header, &data)?;
            push_rar13_entry(
                cx,
                member,
                vec![DataChunk {
                    volume_index,
                    data_offset,
                    packed_size: data.len() as u64,
                    crc32_val: None,
                    is_final: true,
                    extra_data: Vec::new(),
                }],
            )
        }
    }
}

/// Split a member across a volume set. The first fragment repeats the
/// caller's header fields (comment extension included); continuation
/// fragments carry `LHD_SPLIT_BEFORE` and no comment. Intermediate fragments
/// store the cumulative packed checksum, the final fragment the whole-member
/// checksum.
///
/// `source` fills the fragment buffer with the member's on-disk (already
/// encrypted, for `-p`) bytes for `[start, start + len)`. The budget
/// arithmetic, the volume rolls, the per-fragment header and the collected
/// chunks live here once and serve both the buffered path
/// (`write_rar13_member`) and the streaming one (`add_rar13_file_streaming`) —
/// the same shape RAR5's `emit::write_split_member` and RAR4's
/// `emit::emit_rar4_split` use.
pub(super) fn write_rar13_split_member(
    cx: &mut dyn WriteEngine,
    member: &MemberHeader<'_>,
    mut volume_size: u64,
    mut source: impl FnMut(&mut dyn WriteEngine, u64, u64, &mut Vec<u8>) -> RarResult<()>,
) -> RarResult<()> {
    let continuation = MemberHeader {
        packed_size: 0,
        flags: (member.flags | LHD_SPLIT_BEFORE) & !LHD_COMMENT,
        extra: &[],
        ..*member
    };
    let continuation_header = build_file_header(&continuation)?;
    let continuation_len = continuation_header.len() as u64;
    let first_len = build_file_header(member)?.len() as u64;
    let total = member.packed_size;

    let mut chunks = Vec::new();
    let mut sent = 0u64;
    let mut running: u16 = 0;
    let mut split_before = false;
    // One buffer for every fragment (each fragment's header carries the
    // cumulative checksum, so it must be materialised before the header).
    let mut chunk: Vec<u8> = Vec::new();
    loop {
        cx.check_cancel()?;
        let header_len = if split_before {
            continuation_len
        } else {
            first_len
        };
        // Directories and empty files need only the header.
        let required = header_len + u64::from(total != 0);
        if split_before {
            // A non-final fragment always fills the remaining space.
            cx.start_next_volume_rar13()?;
        } else {
            // Once a new member starts, the previous tail is no longer patchable.
            let previous = cx.write_ctx_mut().output.rar13_tail_patch.take();
            if volume_size.saturating_sub(cx.bytes_written()) < required {
                let patch = previous.ok_or_else(|| RarError::invalid_option(
                    "RAR 1.3/1.4 first volume leaves no room for the first member after the archive main header",
                ))?;
                roll_between_members(cx, patch)?;
            }
        }
        // Starting a volume can also change its size. Count the main header
        // and any empty continuation against the new budget.
        volume_size = cx
            .write_ctx()
            .output
            .volume_size
            .ok_or_else(|| RarError::invalid_state("missing RAR 1.4 volume size"))?;
        if volume_size.saturating_sub(cx.bytes_written()) < required {
            return Err(RarError::invalid_option(format!(
                "volume size {volume_size} is too small for a RAR 1.3/1.4 member header and its continuation"
            )));
        }
        let used = cx.bytes_written();
        let available = volume_size - used - header_len;
        let chunk_len = (total - sent).min(available);
        let split_after = sent + chunk_len < total;
        chunk.clear();
        chunk.reserve(chunk_len as usize);
        source(cx, sent, chunk_len, &mut chunk)?;
        if chunk.len() as u64 != chunk_len {
            return Err(RarError::invalid_state(format!(
                "RAR 1.3/1.4 split source produced {} of {chunk_len} bytes",
                chunk.len()
            )));
        }
        for &byte in &chunk {
            running = running.wrapping_add(u16::from(byte)).rotate_left(1);
        }
        let base = if split_before { &continuation } else { member };
        let fragment = MemberHeader {
            packed_size: chunk_len,
            file_crc: if split_after {
                running
            } else {
                member.file_crc
            },
            flags: base.flags | if split_after { LHD_SPLIT_AFTER } else { 0 },
            ..*base
        };
        let header = build_file_header(&fragment)?;
        let header_offset = cx.bytes_written();
        let (volume_index, data_offset) = write_rar13_bytes(cx, &header, &chunk)?;
        chunks.push(DataChunk {
            volume_index,
            data_offset,
            packed_size: chunk_len,
            crc32_val: None,
            is_final: !split_after,
            extra_data: Vec::new(),
        });
        if !split_after {
            cx.write_ctx_mut().output.rar13_tail_patch = Some(Rar13TailPatch {
                volume_index,
                header_offset,
                flags: fragment.flags,
                packed_checksum: running,
                continuation_header,
            });
            break;
        }
        sent += chunk_len;
        split_before = true;
    }
    push_rar13_entry(cx, member, chunks)
}

/// RAR 1.4 has no end-of-volume block. UnRAR stops successfully at EOF
/// unless the last header says SPLIT_AFTER. When the next header won't
/// fit, link the volumes with an empty final fragment of the last member.
fn roll_between_members(cx: &mut dyn WriteEngine, patch: Rar13TailPatch) -> RarResult<()> {
    if patch.volume_index != cx.current_volume_index() {
        return Err(RarError::invalid_state(
            "RAR 1.4 tail belongs to another volume",
        ));
    }
    let stream = cx.stream_mut()?;
    stream.seek(SeekFrom::Start(patch.header_offset + 8))?;
    stream.write_all(&patch.packed_checksum.to_le_bytes())?;
    stream.seek(SeekFrom::Start(patch.header_offset + 17))?;
    stream.write_all(&[patch.flags | LHD_SPLIT_AFTER])?;
    cx.start_next_volume_rar13()?;
    write_rar13_bytes(cx, &patch.continuation_header, &[])?;
    Ok(())
}

/// Append `header + payload` to the current volume and report the data
/// position within the set (0-based volume index and offset).
pub(super) fn write_rar13_bytes(
    cx: &mut dyn WriteEngine,
    header: &[u8],
    payload: &[u8],
) -> RarResult<(usize, u64)> {
    let volume_index = cx.current_volume_index();
    let data_offset = {
        let stream = cx.stream_mut()?;
        stream.write_all(header)?;
        let offset = stream.stream_position()?;
        stream.write_all(payload)?;
        offset
    };
    cx.add_bytes_written((header.len() as u64).saturating_add(payload.len() as u64));
    Ok((volume_index, data_offset))
}

/// Catalog one emitted member (all of its volume fragments).
pub(super) fn push_rar13_entry(
    cx: &mut dyn WriteEngine,
    member: &MemberHeader<'_>,
    chunks: Vec<DataChunk>,
) -> RarResult<()> {
    let data_offset = chunks.first().map_or(0, |chunk| chunk.data_offset);
    let packed_size = chunks.iter().map(|chunk| chunk.packed_size).sum();
    cx.push_entry(EntryMetadata {
        header: crate::model::FileHeader {
            name: member.name.to_string(),
            unpacked_size: member.unpacked_size,
            packed_size,
            crc32_val: Some(u32::from(member.file_crc)),
            comp_method: member.method,
            is_directory: member.name.ends_with('/'),
            data_offset,
            format_version: 3,
            unp_ver: 15,
            ..Default::default()
        },
        chunks,
        damaged: false,
        leading_chunk_missing: false,
    });
    Ok(())
}
