//! Inserting an inline `RR` record into an existing RAR5 volume.
//!
//! This is the surgical rewrite WinRAR's `ch -rr` performs on a volume: the
//! main header gains the recovery flag and the locator's RR field, every
//! byte after the header shifts by the header's growth, the record is written
//! before the end block, and the other volumes are left untouched.

use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::error::{RarError, RarResult};
use crate::format::rar5::headers::locator::{
    DEFAULT_OFFSET_WIDTH, build_main_header, patch_locator_fields,
};
use crate::format::rar5::headers::{
    ArchiveHeader, build_service_block, locator_quick_open_offset, read_block, split_main_extra,
};
use crate::format::rar5::{
    ARCHIVE_FLAG_RECOVERY, BLOCK_FLAG_SKIP_IF_UNKNOWN, BLOCK_TYPE_ARCHIVE_HEADER,
    BLOCK_TYPE_END_ARCHIVE, RAR5_SIGNATURE,
};
use crate::vint;

/// Append an inline recovery record to the RAR5 volume at `path`.
///
/// Only the opened volume changes; a set's other volumes and any `.rev`
/// companion stay as they are, matching `Rar.exe ch -rr` on a set. Refuses
/// archives that already carry a record (the caller rebuilds those instead).
pub fn insert_volume_recovery_record(path: &Path, percent: u8) -> RarResult<()> {
    let bytes = std::fs::read(path)?;
    let sfx = crate::detect::sfx_offset_of(&bytes)
        .ok_or_else(|| RarError::format("not a RAR archive"))? as u64;
    let base = sfx + RAR5_SIGNATURE.len() as u64;
    let mut cursor = Cursor::new(&bytes[..]);
    cursor.seek(SeekFrom::Start(base))?;
    let Some(header) = read_block(&mut cursor, None)? else {
        return Err(RarError::format("archive is missing the main header"));
    };
    if header.block_type != BLOCK_TYPE_ARCHIVE_HEADER {
        return Err(RarError::format("archive is missing the main header"));
    }
    let ah = ArchiveHeader::from_raw(&header.raw)?;
    if ah.flags & ARCHIVE_FLAG_RECOVERY != 0 {
        return Err(RarError::format("archive already has a recovery record"));
    }
    let header_len = header.header_bytes.len();
    let header_end = base + header_len as u64;

    // The end block closes the volume; everything between the main header and
    // it (members, quick-open record) moves verbatim.
    let mut pos = header_end;
    let end_start = loop {
        cursor.seek(SeekFrom::Start(pos))?;
        let Some(meta) = read_block(&mut cursor, None)? else {
            return Err(RarError::format(
                "volume has no end block; refusing to insert a recovery record",
            ));
        };
        if meta.block_type == BLOCK_TYPE_END_ARCHIVE {
            break meta.block_start;
        }
        pos = meta.data_end;
    };

    let (had_qo, had_rr, rest_extra) = split_main_extra(&ah.extra_data)?;
    if had_rr {
        return Err(RarError::format("archive already has a recovery record"));
    }
    let width = locator_width(&ah.extra_data).unwrap_or(DEFAULT_OFFSET_WIDTH);
    let (mut new_header, qo_field, rr_field) = build_main_header(
        ah.flags | ARCHIVE_FLAG_RECOVERY,
        &rest_extra,
        had_qo,
        true,
        ah.volume_number,
        width,
    );
    let delta = new_header.len() as u64 - header_len as u64;
    let qo_old = locator_quick_open_offset(&ah.extra_data)
        .filter(|rel| *rel != 0)
        .map(|rel| base + rel);
    let qo_new = qo_old.map(|offset| offset + delta);
    let rr_abs = end_start + delta;
    patch_locator_fields(
        &mut new_header,
        qo_new,
        Some(rr_abs),
        qo_field,
        rr_field,
        base,
    )?;

    // Write the new prefix first: the parity is computed over exactly the
    // bytes that precede the record.
    let tmp = path.with_file_name(format!(
        ".{}.rr.tmp",
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    let result = (|| {
        let mut out = std::fs::File::create(&tmp)?;
        out.write_all(&bytes[..base as usize])?;
        out.write_all(&new_header)?;
        out.write_all(&bytes[header_end as usize..end_start as usize])?;
        out.sync_all()?;
        let prefix_len = out.stream_position()?;

        let rr_data = {
            let mut reader = std::fs::File::open(&tmp)?;
            let mut limited = Read::by_ref(&mut reader).take(prefix_len);
            crate::recovery::rar50::build_structural_inline_recovery_data_streaming(
                &mut limited,
                prefix_len,
                u64::from(percent),
                None,
                1,
            )
            .map_err(|error| RarError::format(format!("recovery record encode: {error}")))?
        };
        let mut subdata = Vec::new();
        subdata.extend(vint::encode(2));
        subdata.extend(vint::encode(0x07));
        subdata.push(percent);
        let rr_header = build_service_block(
            "RR",
            &subdata,
            rr_data.len() as u64,
            BLOCK_FLAG_SKIP_IF_UNKNOWN,
        );
        out.write_all(&rr_header)?;
        out.write_all(&rr_data)?;
        out.write_all(&bytes[end_start as usize..])?;
        out.sync_all()?;
        Ok(())
    })();
    if result.is_ok() {
        std::fs::rename(&tmp, path)?;
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Reserved width of the locator's offset fields, read back from the record
/// already on disk (WinRAR and rar-rs always use one width for QO and RR).
fn locator_width(extra: &[u8]) -> Option<usize> {
    const LOCATOR_TYPE: u64 = 0x01;
    const LOCATOR_FLAG_QUICK_OPEN: u64 = 0x0001;
    let mut off = 0usize;
    while off < extra.len() {
        let (record_size, n) = vint::decode_from_slice(extra, off).ok()?;
        let body = off + n;
        let (record_type, tn) = vint::decode_from_slice(extra, body).ok()?;
        if record_type == LOCATOR_TYPE {
            let mut p = body + tn;
            let (flags, ln) = vint::decode_from_slice(extra, p).ok()?;
            p += ln;
            if flags & LOCATOR_FLAG_QUICK_OPEN != 0 {
                let (_, qn) = vint::decode_from_slice(extra, p).ok()?;
                return Some(qn);
            }
            let (_rr, rn) = vint::decode_from_slice(extra, p).ok()?;
            return Some(rn);
        }
        off = body + usize::try_from(record_size).ok()?;
    }
    None
}
