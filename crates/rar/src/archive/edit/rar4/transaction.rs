//! Edit engine: the append prelude and the combined RAR4 edit transaction.
//!
//! [`append_prelude`] gates/positions an append (multi-volume and locked
//! archives are refused; solid archives defer to [`super::repack`]);
//! [`edit_rar4`] stages one rewrite that composes deletes, renames, the
//! archive comment, recovery-record rebuilds and per-member comments, then
//! replaces the archive atomically. Blocks are streamed through bounded
//! buffers; only a rebuilt recovery record's protected prefix is retained
//! (its parity covers the whole prefix by construction). Multi-volume sets
//! are rewritten volume by volume for renames and comment changes; a delete
//! re-encodes the whole set through [`super::repack`] (a volume cannot shrink
//! without shifting every later member and the `.rev` parity grid).

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use super::RECOVERY_HEAD_SIZE;
use super::headers::{file_header_name, rebuild_rar4_header, rename_file_header};
use super::layout::{
    archive_is_locked, copy_range, emit_block, first_volume, header_password, locate_signature,
    main_flags, patch_main_header, scan_layout_stream,
};
use super::repack::{repack_multivolume_archive, repack_solid_archive};
use crate::archive::RarArchive;
use crate::archive::edit::EditSummary;
use crate::error::{RarError, RarResult};
use crate::format::rar4::comment::{
    build_comment_block, comment_block_is_member, comment_block_name_is_cmt, encode_comment_text,
    parse_legacy_comment,
};
use crate::format::rar4::{
    COMM_HEAD, ENDARC_HEAD, EnvelopePolicy, FILE_HEAD, MAIN_HEAD, MHD_LOCK, MHD_NEWNUMBERING,
    MHD_PASSWORD, MHD_RECOVERY, MHD_SOLID, MHD_VOLUME, NEWSUB_HEAD, read_block,
};
use crate::fs::atomic::{commit_files, create_temp, install_durable};
use crate::fs::volume::{stale_volume_paths, volume_base_of};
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
    rescan: bool,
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
    let first_path = first_volume(archive).to_path_buf();
    let mut matched: HashSet<String> = HashSet::new();
    let mut install: Vec<(PathBuf, PathBuf)> = Vec::new();
    for volume in archive.volume_paths.clone() {
        let is_first = volume == first_path;
        let (tmp, mut out) = create_temp(&volume).map_err(RarError::Io)?;
        let staged = (|| -> RarResult<()> {
            let mut src = File::open(&volume).map_err(RarError::Io)?;
            // The first volume may carry an SFX stub; every later volume
            // starts at its own signature. `archive.sfx_offset` belongs to
            // the opened file, so it is only trusted for the opened first
            // volume.
            let sig = if is_first && volume == archive.path {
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
                    out.write_all(view.raw_header()).map_err(RarError::Io)?;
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
                    out.write_all(view.raw_header()).map_err(RarError::Io)?;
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
            out.sync_all().map_err(RarError::Io)?;
            Ok(())
        })();
        if let Err(error) = staged {
            let _ = fs::remove_file(&tmp);
            for (tmp, _) in &install {
                let _ = fs::remove_file(tmp);
            }
            return Err(error);
        }
        install.push((tmp, volume));
    }
    let parent = archive
        .path
        .parent()
        .unwrap_or(Path::new("."))
        .to_path_buf();
    let base = volume_base_of(&archive.path);
    // A legacy `.rev` is parity over the volume bytes, so a rebuilt header
    // (rename) invalidates it: collect the set's parity files before the
    // volumes are replaced and rebuild them from the new ones below. The data
    // volumes are kept out of the list, so only `.rev` files are collected.
    let existing_revs = stale_volume_paths(
        &parent,
        &base,
        true,
        &archive.volume_paths,
        &crate::recovery::volumes::rar4::rev_name_belongs_to_set,
    );
    if let Err(error) = archive
        .edit_commit
        .install(|| commit_files(&parent, &base, &install, &[]))
    {
        for (tmp, _) in &install {
            let _ = fs::remove_file(tmp);
        }
        return Err(error);
    }
    if !existing_revs.is_empty() {
        let volumes: Vec<PathBuf> = install
            .iter()
            .map(|(_, final_path)| final_path.clone())
            .collect();
        match crate::recovery::volumes::rar4::build_recovery_volumes_for_set(
            &volumes,
            existing_revs.len(),
        ) {
            Ok(written) => {
                // Parity files whose name shape or counts changed are retired
                // in the same step, so no stale sibling is left behind (the
                // data volumes are not candidates: only the parity set is
                // compared here).
                let retire: Vec<PathBuf> = existing_revs
                    .iter()
                    .filter(|path| {
                        !written
                            .iter()
                            .any(|new| new.file_name() == path.file_name())
                    })
                    .cloned()
                    .collect();
                if !retire.is_empty() {
                    commit_files(&parent, &base, &[], &retire)?;
                }
            }
            Err(error) => {
                // The volumes are already installed, so the old parity can
                // never match them again: drop it rather than leave a `.rev`
                // that a later `rc` would rebuild a wrong volume from.
                for path in &existing_revs {
                    let _ = fs::remove_file(path);
                }
                return Err(error);
            }
        }
    }
    // Re-scan the committed set so the in-memory catalog and every rebuilt
    // header CRC reflect the new bytes. A caller that only needs the bytes on
    // disk (a set with a missing part cannot be re-scanned) opts out.
    if rescan {
        crate::format::dispatch::read::open::open_read(archive)?;
    }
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
    let layout = {
        let mut src = File::open(&archive.path).map_err(RarError::Io)?;
        scan_layout_stream(
            &mut src,
            archive.sfx_offset as usize,
            header_password(archive),
        )?
    };
    if layout.main_flags & MHD_LOCK != 0 {
        return Err(RarError::ArchiveLocked);
    }
    let header_encrypted = layout.header_encrypted;
    let rr_sectors = layout.protect.as_ref().map(|protect| protect.rec_sectors);
    if archive.volume_paths.len() > 1
        || layout.main_flags & MHD_VOLUME != 0
        || archive.write_ctx().append_volume_size.is_some()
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
    validate_only: bool,
) -> RarResult<EditSummary> {
    let parent = archive
        .path
        .parent()
        .unwrap_or(Path::new("."))
        .to_path_buf();
    let base = volume_base_of(&archive.path);
    let mut retire = archive.volume_paths.clone();
    for stale in stale_volume_paths(
        &parent,
        &base,
        true,
        &retire,
        &crate::recovery::volumes::rar4::rev_name_belongs_to_set,
    ) {
        if !retire.contains(&stale) {
            retire.push(stale);
        }
    }
    retire.sort();
    retire.dedup();
    // A directory (or other non-file) at a victim path is a conflict:
    // `commit_files` would park and retire it, then strand the parked entry
    // because only files are dropped on success. The RAR5 erase path refuses
    // the same shape.
    if let Some(conflict) = retire.iter().find(|path| path.exists() && !path.is_file()) {
        return Err(RarError::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("{}: refusing to erase a non-file entry", conflict.display()),
        )));
    }
    if !validate_only {
        archive
            .edit_commit
            .install(|| commit_files(&parent, &base, &[], &retire))?;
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
pub(crate) fn edit_rar4(
    archive: &mut RarArchive,
    deletes: &[usize],
    renames: &[(usize, String)],
    comment: Option<&[u8]>,
    force_rr: Option<u8>,
    force_sectors: Option<u32>,
    member_comments: &[(usize, Option<Vec<u8>>)],
) -> RarResult<EditSummary> {
    edit_rar4_with_mode(
        archive,
        deletes,
        renames,
        comment,
        force_rr,
        force_sectors,
        member_comments,
        false,
    )
}

/// Preflight shares plan and layout checks with apply, but stops before
/// staging, decoding members for a repack, or changing the catalog.
#[allow(clippy::too_many_arguments)]
pub(crate) fn edit_rar4_with_mode(
    archive: &mut RarArchive,
    deletes: &[usize],
    renames: &[(usize, String)],
    comment: Option<&[u8]>,
    force_rr: Option<u8>,
    force_sectors: Option<u32>,
    member_comments: &[(usize, Option<Vec<u8>>)],
    validate_only: bool,
) -> RarResult<EditSummary> {
    if force_sectors == Some(0) {
        return Err(RarError::invalid_option(
            "recovery sector count must be greater than zero",
        ));
    }
    let layout = {
        let mut src = File::open(&archive.path).map_err(RarError::Io)?;
        scan_layout_stream(
            &mut src,
            archive.sfx_offset as usize,
            header_password(archive),
        )?
    };
    // The lock bit lives on the set's first volume; a later part opened on
    // its own still sees (and refuses) a locked archive.
    if layout.main_flags & MHD_LOCK != 0
        || (first_volume(archive) != archive.path.as_path() && archive_is_locked(archive)?)
    {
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
    for &idx in deletes {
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
    for &(idx, _) in member_comments {
        if *deleted.get(idx).ok_or(RarError::StaleEntryId)? {
            return Err(RarError::invalid_option(
                "cannot change the comment of a member that the same edit deletes",
            ));
        }
    }
    if deleted_count > 0 && deleted_count == archive.entries.len() {
        if force_rr.is_some() || force_sectors.is_some() || comment.is_some() || !renames.is_empty()
        {
            return Err(RarError::invalid_option(
                "cannot combine comment, recovery-record or rename changes with deleting every member",
            ));
        }
        return erase_rar4_archive(archive, deleted_count, validate_only);
    }

    let (rename_map, renamed) =
        crate::archive::edit::rename::build_rename_map(&archive.entries, renames)?;
    let multivolume = archive.volume_paths.len() > 1 || layout.main_flags & MHD_VOLUME != 0;
    let is_solid = layout.main_flags & MHD_SOLID != 0;
    let repack = if multivolume {
        deleted_count > 0
            || force_rr.is_some()
            || force_sectors.is_some()
            || !member_comments.is_empty()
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
            && (deleted_count > 0 || rename_map.keys().next().is_some() || force_rr.is_some())
        {
            return Err(RarError::format("RAR4: archive has no members to edit"));
        }
    }
    if validate_only {
        return Ok(EditSummary {
            deleted: deleted_count,
            renamed,
        });
    }

    if multivolume {
        if repack {
            return repack_multivolume_archive(
                archive,
                &deleted,
                &rename_map,
                comment,
                force_rr,
                force_sectors,
                renamed,
                &[],
                member_comments,
                is_solid,
                layout.main_flags & MHD_NEWNUMBERING == 0,
                None,
            );
        }
        return apply_multivolume_edits(archive, &rename_map, comment, true);
    }
    if repack {
        return repack_solid_archive(
            archive,
            &deleted,
            &rename_map,
            comment,
            force_rr,
            force_sectors,
            renamed,
            &[],
            member_comments,
        );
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
    let explicit_recovery = force_rr.is_some() || force_sectors.is_some();
    let forced =
        force_rr.is_some_and(|percent| percent > 0) || force_sectors.is_some_and(|count| count > 0);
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
    let wants_record = forced || (keep_sectors.is_some() && !explicit_recovery);
    let patched_main = if wants_record {
        patch_main_header(&layout.main_header, MHD_RECOVERY)?
    } else {
        layout.main_header.clone()
    };
    let main_end = layout.main_offset + layout.main_header.len();
    let replace_comment = comment.is_some();

    // The rewrite streams the original archive into a sibling staging file
    // block by block: member payloads are copied through a bounded buffer,
    // never materialized.
    let src_path = archive.path.clone();
    let (tmp_path, mut out) = create_temp(&src_path).map_err(RarError::Io)?;
    let rewrite = (|| -> RarResult<()> {
        let mut src = File::open(&src_path).map_err(RarError::Io)?;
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
        if wants_record {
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
                let mut reader = File::open(&tmp_path).map_err(RarError::Io)?;
                reader.seek(SeekFrom::Start(layout.sfx_offset as u64))?;
                reader.read_exact(&mut prefix).map_err(RarError::Io)?;
            }
            // An explicit parity-sector count is used verbatim; the percent
            // form is sized over the rebuilt prefix, and a record that is
            // merely carried over keeps its original strength.
            let rec_sectors = if let Some(count) = force_sectors.filter(|count| *count > 0) {
                count
            } else if let Some(percent) = force_rr.filter(|percent| *percent > 0) {
                recovery_sector_count(prefix.len(), percent)
            } else {
                keep_sectors.expect("wants_record implies a source")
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
        Ok(())
    })();
    if let Err(error) = rewrite {
        let _ = fs::remove_file(&tmp_path);
        return Err(error);
    }
    // Release the staging handle before validating and installing: Windows
    // refuses to move a file another handle still has open.
    drop(out);
    // Validate the staged rewrite before installing it: reopening it runs
    // the same CRC-checked block scan the reader uses, so a structurally
    // broken output (misaligned blocks, a stale header CRC) can never
    // replace the original. A failed check leaves the original untouched.
    let staged = match hp {
        Some(password) => RarArchive::open_with_password(&tmp_path, password).map(drop),
        None => RarArchive::open(&tmp_path).map(drop),
    };
    if let Err(error) = staged {
        let _ = fs::remove_file(&tmp_path);
        return Err(error);
    }
    if let Err(error) = archive
        .edit_commit
        .install(|| install_durable(&tmp_path, &archive.path))
    {
        let _ = fs::remove_file(&tmp_path);
        return Err(error);
    }
    // Re-scan the rewritten archive so the in-memory catalog matches the
    // file and every rebuilt header CRC is validated against the new bytes.
    crate::format::dispatch::read::open::open_read(archive)?;
    Ok(EditSummary {
        deleted: deleted_count,
        renamed,
    })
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
