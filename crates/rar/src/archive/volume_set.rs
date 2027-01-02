//! Volume-set staging for the CLI's transactional rewrite flows.

use std::fs;
use std::path::{Path, PathBuf};

use super::edit::outcome::EditCommit;
use super::edit::volumes::VolumeInputs;
use super::{ArchiveReader, OpenOptions};
use crate::error::{RarError, RarResult};
use crate::fs::atomic::{PrivateDirectory, parent_dir, recover_and_lock};
use crate::fs::volume::volume_base_of;

/// Bind the catalog used for selection to the inputs verified at publication.
/// No temporary directory or archive copy is needed for a no-op selection.
pub struct PreparedVolumeSet {
    first: PathBuf,
    base: String,
    inputs: VolumeInputs,
}

impl PreparedVolumeSet {
    /// Require an existing set (used by operations that cannot create).
    pub fn inspect<E: From<RarError>>(
        dest: &Path,
        open: impl FnOnce(&Path) -> Result<ArchiveReader, E>,
    ) -> Result<(Self, ArchiveReader), E> {
        let (source, reader) = Self::prepare(dest, open)?;
        let reader = reader
            .ok_or_else(|| RarError::from(std::io::Error::from(std::io::ErrorKind::NotFound)))?;
        Ok((source, reader))
    }

    /// Decide create vs update only after recovery. The catalog (or absence
    /// of a target) and the set of competing names share one lock interval.
    pub fn prepare<E: From<RarError>>(
        dest: &Path,
        open: impl FnOnce(&Path) -> Result<ArchiveReader, E>,
    ) -> Result<(Self, Option<ArchiveReader>), E> {
        let parent = parent_dir(dest);
        let base = volume_base_of(dest);
        let _guard = recover_and_lock(&parent, &base)?;
        let exists = dest.try_exists().map_err(RarError::from)?;
        let vacant = || -> Result<_, E> {
            Ok((
                Self {
                    first: dest.to_owned(),
                    base: base.clone(),
                    inputs: VolumeInputs::vacant(dest)?,
                },
                None,
            ))
        };
        let reader = if exists {
            open(dest)?
        } else {
            let paths = crate::discover_volumes(dest);
            let first = &paths[0];
            if first.file_name() == dest.file_name() || dest.is_symlink() {
                // A directory scan may resolve a dangling `set.rar` as
                // `./set.rar`. That isn't a discovered numbered volume.
                return vacant();
            }
            // A rewrite may leave a complete set with only part 1. It is
            // still the base's target. A standalone file merely named like
            // a first part is not, even if a second neighbour also exists.
            let reader = open(first)?;
            if !reader.is_volume_set() {
                return vacant();
            }
            if reader.archive.read_ctx().confirmed_volumes == 0 {
                return Err(RarError::invalid_state("unconfirmed first volume").into());
            }
            reader
        };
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
            Some(reader),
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
        let count = self.inputs().len();
        self.stage_prefix(count)
    }

    /// Start an empty output while retaining authority over the original set.
    /// The caller reads survivors directly from the immutable source catalog.
    pub fn stage_output(self) -> RarResult<StagedVolumeSet> {
        self.stage_prefix(0)
    }

    fn stage_prefix(self, count: usize) -> RarResult<StagedVolumeSet> {
        let parent = parent_dir(&self.first);
        let leaf = self
            .first
            .file_name()
            .ok_or_else(|| RarError::format("missing volume name"))?;
        let dir = PrivateDirectory::create(&parent, &self.base)?;
        let staged = StagedVolumeSet {
            first: dir.path().join(leaf),
            dir,
            parent,
            base: self.base,
            inputs: self.inputs,
        };
        for path in &staged.inputs.paths()[..count] {
            let name = path
                .file_name()
                .ok_or_else(|| RarError::format("missing volume name"))?;
            fs::copy(path, staged.dir.path().join(name))?;
        }
        Ok(staged)
    }
}

/// A private copy of the confirmed data and parity rows. The operation may
/// change numbering, shrink the set or expand a single file into a set.
/// Publication must still compare against the original, not the staged set.
pub struct StagedVolumeSet {
    dir: PrivateDirectory,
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
            self.dir.path().join(format!("{}.rar", self.base))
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
                p.parent() != Some(self.dir.path())
                    || !p.symlink_metadata().is_ok_and(|m| m.is_file())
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
        for entry in fs::read_dir(self.dir.path())? {
            let entry = entry?;
            if self.dir.owns_marker(&entry) {
                continue;
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::atomic::write_commit_journal;
    use crate::{
        ArchiveVersion, ArchiveWriter, CompressionLevel, EntryWriteOptions, WriterOptions,
    };

    #[test]
    fn first_retry_rediscovers_the_target_after_rollback() {
        for version in [
            ArchiveVersion::V14,
            ArchiveVersion::V29,
            ArchiveVersion::V50,
        ] {
            for existing in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let parent = dir.path();
                let dest = parent.join("set.rar");
                let mut writer = ArchiveWriter::create_with(
                    &dest,
                    WriterOptions::new().compression(version).volume_size(4096),
                )
                .unwrap();
                writer
                    .add_bytes_with(
                        "old",
                        &[5; 12000],
                        EntryWriteOptions::new().compression_level(CompressionLevel::STORE),
                    )
                    .unwrap();
                let paths = writer.finish().unwrap().into_volume_paths();
                assert!(paths.len() >= 3);
                let originals: Vec<_> = paths.iter().map(|path| fs::read(path).unwrap()).collect();
                let workspace = PrivateDirectory::create(parent, "set").unwrap();
                let mut install = Vec::new();
                let mut backups = Vec::new();
                for (i, path) in paths.iter().enumerate() {
                    let stage = workspace.path().join(path.file_name().unwrap());
                    if existing {
                        backups.push((parent.join(format!("backup-{i}")), path.clone()));
                        fs::write(&stage, b"replacement").unwrap();
                    } else {
                        fs::rename(path, &stage).unwrap();
                    }
                    install.push((stage, path.clone()));
                }
                write_commit_journal(parent, "set", &backups, &install, &[]).unwrap();
                if existing {
                    // An update interrupted after the last park looks vacant.
                    for (backup, original) in backups {
                        fs::rename(original, backup).unwrap();
                    }
                } else {
                    // Two visible parts of a fresh create look like an existing set.
                    for (stage, path) in &install[..2] {
                        fs::rename(stage, path).unwrap();
                    }
                }
                // The first retry uses the logical name. Re-enter recovery
                // through part one as well: it must observe the same decision
                // and the same contents, not merely the same directory names.
                for entry in [&dest, &paths[0]] {
                    let (prepared, reader) =
                        PreparedVolumeSet::prepare(entry, |p| ArchiveReader::open(p)).unwrap();
                    assert_eq!(reader.is_some(), existing, "{version:?} {entry:?}");
                    assert!(!workspace.path().exists());
                    if let Some(mut reader) = reader {
                        assert_eq!(prepared.inputs(), paths);
                        let id = reader.unique_entry("old").unwrap();
                        assert!(reader.read_entry(id).unwrap() == [5; 12000]);
                        for (path, bytes) in paths.iter().zip(&originals) {
                            assert_eq!(&fs::read(path).unwrap(), bytes);
                        }
                    } else {
                        assert_eq!(fs::read_dir(parent).unwrap().count(), 0);
                    }
                }
            }
        }
    }
}
