//! Non-blocking exclusion for cooperating writers in one journal namespace.
//! Not a lock on readers, unrelated bases sharing a destination, or staging
//! outside the critical section. The parent and reserved names must not be
//! replaced by outside actors during the operation.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use crate::error::RarResult;

use super::primitives::{COMMIT_JOURNAL_WRITING_TAIL, COMPONENT_MAX, shortened_to};

pub(super) fn lock_path(parent: &Path, base: &str) -> PathBuf {
    // Keep contending with older writers on their original lock. This can
    // serialize distinct long bases, but no longer shares their decisions.
    let base = shortened_to(base, COMPONENT_MAX - 1 - COMMIT_JOURNAL_WRITING_TAIL.len());
    parent.join(format!(".{base}.commit.lock"))
}

/// Hold the same lock as commit and recovery over a larger operation. Not
/// reentrant: publish with `commit_files_locked` inside the closure.
pub(crate) fn with_commit_lock<T>(
    parent: &Path,
    base: &str,
    f: impl FnOnce() -> RarResult<T>,
) -> RarResult<T> {
    let _guard = acquire(lock_path(parent, base))?;
    f()
}

/// Owns the namespace until dropped, including across a thread handoff.
#[must_use]
pub(crate) struct ArchiveLock {
    #[cfg(not(windows))]
    path: PathBuf,
    #[cfg(windows)]
    _file: File,
    #[cfg(unix)]
    file: File,
}

#[cfg(not(windows))]
impl Drop for ArchiveLock {
    fn drop(&mut self) {
        // Unlink *before* releasing the kernel lock. Never unlink a successor.
        #[cfg(unix)]
        if !still_named(&self.file, &self.path).unwrap_or(false) {
            return;
        }
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
fn still_named(file: &File, path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let held = file.metadata()?;
    let named = path.symlink_metadata()?;
    Ok(held.dev() == named.dev() && held.ino() == named.ino())
}

#[cfg(unix)]
pub(super) fn acquire(path: PathBuf) -> io::Result<ArchiveLock> {
    use std::io::{Read, Write};
    use std::os::unix::fs::OpenOptionsExt;

    // Publish only a fully initialized, already locked inode. A process
    // killed before publication can leave a private sibling; never sweep
    // these by name or let repeated crashes use up a fixed set of slots.
    const SIGNATURE: &[u8] = b"rar-rs commit lock v1\n";
    let seed = path.with_file_name(format!("rar-rs.commit.lock.{:016x}", rand::random::<u64>()));
    let (temp, file) = super::primitives::create_temp(&seed)?;
    let mut pending = ArchiveLock { path: temp, file };
    #[cfg(test)]
    super::crash_tests::crash_at("lock_created");
    pending.file.try_lock()?;
    pending.file.write_all(SIGNATURE)?;
    #[cfg(test)]
    super::crash_tests::crash_at("lock_initialized");
    // link never replaces a competing entry. Fail closed on filesystems
    // without hard links rather than fall back to an overwriting rename.
    let occupied = match fs::hard_link(&pending.path, &path) {
        Ok(()) => {
            #[cfg(test)]
            super::crash_tests::crash_at("lock_published");
            let temp = std::mem::replace(&mut pending.path, path);
            fs::remove_file(temp)?;
            return Ok(pending);
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => e,
        Err(e) => return Err(e),
    };
    drop(pending);
    // A killed process releases flock. Only reclaim our exact signature,
    // never an unrelated file, FIFO, symlink or incomplete legacy lock.
    if !path.symlink_metadata()?.is_file() {
        return Err(occupied);
    }
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)?;
    let mut bytes = [0; SIGNATURE.len()];
    if file.metadata()?.len() != SIGNATURE.len() as u64 {
        return Err(occupied);
    }
    file.read_exact(&mut bytes)?;
    if bytes != SIGNATURE {
        return Err(occupied);
    }
    file.try_lock()?;
    // An opener may have raced the previous owner's unlink and acquired
    // the old inode after another writer had already created a new one.
    if !still_named(&file, &path)? {
        return Err(io::ErrorKind::WouldBlock.into());
    }
    Ok(ArchiveLock { path, file })
}

#[cfg(windows)]
pub(super) fn acquire(path: PathBuf) -> io::Result<ArchiveLock> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;

    // CREATE_NEW protects unrelated entries. The kernel owns cleanup even
    // on process termination; no close-then-delete race with another opener.
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(path)?;
    Ok(ArchiveLock { _file: file })
}

#[cfg(not(any(unix, windows)))]
pub(super) fn acquire(path: PathBuf) -> io::Result<ArchiveLock> {
    // WASI Preview 1 has no kernel lock. Fail closed after an abnormal exit:
    // the operator must verify that no writer is live before removing it.
    File::create_new(&path)?;
    Ok(ArchiveLock { path })
}
