//! The journaled multi-file transaction: [`StagedSet`], the commit phases
//! (park, install, mark committed) and the recovery that rolls an interrupted
//! commit back or forward.

use std::fs;
use std::io;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::RarResult;

use super::ArchiveLock;
use super::journal::{
    DONE, backup_sibling_path, commit_done_path, journal_path, journal_writing_path,
    legacy_journal_path, write_commit_journal,
};
use super::lock::{acquire, lock_path, with_commit_lock};
use super::primitives::{replace_file, sync_file, sync_parent_dir};

/// A set of staged files installed as one journaled commit.
///
/// Opening the set recovers an interrupted commit of the same parent/base so
/// no caller can forget it; [`Self::track`] adopts files a lower-level
/// builder staged; [`Self::park`] records an existing file that moves to a
/// caller-chosen name as part of the same commit; [`Self::commit`] runs the
/// whole set through [`commit_files_impl`]. A dropped, uncommitted set removes its
/// staged files.
pub(crate) struct StagedSet {
    parent: PathBuf,
    base: String,
    install: Vec<(PathBuf, PathBuf)>,
    /// `(parked, final)` pairs: existing files renamed aside by the commit.
    parks: Vec<(PathBuf, PathBuf)>,
    committed: bool,
}

impl StagedSet {
    /// Open a set for `parent`/`base`, recovering an interrupted commit of
    /// the same base first (idempotent).
    pub(crate) fn new(parent: &Path, base: &str) -> RarResult<Self> {
        let parent = if parent.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            parent.to_path_buf()
        };
        recover_interrupted_commit(&parent, base)?;
        Ok(Self {
            parent,
            base: base.to_string(),
            install: Vec::new(),
            parks: Vec::new(),
            committed: false,
        })
    }

    /// Adopt a file that is already staged on disk (created by a lower-level
    /// builder) as one entry of the set. The path's lifetime is transferred:
    /// an uncommitted set removes it on drop.
    pub(crate) fn track(&mut self, staged: PathBuf, final_path: &Path) {
        self.install.push((staged, final_path.to_path_buf()));
    }

    /// Park the existing file at `final_path` as `parked` when the set
    /// commits: on rollback the parked original returns to `final_path`; on
    /// success it stays at `parked` (unlike a replaced original, which is
    /// deleted). The rename is journaled before it happens, so a process
    /// kill cannot strand the file at `parked`.
    ///
    /// The park also stands in for the replaced original's backup: a final
    /// that is both parked and installed is not hidden-backed-up a second
    /// time.
    pub(crate) fn park(&mut self, final_path: &Path, parked: PathBuf) {
        self.parks.push((parked, final_path.to_path_buf()));
    }

    /// Install every tracked file as one journaled commit. On failure the
    /// set is rolled back and its staged files are kept (still uncommitted)
    /// until drop.
    pub(crate) fn commit(mut self) -> RarResult<()> {
        if self.install.is_empty() && self.parks.is_empty() {
            return Ok(());
        }
        let result = with_commit_lock(&self.parent, &self.base, || {
            commit_files_impl(&self.parent, &self.base, &self.install, &[], &self.parks)
        });
        if result.is_ok() {
            self.committed = true;
        }
        result
    }
}

impl Drop for StagedSet {
    fn drop(&mut self) {
        if !self.committed {
            for (staged, _) in &self.install {
                let _ = fs::remove_file(staged);
            }
        }
    }
}

// A missing entry can mean an earlier recovery already handled it. Other
// errors must leave the journal in place for another attempt.
pub(super) fn if_present<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Hold the namespace across a catalog scan or final source check. A previous
/// writer may have died *after* this caller staged a replacement. Never let
/// even a single-file rename race the eventual rollback of that set.
pub(crate) fn acquire_archive_lock(parent: &Path, base: &str) -> RarResult<ArchiveLock> {
    let guard = acquire(lock_path(parent, base))?;
    require_no_legacy_journal(parent, base)?;
    require_vacant(&journal_path(parent, base))?;
    Ok(guard)
}

/// Recover and keep the lock through discovery. A second writer must not
/// be able to publish (or die mid-install) between those two steps.
pub(crate) fn recover_and_lock(parent: &Path, base: &str) -> RarResult<ArchiveLock> {
    let guard = acquire(lock_path(parent, base))?;
    recover_locked(parent, base)?;
    require_vacant(&journal_path(parent, base))?;
    Ok(guard)
}

pub(crate) fn with_archive_lock<T>(
    parent: &Path,
    base: &str,
    f: impl FnOnce() -> RarResult<T>,
) -> RarResult<T> {
    let _guard = acquire_archive_lock(parent, base)?;
    f()
}

pub(super) fn require_vacant(path: &Path) -> io::Result<()> {
    if if_present(path.symlink_metadata())?.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            path.display().to_string(),
        ));
    }
    Ok(())
}

// Never replay or supersede an ambiguous plan. In particular, don't sweep
// its old marker even when this base has no corresponding legacy journal.
fn require_no_legacy_journal(parent: &Path, base: &str) -> io::Result<()> {
    if let Some(path) = legacy_journal_path(parent, base) {
        require_vacant(&path)?;
    }
    Ok(())
}

fn file_present(path: &Path) -> io::Result<bool> {
    let Some(meta) = if_present(path.symlink_metadata())? else {
        return Ok(false);
    };
    if meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::IsADirectory,
            path.display().to_string(),
        ));
    }
    Ok(true)
}

// Only reclaim a recognizable v4 decision left after journal removal.
fn is_commit_marker(marker: &Path) -> io::Result<bool> {
    let Some(meta) = if_present(marker.symlink_metadata())? else {
        return Ok(false);
    };
    if !meta.is_file() || meta.len() != (DONE.len() + 65) as u64 {
        return Ok(false);
    }
    let bytes = fs::read(marker)?;
    Ok(bytes
        .strip_prefix(DONE.as_bytes())
        .and_then(|b| b.strip_suffix(b"\n"))
        .is_some_and(|digest| digest.len() == 64 && digest.iter().all(u8::is_ascii_hexdigit)))
}

fn clear_stale_marker(parent: &Path, marker: &Path) -> RarResult<()> {
    if is_commit_marker(marker)? {
        // Even on retry, make the journal's removal durable first: the
        // previous process could have died immediately after unlinking it.
        sync_parent_dir(parent)?;
        fs::remove_file(marker)?;
        sync_parent_dir(parent)?;
    }
    Ok(())
}

pub(super) fn finish_committed(
    parent: &Path,
    journal: &Path,
    marker: &Path,
    backups: &[(PathBuf, PathBuf)],
) -> RarResult<()> {
    for (backup, _) in backups {
        if_present(fs::remove_file(backup))?;
        #[cfg(test)]
        super::crash_tests::crash_at("backup_removed");
    }
    sync_parent_dir(parent)?;
    // Never leave a journal without its commit decision after dropping backups.
    fs::remove_file(journal)?;
    #[cfg(test)]
    super::crash_tests::crash_at("journal_removed");
    clear_stale_marker(parent, marker)
}

/// Roll back or finish an interrupted multi-file commit, if a journal is
/// present next to `base`.
///
/// Called before a write stages new output, so a process killed mid-commit
/// never leaves a mixed volume set behind. With the done marker present the
/// new set won, the parked originals are dropped and explicit parks stay at
/// their parked names; without it the commit had not finished, so newly
/// installed files are removed, parked originals (and explicit parks) are
/// restored, and leftover staged files are discarded. A recorded original
/// with no backup was never parked or has already been restored: never
/// delete that final. Legacy plans, malformed records and identity conflicts
/// stop the entire replay before any planned path is changed.
pub(crate) fn recover_interrupted_commit(parent: &Path, base: &str) -> RarResult<()> {
    // A clean directory needs no write access. This probe can only skip a
    // no-op; never act on a snapshot taken before acquiring the lock.
    for path in [
        journal_path(parent, base),
        journal_writing_path(parent, base),
        commit_done_path(parent, base),
        lock_path(parent, base),
    ]
    .into_iter()
    .chain(legacy_journal_path(parent, base))
    {
        if if_present(path.symlink_metadata())?.is_some() {
            return with_commit_lock(parent, base, || recover_locked(parent, base));
        }
    }
    Ok(())
}

fn recover_locked(parent: &Path, base: &str) -> RarResult<()> {
    require_no_legacy_journal(parent, base)?;
    let journal = journal_path(parent, base);
    let marker = commit_done_path(parent, base);
    if let Some(meta) = if_present(journal.symlink_metadata())? {
        if !meta.is_file() {
            return Err(io::Error::other("not a commit journal").into());
        }
        return super::replay::recover(parent, base, &journal, &marker);
    }
    // Never unlink an unknown sibling merely because it has a reserved name.
    let writing = journal_writing_path(parent, base);
    if if_present(writing.symlink_metadata())?.is_some_and(|m| m.is_file()) {
        super::replay::discard_unpublished(parent, base, &writing)?;
    }
    clear_stale_marker(parent, &marker)
}

/// Commit a multi-file write as one unit, journaled so a process kill between
/// the renames is recoverable (see [`recover_interrupted_commit`]).
///
/// `install` holds `(staged, final)` pairs; `retire` holds existing final
/// paths the new set does not overwrite (a previous, longer volume set, or
/// stale `.rev` files). Every pre-existing final is first parked on a hidden
/// sibling, then the staged files are moved onto their final names (the
/// retired files stay parked). A failure at any step rolls the whole set back:
/// installed files return to their staged names and every parked original
/// returns to its final name. If rollback itself fails, the error escapes
/// and the journal remains for a later recovery attempt. On success the
/// parked files (replaced originals and retired extras) are deleted.
///
/// Staged files that were not installed are left in place for the caller's
/// cleanup. A process kill is covered by the journal, not by this function.
/// Staged bytes are flushed before each install and the parent directory
/// entry is flushed after the swap (Unix), so a power loss cannot persist a
/// rename without its contents.
/// The caller holds the archive lock across validation and publication.
pub(crate) fn commit_files_locked(
    parent: &Path,
    base: &str,
    install: &[(PathBuf, PathBuf)],
    retire: &[PathBuf],
) -> RarResult<()> {
    commit_files_impl(parent, base, install, retire, &[])
}

/// [`commit_files_locked`] with explicit parks: `(parked, final)` pairs move an
/// existing final to a caller-chosen name as part of the same journaled
/// commit. A park is restored on rollback and kept on success (unlike the
/// hidden backups, which are deleted on success); a final that is both parked
/// and installed is not backed up a second time.
fn commit_files_impl(
    parent: &Path,
    base: &str,
    install: &[(PathBuf, PathBuf)],
    retire: &[PathBuf],
    parks: &[(PathBuf, PathBuf)],
) -> RarResult<()> {
    if install.is_empty() && retire.is_empty() && parks.is_empty() {
        return Ok(());
    }
    // A bare relative archive name has an empty (not absent) parent; treat
    // it as the current directory so the journal and the parent fsync land
    // in a real directory.
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    require_no_legacy_journal(parent, base)?;
    // Plan the backups up front so the journal can name them before any file
    // moves. A final with an explicit park already has a caller-owned
    // parking spot, so it is not backed up again.
    let mut backups: Vec<(PathBuf, PathBuf)> = Vec::new();
    for final_path in install
        .iter()
        .map(|(_, final_path)| final_path)
        .chain(retire.iter())
    {
        if parks.iter().any(|(_, final_)| final_ == final_path) {
            continue;
        }
        if file_present(final_path)? {
            backups.push((backup_sibling_path(final_path, ""), final_path.clone()));
        }
    }
    // The journal may only name vacant parking slots: recovery treats any
    // existing backup or park as an original moved by this transaction.
    for (_, final_path) in parks {
        file_present(final_path)?;
    }
    for (parked, _) in parks.iter().chain(&backups) {
        require_vacant(parked)?;
    }
    // Some callers commit directly. Never overwrite a still-needed log or
    // let a stale marker decide the outcome of a new transaction.
    let journal = journal_path(parent, base);
    let marker = commit_done_path(parent, base);
    require_vacant(&journal)?;
    clear_stale_marker(parent, &marker)?;
    require_vacant(&marker)?;
    #[cfg(unix)]
    for (staged, dest) in install {
        super::primitives::inherit_mode(staged, dest)?;
    }
    let plan = write_commit_journal(parent, base, &backups, install, parks)?;
    #[cfg(test)]
    super::crash_tests::crash_at("journaled");

    // Undo only renames that actually ran, in reverse order. In particular
    // a failed park must not be mistaken for a backup we own.
    let mut undo = Vec::new();
    let mut marker_created = false;
    let result = (|| -> RarResult<()> {
        for (parked, final_path) in parks.iter().chain(&backups) {
            // Truncation or case folding can make two parking slots alias.
            require_vacant(parked)?;
            fs::rename(final_path, parked)?;
            #[cfg(test)]
            super::crash_tests::crash_at("parked");
            undo.push((parked, final_path));
        }
        if !undo.is_empty() && !install.is_empty() {
            // Make the originals reachable under their backup names before
            // a replacement can become durable at the same final name.
            sync_parent_dir(parent)?;
        }
        for (staged, final_path) in install {
            sync_file(staged)?;
            require_vacant(final_path)?;
            replace_file(staged, final_path)?;
            #[cfg(test)]
            super::crash_tests::crash_at("installed");
            undo.push((final_path, staged));
        }
        sync_parent_dir(parent)?;
        #[cfg(test)]
        super::crash_tests::crash_at("before_marker");

        // The decision must be durable before any original is discarded.
        let mut file = fs::File::create_new(&marker)?;
        marker_created = true;
        file.write_all(plan.token.as_bytes())?;
        file.sync_all()?;
        sync_parent_dir(parent)
    })();
    if let Err(error) = result {
        if marker_created {
            // Never let a crash resurrect a commit decision over a partly
            // undone set. On sync failure leave both sets for recovery.
            if_present(fs::remove_file(&marker))?;
            sync_parent_dir(parent)?;
        }
        for (from, to) in undo.into_iter().rev() {
            require_vacant(to)?;
            fs::rename(from, to)?;
        }
        sync_parent_dir(parent)?;
        fs::remove_file(&journal)?;
        return Err(error);
    }

    // Already committed: a cleanup failure cannot undo the decision. Leave
    // the journal and marker for recovery rather than reporting a failed swap.
    #[cfg(test)]
    super::crash_tests::crash_at("committed");
    // Retire the workspace while its identity is still journaled. A crash
    // after journal removal must not strand a registered directory.
    if let Some((dir, id)) = plan.workspace
        && super::workspace::remove_empty(&dir, &id).is_err()
    {
        return Ok(());
    }
    let _ = finish_committed(parent, &journal, &marker, &backups);
    Ok(())
}
