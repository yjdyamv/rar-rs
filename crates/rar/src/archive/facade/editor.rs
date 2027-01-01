//! Catalog-based archive editing. An [`EditPlan`] groups member and archive
//! operations into one rewrite. See [`ArchiveEditor::apply`] for commit,
//! error and entry ID semantics.

use std::path::Path;
use std::time::SystemTime;

use super::entries::{Entries, Entry, EntryId, EntryMatches};
use super::info::ArchiveInfo;
use super::open_options::{OpenOptions, ScanStrategy};
use crate::archive::edit::EditSummary;
use crate::archive::edit::rar5::{OriginChange, Replacement, ResolvedEdit};
use crate::archive::{EditCommitState, EditFailure, RarArchive};
use crate::error::{RarError, RarResult};
use crate::hooks::{CallbackSlot, ProgressFn, ProgressHandle};
use crate::options::CancelToken;

type EditProgressSlot = CallbackSlot<ProgressFn>;

/// Options for [`ArchiveEditor::apply_with`].
///
/// By default the editor retains its open-time cancellation token, has no
/// progress callback and requires encrypted replacements to keep their
/// password. Put archive-origin changes on the [`EditPlan`].
#[derive(Clone, Default)]
pub struct EditOptions {
    pub(crate) cancel: Option<CancelToken>,
    pub(crate) progress: EditProgressSlot,
    pub(crate) archive_origin: Option<(bool, Option<SystemTime>)>,
    allow_replacement_password_change: bool,
}

impl EditOptions {
    /// Create options with no per-run overrides.
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancel this edit when `cancel` is signalled. Without this override an
    /// [`OpenOptions::with_cancel`] token installed on the editor stays in
    /// effect.
    #[must_use]
    pub fn with_cancel(mut self, cancel: impl Into<CancelToken>) -> Self {
        self.cancel = Some(cancel.into());
        self
    }

    /// Install a rewrite progress callback: `(done, total)` over the payload
    /// work of the transaction.
    #[must_use]
    pub fn with_progress(self, progress: impl FnMut(u64, u64) + Send + 'static) -> Self {
        self.progress.install(Box::new(progress));
        self
    }

    /// Allow replacing encrypted RAR5 members without confirming their original
    /// password, as in WinRAR's `u` and `f`. The replacement uses the editor's
    /// password, or **plaintext** if none was supplied. Plain members stay plain.
    /// This does not waive passwords needed to read headers or a solid chain.
    ///
    /// By default each encrypted replacement requires a matching member password
    /// check. Members without a check value are rejected rather than silently
    /// changing their password.
    #[must_use]
    pub fn allow_replacement_password_change(mut self, allow: bool) -> Self {
        self.allow_replacement_password_change = allow;
        self
    }

    /// Compatibility shortcut for [`EditPlan::set_archive_origin`]. Prefer
    /// the plan method; using both in the same edit is an error.
    #[must_use]
    pub fn archive_origin(mut self, enabled: bool) -> Self {
        self.archive_origin = Some((enabled, None));
        self
    }

    /// Compatibility shortcut for [`EditPlan::set_archive_origin_with_time`].
    /// Do not combine it with an archive-origin operation on the plan.
    #[must_use]
    pub fn archive_origin_with_time(mut self, enabled: bool, time: SystemTime) -> Self {
        self.archive_origin = Some((enabled, Some(time)));
        self
    }
}

impl std::fmt::Debug for EditOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EditOptions")
            .field("archive_origin", &self.archive_origin)
            .field(
                "allow_replacement_password_change",
                &self.allow_replacement_password_change,
            )
            .field("cancel", &self.cancel.is_some())
            .field("progress", &self.progress.is_installed())
            .finish()
    }
}

impl EditOptions {
    /// Compare origin and replacement password policy, ignoring cancellation
    /// tokens and progress callbacks.
    pub fn same_policy_as(&self, other: &Self) -> bool {
        self == other
    }
}

impl PartialEq for EditOptions {
    fn eq(&self, other: &Self) -> bool {
        self.archive_origin == other.archive_origin
            && self.allow_replacement_password_change == other.allow_replacement_password_change
    }
}

impl Eq for EditOptions {}

/// Edit archive members by [`EntryId`] and archive metadata by [`EditPlan`].
/// IDs identify individual entries, even with duplicate names, and belong
/// to one editor and catalog generation. Resolve them again after a
/// successful [`Self::apply`] or [`Self::apply_with`].
pub struct ArchiveEditor {
    archive: RarArchive,
}

impl std::fmt::Debug for ArchiveEditor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArchiveEditor")
            .field("path", &self.archive.path)
            .field("entries", &self.archive.entries.len())
            .finish_non_exhaustive()
    }
}

impl ArchiveEditor {
    /// Open an archive for editing with a full scan and no password.
    pub fn open(path: impl AsRef<Path>) -> RarResult<Self> {
        Self::open_with(path, OpenOptions::new())
    }

    /// Open an archive for editing with explicit options.
    ///
    /// Editing rewrites the whole archive, so it needs the complete catalog:
    /// a quick-open scan is rejected up front instead of letting a rewrite
    /// drop members it never saw. Use [`ScanStrategy::Full`] (the default).
    pub fn open_with(path: impl AsRef<Path>, options: OpenOptions) -> RarResult<Self> {
        let OpenOptions {
            password,
            scan_strategy,
            max_kdf_strength,
            cancel,
        } = options;
        if scan_strategy != ScanStrategy::Full {
            return Err(RarError::invalid_option(
                "editing requires a full catalog scan",
            ));
        }
        let archive = RarArchive::open_capped(
            path,
            password.as_deref(),
            scan_strategy,
            max_kdf_strength.unwrap_or(crate::MAX_KDF_STRENGTH),
            cancel,
        )?;
        Ok(Self { archive })
    }

    /// Open an archive for editing with a password (needed for header-
    /// encrypted archives; unused for plain ones). Accepts `&str`, `String`
    /// or [`Password`](crate::Password).
    pub fn open_with_password(
        path: impl AsRef<Path>,
        password: impl Into<crate::Password>,
    ) -> RarResult<Self> {
        // `OpenOptions::password` treats an empty password as no password,
        // matching `open`.
        Self::open_with(path, OpenOptions::new().password(password))
    }

    /// Path the archive was opened from.
    pub fn path(&self) -> &Path {
        &self.archive.path
    }

    /// Iterate over all members in archive order.
    pub fn entries(&self) -> Entries<'_> {
        Entries::new(self.archive.catalog_token(), &self.archive.entries)
    }

    /// The container family if the scan stopped before the declared end of
    /// the archive. Editing a truncated archive may omit unread members.
    pub fn truncated_family(&self) -> Option<crate::detect::ArchiveFamily> {
        self.archive
            .read_ctx()
            .catalog_truncated
            .then_some(self.archive.family)
    }

    /// Resolve an entry ID to metadata.
    ///
    /// Returns [`RarError::StaleEntryId`] when the ID came from another
    /// reader/editor, or was issued before the last successful plan application.
    pub fn entry(&self, id: EntryId) -> RarResult<Entry<'_>> {
        let index = self.resolve_id(id)?;
        Ok(Entry::new(id, &self.archive.entries[index]))
    }

    /// Cheap scan snapshot of this archive; reading it performs no I/O.
    pub fn info(&self) -> ArchiveInfo {
        self.archive.info()
    }

    /// Iterate over every member with the exact stored `name`.
    pub fn entries_named<'editor, 'query>(
        &'editor self,
        name: &'query str,
    ) -> EntryMatches<'editor, 'query> {
        EntryMatches::new(self.archive.catalog_token(), name, &self.archive.entries)
    }

    /// Resolve exactly one member with the stored `name`.
    ///
    /// Missing names return [`RarError::MemberNotFound`]; duplicate names
    /// return [`RarError::AmbiguousMember`] with the number of matches.
    /// Use [`Self::entries_named`] to pick a duplicate by ID.
    pub fn unique_entry(&self, name: &str) -> RarResult<EntryId> {
        self.entries_named(name).unique()
    }

    /// Whether `id` identifies a non-directory member in a RAR5/RAR7 container.
    ///
    /// This structural check is not a preflight for [`EditPlan::replace`].
    /// A `true` result does not check volume count, locks, passwords, solid
    /// chain repacking or conflicts with other operations. [`Self::apply`]
    /// can still reject the plan. A foreign or stale ID returns an error.
    pub fn member_is_replaceable(&self, id: EntryId) -> RarResult<bool> {
        let idx = self.resolve_id(id)?;
        Ok(self.is_rar50_plus() && !self.archive.entries[idx].is_dir())
    }

    /// Whether this archive uses the RAR5/RAR7 container — the only family
    /// that supports in-place member replacement ([`EditPlan::replace`]).
    pub fn is_rar50_plus(&self) -> bool {
        self.archive.is_rar50_plus()
    }

    /// Original archive name and creation time saved by `-ams`.
    pub fn archive_origin(&mut self) -> RarResult<Option<super::ArchiveOrigin>> {
        self.archive.archive_origin()
    }
}

/// One operation in an [`EditPlan`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditOp {
    /// Delete the member identified by the ID (like `rar d`).
    Delete {
        /// Member to delete.
        id: EntryId,
    },
    /// Rename the member identified by the ID (like `rar rn`); a directory
    /// rename is expanded to its descendants.
    Rename {
        /// Member to rename.
        id: EntryId,
        /// New archive member name.
        new_name: String,
    },
    /// Mark an old file version. Requires a single-volume RAR5/RAR7 archive.
    SetFileVersion {
        /// Member to mark.
        id: EntryId,
        /// Version number stored in the VERSION extra record.
        version: u64,
    },
    /// Replace plaintext and modification time, keeping the member's slot
    /// and name. See [`EditPlan::replace`] for restrictions.
    Replace {
        /// Member to replace.
        id: EntryId,
        /// New plaintext content.
        data: Vec<u8>,
        /// Modification time in Unix seconds.
        mtime: u32,
        /// Modification time nanoseconds.
        mtime_ns: u64,
    },
    /// Replace the archive comment; empty bytes remove it. On volume sets
    /// the comment belongs to the first volume.
    SetComment {
        /// New comment bytes; empty removes the existing comment.
        comment: Vec<u8>,
    },
    /// Set a RAR 3.x/4.x member comment; empty bytes remove it.
    SetMemberComment {
        /// Member whose comment changes.
        id: EntryId,
        /// New comment bytes; empty removes the existing comment.
        comment: Vec<u8>,
    },
    /// Rebuild the inline recovery record, or remove it with zero percent.
    /// RAR5 volume sets carry a separate record on each volume.
    SetRecovery {
        /// Percentage of the protected prefix covered by parity.
        percent: u8,
    },
    /// Rebuild a RAR4 recovery record by sector count instead of percentage.
    /// Mutually exclusive with [`EditOp::SetRecovery`].
    SetRecoverySectors {
        /// Number of 512-byte parity sectors.
        count: u32,
    },
    /// Save the archive's original name and creation time, or remove the
    /// record when `enabled` is false. Requires a RAR5/RAR7 archive.
    SetArchiveOrigin {
        /// Whether to write the record (`false` strips any existing one).
        enabled: bool,
        /// Explicit creation time; `None` uses the current time.
        time: Option<SystemTime>,
    },
}

/// Operations to apply together in one rewrite. All IDs refer to the
/// original catalog. In RAR5 a rename or version change cannot target a
/// replaced member or a member of a solid chain being repacked. See
/// [`ArchiveEditor::apply`] for failure and catalog refresh semantics.
#[derive(Clone, Debug, Default)]
pub struct EditPlan {
    ops: Vec<EditOp>,
}

impl EditPlan {
    /// Create an empty plan.
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue a delete of the member identified by `id`.
    #[must_use]
    pub fn delete(mut self, id: EntryId) -> Self {
        self.ops.push(EditOp::Delete { id });
        self
    }

    /// Queue a rename of the member identified by `id`.
    #[must_use]
    pub fn rename(mut self, id: EntryId, new_name: impl Into<String>) -> Self {
        self.ops.push(EditOp::Rename {
            id,
            new_name: new_name.into(),
        });
        self
    }

    /// Mark `id` as an old file version in a single-volume RAR5/RAR7 archive.
    #[must_use]
    pub fn set_file_version(mut self, id: EntryId, version: u64) -> Self {
        self.ops.push(EditOp::SetFileVersion { id, version });
        self
    }

    /// Replace `id`'s content and modification time, keeping its name and slot.
    /// Requires a single-volume RAR5/RAR7 archive. A solid member is repacked
    /// with its chain. Encrypted members require their original password
    /// unless the caller opts into [`EditOptions::allow_replacement_password_change`].
    ///
    /// `mtime` is a [`SystemTime`], the common case; use
    /// [`Self::replace_raw`] when raw RAR timestamp fields are already at hand.
    #[must_use]
    pub fn replace(self, id: EntryId, data: impl Into<Vec<u8>>, mtime: SystemTime) -> Self {
        let (secs, subsec_nanos) = crate::archive::system_time_to_unix_parts(mtime);
        self.replace_raw(id, data, secs, u64::from(subsec_nanos))
    }

    /// Queue an in-place content replacement with raw Unix seconds and
    /// nanoseconds. The restrictions of [`Self::replace`] apply.
    #[must_use]
    pub fn replace_raw(
        mut self,
        id: EntryId,
        data: impl Into<Vec<u8>>,
        mtime: u32,
        mtime_ns: u64,
    ) -> Self {
        self.ops.push(EditOp::Replace {
            id,
            data: data.into(),
            mtime,
            mtime_ns,
        });
        self
    }

    /// Queue an archive-comment replacement; empty bytes remove the
    /// existing comment (like `rar c`).
    #[must_use]
    pub fn set_comment(mut self, comment: impl Into<Vec<u8>>) -> Self {
        self.ops.push(EditOp::SetComment {
            comment: comment.into(),
        });
        self
    }

    /// Queue a per-member comment change for the member identified by `id`
    /// (RAR 3.x/4.x); empty bytes remove the member's comment.
    #[must_use]
    pub fn set_member_comment(mut self, id: EntryId, comment: impl Into<Vec<u8>>) -> Self {
        self.ops.push(EditOp::SetMemberComment {
            id,
            comment: comment.into(),
        });
        self
    }

    /// Queue an inline recovery-record rebuild at `percent` (like `rar rr`),
    /// or remove the record when `percent` is 0.
    #[must_use]
    pub fn set_recovery(mut self, percent: u8) -> Self {
        self.ops.push(EditOp::SetRecovery { percent });
        self
    }

    /// Queue an inline recovery-record rebuild of exactly `count` parity
    /// sectors (a legacy RAR4 record's native unit, like `-rr<N>`). Mutually
    /// exclusive with [`Self::set_recovery`]; RAR5 records are sized by
    /// percent only and reject it.
    #[must_use]
    pub fn set_recovery_sectors(mut self, count: u32) -> Self {
        self.ops.push(EditOp::SetRecoverySectors { count });
        self
    }

    /// Save the original name and creation time of a RAR5/RAR7 archive,
    /// or remove the record when `enabled` is false. Only one origin update
    /// is allowed per plan, including updates supplied via [`EditOptions`].
    #[must_use]
    pub fn set_archive_origin(mut self, enabled: bool) -> Self {
        self.ops.push(EditOp::SetArchiveOrigin {
            enabled,
            time: None,
        });
        self
    }

    /// Like [`Self::set_archive_origin`], storing an explicit creation time.
    #[must_use]
    pub fn set_archive_origin_with_time(mut self, enabled: bool, time: SystemTime) -> Self {
        self.ops.push(EditOp::SetArchiveOrigin {
            enabled,
            time: Some(time),
        });
        self
    }

    /// Number of queued operations.
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    /// Whether the plan holds no operations.
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// The queued operations in order.
    pub fn ops(&self) -> &[EditOp] {
        &self.ops
    }
}

/// Counts from a successfully applied [`EditPlan`]. Check the `Result` of
/// [`ArchiveEditor::apply`] for success, not the counts or [`Self::is_ok`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct EditReport {
    deleted: usize,
    renamed: usize,
    applied_ops: usize,
}

impl EditReport {
    /// Number of operations in the successfully applied plan, including an
    /// archive-origin operation supplied through [`EditOptions`]. Repeated
    /// operations count separately even when merged during the rewrite;
    /// implicit effects such as renaming descendants do not add operations.
    /// This is not a count of changed members or a comparison of contents.
    pub const fn applied_ops(&self) -> usize {
        self.applied_ops
    }

    /// Number of members deleted.
    pub const fn deleted(&self) -> usize {
        self.deleted
    }

    /// Explicit rename count, excluding implicit descendant renames. For
    /// header-only edits of RAR4 volume sets, this instead counts distinct
    /// matched names, including expanded descendants.
    pub const fn renamed(&self) -> usize {
        self.renamed
    }

    /// Whether [`Self::count`] is zero. Other operations, such as replacement
    /// or comment changes, can still contribute to [`Self::applied_ops`].
    pub const fn is_empty(&self) -> bool {
        self.deleted == 0 && self.renamed == 0
    }

    /// Sum of [`Self::deleted`] and [`Self::renamed`], not a plan length.
    pub const fn count(&self) -> usize {
        self.deleted + self.renamed
    }

    /// Always `true`, including on a default report. Retained for compatibility;
    /// use the `Result` returned by [`ArchiveEditor::apply`] or
    /// [`ArchiveEditor::apply_with`] to detect failure.
    pub const fn is_ok(&self) -> bool {
        true
    }
}

impl ArchiveEditor {
    /// Apply the plan in one rewrite. On success the catalog reflects the
    /// result and **all** previous IDs are stale, even for metadata-only
    /// plans. Deleting every member removes the archive and clears the catalog.
    ///
    /// # Errors
    ///
    /// - Validation and staging errors before commit leave the original files
    ///   and IDs intact. Locked archives reject edits with [`RarError::ArchiveLocked`].
    /// - If a multi-file commit fails, rollback can itself fail, leaving a
    ///   journal for recovery.
    /// - After commit, refreshing the catalog or rebuilding recovery volumes
    ///   can still fail. Such an error does **not** undo the installed changes.
    ///
    /// Use [`Self::apply_detailed`] to distinguish installation states.
    /// If commit may have started,
    /// discard the editor and its IDs, inspect the files and reopen the archive
    /// if present before deciding whether to retry.
    pub fn apply(&mut self, plan: EditPlan) -> RarResult<EditReport> {
        self.apply_with(plan, EditOptions::default())
    }

    /// Like [`Self::apply`], with per-run options and the same commit, error
    /// and ID semantics. An archive-origin update in [`EditOptions`] is
    /// appended as one [`EditOp::SetArchiveOrigin`] for compatibility. If the
    /// plan already has one, this returns [`RarError::InvalidOption`].
    pub fn apply_with(&mut self, plan: EditPlan, options: EditOptions) -> RarResult<EditReport> {
        self.apply_detailed(plan, options)
            .map_err(EditFailure::into_error)
    }

    /// Apply once and retain the primary archive's installation state on error.
    /// After an uncertain or committed failure discard this editor and its IDs;
    /// inspect the archive before reopening. Never blindly replay the plan.
    pub fn apply_detailed(
        &mut self,
        plan: EditPlan,
        options: EditOptions,
    ) -> Result<EditReport, EditFailure> {
        self.archive.edit_commit = EditCommitState::NotStarted;
        self.run_edit(plan, &options, false)
            .map_err(|error| EditFailure {
                state: self.archive.edit_commit,
                error,
            })
    }

    /// Check the plan with default options without staging, committing or
    /// invalidating IDs. See [`Self::validate_with`] for limits.
    pub fn validate(&mut self, plan: &EditPlan) -> RarResult<()> {
        self.validate_with(plan, &EditOptions::default())
    }

    /// Resolve IDs and run format-specific planning checks (including locks,
    /// operation conflicts and RAR5 replacement password policy). May read
    /// headers and derive keys. Does not decode all payloads, test output
    /// access, reserve files or guarantee success. Apply checks again.
    pub fn validate_with(&mut self, plan: &EditPlan, options: &EditOptions) -> RarResult<()> {
        // Planning needs replacement membership and timestamps, never the
        // plaintext bytes. Do not duplicate large replacement buffers.
        let ops = plan
            .ops
            .iter()
            .map(|op| match op {
                EditOp::Replace {
                    id,
                    mtime,
                    mtime_ns,
                    ..
                } => EditOp::Replace {
                    id: *id,
                    mtime: *mtime,
                    mtime_ns: *mtime_ns,
                    data: Vec::new(),
                },
                other => other.clone(),
            })
            .collect();
        self.run_edit(EditPlan { ops }, options, true).map(|_| ())
    }

    fn run_edit(
        &mut self,
        mut plan: EditPlan,
        options: &EditOptions,
        validate_only: bool,
    ) -> RarResult<EditReport> {
        if options.archive_origin.is_some()
            && plan
                .ops
                .iter()
                .any(|op| matches!(op, EditOp::SetArchiveOrigin { .. }))
        {
            return Err(RarError::invalid_option(
                "archive origin was requested both on the edit plan and in EditOptions",
            ));
        } else if let Some((enabled, time)) = options.archive_origin {
            plan.ops.push(EditOp::SetArchiveOrigin { enabled, time });
        }

        let previous_cancel = options.cancel.as_ref().map(|token| {
            let previous = self.archive.cancel.clone();
            self.archive.cancel = Some(token.clone());
            previous
        });
        let previous_progress = self.archive.progress.take();
        let previous_progress_member = self.archive.progress_member;
        if options.progress.is_installed() {
            let slot = options.progress.clone();
            self.archive.progress_member = 0;
            self.archive.progress =
                Some(ProgressHandle::new(Some(Box::new(move |done, total| {
                    slot.with(|callback| callback(done, total));
                }))));
        }
        let applied_ops = plan.len();
        let result = self
            .archive
            .check_cancel()
            .and_then(|()| self.apply_inner(plan, options, validate_only));
        self.archive.progress = previous_progress;
        self.archive.progress_member = previous_progress_member;
        if let Some(previous) = previous_cancel {
            self.archive.cancel = previous;
        }
        let summary = result?;
        if !validate_only {
            self.archive.reset_catalog_token()?;
        }
        Ok(EditReport {
            deleted: summary.deleted,
            renamed: summary.renamed,
            applied_ops,
        })
    }

    fn apply_inner(
        &mut self,
        plan: EditPlan,
        options: &EditOptions,
        validate_only: bool,
    ) -> RarResult<EditSummary> {
        if self.archive.is_rar15_to40() {
            return self.apply_rar4(&plan, validate_only);
        }
        if self.archive.is_rar13() {
            // RAR 1.3/1.4 has no editor: the fixed-width headers are not
            // RAR5 blocks, so every rewrite path would misparse them.
            return Err(RarError::unsupported(
                "editing RAR 1.3/1.4 archives is not supported",
            ));
        }
        let mut edit = self.resolve_rar5(plan)?;
        edit.allow_replacement_password_change = options.allow_replacement_password_change;
        self.archive.edit_plan(edit, validate_only)
    }

    /// Resolve every ID before I/O. Renames stay ordered for directory
    /// expansion; repeated versions and replacements keep the last value.
    fn resolve_rar5(&self, plan: EditPlan) -> RarResult<ResolvedEdit> {
        let mut edit = ResolvedEdit::default();
        for op in plan.ops {
            match op {
                EditOp::Delete { id } => edit.deletes.push(self.resolve_id(id)?),
                EditOp::Rename { id, new_name } => {
                    edit.renames.push((self.resolve_id(id)?, new_name))
                }
                EditOp::SetFileVersion { id, version } => {
                    edit.versions.insert(self.resolve_id(id)?, version);
                }
                EditOp::Replace {
                    id,
                    data,
                    mtime,
                    mtime_ns,
                } => {
                    let idx = self.resolve_id(id)?;
                    edit.replacements.insert(
                        idx,
                        Replacement {
                            data,
                            mtime,
                            mtime_ns,
                        },
                    );
                }
                EditOp::SetComment { comment: bytes } => {
                    if edit.archive.comment.replace(bytes).is_some() {
                        return Err(RarError::invalid_option(
                            "an edit plan can carry only one comment change",
                        ));
                    }
                }
                EditOp::SetMemberComment { .. } => {
                    return Err(RarError::unsupported(
                        "per-member comments are only supported for RAR 1.5-4.x archives",
                    ));
                }
                EditOp::SetRecovery { percent } => {
                    if edit.archive.force_rr.replace(percent).is_some() {
                        return Err(RarError::invalid_option(
                            "an edit plan can carry only one recovery-record change",
                        ));
                    }
                }
                EditOp::SetRecoverySectors { .. } => {
                    // Parity sectors are the legacy RAR4 record's native unit;
                    // a RAR5 record is sized by percent, so an exact count
                    // would otherwise be dropped silently.
                    return Err(RarError::invalid_option(
                        "an exact recovery-sector count is a legacy RAR4 option; a RAR5 recovery record is sized by percent",
                    ));
                }
                EditOp::SetArchiveOrigin { enabled, time } => {
                    if edit.archive.origin.is_some() {
                        return Err(RarError::invalid_option(
                            "an edit plan can carry only one archive-origin change",
                        ));
                    }
                    edit.archive.origin = Some(if enabled {
                        OriginChange::Save(time)
                    } else {
                        OriginChange::Remove
                    });
                }
            }
        }
        Ok(edit)
    }

    /// Apply an [`EditPlan`] to a RAR 1.5–4.x archive.
    fn apply_rar4(&mut self, plan: &EditPlan, validate_only: bool) -> RarResult<EditSummary> {
        let mut force_rr: Option<u8> = None;
        let mut force_sectors: Option<u32> = None;
        let mut comment: Option<Vec<u8>> = None;
        let mut deletes: Vec<usize> = Vec::with_capacity(plan.ops().len());
        let mut renames: Vec<(usize, String)> = Vec::with_capacity(plan.ops().len());
        let mut member_comments: Vec<(usize, Option<Vec<u8>>)> = Vec::new();
        for op in plan.ops() {
            match op {
                EditOp::Delete { id } => deletes.push(self.resolve_id(*id)?),
                EditOp::Rename { id, new_name } => {
                    // Resolve against the catalog like the RAR5 path: a
                    // stale ID fails the whole plan before any rewrite.
                    renames.push((self.resolve_id(*id)?, new_name.clone()));
                }
                EditOp::SetFileVersion { .. } => {
                    // RAR 1.5–4.x has no VERSION extra record: WinRAR keeps
                    // versions in the member name there.
                    return Err(RarError::unsupported(
                        "file versions are only supported for RAR5 archives; RAR 1.5-4.x keeps ;N in the name",
                    ));
                }
                EditOp::Replace { .. } => {
                    return Err(RarError::unsupported(
                        "in-place member replacement is only supported for RAR5 archives",
                    ));
                }
                EditOp::SetComment { comment: bytes } => {
                    if comment.is_some() {
                        return Err(RarError::invalid_option(
                            "an edit plan can carry only one comment change",
                        ));
                    }
                    comment = Some(bytes.clone());
                }
                EditOp::SetMemberComment { id, comment: bytes } => {
                    // Empty bytes clear the member's comment; both the
                    // non-solid rebuild and the solid repack honour the
                    // override (see `edit_rar4`).
                    let idx = self.resolve_id(*id)?;
                    let value = if bytes.is_empty() {
                        None
                    } else {
                        Some(bytes.clone())
                    };
                    member_comments.push((idx, value));
                }
                EditOp::SetRecovery { percent } => {
                    if force_rr.is_some() || force_sectors.is_some() {
                        return Err(RarError::invalid_option(
                            "an edit plan can carry only one recovery-record change",
                        ));
                    }
                    // 0% removes the record (same semantics as RAR5).
                    force_rr = Some(*percent);
                }
                EditOp::SetRecoverySectors { count } => {
                    if force_rr.is_some() || force_sectors.is_some() {
                        return Err(RarError::invalid_option(
                            "an edit plan can carry only one recovery-record change",
                        ));
                    }
                    force_sectors = Some(*count);
                }
                EditOp::SetArchiveOrigin { .. } => {
                    return Err(RarError::unsupported(
                        "archive-origin metadata (-ams) is only supported for RAR5 archives",
                    ));
                }
            }
        }
        if deletes.is_empty()
            && renames.is_empty()
            && comment.is_none()
            && force_rr.is_none()
            && force_sectors.is_none()
            && member_comments.is_empty()
        {
            return Err(RarError::format("no members to edit"));
        }
        crate::archive::edit::rar4::edit_rar4_with_mode(
            &mut self.archive,
            &deletes,
            &renames,
            comment.as_deref(),
            force_rr,
            force_sectors,
            &member_comments,
            validate_only,
        )
    }

    /// Delete exactly the listed members and return the number deleted.
    /// Deleting a directory does not delete its children. Deleting every
    /// member removes the archive. See [`Self::apply`] for error and ID
    /// semantics.
    pub fn delete_entries(&mut self, ids: &[EntryId]) -> RarResult<usize> {
        let mut plan = EditPlan::new();
        for &id in ids {
            plan = plan.delete(id);
        }
        Ok(self.apply(plan)?.deleted)
    }

    /// Rename members and return [`EditReport::renamed`]. Directory renames
    /// extend to descendants. Duplicate destination names are allowed. See
    /// [`Self::apply`] for error and ID semantics.
    pub fn rename_entries(&mut self, renames: &[(EntryId, String)]) -> RarResult<usize> {
        let mut plan = EditPlan::new();
        for (id, new_name) in renames {
            plan = plan.rename(*id, new_name.clone());
        }
        Ok(self.apply(plan)?.renamed)
    }

    /// Whether the archive already carries the lock flag.
    pub fn is_locked(&mut self) -> RarResult<bool> {
        self.archive.is_locked()
    }

    /// Set the archive lock flag. This is irreversible and does not issue a
    /// new catalog generation. RAR4 volume sets lock the first volume; RAR5
    /// volume sets return [`RarError::Unsupported`]. Locked archives reject
    /// edits with [`RarError::ArchiveLocked`].
    pub fn lock(&mut self) -> RarResult<()> {
        if self.archive.is_rar15_to40() {
            // RAR4 lock: patch the fixed-width main header (ADR 0005 stage A).
            return crate::archive::edit::rar4::lock_archive(&self.archive);
        }
        if self.archive.is_rar13() {
            return Err(RarError::unsupported(
                "locking RAR 1.3/1.4 archives is not supported",
            ));
        }
        self.archive.lock()
    }

    fn resolve_id(&self, id: EntryId) -> RarResult<usize> {
        self.archive.entries.resolve(id)
    }
}
