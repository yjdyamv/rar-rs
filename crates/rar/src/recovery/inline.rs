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
    ArchiveHeader, build_service_block, locator_quick_open_offset, split_main_extra,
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
///
/// Header-encrypted archives are not handled by this plaintext entrance; use
/// [`insert_volume_recovery_record_with_password`] for those.
pub fn insert_volume_recovery_record(path: impl AsRef<Path>, percent: u8) -> RarResult<()> {
    insert_volume_recovery_record_impl(path.as_ref(), percent, None)
}

/// [`insert_volume_recovery_record`] for a header-encrypted archive: the main
/// header and the record's service header are re-sealed with the archive key,
/// and locator offsets are anchored at the main header block (which sits
/// behind the `ENCR` block). An empty password is treated as no password.
pub fn insert_volume_recovery_record_with_password(
    path: impl AsRef<Path>,
    percent: u8,
    password: impl Into<crate::Password>,
) -> RarResult<()> {
    let password = password.into();
    insert_volume_recovery_record_impl(
        path.as_ref(),
        percent,
        (!password.expose().is_empty()).then_some(password.expose()),
    )
}

fn insert_volume_recovery_record_impl(
    path: &Path,
    percent: u8,
    password: Option<&str>,
) -> RarResult<()> {
    use crate::format::rar5::BLOCK_TYPE_ENCRYPT_HEADER;
    use crate::format::rar5::headers::{parse_archive_encrypt_header, read_block};

    let bytes = std::fs::read(path)?;
    let sfx = crate::detect::sfx_offset_of(&bytes)
        .ok_or_else(|| RarError::format("not a RAR archive"))? as u64;
    let signature_end = sfx + RAR5_SIGNATURE.len() as u64;
    let mut cursor = Cursor::new(&bytes[..]);
    cursor.seek(SeekFrom::Start(signature_end))?;
    let Some(first) = read_block(&mut cursor, None)? else {
        return Err(RarError::format("archive is missing the main header"));
    };

    let key = if first.block_type == BLOCK_TYPE_ENCRYPT_HEADER {
        let pw = password.ok_or_else(|| {
            RarError::encrypted("header encryption password is required to ch -rr")
        })?;
        let params = parse_archive_encrypt_header(&first.raw)?;
        if !params.verify_password(pw) {
            return Err(RarError::WrongPassword);
        }
        Some(params.derive_keys(pw)?.key)
    } else {
        None
    };

    // The main header starts right after the `ENCR` block when headers are
    // encrypted (and at the signature otherwise); every locator offset is
    // relative to this position.
    let header_start = if first.block_type == BLOCK_TYPE_ENCRYPT_HEADER {
        first.data_end
    } else {
        first.block_start
    };
    cursor.seek(SeekFrom::Start(header_start))?;
    let Some(header) = read_block(&mut cursor, key.as_ref())? else {
        return Err(RarError::format("archive is missing the main header"));
    };
    if header.block_type != BLOCK_TYPE_ARCHIVE_HEADER {
        return Err(RarError::format("archive is missing the main header"));
    }
    let plain = unseal_header(&header.header_bytes, key.as_ref())?;
    let mut plain_cursor = Cursor::new(plain.as_slice());
    let Some(parsed) = read_block(&mut plain_cursor, None)? else {
        return Err(RarError::format("main header is truncated"));
    };
    let ah = ArchiveHeader::from_raw(&parsed.raw)?;
    if ah.flags & ARCHIVE_FLAG_RECOVERY != 0 {
        return Err(RarError::format("archive already has a recovery record"));
    }
    let header_end = header_start + header.header_bytes.len() as u64;

    // The end block closes the volume; everything between the main header and
    // it (members, quick-open record) moves verbatim.
    let mut pos = header_end;
    let (end_start, end_end) = loop {
        cursor.seek(SeekFrom::Start(pos))?;
        let Some(meta) = read_block(&mut cursor, key.as_ref())? else {
            return Err(RarError::format(
                "volume has no end block; refusing to insert a recovery record",
            ));
        };
        if meta.block_type == BLOCK_TYPE_END_ARCHIVE {
            // The volume may be padded to its size; the padding is not part
            // of the archive and WinRAR drops it when the record is inserted.
            break (meta.block_start, meta.data_end);
        }
        pos = meta.data_end;
    };

    let (had_qo, had_rr, rest_extra) = split_main_extra(&ah.extra_data)?;
    if had_rr {
        return Err(RarError::format("archive already has a recovery record"));
    }
    let width = locator_width(&ah.extra_data).unwrap_or(DEFAULT_OFFSET_WIDTH);
    let (new_plain, qo_field, rr_field) = build_main_header(
        ah.flags | ARCHIVE_FLAG_RECOVERY,
        &rest_extra,
        had_qo,
        true,
        ah.volume_number,
        width,
    );
    let new_header = seal_header(&new_plain, key.as_ref());
    let delta = new_header.len() as u64 - header.header_bytes.len() as u64;
    let qo_old = locator_quick_open_offset(&ah.extra_data)
        .filter(|rel| *rel != 0)
        .map(|rel| header_start + rel);
    let qo_new = qo_old.map(|offset| offset + delta);

    let mut patched_plain = new_plain;
    let rr_abs = end_start + delta;
    patch_locator_fields(
        &mut patched_plain,
        qo_new,
        Some(rr_abs),
        qo_field,
        rr_field,
        header_start,
    )?;
    let patched_header = seal_header(&patched_plain, key.as_ref());
    debug_assert_eq!(patched_header.len(), new_header.len());

    // Write the new prefix first: the parity is computed over exactly the
    // bytes that precede the record.
    let tmp = path.with_file_name(format!(
        ".{}.rr.tmp",
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    let result = (|| {
        let mut out = std::fs::File::create(&tmp)?;
        out.write_all(&bytes[..header_start as usize])?;
        out.write_all(&patched_header)?;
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
        let rr_plain = build_service_block(
            "RR",
            &subdata,
            rr_data.len() as u64,
            BLOCK_FLAG_SKIP_IF_UNKNOWN,
        );
        let rr_header = seal_header(&rr_plain, key.as_ref());
        out.write_all(&rr_header)?;
        out.write_all(&rr_data)?;
        out.write_all(&bytes[end_start as usize..end_end as usize])?;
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

/// Decrypt a stored header when the archive has header encryption: the first
/// 16 bytes are the IV, the rest is padded AES-CBC ciphertext.
fn unseal_header(stored: &[u8], key: Option<&[u8; 32]>) -> RarResult<Vec<u8>> {
    let Some(key) = key else {
        return Ok(stored.to_vec());
    };
    if stored.len() < 16 {
        return Err(RarError::format("encrypted header is too short"));
    }
    let iv: [u8; 16] = stored[..16]
        .try_into()
        .map_err(|_| RarError::format("encrypted header IV is malformed"))?;
    crate::crypto::decrypt_data(&stored[16..], key, &iv)
}

/// Seal a plaintext header for a header-encrypted archive (fresh random IV).
fn seal_header(plain: &[u8], key: Option<&[u8; 32]>) -> Vec<u8> {
    let Some(key) = key else {
        return plain.to_vec();
    };
    let mut iv = [0u8; 16];
    rand::fill(&mut iv);
    let mut out = iv.to_vec();
    out.extend(crate::crypto::encrypt_data(plain, key, &iv));
    out
}

/// Reserved width of the locator's offset fields, read back from the record
/// already on disk (WinRAR and rar-rs always use one width for QO and RR).
fn locator_width(extra: &[u8]) -> Option<usize> {
    let record = crate::format::rar5::headers::locator::parse_locator_record(extra)
        .ok()
        .flatten()?;
    // WinRAR and rar-rs use one width for both fields, so either field gives
    // the width a replacement has to keep.
    record
        .quick_open
        .or(record.recovery)
        .map(|field| field.span.len())
}

/// Append an inline recovery record to the legacy RAR 1.5–4.x volume at
/// `path`, the way `Rar.exe ch -rr` does on a set: only the opened volume
/// changes and every other volume stays byte-identical.
///
/// RAR4 has no locator, so the only header change is the main header's
/// `MHD_RECOVERY` flag and its 16-bit header CRC; the NEWSUB record lands
/// between the member data and the end block.
pub fn insert_legacy_volume_recovery_record(path: impl AsRef<Path>, percent: u8) -> RarResult<()> {
    let path = path.as_ref();
    use crate::format::rar4::{ENDARC_HEAD, MHD_RECOVERY};
    use crate::format::shared::checksum::header_crc16;

    let mut bytes = std::fs::read(path)?;
    // Signature is 7 bytes; a RAR4 main header is the fixed 13-byte block.
    const SIGNATURE: usize = 7;
    const MAIN_HEADER: usize = 13;
    if bytes.len() < SIGNATURE + MAIN_HEADER || bytes.get(SIGNATURE + 2) != Some(&0x73) {
        return Err(RarError::format("not a RAR 1.5–4.x archive"));
    }
    let flags_at = SIGNATURE + 3;
    let flags = u16::from_le_bytes([bytes[flags_at], bytes[flags_at + 1]]);
    if flags & MHD_RECOVERY != 0 {
        return Err(RarError::format("archive already has a recovery record"));
    }

    let end_start = {
        let mut pos = SIGNATURE + MAIN_HEADER;
        loop {
            if pos + 7 > bytes.len() {
                return Err(RarError::format(
                    "volume has no end block; refusing to insert a recovery record",
                ));
            }
            let head_type = bytes[pos + 2];
            let block_flags = u16::from_le_bytes([bytes[pos + 3], bytes[pos + 4]]);
            let head_size = usize::from(u16::from_le_bytes([bytes[pos + 5], bytes[pos + 6]]));
            if head_type == ENDARC_HEAD {
                break pos;
            }
            let add_size = if block_flags & 0x8000 != 0 {
                let raw = bytes
                    .get(pos + 7..pos + 11)
                    .ok_or_else(|| RarError::format("truncated RAR4 block header"))?;
                usize::try_from(u32::from_le_bytes(raw.try_into().unwrap()))
                    .map_err(|_| RarError::format("RAR4 block size overflows host address space"))?
            } else {
                0
            };
            pos = pos
                .checked_add(head_size)
                .and_then(|value| value.checked_add(add_size))
                .ok_or_else(|| RarError::format("RAR4 block offset overflows"))?;
        }
    };

    // The header keeps its 13-byte size; only the flag and the CRC change.
    let new_flags = flags | MHD_RECOVERY;
    bytes[flags_at..flags_at + 2].copy_from_slice(&new_flags.to_le_bytes());
    let crc = header_crc16(&bytes[SIGNATURE + 2..SIGNATURE + MAIN_HEADER]);
    bytes[SIGNATURE..SIGNATURE + 2].copy_from_slice(&crc.to_le_bytes());

    let prefix = &bytes[..end_start];
    let rec_sectors = crate::recovery::legacy_rr::recovery_sector_count(prefix.len(), percent);
    let file_time = std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| {
            crate::format::shared::legacy_time::unix_to_dos_time(since.as_secs() as u32)
        });
    let record = crate::recovery::legacy_rr::build_legacy_recovery_block_with_time(
        prefix,
        rec_sectors,
        file_time,
    )?;

    let tmp = path.with_file_name(format!(
        ".{}.rr.tmp",
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    let result = (|| {
        let mut out = std::fs::File::create(&tmp)?;
        out.write_all(&bytes[..end_start])?;
        out.write_all(&record)?;
        out.write_all(&bytes[end_start..])?;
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
