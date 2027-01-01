//! Member catalog identity: the ordered entry list and the generation token
//! behind [`EntryId`]. One owner so publishing a scan and rotating the token
//! cannot drift apart.

use std::fmt;
use std::ops::{Deref, Index};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::error::{RarError, RarResult};

use super::EntryMetadata;

// The catalog token only needs to stay unique within one reader's lifetime and
// is carried by `EntryId.catalog_token` as a `u64`. A pointer-width counter is
// portable to targets without `u64` atomics (32-bit powerpc among them): it is
// identical on 64-bit hosts and the 2^32-generation space left on 32-bit ones
// is far beyond any real archive's catalog churn.
static NEXT_CATALOG_TOKEN: AtomicUsize = AtomicUsize::new(1);

fn allocate_catalog_token() -> RarResult<u64> {
    NEXT_CATALOG_TOKEN
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            (current != 0).then(|| current.checked_add(1).unwrap_or(0))
        })
        .map(|token| token as u64)
        .map_err(|_| RarError::invalid_state("archive reader ID space is exhausted"))
}

/// Opaque identity of one member in an [`ArchiveReader`](crate::ArchiveReader)'s
/// entry catalog.
///
/// IDs distinguish duplicate member names and carry the member's packed-
/// payload position, so a catalog rebuild that only reorders entries (the
/// quick-open rescan before extraction) still resolves an ID to the member
/// it names. They are scoped to the reader or editor that created them:
/// using an ID with another facade returns [`RarError::StaleEntryId`], even
/// when both opened the same file. An ID whose member is no longer present
/// in the catalog fails the same way instead of addressing whatever member
/// now sits at its old index.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntryId {
    catalog_token: u64,
    index: usize,
    /// Packed-payload offset of the member's first chunk when the ID was
    /// minted (`None` only for degenerate entries without data chunks).
    data_offset: Option<u64>,
}

impl fmt::Debug for EntryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EntryId(..)")
    }
}

impl EntryId {
    /// Mint an ID for `entry` at `index` in the catalog identified by
    /// `catalog_token`.
    pub(crate) fn mint(catalog_token: u64, index: usize, entry: &EntryMetadata) -> Self {
        EntryId {
            catalog_token,
            index,
            data_offset: entry.chunks.first().map(|chunk| chunk.data_offset),
        }
    }

    /// Resolve this ID against a catalog: the token must match, and the
    /// member is located by its minted index when the catalog kept that
    /// order, otherwise by its packed-payload offset — a quick-open rescan
    /// can reorder the same member set under one token, and the offset keeps
    /// the ID pointing at the member it names.
    pub(crate) fn resolve(self, entries: &[EntryMetadata], catalog_token: u64) -> RarResult<usize> {
        if self.catalog_token != catalog_token {
            return Err(RarError::StaleEntryId);
        }
        let matches_member = |entry: &EntryMetadata| {
            entry.chunks.first().map(|chunk| chunk.data_offset) == self.data_offset
        };
        if let Some(entry) = entries.get(self.index)
            && matches_member(entry)
        {
            return Ok(self.index);
        }
        entries
            .iter()
            .position(matches_member)
            .ok_or(RarError::StaleEntryId)
    }
}

/// The ordered member list and its generation token, owned together.
pub(crate) struct Catalog {
    entries: Vec<EntryMetadata>,
    token: u64,
}

impl Default for Catalog {
    fn default() -> Self {
        Self::new()
    }
}

impl Catalog {
    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::new(),
            token: 0,
        }
    }

    /// Identity token of the current catalog (`0` before the first scan).
    pub(crate) fn token(&self) -> u64 {
        self.token
    }

    pub(crate) fn as_slice(&self) -> &[EntryMetadata] {
        &self.entries
    }

    /// Rotate the token while keeping the entry list (used after an edit).
    pub(crate) fn rotate_token(&mut self) -> RarResult<()> {
        self.token = allocate_catalog_token()?;
        Ok(())
    }

    /// Replace the entries without changing the token (quick-open completion
    /// and salvage rebuilds stay within one reader generation; payload offsets
    /// resolve identities across the reorder).
    pub(crate) fn replace_entries_preserving_ids(&mut self, entries: Vec<EntryMetadata>) {
        self.entries = entries;
    }

    /// Drop every entry without changing the token.
    pub(crate) fn clear_entries_preserving_ids(&mut self) {
        self.entries.clear();
    }

    /// Discard entries appended by a staged writer without invalidating the
    /// original reader's IDs. The writer never edits the catalog prefix.
    pub(crate) fn discard_emitted_since(&mut self, original_len: usize) {
        debug_assert!(self.entries.len() >= original_len);
        self.entries.truncate(original_len);
    }

    /// Append one emitted member during writing.
    pub(crate) fn push(&mut self, entry: EntryMetadata) {
        self.entries.push(entry);
    }

    /// Resolve an ID against this catalog.
    pub(crate) fn resolve(&self, id: EntryId) -> RarResult<usize> {
        id.resolve(&self.entries, self.token)
    }
}

impl Deref for Catalog {
    type Target = [EntryMetadata];

    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

impl Index<usize> for Catalog {
    type Output = EntryMetadata;

    fn index(&self, index: usize) -> &Self::Output {
        &self.entries[index]
    }
}
