//! Scope one editor invocation, including cancellation and catalog publication.

use super::resolve::ResolvedPlan;
use super::{ArchiveEditor, EditOp, EditOptions, EditPlan, EditReport};
use crate::archive::edit::{EditMode, rar4, rar5};
use crate::error::RarResult;
use crate::hooks::{CancelToken, ProgressHandle};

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

impl ArchiveEditor {
    pub(super) fn run_edit(
        &mut self,
        request: EditRequest<'_>,
        options: &EditOptions,
    ) -> RarResult<EditReport> {
        let (mode, mut plan) = request.into_plan();
        plan.merge_origin(options)?;
        let applied_ops = plan.len();
        let scope = EditScope::enter(self, options);
        let editor = &mut *scope.editor;
        editor.archive.check_cancel()?;
        let summary = match editor.resolve_plan(plan, options)? {
            ResolvedPlan::Legacy(edit) => rar4::edit_plan(&mut editor.archive, edit, mode)?,
            ResolvedPlan::Modern(edit) => rar5::edit_plan(&mut editor.archive, edit, mode)?,
        };
        if mode == EditMode::Apply {
            editor.archive.reset_catalog_token()?;
        }
        Ok(EditReport {
            deleted: summary.deleted,
            renamed: summary.renamed,
            applied_ops,
        })
    }
}

/// Restore open-time hooks on every exit, including early resolution failures.
struct EditScope<'a> {
    editor: &'a mut ArchiveEditor,
    cancel: Option<CancelToken>,
    progress: Option<ProgressHandle>,
    progress_member: usize,
}

impl<'a> EditScope<'a> {
    fn enter(editor: &'a mut ArchiveEditor, options: &EditOptions) -> Self {
        let archive = &mut editor.archive;
        let cancel = archive.cancel.clone();
        if let Some(token) = &options.cancel {
            archive.cancel = Some(token.clone());
        }
        let progress = archive.progress.take();
        let progress_member = archive.progress_member;
        if options.progress.is_installed() {
            let slot = options.progress.clone();
            archive.progress_member = 0;
            archive.progress = Some(ProgressHandle::new(Some(Box::new(move |done, total| {
                slot.with(|callback| callback(done, total));
            }))));
        }
        Self {
            editor,
            cancel,
            progress,
            progress_member,
        }
    }
}

impl Drop for EditScope<'_> {
    fn drop(&mut self) {
        let archive = &mut self.editor.archive;
        archive.cancel = self.cancel.take();
        archive.progress = self.progress.take();
        archive.progress_member = self.progress_member;
    }
}
