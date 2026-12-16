//! Legacy (RAR 1.5–4.x) recovery-record repair — the RAR 3-style
//! `PROTECT_HEAD` (0x78) inline recovery record.
//!
//! The recovery record covers the archive prefix in 512-byte sectors. Each
//! sector's CRC16 (the low 16 bits of the ones-complemented CRC32) is stored
//! in a tag table, and `rec_sectors` XOR parity sectors follow it. Repair =
//! compare stored tags against recomputed ones, then XOR the surviving
//! sectors of each parity group back into the parity to rebuild the damaged
//! sector. Ported from the `rars` project
//! (<https://github.com/bitplane/rars>, `repair_protect_head_bytes`), licensed
//! Apache-2.0, at upstream revision `c08a17b`; validated against
//! genuine RAR 2.5/3.x archives. See NOTICE for attribution and the unresolved
//! workspace-metadata/COPYING difference.
//!
//! Two on-disk block shapes carry the same data layout:
//!
//! - `PROTECT_HEAD` (0x78), the RAR 2.5-era form: a 26-byte header whose
//!   `[12..14]` rec_sectors (u16), `[14..18]` total_blocks (u32) and
//!   `[18..26]` = `Protect!` mark sit in the fixed header.
//! - `NEWSUB` (0x7a) named `RR`, the RAR 3.x/4.x form WinRAR 6.23 writes:
//!   a FILE_HEAD-shaped header (32 fixed + name), then after the `RR` name a
//!   20-byte tail = `Protect+` + rec_sectors (u32) + total_blocks (u32) +
//!   zero. Its `host_os` is the writer's platform, like the member heads:
//!   WinRAR 6.23 on Linux writes `3`. The data area (tags + parity) follows
//!   the header either way.
//!
//! The write side (`build_legacy_recovery_block`) emits the NEWSUB form, the
//! one WinRAR's RAR4 writer produces, so its own repair path handles it.
//!
//! Only archives whose creator added `-rr` are repairable — without the
//! redundant parity there is nothing to rebuild from. The legacy `.rev`
//! recovery volumes are a separate follow-up.
#![deny(clippy::cast_possible_truncation)] // offsets/sizes read from a damaged archive are u64; no silent narrowing

use crate::detect::{RAR4_SIGNATURE, find_bytes};
use crate::error::{RarError, RarResult};
use crate::format::rar4::{
    ENDARC_HEAD, LONG_BLOCK, MAIN_HEAD, MHD_PASSWORD, NEWSUB_HEAD, PROTECT_HEAD, is_head_type,
};
use std::path::Path;

/// `PROTECT_HEAD` / `RR` NEWSUB parsed from a legacy archive
/// (file-absolute positions).
#[derive(Debug, Clone)]
pub(crate) struct Rar4Protect {
    /// Number of 512-byte parity sectors.
    pub rec_sectors: u32,
    /// Number of 512-byte sectors the record declares as protected.
    pub total_blocks: u32,
    /// Must be the 8 bytes `Protect!` (0x78) or `Protect+` (0x7a).
    pub mark: [u8; 8],
    /// File-absolute offset of the recovery block's data area (tag table +
    /// parity sectors).
    pub data_start: usize,
    /// File-absolute end of the recovery block's data area.
    pub data_end: usize,
    /// File-absolute offset where the recovery block itself starts.
    pub block_offset: usize,
}

/// Whether a byte stream carries a legacy RAR4 `PROTECT_HEAD` recovery
/// record, and where the archive (signature) starts.
pub(crate) struct Rar4ProtectScan {
    pub sfx_offset: usize,
    pub protect: Option<Rar4Protect>,
}

/// Find the RAR4 signature inside `bytes` (SFX stubs allowed, bounded like
/// the reader's own scan) and walk the blocks looking for a recovery record
/// (either the PROTECT_HEAD 0x78 or the NEWSUB 0x7a `RR` form).
///
/// Header-encrypted (`-hp`) archives need [`scan_protect_with_password`]:
/// this wrapper only sees plaintext block headers.
#[allow(dead_code)] // kept as the plaintext shortcut; tests exercise it directly
pub(crate) fn scan_protect(bytes: &[u8]) -> RarResult<Rar4ProtectScan> {
    scan_protect_with_password(bytes, None)
}

/// [`scan_protect`] for an archive that may be `-hp` header-encrypted.
///
/// The main header is always plaintext and carries `MHD_PASSWORD`; every
/// block after it is `[8B salt][AES-128-CBC header][plaintext data]`, so the
/// scan decrypts each header before reading its fields (the record's own
/// data area — tags and parity — is never encrypted). `password` is ignored
/// for plaintext archives and required for encrypted ones.
pub(crate) fn scan_protect_with_password(
    bytes: &[u8],
    password: Option<&[u8]>,
) -> RarResult<Rar4ProtectScan> {
    scan_protect_impl(bytes, password, false)
}

/// [`scan_protect_with_password`] tolerating corrupt block headers: a block
/// that cannot be parsed or whose declared size runs past the archive makes
/// the walk resync to the next valid header instead of aborting, so the record
/// is still found when an earlier block is damaged. Only the repair path uses
/// it; the edit path needs the strict scan (a malformed archive is an error
/// there).
pub(crate) fn scan_protect_tolerant(
    bytes: &[u8],
    password: Option<&[u8]>,
) -> RarResult<Rar4ProtectScan> {
    scan_protect_impl(bytes, password, true)
}

fn scan_protect_impl(
    bytes: &[u8],
    password: Option<&[u8]>,
    tolerant: bool,
) -> RarResult<Rar4ProtectScan> {
    let sig = find_bytes(bytes, RAR4_SIGNATURE, 8 * 1024 * 1024)
        .ok_or_else(|| RarError::format("not a RAR4 archive (signature not found)"))?;
    let mut stream = std::io::Cursor::new(bytes);
    let protect = scan_protect_stream(
        &mut stream,
        sig + RAR4_SIGNATURE.len(),
        bytes.len(),
        password,
        tolerant,
    )?;
    Ok(Rar4ProtectScan {
        sfx_offset: sig,
        protect,
    })
}

/// [`scan_protect_with_password`] over a file path: only the signature
/// prefix and the block headers are read, so a multi-GiB archive is scanned
/// with bounded memory instead of being loaded whole.
pub(crate) fn scan_protect_file(
    path: &std::path::Path,
    password: Option<&[u8]>,
) -> RarResult<Rar4ProtectScan> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = std::fs::File::open(path).map_err(RarError::Io)?;
    let file_len_u64 = file.metadata().map_err(RarError::Io)?.len();
    let file_len = usize::try_from(file_len_u64)
        .map_err(|_| RarError::format("RAR4: archive size overflows host address space"))?;
    // The signature may sit behind an SFX stub, like the slice scanner.
    let probe_len = (8 * 1024 * 1024).min(file_len);
    let mut prefix = vec![0u8; probe_len];
    let mut filled = 0usize;
    while filled < probe_len {
        let n = file.read(&mut prefix[filled..]).map_err(RarError::Io)?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    prefix.truncate(filled);
    let sig = find_bytes(&prefix, RAR4_SIGNATURE, probe_len)
        .ok_or_else(|| RarError::format("not a RAR4 archive (signature not found)"))?;
    file.seek(SeekFrom::Start((sig + RAR4_SIGNATURE.len()) as u64))
        .map_err(RarError::Io)?;
    let protect = scan_protect_stream(
        &mut file,
        sig + RAR4_SIGNATURE.len(),
        file_len,
        password,
        false,
    )?;
    Ok(Rar4ProtectScan {
        sfx_offset: sig,
        protect,
    })
}

/// The shared block walk behind both scanners: `pos` starts just past the
/// archive signature and `file_len` bounds every block. `password` is
/// required once the main header latches `-hp`.
fn scan_protect_stream<R: std::io::Read + std::io::Seek>(
    stream: &mut R,
    mut pos: usize,
    file_len: usize,
    password: Option<&[u8]>,
    tolerant: bool,
) -> RarResult<Option<Rar4Protect>> {
    let mut protect = None;
    // `-hp` flag, latched from the (plaintext) main header: every block
    // after it has an encrypted header.
    let mut encrypted = false;
    // A RAR 2.5 `-rr` set places its PROTECT_HEAD record *after* the
    // end-of-archive block, so the walk continues past ENDARC until the
    // stream ends or a record shows up.
    let mut past_endarc = false;
    // A block found by resynchronizing past a corrupt one; consumed on the
    // next iteration (the stream is already positioned past it).
    let mut resynced: Option<crate::format::rar4::Rar4Block> = None;
    while pos + 7 <= file_len {
        if past_endarc && resynced.is_none() {
            // Only a block header is considered after ENDARC; arbitrary
            // trailing bytes end the scan.
            let here = stream.stream_position().map_err(RarError::Io)?;
            let mut probe = [0u8; 3];
            let n = stream.read(&mut probe).map_err(RarError::Io)?;
            stream
                .seek(std::io::SeekFrom::Start(here))
                .map_err(RarError::Io)?;
            if n < probe.len() || !is_head_type(probe[2]) {
                break;
            }
        }
        let block = match resynced.take() {
            Some(block) => block,
            None => {
                // A damaged header is exactly what this scanner exists to
                // repair, so the envelope CRC is not checked; only the shared
                // bounds apply.
                match crate::format::rar4::read_block(
                    &mut *stream,
                    encrypted,
                    password,
                    crate::format::rar4::EnvelopePolicy::REPAIR,
                ) {
                    Ok(Some(block)) => block,
                    Ok(None) => break,
                    // A header too broken to parse means a corrupt block, not
                    // the record: resync past it and keep looking, the way
                    // WinRAR searches for the record.
                    Err(error) if tolerant && !matches!(error, RarError::Io(_)) => {
                        match crate::format::rar4::resync_block(
                            &mut *stream,
                            (pos as u64).saturating_add(1),
                        )? {
                            Some(block) => {
                                pos = usize::try_from(block.offset).unwrap_or(usize::MAX);
                                resynced = Some(block);
                                continue;
                            }
                            None => break,
                        }
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        let start = usize::try_from(block.offset).unwrap_or(usize::MAX);
        let header = &block.header;
        let head_type = block.head_type;
        let flags = block.flags;
        let on_disk_header = usize::try_from(block.on_disk_header()).unwrap_or(usize::MAX);
        // `total_size` is a 64-bit on-disk field: a crafted LONG_BLOCK can push
        // it past `usize` on a 32-bit host, where the old `as usize` wrapped.
        // Treat a value that does not fit, or a range past the file, the same
        // way — as an unusable size that the walk must resync past.
        let total = usize::try_from(block.total_size).unwrap_or(usize::MAX);
        if start.checked_add(total).is_none_or(|end| end > file_len) {
            if !tolerant {
                return Err(RarError::format("RAR4: truncated block"));
            }
            // The size fields are unusable (a damaged header derailed the
            // walk): resync to the next valid block rather than giving up on
            // finding the record at all.
            match crate::format::rar4::resync_block(&mut *stream, (start as u64).saturating_add(1))?
            {
                Some(block) => {
                    pos = usize::try_from(block.offset).unwrap_or(usize::MAX);
                    resynced = Some(block);
                    continue;
                }
                None => break,
            }
        }
        if head_type == MAIN_HEAD && flags & MHD_PASSWORD != 0 {
            // MAIN_HEAD + MHD_PASSWORD: the rest of the archive is `-hp`.
            encrypted = true;
        }

        // RAR 2.5-era PROTECT_HEAD (0x78): 26-byte fixed header with the
        // `Protect!` mark in the last eight bytes.
        if head_type == PROTECT_HEAD
            && header.len() == 26
            && flags & LONG_BLOCK != 0
            && header.get(18..26) == Some(b"Protect!")
        {
            let rec_sectors = u16::from_le_bytes(header[12..14].try_into().unwrap());
            let total_blocks = u32::from_le_bytes(header[14..18].try_into().unwrap());
            let data_start = start + on_disk_header;
            let data_end = start + total;
            if u64::from(total_blocks) * 2 + u64::from(rec_sectors) * 512
                != data_end.checked_sub(data_start).unwrap_or(usize::MAX) as u64
            {
                return Err(RarError::format(
                    "RAR4: recovery data size does not match header",
                ));
            }
            protect = Some(Rar4Protect {
                rec_sectors: u32::from(rec_sectors),
                total_blocks,
                mark: [0x50, 0x72, 0x6f, 0x74, 0x65, 0x63, 0x74, 0x21], // "Protect!"
                data_start,
                data_end,
                block_offset: start,
            });
            break;
        }

        // RAR 3.x/4.x NEWSUB (0x7a) named `RR`: FILE_HEAD-shaped header
        // whose 20-byte tail after the name is `Protect+` + rec_sectors
        // (u32) + total_blocks (u32) + zero.
        if head_type == NEWSUB_HEAD
            && flags & LONG_BLOCK != 0
            && header.len() >= 32 + 2 + 20
            && header.get(32..34) == Some(b"RR")
        {
            let name_size = u16::from_le_bytes(header[26..28].try_into().unwrap()) as usize;
            let tail = 32 + name_size;
            if header.get(tail..tail + 8) == Some(b"Protect+") {
                // `name_size` is attacker-controlled, so "Protect+" can sit at
                // the very end of the header; the two four-byte fields that
                // follow need their own bounds check.
                let Some(rec_bytes) = header.get(tail + 8..tail + 12) else {
                    return Err(RarError::format("RAR4: recovery header truncated"));
                };
                let Some(total_bytes) = header.get(tail + 12..tail + 16) else {
                    return Err(RarError::format("RAR4: recovery header truncated"));
                };
                let rec_sectors = u32::from_le_bytes(rec_bytes.try_into().unwrap());
                let total_blocks = u32::from_le_bytes(total_bytes.try_into().unwrap());
                let data_start = start + on_disk_header;
                let data_end = start + total;
                if u64::from(total_blocks) * 2 + u64::from(rec_sectors) * 512
                    != data_end.checked_sub(data_start).unwrap_or(usize::MAX) as u64
                {
                    return Err(RarError::format(
                        "RAR4: recovery data size does not match header",
                    ));
                }
                protect = Some(Rar4Protect {
                    rec_sectors,
                    total_blocks,
                    mark: [0x50, 0x72, 0x6f, 0x74, 0x65, 0x63, 0x74, 0x2b], // "Protect+"
                    data_start,
                    data_end,
                    block_offset: start,
                });
                break;
            }
        }
        if head_type == ENDARC_HEAD {
            past_endarc = true;
        }
        pos = start + total;
    }
    Ok(protect)
}

/// One damaged 512-byte sector of a legacy recovery record, on the sector grid
/// anchored at the archive signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct DamagedSector {
    /// Sector index.
    pub index: u32,
    /// Byte offset of the sector's first byte in the archive.
    pub offset: u64,
    /// Whether parity rebuilt it (`false` = damage the record cannot reach:
    /// two damaged sectors in one parity group, or a record written without
    /// coverage for its own final partial sector).
    pub recovered: bool,
}

/// Outcome of a legacy repair: every damaged sector and whether a rebuilt
/// archive was written. WinRAR reports one line per entry
/// (`Sector N (offsets ...) damaged - data recovered|cannot recover data`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct LegacyRepair {
    /// Damaged sectors in index order, empty when the archive was intact.
    pub sectors: Vec<DamagedSector>,
    /// Whether the rebuilt archive was written to the destination.
    pub repaired: bool,
}

/// The bytes a sector's tag covers: a complete sector as stored, or — for the
/// record's own final sector, whose tail is where the record block itself sits
/// — the protected prefix zero-padded to 512. WinRAR tags and parity-cover
/// that sector the same way (verified against 6.23 output).
#[cfg(test)]
impl LegacyRepair {
    /// Whether the archive was already intact (nothing to fix).
    pub(crate) fn is_intact(&self) -> bool {
        self.sectors.is_empty()
    }

    /// The damaged sectors parity could not rebuild.
    pub(crate) fn unrecovered(&self) -> Vec<DamagedSector> {
        self.sectors
            .iter()
            .copied()
            .filter(|sector| !sector.recovered)
            .collect()
    }
}

fn protected_sector_image(bytes: &[u8], start: usize, prefix_end: usize) -> [u8; 512] {
    let mut image = [0u8; 512];
    // `start` can sit one sector short of `usize::MAX` (a crafted grid), so the
    // `+ 512` must saturate rather than wrap on a 32-bit host.
    let end = start.saturating_add(512).min(prefix_end).min(bytes.len());
    if end > start {
        image[..end - start].copy_from_slice(&bytes[start..end]);
    }
    image
}

/// File-absolute offset of sector `index` on the 512-byte grid anchored at
/// `sfx_offset`, or `None` when it does not fit `usize`. The declared
/// `total_blocks` is attacker-controlled, so on a 32-bit host `index * 512`
/// can overflow past `usize` (or the `+ sfx_offset` can): such a sector is off
/// the end of an addressable archive either way, so the caller reads it as
/// zeros and its tag mismatches.
fn sector_start(sfx_offset: usize, index: usize) -> Option<usize> {
    index
        .checked_mul(512)
        .and_then(|delta| sfx_offset.checked_add(delta))
}

/// Check every sector a record declares and rebuild what parity can, returning
/// the per-sector outcome and the rebuilt image (only when a sector was
/// rebuilt). `sfx_offset` is where the archive signature starts (0 for plain
/// archives); the 512-byte sector grid is anchored there. Damage parity cannot
/// reach is reported per sector rather than raised: WinRAR reports
/// `cannot recover data` and lets the caller decide.
pub(crate) fn repair_protect_head(
    bytes: &[u8],
    sfx_offset: usize,
    protect: &Rar4Protect,
) -> RarResult<(LegacyRepair, Option<Vec<u8>>)> {
    if protect.rec_sectors == 0 {
        return Err(RarError::format(
            "RAR4: recovery record has no parity sectors",
        ));
    }
    if &protect.mark != b"Protect!" && &protect.mark != b"Protect+" {
        return Err(RarError::format("RAR4: recovery mark is invalid"));
    }
    if protect.data_end > bytes.len() {
        return Err(RarError::format("RAR4: protected range is invalid"));
    }
    let total_blocks = protect.total_blocks as usize;
    let recovery = &bytes[protect.data_start..protect.data_end];
    let tag_len = total_blocks
        .checked_mul(2)
        .ok_or_else(|| RarError::format("RAR4: recovery tag size overflows"))?;
    let parity_len = (protect.rec_sectors as usize)
        .checked_mul(512)
        .ok_or_else(|| RarError::format("RAR4: recovery parity size overflows"))?;
    if recovery.len() != tag_len + parity_len {
        return Err(RarError::format("RAR4: recovery data size is invalid"));
    }
    let tags = &recovery[..tag_len];
    let parity = &recovery[tag_len..];
    // The protected prefix ends where the record block begins; the record's
    // own final sector overlaps it and is only partly on disk.
    let prefix_end = protect.block_offset;
    let rec_sectors = protect.rec_sectors as usize;
    let expected_tag =
        |index: usize| u16::from_le_bytes(tags[index * 2..index * 2 + 2].try_into().unwrap());

    // Every declared sector is checked, including the final partial one: a
    // damaged tail sector is a data error WinRAR does not report as healthy.
    let mut damaged = Vec::new();
    for index in 0..total_blocks {
        let image = sector_start(sfx_offset, index).map_or([0u8; 512], |start| {
            protected_sector_image(bytes, start, prefix_end)
        });
        if sector_tag(&image) != expected_tag(index) {
            damaged.push(index);
        }
    }
    if damaged.is_empty() {
        return Ok((LegacyRepair::default(), None));
    }

    // A parity slot can rebuild a sector only when it is that slot's single
    // damaged member; the rest of the group must be intact to divide it out.
    let mut slots: Vec<Vec<usize>> = vec![Vec::new(); rec_sectors];
    for &index in &damaged {
        slots[index % rec_sectors].push(index);
    }

    let mut rebuilt = bytes.to_vec();
    let mut sectors = Vec::with_capacity(damaged.len());
    let mut repaired = false;
    for (slot, indexes) in slots.iter().enumerate() {
        for &missing in indexes {
            let offset = sfx_offset as u64 + missing as u64 * 512;
            let mut recovered = false;
            if indexes.len() == 1 {
                let mut sector = parity[slot * 512..slot * 512 + 512].to_vec();
                for index in (slot..total_blocks).step_by(rec_sectors) {
                    if index == missing {
                        continue;
                    }
                    // An unaddressable sector is off the archive, so it
                    // contributes zeros to the parity — skip it.
                    let Some(start) = sector_start(sfx_offset, index) else {
                        continue;
                    };
                    let image = protected_sector_image(bytes, start, prefix_end);
                    for (out, byte) in sector.iter_mut().zip(&image) {
                        *out ^= *byte;
                    }
                }
                // Only the prefix part of the sector exists on disk: the tail
                // of the record's own final sector is the record block.
                if sector_tag(&sector) == expected_tag(missing)
                    && let Some(start) = sector_start(sfx_offset, missing)
                {
                    let end = start.saturating_add(512).min(prefix_end).min(rebuilt.len());
                    if end > start {
                        rebuilt[start..end].copy_from_slice(&sector[..end - start]);
                        recovered = true;
                        repaired = true;
                    }
                }
            }
            sectors.push(DamagedSector {
                index: u32::try_from(missing).unwrap_or(u32::MAX),
                offset,
                recovered,
            });
        }
    }

    Ok((
        LegacyRepair { sectors, repaired },
        repaired.then_some(rebuilt),
    ))
}

/// Repair the legacy archive at `src` into `dst` when it carries a
/// PROTECT_HEAD recovery record: `dst` is written only when parity rebuilt a
/// sector.
pub(crate) fn repair_legacy_archive_path_with_control(
    src: &std::path::Path,
    dst: &std::path::Path,
    password: Option<&str>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut progress: Option<&mut dyn FnMut(u64, u64)>,
) -> RarResult<LegacyRepair> {
    let check_cancel = || -> RarResult<()> {
        if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            Err(RarError::Cancelled)
        } else {
            Ok(())
        }
    };
    check_cancel()?;
    let bytes = std::fs::read(src).map_err(|e| RarError::io_context_with("read", src, e))?;
    check_cancel()?;
    let scan = scan_protect_tolerant(&bytes, password.map(str::as_bytes))?;
    let Some(protect) = scan.protect else {
        return Err(RarError::no_recovery_record(
            "archive has no legacy PROTECT_HEAD recovery record",
        ));
    };
    let (report, rebuilt) = repair_protect_head(&bytes, scan.sfx_offset, &protect)?;
    check_cancel()?;
    let mut report_progress = |done: u64, total: u64| {
        if let Some(progress) = progress.as_mut() {
            (**progress)(done, total);
        }
    };
    let Some(rebuilt) = rebuilt else {
        report_progress(0, 2);
        report_progress(2, 2);
        return Ok(report);
    };
    let total = bytes.len() as u64 + rebuilt.len() as u64;
    report_progress(0, total);
    // Keep the write atomic: stage next to the destination, then rename.
    use std::io::Write;
    let (staged, mut file) =
        crate::fs::atomic::StagedFile::create(dst).map_err(|e| annotate_staged_io(dst, e))?;
    file.write_all(&rebuilt)
        .map_err(|e| RarError::io_context_with("write", dst, e))?;
    check_cancel()?;
    drop(file);
    staged.commit()?;
    report_progress(total, total);
    Ok(report)
}

fn annotate_staged_io(path: &std::path::Path, error: RarError) -> RarError {
    if error.io_error().is_some() {
        RarError::context(format!("create {}", path.display()), error)
    } else {
        error
    }
}

/// Crate-internal wrapper used by unit tests: repair a legacy archive with no
/// password or cancellation.
#[cfg(test)]
pub(crate) fn repair_legacy_archive_path(
    src: impl AsRef<std::path::Path>,
    dst: impl AsRef<std::path::Path>,
) -> RarResult<LegacyRepair> {
    repair_legacy_archive_path_with_control(src.as_ref(), dst.as_ref(), None, None, None)
}

/// Crate-internal wrapper used by unit tests: repair a `-hp` legacy archive.
#[cfg(test)]
pub(crate) fn repair_legacy_archive_path_with_password(
    src: impl AsRef<std::path::Path>,
    dst: impl AsRef<std::path::Path>,
    password: impl Into<crate::Password>,
) -> RarResult<LegacyRepair> {
    let password = password.into();
    repair_legacy_archive_path_with_control(
        src.as_ref(),
        dst.as_ref(),
        (!password.is_empty()).then_some(password.expose()),
        None,
        None,
    )
}

// ── Write side ──────────────────────────────────────────────────────────────

/// Sector CRC16 for one 512-byte protected sector: the low 16 bits of the
/// ones-complemented CRC32 (matches both the 0x78 read path and WinRAR's
/// RAR4 NEWSUB tags, verified against 6.23 output).
pub(crate) fn sector_tag(sector: &[u8]) -> u16 {
    (!crate::crc32::crc32(sector) & 0xffff) as u16
}

/// Number of 512-byte sectors a legacy `-rrN%` record declares over a
/// `prefix` of `prefix_len` bytes, matching WinRAR 6.23's own count exactly
/// (disassembled from `Rar.exe` and checked byte-for-byte across sizes and
/// percentages): the requested percentage is scaled by `N*10 - 4` per
/// 512000 protected bytes and biased by two sectors — a small archive still
/// gets a usable record. When even that covers the whole prefix, the percent
/// form degrades to "one sector per prefix sector". The `-rrN` (no percent)
/// count form is used verbatim by the caller instead.
pub(crate) fn recovery_sector_count(prefix_len: usize, percent: u8) -> u32 {
    let prefix = prefix_len as u64;
    let factor = u64::from(percent).saturating_mul(10).saturating_sub(4);
    let mut count = factor.saturating_mul(prefix) / 512_000 + 2;
    if prefix < count.saturating_mul(512) {
        count = (prefix >> 9) + 1;
    }
    u32::try_from(count.min(0x8_0000)).unwrap_or(u32::MAX)
}

/// Build a complete RAR 3.x/4.x NEWSUB (0x7a) recovery block — the shape
/// WinRAR 6.23's RAR4 writer produces for `-rr`: a FILE_HEAD-shaped header
/// named `RR` with a `Protect+` tail, followed by the tag table (one
/// sector CRC16 per protected 512-byte sector) and `rec_sectors` XOR
/// parity sectors. `prefix` is the archive bytes the record protects
/// (everything written before this block); the 512-byte sector grid is
/// anchored at `prefix[0]`, and `total_blocks` covers the whole prefix
/// (the final partial sector is still CRC-protected and parity-covered).
///
/// The caller appends this block between the last member and the
/// end-of-archive block.
pub(crate) fn build_legacy_recovery_block(prefix: &[u8], rec_sectors: u32) -> RarResult<Vec<u8>> {
    build_legacy_recovery_block_with_time(prefix, rec_sectors, 0)
}

/// Same as [`build_legacy_recovery_block`], but stamps the volume's DOS
/// modification time into the header like WinRAR does. `ch -rr` passes the
/// volume's own mtime; the write path leaves it zero because the file does
/// not exist yet when the record is sized.
pub(crate) fn build_legacy_recovery_block_with_time(
    prefix: &[u8],
    rec_sectors: u32,
    file_time: u32,
) -> RarResult<Vec<u8>> {
    let (tags, parity, total_blocks) = legacy_record_data(prefix, rec_sectors)?;
    let data_len = tags.len() + parity.len();
    let data_len_u32 = u32::try_from(data_len)
        .map_err(|_| RarError::format("RAR4: recovery data size overflows u32"))?;
    let mut header = Vec::with_capacity(32 + 2 + 20);
    // CRC placeholder + type + flags (LONG_BLOCK) + head_size + add_size.
    header.extend_from_slice(&[0u8; 2]);
    header.push(NEWSUB_HEAD);
    header.extend_from_slice(&(0xC000u16).to_le_bytes()); // LONG_BLOCK
    header.extend_from_slice(&(54u16).to_le_bytes()); // head_size
    header.extend_from_slice(&data_len_u32.to_le_bytes()); // packed/add
    header.extend_from_slice(&data_len_u32.to_le_bytes()); // unpacked
    header.push(crate::platform::rar4_host_os()); // host_os: 2 Windows, 3 Unix
    // WinRAR writes the archive's CRC32 here; UnRAR never reads it back and
    // its definition is undocumented (it is not the prefix CRC), so it stays
    // zero. The timestamp is the volume file's mtime, as WinRAR stores it.
    header.extend_from_slice(&0u32.to_le_bytes()); // file_crc
    header.extend_from_slice(&file_time.to_le_bytes()); // file_time
    header.push(29); // unp_ver
    header.push(0x30); // method: store
    header.extend_from_slice(&2u16.to_le_bytes()); // name_size
    header.extend_from_slice(&0u32.to_le_bytes()); // file_attr
    header.extend_from_slice(b"RR");
    header.extend_from_slice(b"Protect+");
    header.extend_from_slice(&rec_sectors.to_le_bytes());
    header.extend_from_slice(&total_blocks.to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes());
    debug_assert_eq!(header.len(), 54);

    // Header CRC16 over bytes[2..] (the RAR4 convention).
    let crc = (crate::crc32::crc32(&header[2..]) & 0xffff) as u16;
    header[0..2].copy_from_slice(&crc.to_le_bytes());

    let mut out = header;
    out.extend_from_slice(&tags);
    out.extend_from_slice(&parity);
    Ok(out)
}

/// Build a RAR 2.5-era PROTECT_HEAD (0x78) record: a fixed 26-byte header
/// carrying the `Protect!` mark, followed by the same tag table and parity
/// sectors as the NEWSUB shape. RAR 2.5 writes this record *after* the
/// end-of-archive block (its predecessor, RAR 2.0, put a 0x78 record before
/// ENDARC); both are supported by the reader and the editor.
#[cfg(test)]
pub(crate) fn build_legacy_protect_head_block(
    prefix: &[u8],
    rec_sectors: u32,
) -> RarResult<Vec<u8>> {
    let rec_sectors = u16::try_from(rec_sectors)
        .map_err(|_| RarError::invalid_option("recovery sector count overflows a 16-bit field"))?;
    let (tags, parity, total_blocks) = legacy_record_data(prefix, u32::from(rec_sectors))?;
    let data_len = tags.len() + parity.len();
    let data_len_u32 = u32::try_from(data_len)
        .map_err(|_| RarError::format("RAR4: recovery data size overflows u32"))?;
    let mut header = vec![0u8; 26];
    header[2] = PROTECT_HEAD;
    header[3..5].copy_from_slice(&LONG_BLOCK.to_le_bytes());
    header[5..7].copy_from_slice(&26u16.to_le_bytes()); // head_size
    header[7..11].copy_from_slice(&data_len_u32.to_le_bytes()); // add_size
    header[12..14].copy_from_slice(&rec_sectors.to_le_bytes());
    header[14..18].copy_from_slice(&total_blocks.to_le_bytes());
    header[18..26].copy_from_slice(b"Protect!");
    let crc = (crate::crc32::crc32(&header[2..]) & 0xffff) as u16;
    header[0..2].copy_from_slice(&crc.to_le_bytes());

    let mut out = header;
    out.extend_from_slice(&tags);
    out.extend_from_slice(&parity);
    Ok(out)
}

/// The tag table (one little-endian CRC16 per protected 512-byte sector,
/// partial tail zero-padded) and XOR parity sectors shared by both legacy
/// record shapes.
fn legacy_record_data(prefix: &[u8], rec_sectors: u32) -> RarResult<(Vec<u8>, Vec<u8>, u32)> {
    if rec_sectors == 0 {
        return Err(RarError::format(
            "RAR4: recovery record needs at least one parity sector",
        ));
    }
    let total_blocks = u32::try_from(prefix.len().div_ceil(512))
        .map_err(|_| RarError::format("RAR4: too many recovery sectors"))?;
    if total_blocks == 0 {
        return Err(RarError::format(
            "RAR4: recovery record over an empty archive",
        ));
    }
    // The parity is held in memory while it is built (like the prefix), so an
    // absurd `-rr<N>` count is rejected instead of overflowing the size math.
    let parity_len = (rec_sectors as usize)
        .checked_mul(512)
        .ok_or_else(|| RarError::format("RAR4: recovery parity size overflows"))?;
    // Sector tags (little-endian u16 each): every declared sector, with a
    // partial tail zero-padded for its tag CRC, matching the reader.
    let mut tags = Vec::with_capacity(total_blocks as usize * 2);
    let mut parity = vec![0u8; parity_len];
    let mut sector = [0u8; 512];
    for block in 0..total_blocks as usize {
        let start = block * 512;
        let end = (start + 512).min(prefix.len());
        sector[..end - start].copy_from_slice(&prefix[start..end]);
        sector[end - start..].fill(0);
        tags.extend_from_slice(&sector_tag(&sector).to_le_bytes());
        // Every declared sector — the zero-padded final partial one included —
        // joins its parity group, exactly as WinRAR's records do (verified
        // against 6.23 output): without it, damage in that sector can be seen
        // but never repaired.
        let slot = block % rec_sectors as usize;
        for (out, byte) in parity[slot * 512..slot * 512 + 512].iter_mut().zip(&sector) {
            *out ^= *byte;
        }
    }

    Ok((tags, parity, total_blocks))
}

use std::io::Write;

/// Append an inline recovery record to the legacy RAR 1.5–4.x volume at
/// `path`, the way `Rar.exe ch -rr` does on a set: only the opened volume
/// changes and every other volume stays byte-identical.
///
/// RAR4 has no locator, so the only header change is the main header's
/// `MHD_RECOVERY` flag and its 16-bit header CRC; the NEWSUB record lands
/// between the member data and the end block.
pub fn insert_legacy_volume_recovery_record(path: impl AsRef<Path>, percent: u8) -> RarResult<()> {
    let path = path.as_ref();
    use crate::format::dispatch::legacy_checksum::header_crc16;
    use crate::format::rar4::{ENDARC_HEAD, MHD_RECOVERY};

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
            crate::format::dispatch::dos_time::unix_to_dos_time(
                u32::try_from(since.as_secs()).unwrap_or(u32::MAX),
            )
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

#[cfg(test)]
mod tests {
    #![allow(clippy::cast_possible_truncation)] // test fixtures build small in-memory lengths, not on-disk quantities
    use super::*;

    /// A NEWSUB `RR` block whose `name_size` pushes `Protect+` to the end of
    /// its own header must be rejected, not index past it.
    #[test]
    fn crafted_rr_name_size_does_not_panic() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(RAR4_SIGNATURE);
        let head_size = 54usize;
        let mut header = vec![0u8; head_size];
        header[2] = 0x7a; // NEWSUB_HEAD
        header[3..5].copy_from_slice(&0x8000u16.to_le_bytes()); // LONG_BLOCK
        header[5..7].copy_from_slice(&(head_size as u16).to_le_bytes());
        header[7..11].copy_from_slice(&0u32.to_le_bytes()); // no data area
        header[26..28].copy_from_slice(&14u16.to_le_bytes()); // name_size -> tail 46
        header[32..34].copy_from_slice(b"RR");
        header[46..54].copy_from_slice(b"Protect+"); // tail..tail+8
        bytes.extend_from_slice(&header);

        assert!(scan_protect(&bytes).is_err());
    }

    /// A block whose `head_size` is 7 while `LONG_BLOCK` demands a 4-byte
    /// ADD_SIZE must be rejected by the shared envelope reader instead of
    /// reading the size field past the header.
    #[test]
    fn short_long_block_is_rejected_without_panicking() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(RAR4_SIGNATURE);
        let mut header = vec![0u8; 7];
        header[2] = 0x74; // FILE_HEAD
        header[3..5].copy_from_slice(&0x8000u16.to_le_bytes()); // LONG_BLOCK
        header[5..7].copy_from_slice(&7u16.to_le_bytes());
        bytes.extend_from_slice(&header);

        let err = match scan_protect(&bytes) {
            Err(err) => err,
            Ok(_) => panic!("expected the malformed block to be rejected"),
        };
        assert!(
            matches!(err, RarError::Format(_)),
            "expected a format error, got {err}"
        );
    }

    /// A LONG_BLOCK's 64-bit `total_size` (head prefix + 4-byte ADD_SIZE) can
    /// exceed `usize` once truncated on a 32-bit host. With `ADD_SIZE =
    /// 0xFFFFFFF4` and a prefix of 11 the sum lands exactly on `usize::MAX`,
    /// so the old `as usize` + `start + total` overflowed; the walk must treat
    /// it as an unusable size instead of panicking.
    #[test]
    fn oversized_long_block_size_is_rejected_without_overflow() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(RAR4_SIGNATURE);
        let mut header = vec![0u8; 11];
        header[2] = 0x74; // FILE_HEAD
        header[3..5].copy_from_slice(&0x8000u16.to_le_bytes()); // LONG_BLOCK
        header[5..7].copy_from_slice(&11u16.to_le_bytes()); // head_size
        header[7..11].copy_from_slice(&0xFFFF_FFF4u32.to_le_bytes()); // ADD_SIZE
        bytes.extend_from_slice(&header);

        let err = match scan_protect(&bytes) {
            Err(err) => err,
            Ok(_) => panic!("expected the out-of-range block to be rejected"),
        };
        assert!(
            matches!(err, RarError::Format(_)),
            "expected a format error, got {err}"
        );
    }

    /// A crafted recovery record can declare far more 512-byte sectors than the
    /// archive holds: `total_blocks` is bounded only by the record's own data
    /// size (2 bytes of tags per declared sector). On a 32-bit host
    /// `index * 512` then overflows `usize` past sector 2^23 — before the
    /// `checked_mul` fix this panicked with "attempt to multiply with overflow".
    #[test]
    fn crafted_total_blocks_does_not_overflow_the_sector_grid() {
        let total_blocks: u32 = (1 << 23) + 1;
        let rec_sectors: u32 = 64;
        let recovery_len = total_blocks as usize * 2 + rec_sectors as usize * 512;
        let bytes = vec![0u8; recovery_len];
        let protect = Rar4Protect {
            rec_sectors,
            total_blocks,
            mark: *b"Protect+",
            data_start: 0,
            data_end: recovery_len,
            // Empty protected prefix: every declared sector reads as zeros, so
            // all are reported damaged, and the grid must still not wrap.
            block_offset: 0,
        };
        let (report, _rebuilt) = repair_protect_head(&bytes, 0, &protect).expect("must not panic");
        assert!(!report.sectors.is_empty());
    }

    #[test]
    fn protect_scan_finds_and_repairs_damage() {
        // A RAR 2.x archive with a 5% PROTECT_HEAD record, written by 2.90.
        let Some(made) = crate::test_winrar::archive("2-90", &["-rr5"], &["text.txt"]) else {
            return;
        };
        let original = made.read();
        let scan = scan_protect(&original).expect("scan");
        let protect = scan.protect.expect("protect record present");
        assert_eq!(&protect.mark, b"Protect!");

        // Damage 64 bytes inside sector 1 (same spot the reference test uses).
        let mut damaged = original.clone();
        let damage_offset = 512 + 16;
        damaged[damage_offset..damage_offset + 64].fill(0xa5);

        let (report, rebuilt) = repair_protect_head(&damaged, 0, &protect).expect("repair");
        assert!(
            report.repaired,
            "the damaged sector must be rebuilt: {report:?}"
        );
        assert_eq!(
            rebuilt.expect("damage found"),
            original,
            "repair restores the original bytes"
        );

        // An intact archive reports nothing to do.
        let (report, rebuilt) = repair_protect_head(&original, 0, &protect).expect("intact scan");
        assert!(report.is_intact(), "{report:?}");
        assert!(rebuilt.is_none());
    }

    /// Build a NEWSUB (0x7a) recovery block over a synthetic prefix and
    /// round-trip it through the same scan/repair path a legacy archive
    /// would: scan recognises the `RR` record, an intact copy reports no
    /// damage, and damage inside a protected sector is rebuilt exactly.
    #[test]
    fn newsub_rr_block_roundtrips_through_scan_and_repair() {
        use crate::format::rar4::RAR4_METHOD_STORE;
        use crate::format::rar4::write::{FileHeaderParams, build_file_header, build_main_header};

        // A minimal but structurally valid archive: signature + main header
        // + one stored member, whose payload fills most of the protected
        // range (the scan walks real RAR4 blocks, so the prefix cannot be
        // arbitrary bytes).
        let mut payload = Vec::with_capacity(200_000);
        let mut seed = 0x1234_5678u32;
        while payload.len() < 200_000 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            payload.push((seed >> 24) as u8);
        }
        let fh = build_file_header(&FileHeaderParams {
            flags: 0,
            packed_size: payload.len() as u32,
            unpacked_size: payload.len() as u32,
            host_os: 0,
            file_crc: 0,
            file_time: 0,
            unp_ver: 20,
            method: RAR4_METHOD_STORE,
            name: b"d.bin",
            attr: 0x20,
            window_bits: 0,
            salt: None,
            ext_time: None,
        })
        .expect("file head");
        let mut prefix = b"Rar!\x1a\x07\x00".to_vec();
        prefix.extend_from_slice(&build_main_header(0));
        prefix.extend_from_slice(&fh);
        prefix.extend_from_slice(&payload);

        // 10% recovery, using WinRAR's own sector-count rule.
        let rec = recovery_sector_count(prefix.len(), 10);
        assert_eq!(
            u64::from(rec),
            (10u64 * 10 - 4) * prefix.len() as u64 / 512_000 + 2,
            "rec formula follows WinRAR"
        );
        let block = build_legacy_recovery_block(&prefix, rec).expect("build");
        assert_eq!(
            block[15],
            crate::platform::rar4_host_os(),
            "RR host_os follows the writer's platform, as WinRAR does"
        );
        let total_blocks = prefix.len().div_ceil(512) as u32;
        assert_eq!(
            block.len(),
            54 + total_blocks as usize * 2 + rec as usize * 512
        );

        // Append the RR block + ENDARC.
        let mut archive = prefix.clone();
        let rr_offset = archive.len();
        archive.extend_from_slice(&block);
        archive.extend_from_slice(&[0, 0, 0x7b, 0, 0, 7, 0]); // ENDARC

        let scan = scan_protect(&archive).expect("scan");
        let protect = scan.protect.expect("NEWSUB RR record present");
        assert_eq!(&protect.mark, b"Protect+");
        assert_eq!(protect.rec_sectors, rec);
        assert_eq!(protect.total_blocks, total_blocks);
        assert_eq!(protect.block_offset, rr_offset);
        assert_eq!(protect.data_start, rr_offset + 54);

        // Intact: nothing to repair.
        let (report, rebuilt) = repair_protect_head(&archive, 0, &protect).expect("intact scan");
        assert!(report.is_intact(), "{report:?}");
        assert!(rebuilt.is_none());

        // Damage a stretch of a protected data sector (inside `payload`, far
        // from the recovery block itself) and rebuild it byte-identically.
        let mut damaged = archive.clone();
        let damage_at = 40_000;
        damaged[damage_at..damage_at + 128].fill(0x5a);
        let repaired = repair_protect_head(&damaged, 0, &protect)
            .expect("repair")
            .1
            .expect("damage found");
        assert_eq!(repaired, archive, "NEWSUB RR repair restores the prefix");

        // The record's own final sector: its tail is where the record block
        // sits, so only [sector_start, record_start) is on disk. WinRAR both
        // tags and parity-covers it; damage there must be found (never
        // reported as healthy) and rebuilt byte-identically.
        let last = total_blocks as usize - 1;
        let mut damaged = archive.clone();
        damaged[(last * 512)..rr_offset].fill(0x3c);
        let (report, rebuilt) = repair_protect_head(&damaged, 0, &protect).expect("tail scan");
        assert_eq!(
            report.sectors,
            vec![DamagedSector {
                index: last as u32,
                offset: last as u64 * 512,
                recovered: true,
            }],
            "{report:?}"
        );
        assert_eq!(
            rebuilt.expect("tail damage rebuilt"),
            archive,
            "the record's own final sector is rebuilt from parity"
        );

        // Two damaged sectors in the SAME parity group exceed that group's
        // capacity (one parity sector can rebuild one member), even though
        // the global count is far below the parity sector total. Both are
        // reported as unrecovered, the way WinRAR says `cannot recover data`,
        // rather than aborting the whole repair.
        let mut hopeless = archive.clone();
        hopeless[0..32].fill(0x7e);
        hopeless[(rec as usize * 512)..(rec as usize * 512 + 32)].fill(0x7e);
        let (report, rebuilt) = repair_protect_head(&hopeless, 0, &protect).expect("scan");
        assert!(!report.repaired, "{report:?}");
        assert!(rebuilt.is_none());
        let unrecovered = report.unrecovered();
        assert_eq!(
            unrecovered.iter().map(|s| s.index).collect::<Vec<_>>(),
            vec![0, rec],
            "{report:?}"
        );
        assert_eq!(unrecovered[1].offset, u64::from(rec) * 512);
    }

    /// The streaming file scanner must agree with the slice scanner it was
    /// split from (signature offset and every record position).
    #[test]
    fn scan_protect_file_matches_the_slice_scan() {
        let Some(made) = crate::test_winrar::archive("2-90", &["-rr5"], &["text.txt"]) else {
            return;
        };
        let original = made.read();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("protect.rar");
        std::fs::write(&path, &original).unwrap();

        let slice = scan_protect(&original).expect("slice scan");
        let file = scan_protect_file(&path, None).expect("file scan");
        assert_eq!(file.sfx_offset, slice.sfx_offset);
        let (slice, file) = (
            slice.protect.expect("slice record"),
            file.protect.expect("file record"),
        );
        assert_eq!(file.mark, slice.mark);
        assert_eq!(file.rec_sectors, slice.rec_sectors);
        assert_eq!(file.total_blocks, slice.total_blocks);
        assert_eq!(file.block_offset, slice.block_offset);
        assert_eq!(file.data_start, slice.data_start);
        assert_eq!(file.data_end, slice.data_end);
    }

    /// A crafted `total_blocks` puts the per-sector grid multiply (`index *
    /// 512`) past `usize` on a 32-bit host. The grid helper must report "off
    /// the archive" instead of overflowing, and an unaddressable sector must
    /// read as zeros so its tag never matches.
    #[test]
    fn crafted_sector_grid_does_not_overflow() {
        assert_eq!(sector_start(0, 0), Some(0));
        assert_eq!(sector_start(7, 2), Some(7 + 1024));
        // `index * 512` overflows.
        assert_eq!(sector_start(0, usize::MAX), None);
        // The `+ sfx_offset` overflows.
        assert_eq!(sector_start(usize::MAX, 1), None);
        // An unaddressable sector reads as zeros without panicking, so its
        // tag mismatches and it is reported damaged.
        assert_eq!(protected_sector_image(b"abc", usize::MAX, 3), [0u8; 512]);
    }

    /// The percent form is WinRAR's own `(N*10 - 4) * prefix / 512000 + 2`
    /// rule (see `recovery_sector_count`), including the degradation to
    /// "one sector per prefix sector" when the percentage covers everything.
    #[test]
    fn percent_recovery_count_matches_winrar() {
        // Values measured from Rar.exe 6.23 (`-ma4 -m0 -rr<N>%`, `-m0` stores
        // the file, so the prefix is the file plus its headers).
        assert_eq!(recovery_sector_count(60_064, 5), 7);
        assert_eq!(recovery_sector_count(250_064, 5), 24);
        assert_eq!(recovery_sector_count(1_000_064, 5), 91);
        assert_eq!(recovery_sector_count(1_000_064, 100), 1947);
        assert_eq!(recovery_sector_count(1_064, 1), 2);
        // 100% of a 196-sector prefix covers everything: one per sector.
        assert_eq!(recovery_sector_count(100_064, 100), 196);
    }
}
