//! RAR 1.3/1.4 read path: volume scanning and split-member merge.
//!
//! The container read logic follows the `rars` project (Apache-2.0)
//! `rar13.rs`; see NOTICE and THIRD_PARTY_LICENSES.md.

use std::fs::File;
use std::io::{Seek, SeekFrom};

use super::{
    LHD_SPLIT_AFTER, LHD_SPLIT_BEFORE, MHD_SOLID, MHD_VOLUME, archive_comment, parse_volume,
};
use crate::engine::ReadEngine;
use crate::error::{RarError, RarResult};
use crate::format::dispatch::read::{MAX_CATALOG_ENTRIES, check_entry_cap};
use crate::format::dispatch::split_member::{SplitMerge, SplitMergeError};

/// Map the shared merge error to the RAR 1.3/1.4 texts.
fn map_rar13_split_error(error: SplitMergeError) -> RarError {
    match error {
        SplitMergeError::MissingFinal { pending } => RarError::missing_volume(
            pending.clone(),
            format!("RAR 1.3: split member {pending} is missing its final volume"),
        ),
        SplitMergeError::ContinuationWithoutStart { .. } => {
            RarError::format("RAR 1.3: split continuation without a start")
        }
        SplitMergeError::Overlapping { .. } | SplitMergeError::Interrupted { .. } => {
            RarError::format("RAR 1.3: split member is interrupted by a regular entry")
        }
        SplitMergeError::PackedSizeOverflow { .. } => {
            RarError::format("RAR 1.3: split packed size overflow")
        }
        SplitMergeError::ChunkCountExceeded { max, .. } => RarError::format(format!(
            "RAR 1.3: split member exceeds the {max}-chunk ceiling"
        )),
    }
}

/// Archive comment from the first volume's main-header extension.
pub(crate) fn rar13_archive_comment(cx: &dyn ReadEngine) -> RarResult<Option<Vec<u8>>> {
    let legacy = &cx.read_ctx().legacy;
    archive_comment(legacy.rar13_flags, &legacy.rar13_extra)
}

/// Scan every volume of a RAR 1.3/1.4 set into the entry catalog,
/// merging split members across volumes (old-style `.rar`/`.r00`/`.r01`
/// naming, discovered by `discover_volumes`).
pub(crate) fn open_read_rar13(cx: &mut dyn ReadEngine) -> RarResult<()> {
    open_read_rar13_with(cx, false)
}

/// [`open_read_rar13`] for a salvage scan: a volume suffix that starts or
/// ends inside a split member keeps the present fragments as an entry
/// marked with its missing edge, so listings of a set with a missing part
/// can show the members that volume carries.
pub(crate) fn open_read_rar13_salvage(cx: &mut dyn ReadEngine) -> RarResult<()> {
    open_read_rar13_with(cx, true)
}

fn open_read_rar13_with(cx: &mut dyn ReadEngine, salvage: bool) -> RarResult<()> {
    cx.clear_catalog();
    cx.read_ctx_mut().streams.clear();
    cx.read_ctx_mut().confirmed_volumes = 0;

    let mut merge = SplitMerge::default();
    for (vol_idx, path) in cx.volume_paths().to_vec().iter().enumerate() {
        if vol_idx > 0 && merge.pending_mut().is_none() {
            crate::format::dispatch::read::open::keep_volume_prefix(cx, vol_idx)?;
            break;
        }
        // Discovery is name-based. A standalone archive does not own a
        // neighboring `.r00`, even when that file is also a RAR archive.
        if vol_idx != 0 && !cx.read_ctx().volume_set {
            break;
        }
        cx.check_cancel()?;
        let mut stream = File::open(path)?;
        let file_len = stream.seek(SeekFrom::End(0))?;
        // Only the first volume may carry the SFX stub.
        let offset = if vol_idx == 0 { cx.sfx_offset() } else { 0 };
        let volume = parse_volume(&mut stream, offset, file_len)?;
        if vol_idx != 0 && volume.flags & MHD_VOLUME == 0 {
            break;
        }
        if volume.flags & MHD_VOLUME != 0
            && cx.read_ctx().confirmed_volumes == vol_idx
            && (vol_idx == 0 || merge.pending_mut().is_some())
        {
            cx.read_ctx_mut().confirmed_volumes += 1;
        }
        if vol_idx == 0 {
            cx.set_archive_solid(volume.flags & MHD_SOLID != 0);
            cx.read_ctx_mut().volume_set = volume.flags & MHD_VOLUME != 0;
            let legacy = &mut cx.read_ctx_mut().legacy;
            legacy.rar13_flags = volume.flags;
            legacy.rar13_extra = volume.extra.clone();
        }

        // A split needs a header on the very next volume. An empty final
        // fragment still has a header, unlike a main-header-only volume.
        if volume.entries.is_empty() && merge.pending_mut().is_some() {
            return Err(RarError::format(
                "RAR 1.3: split member is interrupted by an empty volume",
            ));
        }
        for (entry_idx, mut entry) in volume.entries.into_iter().enumerate() {
            for chunk in &mut entry.chunks {
                chunk.volume_index = vol_idx;
            }
            let split_before = entry.header.flags & u64::from(LHD_SPLIT_BEFORE) != 0;
            let split_after = entry.header.flags & u64::from(LHD_SPLIT_AFTER) != 0;
            if split_before {
                if entry_idx != 0 {
                    return Err(RarError::format(
                        "RAR 1.3: split continuation is not first in its volume",
                    ));
                }
                if let Some(pending) = merge.pending_mut()
                    && pending.header.name != entry.header.name
                {
                    return Err(RarError::format(format!(
                        "RAR 1.3: split continuation name mismatch: expected {}, found {}",
                        pending.header.name, entry.header.name
                    )));
                }
            }
            // Only the first header of the scanned suffix can legitimately
            // lack its start. Internal breaks are errors even in salvage.
            let merged = if salvage && vol_idx == 0 && entry_idx == 0 {
                merge.push_salvage(entry, split_before, split_after)
            } else {
                merge.push(entry, split_before, split_after)
            }
            .map_err(map_rar13_split_error)?;
            if let Some(done) = merged {
                // A lost SPLIT_AFTER flag must not make a partial STORE
                // member look complete. Detect this on the current volume,
                // without opening or merging a guessed next volume.
                if !split_before
                    && !split_after
                    && cx.read_ctx().volume_set
                    && done.header.comp_method == super::METHOD_STORE
                    && done.header.packed_size < done.header.unpacked_size
                {
                    return Err(RarError::format(
                        "RAR 1.3: short stored member without a continuation flag",
                    ));
                }
                check_entry_cap(cx.entries().len() + 1, MAX_CATALOG_ENTRIES)?;
                cx.push_entry(done);
            }
        }
    }
    if salvage {
        if let Some(pending) = merge.take_pending() {
            check_entry_cap(cx.entries().len() + 1, MAX_CATALOG_ENTRIES)?;
            cx.push_entry(pending);
        }
        Ok(())
    } else {
        merge.finish().map_err(map_rar13_split_error)
    }
}
