//! Bounded detection of changes to the original inputs, independent of the
//! session's volume paths (which are reused for staged outputs).

use std::fs::File;
use std::hash::{DefaultHasher, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::error::{RarError, RarResult};
use crate::fs::volume::present_volume_paths;
use crate::options::CancelToken;

/// A cheap identity check for a file that must be reopened while emitting
/// members. Unlike the transaction snapshot this does not sample content.
#[derive(PartialEq, Eq)]
pub(super) struct InputStamp {
    #[cfg(any(unix, windows))]
    id: (u64, u64),
    pub(super) len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    changed: (i64, i64),
}

impl InputStamp {
    pub(super) fn read(file: &File) -> RarResult<Self> {
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(RarError::invalid_option(
                "edit input must be a regular file",
            ));
        }
        Ok(Self {
            #[cfg(any(unix, windows))]
            id: crate::fs::evidence::handle_identity(file)?,
            len: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            changed: {
                use std::os::unix::fs::MetadataExt;
                (meta.ctime(), meta.ctime_nsec())
            },
        })
    }
}

#[derive(Default)]
pub(crate) struct EditSourceSnapshot {
    sources: Vec<(PathBuf, SourceStamp)>,
    siblings: Vec<PathBuf>,
}

#[derive(PartialEq)]
struct SourceStamp {
    #[cfg(any(unix, windows))]
    identity: (u64, u64),
    len: u64,
    sample: u64,
    modified: Option<SystemTime>,
}

impl SourceStamp {
    fn read(path: &Path) -> std::io::Result<Self> {
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        // Bound the cost independently of payload size. Small archives are
        // covered entirely; larger ones include the middle and trailer too.
        let mut buf = [0; 4096];
        let mut hash = DefaultHasher::new();
        let end = meta.len().saturating_sub(buf.len() as u64);
        let mut position = 0;
        for offset in [0, end / 2, end] {
            let start = offset.max(position);
            let stop = (offset + buf.len() as u64).min(meta.len());
            if start >= stop {
                continue;
            }
            if start != position {
                file.seek(SeekFrom::Start(start))?;
            }
            let bytes = &mut buf[..(stop - start) as usize];
            file.read_exact(bytes)?;
            hash.write(bytes);
            position = stop;
        }
        Ok(Self {
            #[cfg(any(unix, windows))]
            identity: crate::fs::evidence::handle_identity(&file)?,
            len: meta.len(),
            sample: hash.finish(),
            modified: meta.modified().ok(),
        })
    }
}

impl EditSourceSnapshot {
    pub(super) fn capture(paths: &[PathBuf], cancel: Option<&CancelToken>) -> RarResult<Self> {
        let sources = paths
            .iter()
            .map(|path| {
                if cancel.is_some_and(CancelToken::is_cancelled) {
                    return Err(RarError::Cancelled);
                }
                let stamp = SourceStamp::read(path)
                    .map_err(|e| RarError::io_context_with("open", path, e))?;
                Ok((path.clone(), stamp))
            })
            .collect::<RarResult<Vec<_>>>()?;
        let siblings = Self::data_siblings(&sources);
        Ok(Self { sources, siblings })
    }

    // Detect concurrent changes to the layout. A sibling is never evidence
    // of ownership: only confirmed inputs may be retired (see VolumeInputs).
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

    // Directory discovery can overestimate the set (e.g. an independent .rar
    // with an unrelated .r00). Only the scan may narrow the candidate list.
    pub(super) fn verify_catalog(
        &mut self,
        paths: &[PathBuf],
        cancel: Option<&CancelToken>,
    ) -> RarResult<()> {
        if let [single] = paths
            && self.sources.len() > 1
            && let Some(index) = self.sources.iter().position(|(path, _)| path == single)
        {
            let source = self.sources.swap_remove(index);
            self.sources.clear();
            self.sources.push(source);
            self.siblings.clear();
        }
        if !self.sources.iter().map(|(path, _)| path).eq(paths) {
            return Err(RarError::invalid_state(
                "archive paths changed while scanning; reopen it",
            ));
        }
        self.verify(cancel)
    }

    pub(super) fn verify(&self, cancel: Option<&CancelToken>) -> RarResult<()> {
        self.check_siblings()?;
        for (path, expected) in &self.sources {
            if cancel.is_some_and(CancelToken::is_cancelled) {
                return Err(RarError::Cancelled);
            }
            if SourceStamp::read(path)? != *expected {
                return Err(RarError::invalid_state(
                    "archive changed during editing; reopen it",
                ));
            }
        }
        Ok(())
    }
}
