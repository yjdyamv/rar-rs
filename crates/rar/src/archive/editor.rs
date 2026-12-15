//! Typed, mutation-capable archive API built on the legacy `RarArchive`
//! facade and its index-based rewrite core.
//!
//! [`ArchiveEditor`] exposes a duplicate-safe entry catalog (the same ID
//! scheme as the read-only role) plus structural edits — delete and rename —
//! addressed by catalog ID instead of member name.
//!
//! Transaction model: every edit performs one atomic rewrite of the archive
//! file (staged in a sibling file, moved over the original only on success),
//! exactly like the legacy name-based operations. A failed rewrite leaves
//! the original untouched. After a *successful* edit the catalog is
//! re-scanned and its generation changes, so every ID issued before the
//! edit becomes stale ([`crate::RarError::StaleEntryId`]).
//!
//! An [`EditPlan`] combines several delete/rename/comment/recovery changes
//! in one rewrite; the single-op convenience methods (`delete_entries`,
//! `rename_entries`) are thin wrappers around it.

use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::SystemTime;

use super::ArchiveEntry;
use super::RarArchive;
use super::entries::{Entries, Entry, EntryId, EntryMatches};
use super::metadata::{ArchiveHealth, ArchiveInfo};
use super::open_options::{OpenOptions, ScanStrategy};
use crate::error::{RarError, RarResult};
use crate::options::CancelToken;

type EditProgressSlot = Arc<Mutex<Option<Box<dyn FnMut(u64, u64) + Send>>>>;

/// Options for [`ArchiveEditor::apply_with`].
///
/// The default [`ArchiveEditor::apply`] path uses these defaults: no extra
/// per-run cancellation (an [`OpenOptions::with_cancel`] token installed at
/// open time still applies), no progress callback and no archive-origin
/// update.
#[derive(Clone, Default)]
pub struct EditOptions {
    pub(crate) cancel: Option<CancelToken>,
    pub(crate) progress: Option<EditProgressSlot>,
    pub(crate) archive_origin: Option<(bool, Option<SystemTime>)>,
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
    pub fn with_progress(mut self, progress: impl FnMut(u64, u64) + Send + 'static) -> Self {
        self.progress = Some(Arc::new(Mutex::new(Some(Box::new(progress)))));
        self
    }

    /// Save the archive's original name and creation time (`-ams`) on this
    /// rewrite, or drop the existing record when `enabled` is false.
    #[must_use]
    pub fn archive_origin(mut self, enabled: bool) -> Self {
        self.archive_origin = Some((enabled, None));
        self
    }

    /// Like [`Self::archive_origin`], storing an explicit creation time.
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
            .field("cancel", &self.cancel.is_some())
            .field("progress", &self.progress.is_some())
            .finish()
    }
}

impl EditOptions {
    /// Whether `other` carries the same edit policy as `self`.
    pub fn same_policy_as(&self, other: &Self) -> bool {
        self == other
    }
}

impl PartialEq for EditOptions {
    fn eq(&self, other: &Self) -> bool {
        self.archive_origin == other.archive_origin
    }
}

impl Eq for EditOptions {}

/// Mutable archive role with duplicate-safe entry identities.
///
/// This type wraps the existing `RarArchive` implementation but exposes
/// only catalog listing and ID-based structural edits. Open the archive,
/// resolve members to [`EntryId`]s through the catalog, then delete or
/// rename them; IDs issued before an edit fail with
/// [`RarError::StaleEntryId`] afterwards.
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
        let (password, scan_strategy, max_kdf_strength, cancel) = options.into_parts();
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

    /// The container family when the scan stopped before the archive's
    /// declared end, i.e. the file is cut. `d`/`rn` still rewrite the
    /// archive — the result is valid — but official reports the truncation
    /// and exits 1, so the CLI needs the family to word the notice.
    pub fn truncated_family(&self) -> Option<crate::detect::ArchiveFamily> {
        self.archive
            .read_ctx()
            .catalog_truncated
            .then_some(self.archive.family)
    }

    /// Resolve an entry ID to metadata.
    ///
    /// Returns [`RarError::StaleEntryId`] when the ID came from another
    /// reader/editor, or was issued before the last successful edit.
    pub fn entry(&self, id: EntryId) -> RarResult<Entry<'_>> {
        let index = self.resolve_id(id)?;
        Ok(Entry::new(id, &self.archive.entries[index]))
    }

    /// Cheap scan snapshot of this archive; reading it performs no I/O.
    pub fn info(&self) -> ArchiveInfo {
        let ctx = self.archive.read_ctx();
        ArchiveInfo {
            family: self.archive.family,
            version: self.archive.container_version(),
            solid: self.archive.archive_solid
                || self
                    .archive
                    .entries
                    .iter()
                    .any(|entry| entry.header.comp_solid),
            volume_set: ctx.volume_set,
            new_numbering: ctx.legacy.new_numbering,
            headers_encrypted: self.archive.headers_encrypted(),
            quick_open: ctx.quick_open_present,
            health: ArchiveHealth {
                salvage_damaged: ctx.salvage_damaged,
                catalog_truncated: ctx.catalog_truncated,
                main_header_damaged: ctx.main_header_damaged,
                end_header_damaged: ctx.end_header_damaged,
                any_member_damaged: self.archive.entries.iter().any(ArchiveEntry::damaged),
                truncated_service: ctx.truncated_service.clone(),
            },
        }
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

    /// Whether member `id` can be replaced in place (see [`EditPlan::replace`]):
    /// false for a directory member or a non-RAR5 archive. A solid chain
    /// member is replaceable (its chain is repacked in place); multi-volume
    /// archives are rejected by the rewrite itself.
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

/// One structural edit in an [`EditPlan`].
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
    /// Mark the member identified by the ID as an old file version (WinRAR
    /// `-ver`): its RAR5 header gets a VERSION extra record with this number.
    /// RAR 1.5–4.x has no such record and rejects the op.
    SetFileVersion {
        /// Member to mark.
        id: EntryId,
        /// Version number stored in the VERSION extra record.
        version: u64,
    },
    /// Replace the member's content in place (`Vec<u8>` plaintext, mtime
    /// seconds, mtime nanoseconds), like WinRAR's `u`/`f`: the member keeps
    /// its slot and name and its header is rebuilt with the new size and
    /// CRC. RAR5 only and single-volume; a member of a solid chain is
    /// repacked together with its chain.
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
    /// Replace the archive comment (like `rar c`); empty bytes remove the
    /// existing comment. Only valid on single-volume archives.
    SetComment {
        /// New comment bytes; empty removes the existing comment.
        comment: Vec<u8>,
    },
    /// Set or clear the per-member (file) comment of the member identified by
    /// the ID (like `rar cf`). Empty bytes remove the member's existing
    /// comment. RAR 3.x/4.x only: the comment is a `CMT` sub-block carrying
    /// the member bit in its attributes, placed after the member data (RAR
    /// 1.5–2.9 nested it in the header instead).
    SetMemberComment {
        /// Member whose comment changes.
        id: EntryId,
        /// New comment bytes; empty removes the existing comment.
        comment: Vec<u8>,
    },
    /// Rebuild the inline recovery record protecting this percent of the
    /// archive (like `rar rr`; on RAR5 the strength is capped at 100). Only
    /// valid on single-volume archives. Without this op the record is rebuilt
    /// at its original percentage when the archive had one.
    SetRecovery {
        /// Percentage of the protected prefix covered by parity (1–100).
        percent: u8,
    },
    /// Rebuild the inline recovery record with exactly this many parity
    /// sectors (like a legacy RAR4 `-rr<N>`; the record's native unit).
    /// Mutually exclusive with [`EditOp::SetRecovery`], and rejected for the
    /// formats whose record is sized by percent only (RAR5).
    SetRecoverySectors {
        /// Number of 512-byte parity sectors.
        count: u32,
    },
    /// Save the archive's original name and creation time (`-ams`) in the
    /// main header, or drop the existing record when `enabled` is false.
    /// Supported for RAR5 archives; RAR 1.5–4.x rejects it explicitly.
    SetArchiveOrigin {
        /// Whether to write the record (`false` strips any existing one).
        enabled: bool,
        /// Explicit creation time; `None` uses the current time.
        time: Option<SystemTime>,
    },
}

/// A sequence of structural edits applied to an [`ArchiveEditor`] in one
/// atomic rewrite transaction.
///
/// Ops are validated against the catalog before anything is written: stale
/// IDs, renaming a member the same plan deletes, and renaming a member of
/// a solid chain that also loses a member are all rejected up front, so a
/// failed [`ArchiveEditor::apply`] leaves every original file untouched.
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

    /// Queue an old-version marking of the member identified by `id`
    /// (WinRAR `-ver`): its RAR5 header records this version number. RAR
    /// 1.5–4.x keeps versions in the member name instead, so the legacy
    /// editor rejects the op.
    #[must_use]
    pub fn set_file_version(mut self, id: EntryId, version: u64) -> Self {
        self.ops.push(EditOp::SetFileVersion { id, version });
        self
    }

    /// Queue an in-place content replacement of the member identified by
    /// `id` (like WinRAR's `u`/`f`): the member keeps its slot and name, its
    /// header is rebuilt from the new `data`, the `mtime` stamp, and a fresh
    /// CRC. RAR5 single-volume only; a solid-chain member is repacked with its
    /// chain (see [`ArchiveEditor::member_is_replaceable`]).
    ///
    /// `mtime` is a [`SystemTime`], the common case; use
    /// [`Self::replace_raw`] when raw RAR timestamp fields are already at hand.
    #[must_use]
    pub fn replace(self, id: EntryId, data: impl Into<Vec<u8>>, mtime: SystemTime) -> Self {
        let (secs, subsec_nanos) = super::system_time_to_unix_parts(mtime);
        self.replace_raw(id, data, secs, u64::from(subsec_nanos))
    }

    /// Queue an in-place content replacement with raw Unix seconds and
    /// nanoseconds (the exact fields stored in the RAR5 header).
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
    /// (like `rar cf`); empty bytes remove the member's comment.
    #[must_use]
    pub fn set_member_comment(mut self, id: EntryId, comment: impl Into<Vec<u8>>) -> Self {
        self.ops.push(EditOp::SetMemberComment {
            id,
            comment: comment.into(),
        });
        self
    }

    /// Queue an inline recovery-record rebuild at `percent` (like `rar rr`;
    /// on RAR5 the strength is capped at 100).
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

    /// Queue an archive-origin (`-ams`) update: save the archive's original
    /// name and creation time, or remove the record when `enabled` is false.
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

/// Outcome of one applied [`EditPlan`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct EditReport {
    deleted: usize,
    renamed: usize,
}

impl EditReport {
    /// Number of members deleted.
    pub const fn deleted(&self) -> usize {
        self.deleted
    }

    /// Number of members renamed (explicit rename ops; directory-expanded
    /// descendants are not counted).
    pub const fn renamed(&self) -> usize {
        self.renamed
    }

    /// Whether the plan deleted or renamed no members. Comment, recovery,
    /// replacement and file-version operations do not affect this count.
    pub const fn is_empty(&self) -> bool {
        self.deleted == 0 && self.renamed == 0
    }

    /// Total members affected by delete/rename operations in this report.
    pub const fn count(&self) -> usize {
        self.deleted + self.renamed
    }

    /// Whether the apply completed with no failure (an `EditReport` is only
    /// returned on a successful rewrite).
    pub const fn is_ok(&self) -> bool {
        true
    }
}

impl ArchiveEditor {
    /// Apply an [`EditPlan`] as one atomic rewrite transaction.
    ///
    /// All operations share a single staged rewrite that replaces the
    /// original only when every part succeeds, so a failed plan (a stale
    /// ID, a member both deleted and renamed, or a solid-chain conflict)
    /// leaves every original file — and the catalog generation — untouched.
    /// On success the catalog is re-scanned and the generation changes,
    /// making every previously issued ID stale.
    ///
    /// Locked archives fail with [`RarError::ArchiveLocked`] (any rewrite
    /// rewrites the main header, which refuses locked archives). RAR4
    /// archives route to the legacy-container editor (ADR 0005), which
    /// implements deletes (non-solid, plus solid chains through a
    /// whole-archive repack), renames, archive/member comments and recovery
    /// changes.
    pub fn apply(&mut self, plan: EditPlan) -> RarResult<EditReport> {
        self.apply_with(plan, EditOptions::default())
    }

    /// Apply an [`EditPlan`] with explicit cancellation, progress and
    /// archive-origin options.
    ///
    /// If `options` carries an archive-origin update, it is appended to the
    /// plan as [`EditOp::SetArchiveOrigin`]; a plan already containing that
    /// operation is rejected as ambiguous (`InvalidOption`).
    pub fn apply_with(
        &mut self,
        mut plan: EditPlan,
        options: EditOptions,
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
            self.archive.cancel = Some(token.clone().into_arc());
            previous
        });
        let previous_progress = self.archive.progress.take();
        let previous_progress_member = self.archive.progress_member;
        if let Some(slot) = options.progress {
            self.archive.progress_member = 0;
            self.archive.progress = Some(Arc::new(Mutex::new(
                crate::write_progress::ProgressTracker::new(Some(Box::new(move |done, total| {
                    let mut guard = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Some(callback) = guard.as_mut() {
                        callback(done, total);
                    }
                }))),
            )));
        }
        let result = self.apply_inner(&plan);
        self.archive.progress = previous_progress;
        self.archive.progress_member = previous_progress_member;
        if let Some(previous) = previous_cancel {
            self.archive.cancel = previous;
        }
        result
    }

    fn apply_inner(&mut self, plan: &EditPlan) -> RarResult<EditReport> {
        if self.archive.is_rar15_to40() {
            return self.apply_rar4(plan);
        }
        if self.archive.is_rar13() {
            // RAR 1.3/1.4 has no editor: the fixed-width headers are not
            // RAR5 blocks, so every rewrite path would misparse them.
            return Err(RarError::unsupported(
                "editing RAR 1.3/1.4 archives is not supported",
            ));
        }
        // Resolve every operation against the current catalog before any
        // rewrite starts; a stale ID fails the whole plan up front.
        let mut deletes = Vec::with_capacity(plan.ops.len());
        let mut renames = Vec::with_capacity(plan.ops.len());
        let mut versions = Vec::with_capacity(plan.ops.len());
        let mut comment: Option<Vec<u8>> = None;
        let mut force_rr: Option<u8> = None;
        let mut archive_origin: Option<(bool, Option<SystemTime>)> = None;
        let mut replacements: std::collections::HashMap<usize, super::transaction::Replacement> =
            std::collections::HashMap::new();
        for op in &plan.ops {
            match op {
                EditOp::Delete { id } => deletes.push(self.resolve_id(*id)?),
                EditOp::Rename { id, new_name } => {
                    renames.push((self.resolve_id(*id)?, new_name.clone()))
                }
                EditOp::SetFileVersion { id, version } => {
                    versions.push((self.resolve_id(*id)?, *version))
                }
                EditOp::Replace {
                    id,
                    data,
                    mtime,
                    mtime_ns,
                } => {
                    let idx = self.resolve_id(*id)?;
                    replacements.insert(
                        idx,
                        super::transaction::Replacement {
                            data: data.clone(),
                            mtime: *mtime,
                            mtime_ns: *mtime_ns,
                        },
                    );
                }
                EditOp::SetComment { comment: bytes } => {
                    if comment.is_some() {
                        return Err(RarError::invalid_option(
                            "an edit plan can carry only one comment change",
                        ));
                    }
                    comment = Some(bytes.clone());
                }
                EditOp::SetMemberComment { .. } => {
                    return Err(RarError::unsupported(
                        "per-member comments are only supported for RAR 1.5-4.x archives",
                    ));
                }
                EditOp::SetRecovery { percent } => {
                    if force_rr.is_some() {
                        return Err(RarError::invalid_option(
                            "an edit plan can carry only one recovery-record change",
                        ));
                    }
                    // 0% has no record to write, and the rewrite path has no
                    // "drop the record" state (an absent change means "carry
                    // the archive's own strength over"), so refuse instead of
                    // silently rebuilding a record at the format's floor.
                    if *percent == 0 {
                        return Err(RarError::invalid_option(
                            "a recovery record needs a percent of 1 or more",
                        ));
                    }
                    force_rr = Some(*percent);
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
                    if archive_origin.is_some() {
                        return Err(RarError::invalid_option(
                            "an edit plan can carry only one archive-origin change",
                        ));
                    }
                    archive_origin = Some((*enabled, *time));
                }
            }
        }
        if let Some((enabled, time)) = archive_origin {
            self.archive.ensure_write_ctx();
            let meta = &mut self.archive.write_ctx_mut().meta;
            meta.save_archive_metadata = enabled;
            meta.archive_metadata_time = time;
        }
        let summary = self.archive.edit_plan(
            &deletes,
            &renames,
            &versions,
            &replacements,
            force_rr,
            comment.as_deref(),
        )?;
        self.archive.reset_catalog_token()?;
        Ok(EditReport {
            deleted: summary.deleted,
            renamed: summary.renamed,
        })
    }

    /// Apply an [`EditPlan`] to a RAR 1.5–4.x archive (ADR 0005).
    ///
    /// Member deletes (`rar d`; solid chains through a whole-archive repack),
    /// renames (`rar rn` / `rar ch`), archive- and member-comment changes
    /// (`rar c` / `rar cf`) and recovery-record changes (`rar rr`) are
    /// implemented. A failed plan never touches the file.
    fn apply_rar4(&mut self, plan: &EditPlan) -> RarResult<EditReport> {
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
                    if *percent == 0 {
                        return Err(RarError::invalid_option(
                            "a recovery record needs a percent of 1 or more",
                        ));
                    }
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
        // One atomic rewrite carries every delete, rename, comment change
        // and recovery change.
        let summary = super::rar4_edit::edit_rar4(
            &mut self.archive,
            &deletes,
            &renames,
            comment.as_deref(),
            force_rr,
            force_sectors,
            &member_comments,
        )?;
        self.archive.reset_catalog_token()?;
        Ok(EditReport {
            deleted: summary.deleted,
            renamed: summary.renamed,
        })
    }

    /// Delete the members identified by `ids` (like `rar d`); returns the
    /// number deleted.
    ///
    /// Exactly the listed members are removed — a directory member does not
    /// pull in its children. Deleting every member erases the archive file,
    /// matching `rar d`/the legacy delete. On success every previously
    /// issued ID becomes stale; on failure the archive and the catalog
    /// generation are untouched. Locked archives fail with
    /// [`RarError::ArchiveLocked`].
    ///
    /// RAR4 (legacy-container) archives are supported on non-solid
    /// archives (ADR 0005 stage B): the member's FILE_HEAD + payload are
    /// dropped verbatim and the trailing NEWSUB recovery record is rebuilt
    /// over the new prefix. Deleting members of a solid RAR4 archive
    /// repacks the whole archive. Multi-volume and locked archives are
    /// refused; `-hp` archives are edited under the same header encryption
    /// (the password is required).
    pub fn delete_entries(&mut self, ids: &[EntryId]) -> RarResult<usize> {
        let mut plan = EditPlan::new();
        for &id in ids {
            plan = plan.delete(id);
        }
        Ok(self.apply(plan)?.deleted)
    }

    /// Rename the members identified by `ids` (like `rar rn`); returns the
    /// number renamed.
    ///
    /// A directory rename is expanded to its descendants, exactly like the
    /// legacy name-based rename. Renaming a member onto a name that another
    /// member already has is allowed (duplicate names are first-class). On
    /// success every previously issued ID becomes stale.
    ///
    /// RAR4 (legacy-container) archives are supported (ADR 0005 stage A):
    /// the FILE_HEAD is rebuilt with the new encoded name and its CRC16
    /// recomputed; member data is never recompressed. Renaming on a `-hp`
    /// archive rewrites the encrypted header with the archive password.
    /// Multi-volume sets are rewritten volume by volume; locked archives are
    /// refused.
    pub fn rename_entries(&mut self, renames: &[(EntryId, String)]) -> RarResult<usize> {
        let mut plan = EditPlan::new();
        for (id, new_name) in renames {
            plan = plan.rename(*id, new_name.clone());
        }
        Ok(self.apply(plan)?.renamed)
    }

    /// Lock the archive (like `rar k`): sets the `LOCKED` flag in the main
    /// archive header, making the archive read-only. Locking is
    /// irreversible. Multi-volume archives are refused with
    /// [`RarError::Unsupported`] (lock the first volume instead), matching
    /// the legacy method. Editing an already-locked archive fails with
    /// [`RarError::ArchiveLocked`] on the next [`Self::apply`].
    pub fn lock(&mut self) -> RarResult<()> {
        if self.archive.is_rar15_to40() {
            // RAR4 lock: patch the fixed-width main header (ADR 0005 stage A).
            return super::rar4_edit::lock_archive(&self.archive);
        }
        if self.archive.is_rar13() {
            return Err(RarError::unsupported(
                "locking RAR 1.3/1.4 archives is not supported",
            ));
        }
        self.archive.lock()
    }

    fn resolve_id(&self, id: EntryId) -> RarResult<usize> {
        id.resolve(&self.archive.entries, self.archive.catalog_token())
    }
}
