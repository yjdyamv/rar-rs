//! Verification of the final private volume set, before publication.

use std::collections::HashMap;

use crate::archive_ops;
use crate::cleanup::refused;
use crate::error::{CliError, CliResult};
use rar_rs::internal::staging;
use rar_rs::{ArchiveReader, EntryId, RedirectType};

/// Share decoding only within this read of the staged snapshot. Source,
/// installation and post-publication proofs are independent observations.
pub(super) fn staged(
    reader: &mut ArchiveReader,
    checks: &[(EntryId, [u8; 32])],
    test_all: bool,
    check_references: bool,
) -> CliResult<()> {
    let options = archive_ops::verify_options(None, None);
    let test_failed = |e| CliError::from(e).context("test failed");
    let report = if test_all {
        let mut actual: HashMap<_, _> = checks.iter().map(|&(id, _)| (id, None)).collect();
        let report =
            staging::verify_with_digests(reader, options, &mut actual).map_err(test_failed)?;
        // A failed source slot still refuses deletion, even if another
        // unrelated member failed earlier in archive order.
        for failure in report.failures() {
            if actual.contains_key(&failure.entry_id()) {
                return Err(refused(failure.error()));
            }
        }
        for &(id, expected) in checks {
            require_match(reader, id, expected, actual.remove(&id).flatten())?;
        }
        report
    } else {
        // Without -t do not decode unrelated members. In particular an
        // existing archive can include other password-protected payloads.
        for &(id, expected) in checks {
            let digest = staging::payload_digest(reader, id).map_err(refused)?;
            require_match(reader, id, expected, Some(digest))?;
        }
        if !check_references {
            return Ok(());
        }
        let ids: Vec<_> = reader
            .entries()
            .filter(|e| {
                e.redirect().is_some_and(|r| {
                    matches!(r.kind, RedirectType::FileCopy | RedirectType::Hardlink)
                })
            })
            .map(|e| e.id())
            .collect();
        reader.verify_ids_with(&ids, options).map_err(test_failed)?
    };
    if let Some(failure) = report.failures().first() {
        return Err(format!(
            "test failed: {} member(s) failed: {}",
            report.failed(),
            failure.error()
        )
        .into());
    }
    Ok(())
}

fn require_match(
    reader: &ArchiveReader,
    id: EntryId,
    expected: [u8; 32],
    actual: Option<[u8; 32]>,
) -> CliResult<()> {
    if actual != Some(expected) {
        return Err(refused(format!(
            "staged content differs: {}",
            reader.entry(id)?.name()
        )));
    }
    Ok(())
}
