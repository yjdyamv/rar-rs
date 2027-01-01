//! Opening and signature verification, dispatched per family.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

use crate::detect::ArchiveFamily;
use crate::detect::RAR5_SIGNATURE;
use crate::engine::ReadEngine;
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
pub(crate) fn open_read(cx: &mut dyn ReadEngine) -> RarResult<()> {
    open_catalog(cx, CatalogDepth::Full)
}

fn open_catalog(cx: &mut dyn ReadEngine, depth: CatalogDepth) -> RarResult<()> {
    open_common(cx)?;
    match (cx.family(), depth) {
        (ArchiveFamily::Rar13To14, _) => {
            crate::format::rar13::read::open_read_rar13(cx)?;
            cx.read_ctx_mut().catalog_complete = true;
        }
        (ArchiveFamily::Rar15To40, _) => {
            crate::format::rar4::read::open_read_rar4(cx)?;
            cx.read_ctx_mut().catalog_complete = true;
        }
        (ArchiveFamily::Rar5Plus, CatalogDepth::Full) => {
            crate::format::rar5::read::open::open_read_rar5(cx)?;
        }
        (ArchiveFamily::Rar5Plus, CatalogDepth::Quick) => {
            crate::format::rar5::read::open::open_read_quick_rar5(cx)?;
        }
    }
    cx.reset_catalog_token()?;
    Ok(())
}

/// Open a damaged archive for reading, tolerating corrupt block headers: the
/// RAR5 and RAR4 scanners resync past them and the catalog keeps the members
/// that still parse. RAR 1.3/1.4 has no tolerant header walk, but its salvage
/// scan publishes split fragments at a missing-volume boundary so listings of
/// a set with a hole still show the members its volumes carry.
pub(crate) fn open_read_salvage(cx: &mut dyn ReadEngine) -> RarResult<()> {
    open_common(cx)?;
    match cx.family() {
        ArchiveFamily::Rar5Plus => crate::format::rar5::read::open::rebuild_catalog_salvage(cx)?,
        ArchiveFamily::Rar15To40 => crate::format::rar4::read::open_read_rar4_salvage(cx)?,
        ArchiveFamily::Rar13To14 => crate::format::rar13::read::open_read_rar13_salvage(cx)?,
    }
    // A salvage scan recovered what it could, not the whole archive.
    cx.read_ctx_mut().catalog_complete = false;
    cx.reset_catalog_token()?;
    Ok(())
}

/// Open without a full block scan where the family supports a quick
/// catalog; families without one fall back to their full scan.
pub(crate) fn open_read_quick(cx: &mut dyn ReadEngine) -> RarResult<()> {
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
pub(crate) fn open_read_complete(cx: &mut dyn ReadEngine) -> RarResult<()> {
    open_read_quick(cx)?;
    if cx.family() == ArchiveFamily::Rar5Plus {
        crate::format::rar5::read::open::ensure_complete_catalog(cx)?;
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
pub(crate) fn probe_header_encryption(cx: &dyn ReadEngine) -> bool {
    if cx.header_encryption() {
        return true;
    }
    if cx.family().is_rar13() {
        return false;
    }
    if cx.family().is_rar15_to40() {
        return cx.read_ctx().legacy.header_encrypted;
    }
    cx.read_ctx().header_encrypted
}

/// Discover the volume set, open the primary stream and verify the
/// signature (setting the container family and SFX offset).
fn open_common(cx: &mut dyn ReadEngine) -> RarResult<()> {
    cx.read_ctx_mut().ignored_volumes.clear();
    let paths = discover_volumes(cx.path());
    cx.set_volume_paths(paths);
    let primary = cx.volume_paths()[0].clone();
    cx.set_stream(Box::new(File::open(&primary)?));
    verify_signature(cx)?;
    // A name alone cannot redirect an explicit .r00 or .part2.rar to an
    // unrelated standalone archive. Probe only when opening a later path;
    // leave damaged and encrypted headers to the normal scanner.
    if let Some(requested) = requested_suffix(cx) {
        let start = cx.stream_mut()?.stream_position()?;
        if standalone_main(cx).unwrap_or(false) {
            cx.set_stream(Box::new(File::open(&requested)?));
            cx.set_volume_paths(vec![requested]);
            return verify_signature(cx);
        }
        cx.stream_mut()?.seek(SeekFrom::Start(start))?;
    }
    Ok(())
}

fn requested_suffix(cx: &dyn ReadEngine) -> Option<PathBuf> {
    let name = cx.path().file_name()?;
    cx.volume_paths()
        .iter()
        .skip(1)
        .find(|p| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(name)))
        .cloned()
}

fn standalone_main(cx: &mut dyn ReadEngine) -> RarResult<bool> {
    use crate::format::{rar4, rar5, rar13};
    match cx.family() {
        ArchiveFamily::Rar13To14 => {
            let mut fields = [0; 3];
            cx.stream_mut()?.read_exact(&mut fields)?;
            let size = u16::from_le_bytes([fields[0], fields[1]]);
            Ok(usize::from(size) >= rar13::MAIN_HEAD_SIZE && fields[2] & rar13::MHD_VOLUME == 0)
        }
        ArchiveFamily::Rar15To40 => {
            let block =
                rar4::read_block(cx.stream_mut()?, false, None, rar4::EnvelopePolicy::SCAN)?;
            Ok(block.is_some_and(|b| {
                b.head_type == rar4::MAIN_HEAD && !b.damaged && b.flags & rar4::MHD_VOLUME == 0
            }))
        }
        ArchiveFamily::Rar5Plus => {
            let Some(block) = rar5::headers::read_block(cx.stream_mut()?, None)? else {
                return Ok(false);
            };
            if block.block_type != rar5::BLOCK_TYPE_ARCHIVE_HEADER {
                return Ok(false);
            }
            let main = rar5::headers::ArchiveHeader::from_raw(&block.raw)?;
            Ok(main.flags & rar5::ARCHIVE_FLAG_VOLUME == 0 && main.volume_number.is_none())
        }
    }
}

/// A standalone main header ends discovery, including when it was encrypted
/// and only the catalog walk could read it.
pub(crate) fn keep_standalone_path(cx: &mut dyn ReadEngine) -> RarResult<()> {
    keep_volume_prefix(cx, 1)
}

/// Stop at the format's final volume. Never redirect an explicit suffix
/// outside that prefix to a different archive for editing or cleanup.
pub(crate) fn keep_volume_prefix(cx: &mut dyn ReadEngine, count: usize) -> RarResult<()> {
    if cx.volume_paths().len() > count {
        if requested_suffix(cx).is_some_and(|p| cx.volume_paths()[count..].contains(&p)) {
            return Err(RarError::format(
                "requested volume is not part of the archive",
            ));
        }
        let mut paths = cx.volume_paths().to_vec();
        cx.read_ctx_mut().ignored_volumes = paths.split_off(count);
        cx.set_volume_paths(paths);
    }
    Ok(())
}

fn verify_signature(cx: &mut dyn ReadEngine) -> RarResult<()> {
    // The signature must appear at the start for plain archives and
    // after the embedded stub for SFX archives. Scan the stream in bounded
    // chunks so large SFX stubs do not need a fixed head buffer.
    let start = {
        let stream = cx.stream_mut()?;
        crate::detect::find_archive_start_reader(stream)?
    }
    .ok_or_else(|| RarError::format("not a RAR archive (signature not found)"))?;
    cx.set_sfx_offset(start.offset as u64);
    cx.set_family(start.family);
    let sig_len = match start.family {
        ArchiveFamily::Rar5Plus => RAR5_SIGNATURE.len() as u64,
        ArchiveFamily::Rar15To40 => crate::detect::RAR4_SIGNATURE.len() as u64,
        ArchiveFamily::Rar13To14 => crate::detect::RAR13_SIGNATURE.len() as u64,
    };
    let start = cx.sfx_offset() + sig_len;
    cx.stream_mut()?.seek(SeekFrom::Start(start))?;
    Ok(())
}
