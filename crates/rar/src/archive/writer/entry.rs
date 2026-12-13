//! Per-entry write inputs: [`EntryWriteOptions`], [`WriteEntry`] and the
//! [`WriteReport`] produced by a committed writer transaction.

use std::path::{Path, PathBuf};

use super::options::CompressionLevel;

/// Per-entry options used by typed writer add methods.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EntryWriteOptions {
    compression_level: CompressionLevel,
}

impl EntryWriteOptions {
    /// Create options using [`CompressionLevel::NORMAL`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Select the member's compression level.
    #[must_use]
    pub fn compression_level(mut self, level: CompressionLevel) -> Self {
        self.compression_level = level;
        self
    }

    /// Return the configured compression level.
    pub const fn level(self) -> CompressionLevel {
        self.compression_level
    }
}

/// One borrowed entry to add with [`ArchiveWriter::add_batch`](crate::ArchiveWriter::add_batch).
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum WriteEntry<'a> {
    /// In-memory bytes stored under `name`.
    Bytes {
        /// Archive member name.
        name: &'a str,
        /// Raw member data.
        data: &'a [u8],
        /// Per-entry write options.
        options: EntryWriteOptions,
    },
    /// A file or recursively traversed directory from disk.
    File {
        /// Source filesystem path.
        path: &'a Path,
        /// Optional archive member name override.
        name: Option<&'a str>,
        /// Per-entry write options.
        options: EntryWriteOptions,
    },
    /// A directory header without recursive traversal.
    Directory {
        /// Source filesystem directory used for metadata.
        path: &'a Path,
        /// Optional archive name override; the basename is used when omitted.
        name: Option<&'a str>,
    },
}

/// Paths produced by a successfully committed writer transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteReport {
    pub(crate) volume_paths: Vec<PathBuf>,
}

impl WriteReport {
    /// Return every final data-volume path in volume order.
    pub fn volume_paths(&self) -> &[PathBuf] {
        &self.volume_paths
    }

    /// Consume the report and return every final data-volume path.
    pub fn into_volume_paths(self) -> Vec<PathBuf> {
        self.volume_paths
    }

    /// Return the primary archive path (the first data volume).
    pub fn primary_path(&self) -> &Path {
        self.volume_paths
            .first()
            .expect("a completed archive always has a data-volume path")
    }
}
