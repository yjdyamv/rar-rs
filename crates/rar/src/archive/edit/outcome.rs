//! Track installation of the primary archive, not writes to temporary files.

use std::path::{Path, PathBuf};

use super::source::EditSourceSnapshot;
use super::volumes::VolumeInputs;
use crate::error::{RarError, RarResult};
use crate::fs::atomic::{ArchiveLock, acquire_archive_lock, commit_files_locked, parent_dir};
use crate::fs::volume::volume_base_of;
use crate::options::CancelToken;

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
    pub(crate) pending_volumes: Option<Box<VolumeInputs>>,
    publication: Publication,
}

// Only a facade edit publishes a new catalog to a reusable editor. Internal
// repacks and deferred appends release the lock as soon as installation ends.
#[derive(Default)]
enum Publication {
    #[default]
    None,
    Pending,
    Held {
        _lock: Box<ArchiveLock>,
    },
}

impl EditCommit {
    pub(crate) fn before_scan(path: &Path, cancel: Option<&CancelToken>) -> RarResult<Self> {
        let paths = crate::engine::discover_volumes(path);
        Ok(Self {
            inputs: EditSourceSnapshot::capture(&paths, cancel)?,
            ..Default::default()
        })
    }

    pub(crate) fn verify_catalog(
        &mut self,
        paths: &[PathBuf],
        cancel: Option<&CancelToken>,
    ) -> RarResult<()> {
        self.inputs.verify_catalog(paths, cancel)
    }

    pub(crate) fn begin_publication(&mut self) {
        self.publication = Publication::Pending;
    }

    pub(crate) fn end_publication(&mut self) {
        self.publication = Publication::None;
    }

    pub(crate) fn refresh(&mut self, paths: &[PathBuf]) -> RarResult<()> {
        self.inputs = EditSourceSnapshot::capture(paths, None)?;
        Ok(())
    }

    pub(crate) fn verify_sources(&self) -> RarResult<()> {
        self.inputs.verify(None)
    }

    pub(crate) fn install<T>(
        &mut self,
        path: &Path,
        f: impl FnOnce() -> RarResult<T>,
    ) -> RarResult<T> {
        self.install_locked(&parent_dir(path), &volume_base_of(path), f)
    }

    pub(crate) fn install_set(
        &mut self,
        parent: &Path,
        base: &str,
        install: &[(PathBuf, PathBuf)],
        inputs: &VolumeInputs,
    ) -> RarResult<()> {
        let lock = acquire_archive_lock(parent, base)?;
        self.verify_sources()?;
        let retire = inputs.retire_for(install)?;
        self.publish(lock, || commit_files_locked(parent, base, install, &retire))
    }

    fn install_locked<T>(
        &mut self,
        parent: &Path,
        base: &str,
        f: impl FnOnce() -> RarResult<T>,
    ) -> RarResult<T> {
        let lock = acquire_archive_lock(parent, base)?;
        self.verify_sources()?;
        self.publish(lock, f)
    }

    fn publish<T>(&mut self, lock: ArchiveLock, f: impl FnOnce() -> RarResult<T>) -> RarResult<T> {
        self.state = EditCommitState::Uncertain;
        let value = f()?;
        self.state = EditCommitState::Committed;
        if matches!(self.publication, Publication::Pending) {
            self.publication = Publication::Held {
                _lock: Box::new(lock),
            };
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_scan_rejects_changed_inputs_and_volume_lists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scan.rar");
        std::fs::write(&path, b"old").unwrap();
        let mut snapshot = EditCommit::before_scan(&path, None).unwrap();
        assert!(snapshot.verify_catalog(&[], None).is_err());
        let paths = std::slice::from_ref(&path);
        snapshot.verify_catalog(paths, None).unwrap();
        std::fs::write(&path, b"new").unwrap();
        assert!(matches!(
            snapshot.verify_catalog(paths, None),
            Err(RarError::InvalidState(_))
        ));
    }

    #[test]
    fn editor_holds_install_lock_until_catalog_is_published() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scan.rar");
        std::fs::write(&path, b"old").unwrap();
        let mut commit = EditCommit::before_scan(&path, None).unwrap();
        commit.begin_publication();
        commit
            .install(&path, || Ok(std::fs::write(&path, b"new")?))
            .unwrap();
        let contend = || acquire_archive_lock(dir.path(), "scan");
        assert!(contend().is_err());
        commit.refresh(std::slice::from_ref(&path)).unwrap();
        assert!(contend().is_err());
        commit.end_publication();
        drop(contend().unwrap());
    }
}
