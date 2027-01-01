//! Scope one editor invocation, including cancellation and catalog publication.

use super::super::operation::OperationTarget;
use super::resolve::ResolvedPlan;
use super::{ArchiveEditor, EditOp, EditOptions, EditPlan, EditReport};
use crate::archive::RarArchive;
use crate::archive::edit::{EditMode, rar4, rar5};
use crate::error::RarResult;

/// Only an owned plan can be applied. A borrowed plan never transfers bytes.
pub(super) enum EditRequest<'a> {
    Validate(&'a EditPlan),
    Apply(EditPlan),
}

impl EditRequest<'_> {
    fn into_plan(self) -> (EditMode, EditPlan) {
        let plan = match self {
            Self::Apply(plan) => return (EditMode::Apply, plan),
            Self::Validate(plan) => plan,
        };
        // Planning uses replacement membership and timestamps, not plaintext.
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
        (EditMode::Validate, EditPlan { ops })
    }
}

/// Release the installation lock only after the format rescan and source
/// snapshot agree, including on early return or unwinding.
struct PublicationScope<'a>(&'a mut ArchiveEditor);

impl Drop for PublicationScope<'_> {
    fn drop(&mut self) {
        self.0.archive.edit_commit.end_publication();
    }
}

impl ArchiveEditor {
    // No member moves, so IDs stay live. Publish the new source snapshot
    // under the set's installation lock exactly as for a normal edit.
    pub(super) fn lock_legacy_volume_set(&mut self) -> RarResult<()> {
        use super::EditCommitState;
        self.archive.edit_commit.verify_sources()?;
        self.archive.edit_commit.state = EditCommitState::NotStarted;
        self.archive.edit_commit.begin_publication();
        let scope = PublicationScope(self);
        let archive = &mut scope.0.archive;
        let result = rar4::lock_volume_set(archive).and_then(|()| {
            if archive.edit_commit.state == EditCommitState::Committed {
                archive.stream = None;
                archive.edit_commit.refresh(&archive.volume_paths)?;
            }
            Ok(())
        });
        if result.is_err() && archive.edit_commit.state != EditCommitState::NotStarted {
            scope.0.requires_reopen = true;
            archive.entries = Default::default();
            archive.stream = None;
        }
        result
    }

    pub(super) fn run_edit(
        &mut self,
        request: EditRequest<'_>,
        options: &EditOptions,
    ) -> RarResult<EditReport> {
        self.ensure_usable()?;
        let (mode, mut plan) = request.into_plan();
        plan.merge_origin(options)?;
        let applied_ops = plan.len();
        self.with_edit_operation(options, |editor| {
            editor.archive.check_cancel()?;
            editor.archive.edit_commit.verify_sources()?;
            if mode == EditMode::Apply {
                editor.archive.edit_commit.begin_publication();
            }
            let scope = PublicationScope(editor);
            let editor = &mut *scope.0;
            let token = editor.archive.catalog_token();
            let summary = match editor.resolve_plan(plan, options)? {
                ResolvedPlan::Legacy(edit) => rar4::edit_plan(&mut editor.archive, edit, mode)?,
                ResolvedPlan::Modern(edit) => rar5::edit_plan(&mut editor.archive, edit, mode)?,
            };
            // A full rescan already rotated the token. Erasure and other
            // paths without a rescan still need to retire the old IDs.
            if mode == EditMode::Apply {
                if editor.archive.catalog_token() == token {
                    editor.archive.reset_catalog_token()?;
                }
                if editor.archive.entries.is_empty() && summary.deleted != 0 {
                    // No source remains to identify a later occupant of this path.
                    editor.requires_reopen = true;
                    editor.archive.stream = None;
                } else {
                    editor
                        .archive
                        .edit_commit
                        .refresh(&editor.archive.volume_paths)?;
                }
            }
            Ok(EditReport {
                deleted: summary.deleted,
                renamed: summary.renamed,
                applied_ops,
            })
        })
    }
}

impl OperationTarget for ArchiveEditor {
    fn archive_mut(&mut self) -> &mut RarArchive {
        &mut self.archive
    }
}
