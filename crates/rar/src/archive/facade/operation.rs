//! Per-call overrides on a reusable reader or editor. Writer hooks instead
//! belong to the writer's entire session.

use super::{ArchiveEditor, ArchiveReader, EditOptions};
use crate::archive::RarArchive;
use crate::error::RarResult;
use crate::hooks::{CancelToken, ProgressHandle};
use crate::options::{DecodeSpec, ExtractOptions, ReadOptions};

/// Keep the role available for catalog lookups while its hooks are scoped.
pub(super) trait OperationTarget {
    fn archive_mut(&mut self) -> &mut RarArchive;
}

struct OperationScope<'a, T: OperationTarget> {
    role: &'a mut T,
    // No override leaves the session token untouched; an override can also
    // replace an absent token, in which case Drop must restore None.
    previous_cancel: Option<Option<CancelToken>>,
    previous_progress: Option<(Option<ProgressHandle>, usize)>,
}

impl<'a, T: OperationTarget> OperationScope<'a, T> {
    fn enter(role: &'a mut T, cancel: Option<CancelToken>) -> Self {
        let previous_cancel = cancel.map(|token| role.archive_mut().cancel.replace(token));
        Self {
            role,
            previous_cancel,
            previous_progress: None,
        }
    }
}

impl<T: OperationTarget> Drop for OperationScope<'_, T> {
    fn drop(&mut self) {
        let archive = self.role.archive_mut();
        if let Some(previous) = self.previous_cancel.take() {
            archive.cancel = previous;
        }
        if let Some((progress, member)) = self.previous_progress.take() {
            archive.progress = progress;
            archive.progress_member = member;
        }
    }
}

impl ArchiveReader {
    // Read and extraction progress travels with the decode options, not
    // through the session's write tracker.
    pub(super) fn with_read_operation<R>(
        &mut self,
        options: ReadOptions,
        run: impl FnOnce(&mut Self, &DecodeSpec) -> RarResult<R>,
    ) -> RarResult<R> {
        options.validate()?;
        let spec = DecodeSpec::from_read_options(&options);
        let scope = OperationScope::enter(self, options.cancel_token());
        run(scope.role, &spec)
    }

    pub(super) fn with_extract_operation<R>(
        &mut self,
        options: ExtractOptions,
        run: impl FnOnce(&mut Self, ExtractOptions) -> RarResult<R>,
    ) -> RarResult<R> {
        options.validate()?;
        let scope = OperationScope::enter(self, options.cancel_token());
        run(scope.role, options)
    }
}

impl ArchiveEditor {
    pub(super) fn with_edit_operation<R>(
        &mut self,
        options: &EditOptions,
        run: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let mut scope = OperationScope::enter(self, options.cancel.clone());
        let archive = scope.role.archive_mut();
        // An edit has its own write tracker, even when progress is disabled.
        scope.previous_progress = Some((
            archive.progress.take(),
            std::mem::take(&mut archive.progress_member),
        ));
        if options.progress.is_installed() {
            let slot = options.progress.clone();
            archive.set_progress_callback(Some(Box::new(move |done, total| {
                slot.with(|callback| callback(done, total));
            })));
        }
        run(scope.role)
    }
}
