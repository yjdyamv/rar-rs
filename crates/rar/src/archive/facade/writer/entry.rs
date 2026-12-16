//! Per-entry write inputs: [`EntryWriteOptions`], [`WriteEntry`] and the
//! [`WriteReport`] produced by a committed writer transaction.

use std::path::{Path, PathBuf};

use super::options::CompressionLevel;
use crate::model::RedirectType;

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
    /// A filesystem file or directory from disk; directories are traversed
    /// recursively.
    Path {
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

impl<'a> WriteEntry<'a> {
    /// In-memory bytes with default options.
    pub fn bytes(name: &'a str, data: &'a [u8]) -> Self {
        Self::Bytes {
            name,
            data,
            options: EntryWriteOptions::new(),
        }
    }

    /// A filesystem path with default options and no name override.
    pub fn path(path: &'a Path) -> Self {
        Self::Path {
            path,
            name: None,
            options: EntryWriteOptions::new(),
        }
    }

    /// A directory header using the basename as its archive name.
    pub fn directory(path: &'a Path) -> Self {
        Self::Directory { path, name: None }
    }

    /// In-memory bytes with explicit entry options.
    pub fn bytes_with(name: &'a str, data: &'a [u8], options: EntryWriteOptions) -> Self {
        Self::Bytes {
            name,
            data,
            options,
        }
    }

    /// A filesystem path with explicit entry options and no name override.
    pub fn path_with(path: &'a Path, options: EntryWriteOptions) -> Self {
        Self::Path {
            path,
            name: None,
            options,
        }
    }

    /// A filesystem path under an explicit archive name with default options.
    pub fn path_as(path: &'a Path, name: &'a str) -> Self {
        Self::Path {
            path,
            name: Some(name),
            options: EntryWriteOptions::new(),
        }
    }

    /// A filesystem path under an explicit archive name with explicit options.
    pub fn path_as_with(path: &'a Path, name: &'a str, options: EntryWriteOptions) -> Self {
        Self::Path {
            path,
            name: Some(name),
            options,
        }
    }

    /// A directory header under an explicit archive name.
    pub fn directory_as(path: &'a Path, name: &'a str) -> Self {
        Self::Directory {
            path,
            name: Some(name),
        }
    }
}

/// A link/copy redirect member to add with
/// [`ArchiveWriter::add_redirect`](crate::ArchiveWriter::add_redirect).
///
/// The builder methods keep the optional metadata (declared size, mtime)
/// self-describing instead of relying on positional `u64`/`u32` arguments.
#[derive(Clone, Copy, Debug)]
pub struct RedirectMember<'a> {
    pub(crate) name: &'a str,
    pub(crate) kind: RedirectType,
    pub(crate) target: &'a str,
    pub(crate) size: u64,
    pub(crate) mtime: u32,
    pub(crate) mtime_ns: Option<u32>,
}

impl<'a> RedirectMember<'a> {
    /// Create a redirect member with zero declared size and no timestamp.
    pub fn new(name: &'a str, kind: RedirectType, target: &'a str) -> Self {
        Self {
            name,
            kind,
            target,
            size: 0,
            mtime: 0,
            mtime_ns: None,
        }
    }

    /// Set the declared unpacked size (the target file size for hard links;
    /// 0 for symlinks and junctions).
    #[must_use]
    pub const fn with_size(mut self, size: u64) -> Self {
        self.size = size;
        self
    }

    /// Set the link's modification time (seconds since Unix epoch and
    /// optional nanoseconds).
    #[must_use]
    pub const fn with_mtime(mut self, mtime: u32, mtime_ns: Option<u32>) -> Self {
        self.mtime = mtime;
        self.mtime_ns = mtime_ns;
        self
    }

    /// Set the link's modification time from a [`std::time::SystemTime`].
    /// Pre-epoch instants clamp to the Unix epoch and seconds beyond the
    /// 32-bit RAR field clamp to `u32::MAX`.
    #[must_use]
    pub fn with_modified_time(mut self, time: std::time::SystemTime) -> Self {
        let (mtime, mtime_ns) = crate::archive::system_time_to_unix_parts(time);
        self.mtime = mtime;
        self.mtime_ns = Some(mtime_ns);
        self
    }
}

/// Paths produced by a successfully committed writer transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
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

    /// Number of committed data volumes.
    pub fn count(&self) -> usize {
        self.volume_paths.len()
    }

    /// Whether the report names no volumes.
    pub fn is_empty(&self) -> bool {
        self.volume_paths.is_empty()
    }

    /// Whether the archive was committed successfully (a completed report
    /// always names at least one volume).
    pub fn is_ok(&self) -> bool {
        !self.volume_paths.is_empty()
    }

    /// Return the primary archive path (the first data volume).
    pub fn primary_path(&self) -> &Path {
        self.volume_paths
            .first()
            .expect("a completed archive always has a data-volume path")
    }
}
