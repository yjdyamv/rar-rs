//! A hard link or file copy names a previously extracted archive member.
//! Unlike a symlink, it cannot stand alone. Resolve against the whole catalog
//! even when only a subset is being tested or edited.
use std::collections::HashMap;

use super::{EntryMetadata, RedirectType};
use crate::error::{RarError, RarResult};

pub(super) fn is_payload_reference(entry: &EntryMetadata) -> bool {
    entry
        .redirect()
        .is_some_and(|r| matches!(r.kind, RedirectType::Hardlink | RedirectType::FileCopy))
}

#[derive(Clone, Copy)]
pub(super) struct Binding {
    /// Keep the exact dependency when renaming a link in a chain.
    pub target: usize,
    /// The regular file that determines the logical size of every link.
    pub payload: usize,
}

/// Index only references. A missing binding includes ambiguous names, forward
/// references, cycles, and chains that never reach a regular payload.
#[derive(Default)]
pub(super) struct References(HashMap<usize, Option<Binding>>);

impl References {
    pub(super) fn resolve(entries: &[EntryMetadata]) -> Self {
        let mut refs = Self::default();
        if !entries.iter().any(is_payload_reference) {
            return refs;
        }
        let mut current = HashMap::new();
        for (i, entry) in entries.iter().enumerate() {
            if entry.file_version().is_none() {
                current
                    .entry(entry.name())
                    .and_modify(|id| *id = None)
                    .or_insert(Some(i));
            }
        }
        for (i, entry) in entries.iter().enumerate() {
            let Some(link) = entry.redirect() else {
                continue;
            };
            if !matches!(link.kind, RedirectType::Hardlink | RedirectType::FileCopy) {
                continue;
            }
            // Earlier bindings have already been resolved, including failures.
            // This avoids recursion and repeated walks of long chains.
            let binding = current
                .get(link.target.as_str())
                .copied()
                .flatten()
                .and_then(|target| {
                    let source = &entries[target];
                    if target >= i || source.is_dir() {
                        return None;
                    }
                    let payload = if source.is_redirect() {
                        refs.0.get(&target)?.as_ref()?.payload
                    } else {
                        target
                    };
                    Some(Binding { target, payload })
                });
            refs.0.insert(i, binding);
        }
        refs
    }

    pub(super) fn binding(&self, index: usize) -> RarResult<Option<Binding>> {
        match self.0.get(&index) {
            Some(None) => Err(RarError::format(
                "copy or hard link has no unambiguous earlier payload",
            )),
            target => Ok(target.copied().flatten()),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
