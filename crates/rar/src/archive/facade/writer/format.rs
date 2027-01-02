//! CLI-only bridge from a selected source catalog to one fresh destination.
//! Public editor operations still own their bytes and install in place.
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::{ArchiveWriter, CompressionLevel, WriterOptions};
use crate::archive::edit::rar5::{IncomingFile, Replacement};
use crate::archive::{ArchiveReader, EditOptions, EditPlan, EntryId, RarArchive};
use crate::error::{RarError, RarResult};
use crate::options::{CreateOptions, Hooks};

/// A validated output policy and deferred, catalog-bound replacements.
pub struct WriteFormat {
    policy: CreateOptions,
    hooks: Hooks,
    original_atimes: HashMap<PathBuf, SystemTime>,
    files: Vec<(EntryId, IncomingFile)>,
}

impl WriteFormat {
    /// Validate creation policy once, before collecting path inputs.
    pub fn resolve(
        options: WriterOptions,
        original_atimes: HashMap<PathBuf, SystemTime>,
    ) -> RarResult<Self> {
        let (policy, hooks) = options.into_policy()?;
        Ok(Self {
            policy,
            hooks,
            original_atimes,
            files: Vec::new(),
        })
    }

    /// Reserve the recovery layout but build parity only after final naming.
    pub fn defer_parity(mut options: WriterOptions) -> WriterOptions {
        options.policy.recovery_volumes = crate::options::RecoveryVolumesChoice::Deferred;
        options
    }

    /// Reuse the same split schedule as ordinary edits and appends.
    pub fn inherited_limits(reader: &ArchiveReader) -> RarResult<Vec<u64>> {
        crate::archive::edit::volumes::inherited_limits(&reader.archive.volume_paths)
    }

    /// Whether a path can occupy this exact physical member slot.
    pub fn replaceable(reader: &ArchiveReader, id: EntryId) -> RarResult<bool> {
        let source = &reader.archive;
        let index = source.entries.resolve(id)?;
        Ok(source.is_rar50_plus() && source.is_replaceable_file(index))
    }

    /// Do not read payloads or hold a descriptor per input during planning.
    pub fn replace_file(
        &mut self,
        id: EntryId,
        level: CompressionLevel,
        path: &Path,
    ) -> RarResult<()> {
        self.files
            .push((id, IncomingFile::capture(path, level.get())?));
        Ok(())
    }

    /// A change in final volume numbering can require an origin correction.
    pub fn metadata_options(&self) -> EditOptions {
        let mut options = EditOptions::new();
        if self.policy.compression.is_rar50_plus() {
            options.quick_open = Some(self.policy.quick_open);
        }
        options
    }

    /// Emit surviving members directly into the private output. Leave it
    /// open for the ordinary batch writer; no intermediate archive is sealed.
    pub fn begin(
        self,
        path: &Path,
        prefix: Option<(File, u64)>,
        original: Option<ArchiveReader>,
        plan: EditPlan,
        comment: Option<Vec<u8>>,
    ) -> RarResult<ArchiveWriter> {
        let Self {
            mut policy,
            hooks,
            original_atimes,
            files,
        } = self;
        // Preserve the numbered first part when an existing set shrinks.
        // Only a fresh creation may drop the volume envelope at close.
        if original.is_some() {
            policy.demote_single_volume = false;
        }
        let modern = policy.compression.is_rar50_plus();
        let quick_open = policy.quick_open;
        let origin = policy.save_archive_metadata;
        let single_rewrite = original.is_some() && modern && policy.volume_size.is_none();
        // A single modern archive retains its original encryption header,
        // locator-independent extras and ciphertext. Other outputs start
        // with the regular creation header, including per-volume locators.
        let mut output = if single_rewrite {
            RarArchive::new_with_options(path.to_owned(), policy)?
        } else {
            RarArchive::create_prefixed(path, policy, prefix)?
        };
        output.write_ctx_mut().meta.original_atimes = original_atimes;
        super::options::install_writer_hooks(hooks, &mut output);
        let mut writer = ArchiveWriter {
            archive: Some(output),
            path: path.to_owned(),
        };
        writer.apply(|output| {
            output.check_cancel()?;
            let Some(mut reader) = original else {
                if !plan.is_empty() || !files.is_empty() {
                    return Err(RarError::StaleEntryId);
                }
                if modern {
                    output.write_prefix_comment(comment.as_deref())?;
                } else {
                    output.set_rar4_writer_comment(comment);
                }
                return Ok(());
            };
            let source = &mut reader.archive;
            if source.family != output.family
                || source.is_rar13()
                || (source.volume_paths.len() > 1)
                    != output.write_ctx().output.volume_size.is_some()
            {
                return Err(RarError::invalid_option(
                    "rewrite layout does not match source",
                ));
            }
            if !modern {
                if !files.is_empty() {
                    return Err(RarError::unsupported("legacy path replacement"));
                }
                let edit = source.resolve_rar4(plan)?;
                output.set_rar4_writer_comment(comment);
                return source.write_legacy_survivors(output, edit);
            }
            let mut edit = source.resolve_rar5(plan.set_archive_origin(origin))?;
            edit.archive.comment = comment;
            edit.archive.quick_open = Some(quick_open);
            edit.archive.force_rr = Some(output.recovery_percent.unwrap_or(0));
            edit.allow_replacement_password_change = true;
            for (id, file) in files {
                let idx = source.entries.resolve(id)?;
                if edit
                    .replacements
                    .insert(idx, Replacement::File(file))
                    .is_some()
                {
                    return Err(RarError::invalid_option("duplicate replacement slot"));
                }
            }
            source.write_modern_survivors(output, edit)
        })?;
        Ok(writer)
    }
}
