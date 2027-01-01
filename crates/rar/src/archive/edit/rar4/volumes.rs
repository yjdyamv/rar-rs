//! Journal data and recovery volumes together for both RAR4 edit paths.

use std::fs;
use std::path::{Path, PathBuf};

use crate::archive::RarArchive;
use crate::error::{RarError, RarResult};
use crate::fs::atomic::{commit_files, create_dir_temp, parent_dir, recover_interrupted_commit};
use crate::fs::volume::{stale_volume_paths, volume_base_of};
use crate::recovery::volumes::rar4::{rev_name_belongs_to_set, stage_recovery_volumes_for_set};

pub(super) enum VolumeEdit {
    Headers,
    Repack,
}

/// Keep final leaf names in a private directory: the parity builder derives
/// numbering and padding from the first staged data volume. On failure this
/// guard also owns any partial rewrite; on success only the directory remains.
pub(super) struct VolumeStage {
    parent: PathBuf,
    base: String,
    dir: PathBuf,
}

impl Drop for VolumeStage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl VolumeStage {
    pub(super) fn new(first: &Path) -> RarResult<Self> {
        let parent = parent_dir(first);
        let base = volume_base_of(first);
        recover_interrupted_commit(&parent, &base)?;
        let dir = create_dir_temp(&parent, &base)?;
        Ok(Self { parent, base, dir })
    }

    pub(super) fn writer_path(&self) -> PathBuf {
        self.dir.join(format!("{}.rar", self.base))
    }

    pub(super) fn volume_path(&self, volume: &Path) -> RarResult<PathBuf> {
        let name = volume
            .file_name()
            .ok_or_else(|| RarError::format("missing volume name"))?;
        Ok(self.dir.join(name))
    }

    pub(super) fn commit(
        self,
        archive: &mut RarArchive,
        mut staged: Vec<PathBuf>,
        edit: VolumeEdit,
    ) -> RarResult<Vec<PathBuf>> {
        let destination = |path: &PathBuf| {
            self.parent
                .join(path.file_name().expect("staged volume name"))
        };
        let data: Vec<_> = staged.iter().map(destination).collect();
        let mut retire = stale_volume_paths(
            &self.parent,
            &self.base,
            true,
            &data,
            &rev_name_belongs_to_set,
        );
        let is_rev = |path: &PathBuf| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("rev"))
        };
        let old_revs = retire.iter().filter(|path| is_rev(path)).count();
        let count = match edit {
            VolumeEdit::Headers => {
                // Header rewrites never retire data (including salvage sets).
                retire.retain(is_rev);
                old_revs
            }
            // A repack can shrink to one part, which cannot carry a REV set.
            VolumeEdit::Repack if data.len() < 2 => 0,
            VolumeEdit::Repack => {
                // Preserve the recovery ratio, capped at one REV per part.
                let old_count = archive.volume_paths.len().max(1);
                (old_revs.min(old_count) * data.len()).div_ceil(old_count)
            }
        };
        if count != 0 {
            let parity = stage_recovery_volumes_for_set(&staged, count)?;
            retire.retain(|path| !parity.iter().any(|rev| rev.file_name() == path.file_name()));
            staged.extend(parity);
        }
        let install: Vec<_> = staged
            .into_iter()
            .map(|path| {
                let final_path = destination(&path);
                (path, final_path)
            })
            .collect();
        // A blocked destination or retirement is a retryable staging failure,
        // not an attempted commit. Never park a directory as an old volume.
        for path in install.iter().map(|(_, path)| path).chain(&retire) {
            match path.symlink_metadata() {
                Ok(meta) if !meta.is_file() => {
                    return Err(RarError::Io(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        format!("{}: refusing to replace a non-file volume", path.display()),
                    )));
                }
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(error.into());
                }
                _ => {}
            }
        }
        archive.check_cancel()?;
        archive
            .edit_commit
            .install(|| commit_files(&self.parent, &self.base, &install, &retire))?;
        Ok(data)
    }
}
