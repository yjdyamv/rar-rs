//! Thin engine-side wrappers over the family entry points.
//!
//! The role facades ([`ArchiveReader`](crate::ArchiveReader),
//! [`ArchiveWriter`](crate::ArchiveWriter), [`ArchiveEditor`](crate::ArchiveEditor))
//! must not name `format` internals — that is what
//! `tests/architecture_boundaries.rs::role_facades_stay_off_format_and_codec_internals`
//! pins. The family operations live in `format` as free functions taking
//! `&mut dyn ReadEngine` / `&mut dyn WriteEngine`; this module gives the
//! engine back the method shape the facades call, so `archive` owns the seam
//! and the facades stay clean.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::engine::BatchEntry;
use crate::error::RarResult;
use crate::options::{DecodeSpec, ExtractPlan};

use crate::archive::{ExtractionReport, RarArchive};

/// Verify the listed archive-order member indices on the Rayon pool.
///
/// `None` means the archive is ineligible (solid chain, progress callbacks, a
/// set below the parallel threshold), so the caller runs its serial loop
/// unchanged. Each entry is `(crc index, the crc's verdict)`, already reported
/// (progress, cancel) by the worker that produced it.
#[cfg(feature = "parallel")]
impl RarArchive {
    pub(crate) fn verify_members_parallel(
        &mut self,
        indices: &[usize],
        spec: &DecodeSpec,
    ) -> RarResult<Option<crate::format::dispatch::read::members::VerifyBatch>> {
        crate::format::dispatch::read::members::verify_members_parallel(self, indices, spec)
    }
}

impl RarArchive {
    /// Make sure a quick-open catalog is completed before resolving member
    /// identities for extraction.
    pub(crate) fn ensure_extraction_catalog(&mut self) -> RarResult<()> {
        crate::format::dispatch::read::ensure_full_catalog(self)
    }

    /// Read an entry selected by its archive-order catalog index.
    pub(crate) fn read_entry_at(
        &mut self,
        target_idx: usize,
        spec: &DecodeSpec,
    ) -> RarResult<Vec<u8>> {
        crate::format::dispatch::read::lookup::read_entry_at(self, target_idx, spec)
    }

    /// Stream an entry selected by its archive-order catalog index.
    pub(crate) fn copy_entry_to_index(
        &mut self,
        target_idx: usize,
        writer: &mut dyn Write,
        spec: &DecodeSpec,
    ) -> RarResult<u64> {
        crate::format::dispatch::read::lookup::copy_entry_to_index(self, target_idx, writer, spec)
    }

    /// Extract every member, returning what was written and what the
    /// skip-existing policy left untouched.
    pub(crate) fn extract_all(
        &mut self,
        dest_dir: impl AsRef<Path>,
        opts: crate::options::ExtractOptions,
    ) -> RarResult<ExtractionReport> {
        crate::format::dispatch::read::members::extract_all(self, dest_dir, opts)
    }

    /// Extract the listed archive-order indices under one extraction run.
    pub(crate) fn extract_indices(
        &mut self,
        indices: &[usize],
        dest_dir: impl AsRef<Path>,
        opts: crate::options::ExtractOptions,
    ) -> RarResult<ExtractionReport> {
        let plan = ExtractPlan::new(&opts);
        crate::format::dispatch::read::members::extract_indices(self, indices, dest_dir, &plan)
    }

    /// Extract one member selected by its archive-order catalog index.
    pub(crate) fn extract_entry_at(
        &mut self,
        idx: usize,
        dest_dir: impl AsRef<Path>,
        opts: crate::options::ExtractOptions,
    ) -> RarResult<PathBuf> {
        let plan = ExtractPlan::new(&opts);
        crate::format::dispatch::read::members::extract_entry_at(self, idx, dest_dir, &plan)
    }

    /// Whether the archive's headers are encrypted (`-hp`).
    ///
    /// The catalog scan records this per family: RAR 1.5–4.x from the
    /// main-header flag, RAR5 from the leading plaintext `ENCR` block. Reading
    /// it is a pure in-memory lookup.
    pub(crate) fn headers_encrypted(&self) -> bool {
        crate::format::dispatch::read::open::probe_header_encryption(self)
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
        self.require_active_writer()?;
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
            crate::format::dispatch::write::add_bytes(archive, arcname, data, level)
        })
    }

    /// Add a path (file or directory) to the archive, dispatching on the
    /// container family.
    pub(crate) fn add_path(
        &mut self,
        path: impl AsRef<Path>,
        compression_level: u8,
    ) -> RarResult<()> {
        self.with_single_member_progress_slot(|archive| {
            crate::format::dispatch::write::add_path(archive, path, compression_level)
        })
    }

    /// [`Self::add_path`] under a caller-supplied archive name.
    pub(crate) fn add_path_as(
        &mut self,
        path: impl AsRef<Path>,
        arcname: &str,
        compression_level: u8,
    ) -> RarResult<()> {
        self.with_single_member_progress_slot(|archive| {
            crate::format::dispatch::write::add_path_as(archive, path, arcname, compression_level)
        })
    }

    /// Add a directory entry without recursing into its children.
    pub(crate) fn add_directory(&mut self, path: impl AsRef<Path>, arcname: &str) -> RarResult<()> {
        self.with_single_member_progress_slot(|archive| {
            crate::format::dispatch::write::add_directory(archive, path, arcname)
        })
    }

    /// Add a whole batch of entries, preserving archive order.
    pub(crate) fn add_batch(&mut self, entries: &[BatchEntry<'_>]) -> RarResult<()> {
        self.require_active_writer()?;
        let result = crate::format::dispatch::write::add_batch(self, entries);
        // The batch loop leaves the counter on the last member; the next
        // single add (a redirect, `-si`) owns the slot after the batch.
        if self.progress.is_some() {
            self.progress_member = entries.len();
        }
        result
    }

    /// Queue the RAR4 archive comment (emitted before the first member).
    pub(crate) fn set_rar4_writer_comment(&mut self, text: Option<Vec<u8>>) {
        crate::format::rar4::write::add::set_rar4_writer_comment(self, text);
    }

    /// Emit the deferred RAR 1.3/1.4 main header (before the first member,
    /// or for an empty archive at close).
    pub(crate) fn emit_rar13_main_header(&mut self) -> RarResult<()> {
        crate::format::rar13::write::emit_rar13_main_header(self)
    }

    /// Add a RAR5 redirect (symlink / hardlink / file copy) member carrying
    /// the link's declared size and modification time.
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
