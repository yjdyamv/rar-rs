//! Output protection is a property of this write, not of the original slot.
//! Check the final catalog after metadata edits, independently of `-t`.
use super::{Members, Policy, Selection};
use crate::error::CliResult;
use crate::slots::EditOutcome;
use rar_rs::ArchiveReader;
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(crate) struct Protection {
    pub payloads: bool,
    pub(super) headers: bool,
    pub upgrade: bool,
}

impl Protection {
    pub fn resolve(
        policy: &Policy<'_>,
        reader: Option<&ArchiveReader>,
        selection: &Selection,
        members: &Members,
    ) -> CliResult<Self> {
        let encrypted = reader.is_some_and(ArchiveReader::headers_encrypted);
        let headers = policy.args.header_encrypt.is_some() || encrypted;
        let payloads = policy.password.is_some();
        if headers && !payloads {
            return Err("header encryption requires a non-empty password".into());
        }
        let upgrade = headers && !encrypted && reader.is_some();
        if let Some(old) = reader.filter(|_| upgrade) {
            // Append and the editor preserve the original header mode. Only a
            // complete replacement can use a new encrypted writer. Never turn
            // a partial update into deletion of the remaining old members.
            if policy.misc.version_control.is_some() || !replaces_all(old, selection, members) {
                return Err("-hp cannot encrypt headers while retaining existing members; create a new archive".into());
            }
        }
        Ok(Self {
            payloads,
            headers,
            upgrade,
        })
    }

    pub fn verify(
        self,
        reader: &ArchiveReader,
        data_volumes: usize,
        members: &Members,
        outcome: &EditOutcome,
    ) -> CliResult<()> {
        if self.headers && rar_rs::internal::staging::protected_volumes(reader) != data_volumes {
            return Err("not all staged data volumes have encrypted headers".into());
        }
        if !self.payloads {
            return Ok(());
        }
        // In-place replacements precede the appended tail. A legacy reorder
        // maps the physical append order back into the final catalog order.
        let entries: Vec<_> = reader.entries().collect();
        let appended = members.names().count() - outcome.written.len();
        let mut next = entries
            .len()
            .checked_sub(appended)
            .ok_or("missing staged members")?;
        let positions = outcome.order.final_positions();
        for (i, name) in members.names().enumerate() {
            let index = outcome.written.get(&i).copied().unwrap_or_else(|| {
                let index = next;
                next += 1;
                index
            });
            if !members.has_payload(i) {
                continue;
            }
            let index = positions.get(index).copied().unwrap_or(index);
            let entry = entries.get(index).ok_or("missing staged payload")?;
            if entry.name() != name || !entry.is_encrypted() {
                return Err(
                    format!("staged member is missing requested encryption: {name}").into(),
                );
            }
        }
        Ok(())
    }
}

fn replaces_all(reader: &ArchiveReader, selection: &Selection, members: &Members) -> bool {
    match selection {
        Selection::Refresh(replacements) => replacements.len() == reader.entries().len(),
        Selection::Add { sync_keep, .. } => {
            let mut counts = HashMap::<_, usize>::new();
            for name in members.names() {
                *counts.entry(name.as_str()).or_default() += 1;
            }
            reader.entries().all(|e| {
                sync_keep
                    .as_ref()
                    .is_some_and(|keep| !keep.contains(e.name()))
                    || counts.get_mut(e.name()).is_some_and(|count| {
                        if *count == 0 {
                            return false;
                        }
                        *count -= 1;
                        true
                    })
            })
        }
    }
}
