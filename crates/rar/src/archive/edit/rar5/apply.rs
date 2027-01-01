//! Edit entry points: planning, comment access and the locked check.

use super::*;

use std::fs::File;
use std::path::Path;

use std::io::{Read, Seek, SeekFrom};

use crate::archive::{Mode, RarArchive};
use crate::error::{RarError, RarResult};
use crate::format::rar5::headers::{
    BlockCursor, BlockMeta, block_extra_area, parse_service_block_name,
    parse_service_recovery_percent, parse_stream_params,
};
use crate::format::rar5::{ARCHIVE_FLAG_LOCKED, BLOCK_TYPE_END_ARCHIVE, BLOCK_TYPE_SERVICE_HEADER};

impl RarArchive {
    /// Whether member `idx` can be replaced in place: false for a member of a
    /// solid chain, whose content change would break its own or its
    /// successor's shared window. Sits here (not in the editor facade) so the
    /// facade need not reach into the format layer.
    pub(crate) fn member_replaceable_at(&self, idx: usize) -> bool {
        !crate::format::rar5::read::solid::is_solid_chain_member(self, idx)
    }

    #[allow(clippy::too_many_arguments)] // mirrors the edit state machine
    pub(crate) fn edit_plan(
        &mut self,
        delete_indexes: &[usize],
        renames: &[(usize, String)],
        versions: &[(usize, u64)],
        replacements: &std::collections::HashMap<usize, Replacement>,
        force_rr: Option<u8>,
        comment: Option<&[u8]>,
        archive_origin: Option<(bool, Option<std::time::SystemTime>)>,
    ) -> RarResult<EditSummary> {
        if self.mode != Mode::Read {
            return Err(RarError::format(
                "edit requires an archive opened for reading",
            ));
        }
        // A lone volume of a set (the other parts missing, so discovery
        // reports one path) must not be rewritten as if it were a
        // single-volume archive: the scan drops continuation fragments and
        // the block walk would then edit the wrong members or truncate
        // split ones. RAR4 refuses the same shape in its own edit entry
        // points.
        if self.volume_paths.len() <= 1 && self.main_header_declares_volume_set()? {
            return Err(RarError::unsupported(
                "cannot edit an incomplete multi-volume archive; open the first volume with every part present",
            ));
        }
        self.ensure_write_ctx();
        if (!renames.is_empty()
            || !versions.is_empty()
            || !replacements.is_empty()
            || force_rr.is_some()
            || comment.is_some()
            || archive_origin.is_some())
            && self.main_header_is_locked()?
        {
            return Err(RarError::ArchiveLocked);
        }

        // Delete mask: duplicates are fine (a member can only be deleted
        // once); out-of-range indexes are callers' bugs, so surface them.
        let mut deleted = vec![false; self.entries.len()];
        let mut deleted_count = 0usize;
        for &idx in delete_indexes {
            if idx >= deleted.len() {
                return Err(RarError::StaleEntryId);
            }
            if !deleted[idx] {
                deleted[idx] = true;
                deleted_count += 1;
            }
        }
        for (idx, _) in renames {
            if *idx >= self.entries.len() {
                return Err(RarError::StaleEntryId);
            }
            if deleted[*idx] {
                return Err(RarError::invalid_option(
                    "cannot rename a member that the same edit deletes",
                ));
            }
        }
        let mut version_map = std::collections::HashMap::with_capacity(versions.len());
        for (idx, version) in versions {
            if *idx >= self.entries.len() {
                return Err(RarError::StaleEntryId);
            }
            if deleted[*idx] {
                return Err(RarError::invalid_option(
                    "cannot version a member that the same edit deletes",
                ));
            }
            version_map.insert(*idx, *version);
        }

        let (map, renamed_count) =
            crate::archive::edit::rename::build_rename_map(&self.entries, renames)?;
        // In-place replacements: the member keeps its slot and name, so it
        // must not also be deleted, and it must not be a directory. A solid
        // chain member's replacement is supported by repacking its chain (the
        // range is added below).
        for &idx in replacements.keys() {
            if idx >= self.entries.len() {
                return Err(RarError::StaleEntryId);
            }
            if deleted[idx] {
                return Err(RarError::invalid_option(
                    "cannot replace a member that the same edit deletes",
                ));
            }
            if map.contains_key(&idx) || version_map.contains_key(&idx) {
                return Err(RarError::invalid_option(
                    "cannot rename or version a member that the same edit replaces",
                ));
            }
            if self.entries[idx].is_dir() {
                return Err(RarError::unsupported(
                    "cannot replace a directory member in place",
                ));
            }
        }
        if deleted_count == 0
            && renamed_count == 0
            && version_map.is_empty()
            && replacements.is_empty()
            && force_rr.is_none()
            && comment.is_none()
            && archive_origin.is_none()
        {
            return Err(RarError::format("no members to edit"));
        }

        if deleted_count > 0 && deleted_count == self.entries.len() {
            // Matching `rar d`: deleting every member erases the archive
            // (every volume and `.rev` recovery volume for multi-volume
            // archives). Renames are empty here — the disjointness check
            // above leaves no target — and archive-level changes would be
            // silently dropped, so they are refused too.
            if force_rr.is_some() || comment.is_some() || archive_origin.is_some() {
                return Err(RarError::invalid_option(
                    "cannot combine comment, recovery-record or archive-origin changes with deleting every member",
                ));
            }
            if self.main_header_is_locked()? {
                return Err(RarError::ArchiveLocked);
            }
            self.erase_archive_files()?;
            self.stream = None;
            self.entries.clear_entries_preserving_ids();
            self.read_ctx_mut().solid_state = None;
            self.read_ctx_mut().solid_decoded_through = -1;
            return Ok(EditSummary {
                deleted: deleted_count,
                renamed: 0,
            });
        }

        // Every affected solid chain, not only the one holding the lowest
        // deleted index: an archive can hold several disjoint chains (a STORE
        // fallback, a filter reset or an extension reset breaks one), and each
        // chain that loses a non-tail member must be recompressed. A deleted
        // member outside a single "first" chain would otherwise leave its
        // surviving solid successors copied verbatim, referencing a window
        // that is no longer in the output. `chain_range_around` returns the
        // same range for every member of one chain, so identical ranges are
        // deduplicated.
        let mut chains: Vec<(usize, usize)> = Vec::new();
        for (idx, &is_deleted) in deleted.iter().enumerate() {
            if is_deleted
                && let Some(range) = self.chain_range_around(idx, false)
                && !chains.contains(&range)
            {
                chains.push(range);
            }
        }
        // A replaced solid member repacks its whole chain in place, including
        // the tail (whose predecessors supply the shared window).
        for &idx in replacements.keys() {
            if let Some(range) = self.chain_range_around(idx, true)
                && !chains.contains(&range)
            {
                chains.push(range);
            }
        }
        chains.sort_unstable();
        // Only copied headers outside repacked chains receive rename and
        // version overrides. Reject any that would be silently dropped.
        for (start, end) in &chains {
            for idx in map.keys().chain(version_map.keys()) {
                if !deleted[*idx] && (*start..=*end).contains(idx) {
                    return Err(RarError::unsupported(
                        "renaming or versioning a member of a repacked solid chain is not supported; split the edit into separate transactions",
                    ));
                }
            }
        }

        // Both rewrite paths read origin settings from the shared write
        // context. Restore them even if the staged rewrite fails.
        let meta = &mut self.write_ctx_mut().meta;
        let previous_origin = (meta.save_archive_metadata, meta.archive_metadata_time);
        (meta.save_archive_metadata, meta.archive_metadata_time) =
            archive_origin.unwrap_or_default();
        let result = self.rewrite_edit(
            deleted,
            &chains,
            &map,
            &version_map,
            replacements,
            force_rr,
            comment,
        );
        let meta = &mut self.write_ctx_mut().meta;
        (meta.save_archive_metadata, meta.archive_metadata_time) = previous_origin;
        result?;
        Ok(EditSummary {
            deleted: deleted_count,
            renamed: renamed_count,
        })
    }

    /// Remove every file of an archive whose members are all being deleted:
    /// the discovered data volumes plus the `.rev` recovery volumes sharing
    /// their base (multi-volume sets). The whole set is retired as one
    /// journaled commit, so a failure (a locked volume) rolls every removal
    /// back and the archive is never left half-erased.
    fn erase_archive_files(&self) -> RarResult<()> {
        let base = crate::fs::volume::volume_base_of(&self.path);
        let parent = crate::fs::atomic::parent_dir(&self.path);
        let mut victims = self.volume_paths.clone();
        if self.volume_paths.len() > 1 {
            victims.extend(crate::fs::volume::stale_volume_paths(
                &parent,
                &base,
                false,
                &self.volume_paths,
                &crate::recovery::volumes::rar4::rev_name_belongs_to_set,
            ));
        }
        // A directory (or other non-file) at a victim path is a conflict:
        // `commit_files` would park and retire it, then strand the parked
        // entry because only files are dropped on success.
        if let Some(conflict) = victims.iter().find(|path| path.exists() && !path.is_file()) {
            return Err(RarError::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("{}: refusing to erase a non-file entry", conflict.display()),
            )));
        }
        crate::fs::atomic::commit_files(&parent, &base, &[], &victims)
    }

    /// Set `recovery_percent` for a multi-volume rewrite: an explicit `-rr`
    /// wins, otherwise the strength the set's own per-volume records carry is
    /// preserved, so editing a protected set rebuilds its records instead of
    /// silently dropping them (the same advantage the single-volume path has;
    /// the official `rar` CLI drops the record unless `-rr` is repeated).
    pub(crate) fn carry_multivolume_recovery(&mut self, force_rr: Option<u8>) -> RarResult<()> {
        self.recovery_percent = match force_rr {
            Some(0) => None,
            Some(percent) => Some(percent),
            None => self.volume_recovery_percent()?,
        };
        Ok(())
    }

    /// The service block called `service_name` in the archive's first volume.
    ///
    /// WinRAR puts the comment and the recovery record in the first volume,
    /// which is not necessarily the part the caller opened, and both need the
    /// archive-level encryption state that a plain open does not cache: the
    /// scan decrypts `-hp` service headers with the archive key. `read` is
    /// handed the block and a reader on the file, and returns `None` to keep
    /// scanning or `Some(value)` to stop with that value.
    fn first_service_block<T>(
        &mut self,
        service_name: &str,
        mut read: impl FnMut(&BlockMeta, &mut File) -> RarResult<Option<T>>,
    ) -> RarResult<Option<T>> {
        let first = self
            .volume_paths
            .first()
            .cloned()
            .unwrap_or_else(|| self.path.clone());
        let mut reader = File::open(&first)?;
        self.clear_archive_encryption();
        let _ = crate::format::rar5::read::open::read_main_header(self, &mut reader)?;
        let file_len = reader.metadata().map_err(RarError::Io)?.len();
        let mut blocks = BlockCursor::new(
            file_len,
            crate::format::rar5::read::verify::archive_block_key(self)?,
        );
        while let Some(meta) = blocks.next(&mut reader)? {
            match meta.block_type {
                BLOCK_TYPE_END_ARCHIVE => break,
                BLOCK_TYPE_SERVICE_HEADER
                    if parse_service_block_name(&meta.raw.header_data)?.as_deref()
                        == Some(service_name) =>
                {
                    if let Some(found) = read(&meta, &mut reader)? {
                        return Ok(Some(found));
                    }
                }
                _ => {}
            }
        }
        Ok(None)
    }

    fn volume_recovery_percent(&mut self) -> RarResult<Option<u8>> {
        // `Some(None)` means the record was found but carries no percent,
        // which still ends the scan.
        Ok(self
            .first_service_block("RR", |meta, _reader| {
                Ok(Some(parse_service_recovery_percent(&meta.raw.header_data)))
            })?
            .flatten())
    }

    /// Run one staged edit rewrite (delete mask + rename map) against the
    /// original archive and reload the catalog. Single-volume archives are
    /// rewritten through a sibling file that replaces the original only on
    /// success; multi-volume archives are re-split at their volume size and
    /// their .rev recovery volumes regenerated.
    #[allow(clippy::too_many_arguments)] // mirrors the edit state machine
    fn rewrite_edit(
        &mut self,
        deleted: Vec<bool>,
        chains: &[(usize, usize)],
        map: &std::collections::HashMap<usize, String>,
        versions: &std::collections::HashMap<usize, u64>,
        replacements: &std::collections::HashMap<usize, Replacement>,
        force_rr: Option<u8>,
        comment: Option<&[u8]>,
    ) -> RarResult<()> {
        let rename_map = (!map.is_empty()).then_some(map);
        let version_map = (!versions.is_empty()).then_some(versions);
        if self.volume_paths.len() > 1 {
            // The volume-set rewriter carries renames but not version
            // records (official RAR refuses to modify volume sets at all).
            if version_map.is_some() {
                return Err(RarError::unsupported(
                    "file versions are not supported on multi-volume sets",
                ));
            }
            if !replacements.is_empty() {
                return Err(RarError::unsupported(
                    "in-place member replacement is not supported on multi-volume sets",
                ));
            }
            // Probe the main header before the multi-volume rewrite. The
            // probe derives header encryption (and the locked flag) from the
            // file; a delete-only plan would otherwise skip it, and
            // `rewrite_multivolume` would re-split the encrypted blocks
            // without re-encrypting them — silently corrupting the set.
            if self.main_header_is_locked()? {
                return Err(RarError::ArchiveLocked);
            }
            self.carry_multivolume_recovery(force_rr)?;
            self.rewrite_multivolume(&deleted, chains, rename_map, comment)?;
        } else {
            let src_path = self.path.clone();
            let (staged, file) = crate::fs::atomic::StagedFile::create(&src_path)?;
            let tmp_path = staged.path().to_path_buf();
            let mut reader = File::open(&src_path)?;
            self.stream = Some(Box::new(file));
            self.write_ctx_mut().locator.quick_open_entries.clear();
            // Rewriting rediscovers header encryption from the file itself.
            self.clear_archive_encryption();

            let result = self.rewrite_blocks(
                &mut reader,
                &deleted,
                chains,
                force_rr,
                rename_map,
                version_map,
                replacements,
                comment,
                &src_path,
                &tmp_path,
            );
            // Close the write handle before installing the staged file.
            self.stream = None;
            result?;
            staged.commit()?;
        }

        self.mode = Mode::Read;
        self.read_ctx_mut().solid_state = None;
        self.read_ctx_mut().solid_decoded_through = -1;
        crate::format::dispatch::read::open::open_read(self)?;
        Ok(())
    }

    /// Read the archive comment (the "CMT" service block for RAR5, the
    /// NEWSUB `CMT` block for RAR 1.5–4.x), if any.
    ///
    /// Header-encrypted archives (`-hp`) store the comment encrypted under a
    /// per-record salt/IV carried in the block's extra area, so reading one
    /// requires the archive password (a plain `-p` archive keeps it in the
    /// clear).
    pub fn get_comment(&mut self) -> RarResult<Option<Vec<u8>>> {
        if self.is_rar13() {
            return crate::format::rar13::read::rar13_archive_comment(self);
        }
        if self.is_rar15_to40() {
            return crate::archive::edit::rar4::read_comment(self);
        }
        // The scan below borrows `self` mutably, so the two archive-level
        // values the visitor needs are read first.
        let password = self.password.clone();
        let limit = self.read_ctx().read_limits.metadata_limit();
        self.first_service_block("CMT", |meta, reader| {
            // The comment size comes from the service header, so it
            // is capped before it can drive an allocation (a hand-made
            // archive can declare any size and still pass the CRC) and
            // narrowed with `try_from` so 32-bit targets report an
            // error instead of silently truncating the comment.
            if meta.raw.data_size > limit {
                return Err(RarError::limit_exceeded(
                    limit,
                    format!("archive comment declares {} bytes", meta.raw.data_size),
                ));
            }
            let declared = usize::try_from(meta.raw.data_size).map_err(|_| {
                RarError::limit_exceeded(limit, "archive comment size does not fit in usize")
            })?;
            let mut data = vec![0u8; declared];
            reader.seek(SeekFrom::Start(meta.data_offset))?;
            reader.read_exact(&mut data)?;
            // `-hp`: the data area is AES-256-CBC ciphertext whose
            // IV/salt live in the block's own encryption record, so
            // the archive header key alone does not open it (the
            // record's key is the archive key only because WinRAR
            // reuses the archive salt).
            let extra = block_extra_area(&meta.raw.header_data)?;
            let Some(params) = crate::crypto::parse_encryption_extra(&extra)? else {
                // A plain `-p` archive keeps the comment in the clear,
                // still NUL-terminated and padded to the declared size.
                return Ok(Some(crate::format::rar4::comment::trim_comment_terminator(
                    &data,
                )));
            };
            let password = password.clone().ok_or_else(|| {
                RarError::encrypted(
                    "archive comment is encrypted; a password is required to read it",
                )
            })?;
            let keys = params
                .derive_and_verify(&password)?
                .ok_or(RarError::WrongPassword)?;
            let plain = crate::crypto::decrypt_data(&data, &keys.key, &params.iv)?;
            // The stored CRC32 and unpacked size describe the
            // plaintext: drop the zero-fill padding the cipher added.
            let unpacked = parse_stream_params(&meta.raw.header_data)
                .map(|(unpacked, _, _, crc)| (unpacked, crc))
                .unwrap_or((plain.len() as u64, None));
            let len = usize::try_from(unpacked.0).unwrap_or(plain.len());
            if len > plain.len() {
                return Err(RarError::format(
                    "archive comment declares more plaintext than its data area holds",
                ));
            }
            let plain = &plain[..len];
            if let Some(crc) = unpacked.1
                && crc32fast::hash(plain) != crc
            {
                return Err(RarError::format(
                    "archive comment failed its plaintext CRC32 check",
                ));
            }
            // WinRAR stores the comment as a NUL-terminated string and
            // declares the padded length, so everything from the first
            // NUL on is terminator and cipher padding, not comment.
            Ok(Some(crate::format::rar4::comment::trim_comment_terminator(
                plain,
            )))
        })
    }

    /// Parse the main archive header and report whether the archive is
    /// locked. Runs before any destructive step of [`crate::archive::EditPlan::delete`] so the
    /// erase-everything path is covered too.
    pub(crate) fn main_header_is_locked(&mut self) -> RarResult<bool> {
        // A volume set may be addressed by its (missing) base name or a
        // later part; the main header lives in the first discovered volume.
        let header_path = self
            .volume_paths
            .first()
            .filter(|path| path.exists())
            .cloned()
            .unwrap_or_else(|| self.path.clone());
        let mut reader = File::open(&header_path)?;
        self.clear_archive_encryption();
        let main = crate::format::rar5::read::open::read_main_header(self, &mut reader)?;
        Ok(main.parsed.flags & ARCHIVE_FLAG_LOCKED != 0)
    }

    /// Whether the main header marks the archive as part of a volume set.
    /// `volume_paths` alone cannot answer this: opening a lone middle part
    /// (its siblings missing) makes discovery report a single path.
    fn main_header_declares_volume_set(&mut self) -> RarResult<bool> {
        let mut reader = File::open(&self.path)?;
        self.clear_archive_encryption();
        let main = crate::format::rar5::read::open::read_main_header(self, &mut reader)?;
        Ok(main.parsed.volume_number.is_some()
            || main.parsed.flags & crate::format::rar5::ARCHIVE_FLAG_VOLUME_NUM != 0)
    }

    /// Index range `[s, e]` of the solid chain affected by deleting member
    /// `idx`, when one exists.
    ///
    /// A member joins its predecessor's window when its header carries the
    /// solid flag, so the chain extends backwards to the first member that
    /// is not solid and forwards while the next entries are solid (the first
    /// member of a chain is not flagged solid, matching the writer).
    /// Directories are transparent: they carry no data and the reader's
    /// `find_solid_chain_start` walks across them in both directions, so a
    /// non-solid directory between two solid members is not a chain
    /// boundary. Deleting the last member of a chain leaves the earlier
    /// members decodable (their windows are untouched), so no chain needs to
    /// be recompressed in that case. `for_replace` inverts that: replacing
    /// the last member still needs the chain's window, so its range is
    /// returned too (the whole chain is repacked in place).
    pub(crate) fn chain_range_around(
        &self,
        idx: usize,
        for_replace: bool,
    ) -> Option<(usize, usize)> {
        // Anchor the walk at `idx` when it participates in a window, or at
        // the next non-directory when the edit removes a directory.
        let mut p = idx;
        while p < self.entries.len() && self.entries[p].is_dir() {
            p += 1;
        }
        if p >= self.entries.len() {
            return None;
        }
        let mut s = p;
        while self.entries[s].header.comp_solid {
            let Some(previous) = (0..s).rev().find(|&i| !self.entries[i].is_dir()) else {
                break;
            };
            s = previous;
        }
        let mut e = p;
        while let Some(next) = (e + 1..self.entries.len()).find(|&i| !self.entries[i].is_dir()) {
            if self.entries[next].header.comp_solid {
                e = next;
            } else {
                break;
            }
        }
        if idx < e || (for_replace && self.entries[e].header.comp_solid) {
            Some((s, e))
        } else {
            None
        }
    }

    /// Rewrite the archive file, omitting deleted members.
    ///
    /// `reader` reads the original archive; the rewritten bytes go to
    /// `self.stream` (the replacement file). With the `parallel` feature,
    /// verbatim block data is prefetched by a background thread and the
    /// affected solid chains are recompressed while the tail is already
    /// being read. Inline recovery records are rebuilt when the original
    /// had one (the percentage is carried over).
    #[allow(clippy::too_many_arguments)] // mirrors the delete() state machine
    pub(crate) fn rewrite_blocks(
        &mut self,
        reader: &mut File,
        deleted: &[bool],
        chains: &[(usize, usize)],
        force_rr: Option<u8>,
        rename_map: Option<&std::collections::HashMap<usize, String>>,
        version_map: Option<&std::collections::HashMap<usize, u64>>,
        replacements: &std::collections::HashMap<usize, Replacement>,
        comment: Option<&[u8]>,
        src_path: &Path,
        tmp_path: &Path,
    ) -> RarResult<()> {
        let plan = self.plan_rewrite(
            reader,
            deleted,
            chains,
            force_rr,
            rename_map,
            version_map,
            replacements,
            comment,
        )?;
        self.execute_rewrite(&plan, src_path, tmp_path)?;
        Ok(())
    }
}
