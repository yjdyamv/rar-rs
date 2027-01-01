//! Edit entry points: planning, comment access and the locked check.

use super::*;

use super::super::EditMode;
use super::transaction::EditAction;
use crate::engine::{MetadataSettings, WriteState};
use std::fs::File;

use std::io::{Read, Seek, SeekFrom};

use crate::archive::RarArchive;
use crate::error::{RarError, RarResult};
use crate::format::rar5::headers::{
    BlockCursor, BlockMeta, block_extra_area, parse_service_block_name,
    parse_service_recovery_percent, parse_stream_params,
};
use crate::format::rar5::{ARCHIVE_FLAG_LOCKED, BLOCK_TYPE_END_ARCHIVE, BLOCK_TYPE_SERVICE_HEADER};

pub(crate) fn edit_plan(
    archive: &mut RarArchive,
    edit: ResolvedEdit,
    mode: EditMode,
) -> RarResult<EditSummary> {
    let (action, summary) = archive.prepare_edit(edit)?;
    if mode == EditMode::Apply {
        archive.apply_action(action)?;
    }
    Ok(summary)
}

impl RarArchive {
    fn apply_action(&mut self, action: EditAction) -> RarResult<()> {
        match action {
            EditAction::Erase => {
                self.erase_archive_files()?;
                self.stream = None;
                self.entries.clear_entries_preserving_ids();
            }
            EditAction::Single(plan) => {
                self.with_staged_writer(WriteState::default(), |archive| {
                    archive.rewrite_single(&plan)
                })?;
            }
            EditAction::Volumes {
                members,
                comment,
                recovery,
                origin,
            } => {
                // Volume rollover uses the shared writer's header builder.
                // Give it a transaction-owned writer, never the editor's policy.
                let writer = WriteState {
                    meta: MetadataSettings {
                        save_archive_metadata: matches!(origin, Some(OriginChange::Save(_))),
                        archive_metadata_time: match origin {
                            Some(OriginChange::Save(time)) => time,
                            _ => None,
                        },
                        ..Default::default()
                    },
                    ..Default::default()
                };
                self.with_staged_writer(writer, |archive| {
                    archive.recovery_percent = recovery;
                    archive.rewrite_multivolume(&members, comment.as_deref())
                })?;
            }
        }
        // The files are already committed. A rescan error propagates to the
        // caller but cannot restore the old files or guarantee usable IDs.
        self.read_ctx_mut().solid_state = None;
        self.read_ctx_mut().solid_decoded_through = -1;
        if !self.entries.is_empty() {
            crate::format::dispatch::read::open::open_read(self)?;
        }
        Ok(())
    }

    /// Shared emitters append to the catalog, but the staged output is not
    /// the reader's catalog. Discard those entries even on success: only
    /// the post-commit scan can publish the installed catalog.
    fn with_staged_writer(
        &mut self,
        writer: WriteState,
        rewrite: impl FnOnce(&mut Self) -> RarResult<()>,
    ) -> RarResult<()> {
        let original_len = self.entries.len();
        let recovery = self.recovery_percent;
        let previous = self.write.replace(writer);
        let result = rewrite(self);
        self.write = previous;
        self.entries.discard_emitted_since(original_len);
        if result.is_err() {
            self.recovery_percent = recovery;
        }
        result
    }

    fn rewrite_single(&mut self, plan: &RewritePlan) -> RarResult<()> {
        let src_path = self.path.clone();
        let (staged, file) = crate::fs::atomic::StagedFile::create(&src_path)?;
        self.stream = Some(Box::new(file));
        let result = self.execute_rewrite(plan, &src_path, staged.path());
        // Release the write handle before installing or discarding the file.
        self.stream = None;
        result?;
        self.check_cancel()?;
        self.edit_commit.install(|| staged.commit())
    }

    /// Remove every file of an archive whose members are all being deleted:
    /// the discovered data volumes plus the `.rev` recovery volumes sharing
    /// their base (multi-volume sets). The whole set is retired as one
    /// journaled commit. If rollback fails, the journal remains for recovery.
    fn erase_archive_files(&mut self) -> RarResult<()> {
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
        self.check_cancel()?;
        self.edit_commit
            .install(|| crate::fs::atomic::commit_files(&parent, &base, &[], &victims))
    }

    /// Set `recovery_percent` for a multi-volume rewrite: an explicit `-rr`
    /// wins, otherwise the strength the set's own per-volume records carry is
    /// preserved, so editing a protected set rebuilds its records instead of
    /// silently dropping them (the same advantage the single-volume path has;
    /// the official `rar` CLI drops the record unless `-rr` is repeated).
    pub(crate) fn carry_multivolume_recovery(&mut self, force_rr: Option<u8>) -> RarResult<()> {
        self.recovery_percent = self.multivolume_recovery(force_rr)?;
        Ok(())
    }

    pub(super) fn multivolume_recovery(&mut self, force_rr: Option<u8>) -> RarResult<Option<u8>> {
        Ok(match force_rr {
            Some(0) => None,
            Some(percent) => Some(percent),
            None => self.volume_recovery_percent()?,
        })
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
        let (_, main) = self.open_edit_header()?;
        Ok(main.parsed.flags & ARCHIVE_FLAG_LOCKED != 0)
    }
}
