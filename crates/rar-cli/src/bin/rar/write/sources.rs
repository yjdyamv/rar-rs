//! Keep input-side effects separate from archive publication. Snapshot before
//! `-oi` can read payloads. Restore atimes even if preparation or `-t` fails.

use super::Policy;
use crate::error::{CliError, CliResult, EXIT_DELETE};
use crate::name_policy::Collected;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Default)]
pub(super) struct Sources {
    watched: Vec<(PathBuf, Metadata)>,
    #[cfg(unix)]
    atimes: Vec<(PathBuf, SystemTime)>,
}

impl Sources {
    pub fn capture(files: &[Collected], policy: &Policy<'_>) -> CliResult<Self> {
        let mut sources = Self::default();
        for file in files {
            if policy.args.delete_after || policy.args.recycle_bin {
                sources
                    .watched
                    .push((file.path.clone(), file.path.symlink_metadata()?));
            }
            #[cfg(unix)]
            if (policy.misc.ts_preserve || policy.ts.preserve_atime)
                && !file.is_dir
                && let Ok(time) = file.path.metadata().and_then(|m| m.accessed())
            {
                sources.atimes.push((file.path.clone(), time));
            }
        }
        Ok(sources)
    }

    /// A path can be replaced while reading another file or waiting for stdin.
    /// Check the entire deletion set before removing even its first member.
    pub fn verify(&self) -> CliResult<()> {
        for (path, before) in &self.watched {
            if !path
                .symlink_metadata()
                .is_ok_and(|now| same_source(before, &now))
            {
                return Err(CliError::with_code(
                    format!("source changed during archiving: {}", path.display()),
                    EXIT_DELETE,
                ));
            }
        }
        Ok(())
    }
}

fn same_source(before: &Metadata, now: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (before.dev(), before.ino()) != (now.dev(), now.ino()) {
            return false;
        }
    }
    // Archiving itself may create a temporary directory under an input.
    before.file_type() == now.file_type()
        && (before.is_dir()
            || (before.len() == now.len() && before.modified().ok() == now.modified().ok()))
}

#[cfg(unix)]
impl Drop for Sources {
    fn drop(&mut self) {
        for (path, time) in &self.atimes {
            if let Err(e) = std::fs::File::open(path)
                .and_then(|f| f.set_times(std::fs::FileTimes::new().set_accessed(*time)))
                && e.kind() != std::io::ErrorKind::NotFound
            {
                eprintln!(
                    "rar: cannot restore the access time of {}: {e}",
                    path.display()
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
