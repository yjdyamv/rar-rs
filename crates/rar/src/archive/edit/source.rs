//! Bounded detection of changes to the original inputs, independent of the
//! session's volume paths (which are reused for staged outputs).

use std::fs::File;
use std::hash::{DefaultHasher, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::error::{RarError, RarResult};
use crate::fs::volume::present_volume_paths;

#[derive(Default)]
pub(crate) struct EditSourceSnapshot {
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

impl EditSourceSnapshot {
    pub(super) fn capture(paths: &[PathBuf]) -> RarResult<Self> {
        let sources = paths
            .iter()
            .map(|path| Ok((path.clone(), SourceStamp::read(path)?)))
            .collect::<RarResult<Vec<_>>>()?;
        let siblings = Self::data_siblings(&sources);
        Ok(Self { sources, siblings })
    }

    // Non-contiguous parts not visited by the catalog scan can still be retired.
    fn data_siblings(sources: &[(PathBuf, SourceStamp)]) -> Vec<PathBuf> {
        if sources.len() < 2 {
            return Vec::new();
        }
        let mut paths = present_volume_paths(&sources[0].0);
        paths.sort_unstable();
        paths
    }

    fn check_siblings(&self) -> RarResult<()> {
        if Self::data_siblings(&self.sources) != self.siblings {
            return Err(RarError::invalid_state(
                "archive volume set changed; reopen it",
            ));
        }
        Ok(())
    }

    pub(super) fn begin_attempt(&mut self) -> RarResult<()> {
        self.check_siblings()?;
        for (path, expected) in &mut self.sources {
            let current = SourceStamp::read(path)?;
            // A retry can restore the original bytes with a newer timestamp.
            expected.modified = current.modified;
            if *expected != current {
                return Err(RarError::invalid_state(
                    "archive changed since opening; reopen it",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn verify(&self) -> RarResult<()> {
        self.check_siblings()?;
        for (path, expected) in &self.sources {
            if SourceStamp::read(path)? != *expected {
                return Err(RarError::invalid_state(
                    "archive changed during editing; reopen it",
                ));
            }
        }
        Ok(())
    }
}
