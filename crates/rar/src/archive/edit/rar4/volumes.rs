//! Journal data and recovery volumes together for both RAR4 edit paths.

use std::fs;
use std::path::{Path, PathBuf};

use crate::archive::RarArchive;
use crate::archive::edit::volumes::VolumeInputs;
use crate::error::{RarError, RarResult};
use crate::fs::atomic::{create_dir_temp, parent_dir, recover_interrupted_commit};
use crate::fs::volume::volume_base_of;
use crate::recovery::volumes::rar4::stage_recovery_volumes_for_set;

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
        let inputs = VolumeInputs::capture(archive)?;
        let old_revs = inputs.recovery_count();
        let count = match edit {
            VolumeEdit::Headers => old_revs,
            // A repack can shrink to one part, which cannot carry a REV set.
            VolumeEdit::Repack if data.len() < 2 => 0,
            VolumeEdit::Repack => {
                // Preserve the recovery ratio, capped at one REV per part.
                let old_count = archive.volume_paths.len().max(1);
                (old_revs.min(old_count) * data.len()).div_ceil(old_count)
            }
        };
        if count != 0 {
            staged.extend(stage_recovery_volumes_for_set(&staged, count)?);
        }
        let install: Vec<_> = staged
            .into_iter()
            .map(|path| {
                let final_path = destination(&path);
                (path, final_path)
            })
            .collect();
        archive.check_cancel()?;
        archive
            .edit_commit
            .install_set(&self.parent, &self.base, &install, &inputs)?;
        Ok(data)
    }
}
