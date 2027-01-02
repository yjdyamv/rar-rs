//! Edit engine: the append prelude and the combined RAR4 edit transaction.
//!
//! [`append_prelude`] gates/positions an append (locked archives are refused;
//! solid and multi-volume archives defer to [`super::repack`]);
//! [`edit_plan`] stages one rewrite that composes deletes, renames, the
//! archive comment, recovery-record rebuilds and per-member comments, then
//! replaces the archive atomically. Blocks are streamed through bounded
//! buffers; only a rebuilt recovery record's protected prefix is retained
//! (its parity covers the whole prefix by construction). Multi-volume sets
//! are rewritten volume by volume for renames and comment changes; a delete
//! re-encodes the whole set through [`super::repack`] (a volume cannot shrink
//! without shifting every later member and the `.rev` parity grid).

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use super::headers::{file_header_name, rebuild_rar4_header, rename_file_header};
use super::layout::{
    archive_is_locked, copy_range, emit_block, first_layout, first_volume, header_password,
    locate_signature, main_flags, patch_main_header,
};
use super::repack::{
    RepackPlan, VolumeRepackPlan, repack_multivolume_archive, repack_solid_archive,
};
use super::volumes::{VolumeEdit, VolumeStage};
use super::{RECOVERY_HEAD_SIZE, RecoveryChange, ResolvedEdit};
use crate::archive::RarArchive;
use crate::archive::edit::{EditMode, EditSummary};
use crate::error::{RarError, RarResult};
use crate::format::rar4::comment::{
    build_comment_block, comment_block_is_member, comment_block_name_is_cmt, encode_comment_text,
    parse_legacy_comment,
};
use crate::format::rar4::{
    COMM_HEAD, ENDARC_HEAD, EnvelopePolicy, FILE_HEAD, MAIN_HEAD, MHD_LOCK, MHD_NEWNUMBERING,
    MHD_PASSWORD, MHD_RECOVERY, MHD_SOLID, MHD_VOLUME, NEWSUB_HEAD, read_block,
};
use crate::fs::atomic::{StagedFile, read_write_create};
use crate::recovery::legacy_rr::{build_legacy_recovery_block, recovery_sector_count};

/// Header-level edits across a multi-volume RAR4 set: rename and archive
/// comment. Each volume is rewritten as its own block stream (official `rar`
/// does not rebalance volumes, so a volume may grow past `-v`). Deletes do
/// not take this path: they repack the whole set through
/// [`repack_multivolume_archive`]. Every
/// FILE_HEAD carrying a renamed member's name is rebuilt — a split member
/// repeats its name in each volume's chunk header — and a comment change
/// inserts/removes the `CMT` block right after the first volume's main
/// header (WinRAR's placement), regardless of which part was opened. The
/// whole set is committed through the shared multi-file transaction, so a
/// failure restores the previous volumes.
pub(crate) fn apply_multivolume_edits(
    archive: &mut RarArchive,
    rename_map: &HashMap<usize, String>,
    comment: Option<&[u8]>,
) -> RarResult<EditSummary> {
    rewrite_volume_headers(archive, rename_map, comment, false)
}

pub(crate) fn lock_volume_set(archive: &mut RarArchive) -> RarResult<()> {
    if !archive_is_locked(archive)? {
        rewrite_volume_headers(archive, &HashMap::new(), None, true)?;
    }
    Ok(())
}

fn rewrite_volume_headers(
    archive: &mut RarArchive,
    rename_map: &HashMap<usize, String>,
    comment: Option<&[u8]>,
    lock: bool,
) -> RarResult<EditSummary> {
    let replace_comment = comment.is_some();
    let mut by_name: HashMap<String, String> = HashMap::new();
    for (idx, new_name) in rename_map {
        let entry = archive.entries.get(*idx).ok_or(RarError::StaleEntryId)?;
        by_name.insert(
            entry.name().trim_end_matches('/').to_string(),
            new_name.clone(),
        );
    }
    let password = header_password(archive);
    let first_path = first_volume(archive);
    let mut matched: HashSet<String> = HashSet::new();
    let staging = VolumeStage::new(first_path)?;
    let mut staged_volumes = Vec::with_capacity(archive.volume_paths.len());
    for volume in &archive.volume_paths {
        let is_first = volume == first_path;
        let tmp = staging.volume_path(volume)?;
        let mut out = read_write_create(&tmp)?;
        if lock && !is_first {
            // Only part one is locked. Keep the exact bytes (even encrypted
            // headers) of every later part when regenerating parity.
            let mut src = File::open(volume)?;
            let len = src.metadata()?.len();
            copy_range(&mut src, &mut out, 0, len)?;
            staged_volumes.push(tmp);
            continue;
        }
        {
            let mut src = File::open(volume).map_err(RarError::Io)?;
            // The first volume may carry an SFX stub; every later volume
            // starts at its own signature. `archive.sfx_offset` belongs to
            // the opened file, so it is only trusted for the opened first
            // volume.
            let sig = if is_first && volume == &archive.path {
                archive.sfx_offset as usize
            } else {
                locate_signature(&mut src)?
            };
            let file_len = src.metadata().map_err(RarError::Io)?.len();
            // Signature (and any SFX stub) through the end of the signature.
            copy_range(&mut src, &mut out, 0, sig as u64 + 7)?;
            src.seek(SeekFrom::Start(sig as u64 + 7))
                .map_err(RarError::Io)?;
            let mut pos = sig as u64 + 7;
            let mut hp: Option<&[u8]> = None;
            // The same latch in the `&str` form `emit_block` re-encrypts
            // with. Both stay `None` on a plain set even when a password
            // was supplied for the edit: only `MHD_PASSWORD` turns headers
            // into ciphertext.
            let mut hp_password: Option<&str> = None;
            // Parity strength of this volume's NEWSUB recovery record, when it
            // carries one: the copied record stops matching the moment a
            // member header changes, so it is dropped here and rebuilt over
            // the rewritten volume (in front of the end block).
            let mut rr_sectors: Option<u32> = None;
            while pos < file_len {
                let view = read_block(&mut src, hp.is_some(), hp, EnvelopePolicy::EDIT)?
                    .ok_or_else(|| RarError::format("RAR4: truncated block stream"))?;
                if view.head_type == MAIN_HEAD {
                    let flags = main_flags(&view.header)?;
                    if flags & MHD_PASSWORD != 0 {
                        hp_password = password;
                        hp = password.map(str::as_bytes);
                    }
                    if lock {
                        out.write_all(&patch_main_header(&view.header, MHD_LOCK, 0)?)?;
                    } else {
                        out.write_all(view.raw_header())?;
                    }
                    // A comment change inserts its CMT block right after the
                    // first volume's main header (WinRAR's placement).
                    if is_first
                        && let Some(text) = comment
                        && !text.is_empty()
                    {
                        let (payload, unicode) = encode_comment_text(text);
                        let (block, data) = build_comment_block(&payload, unicode, hp_password)?;
                        let mut emitted = Vec::new();
                        emit_block(&mut emitted, &block, &data, hp_password)?;
                        out.write_all(&emitted).map_err(RarError::Io)?;
                    }
                } else if view.head_type == FILE_HEAD {
                    let name = file_header_name(&view.header)?;
                    let key = name.trim_end_matches('/');
                    if let Some(new_name) = by_name.get(key) {
                        let new_header = rename_file_header(&view.header, new_name)?;
                        let mut emitted = Vec::new();
                        emit_block(&mut emitted, &new_header, &[], hp_password)?;
                        out.write_all(&emitted).map_err(RarError::Io)?;
                        copy_range(&mut src, &mut out, view.data_offset(), view.add_size)?;
                        matched.insert(key.to_string());
                    } else {
                        out.write_all(view.raw_header()).map_err(RarError::Io)?;
                        copy_range(&mut src, &mut out, view.data_offset(), view.add_size)?;
                    }
                } else if replace_comment
                    && view.head_type == NEWSUB_HEAD
                    && view.header.len() >= 32
                    && comment_block_name_is_cmt(&view.header)
                {
                    // Dropped: the replacement was emitted after the main
                    // header.
                } else if view.head_type == ENDARC_HEAD {
                    // The rebuilt recovery record sits in front of the end
                    // block, between it and the last member.
                    if let Some(rec_sectors) = rr_sectors {
                        append_volume_recovery_record(&tmp, &mut out, rec_sectors, hp_password)?;
                    }
                    // The ENDARC data CRC protects the entire volume before
                    // this block, including the SFX stub and any new RR.
                    if view.header[3] & 2 != 0 {
                        let mut header = view.header.clone();
                        let len = out.stream_position()?;
                        let crc =
                            crate::format::dispatch::legacy_checksum::volume_crc32(&tmp, len)?;
                        header
                            .get_mut(7..11)
                            .ok_or_else(|| RarError::format("RAR4: short ENDARC data CRC"))?
                            .copy_from_slice(&crc.to_le_bytes());
                        let check = super::header_crc16(&header[2..]);
                        header[..2].copy_from_slice(&check.to_le_bytes());
                        let mut emitted = Vec::new();
                        emit_block(&mut emitted, &header, &[], hp_password)?;
                        out.write_all(&emitted)?;
                    } else {
                        out.write_all(view.raw_header())?;
                    }
                    copy_range(&mut src, &mut out, view.data_offset(), view.add_size)?;
                    // WinRAR pads a non-final volume out to `volume_size`; the
                    // zero tail is not a block stream, so everything after the
                    // end block is copied verbatim and the scan stops here.
                    let trailing = file_len.saturating_sub(view.end());
                    if trailing > 0 {
                        copy_range(&mut src, &mut out, view.end(), trailing)?;
                    }
                    break;
                } else if view.head_type == NEWSUB_HEAD && is_rr_record(&view.header) {
                    // Dropped: rebuilt in front of the end block instead, over
                    // the rewritten volume.
                    rr_sectors = rr_record_sectors(&view.header);
                } else {
                    out.write_all(view.raw_header()).map_err(RarError::Io)?;
                    copy_range(&mut src, &mut out, view.data_offset(), view.add_size)?;
                }
                pos = view.end();
                src.seek(SeekFrom::Start(pos)).map_err(RarError::Io)?;
            }
        }
        out.sync_all()?;
        staged_volumes.push(tmp);
    }
    staging.commit(archive, staged_volumes, VolumeEdit::Headers)?;
    Ok(EditSummary {
        deleted: 0,
        renamed: matched.len(),
    })
}

// ── Edit engine ────────────────────────────────────────────────────────────

/// Result of preparing an existing RAR4 archive for append.
pub(crate) struct AppendPrelude {
    /// The archive is solid: appending defers to a whole-archive repack at
    /// close (nothing is staged or truncated here).
    pub solid: bool,
    /// Absolute byte offset where the append starts (the first byte of the
    /// trailing NEWSUB `RR` record, or of the end-of-archive block); `None`
    /// for a solid archive (the repack rebuilds the whole file).
    pub truncate_pos: Option<u64>,
    /// Parity-sector count of the archive's NEWSUB record, if any (the
    /// record is dropped by the truncation and rebuilt at close with the
    /// same strength).
    pub rr_sectors: Option<u32>,
    /// The archive is `-hp` header-encrypted: the appended blocks must be
    /// header-encrypted with the archive password too.
    pub header_encrypted: bool,
    /// A multi-volume set: append defers to a whole-set repack at close
    /// (members cannot be appended to one volume without rebalancing the
    /// set). Takes precedence over `solid`.
    pub whole_set: bool,
}

/// Prepare an existing RAR4 archive for appending members. Locked archives
/// are refused. Multi-volume sets defer to a whole-set repack at close (a
/// volume cannot grow without shifting every later member and the parity
/// grid), solid archives defer to a whole-archive repack, and non-solid
/// single-volume archives truncate at the trailing NEWSUB recovery record /
/// end-of-archive block.
/// `-hp` archives are appended to under the same header encryption (the
/// password is required and reported by the prelude).
pub(crate) fn append_prelude(archive: &RarArchive) -> RarResult<AppendPrelude> {
    let layout = first_layout(archive)?;
    if layout.main_flags & MHD_LOCK != 0 {
        return Err(RarError::ArchiveLocked);
    }
    let header_encrypted = layout.header_encrypted;
    let rr_sectors = layout.protect.as_ref().map(|protect| protect.rec_sectors);
    if archive.volume_paths.len() > 1
        || layout.main_flags & MHD_VOLUME != 0
        || !archive.write_ctx().output.volume_sizes.is_empty()
    {
        // A volume set — or a requested `-v` reshape — repacks the whole set
        // at close. With a requested size the surviving members (and a
        // single-file source) become volumes of that size; otherwise the set
        // keeps its shape (volume size, numbering, solid flag, recovery
        // records).
        return Ok(AppendPrelude {
            whole_set: true,
            solid: false,
            truncate_pos: None,
            rr_sectors,
            header_encrypted,
        });
    }
    let solid = layout.main_flags & MHD_SOLID != 0;
    if solid {
        // A solid archive is repacked whole at close, so either record shape
        // (NEWSUB `Protect+` or RAR 2.5 PROTECT_HEAD) is dropped and rebuilt
        // at the carried strength.
        return Ok(AppendPrelude {
            whole_set: false,
            solid: true,
            truncate_pos: None,
            rr_sectors,
            header_encrypted,
        });
    }
    // A trailing record sits between the last member and the end-of-archive
    // block (NEWSUB) or after ENDARC (RAR 2.5 PROTECT_HEAD); truncating at
    // its start drops it, and it is rebuilt at close from the carried
    // parity-sector strength in either shape.
    let (truncate_pos, rr_sectors) = match &layout.protect {
        Some(protect) if protect.block_offset < layout.endarc_offset => {
            (Some(protect.block_offset as u64), Some(protect.rec_sectors))
        }
        Some(protect) => (Some(layout.endarc_offset as u64), Some(protect.rec_sectors)),
        None => (Some(layout.endarc_offset as u64), None),
    };
    Ok(AppendPrelude {
        whole_set: false,
        solid: false,
        truncate_pos,
        rr_sectors,
        header_encrypted,
    })
}

/// Erase an RAR4 archive: every data volume of the set plus any `.rev`
/// recovery volumes for the same base. The journaled commit parks each file
/// first, so a failure restores the whole set and the operation never leaves
/// orphan volumes behind or reports success after a partial removal.
fn erase_rar4_archive(
    archive: &mut RarArchive,
    deleted: usize,
    mode: EditMode,
) -> RarResult<EditSummary> {
    archive.erase_volumes(mode)?;
    if mode == EditMode::Apply {
        archive.entries.clear_entries_preserving_ids();
    }
    Ok(EditSummary {
        deleted,
        renamed: 0,
    })
}

/// Apply one combined RAR4 edit transaction: delete members, rename
/// members, set/remove the archive comment, and/or add or rebuild the
/// recovery record, then atomically replace the archive and re-scan it.
/// Deleting members of a solid archive requires a decode->re-encode
/// repack; non-solid single-volume archives drop the whole
/// FILE_HEAD + payload verbatim. Deleting every member erases the archive
/// file (every volume of a set), matching `rar d`. `comment` mirrors the
/// RAR5 engine's semantics: `None` keeps the existing comment untouched,
/// `Some(bytes)` installs it (empty bytes remove it).
/// Preflight shares plan and layout checks with apply, but stops before
/// staging, decoding members for a repack, or changing the catalog.
pub(crate) fn edit_plan(
    archive: &mut RarArchive,
    edit: ResolvedEdit,
    mode: EditMode,
) -> RarResult<EditSummary> {
    edit_ordered(archive, edit, mode, None)
}

impl RarArchive {
    /// A private output already owns the new header, comment and recovery
    /// policy. Only the source's surviving member ranges belong in its body.
    pub(in crate::archive) fn write_legacy_survivors(
        &mut self,
        output: &mut Self,
        edit: ResolvedEdit,
    ) -> RarResult<()> {
        let layout = first_layout(self)?;
        if layout.main_flags & MHD_LOCK != 0 {
            return Err(RarError::ArchiveLocked);
        }
        if layout.header_encrypted != output.header_encryption
            || edit.comment.is_some()
            || edit.recovery.is_some()
            || !edit.member_comments.is_empty()
        {
            return Err(RarError::invalid_option("incompatible legacy rewrite plan"));
        }
        let mut deleted = vec![false; self.entries.len()];
        for i in edit.deletes {
            *deleted.get_mut(i).ok_or(RarError::StaleEntryId)? = true;
        }
        let (rename_map, _) =
            crate::archive::edit::rename::build_rename_map(&self.entries, &edit.renames)?;
        if rename_map.keys().any(|i| deleted[*i]) {
            return Err(RarError::invalid_option("cannot rename a deleted member"));
        }
        if self.volume_paths.len() > 1
            || layout.main_flags & (MHD_VOLUME | MHD_SOLID) != 0
            || output.write_ctx().solid.mode
        {
            return RepackPlan {
                deleted,
                rename_map,
                comment: None,
                recovery: None,
                member_comments: Vec::new(),
                additions: Vec::new(),
            }
            .emit_survivors(self, output);
        }
        if layout.files.len() != deleted.len() {
            return Err(RarError::format(
                "RAR4: member layout does not match the scan",
            ));
        }
        crate::format::rar4::write::add::emit_pending_rar4_comment(output)?;
        let hp = header_password(self).filter(|_| layout.header_encrypted);
        let end = layout.protect.as_ref().map_or(layout.endarc_offset, |p| {
            p.block_offset.min(layout.endarc_offset)
        });
        let mut src = File::open(first_volume(self))?;
        for (index, (start, _)) in layout.files.iter().enumerate() {
            output.check_cancel()?;
            if deleted[index] {
                continue;
            }
            // Include the member's dependent subblocks up to the next file.
            let until = layout.files.get(index + 1).map_or(end, |f| f.0);
            if *start >= until || until > end {
                return Err(RarError::format("invalid legacy file range"));
            }
            let out = output.stream.as_mut().unwrap();
            let mut pos = *start as u64;
            src.seek(SeekFrom::Start(pos))?;
            if let Some(name) = rename_map.get(&index) {
                let view = read_block(
                    &mut src,
                    hp.is_some(),
                    hp.map(str::as_bytes),
                    EnvelopePolicy::EDIT,
                )?
                .ok_or_else(|| RarError::format("missing legacy member header"))?;
                let mut header = Vec::new();
                emit_block(
                    &mut header,
                    &rename_file_header(&view.header, name)?,
                    &[],
                    hp,
                )?;
                out.write_all(&header)?;
                pos = view.data_offset();
                src.seek(SeekFrom::Start(pos))?;
            }
            let len = (until as u64)
                .checked_sub(pos)
                .ok_or_else(|| RarError::format("invalid legacy member range"))?;
            crate::fs::atomic::copy_prefix(&mut src, out, len)?;
        }
        Ok(())
    }
}

pub(crate) fn restore_order(archive: &mut RarArchive, order: &[usize]) -> RarResult<()> {
    edit_ordered(
        archive,
        ResolvedEdit::default(),
        EditMode::Apply,
        Some(order),
    )
    .map(drop)
}

fn edit_ordered(
    archive: &mut RarArchive,
    edit: ResolvedEdit,
    mode: EditMode,
    order: Option<&[usize]>,
) -> RarResult<EditSummary> {
    let ResolvedEdit {
        deletes,
        renames,
        member_comments,
        comment,
        recovery,
    } = edit;
    if matches!(recovery, Some(RecoveryChange::Sectors(0))) {
        return Err(RarError::invalid_option(
            "recovery sector count must be greater than zero",
        ));
    }
    let layout = first_layout(archive)?;
    if layout.main_flags & MHD_LOCK != 0 {
        return Err(RarError::ArchiveLocked);
    }
    // A pre-3.0 container keeps the archive comment inside its main header,
    // and older readers know no other place for it: the comment can only be
    // set while the archive is written, never edited in place.
    //
    // Stored members declare `unp_ver 20` in every RAR4 archive (`-m0`), so
    // only the compressed ones separate the generations: a `-ma4 -m0` set is
    // perfectly editable while a RAR 2.x archive is not.
    if comment.is_some() {
        let compressed_pre_3_0 = layout
            .files
            .iter()
            .any(|(_, header)| header.len() > 25 && header[25] != 0x30 && header[24] < 29);
        if compressed_pre_3_0 || parse_legacy_comment(&layout.main_header).is_some() {
            return Err(RarError::unsupported(
                "a RAR 1.5/2.x archive keeps its comment inside the main header; set it when creating the archive",
            ));
        }
    }
    // Delete mask: duplicates are harmless; indexes past the catalog are
    // stale. Deleting members of a solid archive needs the whole-archive
    // repack of stage C (decode -> re-encode), matching WinRAR 7.21+.
    let mut deleted = vec![false; archive.entries.len()];
    let mut deleted_count = 0usize;
    for idx in deletes {
        if idx >= deleted.len() {
            return Err(RarError::StaleEntryId);
        }
        if !deleted[idx] {
            deleted[idx] = true;
            deleted_count += 1;
        }
    }
    // Deleting every member erases the archive file (matching `rar d`);
    // comment and recovery-record changes would be silently dropped, so
    // they are refused too, exactly like the RAR5 engine. This applies to
    // solid archives as well (no repack needed when nothing survives) and
    // to multi-volume sets (every volume is removed).
    for &(idx, _) in &member_comments {
        if *deleted.get(idx).ok_or(RarError::StaleEntryId)? {
            return Err(RarError::invalid_option(
                "cannot change the comment of a member that the same edit deletes",
            ));
        }
    }
    if deleted_count > 0 && deleted_count == archive.entries.len() {
        if recovery.is_some() || comment.is_some() || !renames.is_empty() {
            return Err(RarError::invalid_option(
                "cannot combine comment, recovery-record or rename changes with deleting every member",
            ));
        }
        return erase_rar4_archive(archive, deleted_count, mode);
    }

    let (rename_map, renamed) =
        crate::archive::edit::rename::build_rename_map(&archive.entries, &renames)?;
    let multivolume = archive.volume_paths.len() > 1 || layout.main_flags & MHD_VOLUME != 0;
    let is_solid = layout.main_flags & MHD_SOLID != 0;
    if let Some(order) = order {
        if is_solid || multivolume {
            return Err(RarError::unsupported(
                "cannot reorder dependent RAR4 members by copying blocks",
            ));
        }
        let mut seen = vec![false; layout.files.len()];
        if order.len() != seen.len()
            || order
                .iter()
                .any(|&i| i >= seen.len() || std::mem::replace(&mut seen[i], true))
        {
            return Err(RarError::invalid_option("invalid legacy member order"));
        }
    }
    let repack = if multivolume {
        deleted_count > 0 || recovery.is_some() || !member_comments.is_empty()
    } else {
        deleted_count > 0 && is_solid
    };
    // Repacks also reject deleted descendants of renamed directories;
    // header-only rewrites skip those descendants and check explicit IDs.
    let rename_conflict = if repack {
        rename_map.keys().any(|idx| deleted[*idx])
    } else {
        renames.iter().any(|(idx, _)| deleted[*idx])
    };
    if rename_conflict {
        return Err(RarError::invalid_option(
            "cannot rename a member that the same edit deletes",
        ));
    }
    if !multivolume && !repack {
        if layout.files.len() != archive.entries.len() {
            return Err(RarError::format(
                "RAR4: member layout does not match the scan (unsupported archive shape)",
            ));
        }
        if layout.files.is_empty()
            && (deleted_count > 0
                || !rename_map.is_empty()
                || matches!(recovery, Some(RecoveryChange::Percent(_))))
        {
            return Err(RarError::format("RAR4: archive has no members to edit"));
        }
    }
    let summary = EditSummary {
        deleted: deleted_count,
        renamed,
    };
    if mode == EditMode::Validate {
        return Ok(summary);
    }

    if repack {
        let plan = RepackPlan {
            deleted,
            rename_map,
            comment,
            recovery,
            member_comments,
            additions: Vec::new(),
        };
        if multivolume {
            repack_multivolume_archive(
                archive,
                VolumeRepackPlan {
                    members: plan,
                    solid: is_solid,
                    old_numbering: layout.main_flags & MHD_NEWNUMBERING == 0,
                    volume_sizes: Vec::new(),
                },
            )?;
        } else {
            repack_solid_archive(archive, plan)?;
        }
        return Ok(summary);
    }
    let comment = comment.as_deref();
    if multivolume {
        let applied = apply_multivolume_edits(archive, &rename_map, comment)?;
        // Only full-set edits refresh the catalog; salvage comment updates
        // can have missing volumes and cannot re-scan after committing.
        crate::format::dispatch::read::open::open_read(archive)?;
        return Ok(applied);
    }

    // `-hp`: the password that decrypts the layout also re-encrypts every
    // block this rewrite rebuilds or inserts.
    let hp = if layout.header_encrypted {
        header_password(archive)
    } else {
        None
    };
    let hp_bytes = hp.map(str::as_bytes);

    // Decide the recovery-record action. Both record shapes are rebuilt as a
    // NEWSUB record over the rewritten prefix: one that sits before ENDARC is
    // skipped by the block walk and replaced wholesale, while a RAR 2.5
    // PROTECT_HEAD record placed *after* ENDARC is dropped byte-wise from the
    // tail so ENDARC and anything past the record survive.
    let (region_end, tail_from, keep_sectors, drop_tail_record) = match &layout.protect {
        Some(protect) if protect.block_offset >= layout.endarc_offset => (
            layout.endarc_offset,
            layout.endarc_offset,
            Some(protect.rec_sectors),
            Some((protect.block_offset, protect.data_end)),
        ),
        Some(protect) => (
            protect.block_offset,
            protect.data_end,
            Some(protect.rec_sectors),
            None,
        ),
        None => (layout.endarc_offset, layout.endarc_offset, None, None),
    };
    let record = match recovery {
        Some(RecoveryChange::Percent(0)) => None,
        Some(change) => Some(change),
        None => keep_sectors.map(RecoveryChange::Sectors),
    };
    let patched_main = if record.is_some() {
        patch_main_header(&layout.main_header, MHD_RECOVERY, 0)?
    } else if matches!(recovery, Some(RecoveryChange::Percent(0))) {
        patch_main_header(&layout.main_header, 0, MHD_RECOVERY)?
    } else {
        layout.main_header.clone()
    };
    let main_end = layout.main_offset + layout.main_header.len();
    let replace_comment = comment.is_some();

    // The rewrite streams the original archive into a sibling staging file
    // block by block: member payloads are copied through a bounded buffer,
    // never materialized.
    let (staged, mut out) = StagedFile::create(&archive.path)?;
    {
        let mut src = File::open(&archive.path).map_err(RarError::Io)?;
        // The SFX stub (when any) is copied verbatim.
        copy_range(&mut src, &mut out, 0, layout.main_offset as u64)?;
        out.write_all(&patched_main).map_err(RarError::Io)?;
        // A comment change lands its NEWSUB `CMT` block right after the main
        // header (WinRAR's placement). `Some(empty)` removes the comment.
        if let Some(text) = comment
            && !text.is_empty()
        {
            let (payload, unicode) = encode_comment_text(text);
            // Under `-hp` the payload is an encrypted member stream of its
            // own (its salt sits in the header tail), not plaintext.
            let (block, data) = build_comment_block(&payload, unicode, hp)?;
            let mut emitted = Vec::new();
            emit_block(&mut emitted, &block, &data, hp)?;
            out.write_all(&emitted).map_err(RarError::Io)?;
        }

        src.seek(SeekFrom::Start(main_end as u64))
            .map_err(RarError::Io)?;
        let mut pos = main_end as u64;
        let mut file_index = 0usize;
        // Whether the block right after the current member (its standalone
        // comment) belongs to a member whose comment is being replaced or
        // was deleted: that block is dropped.
        let mut drop_standalone_comment = false;
        while pos < region_end as u64 {
            if let Some(order) = order
                && layout.files.first().is_some_and(|f| f.0 as u64 == pos)
            {
                // A member owns its following subblocks (comments, streams).
                // Preserve the archive prelude and rebuild parity below.
                for &index in order {
                    let start = layout.files[index].0;
                    let end = layout.files.get(index + 1).map_or(region_end, |f| f.0);
                    if start >= end || end > region_end {
                        return Err(RarError::format("invalid legacy file range"));
                    }
                    copy_range(&mut src, &mut out, start as u64, (end - start) as u64)?;
                }
                pos = region_end as u64;
                break;
            }
            let view = read_block(&mut src, hp_bytes.is_some(), hp_bytes, EnvelopePolicy::EDIT)?
                .ok_or_else(|| RarError::format("RAR4: truncated block stream"))?;
            if view.head_type == FILE_HEAD {
                if deleted[file_index] {
                    // Drop the member's header and payload verbatim (and
                    // its standalone comment block, when one follows).
                    drop_standalone_comment = true;
                } else {
                    let new_name = rename_map.get(&file_index);
                    let comment_change = member_comments
                        .iter()
                        .find(|(i, _)| *i == file_index)
                        .map(|(_, c)| c.as_deref());
                    drop_standalone_comment = comment_change.is_some();
                    if new_name.is_some() || comment_change.is_some() {
                        // The rebuilt header (rename and/or legacy nested
                        // comment stripped) is re-encrypted with a fresh
                        // salt; the member's payload is copied as-is.
                        let rebuilt = rebuild_rar4_header(
                            &view.header,
                            new_name.map(|s| s.as_str()),
                            comment_change.is_some(),
                        )?;
                        let mut emitted = Vec::new();
                        emit_block(&mut emitted, &rebuilt, &[], hp)?;
                        out.write_all(&emitted).map_err(RarError::Io)?;
                        copy_range(&mut src, &mut out, view.data_offset(), view.add_size)?;
                        // RAR 3.x/4.x stores the replacement member comment
                        // as a `CMT` NEWSUB block right after the member data,
                        // flagged as a member comment (`attr` bit 31).
                        if let Some(Some(text)) = comment_change
                            && !text.is_empty()
                        {
                            let (payload, unicode) = encode_comment_text(text);
                            let (block, comment_data) =
                                crate::format::rar4::write::build_member_comment_block(
                                    &payload, unicode, hp,
                                )?;
                            // `HEAD_SIZE` covers the header only; the payload
                            // follows it on disk. Under `-hp` the header is the
                            // encrypted part.
                            let mut emitted = Vec::new();
                            emit_block(&mut emitted, &block, &comment_data, hp)?;
                            out.write_all(&emitted).map_err(RarError::Io)?;
                        }
                    } else {
                        // Untouched: copy the on-disk bytes (ciphertext
                        // included).
                        out.write_all(view.raw_header()).map_err(RarError::Io)?;
                        copy_range(&mut src, &mut out, view.data_offset(), view.add_size)?;
                    }
                }
                file_index += 1;
            } else if view.head_type == COMM_HEAD && drop_standalone_comment {
                // The member's old standalone comment: dropped (the
                // replacement, if any, was emitted after its data).
                drop_standalone_comment = false;
            } else if view.head_type == NEWSUB_HEAD
                && view.header.len() >= 32
                && comment_block_name_is_cmt(&view.header)
                && comment_block_is_member(&view.header)
                && drop_standalone_comment
            {
                // The member's previous comment block (the official RAR
                // 3.x/4.x layout): dropped, the replacement was emitted
                // after the member's data.
                drop_standalone_comment = false;
            } else if replace_comment
                && view.head_type == NEWSUB_HEAD
                && view.header.len() >= 32
                && comment_block_name_is_cmt(&view.header)
                && !comment_block_is_member(&view.header)
            {
                // A comment change replaces the existing CMT block (the new
                // one was already emitted after the main header).
            } else {
                out.write_all(view.raw_header()).map_err(RarError::Io)?;
                copy_range(&mut src, &mut out, view.data_offset(), view.add_size)?;
            }
            pos = view.end();
            src.seek(SeekFrom::Start(pos)).map_err(RarError::Io)?;
        }
        if pos != region_end as u64 {
            return Err(RarError::format(
                "RAR4: block walk ended before the expected region end",
            ));
        }

        // Append the recovery record when the plan wants one (a fresh record
        // at `percent`, or a rebuild keeping the original parity-sector
        // strength). The parity covers the whole new prefix, so it is read
        // back from the staged file instead of being held while writing.
        if let Some(record) = record {
            let out_len = out.stream_position().map_err(RarError::Io)? as usize;
            let prefix_len = out_len.checked_sub(layout.sfx_offset).ok_or_else(|| {
                RarError::format("RAR4: rewritten prefix is shorter than the archive start")
            })?;
            if prefix_len == 0 {
                return Err(RarError::format(
                    "RAR4: nothing to protect with a recovery record",
                ));
            }
            let mut prefix = vec![0u8; prefix_len];
            {
                let mut reader = File::open(staged.path()).map_err(RarError::Io)?;
                reader.seek(SeekFrom::Start(layout.sfx_offset as u64))?;
                reader.read_exact(&mut prefix).map_err(RarError::Io)?;
            }
            // An explicit parity-sector count is used verbatim; the percent
            // form is sized over the rebuilt prefix, and a record that is
            // merely carried over keeps its original strength.
            let rec_sectors = match record {
                RecoveryChange::Sectors(count) => count,
                RecoveryChange::Percent(percent) => recovery_sector_count(prefix.len(), percent),
            };
            let block = build_legacy_recovery_block(&prefix, rec_sectors)?;
            // `-hp`: only the 54-byte NEWSUB header is encrypted; the tag
            // table and parity sectors stay plaintext so the record remains
            // usable.
            let mut header_out = Vec::new();
            emit_block(&mut header_out, &block[..RECOVERY_HEAD_SIZE], &[], hp)?;
            out.write_all(&header_out).map_err(RarError::Io)?;
            out.write_all(&block[RECOVERY_HEAD_SIZE..])
                .map_err(RarError::Io)?;
        }

        // Keep the tail (old record's data end onward, or ENDARC + trailing
        // bytes) verbatim. A record that lives after ENDARC is cut out of
        // that tail so neither its header nor its parity survives.
        let file_len = src.metadata().map_err(RarError::Io)?.len();
        if tail_from as u64 > file_len {
            return Err(RarError::format(
                "RAR4: recovery tail lies past the archive end",
            ));
        }
        match drop_tail_record {
            None => copy_range(
                &mut src,
                &mut out,
                tail_from as u64,
                file_len - tail_from as u64,
            )?,
            Some((record_start, record_end)) => {
                let record_start = (record_start as u64).min(file_len);
                let record_end = (record_end as u64).min(file_len);
                if record_start > tail_from as u64 {
                    copy_range(
                        &mut src,
                        &mut out,
                        tail_from as u64,
                        record_start - tail_from as u64,
                    )?;
                }
                if record_end < file_len {
                    copy_range(&mut src, &mut out, record_end, file_len - record_end)?;
                }
            }
        }
        out.sync_all().map_err(RarError::Io)?;
    }
    // Release the staging handle before validating and installing: Windows
    // refuses to move a file another handle still has open.
    drop(out);
    // Validate the staged rewrite before installing it: reopening it runs
    // the same CRC-checked block scan the reader uses, so a structurally
    // broken output (misaligned blocks, a stale header CRC) can never
    // replace the original. A failed check leaves the original untouched.
    match hp {
        Some(password) => RarArchive::open_with_password(staged.path(), password),
        None => RarArchive::open(staged.path()),
    }?;
    archive
        .edit_commit
        .install(&archive.path, || staged.commit())?;
    // Re-scan the rewritten archive so the in-memory catalog matches the
    // file and every rebuilt header CRC is validated against the new bytes.
    crate::format::dispatch::read::open::open_read(archive)?;
    Ok(summary)
}

/// Whether a NEWSUB block is a `"RR"` / `"Protect+"` recovery record.
fn is_rr_record(header: &[u8]) -> bool {
    header.len() >= 42 && &header[32..34] == b"RR" && &header[34..42] == b"Protect+"
}

/// Parity-sector count stored in a NEWSUB recovery-record header.
fn rr_record_sectors(header: &[u8]) -> Option<u32> {
    header
        .get(42..46)
        .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
}

/// Append a NEWSUB recovery record over everything written to the staged
/// volume so far (translating the 54-byte header to ciphertext under `-hp`,
/// like `write_rar4_recovery_block`).
fn append_volume_recovery_record(
    staged: &Path,
    out: &mut File,
    rec_sectors: u32,
    hp_password: Option<&str>,
) -> RarResult<()> {
    let prefix_len = out.stream_position().map_err(RarError::Io)?;
    let len = usize::try_from(prefix_len)
        .map_err(|_| RarError::format("volume prefix does not fit in usize"))?;
    let mut prefix = vec![0u8; len];
    File::open(staged)
        .map_err(RarError::Io)?
        .read_exact(&mut prefix)
        .map_err(RarError::Io)?;
    let block = build_legacy_recovery_block(&prefix, rec_sectors)?;
    let mut emitted = Vec::new();
    emit_block(
        &mut emitted,
        &block[..RECOVERY_HEAD_SIZE],
        &block[RECOVERY_HEAD_SIZE..],
        hp_password,
    )?;
    out.write_all(&emitted).map_err(RarError::Io)
}
