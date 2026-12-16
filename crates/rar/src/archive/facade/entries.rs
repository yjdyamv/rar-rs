//! Entry catalog views: [`EntryId`], [`Entry`], [`Entries`], [`EntryMatches`]
//! and the catalog-token allocator. Split out of `reader.rs` so the facade and
//! the iteration types stay readable on their own.

use std::fmt;
use std::iter::FusedIterator;

use crate::archive::EntryMetadata;
pub use crate::engine::EntryId;
use crate::error::{RarError, RarResult};

/// An archive entry paired with its reader-scoped [`EntryId`].
#[derive(Clone, Copy)]
pub struct Entry<'a> {
    pub(crate) id: EntryId,
    pub(crate) entry: &'a EntryMetadata,
}

impl<'a> Entry<'a> {
    pub(crate) fn new(id: EntryId, entry: &'a EntryMetadata) -> Self {
        Entry { id, entry }
    }

    /// Return the reader-scoped identity of this entry.
    pub fn id(self) -> EntryId {
        self.id
    }

    /// Return the owned-metadata view behind this catalog entry.
    pub fn metadata(self) -> &'a EntryMetadata {
        self.entry
    }
}

impl fmt::Debug for Entry<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entry")
            .field("id", &self.id)
            .field("entry", self.entry)
            .finish()
    }
}

impl std::ops::Deref for Entry<'_> {
    type Target = EntryMetadata;

    fn deref(&self) -> &Self::Target {
        self.entry
    }
}

/// Iterator over every member in archive order.
pub struct Entries<'a> {
    catalog_token: u64,
    entries: std::iter::Enumerate<std::slice::Iter<'a, EntryMetadata>>,
}

impl<'a> Entries<'a> {
    pub(crate) fn new(catalog_token: u64, entries: &'a [EntryMetadata]) -> Self {
        Entries {
            catalog_token,
            entries: entries.iter().enumerate(),
        }
    }
}

impl<'a> Iterator for Entries<'a> {
    type Item = Entry<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        self.entries.next().map(|(index, entry)| Entry {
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
        self.entries.next_back().map(|(index, entry)| Entry {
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
    entries: std::iter::Enumerate<std::slice::Iter<'reader, EntryMetadata>>,
}

impl<'reader, 'query> EntryMatches<'reader, 'query> {
    pub(crate) fn new(
        catalog_token: u64,
        name: &'query str,
        entries: &'reader [EntryMetadata],
    ) -> Self {
        EntryMatches {
            catalog_token,
            name,
            entries: entries.iter().enumerate(),
        }
    }
}

impl EntryMatches<'_, '_> {
    /// Return the one member with this name: a missing name is
    /// [`RarError::MemberNotFound`], duplicates are
    /// [`RarError::AmbiguousMember`] with the number of matches.
    ///
    /// Both archive facades resolve a name through this, so they cannot
    /// disagree about which entry a name refers to.
    pub fn unique(mut self) -> RarResult<EntryId> {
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
    type Item = Entry<'reader>;

    fn next(&mut self) -> Option<Self::Item> {
        self.entries.find_map(|(index, entry)| {
            (entry.name() == self.name).then_some(Entry {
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
            .map(|(index, entry)| Entry {
                id: EntryId::mint(self.catalog_token, index, entry),
                entry,
            })
    }
}

impl FusedIterator for EntryMatches<'_, '_> {}
