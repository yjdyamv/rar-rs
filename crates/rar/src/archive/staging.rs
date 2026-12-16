//! Volume-set staging for the CLI's transactional rewrite flows.
//!
//! The volume-set copy knows RAR4 `.rev` naming (through `recovery::volumes::rar4`),
//! so it lives above both `fs` and `recovery` rather than in `fs::atomic`.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::{RarError, RarResult};

/// A staged copy of a whole RAR4 volume set, installed over the original
/// volumes by [`Self::commit`] and cleaned up on drop while uncommitted.
///
/// The multi-volume counterpart of [`crate::fs::atomic::StagedCopy`]: every
/// file of the set (and its `.rev` parity volumes) is copied into a hidden
/// directory next to the originals, operations run against [`Self::path`]
/// (the staged first volume), and [`Self::commit`] installs the resulting
/// volumes as one journaled `commit_files` transaction, retiring the old
/// volumes and any stale parity files. A whole-set rewrite (RAR4
/// append/delete) is therefore all-or-nothing even though it touches several
/// files.
pub struct StagedVolumeSet {
    dir: PathBuf,
    first: PathBuf,
    parent: PathBuf,
    base: String,
}

impl StagedVolumeSet {
    /// Copy the volume set containing `dest` into a hidden staging directory
    /// next to it and return the staged first volume from [`Self::path`].
    pub fn create(dest: &Path) -> RarResult<Self> {
        let volumes = crate::discover_volumes(dest);
        if volumes.is_empty() {
            return Err(RarError::format(format!(
                "cannot stage {}: no volumes found",
                dest.display()
            )));
        }
        let parent = crate::fs::atomic::parent_dir(&volumes[0]).to_path_buf();
        let base = crate::fs::volume::volume_base_of(&volumes[0]);
        // The staging directory keeps the original volume names inside it,
        // so a restore-aware scheme can still find them; only the directory
        // name is generated (`.{base}.tmp`).
        let dir = crate::fs::atomic::create_dir_temp(&parent, &base).map_err(RarError::Io)?;
        {
            let copy = |path: &Path| -> RarResult<()> {
                let name = path
                    .file_name()
                    .ok_or_else(|| RarError::format("volume path without a file name"))?;
                fs::copy(path, dir.join(name)).map_err(RarError::Io)?;
                Ok(())
            };
            for path in &volumes {
                copy(path)?;
            }
            // Carry the parity volumes so a repack inside the staging
            // directory rebuilds them for the new data instead of leaving
            // stale parity.
            for rev in crate::fs::volume::stale_volume_paths(
                &parent,
                &base,
                true,
                &volumes,
                &crate::recovery::volumes::rar4::rev_name_belongs_to_set,
            ) {
                let is_rev = rev
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("rev"));
                if is_rev {
                    copy(&rev)?;
                }
            }
        }
        Ok(Self {
            first: dir.join(
                volumes[0]
                    .file_name()
                    .expect("a discovered volume always has a file name"),
            ),
            dir,
            parent,
            base,
        })
    }

    /// Path of the staged first volume, for APIs that operate on a path.
    pub fn path(&self) -> &Path {
        &self.first
    }

    /// Install the staged volumes over the originals as one journaled commit
    /// and retire the old volumes plus stale `.rev` files. Consuming the handle
    /// makes a second commit impossible; a failure cleans the staging
    /// directory on drop.
    pub fn commit(self) -> RarResult<()> {
        // The operation may have repacked the set, which can rename the first
        // volume (padding, `.rar` vs `.partNN`); re-discover from the base
        // name instead of trusting the path handed out by `path()`.
        let staged = crate::discover_volumes(self.dir.join(format!("{}.rar", self.base)));
        if staged.is_empty() {
            return Err(RarError::format("staged volume set has no volumes"));
        }
        let mut install: Vec<(PathBuf, PathBuf)> = staged
            .iter()
            .map(|path| {
                let name = path
                    .file_name()
                    .expect("a discovered volume always has a file name");
                (path.clone(), self.parent.join(name))
            })
            .collect();
        let mut keep: Vec<PathBuf> = install.iter().map(|(_, dest)| dest.clone()).collect();
        // Parity volumes rebuilt inside the staging directory are installed
        // as part of the same transaction.
        if let Ok(entries) = fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                let is_rev = path
                    .extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("rev"));
                if is_rev
                    && crate::recovery::volumes::rar4::rev_name_belongs_to_set(
                        &self.parent,
                        &self.base,
                        name,
                    )
                {
                    let dest = self.parent.join(name);
                    keep.push(dest.clone());
                    install.push((path, dest));
                }
            }
        }
        let retire = crate::fs::volume::stale_volume_paths(
            &self.parent,
            &self.base,
            true,
            &keep,
            &crate::recovery::volumes::rar4::rev_name_belongs_to_set,
        );
        crate::fs::atomic::commit_files(&self.parent, &self.base, &install, &retire)?;
        Ok(())
    }
}

impl Drop for StagedVolumeSet {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
