//! The archive engine's shared vocabulary.
//!
//! This module sits *below* both [`crate::archive`] (which owns `RarArchive`,
//! the object the public facades drive) and [`crate::format`] (the per-family
//! container code). The per-family readers and writers have to name the state
//! an open archive carries ([`ReadState`], [`WriteState`]), the entry types
//! ([`EntryMetadata`], [`BatchEntry`]) and a handful of limits — so those live
//! here rather than in `archive`, and `archive` implements the per-family
//! operations on top instead of the other way round.
//!
//! Nothing in here may depend on `archive` or `format`; the dependency runs
//! `archive` → `format` → `engine` → `{codec, crypto, fs, model, options}`.

use std::io::{Read, Seek, Write};

mod batch;
mod catalog;
mod discovery;
mod entry;
mod plan;
mod state;
mod traits;

pub(crate) use batch::BatchEntry;
#[cfg(feature = "parallel")]
pub(crate) use batch::{BatchPrepareCtx, PreparedEntry};
pub(crate) use catalog::Catalog;
pub use catalog::EntryId;
pub use discovery::discover_volumes;
pub(crate) use discovery::{first_volume_index, mixed_legacy_names};
pub use entry::{Checksum, EntryKind, EntryMetadata, RawTimes, StreamInfo};
pub(crate) use plan::MemberPlan;
pub(crate) use state::{
    CompressionSettings, DecryptedPayload, LegacyDecoder, LegacySolidEncoder, LegacyTailPatch,
    LocatorState, MetadataSettings, OutputState, PendingCommit, Rar4Append, Rar13TailPatch,
    ReadState, SolidAppendEntry, SolidChain, SolidCursor, StreamRecord, WriteState,
};
pub(crate) use traits::{
    CatalogOps, EngineCore, HeaderReadOps, HeaderWriteOps, Parts, ProgressCancelOps, ReadEngine,
    ReadStateOps, StreamOps, VolumeReadOps, VolumeWriteOps, WriteEngine, WriteServices,
    WriteStateOps,
};

/// Maximum accepted RAR5 dictionary-size log (4 GiB, the RAR5 format
/// ceiling; WinRAR 7.30 accepts the same range — larger, non-power-of-two
/// dictionaries only exist in the RAR7 format, which is out of scope).
/// Larger values are rejected at decode time to bound window allocations.
pub(crate) const MAX_DICT_SIZE_LOG: u8 = 15;

/// Members at least this large take the streaming compressed path in
/// `add_file_rar5`: input is compressed in bounded chunks into a
/// temporary spill file and then streamed into the archive, so memory
/// stays bounded for any file size (P4: >4 GiB single-file creation).
pub(crate) const STREAM_COMPRESS_THRESHOLD: u64 = 64 * 1024 * 1024;

/// A seekable read/write sink for archive streams: `File` in production,
/// `Cursor<Vec<u8>>` for in-memory archives (tests, future `-si` support).
pub trait ArchiveStream: Read + Write + Seek {}
impl<T: Read + Write + Seek> ArchiveStream for T {}

/// True when the caller-owned cancellation token has been signalled.
pub(crate) fn cancel_requested(cancel: Option<&crate::hooks::CancelToken>) -> bool {
    cancel.is_some_and(crate::hooks::CancelToken::is_cancelled)
}
