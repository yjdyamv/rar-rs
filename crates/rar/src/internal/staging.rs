//! Transactional replacement handles used by the CLI and tests.

/// Replacement of a whole archive volume set.
pub use crate::archive::volume_set::StagedVolumeSet;
/// Replacement of a single archive file.
pub use crate::fs::atomic::StagedCopy;

/// Stream an opened SFX module into the first staged volume, before the signature.
pub fn create_prefixed(
    path: &std::path::Path,
    options: crate::WriterOptions,
    prefix: (std::fs::File, u64),
) -> crate::RarResult<crate::ArchiveWriter> {
    crate::ArchiveWriter::create_prefixed(path, options, Some(prefix))
}

/// Restore the CLI's duplicate ordering after a staged legacy append.
pub fn restore_legacy_order(
    path: &std::path::Path,
    password: Option<&str>,
    order: &[usize],
) -> crate::RarResult<()> {
    crate::ArchiveEditor::open_with_password(path, password.unwrap_or_default())?
        .restore_legacy_order(order)
}
