//! Bind input occurrences to the staged catalog. Names select a queue, not
//! a set: one input can consume at most one existing member.
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

use rar_rs::{ArchiveEditor, EditOptions, EditPlan, EntryId};

use crate::error::{CliError, CliResult};
use crate::name_policy::Collected;

pub(crate) fn replace_file(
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

    pub(crate) fn restore(self, path: &Path, password: Option<&str>) -> CliResult<()> {
        if !self.0.iter().copied().eq(0..self.0.len()) {
            rar_rs::internal::staging::restore_legacy_order(path, password, &self.0)?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct AddOutcome {
    pub erased: bool,
    pub written: HashSet<usize>,
    pub order: LegacyOrder,
}

/// Version edits already moved the current members into history. Only
/// prune unrelated names; never match the incoming files a second time.
pub(crate) fn sync_versions(
    editor: &mut ArchiveEditor,
    sync_keep: Option<&HashSet<String>>,
) -> CliResult<AddOutcome> {
    let Some(keep) = sync_keep else {
        return Ok(AddOutcome::default());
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
    let mut outcome = AddOutcome::default();
    if !plan.is_empty() {
        editor.apply(plan)?;
        outcome.erased = editor.entries().len() == 0;
    }
    Ok(outcome)
}

/// Keep duplicate and referenced targets in their slots. Ordinary additions
/// still use the streaming batch writer with the chosen compression policy.
pub(crate) fn apply_add(
    editor: &mut ArchiveEditor,
    files: &[Collected],
    incoming: &[String],
    sync_keep: Option<&HashSet<String>>,
    seconds: bool,
) -> CliResult<AddOutcome> {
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
    let mut outcome = AddOutcome::default();
    let mut plan = EditPlan::new();
    let mut replaced = HashMap::new();
    let mut deleted = HashSet::new();
    for (i, name) in incoming.iter().enumerate() {
        let Some(id) = queues.get_mut(name.as_str()).and_then(VecDeque::pop_front) else {
            continue;
        };
        if editor.is_rar50_plus() && fixed.contains(name) {
            let item = files
                .get(i)
                .filter(|f| !f.is_dir)
                .ok_or("cannot move a duplicate or referenced member out of its slot")?;
            if !editor.member_is_replaceable(id)? {
                return Err("cannot replace this member in its original slot".into());
            }
            plan = replace_file(plan, id, item, seconds)?;
            outcome.written.insert(i);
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
    outcome.order = LegacyOrder::capture(editor, &replaced, &deleted, incoming.len());
    for id in deleted {
        plan = plan.delete(id);
    }
    if !plan.is_empty() {
        let opts = EditOptions::new().allow_replacement_password_change(true);
        let report = editor.apply_with(plan, opts)?;
        outcome.erased = report.deleted() != 0 && editor.entries().len() == 0;
    }
    Ok(outcome)
}
