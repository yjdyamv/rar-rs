//! Projections of the CLI's validated writer policy onto the two paths
//! which retain old members. Exposed only through `internal::staging`.

use super::{AppendOptions, CompressionLevel, WriterOptions};
use crate::archive::{EditOptions, EntryId};
use crate::error::RarResult;
use crate::options::{AppendSettings, CreateOptions, DictionarySize, Hooks, ReplacementEncoding};

/// Resolve against the inspected container before changing its catalog.
pub struct WriteFormat {
    policy: CreateOptions,
    dictionary: Option<DictionarySize>,
    hooks: Hooks,
}

impl WriteFormat {
    /// Validate the whole request without opening a file.
    pub fn resolve(options: &WriterOptions) -> RarResult<Self> {
        Ok(Self {
            policy: options.validated_policy()?,
            dictionary: options.dictionary_size,
            hooks: options.hooks.clone(),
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

    /// Bind the incoming encoding to exact slots, not names or solid neighbors.
    pub fn replacement_options(
        &self,
        encrypt: bool,
        levels: impl IntoIterator<Item = (EntryId, CompressionLevel)>,
    ) -> EditOptions {
        let mut options = EditOptions::new().allow_replacement_password_change(true);
        options.encrypt_replacements = encrypt;
        for (id, level) in levels {
            options.replacement_encoding.insert(
                id,
                ReplacementEncoding {
                    level,
                    blake2: self.policy.blake2,
                    dict_size_log: self.policy.dict_size_log,
                    dict_size_bytes: self.policy.dict_size_bytes,
                    force_v70: self.policy.force_v70,
                },
            );
        }
        options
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
