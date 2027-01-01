//! Validate the whole request against the original catalog before staging.

use std::fs::File;

use super::*;
use crate::archive::RarArchive;
use crate::error::{RarError, RarResult};
use crate::format::rar5::headers::extra_records;
use crate::format::rar5::read::open::{MainHeader, read_main_header};
use crate::format::rar5::{ARCHIVE_FLAG_LOCKED, ARCHIVE_FLAG_VOLUME_NUM, EXTRA_FILE_REDIRECT};

pub(super) enum EditAction {
    Erase,
    Single(RewritePlan),
    Volumes {
        members: MemberEdits,
        comment: Option<Vec<u8>>,
        recovery: Option<u8>,
        quick_open: crate::options::QuickOpenPolicy,
        origin: Option<OriginChange>,
    },
}

impl ArchiveChanges {
    fn is_empty(&self) -> bool {
        self.comment.is_none()
            && self.force_rr.is_none()
            && self.quick_open.is_none()
            && self.origin.is_none()
    }
}

impl RarArchive {
    /// The first volume supplies both the lock flag and header encryption,
    /// even for delete-only requests opened through a later part.
    pub(super) fn open_edit_header(&mut self) -> RarResult<(File, MainHeader)> {
        let path = self
            .volume_paths
            .first()
            .filter(|path| path.exists())
            .unwrap_or(&self.path);
        let mut reader = File::open(path)?;
        self.clear_archive_encryption();
        let main = read_main_header(self, &mut reader)?;
        Ok((reader, main))
    }

    pub(super) fn prepare_edit(
        &mut self,
        edit: ResolvedEdit,
    ) -> RarResult<(EditAction, EditSummary)> {
        if !self.is_reader() {
            return Err(RarError::format(
                "edit requires an archive opened for reading",
            ));
        }
        let (mut reader, main) = self.open_edit_header()?;
        let multi = self.volume_paths.len() > 1;
        // A lone part's catalog omits continuations, so its indexes cannot
        // be used for a single-file block walk.
        if !multi
            && (main.parsed.volume_number.is_some()
                || main.parsed.flags & ARCHIVE_FLAG_VOLUME_NUM != 0)
        {
            return Err(RarError::unsupported(
                "cannot edit an incomplete multi-volume archive; open the first volume with every part present",
            ));
        }
        if edit.deletes.is_empty()
            && edit.renames.is_empty()
            && edit.versions.is_empty()
            && edit.replacements.is_empty()
            && edit.archive.is_empty()
        {
            return Err(RarError::format("no members to edit"));
        }
        if main.parsed.flags & ARCHIVE_FLAG_LOCKED != 0 {
            return Err(RarError::ArchiveLocked);
        }
        let allow_password_change = edit.allow_replacement_password_change;
        let (members, changes, summary) = self.validate_members(edit)?;
        if summary.deleted > 0 && summary.deleted == self.entries.len() {
            if !changes.is_empty() {
                return Err(RarError::invalid_option(
                    "cannot combine comment, recovery-record or archive-origin changes with deleting every member",
                ));
            }
            return Ok((EditAction::Erase, summary));
        }
        let action = if multi {
            if !members.versions.is_empty() {
                return Err(RarError::unsupported(
                    "file versions are not supported on multi-volume sets",
                ));
            }
            if !members.replacements.is_empty() {
                return Err(RarError::unsupported(
                    "in-place member replacement is not supported on multi-volume sets",
                ));
            }
            let recovery = self.multivolume_recovery(changes.force_rr)?;
            let comment = match changes.comment {
                Some(bytes) => Some(bytes),
                None => self.get_comment()?,
            };
            EditAction::Volumes {
                members,
                comment,
                recovery,
                quick_open: changes.quick_open.unwrap_or_default(),
                origin: changes.origin,
            }
        } else {
            if !allow_password_change {
                for &idx in members.replacements.keys() {
                    self.check_cancel()?;
                    self.verify_replacement_password(idx)?;
                }
            }
            EditAction::Single(self.plan_rewrite(&mut reader, main, members, changes)?)
        };
        Ok((action, summary))
    }

    // Standalone replacements never decode the original payload. Check the
    // member's own password before staging, not an unrelated archive password.
    fn verify_replacement_password(&self, idx: usize) -> RarResult<()> {
        let extra = &self.entries[idx].header.extra_data;
        let Some(params) = crate::crypto::parse_encryption_extra(extra)? else {
            return Ok(());
        };
        let password = self.password.as_deref().ok_or_else(|| {
            RarError::encrypted("replacing an encrypted member requires its password")
        })?;
        if params.checksum.is_none() {
            return Err(RarError::unsupported(
                "cannot confirm replacement password without a member password check",
            ));
        }
        let cap = self.read_ctx().read_limits.max_kdf_strength;
        if params.strength > cap {
            return Err(RarError::limit_exceeded(
                u64::from(cap),
                "member key derivation strength exceeds the editor's limit",
            ));
        }
        if params.derive_and_verify(password)?.is_none() {
            return Err(RarError::WrongPassword);
        }
        Ok(())
    }

    pub(crate) fn is_replaceable_file(&self, idx: usize) -> bool {
        let header = &self.entries[idx].header;
        // Repacking preserves REDIRECT records, even for unknown redirect kinds.
        !header.is_directory
            && !extra_records(&header.extra_data)
                .any(|record| record.record_type == EXTRA_FILE_REDIRECT)
    }

    fn validate_members(
        &self,
        edit: ResolvedEdit,
    ) -> RarResult<(MemberEdits, ArchiveChanges, EditSummary)> {
        let ResolvedEdit {
            deletes,
            renames,
            versions,
            replacements,
            archive,
            allow_replacement_password_change: _,
        } = edit;
        let mut deleted = vec![false; self.entries.len()];
        let mut deleted_count = 0;
        for idx in deletes {
            let flag = deleted.get_mut(idx).ok_or(RarError::StaleEntryId)?;
            if !*flag {
                *flag = true;
                deleted_count += 1;
            }
        }
        for (idx, _) in &renames {
            if *deleted.get(*idx).ok_or(RarError::StaleEntryId)? {
                return Err(RarError::invalid_option(
                    "cannot rename a member that the same edit deletes",
                ));
            }
        }
        for &idx in versions.keys() {
            if *deleted.get(idx).ok_or(RarError::StaleEntryId)? {
                return Err(RarError::invalid_option(
                    "cannot version a member that the same edit deletes",
                ));
            }
        }
        // Only an explicit rename conflicts with deletion, but even an
        // implicitly renamed descendant conflicts with replacement.
        let (renames, renamed) =
            crate::archive::edit::rename::build_rename_map(&self.entries, &renames)?;
        for &idx in replacements.keys() {
            if *deleted.get(idx).ok_or(RarError::StaleEntryId)? {
                return Err(RarError::invalid_option(
                    "cannot replace a member that the same edit deletes",
                ));
            }
            if renames.contains_key(&idx) || versions.contains_key(&idx) {
                return Err(RarError::invalid_option(
                    "cannot rename or version a member that the same edit replaces",
                ));
            }
            if !self.is_replaceable_file(idx) {
                return Err(RarError::unsupported(
                    "cannot replace a directory or redirect member in place",
                ));
            }
        }
        let summary = EditSummary {
            deleted: deleted_count,
            renamed,
        };
        let mut chains = Vec::new();
        // Each disjoint range is visited once. Replacing a tail also needs
        // its predecessors' window, unlike deleting the tail.
        if deleted_count != self.entries.len() {
            for (idx, &removed) in deleted.iter().enumerate() {
                if chains.last().is_some_and(|&(_, end)| idx <= end) {
                    continue;
                }
                let replace = replacements.contains_key(&idx);
                if (removed || replace)
                    && let Some((start, end)) = self.chain_range_around(idx, replace)
                {
                    if (start..=end).any(|i| {
                        !deleted[i] && (renames.contains_key(&i) || versions.contains_key(&i))
                    }) {
                        return Err(RarError::unsupported(
                            "renaming or versioning a member of a repacked solid chain is not supported; split the edit into separate transactions",
                        ));
                    }
                    chains.push((start, end));
                }
            }
        }
        let mut members = MemberEdits {
            deleted,
            chains,
            renames,
            versions,
            replacements,
            ..Default::default()
        };
        if deleted_count != self.entries.len() {
            members.bind_references(&self.entries)?;
        }
        Ok((members, archive, summary))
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
    pub(super) fn chain_range_around(
        &self,
        idx: usize,
        for_replace: bool,
    ) -> Option<(usize, usize)> {
        // Removing a directory changes no window, even inside a chain.
        if self.entries[idx].is_dir() {
            return None;
        }
        let mut s = idx;
        while self.entries[s].header.comp_solid {
            let Some(previous) = (0..s).rev().find(|&i| !self.entries[i].is_dir()) else {
                break;
            };
            s = previous;
        }
        let mut e = idx;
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
}
