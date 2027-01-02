//! Authority to replace a set comes from its catalog, not directory spelling.
//! Keep it separate from the writer's changing list of output volumes.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::EditMode;
use super::source::EditSourceSnapshot;
use crate::archive::RarArchive;
use crate::error::{RarError, RarResult};
use crate::fs::atomic::parent_dir;
use crate::fs::volume::{publication_candidates, stale_volume_paths, volume_base_of};

/// Repeat the last known full capacity, never a short tail. A tail larger
/// than that capacity proves a larger slot at its own position (e.g. a
/// two-part `-v100k -v200k` set), not a new limit for every future part.
pub(crate) fn inherited_limits(paths: &[PathBuf]) -> RarResult<Vec<u64>> {
    let Some((tail, full)) = paths.split_last() else {
        return Ok(Vec::new());
    };
    let mut sizes = full
        .iter()
        .map(|path| path.metadata().map(|m| m.len()))
        .collect::<std::io::Result<Vec<_>>>()?;
    if let Some(&repeat) = sizes.last() {
        let used = tail.metadata()?.len();
        if used > repeat {
            // The splitter budgets 8 bytes of slack each for QO and RR
            // that need not exist in a finished tail. Allow that overhead
            // only at this position, not on the repeating capacity.
            sizes.extend([used.saturating_add(16), repeat]);
        }
    }
    Ok(sizes)
}

#[derive(Default)]
pub(crate) struct VolumeInputs {
    paths: Vec<PathBuf>,
    data_count: usize,
    snapshot: EditSourceSnapshot,
    // Also watch the destination family when a single archive becomes a set.
    candidates: Vec<PathBuf>,
    vacant: Option<PathBuf>,
    legacy: bool,
}

impl VolumeInputs {
    pub(crate) fn capture(archive: &RarArchive) -> RarResult<Self> {
        let data = &archive.volume_paths;
        if data.is_empty() || (data.len() > 1 && archive.read_ctx().confirmed_volumes != data.len())
        {
            return Err(RarError::invalid_state(
                "cannot replace unconfirmed data volumes",
            ));
        }
        let mut paths = data.clone();
        if data.len() > 1 {
            let report = archive.volume_ownership_report();
            archive.check_cancel()?;
            if report.confirmed_data_paths() != data {
                return Err(RarError::invalid_state(
                    "archive volume ownership is ambiguous",
                ));
            }
            // Failure to verify an apparent parity row must not turn that row
            // into a target for replacement, or silently drop protection.
            if let Some(error) = report.diagnostics.into_iter().next() {
                return Err(error);
            }
            paths = report.confirmed;
        }
        let snapshot = EditSourceSnapshot::capture(&paths, archive.cancel.as_ref())?;
        let mut inputs = Self {
            paths,
            data_count: data.len(),
            snapshot,
            legacy: archive.is_rar13_to40(),
            vacant: None,
            candidates: Vec::new(),
        };
        inputs.candidates = inputs.other_candidates();
        Ok(inputs)
    }

    pub(crate) fn vacant(dest: &Path) -> RarResult<Self> {
        Ok(Self {
            vacant: Some(dest.to_owned()),
            candidates: publication_candidates(dest)?,
            ..Self::default()
        })
    }

    /// A create may replace its exact target, or a previous, confirmed set
    /// resolved from the requested base. Never infer ownership of a lone
    /// independent neighbour just because it is called `part1`.
    pub(crate) fn for_create(dest: &Path, password: Option<&str>) -> RarResult<Self> {
        let paths = crate::engine::discover_volumes(dest);
        let first = &paths[0];
        if !first.try_exists()? {
            return Self::vacant(dest);
        }
        if paths.len() > 1 {
            let previous = RarArchive::open_with_password(first, password.unwrap_or_default())?;
            if previous.volume_paths.len() > 1 {
                return Self::capture(&previous);
            }
        }
        if dest != first {
            return Self::vacant(dest);
        }
        let mut inputs = Self {
            paths: vec![dest.to_owned()],
            data_count: 1,
            snapshot: EditSourceSnapshot::capture(&paths[..1], None)?,
            ..Self::default()
        };
        inputs.candidates = inputs.other_candidates();
        Ok(inputs)
    }

    fn other_candidates(&self) -> Vec<PathBuf> {
        let Some(first) = self.paths.first() else {
            return Vec::new();
        };
        stale_volume_paths(
            &parent_dir(first),
            &volume_base_of(first),
            self.legacy,
            &self.paths,
            &crate::recovery::volumes::rar4::rev_name_belongs_to_set,
        )
    }

    pub(crate) fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    pub(crate) fn recovery_count(&self) -> usize {
        self.paths.len() - self.data_count
    }

    pub(crate) fn verify_candidates(&self) -> RarResult<()> {
        let current = match &self.vacant {
            Some(dest) => publication_candidates(dest)?,
            None => self.other_candidates(),
        };
        if self.candidates != current {
            return Err(RarError::invalid_state(
                "archive volume set changed; reopen it",
            ));
        }
        Ok(())
    }

    /// Called with the publication lock held, before any journal or rename.
    /// An existing output must be one of the actual inputs. Conversely an
    /// input can only be retired if the output no longer uses its leaf name.
    pub(crate) fn retire_for(&self, install: &[(PathBuf, PathBuf)]) -> RarResult<Vec<PathBuf>> {
        self.snapshot.verify(None)?;
        self.verify_candidates()?;
        let mut retire: HashSet<_> = self.paths.iter().map(|p| p.file_name()).collect();
        for path in &self.paths {
            if !path.symlink_metadata()?.is_file() {
                return Err(conflict(path));
            }
        }
        for (_, dest) in install {
            if !retire.remove(&dest.file_name()) {
                match dest.symlink_metadata() {
                    Ok(_) => return Err(conflict(dest)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok(self
            .paths
            .iter()
            .filter(|p| retire.contains(&p.file_name()))
            .cloned()
            .collect())
    }
}

fn conflict(path: &Path) -> RarError {
    RarError::Io(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!(
            "{}: refusing to replace an unconfirmed or non-file volume",
            path.display()
        ),
    ))
}

impl RarArchive {
    pub(crate) fn erase_volumes(&mut self, mode: EditMode) -> RarResult<()> {
        let inputs = VolumeInputs::capture(self)?;
        let first = &self.volume_paths[0];
        self.check_cancel()?;
        if mode == EditMode::Apply {
            self.edit_commit.install_set(
                &parent_dir(first),
                &volume_base_of(first),
                &[],
                &inputs,
            )?;
        } else {
            inputs.retire_for(&[])?;
        }
        Ok(())
    }
}
