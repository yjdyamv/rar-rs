//! Track installation of the primary archive, not writes to temporary files.

use std::fs::File;
use std::hash::{DefaultHasher, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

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
    /// Installation succeeded but subsequent work (e.g. refreshing the
    /// catalog or source snapshot) failed. Do not replay.
    Committed,
}

/// A bounded change detector, not an exclusive lock or a content checksum.
/// Keep the original paths: a volume writer reuses the session's path list
/// for its outputs before it reaches the installation boundary.
#[derive(Default)]
pub(crate) struct EditCommit {
    pub(crate) state: EditCommitState,
    sources: Vec<(PathBuf, SourceStamp)>,
    siblings: Vec<PathBuf>,
}

#[derive(PartialEq)]
struct SourceStamp {
    #[cfg(unix)]
    identity: (u64, u64),
    len: u64,
    prefix: u64,
    modified: Option<SystemTime>,
}

impl SourceStamp {
    fn read(path: &Path) -> RarResult<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        let mut buf = [0; 4096];
        let n = meta.len().min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..n])?;
        let mut hash = DefaultHasher::new();
        hash.write(&buf[..n]);
        Ok(Self {
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino()),
            len: meta.len(),
            prefix: hash.finish(),
            modified: meta.modified().ok(),
        })
    }
}

impl EditCommit {
    pub(crate) fn refresh(&mut self, paths: &[PathBuf]) -> RarResult<()> {
        self.sources = paths
            .iter()
            .map(|path| Ok((path.clone(), SourceStamp::read(path)?)))
            .collect::<RarResult<_>>()?;
        self.siblings = self.data_siblings();
        Ok(())
    }

    // Rewrites of a set can retire even non-contiguous parts that the
    // catalog scan didn't visit. Don't treat new arrivals as stale parts.
    fn data_siblings(&self) -> Vec<PathBuf> {
        if self.sources.len() < 2 {
            return Vec::new();
        }
        let mut paths = crate::fs::volume::present_volume_paths(&self.sources[0].0);
        paths.sort_unstable();
        paths
    }

    fn check_siblings(&self) -> RarResult<()> {
        if self.data_siblings() != self.siblings {
            return Err(RarError::invalid_state(
                "archive volume set changed; reopen it",
            ));
        }
        Ok(())
    }

    pub(crate) fn check_sources(&mut self) -> RarResult<()> {
        self.check_siblings()?;
        for (path, expected) in &mut self.sources {
            let current = SourceStamp::read(path)?;
            // A restored file can have a newer timestamp after a failed
            // read. Only require stable timestamps *during* each attempt.
            expected.modified = current.modified;
            if *expected != current {
                return Err(RarError::invalid_state(
                    "archive changed since opening; reopen it",
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn install<T>(&mut self, f: impl FnOnce() -> RarResult<T>) -> RarResult<T> {
        self.check_siblings()?;
        for (path, expected) in &self.sources {
            if SourceStamp::read(path)? != *expected {
                return Err(RarError::invalid_state(
                    "archive changed during editing; reopen it",
                ));
            }
        }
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
