//! Track installation of the primary archive, not writes to temporary files.

use crate::error::{RarError, RarResult};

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
    /// Installation succeeded but subsequent work (e.g. rebuilding legacy
    /// recovery volumes or refreshing the catalog) failed. Do not replay.
    Committed,
}

impl EditCommitState {
    pub(crate) fn install<T>(&mut self, f: impl FnOnce() -> RarResult<T>) -> RarResult<T> {
        *self = Self::Uncertain;
        let value = f()?;
        *self = Self::Committed;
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
