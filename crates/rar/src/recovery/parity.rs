//! Standalone parity installation and parity staging for an archive transaction.

use std::fs::File;
use std::path::{Path, PathBuf};

use crate::error::{RarError, RarResult};
use crate::fs::atomic::{StagedSet, create_temp};

/// Standalone builders replace a public set atomically. An archive transaction
/// instead needs exclusively created temporary files to install alongside data.
#[derive(Clone, Copy)]
pub(crate) enum ParityTarget {
    Install,
    Stage,
}

/// Public destinations never enter the cleanup list for temporary files.
pub(crate) enum ParitySet {
    Install {
        staged: StagedSet,
        finals: Vec<PathBuf>,
    },
    Stage(TemporaryParity),
}

#[derive(Default)]
pub(crate) struct TemporaryParity(Vec<PathBuf>);

impl ParitySet {
    pub(crate) fn new(parent: &Path, base: &str, target: ParityTarget) -> RarResult<Self> {
        Ok(match target {
            ParityTarget::Install => Self::Install {
                staged: StagedSet::new(parent, base)?,
                finals: Vec::new(),
            },
            ParityTarget::Stage => Self::Stage(TemporaryParity::default()),
        })
    }

    /// Builders must close the returned handle before committing.
    pub(crate) fn stage(&mut self, final_path: &Path) -> RarResult<(PathBuf, File)> {
        match self {
            Self::Install { staged, finals } => {
                let (path, file) = create_temp(final_path)?;
                staged.track(path.clone(), final_path);
                finals.push(final_path.to_owned());
                Ok((path, file))
            }
            Self::Stage(owned) => {
                let file = crate::fs::atomic::read_write_create(final_path)?;
                owned.0.push(final_path.to_owned());
                Ok((final_path.to_owned(), file))
            }
        }
    }

    /// Transfer temporary files to the outer transaction, or install the
    /// standalone set. A directory (or other non-file) at a final path is a
    /// conflict: `commit_files` would park and replace it, then strand the
    /// parked entry because only files are dropped on success.
    pub(crate) fn commit(self) -> RarResult<Vec<PathBuf>> {
        let (set, finals) = match self {
            Self::Stage(mut owned) => return Ok(std::mem::take(&mut owned.0)),
            Self::Install { staged, finals } => (staged, finals),
        };
        if let Some(conflict) = finals
            .iter()
            .find(|final_path| final_path.exists() && !final_path.is_file())
        {
            return Err(RarError::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!(
                    "{}: refusing to replace a non-file entry with a recovery volume",
                    conflict.display()
                ),
            )));
        }
        set.commit()?;
        Ok(finals)
    }
}

impl Drop for TemporaryParity {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_installs_every_staged_file_and_returns_the_final_paths() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("set.part1.rev");
        let second = dir.path().join("set.part2.rev");
        std::fs::write(&first, b"old-1").unwrap();

        let mut set = ParitySet::new(dir.path(), "set", ParityTarget::Install).unwrap();
        let (_tmp, mut file) = set.stage(&first).unwrap();
        std::io::Write::write_all(&mut file, b"new-1").unwrap();
        drop(file);
        let (_tmp, mut file) = set.stage(&second).unwrap();
        std::io::Write::write_all(&mut file, b"new-2").unwrap();
        drop(file);

        let written = set.commit().unwrap();
        assert_eq!(written, vec![first.clone(), second.clone()]);
        assert_eq!(std::fs::read(&first).unwrap(), b"new-1");
        assert_eq!(std::fs::read(&second).unwrap(), b"new-2");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| crate::fs::atomic::is_staging_name(name))
            .collect();
        assert!(leftovers.is_empty(), "leftovers: {leftovers:?}");
    }

    /// A directory at a final path is refused before anything moves and the
    /// staged temps are swept, so the directory survives.
    #[test]
    fn commit_refuses_a_non_file_final_and_sweeps_the_temps() {
        let dir = tempfile::tempdir().unwrap();
        let final_path = dir.path().join("set.part1.rev");
        std::fs::create_dir(&final_path).unwrap();

        let mut set = ParitySet::new(dir.path(), "set", ParityTarget::Install).unwrap();
        let (tmp, file) = set.stage(&final_path).unwrap();
        drop(file);

        let error = set.commit().unwrap_err();
        assert!(matches!(error, RarError::Io(_)), "got {error}");
        assert!(final_path.is_dir(), "the directory must survive");
        assert!(!tmp.exists(), "the staged temp must be swept");
    }

    /// A failed install rolls the finals back and drop removes every staged
    /// temp: no partial set, no leftovers.
    #[test]
    fn failed_commit_keeps_the_old_finals_and_sweeps_the_temps() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("set.part1.rev");
        let second = dir.path().join("set.part2.rev");
        std::fs::write(&first, b"old-1").unwrap();
        std::fs::write(&second, b"old-2").unwrap();

        let mut set = ParitySet::new(dir.path(), "set", ParityTarget::Install).unwrap();
        let (first_tmp, mut file) = set.stage(&first).unwrap();
        std::io::Write::write_all(&mut file, b"new-1").unwrap();
        drop(file);
        let (second_tmp, mut file) = set.stage(&second).unwrap();
        std::io::Write::write_all(&mut file, b"new-2").unwrap();
        drop(file);
        // Remove the second staged file so the install fails after the first
        // one already landed.
        std::fs::remove_file(&second_tmp).unwrap();

        assert!(set.commit().is_err());
        assert_eq!(std::fs::read(&first).unwrap(), b"old-1");
        assert_eq!(std::fs::read(&second).unwrap(), b"old-2");
        assert!(!first_tmp.exists() && !second_tmp.exists());
    }
}
