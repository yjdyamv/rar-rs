//! Only a source that still names the selected entry and matches the staged
//! member can be deleted. Links have two identities when followed for data.
use super::{Policy, Selection};
use crate::cleanup::refused;
use crate::error::{CliError, CliResult};
use crate::name_policy::Collected;
use rar_rs::internal::staging::FileProof;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

struct Source {
    entry: FileProof,
    followed: Option<FileProof>,
}

#[derive(Default)]
pub(super) struct Sources {
    watched: HashMap<PathBuf, Source>,
    #[cfg(unix)]
    atimes: Vec<AccessTime>,
}

impl Sources {
    pub fn capture(
        files: &[Collected],
        policy: &Policy<'_>,
        selection: &Selection,
    ) -> CliResult<Self> {
        let mut sources = Self::default();
        let removing = policy.args.delete_after || policy.args.recycle_bin;
        for file in files {
            let path = &file.path;
            let link = crate::name_policy::is_link_like(path);
            if link && policy.misc.skip_links {
                continue;
            }
            let follow = link && !policy.args.store_links && !path.is_dir();
            #[cfg(unix)]
            if (policy.misc.ts_preserve || policy.ts.preserve_atime)
                && !file.is_dir
                && (!link || follow)
                && let Some(saved) = AccessTime::capture(path)
            {
                sources.atimes.push(saved);
            }
            if removing {
                sources.watch(path, follow)?;
            }
        }
        if let Selection::Add {
            mode: crate::create::AddMode::Move,
            flattened,
            ..
        } = selection
        {
            for dir in flattened {
                sources.watch(dir, false)?;
            }
        }
        Ok(sources)
    }

    fn watch(&mut self, path: &Path, follow: bool) -> CliResult<()> {
        check_parents(path)?;
        let entry =
            FileProof::capture(path).map_err(|e| refused(format!("{}: {e}", path.display())))?;
        let followed = if follow {
            let target = path.canonicalize().map_err(refused)?;
            Some(FileProof::capture(&target).map_err(refused)?)
        } else {
            None
        };
        self.watched
            .insert(path.to_owned(), Source { entry, followed });
        Ok(())
    }

    pub fn tracking(&self) -> bool {
        !self.watched.is_empty()
    }

    pub fn digest(&self, path: &Path) -> CliResult<[u8; 32]> {
        self.watched
            .get(path)
            .and_then(|s| s.followed.as_ref().unwrap_or(&s.entry).digest())
            .ok_or_else(|| refused(format!("no payload evidence for {}", path.display())))
    }

    pub fn link(&self, path: &Path) -> Option<&Path> {
        self.watched.get(path)?.entry.link()
    }

    pub fn check_entry(&self, path: &Path) -> CliResult<()> {
        check_parents(path)?;
        let source = self
            .watched
            .get(path)
            .ok_or_else(|| refused(format!("untracked source {}", path.display())))?;
        source.entry.check_entry(path).map_err(|e| {
            refused(format!(
                "source changed during archiving: {}: {e}",
                path.display()
            ))
        })
    }

    /// Preflight the complete set. The final pass covers in-place edits
    /// even when both length and timestamp were restored during logging.
    pub fn verify(&self, full: bool) -> CliResult<()> {
        for (path, source) in &self.watched {
            self.check_entry(path)?;
            if full {
                source.entry.verify(path).map_err(|e| {
                    refused(format!(
                        "source changed during archiving: {}: {e}",
                        path.display()
                    ))
                })?;
            }
            if let Some(target) = &source.followed {
                let resolved = path.canonicalize().map_err(refused)?;
                if full {
                    target.verify(&resolved)
                } else {
                    target.check_entry(&resolved)
                }
                .map_err(refused)?;
            }
        }
        Ok(())
    }
}

fn check_parents(path: &Path) -> CliResult<()> {
    for parent in path
        .ancestors()
        .skip(1)
        .filter(|p| !p.as_os_str().is_empty())
    {
        if crate::name_policy::is_link_like(parent) {
            return Err(refused(format!(
                "cannot remove a source through directory link {}",
                parent.display()
            )));
        }
    }
    Ok(())
}

#[cfg(unix)]
struct AccessTime {
    path: PathBuf,
    id: (u64, u64),
    accessed: SystemTime,
    modified: SystemTime,
    len: u64,
}

#[cfg(unix)]
impl AccessTime {
    fn capture(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let meta = path.metadata().ok()?;
        meta.is_file().then_some(Self {
            path: path.to_owned(),
            id: (meta.dev(), meta.ino()),
            accessed: meta.accessed().ok()?,
            modified: meta.modified().ok()?,
            len: meta.len(),
        })
    }

    fn restore(&self) -> std::io::Result<()> {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let file = std::fs::File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&self.path)?;
        let meta = file.metadata()?;
        if self.id == (meta.dev(), meta.ino())
            && self.len == meta.len()
            && self.modified == meta.modified()?
        {
            file.set_times(std::fs::FileTimes::new().set_accessed(self.accessed))?;
        }
        Ok(())
    }
}

#[cfg(unix)]
impl Drop for Sources {
    fn drop(&mut self) {
        for saved in &self.atimes {
            if let Err(e) = saved.restore()
                && e.kind() != std::io::ErrorKind::NotFound
            {
                eprintln!(
                    "rar: cannot restore the access time of {}: {e}",
                    saved.path.display()
                );
            }
        }
    }
}

/// An explicit date wins over `-tl`, which wins over a bare `-tk`.
pub(super) fn archive_time(
    spec: Option<&str>,
    original: Option<&Path>,
    latest: Option<SystemTime>,
) -> CliResult<Option<SystemTime>> {
    match (spec, original, latest) {
        (Some(date), _, _) if !date.is_empty() => crate::time::parse_tk_date(date)
            .map(Some)
            .map_err(|e| CliError::from(e).context("-tk")),
        (_, _, Some(time)) => Ok(Some(time)),
        (Some(""), Some(path), _) => path
            .metadata()
            .and_then(|m| m.modified())
            .map(Some)
            .map_err(|e| CliError::from(e).context("read archive modification time")),
        _ => Ok(None),
    }
}
