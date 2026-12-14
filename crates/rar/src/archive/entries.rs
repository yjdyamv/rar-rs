//! Entry catalog views: [`EntryId`], [`EntryRef`], [`Entries`], [`EntryMatches`]
//! and the catalog-token allocator. Split out of `reader.rs` so the facade and
//! the iteration types stay readable on their own.

use std::fmt;
use std::iter::FusedIterator;
use std::sync::atomic::{AtomicU64, Ordering};

use super::ArchiveEntry;
use crate::error::{RarError, RarResult};

static NEXT_CATALOG_TOKEN: AtomicU64 = AtomicU64::new(1);

pub(crate) fn allocate_catalog_token() -> RarResult<u64> {
    NEXT_CATALOG_TOKEN
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            (current != 0).then(|| current.checked_add(1).unwrap_or(0))
        })
        .map_err(|_| RarError::invalid_state("archive reader ID space is exhausted"))
}

/// Opaque identity of one member in an [`ArchiveReader`](crate::ArchiveReader)'s entry catalog.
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
    pub(crate) fn mint(catalog_token: u64, index: usize, entry: &ArchiveEntry) -> Self {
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
    ///
    /// This is the one identity convention every facade (reader, editor)
    /// applies, so stale/valid semantics cannot differ between them.
    pub(crate) fn resolve(self, entries: &[ArchiveEntry], catalog_token: u64) -> RarResult<usize> {
        if self.catalog_token != catalog_token {
            return Err(RarError::StaleEntryId);
        }
        let matches_member = |entry: &ArchiveEntry| {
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

/// An archive entry paired with its reader-scoped [`EntryId`].
#[derive(Clone, Copy)]
pub struct EntryRef<'a> {
    pub(crate) id: EntryId,
    pub(crate) entry: &'a ArchiveEntry,
}

impl<'a> EntryRef<'a> {
    pub(crate) fn new(id: EntryId, entry: &'a ArchiveEntry) -> Self {
        EntryRef { id, entry }
    }

    /// Return the reader-scoped identity of this entry.
    pub fn id(self) -> EntryId {
        self.id
    }

    /// Return the entry metadata exposed by the legacy [`ArchiveEntry`] API.
    pub fn metadata(self) -> &'a ArchiveEntry {
        self.entry
    }
}

impl fmt::Debug for EntryRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EntryRef")
            .field("id", &self.id)
            .field("entry", self.entry)
            .finish()
    }
}

impl std::ops::Deref for EntryRef<'_> {
    type Target = ArchiveEntry;

    fn deref(&self) -> &Self::Target {
        self.entry
    }
}

/// Iterator over every member in archive order.
pub struct Entries<'a> {
    catalog_token: u64,
    entries: std::iter::Enumerate<std::slice::Iter<'a, ArchiveEntry>>,
}

impl<'a> Entries<'a> {
    pub(crate) fn new(catalog_token: u64, entries: &'a [ArchiveEntry]) -> Self {
        Entries {
            catalog_token,
            entries: entries.iter().enumerate(),
        }
    }
}

impl<'a> Iterator for Entries<'a> {
    type Item = EntryRef<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        self.entries.next().map(|(index, entry)| EntryRef {
            id: EntryId::mint(self.catalog_token, index, entry),
            entry,
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.entries.size_hint()
    }
}

impl DoubleEndedIterator for Entries<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.entries.next_back().map(|(index, entry)| EntryRef {
            id: EntryId::mint(self.catalog_token, index, entry),
            entry,
        })
    }
}

impl ExactSizeIterator for Entries<'_> {}
impl FusedIterator for Entries<'_> {}

/// Iterator over all entries whose stored name exactly matches a query.
///
/// Unlike the legacy name-based operations, this iterator does not collapse
/// duplicate names; each match carries its own [`EntryId`].
pub struct EntryMatches<'reader, 'query> {
    catalog_token: u64,
    name: &'query str,
    entries: std::iter::Enumerate<std::slice::Iter<'reader, ArchiveEntry>>,
}

impl<'reader, 'query> EntryMatches<'reader, 'query> {
    pub(crate) fn new(
        catalog_token: u64,
        name: &'query str,
        entries: &'reader [ArchiveEntry],
    ) -> Self {
        EntryMatches {
            catalog_token,
            name,
            entries: entries.iter().enumerate(),
        }
    }
}

impl EntryMatches<'_, '_> {
    /// The one member with this name: a missing name is
    /// [`RarError::MemberNotFound`], duplicates are
    /// [`RarError::AmbiguousMember`] with the number of matches.
    ///
    /// Both archive facades (`RarReader`, `RarEditor`) resolve a name through
    /// this, so they cannot disagree about which entry a name refers to.
    pub(crate) fn unique(mut self) -> RarResult<EntryId> {
        let name = self.name;
        let Some(first) = self.next() else {
            return Err(RarError::member_not_found(name.to_string()));
        };
        let additional = self.count();
        if additional != 0 {
            return Err(RarError::ambiguous_member(name.to_string(), additional + 1));
        }
        Ok(first.id())
    }
}

impl<'reader> Iterator for EntryMatches<'reader, '_> {
    type Item = EntryRef<'reader>;

    fn next(&mut self) -> Option<Self::Item> {
        self.entries.find_map(|(index, entry)| {
            (entry.name() == self.name).then_some(EntryRef {
                id: EntryId::mint(self.catalog_token, index, entry),
                entry,
            })
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, self.entries.size_hint().1)
    }
}

impl DoubleEndedIterator for EntryMatches<'_, '_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.entries
            .rfind(|(_, entry)| entry.name() == self.name)
            .map(|(index, entry)| EntryRef {
                id: EntryId::mint(self.catalog_token, index, entry),
                entry,
            })
    }
}

impl FusedIterator for EntryMatches<'_, '_> {}
