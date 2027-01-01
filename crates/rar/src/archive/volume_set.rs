//! Volume-set staging for the CLI's transactional rewrite flows.

use std::fs;
use std::path::{Path, PathBuf};

use super::edit::outcome::EditCommit;
use super::edit::volumes::VolumeInputs;
use super::{ArchiveReader, OpenOptions};
use crate::error::{RarError, RarResult};
use crate::fs::atomic::{
    acquire_archive_lock, create_dir_temp, parent_dir, recover_interrupted_commit,
};
use crate::fs::volume::volume_base_of;

/// Bind the catalog used for selection to the inputs verified at publication.
/// No temporary directory or archive copy is needed for a no-op selection.
pub struct PreparedVolumeSet {
    first: PathBuf,
    base: String,
    inputs: VolumeInputs,
}

impl PreparedVolumeSet {
    /// A fresh create has no authority to replace any existing output.
    pub fn fresh(dest: &Path) -> Self {
        Self {
            first: dest.to_owned(),
            base: volume_base_of(dest),
            inputs: VolumeInputs::default(),
        }
    }

    /// Scan and snapshot under the same publication lock. The opener supplies
    /// the caller's password, cancellation and diagnostic policy.
    pub fn inspect<E: From<RarError>>(
        dest: &Path,
        open: impl FnOnce(&Path) -> Result<ArchiveReader, E>,
    ) -> Result<(Self, ArchiveReader), E> {
        let parent = parent_dir(dest);
        let base = volume_base_of(&crate::discover_volumes(dest)[0]);
        recover_interrupted_commit(&parent, &base)?;
        let _guard = acquire_archive_lock(&parent, &base)?;
        // Metadata queries reopen the supplied path, not just the first
        // data stream. Resolve an absent set base, never an explicit file.
        let candidate = if dest.try_exists().map_err(RarError::from)? {
            dest.to_owned()
        } else {
            crate::discover_volumes(dest)[0].clone()
        };
        let reader = open(&candidate)?;
        let inputs = VolumeInputs::capture(&reader.archive)?;
        let first = inputs.paths()[0].clone();
        if parent_dir(&first) != parent || volume_base_of(&first) != base {
            return Err(RarError::invalid_state("archive changed during discovery").into());
        }
        Ok((
            Self {
                first,
                base,
                inputs,
            },
            reader,
        ))
    }

    /// Confirmed originals only, data first and then parity.
    pub fn inputs(&self) -> &[PathBuf] {
        self.inputs.paths()
    }

    /// Number of confirmed recovery rows in the input set.
    pub fn recovery_count(&self) -> usize {
        self.inputs.recovery_count()
    }

    /// Stage under the original leaf names. In particular, metadata writers
    /// never see a temporary filename, even for a single-file archive.
    pub fn stage(self) -> RarResult<StagedVolumeSet> {
        let parent = parent_dir(&self.first);
        if self.inputs.paths().is_empty() {
            recover_interrupted_commit(&parent, &self.base)?;
        }
        let leaf = self
            .first
            .file_name()
            .ok_or_else(|| RarError::format("missing volume name"))?;
        let dir = create_dir_temp(&parent, &self.base)?;
        let staged = StagedVolumeSet {
            first: dir.join(leaf),
            dir,
            parent,
            base: self.base,
            inputs: self.inputs,
        };
        for path in staged.inputs.paths() {
            let name = path
                .file_name()
                .ok_or_else(|| RarError::format("missing volume name"))?;
            fs::copy(path, staged.dir.join(name))?;
        }
        Ok(staged)
    }
}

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
        let mut options = OpenOptions::new();
        if let Some(password) = password {
            options = options.password(password);
        }
        let (source, _) =
            PreparedVolumeSet::inspect(dest, |path| ArchiveReader::open_with(path, options))?;
        source.stage()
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
    pub fn commit_paths(self) -> RarResult<Vec<PathBuf>> {
        let path = if self.first.is_file() {
            self.first.clone()
        } else {
            self.dir.join(format!("{}.rar", self.base))
        };
        self.commit_written(crate::discover_volumes(path))
    }

    /// Use the writer's actual data paths, including any renamed first part.
    /// Do not infer the output set from the spelling of the original archive.
    pub fn commit_written(self, staged: Vec<PathBuf>) -> RarResult<Vec<PathBuf>> {
        self.install(staged, false).map(|(paths, _)| paths)
    }

    /// Bind the staged bytes to the installed names before releasing the
    /// publication lock. Only callers planning destructive cleanup pay for it.
    pub fn commit_tracked(
        self,
        staged: Vec<PathBuf>,
    ) -> RarResult<(Vec<PathBuf>, Vec<crate::fs::evidence::FileProof>)> {
        self.install(staged, true)
    }

    fn install(
        self,
        mut staged: Vec<PathBuf>,
        track: bool,
    ) -> RarResult<(Vec<PathBuf>, Vec<crate::fs::evidence::FileProof>)> {
        if staged.is_empty()
            || staged.iter().any(|p| {
                p.parent() != Some(&self.dir) || !p.symlink_metadata().is_ok_and(|m| m.is_file())
            })
        {
            return Err(RarError::format("invalid staged data paths"));
        }
        // This directory was empty before staging. A legacy parity row may
        // also have a modern-looking name (e.g. x.part1.rev for x.part.rar).
        let mut data: std::collections::HashSet<_> = staged.iter().cloned().collect();
        if data.len() != staged.len() {
            return Err(RarError::format("duplicate staged data path"));
        }
        // A later edit can resplit a set. Never publish a prefix even if
        // verification could read all of the parts in the private directory.
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            if data.remove(&path) {
                continue;
            }
            if !entry.file_type()?.is_file()
                || !path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("rev"))
            {
                return Err(RarError::invalid_state(
                    "unexpected file in staged volume set",
                ));
            }
            staged.push(path);
        }
        if !data.is_empty() {
            return Err(RarError::invalid_state("missing staged data volume"));
        }
        let install: Vec<_> = staged
            .into_iter()
            .map(|path| {
                let dest = self.parent.join(path.file_name().expect("staged volume"));
                (path, dest)
            })
            .collect();
        let mut commit = EditCommit::default();
        let mut proofs = Vec::new();
        if track {
            for (path, _) in &install {
                proofs.push(crate::fs::evidence::FileProof::capture(path)?);
            }
            commit.begin_publication();
        }
        commit.install_set(&self.parent, &self.base, &install, &self.inputs)?;
        let paths: Vec<_> = install.into_iter().map(|(_, dest)| dest).collect();
        for (path, proof) in paths.iter().zip(&proofs) {
            proof.check_entry(path)?;
        }
        Ok((paths, proofs))
    }
}

impl Drop for StagedVolumeSet {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
