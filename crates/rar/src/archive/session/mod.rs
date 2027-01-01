//! The archive engine's state, entry points and drop-time cleanup.
//!
//! Kept out of `mod.rs` so the module root stays a thin re-export seam.

use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::crypto;
use crate::crypto::ENCR_IV_SIZE;
use crate::error::{RarError, RarResult};
use crate::format::rar5::headers::{
    BlockCursor, main_header_locator_fields, parse_service_block_name,
    parse_service_recovery_percent, split_main_extra,
};
use crate::format::rar5::{
    ARCHIVE_FLAG_LOCKED, BLOCK_FLAG_EXTRA_DATA, BLOCK_TYPE_END_ARCHIVE, BLOCK_TYPE_FILE_HEADER,
    BLOCK_TYPE_SERVICE_HEADER,
};
use crate::fs::atomic::{copy_prefix, create_temp, install_durable};
use crate::hooks::ProgressHandle;
use crate::options::Password;
use crate::vint;

use super::*;
use crate::engine::{
    CompressionSettings, LocatorState, MetadataSettings, OutputState, Rar4Append, ReadState,
    SolidChain, WriteState,
};

/// Prefix an I/O failure with the archive path. Semantic errors (wrong
/// password, locked archive, …) keep their variant so callers can still
/// match on them.
fn with_io_path(label: &str, path: &Path, error: RarError) -> RarError {
    match error {
        RarError::Io(io) => {
            RarError::context(format!("{label} {}", path.display()), RarError::Io(io))
        }
        other => other,
    }
}

/// Internal archive engine: the shared implementation behind
/// [`ArchiveReader`], [`ArchiveWriter`] and [`ArchiveEditor`].
///
/// Crate-internal (ADR 0006): the public surface is the typed role facades
/// only. This module is private, so the type is unreachable from outside even
/// though it stays `pub` for in-crate tests and the facade delegation.
pub struct RarArchive {
    pub(crate) path: PathBuf,
    pub(crate) edit_commit: EditCommitState,
    pub(crate) mode: Mode,
    /// Set before the first trailing write of `RarArchive::finish_writing`.
    /// Once finalization has been attempted, a failed/partial result must
    /// never be finalized again (a retry could append a second quick-open /
    /// recovery record or patch the wrong offset): `RarArchive::close` and
    /// [`Drop`] both refuse to re-enter it.
    pub(crate) finalize_started: bool,
    pub(crate) entries: crate::engine::Catalog,
    /// The archive stream: a file, or any caller-provided seekable
    /// read/write sink (in-memory `Cursor` in tests, stdin/stdout for
    /// future `-si` support).
    pub(crate) stream: Option<Box<dyn ArchiveStream>>,
    /// Byte offset where the RAR5 signature begins (0 for plain archives,
    /// >0 for SFX archives whose stub precedes the archive).
    pub(crate) sfx_offset: u64,
    /// The container family the archive belongs to (read) or is being
    /// written as (write).
    pub(crate) family: crate::detect::ArchiveFamily,
    /// The archive is solid at the container level: legacy `MHD_SOLID`
    /// (pre-RAR3 codecs chain by that flag + position, since they never
    /// write the per-file FHD_SOLID bit), RAR13 `MHD_SOLID`, or RAR5's
    /// `ARCHIVE_FLAG_SOLID`.
    pub(crate) archive_solid: bool,
    /// Password for encrypted archives.
    pub(crate) password: Option<Password>,
    /// Encrypt archive headers (file names/structure hidden) — RAR5
    /// archive-level encryption header + AES-256-CBC per-block headers.
    pub(crate) header_encryption: bool,
    /// RAR5 KDF strength exponent (`2^strength` iterations) for every
    /// encryption record this archive writes. Defaults to WinRAR's 15 and is
    /// only meaningful for the RAR5 container.
    pub(crate) kdf_strength: u8,
    /// Archive-level encryption parameters when header encryption is on.
    pub(crate) archive_encr: Option<crypto::EncryptionParams>,
    /// The header-encryption AES key, derived once and reused for every
    /// block header of the archive (and each of its volumes).
    pub(crate) archive_keys: Option<crypto::DerivedKeys>,
    /// Recovery record: recovery percent (0-100) when the archive is created
    /// with an inline RAR5 recovery record ("RR" service header).
    pub(crate) recovery_percent: Option<u8>,
    /// Recovery record: exact parity-sector count (WinRAR RAR4 `-rr<N>`).
    pub(crate) recovery_sectors: Option<u32>,
    /// Recovery volumes: percent (0-100) of `.rev` files created alongside
    /// a multi-volume archive (WinRAR `-rv`).
    pub(crate) recovery_volumes_percent: Option<u8>,
    /// Recovery volumes: exact `.rev` file count (auto-capped at the data
    /// volume count).
    pub(crate) recovery_volumes_count: Option<u32>,
    /// All volume file paths (multi-volume archives).
    pub(crate) volume_paths: Vec<PathBuf>,
    /// Optional progress handle invoked during compression. Since the
    /// `parallel` feature compresses waves of members concurrently, the
    /// tracker behind this handle aggregates every member's deltas into one
    /// monotonic stream; the callback observes `(committed, total)` where
    /// `total` is the whole write operation's input byte count.
    pub(crate) progress: Option<ProgressHandle>,
    /// Index (into the current batch) of the member being written. Set by
    /// `add_batch` before each sequential member so its per-member progress
    /// is routed to the right tracker slot.
    pub(crate) progress_member: usize,
    /// Optional callback invoked with the 1-based number of the next volume
    /// right before a multi-volume write starts it (`-vp` pause hook). Only
    /// the `rar` CLI installs one.
    pub(crate) volume_start: Option<Box<dyn FnMut(u64) -> bool + Send>>,
    /// Caller-owned cancellation token: when set, long-running
    /// create/extract/repair operations abort at their next check point
    /// with [`crate::RarError::Cancelled`]. `None` = never cancelled.
    pub(crate) cancel: Option<crate::hooks::CancelToken>,
    /// Drop-time finalizer for write/append sessions. Stored as a function
    /// pointer (and only set by write constructors) so a read-only binary does
    /// not statically reference the writer finalization graph.
    pub(crate) drop_finalize: Option<fn(&mut RarArchive) -> RarResult<()>>,
    /// Read-side state (solid decode, extract options, NTFS streams).
    /// Present when the archive is opened for reading or appending.
    /// Boxed: it inlines the decoder's Huffman tables (~19 KiB), and a
    /// `RarArchive` is passed by value throughout the open/write paths — left
    /// unboxed, an unoptimized build's many by-value copies overflow the
    /// ~1 MiB main-thread stack (STATUS_STACK_OVERFLOW) on `rar a`'s append.
    pub(crate) read: Option<Box<ReadState>>,
    /// Write-side state (solid mode, compression, quick-open, recovery).
    /// Present when the archive is opened for writing or appending.
    pub(crate) write: Option<WriteState>,
}

pub(crate) mod create;
pub(crate) mod engine_impl;
pub(crate) mod format_ops;
pub(crate) mod info;
pub(crate) mod open;
pub(crate) mod services;
pub(crate) mod state;
pub(crate) mod write;

/// Replace `dest` with the contents of a temporary sibling filled by
/// `write_staged`: the bytes are flushed before the install, and a failed
/// install (or a failed fill) removes the temporary file, leaving `dest`
/// untouched. Used by the archive lock path, which must never leave a header
/// with a stale CRC at the archive path.
pub(crate) fn stage_file(
    dest: &Path,
    write_staged: impl FnOnce(&mut File) -> RarResult<()>,
    install: impl FnOnce(&Path, &Path) -> RarResult<()>,
) -> RarResult<()> {
    let (tmp_path, mut file) = create_temp(dest)?;
    let staged = (|| -> RarResult<()> {
        write_staged(&mut file)?;
        file.sync_all().map_err(RarError::Io)
    })();
    // Release the handle before installing: on Windows the replacement fails
    // while another handle still has the staged file open.
    drop(file);
    let installed = staged.and_then(|()| install(&tmp_path, dest));
    if installed.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    installed
}

impl Drop for RarArchive {
    fn drop(&mut self) {
        // Once finalization has been attempted, never re-enter it: a failed
        // or partial finalize may have left the stream mid-write, and a
        // retry would corrupt the archive. The caller already saw the error.
        // Only write/append constructors install the finalizer, so a
        // read-only binary never statically references the writer graph.
        if let Some(close) = self.drop_finalize.take()
            && !self.finalize_started
        {
            let _ = close(self);
        }
        // `close` may have failed (or never been reached); remove any
        // staged files that were not committed so a failed or interrupted
        // write leaves no garbage behind and never a partial archive at
        // the final path. A read-only archive has no write context.
        if let Some(pending) = self.write.as_mut().and_then(|w| w.output.pending.take()) {
            pending.cleanup(self.volume_paths.len());
        }
    }
}
