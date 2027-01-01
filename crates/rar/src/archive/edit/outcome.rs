//! Track installation of the primary archive, not writes to temporary files.

use std::path::{Path, PathBuf};

use super::source::EditSourceSnapshot;
use crate::error::{RarError, RarResult};
use crate::fs::atomic::{commit_files_locked, parent_dir, with_commit_lock};
use crate::fs::volume::volume_base_of;

/// What is known about the primary archive after a failed edit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum EditCommitState {
    /// This edit never attempted installation. Validation or staging failed.
    #[default]
    NotStarted,
    /// Installation returned an error. Rollback may have succeeded or a
    /// journal may need recovery. Inspect the files before retrying.
    Uncertain,
    /// Installation succeeded but subsequent work (e.g. refreshing the
    /// catalog or source snapshot) failed. Do not replay.
    Committed,
}

#[derive(Default)]
pub(crate) struct EditCommit {
    pub(crate) state: EditCommitState,
    inputs: EditSourceSnapshot,
}

impl EditCommit {
    pub(crate) fn refresh(&mut self, paths: &[PathBuf]) -> RarResult<()> {
        self.inputs = EditSourceSnapshot::capture(paths)?;
        Ok(())
    }

    pub(crate) fn check_sources(&mut self) -> RarResult<()> {
        self.inputs.begin_attempt()
    }

    pub(crate) fn verify_sources(&self) -> RarResult<()> {
        self.inputs.verify()
    }

    pub(crate) fn install<T>(
        &mut self,
        path: &Path,
        f: impl FnOnce() -> RarResult<T>,
    ) -> RarResult<T> {
        with_commit_lock(&parent_dir(path), &volume_base_of(path), || {
            self.install_locked(f)
        })
    }

    pub(crate) fn install_set(
        &mut self,
        parent: &Path,
        base: &str,
        install: &[(PathBuf, PathBuf)],
        retire: &[PathBuf],
    ) -> RarResult<()> {
        with_commit_lock(parent, base, || {
            self.install_locked(|| commit_files_locked(parent, base, install, retire))
        })
    }

    fn install_locked<T>(&mut self, f: impl FnOnce() -> RarResult<T>) -> RarResult<T> {
        self.verify_sources()?;
        self.state = EditCommitState::Uncertain;
        let value = f()?;
        self.state = EditCommitState::Committed;
        Ok(value)
    }
}

/// An edit failure with the installation state captured at the error boundary.
#[derive(Debug)]
pub struct EditFailure {
    pub(crate) state: EditCommitState,
    pub(crate) error: RarError,
}

impl EditFailure {
    /// Whether the primary archive was installed or removed by this edit.
    pub fn state(&self) -> EditCommitState {
        self.state
    }

    /// The original error, including its error code and any context.
    pub fn error(&self) -> &RarError {
        &self.error
    }

    /// Discard installation state and recover the original error.
    pub fn into_error(self) -> RarError {
        self.error
    }
}

impl std::fmt::Display for EditFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "archive edit ({:?}): {}", self.state, self.error)
    }
}

impl std::error::Error for EditFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}
