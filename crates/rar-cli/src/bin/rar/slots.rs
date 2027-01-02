//! Bind input occurrences to the inspected catalog. Names select a queue, not
//! a set: one input can consume at most one existing member.
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

use rar_rs::internal::staging::WriteFormat;
use rar_rs::{ArchiveReader, EditPlan, EntryId};

use crate::error::CliResult;

/// Only live entries take part in ordinary name/occurrence matching. RAR5
/// history shares the current name, whereas legacy history is named `name;N`.
pub(crate) fn current(entries: rar_rs::Entries<'_>) -> impl Iterator<Item = rar_rs::Entry<'_>> {
    entries.filter(|e| e.file_version().is_none())
}

pub(crate) fn legacy_version(name: &str) -> Option<(&str, u64)> {
    let (stem, suffix) = name.rsplit_once(';')?;
    let version = suffix.parse().ok()?;
    (version > 0).then_some((stem, version))
}

fn keep_name(keep: &HashSet<String>, legacy: bool, name: &str) -> bool {
    keep.contains(name)
        || legacy && legacy_version(name).is_some_and(|(stem, _)| keep.contains(stem))
}

pub(crate) fn sync_deletes(reader: &rar_rs::ArchiveReader, keep: &HashSet<String>) -> bool {
    let legacy = reader.container_version().is_rar15_to40();
    !keep.is_empty() && reader.entries().any(|e| !keep_name(keep, legacy, e.name()))
}

/// Selection against a reader carries an occurrence, never a reader-scoped ID.
pub(crate) struct Replacement {
    pub path: std::path::PathBuf,
    pub name: String,
    pub occurrence: usize,
}

/// Non-solid legacy archives have no in-place replacement API. Map the
/// survivors and the appended files back to the original catalog slots.
#[derive(Default)]
pub(crate) struct LegacyOrder(Vec<usize>);

impl LegacyOrder {
    pub(crate) fn capture(
        reader: &ArchiveReader,
        replaced: &HashMap<EntryId, usize>,
        deleted: &HashSet<EntryId>,
        added: usize,
    ) -> Self {
        if reader.container_version().is_rar50_plus() || replaced.is_empty() {
            return Self::default();
        }
        let mut seen = HashSet::new();
        let mut duplicates = HashSet::new();
        for entry in reader.entries() {
            let name = entry.metadata().name();
            if !seen.insert(name) {
                duplicates.insert(name);
            }
        }
        if !reader
            .entries()
            .any(|e| replaced.contains_key(&e.id()) && duplicates.contains(e.name()))
        {
            return Self::default();
        }
        let survivors = reader.entries().len() - deleted.len();
        let mut order = Vec::with_capacity(survivors + added);
        let mut moved = HashSet::new();
        let mut next = 0;
        for entry in reader.entries() {
            if let Some(&index) = replaced.get(&entry.id()) {
                order.push(survivors + index);
                moved.insert(index);
            } else if !deleted.contains(&entry.id()) {
                order.push(next);
                next += 1;
            }
        }
        order.extend(
            (0..added)
                .filter(|i| !moved.contains(i))
                .map(|i| survivors + i),
        );
        Self(order)
    }

    pub(crate) fn final_positions(&self) -> Vec<usize> {
        let mut positions = vec![0; self.0.len()];
        for (final_index, &before) in self.0.iter().enumerate() {
            positions[before] = final_index;
        }
        positions
    }

    pub(crate) fn restore(&self, path: &Path, password: Option<&str>) -> CliResult<()> {
        if !self.0.iter().copied().eq(0..self.0.len()) {
            rar_rs::internal::staging::restore_legacy_order(path, password, &self.0)?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct EditOutcome {
    pub plan: EditPlan,
    pub erased: bool,
    /// Input index -> surviving catalog slot, before any append.
    pub written: HashMap<usize, usize>,
    /// Occurrence among live members, independent of the physical position
    /// used by the encoder (which includes historical versions).
    pub occurrences: HashMap<usize, usize>,
    pub order: LegacyOrder,
}

impl EditOutcome {
    /// Input index -> final catalog slot, after in-place replacement,
    /// appending the remaining members and any legacy slot restoration.
    pub fn positions(&self, entries: usize, inputs: usize) -> CliResult<Vec<usize>> {
        let appended = inputs - self.written.len();
        let mut next = entries
            .checked_sub(appended)
            .ok_or("missing staged members")?;
        let positions = self.order.final_positions();
        let mut slots = Vec::with_capacity(inputs);
        for i in 0..inputs {
            let slot = self.written.get(&i).copied().unwrap_or_else(|| {
                let slot = next;
                next += 1;
                slot
            });
            slots.push(positions.get(slot).copied().unwrap_or(slot));
        }
        Ok(slots)
    }
}

/// Index version chains and prune unrelated names in the same walk. A
/// disjoint sync rebuilds from scratch, never an erase plus metadata edit.
fn sync_versions(
    reader: &ArchiveReader,
    names: &[String],
    spec: &str,
    sync_keep: Option<&HashSet<String>>,
) -> CliResult<EditOutcome> {
    let legacy = !reader.container_version().is_rar50_plus();
    let mut removed = Vec::new();
    let kept = reader.entries().filter(|entry| {
        let keep = sync_keep.is_none_or(|keep| keep_name(keep, legacy, entry.name()));
        if !keep {
            removed.push(entry.id());
        }
        keep
    });
    let plan = crate::edit::version_plan(kept, legacy, names, spec)?;
    let erased = !removed.is_empty() && removed.len() == reader.entries().len();
    Ok(EditOutcome {
        erased,
        plan: if erased {
            EditPlan::new()
        } else {
            removed.into_iter().fold(plan, EditPlan::delete)
        },
        ..Default::default()
    })
}

/// Resolve matches after sort and redirect conversion. `a` consumes the next
/// slot; `u/f` may have skipped older occurrences or added a new duplicate.
/// In both cases the returned indices refer to the final write order.
fn matches(
    queues: &mut HashMap<&str, VecDeque<(EntryId, usize)>>,
    incoming: &[String],
    refresh: Option<&[Replacement]>,
    sources: impl Iterator<Item = (std::path::PathBuf, String)>,
) -> CliResult<Vec<(usize, EntryId, usize)>> {
    if let Some(replacements) = refresh {
        let mut positions = HashMap::<_, VecDeque<_>>::new();
        for (i, key) in sources.enumerate() {
            positions.entry(key).or_default().push_back(i);
        }
        return replacements
            .iter()
            .map(|replacement| {
                let &(id, ordinal) = queues
                    .get(replacement.name.as_str())
                    .and_then(|slots| slots.get(replacement.occurrence))
                    .ok_or_else(|| rar_rs::RarError::member_not_found(replacement.name.clone()))?;
                let key = (replacement.path.clone(), replacement.name.clone());
                let i = positions
                    .get_mut(&key)
                    .and_then(VecDeque::pop_front)
                    .ok_or("replacement source was filtered out")?;
                Ok((i, id, ordinal))
            })
            .collect();
    }
    Ok(incoming
        .iter()
        .enumerate()
        .filter_map(|(i, name)| {
            queues
                .get_mut(name.as_str())
                .and_then(VecDeque::pop_front)
                .map(|(id, ordinal)| (i, id, ordinal))
        })
        .collect())
}

/// Keep duplicate and referenced targets in their slots. Ordinary additions
/// still use the streaming batch writer with the chosen compression policy.
pub(crate) fn plan(
    reader: &ArchiveReader,
    members: &crate::write::Members,
    selection: &crate::write::Selection,
    policy: &crate::write::Policy<'_>,
    protection: crate::write::Protection,
    format: &mut WriteFormat,
    split: bool,
) -> CliResult<EditOutcome> {
    let modern = reader.container_version().is_rar50_plus();
    let files = &members.files;
    let incoming: Vec<_> = members.names().cloned().collect();
    let (sync_keep, refresh) = match selection {
        crate::write::Selection::Add { sync_keep, .. } => (sync_keep.as_ref(), None),
        crate::write::Selection::Refresh(replacements) => (None, Some(replacements.as_slice())),
    };
    if let Some(spec) = policy.misc.version_control.as_deref() {
        let mut names = match refresh {
            Some(items) => items.iter().map(|r| r.name.clone()).collect(),
            None => incoming,
        };
        names.sort();
        names.dedup();
        return sync_versions(reader, &names, spec, sync_keep);
    }
    let mut queues = HashMap::<_, VecDeque<_>>::new();
    let mut fixed = HashSet::new();
    for entry in current(reader.entries()) {
        let queue = queues.entry(entry.metadata().name()).or_default();
        if !queue.is_empty() {
            fixed.insert(entry.name().to_owned());
        }
        queue.push_back((entry.id(), queue.len()));
        if let Some(link) = entry.metadata().redirect()
            && matches!(
                link.kind,
                rar_rs::RedirectType::FileCopy | rar_rs::RedirectType::Hardlink
            )
        {
            fixed.insert(link.target);
        }
    }
    let slots = matches(
        &mut queues,
        &incoming,
        refresh,
        members.sources().map(|(p, n)| (p.clone(), n.clone())),
    )?;
    // NTFS streams are separate STM blocks emitted by the path writer,
    // not file-header metadata. Replacing only the payload keeps old STM.
    let needs_streams = cfg!(windows) && policy.misc.save_streams;
    let prefer_in_place = !protection.upgrade
        && !needs_streams
        && refresh.is_some()
        && !split
        && files.len() == incoming.len()
        && modern
        && slots.iter().all(|&(i, id, _)| {
            !files[i].is_dir && WriteFormat::replaceable(reader, id).unwrap_or(false)
        });
    let mut outcome = EditOutcome::default();
    let mut plan = EditPlan::new();
    let mut in_place = HashMap::new();
    let mut replaced = HashMap::new();
    let mut deleted = HashSet::new();
    for (i, id, ordinal) in slots {
        outcome.occurrences.insert(i, ordinal);
        if prefer_in_place || (!protection.upgrade && modern && fixed.contains(&incoming[i])) {
            if needs_streams {
                return Err("cannot update NTFS streams in a duplicate or referenced slot".into());
            }
            files
                .get(i)
                .filter(|f| !f.is_dir)
                .ok_or("cannot move a duplicate or referenced member out of its slot")?;
            if !WriteFormat::replaceable(reader, id)? {
                return Err("cannot replace this member in its original slot".into());
            }
            in_place.insert(id, i);
        } else {
            replaced.insert(id, i);
            deleted.insert(id);
        }
    }
    if let Some(keep) = sync_keep {
        let legacy = !modern;
        deleted.extend(
            reader
                .entries()
                .filter(|e| !keep_name(keep, legacy, e.name()))
                .map(|e| e.id()),
        );
    }
    if !in_place.is_empty() {
        for (slot, entry) in reader
            .entries()
            .filter(|e| !deleted.contains(&e.id()))
            .enumerate()
        {
            if let Some(&i) = in_place.get(&entry.id()) {
                outcome.written.insert(i, slot);
            }
        }
    }
    outcome.order = LegacyOrder::capture(reader, &replaced, &deleted, incoming.len());
    outcome.erased = !deleted.is_empty() && deleted.len() == reader.entries().len();
    if !outcome.erased {
        for id in deleted {
            plan = plan.delete(id);
        }
        for (id, i) in in_place {
            format.replace_file(
                id,
                rar_rs::CompressionLevel::try_from(files[i].level)?,
                &files[i].path,
            )?;
        }
        outcome.plan = plan;
    }
    Ok(outcome)
}
