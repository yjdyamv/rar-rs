//! Projections of the CLI's validated writer policy onto the two paths
//! which retain old members. Exposed only through `internal::staging`.

use super::{AppendOptions, ArchiveWriter, CompressionLevel, WriterOptions};
use crate::archive::{EditOptions, EditPlan, EntryId};
use crate::engine::MetadataSettings;
use crate::error::RarResult;
use crate::options::{AppendSettings, CreateOptions, DictionarySize, Hooks, ReplacementEncoding};

/// Resolve against the inspected container before changing its catalog.
pub struct WriteFormat {
    policy: CreateOptions,
    metadata: MetadataSettings,
    dictionary: Option<DictionarySize>,
    hooks: Hooks,
}

impl WriteFormat {
    /// Validate the whole request without opening a file.
    pub fn resolve(
        options: &WriterOptions,
        original_atimes: std::collections::HashMap<std::path::PathBuf, std::time::SystemTime>,
    ) -> RarResult<Self> {
        let policy = options.validated_policy()?;
        Ok(Self {
            metadata: MetadataSettings {
                original_atimes,
                ..MetadataSettings::from(&policy)
            },
            policy,
            dictionary: options.dictionary_size,
            hooks: options.hooks.clone(),
        })
    }

    /// Once slot replacements are bound, hand the same snapshot to the
    /// remaining paths without cloning a potentially large map.
    pub fn bind_access_times(&mut self, writer: &mut ArchiveWriter) -> RarResult<()> {
        writer.apply(|archive| {
            archive.write_ctx_mut().meta.original_atimes =
                std::mem::take(&mut self.metadata.original_atimes);
            Ok(())
        })
    }

    /// Validate REV capability and SFX layout without materializing parity
    /// until the CLI has finished changing the staged data volumes.
    pub fn defer_parity(mut options: WriterOptions) -> WriterOptions {
        options.policy.recovery_volumes = crate::options::RecoveryVolumesChoice::Deferred;
        options
    }

    /// Retain the existing volume schedule. Archive services are applied to
    /// the final catalog, after replacement and append have both finished.
    pub fn append_options(&self) -> AppendOptions {
        let p = &self.policy;
        AppendOptions {
            policy: AppendSettings {
                password: p.password.clone(),
                volume_sizes: p.volume_sizes.clone(),
                dictionary_size: self.dictionary,
                force_v70: p.force_v70,
                rar4_dict_bits: p.rar4_dict_bits,
                save_archive_metadata: p.save_archive_metadata,
                archive_metadata_time: p.archive_metadata_time,
                archive_metadata_base: None,
                save_ctime: p.save_ctime,
                save_atime: p.save_atime,
                save_mtime: p.save_mtime,
                time_precision: p.time_precision,
                save_owner: p.save_owner,
                save_streams: p.save_streams,
                ignore_attributes: p.ignore_attributes,
                blake2: p.blake2,
                filters: p.filters,
            },
            thread_count: p.threads.map(Into::into),
            hooks: self.hooks.clone(),
        }
    }

    /// Bind source metadata and encoding to exact slots, not names or
    /// solid neighbors. The same handle supplies both metadata and bytes.
    pub fn plan_replacements<'a>(
        &self,
        mut plan: EditPlan,
        encrypt: bool,
        files: impl IntoIterator<Item = (EntryId, CompressionLevel, &'a std::path::Path)>,
    ) -> RarResult<(EditPlan, EditOptions)> {
        let mut options = EditOptions::new().allow_replacement_password_change(true);
        options.encrypt_replacements = encrypt;
        for (id, level, path) in files {
            let encoding = ReplacementEncoding {
                level,
                blake2: self.policy.blake2,
                dict_size_log: self.policy.dict_size_log,
                dict_size_bytes: self.policy.dict_size_bytes,
                force_v70: self.policy.force_v70,
            };
            let (file, bytes) =
                crate::archive::edit::rar5::IncomingFile::read(path, &self.metadata, encoding)?;
            plan = plan.replace_raw(id, bytes, file.metadata.mtime, 0);
            options.replacement_files.insert(id, file);
        }
        Ok((plan, options))
    }

    /// A metadata rewrite must use the same quick-open rule as creation.
    pub fn metadata_options(&self) -> EditOptions {
        let mut options = EditOptions::new();
        if self.policy.compression.is_rar50_plus() {
            options.quick_open = Some(self.policy.quick_open);
        }
        options
    }
}
