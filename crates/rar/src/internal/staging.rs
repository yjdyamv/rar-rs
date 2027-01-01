//! Transactional replacement handles used by the CLI and tests.

/// Replacement of a whole archive volume set.
pub use crate::archive::volume_set::{PreparedVolumeSet, StagedVolumeSet};
/// Replacement of a single archive file.
pub use crate::fs::atomic::{StagedCopy, is_private_stage};
pub use crate::fs::evidence::{FileProof, handle_identity};

/// Reacquire publication exclusion, refusing a pending recovery journal.
pub fn with_cleanup_lock<T>(
    first: &std::path::Path,
    cleanup: impl FnOnce() -> T,
) -> crate::RarResult<T> {
    let _lock = crate::fs::atomic::acquire_archive_lock(
        &crate::fs::atomic::parent_dir(first),
        &crate::fs::volume::volume_base_of(first),
    )?;
    Ok(cleanup())
}

/// Hash a staged member in bounded space, including the actual result of
/// in-place replacement, compression, encryption and legacy reordering.
pub fn payload_digest(
    reader: &mut crate::ArchiveReader,
    id: crate::EntryId,
) -> crate::RarResult<[u8; 32]> {
    let mut sink = crate::fs::evidence::HashSink::default();
    // The CLI may have just archived a file larger than the defaults for
    // reading untrusted archives. As for `-t`, stream it without a size cap.
    reader.copy_entry_to_with(
        id,
        &mut sink,
        crate::ReadOptions::new().unlimited_unpacked_bytes(),
    )?;
    Ok(sink.finish())
}

/// Record the output of each successful extraction before the next member.
pub fn track_extraction(mut options: crate::ExtractOptions) -> crate::ExtractOptions {
    options.track_outputs = true;
    options
}

/// Require complete catalog coverage and verify each actual destination.
/// A partial extraction is a success without deletion authority.
pub fn verify_extraction(
    report: &crate::ExtractionReport,
    entries: usize,
) -> std::io::Result<bool> {
    report.verify_outputs(entries)
}

/// Initial modern volume name, before the writer knows whether it will
/// demote the set to a single archive or zero-pad the final part numbers.
pub fn first_part(path: &std::path::Path) -> std::path::PathBuf {
    use crate::fs::volume::{volume_base_of, volume_path};
    volume_path(
        &crate::fs::atomic::parent_dir(path),
        &volume_base_of(path),
        1,
    )
}

/// Stream an opened SFX module into the first staged volume, before the signature.
pub fn create_prefixed(
    path: &std::path::Path,
    options: crate::WriterOptions,
    prefix: (std::fs::File, u64),
) -> crate::RarResult<crate::ArchiveWriter> {
    crate::ArchiveWriter::create_prefixed(path, options, Some(prefix))
}

/// Apply the CLI output password policy to replacements, independently of
/// the original slot's encryption. The public editor defaults are unchanged.
pub fn replacement_options(encrypt: bool) -> crate::EditOptions {
    let mut options = crate::EditOptions::new().allow_replacement_password_change(true);
    options.encrypt_replacements = encrypt;
    options
}

/// Length of the header-protected prefix of a fully scanned staged set.
/// Compare against the writer's final data volume count, not a discovery guess.
pub fn protected_volumes(reader: &crate::ArchiveReader) -> usize {
    reader.protected_volumes()
}

/// Data volumes after the editor's last successful rewrite and rescan.
/// A comment can change both the part count and the width of every name.
pub fn edited_data_paths(editor: &crate::ArchiveEditor) -> &[std::path::PathBuf] {
    editor.data_paths()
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
