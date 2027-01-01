//! Bind input occurrences to the staged catalog. Names select a queue, not
//! a set: one input can consume at most one existing member.
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

use rar_rs::{ArchiveEditor, EditPlan, EntryId};

use crate::error::{CliError, CliResult};
use crate::name_policy::Collected;

/// Selection against a reader carries an occurrence, never a reader-scoped ID.
pub(crate) struct Replacement {
    pub path: std::path::PathBuf,
    pub name: String,
    pub occurrence: usize,
}

fn replace_file(
    plan: EditPlan,
    id: EntryId,
    item: &Collected,
    seconds: bool,
) -> CliResult<EditPlan> {
    let data = std::fs::read(&item.path).map_err(|error| {
        CliError::from(error).context(format!("read source {}", item.path.display()))
    })?;
    let modified = std::fs::metadata(&item.path)?.modified()?;
    let since = modified
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = u32::try_from(since.as_secs()).unwrap_or(u32::MAX);
    let ns = if seconds {
        0
    } else {
        u64::from(since.subsec_nanos())
    };
    Ok(plan.replace_raw(id, data, secs, ns))
}

/// Non-solid legacy archives have no in-place replacement API. Map the
/// survivors and the appended files back to the original catalog slots.
#[derive(Default)]
pub(crate) struct LegacyOrder(Vec<usize>);

impl LegacyOrder {
    pub(crate) fn capture(
        editor: &ArchiveEditor,
        replaced: &HashMap<EntryId, usize>,
        deleted: &HashSet<EntryId>,
        added: usize,
    ) -> Self {
        if editor.is_rar50_plus() || replaced.is_empty() {
            return Self::default();
        }
        let mut seen = HashSet::new();
        let mut duplicates = HashSet::new();
        for entry in editor.entries() {
            let name = entry.metadata().name();
            if !seen.insert(name) {
                duplicates.insert(name);
            }
        }
        if !editor
            .entries()
            .any(|e| replaced.contains_key(&e.id()) && duplicates.contains(e.name()))
        {
            return Self::default();
        }
        let survivors = editor.entries().len() - deleted.len();
        let mut order = Vec::with_capacity(survivors + added);
        let mut moved = HashSet::new();
        let mut next = 0;
        for entry in editor.entries() {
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
    pub erased: bool,
    /// Input index -> surviving catalog slot, before any append.
    pub written: HashMap<usize, usize>,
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

/// Version edits already moved the current members into history. Only
/// prune unrelated names; never match the incoming files a second time.
fn sync_versions(
    editor: &mut ArchiveEditor,
    sync_keep: Option<&HashSet<String>>,
) -> CliResult<EditOutcome> {
    let Some(keep) = sync_keep else {
        return Ok(EditOutcome::default());
    };
    let legacy = !editor.is_rar50_plus();
    let mut plan = EditPlan::new();
    for entry in editor.entries() {
        let name = entry.name();
        let history = legacy
            && name.rsplit_once(';').is_some_and(|(stem, suffix)| {
                keep.contains(stem) && suffix.parse::<u64>().is_ok_and(|version| version > 0)
            });
        if !keep.contains(name) && !history {
            plan = plan.delete(entry.id());
        }
    }
    let mut outcome = EditOutcome::default();
    if !plan.is_empty() {
        editor.apply(plan)?;
        outcome.erased = editor.entries().len() == 0;
    }
    Ok(outcome)
}

/// Resolve matches after sort and redirect conversion. `a` consumes the next
/// slot; `u/f` may have skipped older occurrences or added a new duplicate.
/// In both cases the returned indices refer to the final write order.
fn matches(
    queues: &mut HashMap<&str, VecDeque<EntryId>>,
    incoming: &[String],
    refresh: Option<&[Replacement]>,
    sources: impl Iterator<Item = (std::path::PathBuf, String)>,
) -> CliResult<Vec<(usize, EntryId)>> {
    if let Some(replacements) = refresh {
        let mut positions = HashMap::<_, VecDeque<_>>::new();
        for (i, key) in sources.enumerate() {
            positions.entry(key).or_default().push_back(i);
        }
        return replacements
            .iter()
            .map(|replacement| {
                let id = queues
                    .get(replacement.name.as_str())
                    .and_then(|slots| slots.get(replacement.occurrence))
                    .ok_or_else(|| rar_rs::RarError::member_not_found(replacement.name.clone()))?;
                let key = (replacement.path.clone(), replacement.name.clone());
                let i = positions
                    .get_mut(&key)
                    .and_then(VecDeque::pop_front)
                    .ok_or("replacement source was filtered out")?;
                Ok((i, *id))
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
                .map(|id| (i, id))
        })
        .collect())
}

/// Keep duplicate and referenced targets in their slots. Ordinary additions
/// still use the streaming batch writer with the chosen compression policy.
pub(crate) fn apply(
    editor: &mut ArchiveEditor,
    members: &crate::write::Members,
    selection: &crate::write::Selection,
    policy: &crate::write::Policy<'_>,
    protection: crate::write::Protection,
    format: &rar_rs::internal::staging::WriteFormat,
    split: bool,
) -> CliResult<EditOutcome> {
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
        let edits = crate::edit::version_edits(editor, &names, spec)?;
        crate::edit::apply_version_edits(editor, edits)?;
        return sync_versions(editor, sync_keep);
    }
    let mut queues = HashMap::<_, VecDeque<_>>::new();
    let mut fixed = HashSet::new();
    for entry in editor.entries() {
        let queue = queues.entry(entry.metadata().name()).or_default();
        if !queue.is_empty() {
            fixed.insert(entry.name().to_owned());
        }
        queue.push_back(entry.id());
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
    let prefer_in_place = !protection.upgrade
        && refresh.is_some()
        && !split
        && files.len() == incoming.len()
        && editor.is_rar50_plus()
        && slots
            .iter()
            .all(|&(i, id)| !files[i].is_dir && editor.member_is_replaceable(id).unwrap_or(false));
    let mut outcome = EditOutcome::default();
    let mut plan = EditPlan::new();
    let mut in_place = HashMap::new();
    let mut replaced = HashMap::new();
    let mut deleted = HashSet::new();
    for (i, id) in slots {
        if prefer_in_place
            || (!protection.upgrade && editor.is_rar50_plus() && fixed.contains(&incoming[i]))
        {
            let item = files
                .get(i)
                .filter(|f| !f.is_dir)
                .ok_or("cannot move a duplicate or referenced member out of its slot")?;
            if !editor.member_is_replaceable(id)? {
                return Err("cannot replace this member in its original slot".into());
            }
            plan = replace_file(plan, id, item, policy.ts.precision_seconds)?;
            in_place.insert(id, i);
        } else {
            replaced.insert(id, i);
            deleted.insert(id);
        }
    }
    if let Some(keep) = sync_keep {
        deleted.extend(
            editor
                .entries()
                .filter(|e| !keep.contains(e.name()))
                .map(|e| e.id()),
        );
    }
    if !in_place.is_empty() {
        for (slot, entry) in editor
            .entries()
            .filter(|e| !deleted.contains(&e.id()))
            .enumerate()
        {
            if let Some(&i) = in_place.get(&entry.id()) {
                outcome.written.insert(i, slot);
            }
        }
    }
    outcome.order = LegacyOrder::capture(editor, &replaced, &deleted, incoming.len());
    for id in deleted {
        plan = plan.delete(id);
    }
    if !plan.is_empty() {
        let levels = in_place
            .into_iter()
            .map(|(id, i)| {
                rar_rs::CompressionLevel::try_from(files[i].level).map(|level| (id, level))
            })
            .collect::<rar_rs::RarResult<Vec<_>>>()?;
        let opts = format.replacement_options(protection.payloads, levels);
        let report = editor.apply_with(plan, opts)?;
        outcome.erased = report.deleted() != 0 && editor.entries().len() == 0;
    }
    Ok(outcome)
}
