//! Archive-level metadata stored in the main header (`-ams`).

use std::time::SystemTime;

/// Original archive name and creation time recorded by `-ams`.
///
/// Returned by [`ArchiveReader::archive_metadata`](crate::ArchiveReader::archive_metadata)
/// and [`ArchiveEditor::archive_metadata`](crate::ArchiveEditor::archive_metadata).
/// This is data returned by the library, so the struct is `#[non_exhaustive]`:
/// new fields can be added without breaking callers while existing fields stay
/// directly readable.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ArchiveMetadata {
    /// Original archive name saved in the main header.
    pub name: String,
    /// Original archive creation time saved in the main header.
    pub time: SystemTime,
}
