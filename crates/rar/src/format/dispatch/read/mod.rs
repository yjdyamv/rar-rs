//! Read-side orchestration shared by the RAR5, RAR4 and RAR13 families.
//!
//! The family-specific scan and member decode live in
//! [`crate::format::rar5::read`], [`crate::format::rar4::read`] and
//! [`crate::format::rar13::read`]; this module owns the archive-level
//! read policy (opening, destinations, extraction) and the single dispatch
//! point per operation.

pub(crate) mod dest;
pub(crate) mod lookup;
pub(crate) mod members;
pub(crate) mod open;

pub use members::{ExtractionFailure, ExtractionReport};

use crate::engine::ReadEngine;
use crate::error::{RarError, RarResult};

/// Ceiling on how many entries a catalog may hold. A full scan's entry count
/// is bounded only by the physical archive size, and the quick-open payload
/// can describe millions of small entries; neither may expand into multi-GiB
/// allocation of `EntryMetadata`/`FileHeader` objects. The bound is far above
/// any real archive, so only hand-made inputs are rejected.
pub(crate) const MAX_CATALOG_ENTRIES: usize = 1_000_000;

/// Reject a catalog that would grow past `max`.
pub(crate) fn check_entry_cap(count: usize, max: usize) -> RarResult<()> {
    if count >= max {
        return Err(RarError::format(format!(
            "archive catalog exceeds the {max}-entry ceiling"
        )));
    }
    Ok(())
}

/// Ceiling on how many data chunks one continuing member may accumulate
/// across volumes. A real set contributes at most one chunk per volume, so
/// the bound sits far above any archival use; without it a crafted set of
/// tiny continuation headers grows one member's chunk vector (and the
/// cloned extra records it holds) without bound. Enforced by the RAR5
/// catalog builder and the shared legacy split merge alike.
pub(crate) const MAX_MEMBER_CHUNKS: usize = 1_000_000;

/// Reject a continuing member that would grow past `max` chunks.
pub(crate) fn check_chunk_cap(count: usize, max: usize, member: &str) -> RarResult<()> {
    if count >= max {
        return Err(RarError::format(format!(
            "member {member} exceeds the {max}-chunk ceiling"
        )));
    }
    Ok(())
}

/// Whether the parallel extraction path may decode this archive.
///
/// Both container families qualify: RAR5 members are decoded from
/// pre-read payloads, legacy members decode independently through their
/// own file handle (non-solid only — the caller excludes solid chains).
/// RAR 1.3/1.4 keeps the streaming path: its rolling 16-bit checksum is
/// produced by the streaming decoder and is not recomputable from the
/// decoded bytes.
#[cfg_attr(not(feature = "parallel"), allow(dead_code))]
pub(crate) fn supports_parallel_extract(cx: &dyn ReadEngine) -> bool {
    !cx.family().is_rar13()
}

/// Replace a quick-open catalog with the fully scanned one before
/// extraction. A quick-open catalog carries no "STM" service records, and
/// only RAR5 has one — the legacy families always scan, so this is a no-op
/// for them. The family reference stays in this dispatcher.
pub(crate) fn ensure_full_catalog(cx: &mut dyn ReadEngine) -> RarResult<()> {
    if cx.family().is_rar13_to40() {
        return Ok(());
    }
    crate::format::rar5::read::open::ensure_full_catalog(cx)
}

/// Decode member `idx` to memory, honoring the family's solid chains.
pub(crate) fn decode_entry_at(
    cx: &mut dyn ReadEngine,
    idx: usize,
    spec: &crate::options::DecodeSpec,
) -> RarResult<Vec<u8>> {
    if cx.family().is_rar13_to40() {
        return crate::format::rar4::read::decode_rar4_at(cx, idx, spec);
    }
    // Streaming STORE no longer reserves the packed payload first. The
    // Vec-returning API must still reject an unrepresentable output,
    // including for a target reached through the solid driver.
    if cx.entries()[idx].header.unpacked_size > isize::MAX as u64 {
        return Err(RarError::limit_exceeded(
            isize::MAX as u64,
            "decoded member cannot fit in a single buffer",
        ));
    }
    if crate::format::rar5::read::solid::is_solid_chain_member(cx, idx) {
        return crate::format::rar5::read::solid::decode_solid_through(cx, idx, spec);
    }
    crate::format::rar5::read::decode::decode_file_at(cx, idx, spec, None)
}

/// Decode member `idx` streaming into `writer`, honoring the family's
/// solid chains.
pub(crate) fn decode_entry_to(
    cx: &mut dyn ReadEngine,
    idx: usize,
    writer: &mut dyn std::io::Write,
    spec: &crate::options::DecodeSpec,
) -> RarResult<u64> {
    if cx.family().is_rar13_to40() {
        return crate::format::rar4::read::decode_rar4_to(cx, idx, writer, spec);
    }
    if crate::format::rar5::read::solid::is_solid_chain_member(cx, idx) {
        return crate::format::rar5::read::solid::decode_solid_through_to(cx, idx, writer, spec);
    }
    crate::format::rar5::read::decode::decode_file_to(cx, idx, writer, spec, None)
}

#[cfg(all(test, feature = "parallel"))]
mod tests {
    use crate::archive::RarArchive;
    use crate::format::dispatch::read::supports_parallel_extract;

    #[test]
    fn parallel_extraction_covers_both_container_families() {
        let dir = tempfile::tempdir().unwrap();

        let legacy = dir.path().join("v29.rar");
        let mut archive = RarArchive::create_with_options(
            &legacy,
            crate::options::CreateOptions {
                compression: crate::version::ArchiveVersion::V29,
                ..Default::default()
            },
        )
        .unwrap();
        archive.add_bytes("a.txt", b"legacy data", 0).unwrap();
        archive.close().unwrap();
        let legacy = RarArchive::open(&legacy).unwrap();
        assert!(supports_parallel_extract(&legacy));

        let modern = dir.path().join("v50.rar");
        let mut archive =
            RarArchive::create_with_options(&modern, crate::options::CreateOptions::default())
                .unwrap();
        archive.add_bytes("a.txt", b"modern data", 0).unwrap();
        archive.close().unwrap();
        let modern = RarArchive::open(&modern).unwrap();
        assert!(supports_parallel_extract(&modern));
    }
}
