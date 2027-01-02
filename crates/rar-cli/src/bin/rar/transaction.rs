//! The publication boundary shared by `a/m/mf/u/f`. The catalog used for
//! selection and the replacement authority are captured together. Only a
//! successful commit yields the output list needed for logs and cleanup.

use std::path::{Path, PathBuf};

use crate::archive_ops::{OpenPurpose, refuse_damaged};
use crate::error::{CliError, CliResult, EXIT_CREATE};
use crate::runtime::CliContext;
use rar_rs::internal::staging::PreparedVolumeSet;
use rar_rs::{ArchiveReader, RarError};

pub(crate) struct Target {
    path: PathBuf,
    source: PreparedVolumeSet,
}

impl Target {
    pub fn inspect(
        path: &Path,
        password: Option<&str>,
        ctx: &mut CliContext,
    ) -> CliResult<(Self, Option<ArchiveReader>)> {
        if path
            .parent()
            .is_some_and(|p| !p.as_os_str().is_empty() && !p.is_dir())
        {
            return Err(crate::update::missing_archive(path));
        }
        let (source, reader) = PreparedVolumeSet::prepare(path, |path| -> CliResult<_> {
            let mut reader = ctx.open(path, password, OpenPurpose::CreateSource)?.reader;
            crate::edit::require_mutable(reader.container_version())?;
            if reader.is_locked()? {
                return Err(CliError::from(RarError::ArchiveLocked).context("update"));
            }
            refuse_damaged(&reader)?;
            Ok(reader)
        })?;
        if !ctx.protected_log_paths.is_empty() {
            ctx.protected_log_paths.extend_from_slice(source.inputs());
        }
        Ok((
            Self {
                path: path.to_owned(),
                source,
            },
            reader,
        ))
    }

    pub fn inputs(&self) -> &[PathBuf] {
        self.source.inputs()
    }
    pub fn data(&self) -> &[PathBuf] {
        &self.inputs()[..self.inputs().len() - self.source.recovery_count()]
    }
    pub fn recovery_count(&self) -> usize {
        self.source.recovery_count()
    }

    /// Run all fallible archive operations in the private directory. The
    /// returned data names may differ from the inputs (padding, SFX, repack).
    pub fn publish(
        self,
        ctx: &mut CliContext,
        track: bool,
        operation: impl FnOnce(&Path, &mut CliContext) -> CliResult<Vec<PathBuf>>,
    ) -> CliResult<Published> {
        let fresh = self.inputs().is_empty();
        let staged = self.source.stage_output().map_err(|error| {
            if fresh {
                CliError::with_fixed_code(
                    format!("Cannot create {}: {error}", self.path.display()),
                    EXIT_CREATE,
                )
            } else {
                CliError::from(error)
            }
        })?;
        let data = operation(staged.path(), ctx)?;
        if ctx.cancel().is_some_and(rar_rs::CancelToken::is_cancelled) {
            return Err(RarError::Cancelled.into());
        }
        let data_count = data.len();
        let (mut paths, proofs) = if track {
            staged.commit_tracked(data)?
        } else {
            (staged.commit_written(data)?, Vec::new())
        };
        if !ctx.protected_log_paths.is_empty() {
            ctx.protected_log_paths.extend_from_slice(&paths);
        }
        // Keep the spelling of the supplied parent (`name.rar` vs `./name.rar`).
        for path in &mut paths {
            *path = self
                .path
                .with_file_name(path.file_name().expect("installed volume"));
        }
        Ok(Published {
            paths,
            data_count,
            proofs,
        })
    }
}

pub(crate) struct Published {
    paths: Vec<PathBuf>,
    data_count: usize,
    proofs: Vec<rar_rs::internal::staging::FileProof>,
}

impl Published {
    pub fn cleanup(
        &self,
        verify_sources: impl FnOnce() -> CliResult<()>,
        action: impl FnOnce() -> CliResult<()>,
    ) -> CliResult<()> {
        if self.proofs.is_empty() {
            return action();
        }
        crate::cleanup::locked(&self.paths[0], || {
            for (path, proof) in self.paths.iter().zip(&self.proofs) {
                proof.verify(path).map_err(|e| {
                    crate::cleanup::refused(format!("published volume {}: {e}", path.display()))
                })?;
            }
            verify_sources()?;
            // The source pass can be long. Recheck all installed names
            // before permitting the first deletion.
            for (path, proof) in self.paths.iter().zip(&self.proofs) {
                proof.check_entry(path).map_err(crate::cleanup::refused)?;
            }
            action()
        })
    }
    pub fn data(&self) -> &[PathBuf] {
        &self.paths[..self.data_count]
    }
    pub fn all(&self) -> &[PathBuf] {
        &self.paths
    }
}
