//! Edit transactions: delete, rename, comment and recovery-record
//! mutation share one plan/execute pipeline (the rewrite engine behind
//! `RarArchive` and [`crate::ArchiveEditor`]). Methods on `RarArchive`
//! in a sibling impl block (see `crate::archive::mod`).
//!
//! Role split:
//! - [`multivolume`] — multi-volume rewrite and `.rev` regeneration,
//! - [`transaction`] — catalog validation and transaction selection,
//! - [`apply`] — staged commit, comment access and lock check,
//! - [`plan`] — the rewrite plan walker,
//! - [`execute`] — plan execution and the copy pipeline,
//! - [`solid_repack`] — the shared solid-chain packed read / decode / recompress,
//! - [`header`] — main-header rebuilding and locator/record helpers.

mod apply;
mod execute;
mod header;
mod multivolume;
mod plan;
mod references;
mod solid_repack;
#[cfg(test)]
mod tests;
mod transaction;

use super::EditSummary;
pub(crate) use apply::edit_plan;
use std::collections::HashMap;
use std::time::SystemTime;

/// Catalog IDs have been resolved, but combinations have not been checked.
#[derive(Default)]
pub(crate) struct ResolvedEdit {
    pub deletes: Vec<usize>,
    pub renames: Vec<(usize, String)>,
    pub versions: HashMap<usize, u64>,
    pub replacements: HashMap<usize, Replacement>,
    pub allow_replacement_password_change: bool,
    pub archive: ArchiveChanges,
}

#[derive(Default)]
pub(crate) struct ArchiveChanges {
    /// Empty bytes remove the comment; absence preserves it.
    pub comment: Option<Vec<u8>>,
    /// Zero removes the record; absence carries its existing strength.
    pub force_rr: Option<u8>,
    /// None preserves the editor's default; the CLI supplies the resolved mode.
    pub quick_open: Option<crate::options::QuickOpenPolicy>,
    pub origin: Option<OriginChange>,
}

pub(crate) enum OriginChange {
    Remove,
    Save(Option<SystemTime>),
}

/// Member operations after conflict checks and directory expansion.
#[derive(Default)]
struct MemberEdits {
    deleted: Vec<bool>,
    chains: Vec<(usize, usize)>,
    renames: HashMap<usize, String>,
    references: HashMap<usize, references::ReferenceUpdate>,
    versions: HashMap<usize, u64>,
    replacements: HashMap<usize, Replacement>,
}

/// One step of a surgical archive rewrite.
enum RewriteOp {
    /// Copy one block verbatim: `header_bytes` followed by `len` bytes of
    /// data starting at `src_data` in the original archive. `qo_header`
    /// holds the header bytes for the rebuilt quick-open record (copied
    /// file blocks only, plaintext archives only).
    CopyBlock {
        header_bytes: Vec<u8>,
        src_data: u64,
        len: u64,
        /// The header was re-serialized in plaintext (a rename) and must be
        /// re-emitted through `write_block_header`, so `-hp` encrypts it.
        /// Verbatim copies carry their original on-disk bytes (already
        /// encrypted) and are written raw.
        rebuild_header: bool,
        qo_header: Option<Vec<u8>>,
    },
    /// Every affected chain member advances the original decoder window,
    /// including deleted members and replacements at a chain head.
    Recompress {
        idx: usize,
        chain_head: bool,
        action: ChainAction,
    },
    /// Standalone replacement with a fresh encoder.
    Replace {
        idx: usize,
        replacement: Replacement,
    },
}

enum ChainAction {
    Keep,
    Delete,
    Replace(Replacement),
}

/// A path replacement carries its own filesystem metadata. A public byte
/// replacement has no such source and keeps the original attributes/owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IncomingFile {
    pub encoding: crate::options::ReplacementEncoding,
    pub metadata: crate::format::rar5::write::add::FileMetadata,
}

impl IncomingFile {
    pub(crate) fn read(
        path: &std::path::Path,
        settings: &crate::engine::MetadataSettings,
        encoding: crate::options::ReplacementEncoding,
    ) -> crate::error::RarResult<(Self, Vec<u8>)> {
        use std::io::Read;
        let mut file = std::fs::File::open(path)?;
        let source = file.metadata()?;
        if !source.is_file() {
            return Err(crate::error::RarError::invalid_option(
                "replacement must be a regular file",
            ));
        }
        let metadata =
            crate::format::rar5::write::add::FileMetadata::capture(settings, &source, path);
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        if data.len() as u64 != source.len() {
            return Err(crate::error::RarError::invalid_state(
                "replacement file changed size during read",
            ));
        }
        Ok((Self { encoding, metadata }, data))
    }
}

/// New content for one in-place member replacement (see
/// [`RewriteOp::Replace`]): the member's new plaintext and the mtime to
/// stamp on the rebuilt header.
pub(crate) struct Replacement {
    /// Require encryption even when the replaced slot was plaintext.
    pub encrypt: bool,
    pub incoming: Option<IncomingFile>,
    pub data: Vec<u8>,
    pub mtime: u32,
    pub mtime_ns: u64,
}

/// The result of planning a rewrite: the blocks to emit, in order.
struct RewritePlan {
    ops: Vec<RewriteOp>,
    /// Verbatim bytes of the archive encryption header (if any), written
    /// before the rebuilt main header.
    encrypt_header: Option<Vec<u8>>,
    /// Main header fields after stripping the old locator and origin.
    flags: u64,
    extra: Vec<u8>,
    quick_open: crate::options::QuickOpenPolicy,
    /// Recovery percentage from the dropped RR record; the record is
    /// rebuilt over the rewritten archive.
    rr_percent: Option<u8>,
    /// New archive comment (CMT service block), written right after the
    /// main header.
    comment: Option<Vec<u8>>,
}
