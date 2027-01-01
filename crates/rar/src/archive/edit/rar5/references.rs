//! Keep copy and hard-link records bound to the same original member ID.
use std::collections::HashMap;

use super::MemberEdits;
use crate::archive::{EntryMetadata, references::References};
use crate::error::{RarError, RarResult};
use crate::format::rar5::EXTRA_FILE_REDIRECT;
use crate::format::rar5::headers::{redirect_extra_bytes, retain_extra_records};

pub(super) struct ReferenceUpdate {
    pub extra_data: Vec<u8>,
    pub size: u64,
}

impl MemberEdits {
    pub(super) fn bind_references(&mut self, entries: &[EntryMetadata]) -> RarResult<()> {
        let refs = References::resolve(entries);
        if refs.is_empty() {
            return Ok(());
        }
        let final_name = |i: usize| {
            self.renames
                .get(&i)
                .map_or(entries[i].name(), String::as_str)
        };
        let mut live = HashMap::new();
        for (i, entry) in entries.iter().enumerate() {
            if !self.deleted[i] && !self.versions.contains_key(&i) && entry.file_version().is_none()
            {
                live.entry(final_name(i))
                    .and_modify(|id| *id = None)
                    .or_insert(Some(i));
            }
        }
        for (i, entry) in entries.iter().enumerate() {
            if self.deleted[i] {
                continue;
            }
            let Some(binding) = refs.binding(i)? else {
                continue;
            };
            let target = final_name(binding.target);
            if live.get(target) != Some(&Some(binding.target)) {
                return Err(RarError::invalid_option(format!(
                    "cannot remove, version or obscure the target of {}: {target}",
                    entry.name()
                )));
            }
            let renamed = target != entries[binding.target].name();
            let replaced = self.replacements.get(&binding.payload);
            if replaced.is_some()
                && (entry.file_version().is_some() || self.versions.contains_key(&i))
            {
                return Err(RarError::invalid_option(format!(
                    "replacing {target} would change a historical version of {}",
                    entry.name()
                )));
            }
            if !renamed && replaced.is_none() {
                continue;
            }
            let extra = &entry.header.extra_data;
            let extra_data = if renamed {
                let link = entry
                    .redirect()
                    .ok_or_else(|| RarError::format("missing redirect"))?;
                let mut updated = retain_extra_records(extra, &[EXTRA_FILE_REDIRECT]);
                updated.extend(redirect_extra_bytes(link.kind.code(), target));
                updated
            } else {
                extra.clone()
            };
            let size = replaced.map_or(entry.unpacked_size(), |r| r.data.len() as u64);
            self.references
                .insert(i, ReferenceUpdate { extra_data, size });
        }
        Ok(())
    }
}
