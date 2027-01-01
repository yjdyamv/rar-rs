//! Recovery is a read-only preflight followed by an idempotent action list.
//! No earlier row may be consumed before a later conflict is discovered.

use super::journal::{decision, namespace, plain_journal_name, unescape_journal_name};
use super::primitives::sync_parent_dir;
use super::set::{finish_committed, if_present, require_vacant};
use crate::error::RarResult;
use crate::fs::evidence::journal_stamp;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::{fs, io};

fn conflict() -> io::Error {
    io::Error::other("commit journal or file identity conflict; preserve files for manual recovery")
}

fn child(parent: &Path, name: &str) -> io::Result<PathBuf> {
    let leaf = unescape_journal_name(name)
        .filter(|name| plain_journal_name(name))
        .ok_or_else(conflict)?;
    Ok(parent.join(leaf))
}

fn file_stamp(path: &Path) -> io::Result<Option<String>> {
    if if_present(path.symlink_metadata())?.is_none() {
        return Ok(None);
    }
    journal_stamp(path, false).map(Some)
}

struct Slot<'a> {
    path: PathBuf,
    id: &'a str,
    keep: bool,
}

impl Slot<'_> {
    fn present(&self) -> io::Result<bool> {
        match file_stamp(&self.path)? {
            None => Ok(false),
            Some(found) if found == self.id => Ok(true),
            _ => Err(conflict()),
        }
    }
}

#[derive(Default)]
struct Pair<'a> {
    original: Option<Slot<'a>>,
    staged: Option<Slot<'a>>,
}

#[derive(Default)]
struct Plan<'a> {
    rows: BTreeMap<PathBuf, Pair<'a>>,
    directory: Option<Slot<'a>>,
}

impl<'a> Plan<'a> {
    fn parse(parent: &Path, base: &str, text: &'a str) -> io::Result<(Self, String)> {
        let (body, _) = text
            .strip_suffix('\n')
            .and_then(|s| s.rsplit_once('\n'))
            .ok_or_else(conflict)?;
        let body = &text[..=body.len()];
        let marker = decision(body);
        let mut lines = body.lines();
        let prefix = namespace(parent, base)?;
        let nonce = lines
            .next()
            .and_then(|line| line.strip_prefix(&prefix))
            .ok_or_else(conflict)?;
        if nonce.len() != 32
            || !nonce.bytes().all(|b| b.is_ascii_hexdigit())
            || text[body.len()..] != marker
            || !cfg!(any(unix, windows))
        {
            return Err(conflict());
        }
        let mut plan = Self::default();
        let mut slots = HashSet::new();
        for line in lines {
            let fields: Vec<_> = line.split('\t').collect();
            if let ["dir", name, id] = fields.as_slice() {
                let path = child(parent, name)?;
                if plan.directory.is_some() || !slots.insert(path.clone()) {
                    return Err(conflict());
                }
                plan.directory = Some(Slot {
                    path,
                    id,
                    keep: false,
                });
                continue;
            }
            let [kind, from, to, id] = fields.as_slice() else {
                return Err(conflict());
            };
            let pair = plan.rows.entry(child(parent, to)?).or_default();
            let (slot, dir) = match *kind {
                "backup" | "park" => (&mut pair.original, parent),
                "install" => (&mut pair.staged, parent),
                "nested" => (
                    &mut pair.staged,
                    plan.directory.as_ref().ok_or_else(conflict)?.path.as_path(),
                ),
                _ => return Err(conflict()),
            };
            let path = child(dir, from)?;
            if slot.is_some()
                || !slots.insert(path.clone())
                || id.len() != 64
                || !id.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(conflict());
            }
            *slot = Some(Slot {
                path,
                id,
                keep: *kind == "park",
            });
        }
        if plan.rows.keys().any(|p| slots.contains(p)) {
            return Err(conflict());
        }
        Ok((plan, marker))
    }

    fn preflight(&self, committed: bool) -> io::Result<Actions> {
        let mut actions = Actions::default();
        if let Some(dir) = &self.directory
            && if_present(dir.path.symlink_metadata())?.is_some()
        {
            super::workspace::check_directory(&dir.path, dir.id)?;
            let known: HashSet<_> = self
                .rows
                .values()
                .filter_map(|p| p.staged.as_ref().map(|s| &s.path))
                .collect();
            for entry in fs::read_dir(&dir.path)? {
                let entry = entry?;
                if !known.contains(&entry.path()) && !super::workspace::is_registration(&entry) {
                    return Err(conflict());
                }
            }
            actions.directory = Some((dir.path.clone(), dir.id.to_owned()));
        }
        for (dest, pair) in &self.rows {
            let found = file_stamp(dest)?;
            let mut expected = None;
            if let Some(old) = &pair.original {
                if old.present()? {
                    if !committed {
                        actions.restore.push((old.path.clone(), dest.clone()));
                    } else if !old.keep {
                        actions.backups.push((old.path.clone(), dest.clone()));
                    }
                } else if !committed {
                    // Not yet parked, or restored by an earlier recovery.
                    expected = Some(old.id);
                } else if old.keep {
                    return Err(conflict());
                }
            }
            if let Some(new) = &pair.staged {
                let pending = new.present()?;
                if committed {
                    if pending {
                        return Err(conflict());
                    }
                    expected = Some(new.id);
                } else if pending {
                    actions.remove.push(new.path.clone());
                } else if expected.is_none() && found.is_some() {
                    expected = Some(new.id);
                    if pair.original.is_none() {
                        actions.remove.push(dest.clone());
                    }
                }
            }
            if found.as_deref() != expected {
                return Err(conflict());
            }
        }
        Ok(actions)
    }
}

#[derive(Default)]
struct Actions {
    remove: Vec<PathBuf>,
    restore: Vec<(PathBuf, PathBuf)>,
    backups: Vec<(PathBuf, PathBuf)>,
    directory: Option<(PathBuf, String)>,
}

impl Actions {
    fn clean_directory(&self) -> RarResult<()> {
        if let Some((dir, id)) = &self.directory {
            super::workspace::remove_empty(dir, id)?;
        }
        Ok(())
    }
}

/// A complete temporary journal predates the first rename. It cannot
/// authorize changes to destinations, even if a destination has since moved.
pub(super) fn discard_unpublished(parent: &Path, base: &str, path: &Path) -> RarResult<()> {
    let text = fs::read_to_string(path)?;
    let (plan, _) = Plan::parse(parent, base, &text)?;
    let actions = plan.preflight(false)?;
    if !actions.restore.is_empty() || actions.remove.iter().any(|p| plan.rows.contains_key(p)) {
        return Err(conflict().into());
    }
    for staged in &actions.remove {
        fs::remove_file(staged)?;
    }
    actions.clean_directory()?;
    fs::remove_file(path)?;
    sync_parent_dir(parent)
}

pub(super) fn recover(parent: &Path, base: &str, journal: &Path, marker: &Path) -> RarResult<()> {
    let text = fs::read_to_string(journal)?;
    let (plan, token) = Plan::parse(parent, base, &text)?;
    let committed = match if_present(marker.symlink_metadata())? {
        None => false,
        Some(meta)
            if meta.is_file()
                && meta.len() == token.len() as u64
                && fs::read(marker)? == token.as_bytes() =>
        {
            true
        }
        _ => return Err(conflict().into()),
    };
    let actions = plan.preflight(committed)?;
    // Persist the decision before consuming either side of the swap.
    sync_parent_dir(parent)?;
    for path in &actions.remove {
        fs::remove_file(path)?;
    }
    for (original, dest) in &actions.restore {
        // Rename over a verified installation atomically; never unlink it
        // first. If we expected a hole, check it again before the rename.
        if let Some(id) = file_stamp(dest)? {
            if !plan.rows[dest]
                .staged
                .as_ref()
                .is_some_and(|slot| slot.id == id)
            {
                return Err(conflict().into());
            }
        } else {
            require_vacant(dest)?;
        }
        fs::rename(original, dest)?;
        #[cfg(test)]
        super::crash_tests::crash_at("restored");
    }
    actions.clean_directory()?;
    if committed {
        finish_committed(parent, journal, marker, &actions.backups)
    } else {
        sync_parent_dir(parent)?;
        fs::remove_file(journal)?;
        sync_parent_dir(parent)
    }
}
