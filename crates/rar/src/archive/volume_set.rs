//! Volume-set staging for the CLI's transactional rewrite flows.

use std::fs;
use std::path::{Path, PathBuf};

use super::RarArchive;
use super::edit::outcome::EditCommit;
use super::edit::volumes::VolumeInputs;
use crate::error::{RarError, RarResult};
use crate::fs::atomic::{
    create_dir_temp, parent_dir, recover_interrupted_commit, with_commit_lock,
};
use crate::fs::volume::volume_base_of;

/// A private copy of the confirmed data and parity rows. The operation may
/// change numbering, shrink the set or expand a single file into a set.
/// Publication must still compare against the original, not the staged set.
pub struct StagedVolumeSet {
    dir: PathBuf,
    first: PathBuf,
    parent: PathBuf,
    base: String,
    inputs: VolumeInputs,
}

impl StagedVolumeSet {
    /// Stage the set containing `dest` with plaintext headers.
    pub fn create(dest: &Path) -> RarResult<Self> {
        Self::create_with_password(dest, None)
    }

    /// Open encrypted headers before deciding which paths may be replaced.
    pub fn create_with_password(dest: &Path, password: Option<&str>) -> RarResult<Self> {
        let parent = parent_dir(dest);
        let base = volume_base_of(&crate::discover_volumes(dest)[0]);
        recover_interrupted_commit(&parent, &base)?;
        let inputs = with_commit_lock(&parent, &base, || {
            let archive = RarArchive::open_with_password(dest, password.unwrap_or_default())?;
            VolumeInputs::capture(&archive)
        })?;
        let dir = create_dir_temp(&parent, &base)?;
        let staged = Self {
            first: dir.join(inputs.paths()[0].file_name().expect("first volume")),
            dir,
            parent,
            base,
            inputs,
        };
        for path in staged.inputs.paths() {
            let name = path
                .file_name()
                .ok_or_else(|| RarError::format("missing volume name"))?;
            fs::copy(path, staged.dir.join(name))?;
        }
        Ok(staged)
    }

    /// Path of the staged first volume.
    pub fn path(&self) -> &Path {
        &self.first
    }

    /// Install the outputs together. Only a confirmed input that no longer
    /// occurs in the output can become a retirement.
    pub fn commit(self) -> RarResult<()> {
        self.commit_paths().map(drop)
    }

    /// All installed paths in publication order (data before recovery).
    /// A rewrite can change the first volume name and the padding width.
    pub fn commit_paths(self) -> RarResult<Vec<PathBuf>> {
        let mut staged = crate::discover_volumes(self.dir.join(format!("{}.rar", self.base)));
        if !staged.first().is_some_and(|first| first.is_file()) {
            return Err(RarError::format("staged volume set has no volumes"));
        }
        // This directory was empty before staging. A legacy parity row may
        // also have a modern-looking name (e.g. x.part1.rev for x.part.rar).
        for entry in fs::read_dir(&self.dir)? {
            let path = entry?.path();
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("rev"))
            {
                staged.push(path);
            }
        }
        let install: Vec<_> = staged
            .into_iter()
            .map(|path| {
                let dest = self.parent.join(path.file_name().expect("staged volume"));
                (path, dest)
            })
            .collect();
        EditCommit::default().install_set(&self.parent, &self.base, &install, &self.inputs)?;
        Ok(install.into_iter().map(|(_, dest)| dest).collect())
    }
}

impl Drop for StagedVolumeSet {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
