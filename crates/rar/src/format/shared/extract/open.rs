//! Opening and signature verification, dispatched per family.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use crate::detect::RAR5_SIGNATURE;
use crate::detect::{ArchiveFamily, SFX_SCAN_LIMIT};
use crate::engine::Engine;
use crate::engine::discover_volumes;
use crate::error::{RarError, RarResult};

/// How much of the catalog to read on open.
///
/// Only RAR5 has a cheaper catalog to skip to: the quick-open record lists the
/// members WinRAR cached. RAR 1.3/1.4 and RAR4 have no such record, so both
/// depths run the same full scan for them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CatalogDepth {
    /// Scan every header.
    Full,
    /// Prefer the RAR5 quick-open record when the archive has one.
    Quick,
}

/// Open the archive and scan its catalog (every volume).
pub(crate) fn open_read(cx: &mut dyn Engine) -> RarResult<()> {
    open_catalog(cx, CatalogDepth::Full)
}

fn open_catalog(cx: &mut dyn Engine, depth: CatalogDepth) -> RarResult<()> {
    open_common(cx)?;
    match (cx.family(), depth) {
        (ArchiveFamily::Rar13, _) => {
            crate::format::rar13::extract::open_read_rar13(cx)?;
            cx.read_ctx_mut().catalog_complete = true;
        }
        (ArchiveFamily::Rar15To40, _) => {
            crate::format::rar4::extract::open_read_rar4(cx)?;
            cx.read_ctx_mut().catalog_complete = true;
        }
        (ArchiveFamily::Rar50Plus, CatalogDepth::Full) => {
            crate::format::rar5::extract::open::open_read_rar5(cx)?;
        }
        (ArchiveFamily::Rar50Plus, CatalogDepth::Quick) => {
            crate::format::rar5::extract::open::open_read_quick_rar5(cx)?;
        }
    }
    cx.reset_catalog_token()?;
    Ok(())
}

/// Open a damaged archive for reading, tolerating corrupt block headers: the
/// RAR5 and RAR4 scanners resync past them and the catalog keeps the members
/// that still parse. Used by `rar r`'s reconstruct fallback. RAR 1.3/1.4 has
/// no tolerant walk (the official tool refuses it too).
pub(crate) fn open_read_salvage(cx: &mut dyn Engine) -> RarResult<()> {
    open_common(cx)?;
    match cx.family() {
        ArchiveFamily::Rar50Plus => {
            crate::format::rar5::extract::open::rebuild_catalog_salvage(cx)?
        }
        ArchiveFamily::Rar15To40 => crate::format::rar4::extract::open_read_rar4_salvage(cx)?,
        ArchiveFamily::Rar13 => {
            return Err(RarError::unsupported(
                "salvage scan is not supported for RAR 1.3/1.4 archives",
            ));
        }
    }
    // A salvage scan recovered what it could, not the whole archive.
    cx.read_ctx_mut().catalog_complete = false;
    cx.reset_catalog_token()?;
    Ok(())
}

/// Open without a full block scan where the family supports a quick
/// catalog; families without one fall back to their full scan.
pub(crate) fn open_read_quick(cx: &mut dyn Engine) -> RarResult<()> {
    open_catalog(cx, CatalogDepth::Quick)
}

/// Complete a quick-open catalog before it is used as the whole member list.
///
/// `open_quick` may publish a catalog built from the RAR5 quick-open record,
/// which lists only the members whose packed data exceeded WinRAR's cache
/// threshold. Listing is exactly the operation that must not trust it (the
/// user asked which members exist), so a lister calls this after opening and
/// gets a full header scan when needed. Extraction of a named member does not
/// need it: the cached header is what the caller asked for.
pub(crate) fn open_read_complete(cx: &mut dyn Engine) -> RarResult<()> {
    open_read_quick(cx)?;
    if cx.family() == ArchiveFamily::Rar50Plus {
        crate::format::rar5::extract::open::ensure_complete_catalog(cx)?;
    }
    Ok(())
}

/// Whether the archive's headers are encrypted (`-hp`).
///
/// The cached flag is authoritative when present, but a catalog scan clears
/// it after reading, so this falls back to the per-family signal: RAR
/// 1.5–4.x records `MHD_PASSWORD` from its main header, and an `-hp` RAR5
/// archive always begins with a plaintext `ENCR` block (probed here). RAR
/// 1.3/1.4 has no header encryption and reports `false`.
pub(crate) fn probe_header_encryption(cx: &dyn Engine) -> bool {
    if cx.header_encryption() {
        return true;
    }
    if cx.is_rar13() {
        return false;
    }
    if cx.is_rar15_to40() {
        return cx.read_ctx().legacy.header_encrypted;
    }
    let Ok(mut file) = File::open(cx.path()) else {
        return false;
    };
    let start = cx.sfx_offset() + RAR5_SIGNATURE.len() as u64;
    if file.seek(SeekFrom::Start(start)).is_err() {
        return false;
    }
    matches!(
        crate::format::rar5::headers::read_block(&mut file, None),
        Ok(Some(meta)) if meta.block_type == crate::format::rar5::BLOCK_TYPE_ENCRYPT_HEADER
    )
}

/// Discover the volume set, open the primary stream and verify the
/// signature (setting the container family and SFX offset).
fn open_common(cx: &mut dyn Engine) -> RarResult<()> {
    let paths = discover_volumes(cx.path());
    cx.set_volume_paths(paths);
    let primary = cx.volume_paths()[0].clone();
    cx.set_stream(Box::new(File::open(&primary)?));
    verify_signature(cx)
}

fn verify_signature(cx: &mut dyn Engine) -> RarResult<()> {
    // The signature must appear at the start for plain archives and
    // after the embedded stub for SFX archives (scan up to 8 MiB,
    // like the reference readers).
    let buf = {
        let stream = cx.stream_mut()?;
        let file_size = stream.seek(SeekFrom::End(0))?;
        stream.seek(SeekFrom::Start(0))?;
        let scan = file_size.min(SFX_SCAN_LIMIT as u64) as usize;
        let mut buf = vec![0u8; scan];
        let n = stream.read(&mut buf)?;
        buf.truncate(n);
        buf
    };
    let (family, sfx_offset) = crate::detect::find_archive_start(&buf, SFX_SCAN_LIMIT)
        .ok_or_else(|| RarError::format("not a RAR archive (signature not found)"))?;
    cx.set_sfx_offset(sfx_offset as u64);
    cx.set_family(family);
    let sig_len = match family {
        ArchiveFamily::Rar50Plus => RAR5_SIGNATURE.len() as u64,
        ArchiveFamily::Rar15To40 => crate::detect::RAR4_SIGNATURE.len() as u64,
        ArchiveFamily::Rar13 => crate::detect::RAR13_SIGNATURE.len() as u64,
    };
    let start = cx.sfx_offset() + sig_len;
    cx.stream_mut()?.seek(SeekFrom::Start(start))?;
    Ok(())
}
