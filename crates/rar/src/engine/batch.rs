//! Batch write inputs and the parallel preparation context.

use std::path::Path;

/// One entry to add through the batch paths: the facade's
/// [`ArchiveWriter::add_batch`](crate::ArchiveWriter::add_batch) accepts
/// [`WriteEntry`](crate::WriteEntry) values and converts them into this type.
///
/// Borrowed views only: byte payloads are copied by the library during
/// preparation, and file entries are read (up to the batch member cap)
/// before compression.
#[derive(Debug, Clone, Copy)]
pub(crate) enum BatchEntry<'a> {
    /// In-memory payload added under `name`.
    Bytes {
        /// Archive entry name.
        name: &'a str,
        /// Raw member content.
        data: &'a [u8],
        /// Compression level 0..=5.
        level: u8,
    },
    /// File from disk; `name` overrides the archive entry name when set.
    File {
        /// Path on disk.
        path: &'a Path,
        /// Optional archive name override.
        name: Option<&'a str>,
        /// Compression level 0..=5.
        level: u8,
    },
    /// Directory header only (no recursion).
    Directory {
        /// Path on disk.
        path: &'a Path,
        /// Optional archive name override (basename when `None`).
        name: Option<&'a str>,
    },
}

/// A fully prepared member: the emission plan plus its packed (and
/// encrypted) payload, ready to be written in archive order.
///
/// Only the parallel batch writer prepares members off-thread, so this lives
/// behind the same gate as the wave that fills it.
#[cfg(feature = "parallel")]
pub(crate) struct PreparedEntry {
    pub(crate) plan: crate::engine::MemberPlan,
    pub(crate) payload: Vec<u8>,
}

/// Immutable snapshot of the writer settings needed to prepare a member
/// off-thread. `Sync`-safe where `&RarArchive` is not (the progress
/// callback is a `FnMut` trait object).
#[cfg(feature = "parallel")]
pub(crate) struct BatchPrepareCtx<'a> {
    pub(crate) password: Option<&'a str>,
    /// RAR5 KDF strength for the per-member encryption records this batch
    /// writes (salted from the archive's `CreateOptions`).
    pub(crate) kdf_strength: u8,
    pub(crate) blake2: bool,
    pub(crate) dict_size_log: Option<u8>,
    pub(crate) dict_size_bytes: Option<u64>,
    pub(crate) force_v70: bool,
    /// Compression filter policy (`-mc`) for this batch.
    pub(crate) filters: crate::options::FilterOptions,
    pub(crate) save_ctime: bool,
    pub(crate) save_atime: bool,
    pub(crate) save_mtime: bool,
    pub(crate) save_owner: bool,
    pub(crate) ignore_attributes: bool,
    pub(crate) time_precision_seconds: bool,
    /// Compression worker count for this batch (per-file MT slicing).
    pub(crate) threads: usize,
    /// Members in this wave. The wave already runs one member per worker, so
    /// a member only has spare workers to hand its MT slices to when the wave
    /// is smaller than `threads`; slicing anyway nests MT in a saturated pool.
    pub(crate) wave_len: usize,
    /// Caller-owned cancellation token, checked per chunk in the parallel
    /// prepare loop; `None` = never cancelled.
    pub(crate) cancel: Option<crate::hooks::CancelToken>,
}
