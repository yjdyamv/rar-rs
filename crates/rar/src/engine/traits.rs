//! The interface the per-family container code is written against.
//!
//! `format::rar5` and `format::rar4` hold the family half of every engine
//! operation — the RAR5 add pipeline, the legacy write path, the extract
//! orchestrators. They used to be written as `impl RarArchive` blocks,
//! which forced `format` to name `archive`'s type and made the two modules
//! mutually dependent.
//!
//! The seam that removes it is a set of object-safe capability traits: every
//! family operation is a free function taking `cx: &mut dyn ReadEngine` /
//! `cx: &mut dyn WriteEngine`, and
//! [`RarArchive`](crate::archive::RarArchive) implements the capabilities in
//! `archive/session/engine_impl.rs`. The dependency runs one way —
//! `archive` → `format` → `engine` — and `format` no longer names `archive`
//! at all, which `tests/architecture_boundaries.rs` pins.
//!
//! The seam is grouped by capability rather than by method location:
//! [`EngineCore`] carries the container identity, [`ReadStateOps`] /
//! [`WriteStateOps`] the state blocks, [`CatalogOps`] the member catalog,
//! [`StreamOps`] the underlying stream, [`HeaderReadOps`] / [`HeaderWriteOps`]
//! archive-level header encryption, [`VolumeReadOps`] / [`VolumeWriteOps`]
//! the volume set and its byte accounting, [`ProgressCancelOps`] progress
//! and cancellation, and [`WriteServices`] the single-point write services.
//! [`ReadEngine`] and [`WriteEngine`] are blanket role traits over those
//! capabilities, so a reader-only binary never carries write-side methods in
//! its vtable and adding a method to a capability trait needs no forwarding
//! boilerplate. Family code names the narrow role it needs: `ReadEngine` or
//! `WriteEngine`.
//!
//! `docs/ARCHITECTURE.md` describes the seam.

use std::path::{Path, PathBuf};

use crate::crypto;
use crate::detect::ArchiveFamily;
use crate::error::RarResult;
use crate::hooks::{CancelToken, ProgressHandle};

use super::{ArchiveStream, EntryMetadata, Mode, ReadState, WriteState};

/// Disjoint borrows of the engine's state.
///
/// A family reader or writer routinely holds two pieces of the engine at
/// once — the catalog entry it is decoding and the stream it reads the
/// payload from — and `self.entries[idx]` plus `&mut self.stream` is a
/// disjoint *field* borrow, which the compiler accepts. Through a trait it
/// is two calls that each borrow the whole `&mut dyn ReadEngine`, which it
/// does not.
///
/// [`ReadStateOps::parts`] hands the fields out together so the family code
/// keeps the borrow structure it had. The engine implements it with plain
/// field borrows; only the fields the converted family code actually reads
/// are carried, and `format` never names `RarArchive`.
///
/// Services (`write_block_header`, `start_next_volume`, …) still take the
/// whole `&mut dyn WriteEngine`, so a `Parts` borrow must end before one is
/// called.
pub(crate) struct Parts<'a> {
    /// Read-side state; `None` when the archive is not open for reading.
    pub read: &'a mut Option<Box<ReadState>>,
    /// The member catalog, in archive order (read-only through `Parts`; all
    /// mutations go through `CatalogOps`).
    pub entries: &'a [EntryMetadata],
    /// The underlying stream; `None` before one is opened.
    pub stream: &'a mut Option<Box<dyn ArchiveStream>>,
    /// Every volume of the set, in order.
    pub volume_paths: &'a [PathBuf],
    /// The archive password, when one was supplied.
    pub password: Option<&'a str>,
    /// The caller's cancellation token, when one is installed.
    pub cancel: Option<&'a CancelToken>,
}

impl Parts<'_> {
    /// Read-side state. Panics if the archive was not opened for reading.
    pub(crate) fn read_ctx(&self) -> &ReadState {
        self.read.as_ref().expect("read context not available")
    }
}

/// The engine's container identity.
pub(crate) trait EngineCore {
    /// The container family this archive belongs to.
    fn family(&self) -> ArchiveFamily;
    /// Note the detected family while opening.
    fn set_family(&mut self, family: ArchiveFamily);
}

/// Read-side state accessors.
pub(crate) trait ReadStateOps {
    /// Read-side state. Panics if the archive was not opened for reading.
    fn read_ctx(&self) -> &ReadState;
    /// Mutable read-side state. Panics if not opened for reading.
    fn read_ctx_mut(&mut self) -> &mut ReadState;
    /// Disjoint borrows of the state fields, for family code that needs two
    /// of them at once. See [`Parts`].
    fn parts(&mut self) -> Parts<'_>;
}

/// Write-side state accessors and mode checks.
pub(crate) trait WriteStateOps {
    /// Write-side state. Panics if the archive was not opened for writing.
    fn write_ctx(&self) -> &WriteState;
    /// Mutable write-side state. Panics if not opened for writing.
    fn write_ctx_mut(&mut self) -> &mut WriteState;
    /// The archive is open for reading, writing or appending.
    fn mode(&self) -> Mode;
}

/// The member catalog: the ordered entry list and its identity token.
///
/// The writers may only append (`push_entry`) and the readers may only
/// publish a whole scan (`clear_catalog` / `replace_catalog`), so archive
/// order and the payload-offset identity behind
/// [`EntryId`](crate::EntryId) stay owned here.
pub(crate) trait CatalogOps {
    /// The member catalog built so far, in archive order.
    fn entries(&self) -> &[EntryMetadata];
    /// Drop every catalog entry (a scan rebuilds it from scratch).
    fn clear_catalog(&mut self);
    /// Replace the whole catalog (a scan publishes its result at once).
    fn replace_catalog(&mut self, entries: Vec<EntryMetadata>);
    /// Rotate the catalog identity token so previously issued [`EntryId`]s
    /// are rejected (see [`Catalog`](crate::engine::Catalog)).
    ///
    /// [`EntryId`]: crate::EntryId
    fn reset_catalog_token(&mut self) -> RarResult<()>;
    /// Append one emitted member to the catalog.
    ///
    /// The single append point: the writer pipelines must not push into the
    /// catalog themselves, so "archive order" and the payload-offset identity
    /// used by [`EntryId`](crate::EntryId) have one owner.
    fn push_entry(&mut self, entry: EntryMetadata);
}

/// The underlying archive stream.
pub(crate) trait StreamOps {
    /// The underlying stream, or an error when there is none.
    fn stream_mut(&mut self) -> RarResult<&mut Box<dyn ArchiveStream>>;
    /// Replace the underlying stream (used while opening).
    fn set_stream(&mut self, stream: Box<dyn ArchiveStream>);
}

/// Archive-level header encryption (`-hp`) read-side surface.
pub(crate) trait HeaderReadOps {
    /// The archive password, when one was supplied.
    fn password(&self) -> Option<&str>;
    /// Whether archive headers are encrypted (`-hp`).
    fn header_encryption(&self) -> bool;
    /// Parsed archive-level encryption parameters, when headers are encrypted.
    fn archive_encr(&self) -> Option<&crypto::EncryptionParams>;
    /// The derived header-encryption keys, when header encryption is active.
    fn archive_keys(&self) -> Option<&crypto::DerivedKeys>;
    /// Adopt the archive-level encryption header read by the family code,
    /// verifying the password.
    fn handle_archive_encrypt_header(&mut self, params: crypto::EncryptionParams) -> RarResult<()>;
}

/// Archive-level header encryption (`-hp`) write-side surface.
pub(crate) trait HeaderWriteOps {
    /// RAR5 KDF strength exponent (`2^strength` iterations) every encryption
    /// record this archive writes uses.
    fn kdf_strength(&self) -> u8;
    /// Length a plaintext header occupies on disk once header encryption is
    /// applied (IV block + padded ciphertext, or unchanged).
    fn on_disk_header_len(&self, plain_len: u64) -> u64;
    /// Write one header block, encrypting it first when header encryption is
    /// active.
    fn write_block_header(&mut self, header_bytes: &[u8]) -> RarResult<()>;
}

/// Volume-set identity and archive-level flags read with it.
pub(crate) trait VolumeReadOps {
    /// Path of the volume the archive was opened as.
    fn path(&self) -> &Path;
    /// Every volume of the set, in order.
    fn volume_paths(&self) -> &[PathBuf];
    /// Record the volume set found on disk (during opening).
    fn set_volume_paths(&mut self, paths: Vec<PathBuf>);
    /// Byte offset where the archive signature starts (0 for plain archives,
    /// >0 when an SFX stub precedes it).
    fn sfx_offset(&self) -> u64;
    /// Record where the signature was found (during opening).
    fn set_sfx_offset(&mut self, offset: u64);
    /// Whether the container is solid at archive level.
    fn archive_solid(&self) -> bool;
    /// Record the container-level solid flag (during opening).
    fn set_archive_solid(&mut self, solid: bool);
}

/// Volume rolls and byte accounting used by the writers.
pub(crate) trait VolumeWriteOps {
    /// Close the current volume and open the next one.
    fn start_next_volume(&mut self) -> RarResult<()>;
    /// Close the current volume and open the next `.rNN` legacy volume.
    fn start_next_volume_rar13(&mut self) -> RarResult<()>;
    /// Bytes already written to the current volume (the budget the family
    /// writers measure their next header/payload against).
    fn bytes_written(&self) -> u64;
    /// Bytes the inline recovery record will occupy at the tail of a volume
    /// whose protected prefix spans `prefix_len` bytes (`0` when no record is
    /// requested). Geometry only, so the family writers reserve room for the
    /// record on top of the end block and keep the volume within `volume_size`.
    fn recovery_volume_reserve(&self, prefix_len: u64) -> u64;
    /// WinRAR's per-volume "term": the bytes after the member data for a volume
    /// of `volume_size` — `volume_size - 8` (the end block) without `-rr`, or
    /// the largest RR-start prefix minus 8 with `-rr`. One constant encodes the
    /// end block and the recovery record reserve, like `FUN_14007de58`.
    fn volume_term(&self, volume_size: u64) -> u64;
    /// Bytes the per-volume quick-open record will occupy at the tail of the
    /// volume being written, one entry per member header cached in that volume
    /// (`pending_header`: the header about to be emitted, which the budget is
    /// being settled for). `0` when quick-open is off or the archive is
    /// single-volume, so the family writers can add it unconditionally.
    fn quick_open_volume_reserve(&self, pending_header: Option<u64>) -> u64;
    /// Note that `packed_run` bytes of member data are about to be written to
    /// the current volume, so the automatic quick-open rule can decide whether
    /// the volume earns its record. No-op unless quick-open is in automatic
    /// mode and the volume has not already earned it.
    fn mark_quick_open_data(&mut self, packed_run: u64);
    /// Account `bytes` written to the current volume.
    fn add_bytes_written(&mut self, bytes: u64);
    /// Zero-based index of the volume currently being written.
    fn current_volume_index(&self) -> usize;
}

/// Progress and cancellation hooks shared by the read and write paths.
pub(crate) trait ProgressCancelOps {
    /// The shared progress handle, for callers that drive the tracker
    /// themselves (the parallel waves). `None` when no callback is installed.
    #[cfg_attr(not(feature = "parallel"), allow(dead_code))]
    fn progress_handle(&self) -> Option<ProgressHandle>;
    /// The caller's cancellation token, for passing to a spawned worker.
    fn cancel_token(&self) -> Option<CancelToken>;
    /// Fail with [`RarError::Cancelled`](crate::RarError::Cancelled) when the
    /// caller's token has been signalled.
    fn check_cancel(&self) -> RarResult<()> {
        if self
            .cancel_token()
            .is_some_and(|token| token.is_cancelled())
        {
            return Err(crate::error::RarError::Cancelled);
        }
        Ok(())
    }
}

/// The write-side services the family pipelines call: parallelism, per-member
/// progress reporting, and the operations whose invariant would otherwise be
/// re-implemented per family.
pub(crate) trait WriteServices {
    /// Compression worker count for this archive (`-mt`).
    fn effective_threads(&self) -> usize;
    /// The index of the member currently being written.
    fn progress_member(&self) -> usize;
    /// Point progress reporting at member `index` of the current batch.
    fn set_progress_member(&mut self, index: usize);
    /// Report `done` of `member_total` bytes for the current member.
    fn report_progress(&mut self, done: u64, member_total: u64);
    /// Record a member header in the quick-open locator at the current stream
    /// position, when the automatic rule caches a member whose packed run is
    /// `packed_run` (see `quick_open_caches`). No-op otherwise.
    fn record_quick_open_entry(&mut self, header_bytes: &[u8], packed_run: u64) -> RarResult<()>;
    /// Seed the RAR5 solid-chain encoder state when absent and start a new
    /// member frame (`EncoderState::begin_member`). Returns whether the chain
    /// was already carry-over solid, which the member header records.
    fn begin_solid_member(&mut self) -> bool;
}

/// The narrow engine surface used by the read path.
///
/// A `dyn WriteEngine` vtable includes the write state, header-writing,
/// volume-writing and write-service methods, which makes a reader-only binary
/// link the encoder, editor and recovery-record writer even though it never
/// calls them. Read-side family code therefore takes `&mut dyn ReadEngine`;
/// the blanket impl composes the capabilities for concrete archive types,
/// while the trait object only carries the methods the reader actually uses.
pub(crate) trait ReadEngine:
    EngineCore
    + ReadStateOps
    + CatalogOps
    + StreamOps
    + HeaderReadOps
    + VolumeReadOps
    + ProgressCancelOps
{
}

impl<T> ReadEngine for T where
    T: EngineCore
        + ReadStateOps
        + CatalogOps
        + StreamOps
        + HeaderReadOps
        + VolumeReadOps
        + ProgressCancelOps
        + ?Sized
{
}

/// The engine surface used by the write/add/append path.
pub(crate) trait WriteEngine:
    ReadEngine + WriteStateOps + HeaderWriteOps + VolumeWriteOps + WriteServices
{
}

impl<T> WriteEngine for T where
    T: ReadEngine + WriteStateOps + HeaderWriteOps + VolumeWriteOps + WriteServices + ?Sized
{
}
