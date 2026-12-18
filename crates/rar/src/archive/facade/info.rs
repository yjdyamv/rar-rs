//! Archive-level metadata and scan summary types.

use std::time::SystemTime;

use crate::detect::ArchiveFamily;
use crate::version::ArchiveVersion;

/// Original archive name and creation time recorded by `-ams`.
///
/// Returned by [`ArchiveReader::archive_origin`](crate::ArchiveReader::archive_origin)
/// and [`ArchiveEditor::archive_origin`](crate::ArchiveEditor::archive_origin).
/// This is data returned by the library, so the struct is `#[non_exhaustive]`:
/// new fields can be added without breaking callers while existing fields stay
/// directly readable.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ArchiveOrigin {
    /// Original archive name saved in the main header.
    pub name: String,
    /// Original archive creation time saved in the main header.
    pub time: SystemTime,
}

/// Damage/truncation conditions observed while scanning an archive.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ArchiveHealth {
    /// A salvage scan had to resync past a corrupt block.
    pub salvage_damaged: bool,
    /// The full scan stopped before the end-of-archive block.
    pub catalog_truncated: bool,
    /// The main archive header failed its checksum.
    pub main_header_damaged: bool,
    /// The end-of-archive block failed its checksum.
    pub end_header_damaged: bool,
    /// A legacy container ended with an incomplete block header.
    pub trailing_header_damaged: bool,
    /// At least one catalogued member came from a damaged header.
    pub any_member_damaged: bool,
    /// Name of the service block the file ends inside, if any.
    pub truncated_service: Option<String>,
}

impl ArchiveHealth {
    /// Whether the scan found no damage or truncation at all.
    pub fn is_clean(&self) -> bool {
        !self.salvage_damaged
            && !self.catalog_truncated
            && !self.main_header_damaged
            && !self.end_header_damaged
            && !self.trailing_header_damaged
            && !self.any_member_damaged
            && self.truncated_service.is_none()
    }
}

/// Cheap snapshot of the archive facts established while opening/scanning it.
///
/// Reading this snapshot never touches the filesystem again. For details that
/// require reading blocks from disk (archive comment, `-ams` origin record,
/// inline recovery record), use the corresponding result-returning methods.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ArchiveInfo {
    /// The container family.
    pub family: ArchiveFamily,
    /// The effective container/member version.
    pub version: ArchiveVersion,
    /// Whether the archive is solid.
    pub solid: bool,
    /// Whether the main header declares a volume set.
    pub volume_set: bool,
    /// Whether a legacy volume set used the newer `.partN.rar` numbering.
    pub new_numbering: bool,
    /// Whether archive headers are encrypted (`-hp`).
    pub headers_encrypted: bool,
    /// Whether the main header declares a quick-open record.
    pub quick_open: bool,
    /// Damage/truncation conditions recorded by the scan.
    pub health: ArchiveHealth,
}
