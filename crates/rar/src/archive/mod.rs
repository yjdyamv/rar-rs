//! Typed role facades over the internal archive engine.
//!
//! [`ArchiveReader`] (listing/reading/verification), [`ArchiveWriter`]
//! (create/append) and [`ArchiveEditor`] (delete/rename/comment/recovery)
//! are the supported public API (ADR 0006). Their types live in
//! [`facade`], the private `RarArchive` session engine lives in [`session`],
//! and edits over existing archives live in [`edit`].
pub(crate) mod edit;
mod facade;
mod reconstruct;
mod references;
pub(crate) mod session;
pub(crate) mod volume_set;

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;

// Re-exported for this module's children, which reach them as `super::X`.
pub(crate) use crate::engine::{
    ArchiveStream, DecryptedPayload, PendingCommit, StreamRecord, cancel_requested,
};

pub(crate) use crate::engine::BatchEntry;
pub use crate::engine::discover_volumes;
pub use crate::engine::{Checksum, EntryKind, EntryMetadata, RawTimes, StreamInfo};
pub use crate::format::dispatch::read::{ExtractionFailure, ExtractionReport};
pub(crate) use crate::fs::volume::{
    volume_base_of, volume_path, volume_path_padded, volume_path_rar4,
};
pub use crate::model::{Redirect, RedirectType};
pub use edit::outcome::{EditCommitState, EditFailure};
pub use edit::volume_comment::{set_volume_comment, set_volume_comment_with_password};
pub use facade::writer::WriteFormat;
pub use facade::{
    AppendOptions, ArchiveEditor, ArchiveHealth, ArchiveInfo, ArchiveOrigin, ArchiveReader,
    ArchiveWriter, CompressionLevel, EditOp, EditOptions, EditPlan, EditReport, Entries, Entry,
    EntryId, EntryMatches, EntryWriteOptions, OpenOptions, RecoveryRecord, RedirectMember,
    SalvageOptions, ScanStrategy, SolidMode, ThreadCount, VerificationFailure, VerificationReport,
    VolumeOwnershipReport, WriteEntry, WriteReport, WriterOptions,
};
pub use reconstruct::{ReconstructReport, reconstruct_archive, reconstruct_archive_with};

pub(crate) use session::RarArchive;
#[cfg(test)]
pub(crate) use session::stage_file;

/// Convert a wall-clock instant to the archive timestamp pair `(unixtime
/// seconds, nanoseconds)`. Pre-epoch instants clamp to the epoch and seconds
/// Pre-epoch instants clamp to `(0, 0)` (no wrap), and values beyond the
/// 32-bit RAR field clamp to `u32::MAX`, matching the legacy timestamp
/// fields.
pub(crate) fn system_time_to_unix_parts(time: std::time::SystemTime) -> (u32, u32) {
    let (secs, ns) = crate::civil_time::system_time_to_unix_signed(time).unwrap_or((0, 0));
    if secs < 0 {
        (0, 0)
    } else {
        (crate::civil_time::clamp_unix_secs_u32(secs), ns)
    }
}
