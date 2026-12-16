//! Surgical header-level edits on a single archived volume.
//!
//! `rar ch` on a volume set with a missing part must not decode the set: it
//! rewrites only the addressed file, copying every block that already exists
//! and touching nothing else. RAR4 has such a path
//! (`crate::archive::edit::rar4::transaction::apply_multivolume_edits`); this module
//! is its RAR5 counterpart for the archive comment (`CMT`).
//!
//! The comment goes immediately after the main archive header, which is where
//! WinRAR writes it and the only placement its reader accepts. That shifts
//! every following block, so the locator's quick-open and recovery offsets are
//! patched by the same delta. The quick-open records themselves stay valid:
//! their member offsets are stored relative to the record, not to the archive.

use std::io::{Cursor, Seek, SeekFrom, Write};
use std::path::Path;

use crate::error::{RarError, RarResult};
use crate::format::rar5::headers::locator::patch_locator_fields;
use crate::format::rar5::headers::{
    ArchiveHeader, build_comment_block, locator_offsets, main_header_locator_fields,
    parse_service_block_name, read_block,
};
use crate::format::rar5::{
    BLOCK_TYPE_ARCHIVE_HEADER, BLOCK_TYPE_ENCRYPT_HEADER, BLOCK_TYPE_END_ARCHIVE,
    BLOCK_TYPE_SERVICE_HEADER, RAR5_SIGNATURE,
};

/// Insert or replace the archive comment of a single RAR5 volume.
///
/// The volume is copied block by block, so its members keep their exact
/// compressed payloads and the split chain stays as it is. An empty `comment`
/// removes the comment instead of writing an empty block.
pub(crate) fn insert_volume_comment(path: &Path, comment: &[u8]) -> RarResult<()> {
    let bytes = std::fs::read(path)?;
    let sfx = crate::detect::sfx_offset_of(&bytes)
        .filter(|&offset| {
            bytes.len() >= offset + RAR5_SIGNATURE.len()
                && &bytes[offset..offset + RAR5_SIGNATURE.len()] == RAR5_SIGNATURE
        })
        .ok_or_else(|| RarError::format("not a RAR5 archive"))? as u64;
    let header_start = sfx + RAR5_SIGNATURE.len() as u64;

    let mut cursor = Cursor::new(&bytes[..]);
    cursor.seek(SeekFrom::Start(header_start))?;
    let Some(main) = read_block(&mut cursor, None)? else {
        return Err(RarError::format("archive is missing the main header"));
    };
    if main.block_type == BLOCK_TYPE_ENCRYPT_HEADER {
        return Err(RarError::unsupported(
            "cannot change the comment of a header-encrypted volume of an incomplete set",
        ));
    }
    if main.block_type != BLOCK_TYPE_ARCHIVE_HEADER {
        return Err(RarError::format("archive is missing the main header"));
    }
    let ah = ArchiveHeader::from_raw(&main.raw)?;
    // The main header carries no data area, so the comment starts where its
    // header bytes end.
    let header_end = main.data_offset;

    // One pass over the body: the end block closes the volume, every `CMT`
    // service block is dropped (the comment is rewritten in a fixed place).
    let mut removals: Vec<(u64, u64)> = Vec::new();
    let mut pos = header_end;
    let (end_start, end_end) = loop {
        cursor.seek(SeekFrom::Start(pos))?;
        let Some(meta) = read_block(&mut cursor, None)? else {
            return Err(RarError::format(
                "volume has no end block; refusing to splice a comment",
            ));
        };
        if meta.block_type == BLOCK_TYPE_END_ARCHIVE {
            break (meta.block_start, meta.data_end);
        }
        if meta.block_type == BLOCK_TYPE_SERVICE_HEADER
            && parse_service_block_name(&meta.raw.header_data)?.as_deref() == Some("CMT")
        {
            removals.push((meta.block_start, meta.data_end));
        }
        pos = meta.data_end;
    };

    let mut comment_bytes = Vec::new();
    if !comment.is_empty() {
        let (frame, payload) = build_comment_block(comment, None);
        comment_bytes.extend_from_slice(&frame);
        comment_bytes.extend_from_slice(&payload);
    }
    let insert_len = comment_bytes.len() as u64;

    // Map an offset in the old layout onto the new one: everything from the
    // insertion point on moves by the comment length, and blocks that were
    // dropped close the gap they left.
    let remap = |abs: u64| -> u64 {
        let mut shifted = if abs >= header_end {
            abs + insert_len
        } else {
            abs
        };
        for &(from, to) in &removals {
            if to <= abs {
                shifted -= to - from;
            }
        }
        shifted
    };

    let tmp = path.with_file_name(format!(
        ".{}.cmt.tmp",
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    let result = (|| {
        let mut out = std::fs::File::create(&tmp)?;
        out.write_all(&bytes[..header_end as usize])?;
        out.write_all(&comment_bytes)?;
        let mut copied = header_end;
        for &(from, to) in &removals {
            out.write_all(&bytes[copied as usize..from as usize])?;
            copied = to;
        }
        out.write_all(&bytes[copied as usize..end_start as usize])?;
        // The volume may be padded to its size; WinRAR drops the padding when
        // it rewrites a volume, and the padding is not part of the archive.
        out.write_all(&bytes[end_start as usize..end_end as usize])?;
        out.sync_all()?;

        // The locator fields sit in the plaintext main header, whose CRC
        // covers them, so they are patched in the copy on disk.
        let (qo_rel, rr_rel) = locator_offsets(&ah.extra_data);
        if qo_rel.is_some() || rr_rel.is_some() {
            let absolute =
                |rel: Option<u64>| rel.filter(|rel| *rel != 0).map(|rel| header_start + rel);
            let qo_abs = absolute(qo_rel).map(remap);
            let rr_abs = absolute(rr_rel).map(remap);
            let (qo_field, rr_field) = main_header_locator_fields(&main)?;
            let mut header = main.header_bytes.clone();
            if patch_locator_fields(
                &mut header,
                qo_abs,
                rr_abs,
                qo_field,
                rr_field,
                header_start,
            )? {
                out.seek(SeekFrom::Start(header_start))?;
                out.write_all(&header)?;
                out.sync_all()?;
            }
        }
        Ok(())
    })();
    if result.is_ok() {
        std::fs::rename(&tmp, path)?;
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}
