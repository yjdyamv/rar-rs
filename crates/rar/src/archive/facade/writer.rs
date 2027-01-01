//! Typed, transactional archive writer built on the internal `RarArchive`
//! engine.

mod entry;
mod format;
mod options;

pub use format::WriteFormat;

use std::path::{Path, PathBuf};

use crate::archive::{BatchEntry, RarArchive};
use crate::error::{RarError, RarResult};
pub use entry::{EntryWriteOptions, RedirectMember, WriteEntry, WriteReport};
pub use options::{AppendOptions, CompressionLevel, SolidMode, ThreadCount, WriterOptions};

/// A role-specific archive writer with explicit transactional commit.
///
/// Dropping this type aborts the transaction and removes staging files. Any
/// failed add operation also aborts and poisons the writer; only [`Self::finish`]
/// can commit output to final paths.
pub struct ArchiveWriter {
    archive: Option<RarArchive>,
    path: PathBuf,
}

impl std::fmt::Debug for ArchiveWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArchiveWriter")
            .field(
                "path",
                &self.archive.as_ref().map(|archive| archive.path.as_path()),
            )
            .field(
                "entries",
                &self.archive.as_ref().map(|archive| archive.entries.len()),
            )
            .finish_non_exhaustive()
    }
}

// The typed writer role delegates to the internal `RarArchive` engine
// (create, add*, close). The engine is crate-internal below the facades
// (ADR 0006); the delegation seam and this module are the supported API.
impl ArchiveWriter {
    /// Begin creating an archive with default [`WriterOptions`].
    pub fn create(path: impl AsRef<Path>) -> RarResult<Self> {
        Self::create_with(path, WriterOptions::default())
    }

    /// Validate options and begin creating an archive.
    pub fn create_with(path: impl AsRef<Path>, options: WriterOptions) -> RarResult<Self> {
        Self::create_prefixed(path.as_ref(), options, None)
    }

    pub(crate) fn create_prefixed(
        path: &Path,
        options: WriterOptions,
        prefix: Option<(std::fs::File, u64)>,
    ) -> RarResult<Self> {
        let path = path.to_path_buf();
        let (policy, hooks) = options.into_policy()?;
        let mut archive = match prefix {
            Some(prefix) => RarArchive::create_prefixed(&path, policy, Some(prefix))?,
            None => RarArchive::create_with_options(&path, policy)?,
        };
        options::install_writer_hooks(hooks, &mut archive);
        Ok(Self {
            archive: Some(archive),
            path,
        })
    }

    /// Begin appending to an existing single-volume archive (RAR5, or the
    /// legacy RAR 1.5–4.x container through its append path) with default
    /// [`AppendOptions`]. A multi-volume set is rebuilt whole; see
    /// [`Self::append_with`].
    pub fn append(path: impl AsRef<Path>) -> RarResult<Self> {
        Self::append_with(path, AppendOptions::default())
    }

    /// Validate options and begin appending to an existing archive. Works for
    /// single-volume RAR5 and legacy RAR4 containers; a multi-volume set is
    /// rebuilt as a whole set (every member copied verbatim into fresh
    /// volumes). [`AppendOptions::volume_size`] reshapes the archive into a set
    /// of the requested size.
    pub fn append_with(path: impl AsRef<Path>, options: AppendOptions) -> RarResult<Self> {
        let path = path.as_ref().to_path_buf();
        let AppendOptions {
            policy,
            thread_count,
            hooks,
        } = options;
        let dictionary = crate::archive::session::write::rar5_dictionary_fields(
            policy.force_v70,
            policy.dictionary_size,
        );
        let mut archive = RarArchive::open_append_options(&path, policy)?;
        let configure = (|| {
            if dictionary != (None, None) {
                archive.set_dictionary(dictionary.0, dictionary.1)?;
            }
            if let Some(count) = thread_count {
                archive.set_compression_threads(Some(count.get()))?;
            }
            Ok(())
        })();
        if let Err(error) = configure {
            archive.abort();
            return Err(error);
        }
        options::install_writer_hooks(hooks, &mut archive);
        Ok(Self {
            archive: Some(archive),
            path,
        })
    }

    /// Path this writer was created or opened at.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Add a filesystem path with default entry options, recursively
    /// traversing directories.
    pub fn add_path(&mut self, path: impl AsRef<Path>) -> RarResult<()> {
        self.add_path_with(path, EntryWriteOptions::default())
    }

    /// Add a filesystem path with explicit entry options, recursively
    /// traversing directories.
    pub fn add_path_with(
        &mut self,
        path: impl AsRef<Path>,
        options: EntryWriteOptions,
    ) -> RarResult<()> {
        let path = path.as_ref();
        let result = self.apply(|archive| archive.add_path(path, options.level().get()));
        add_path_io_context(result, "read", path)
    }

    /// Add a filesystem path under a custom archive name with default options.
    pub fn add_path_as(&mut self, path: impl AsRef<Path>, name: &str) -> RarResult<()> {
        self.add_path_as_with(path, name, EntryWriteOptions::default())
    }

    /// Add a filesystem path under a custom archive name with explicit options.
    pub fn add_path_as_with(
        &mut self,
        path: impl AsRef<Path>,
        name: &str,
        options: EntryWriteOptions,
    ) -> RarResult<()> {
        let path = path.as_ref();
        let result = self.apply(|archive| archive.add_path_as(path, name, options.level().get()));
        add_path_io_context(result, "read", path)
    }

    /// Add in-memory bytes under an archive member name with default options.
    pub fn add_bytes(&mut self, name: &str, data: &[u8]) -> RarResult<()> {
        self.add_bytes_with(name, data, EntryWriteOptions::default())
    }

    /// Add in-memory bytes under an archive member name with explicit options.
    pub fn add_bytes_with(
        &mut self,
        name: &str,
        data: &[u8],
        options: EntryWriteOptions,
    ) -> RarResult<()> {
        self.apply(|archive| archive.add_bytes(name, data, options.level().get()))
    }

    /// Add a directory header using the path's basename as its archive name,
    /// without recursively adding its children.
    pub fn add_directory(&mut self, path: impl AsRef<Path>) -> RarResult<()> {
        let path = path.as_ref();
        let name = path
            .file_name()
            .ok_or_else(|| RarError::invalid_option("directory path has no file name"))?
            .to_string_lossy()
            .into_owned();
        let result = self.apply(|archive| archive.add_directory(path, &name));
        add_path_io_context(result, "read metadata", path)
    }

    /// Add a directory header under an explicit archive name, without
    /// recursively adding its children.
    pub fn add_directory_as(&mut self, path: impl AsRef<Path>, name: &str) -> RarResult<()> {
        let path = path.as_ref();
        let result = self.apply(|archive| archive.add_directory(path, name));
        add_path_io_context(result, "read metadata", path)
    }

    /// Add a link/copy redirect member using a named [`crate::RedirectType`] and
    /// optional metadata.
    pub fn add_redirect(&mut self, member: RedirectMember<'_>) -> RarResult<()> {
        self.apply(|archive| {
            archive.add_redirect_with_time_and_size(
                member.name,
                member.kind.code(),
                member.target,
                member.size,
                member.mtime,
                member.mtime_ns,
            )
        })
    }

    /// Queue the archive comment written ahead of every member. Supported by
    /// the legacy RAR4 and RAR 1.3/1.4 create paths (their comment precedes
    /// the first member header); RAR5 returns [`RarError::Unsupported`] —
    /// finish the archive and attach the comment with
    /// [`ArchiveEditor::apply`](crate::ArchiveEditor::apply) and
    /// [`EditPlan::set_comment`](crate::EditPlan::set_comment), or use
    /// [`set_volume_comment`](crate::set_volume_comment) on an existing
    /// volume. The restriction is explicit rather than a half-effective queue.
    pub fn set_archive_comment(&mut self, comment: impl Into<Vec<u8>>) -> RarResult<()> {
        self.queue_archive_comment(Some(comment.into()))
    }

    /// Remove a previously queued archive comment. Uses the same create-only
    /// restriction as [`Self::set_archive_comment`].
    pub fn clear_archive_comment(&mut self) -> RarResult<()> {
        self.queue_archive_comment(None)
    }

    fn queue_archive_comment(&mut self, comment: Option<Vec<u8>>) -> RarResult<()> {
        self.apply(|archive| {
            archive.family.capabilities().queue_comment.require()?;
            archive.set_rar4_writer_comment(comment);
            Ok(())
        })
    }

    /// Add borrowed entries in order, preserving duplicate names.
    pub fn add_batch(&mut self, entries: &[WriteEntry<'_>]) -> RarResult<()> {
        let legacy: Vec<_> = entries
            .iter()
            .map(|entry| match *entry {
                WriteEntry::Bytes {
                    name,
                    data,
                    options,
                } => BatchEntry::Bytes {
                    name,
                    data,
                    level: options.level().get(),
                },
                WriteEntry::Path {
                    path,
                    name,
                    options,
                } => BatchEntry::File {
                    path,
                    name,
                    level: options.level().get(),
                },
                WriteEntry::Directory { path, name } => BatchEntry::Directory { path, name },
            })
            .collect();
        self.apply(|archive| archive.add_batch(&legacy))
    }

    /// Finalize the transaction and commit the staged output to its final
    /// path(s), returning the final data paths in volume order.
    ///
    /// Commit granularity: a single-volume archive appears at its final path
    /// atomically (the whole file is moved into place). A multi-volume set is
    /// committed as one transaction: pre-existing volumes are parked, the
    /// staged set is installed, and any error restores the previous set, so a
    /// failed commit never leaves a mix of old and new parts. A shorter
    /// overwrite retires the leftovers of a longer previous set, and the
    /// stale `.rev` files of an overwritten set go with it. The commit is
    /// journaled, so a process killed between the renames is rolled back or
    /// completed the next time the archive is written. `.rev` recovery
    /// volumes, when requested, are generated from the staged volumes and
    /// installed by that same transaction, so a committed set always carries
    /// its parity and a failed recovery build aborts the whole commit (the
    /// previous set stays intact).
    pub fn finish(mut self) -> RarResult<WriteReport> {
        let mut archive = self.archive.take().ok_or_else(Self::poisoned_error)?;
        if let Err(error) = archive.close() {
            archive.abort();
            return Err(error);
        }
        let volume_paths = archive.volume_paths.clone();
        debug_assert!(!volume_paths.is_empty());
        Ok(WriteReport { volume_paths })
    }

    fn apply(&mut self, operation: impl FnOnce(&mut RarArchive) -> RarResult<()>) -> RarResult<()> {
        let result = match self.archive.as_mut() {
            Some(archive) => operation(archive),
            None => return Err(Self::poisoned_error()),
        };
        if let Err(error) = result {
            if let Some(mut archive) = self.archive.take() {
                archive.abort();
            }
            return Err(error);
        }
        Ok(())
    }

    fn poisoned_error() -> RarError {
        RarError::invalid_state("archive writer transaction has been aborted")
    }
}

fn add_path_io_context(result: RarResult<()>, operation: &str, path: &Path) -> RarResult<()> {
    match result {
        Err(RarError::Io(io)) => Err(RarError::io_context_with(operation, path, io)),
        other => other,
    }
}

impl Drop for ArchiveWriter {
    fn drop(&mut self) {
        if let Some(mut archive) = self.archive.take() {
            archive.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::WriterOptions;
    use crate::options::{DEFAULT_RAR7_DICTIONARY_BYTES, DictionarySize};
    use crate::version::ArchiveVersion;

    #[test]
    fn debug_redacts_the_password_and_keeps_it_usable() {
        let options = WriterOptions::new().password("hunter2");
        let rendered = format!("{options:?}");
        assert!(!rendered.contains("hunter2"), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
        assert_eq!(
            options.into_policy().unwrap().0.password.as_deref(),
            Some("hunter2")
        );
    }

    #[test]
    fn v70_compression_forces_byte_sized_default_dictionary() {
        let options = WriterOptions::new()
            .compression(ArchiveVersion::V70)
            .into_policy()
            .unwrap()
            .0;
        assert!(options.force_v70);
        assert_eq!(options.dict_size_log, None);
        assert_eq!(options.dict_size_bytes, Some(DEFAULT_RAR7_DICTIONARY_BYTES));
    }

    #[test]
    fn v50_dictionary_mapping_keeps_legacy_auto_semantics() {
        // A RAR5 log dictionary up to 4 GiB maps to the log field.
        let small = WriterOptions::new()
            .dictionary_size(DictionarySize::try_from(64 * 1024 * 1024u64).unwrap())
            .into_policy()
            .unwrap()
            .0;
        assert_eq!(small.compression, ArchiveVersion::V50);
        assert_eq!(small.dict_size_log, Some(9)); // 64 MiB = 128 KiB << 9
        assert_eq!(small.dict_size_bytes, None);
        assert!(!small.force_v70);

        // A > 4 GiB request keeps the legacy byte-size field (auto v70:
        // only members whose effective dictionary exceeds 4 GiB become
        // v70; small members stay v50 with the capped log).
        let big = WriterOptions::new()
            .dictionary_size(DictionarySize::try_from(6 * 1024 * 1024 * 1024u64).unwrap())
            .into_policy()
            .unwrap()
            .0;
        assert_eq!(big.compression, ArchiveVersion::V50);
        assert_eq!(big.dict_size_log, None);
        assert_eq!(big.dict_size_bytes, Some(6 * 1024 * 1024 * 1024));
        assert!(!big.force_v70, "v50 never forces v70");
    }

    #[test]
    fn v29_selects_the_legacy_container_without_dictionary() {
        let options = WriterOptions::new()
            .compression(ArchiveVersion::V29)
            .into_policy()
            .unwrap()
            .0;
        assert_eq!(options.compression, ArchiveVersion::V29);
        assert!(options.compression.is_rar15_to40());
        assert_eq!(options.dict_size_log, None);
        assert_eq!(options.dict_size_bytes, None);
        assert!(!options.force_v70);
    }

    #[test]
    fn archive_origin_uses_the_same_gate_for_create_and_append() {
        for version in [
            ArchiveVersion::V14,
            ArchiveVersion::V29,
            ArchiveVersion::V50,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("archive.rar");
            let options = || WriterOptions::new().compression(version);
            let create = options().save_archive_origin(true).into_policy();
            let mut writer = crate::ArchiveWriter::create_with(&path, options()).unwrap();
            writer.add_bytes("a", b"a").unwrap();
            writer.finish().unwrap();
            let append = crate::ArchiveWriter::append_with(
                &path,
                crate::AppendOptions::new().save_archive_origin(true),
            );
            if version == ArchiveVersion::V50 {
                create.unwrap();
                append.unwrap();
            } else {
                for error in [create.unwrap_err(), append.unwrap_err()] {
                    assert!(matches!(error, crate::RarError::InvalidOption(_)));
                    assert!(error.to_string().contains("archive-origin"), "{error}");
                }
            }
        }
    }

    #[test]
    fn rar4_dictionary_bits_above_six_is_rejected() {
        let err = WriterOptions::new()
            .compression(ArchiveVersion::V29)
            .rar4_dictionary_bits(7)
            .into_policy()
            .unwrap_err();
        assert!(err.to_string().contains("dictionary bits"), "{err}");
    }

    #[test]
    fn append_rejects_a_zero_volume_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.rar");
        let err = match crate::ArchiveWriter::append_with(
            &path,
            crate::AppendOptions::new().volume_size(0),
        ) {
            Ok(_) => panic!("a zero volume size must be rejected"),
            Err(err) => err,
        };
        assert!(
            matches!(err, crate::error::RarError::InvalidOption(_)),
            "{err:?}"
        );
    }

    #[test]
    fn recovery_percent_above_a_hundred_is_accepted() {
        WriterOptions::new()
            .recovery_percent(150)
            .into_policy()
            .unwrap();
    }

    #[test]
    fn read_only_versions_are_rejected_on_the_writer() {
        for version in [ArchiveVersion::V26, ArchiveVersion::V36] {
            assert!(
                WriterOptions::new()
                    .compression(version)
                    .into_policy()
                    .is_err(),
                "{version} must not be writable"
            );
        }
        // Writable versions pass validation with default options.
        for version in [
            ArchiveVersion::V15,
            ArchiveVersion::V20,
            ArchiveVersion::V29,
            ArchiveVersion::V50,
            ArchiveVersion::V70,
        ] {
            WriterOptions::new()
                .compression(version)
                .into_policy()
                .unwrap();
        }
    }

    #[test]
    fn default_writer_is_v50() {
        let options = WriterOptions::new().into_policy().unwrap().0;
        assert_eq!(options.compression, ArchiveVersion::V50);
        assert!(!options.compression.is_rar15_to40());
    }
}
