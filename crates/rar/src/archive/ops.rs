//! Thin engine-side wrappers over the family entry points.
//!
//! The role facades ([`ArchiveReader`](crate::ArchiveReader),
//! [`ArchiveWriter`](crate::ArchiveWriter), [`ArchiveEditor`](crate::ArchiveEditor))
//! must not name `format` internals — that is what
//! `tests/architecture_boundaries.rs::role_facades_stay_off_format_and_codec_internals`
//! pins. The family operations live in `format` as free functions taking
//! `&mut dyn Engine`; this module gives the engine back the method shape the
//! facades call, so `archive` owns the seam and the facades stay clean.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::engine::BatchEntry;
use crate::error::RarResult;
use crate::write_progress::ProgressTracker;

use super::{ExtractionReport, RarArchive};

/// The per-run write-progress tracker an extraction loop reports through.
type ExtractionProgressTracker = Arc<Mutex<ProgressTracker>>;

/// Verify the listed archive-order member indices on the Rayon pool.
///
/// `None` means the archive is ineligible (solid chain, progress callbacks, a
/// set below the parallel threshold), so the caller runs its serial loop
/// unchanged. Each entry is `(crc index, the crc's verdict)`, already reported
/// (progress, cancel) by the worker that produced it.
#[cfg(feature = "parallel")]
impl RarArchive {
    pub(crate) fn verify_indices_parallel(
        &mut self,
        indices: &[usize],
        opts: &crate::options::ExtractOptions,
    ) -> RarResult<Option<crate::format::shared::extract::members::VerifyBatch>> {
        crate::format::shared::extract::members::verify_indices_parallel(self, indices, opts)
    }
}

impl RarArchive {
    /// Read an entry selected by its archive-order catalog index.
    pub(crate) fn read_at_index_with_options(
        &mut self,
        target_idx: usize,
        opts: crate::options::ExtractOptions,
    ) -> RarResult<Vec<u8>> {
        crate::format::shared::extract::read::read_at_index_with_options(self, target_idx, opts)
    }

    /// Stream an entry selected by its archive-order catalog index.
    pub(crate) fn read_to_writer_at_index_with_options(
        &mut self,
        target_idx: usize,
        writer: &mut dyn Write,
        opts: crate::options::ExtractOptions,
    ) -> RarResult<u64> {
        crate::format::shared::extract::read::read_to_writer_at_index_with_options(
            self, target_idx, writer, opts,
        )
    }

    /// Extract every member, returning what was written and what the
    /// skip-existing policy left untouched.
    pub(crate) fn extract_all_with_options(
        &mut self,
        dest_dir: impl AsRef<Path>,
        opts: crate::options::ExtractOptions,
    ) -> RarResult<ExtractionReport> {
        crate::format::shared::extract::members::extract_all_with_options(self, dest_dir, opts)
    }

    /// Extract one member selected by its archive-order catalog index.
    pub(crate) fn extract_at_index_with_options(
        &mut self,
        idx: usize,
        dest_dir: impl AsRef<Path>,
        opts: crate::options::ExtractOptions,
    ) -> RarResult<PathBuf> {
        crate::format::shared::extract::members::extract_at_index_with_options(
            self, idx, dest_dir, opts,
        )
    }

    /// [`Self::extract_at_index_with_options`] recording into a shared
    /// report, for batch callers.
    pub(crate) fn extract_index_with_options(
        &mut self,
        idx: usize,
        dest_dir: impl AsRef<Path>,
        opts: crate::options::ExtractOptions,
        report: &mut ExtractionReport,
    ) -> RarResult<PathBuf> {
        crate::format::shared::extract::members::extract_index_with_options(
            self, idx, dest_dir, opts, report,
        )
    }

    /// Whether the archive's headers are encrypted (`-hp`).
    ///
    /// The catalog scan clears the cached flag after reading, so this falls
    /// back to the format layer probing the container start: an `-hp` RAR5
    /// archive always begins with a plaintext `ENCR` block. Legacy archives
    /// report `false`.
    pub(crate) fn headers_encrypted(&self) -> bool {
        crate::format::shared::extract::open::probe_header_encryption(self)
    }

    /// Start the progress tracker for a run that writes `total` uncompressed
    /// bytes. The sink is borrowed, not consumed, so a reused `ExtractOptions`
    /// keeps reporting (see
    /// [`start_progress`](crate::format::shared::extract::members::start_progress)).
    pub(crate) fn start_extraction_progress(
        &self,
        on_progress: Option<crate::options::ExtractionProgress>,
        total: u64,
    ) -> Option<ExtractionProgressTracker> {
        crate::format::shared::extract::members::start_progress(on_progress, total)
    }

    /// Apply one member's outcome: advance progress, then honour
    /// `ExtractOptions::error_policy`. Shared with the whole-archive loop so
    /// `Collect` means the same thing on both extraction paths.
    #[allow(clippy::too_many_arguments)] // one member's full descriptor plus the run's shared state
    pub(crate) fn record_extraction_outcome(
        &self,
        member: usize,
        name: &str,
        size: u64,
        outcome: RarResult<PathBuf>,
        opts: &crate::options::ExtractOptions,
        report: &mut ExtractionReport,
        progress: Option<&ExtractionProgressTracker>,
    ) -> RarResult<()> {
        crate::format::shared::extract::members::record_member_outcome(
            member,
            name,
            size,
            outcome,
            opts.error_policy,
            report,
            progress,
        )
    }

    /// Run one single-member add and advance the progress slot afterwards.
    ///
    /// Single-member adds run outside a batch, whose loop is what normally
    /// assigns `progress_member`. Every caught-up slot leaves the counter at
    /// the *next* slot so a later redirect or `-si` member gets its own slot
    /// instead of borrowing the previous member's (the display keys entries by
    /// it). Keeping the save/advance around the call in one helper means a new
    /// single-member add cannot forget the bookkeeping.
    fn with_single_member_progress_slot(
        &mut self,
        add: impl FnOnce(&mut Self) -> RarResult<()>,
    ) -> RarResult<()> {
        let slot = self.progress_member;
        let result = add(self);
        if self.progress.is_some() {
            self.progress_member = slot.saturating_add(1);
        }
        result
    }

    /// Add raw bytes as a named member, dispatching on the container
    /// family.
    pub(crate) fn add_bytes(&mut self, arcname: &str, data: &[u8], level: u8) -> RarResult<()> {
        self.with_single_member_progress_slot(|archive| {
            crate::format::shared::write_ops::add_bytes(archive, arcname, data, level)
        })
    }

    /// Add a path (file or directory) to the archive, dispatching on the
    /// container family.
    pub(crate) fn add(&mut self, path: impl AsRef<Path>, compression_level: u8) -> RarResult<()> {
        self.with_single_member_progress_slot(|archive| {
            crate::format::shared::write_ops::add(archive, path, compression_level)
        })
    }

    /// [`Self::add`] under a caller-supplied archive name.
    pub(crate) fn add_as(
        &mut self,
        path: impl AsRef<Path>,
        arcname: &str,
        compression_level: u8,
    ) -> RarResult<()> {
        self.with_single_member_progress_slot(|archive| {
            crate::format::shared::write_ops::add_as(archive, path, arcname, compression_level)
        })
    }

    /// Add a directory entry without recursing into its children.
    pub(crate) fn add_directory_only(
        &mut self,
        path: impl AsRef<Path>,
        arcname: &str,
    ) -> RarResult<()> {
        self.with_single_member_progress_slot(|archive| {
            crate::format::shared::write_ops::add_directory_only(archive, path, arcname)
        })
    }

    /// Add a whole batch of entries, preserving archive order.
    pub(crate) fn add_batch(&mut self, entries: &[BatchEntry<'_>]) -> RarResult<()> {
        let result = crate::format::shared::write_ops::add_batch(self, entries);
        // The batch loop leaves the counter on the last member; the next
        // single add (a redirect, `-si`) owns the slot after the batch.
        if self.progress.is_some() {
            self.progress_member = entries.len();
        }
        result
    }

    /// Queue the RAR4 archive comment (emitted before the first member).
    pub(crate) fn set_rar4_writer_comment(&mut self, text: Option<Vec<u8>>) {
        crate::format::rar4::write::member::set_rar4_writer_comment(self, text);
    }

    /// Emit the deferred RAR 1.3/1.4 main header (before the first member,
    /// or for an empty archive at close).
    pub(crate) fn emit_rar13_main_header(&mut self) -> RarResult<()> {
        crate::format::rar13::write::emit_rar13_main_header(self)
    }

    /// Add a RAR5 redirect (symlink / hardlink / file copy) member.
    pub(crate) fn add_redirect(
        &mut self,
        name: &str,
        redir_type: u64,
        target: &str,
    ) -> RarResult<()> {
        self.with_single_member_progress_slot(|archive| {
            crate::format::rar5::write::add::add_redirect(archive, name, redir_type, target)
        })
    }

    /// [`Self::add_redirect`] carrying the link's declared size and
    /// modification time.
    pub(crate) fn add_redirect_with_time_and_size(
        &mut self,
        name: &str,
        redir_type: u64,
        target: &str,
        size: u64,
        mtime: u32,
        mtime_ns: Option<u32>,
    ) -> RarResult<()> {
        self.with_single_member_progress_slot(|archive| {
            crate::format::rar5::write::add::add_redirect_with_time(
                archive, name, redir_type, target, size, mtime, mtime_ns,
            )
        })
    }
}
