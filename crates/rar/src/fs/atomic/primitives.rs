//! Temp-sibling naming and single-file installation: unique temp names,
//! `create_new` staging, the platform `replace_file` variants and the fsync
//! ordering that makes an install durable.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use crate::error::{RarError, RarResult};

/// Longest file-name component the common filesystems accept.
///
/// This is a filesystem limit, not a Windows one: 255 bytes on
/// ext4/xfs/btrfs/APFS (`NAME_MAX`, byte-based, so ~85 CJK characters), 255
/// UTF-16 code units on NTFS. Only a *component* is budgeted here; the length
/// of a whole path is the platform's business (std adds the `\?\` verbatim
/// prefix on Windows, Linux has `PATH_MAX` = 4096).
pub(crate) const COMPONENT_MAX: usize = 255;

/// Extension every staged sibling carries. It sits last so a temporary name
/// never ends in a digit run, which keeps `recovery::volumes::rar4::name` from reading
/// a counter off a staging name (see `docs/PITFALLS.md`). Its two characters
/// also cap the collision counter at three digits.
pub(crate) const TEMP_EXT: &str = ".tmp";

/// Highest collision counter tried before giving up (`.999.tmp`).
const MAX_TEMP_COUNTER: usize = 999;

/// Widest tail a caller appends *after* a staging name, charged to the name
/// budget so the result still fits one component. A volume set is the worst
/// case: `{base}.part16384.rar`.
pub(crate) const VOLUME_TAIL: &str = ".part16384.rar";

/// Fixed name of the commit marker. Recomputable from the base after a crash,
/// so it carries no counter of its own.
pub(crate) const COMMIT_DONE_TAIL: &str = ".commit.done";

/// Fixed name of the in-flight commit journal, recomputable after a crash.
pub(crate) const COMMIT_JOURNAL_TAIL: &str = ".commit.j";

/// Name of the journal while it is being written: what a reader sweeps after
/// a crash between writing and renaming it.
pub(crate) const COMMIT_JOURNAL_WRITING_TAIL: &str = ".commit.j.tmp";

/// Hidden sibling used to park a destination file during a commit.
pub(crate) const BACKUP_TAIL: &str = ".bak";

/// Whether `path` (a bare file name or a full path) is one of the transient
/// names this module generates: a staging sibling or directory
/// (`.<name>.tmp`), a staged volume (`.<name>.tmp.part1.rar`, where only the
/// inner `.tmp` survives), a commit journal or marker (`.commit.`), or a
/// parked destination (`.bak`).
///
/// Every generated name is hidden, so the leading dot on the last component is
/// part of the test: a user's own `foo.tmp.rar` is not a staging file.
/// Identification is deliberately by *shape* rather than by one suffix — the
/// old `contains("rar5tmp")` filters could not match the current names at all,
/// so every "no staging leftover" assertion silently stopped asserting.
pub fn is_staging_name(path: &str) -> bool {
    let Some(leaf) = Path::new(path).file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if !leaf.starts_with('.') {
        return false;
    }
    let leaf_path = Path::new(leaf);
    leaf_path.extension() == Some("tmp".as_ref())
        || leaf_path.extension() == Some("bak".as_ref())
        || leaf.contains(".tmp.")
        || leaf.contains(".commit.")
}

/// Shorten `text` to `budget` bytes on a character boundary.
pub(crate) fn shortened_to(text: &str, budget: usize) -> &str {
    if text.len() <= budget {
        return text;
    }
    let mut end = budget;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Build the `attempt`-th temporary name for `base`: `.{base}.tmp`,
/// `.{base}.1.tmp`, `.{base}.2.tmp`, …
///
/// `tail` is whatever the caller appends after the name (a volume suffix, or
/// nothing), so it is charged against the component budget here instead of by
/// every caller. Only `base` is shortened: the leading dot, the counter, the
/// extension and the tail always survive, so the result is a legal name for
/// any base that was legal to begin with.
pub(crate) fn temp_name(base: &str, attempt: usize, tail: &str) -> String {
    let counter = if attempt == 0 {
        String::new()
    } else {
        format!(".{attempt}")
    };
    let fixed = 1 + counter.len() + TEMP_EXT.len() + tail.len();
    let budget = COMPONENT_MAX.saturating_sub(fixed);
    format!(".{}{counter}{TEMP_EXT}", shortened_to(base, budget))
}

/// Build a name that must stay *recomputable* from the base after a crash, so
/// it carries no counter: `.commit.j`, `.commit.done`, `.bak`.
pub(crate) fn fixed_name(base: &str, tail: &str) -> String {
    let fixed = 1 + tail.len();
    let budget = COMPONENT_MAX.saturating_sub(fixed);
    format!(".{}{tail}", shortened_to(base, budget))
}

/// The file name of `path` as text, or `entry` when it has none.
pub(crate) fn base_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "entry".to_string())
}

/// The temporary sibling `name` of `dest_path`, in the same directory.
pub(crate) fn temp_sibling_named(dest_path: &Path, name: &str) -> PathBuf {
    dest_path.with_file_name(name)
}

/// Whether a failed creation of `temp_name(base, attempt, _)` at `path` should
/// move on to the next counter. Only a name another writer already owns is
/// retried: a missing directory or a permission failure on a free name is
/// reported on the first try.
///
/// A *directory* holding the name counts as taken too. Windows answers
/// `ERROR_ACCESS_DENIED` for `create_new` on an existing directory rather than
/// `ERROR_ALREADY_EXISTS` (POSIX answers `EEXIST`), so branching on the kind
/// alone would turn a leftover `.name.N.tmp` directory — or any directory that
/// happens to carry the staging name — into a hard failure instead of the next
/// counter. `path.is_dir()` is false for the ordinary permission-denied case,
/// where the name is free and the caller should hear about it.
fn retryable(error: &io::Error, attempt: usize, path: &Path) -> bool {
    if attempt >= MAX_TEMP_COUNTER {
        return false;
    }
    match error.kind() {
        io::ErrorKind::AlreadyExists => true,
        io::ErrorKind::PermissionDenied => path.is_dir(),
        _ => false,
    }
}

/// Create the staged sibling of `dest` and return it with its open handle.
///
/// The returned path is what the caller stages into and later installs; the
/// final destination name is never derived from it.
pub(crate) fn create_temp(dest: &Path) -> io::Result<(PathBuf, File)> {
    create_sibling(dest, read_write_create)
}

/// Private rewindable scratch for a member of possibly encrypted input.
/// Remove the directory entry before any plaintext is written. Windows
/// opens without sharing and removes the file on close (also on exit).
pub(crate) fn scratch_file(dest: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
        options
            .share_mode(0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    }
    let (_path, file) = create_sibling(dest, |path| options.open(path))?;
    #[cfg(not(windows))]
    fs::remove_file(_path)?;
    Ok(file)
}

fn create_sibling(
    dest: &Path,
    open: impl Fn(&Path) -> io::Result<File>,
) -> io::Result<(PathBuf, File)> {
    let base = base_name(dest);
    let mut attempt = 0;
    loop {
        let path = temp_sibling_named(dest, &temp_name(&base, attempt, ""));
        match open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if retryable(&error, attempt, &path) => attempt += 1,
            Err(error) => return Err(error),
        }
    }
}

/// Create the first volume of a staged volume set and return the temporary
/// *base* name the pending commit has to remember, with its open handle.
///
/// `volume_path` maps that base to the actual first-volume path, because the
/// three writers disagree on the naming (`{base}.part1.rar`,
/// `{base}.rar`, `{base}.rNN`). [`VOLUME_TAIL`] is charged to the base budget
/// so the widest part suffix still fits one component.
pub(crate) fn create_staged_volume(
    base: &str,
    volume_path: impl Fn(&str) -> PathBuf,
) -> io::Result<(String, File)> {
    let mut attempt = 0;
    loop {
        let staged = temp_name(base, attempt, VOLUME_TAIL);
        let path = volume_path(&staged);
        match read_write_create(&path) {
            Ok(file) => return Ok((staged, file)),
            Err(error) if retryable(&error, attempt, &path) => attempt += 1,
            Err(error) => return Err(error),
        }
    }
}

/// Create a staging *directory* for the volume base `base`, in `dir`.
///
/// Returns the directory's full path; a directory another process (or a
/// crashed run) already owns is skipped, never reused.
pub(crate) fn create_dir_temp(dir: &Path, base: &str) -> io::Result<PathBuf> {
    let mut attempt = 0;
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder
    };
    #[cfg(not(unix))]
    let builder = fs::DirBuilder::new();
    loop {
        let path = dir.join(temp_name(base, attempt, VOLUME_TAIL));
        match builder.create(&path) {
            Ok(()) => return Ok(path),
            Err(error) if retryable(&error, attempt, &path) => attempt += 1,
            Err(error) => return Err(error),
        }
    }
}

/// Create a new file for both reading and writing. Archive staging paths must
/// never follow or truncate a pre-existing file: callers generate a fresh
/// sibling name and receive `AlreadyExists` if it collides.
pub(crate) fn read_write_create(path: &Path) -> io::Result<File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
}

/// Copy exactly `limit` bytes from `reader` to `writer`.
pub(crate) fn copy_prefix(
    reader: &mut impl Read,
    writer: &mut impl Write,
    mut remaining: u64,
) -> io::Result<u64> {
    let mut buf = [0u8; 256 * 1024];
    let mut total = 0u64;
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        let n = reader.read(&mut buf[..want])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "source shrank while staging the write",
            ));
        }
        writer.write_all(&buf[..n])?;
        total += n as u64;
        remaining -= n as u64;
    }
    Ok(total)
}

/// Atomically replace `dest` with `src` without deleting `dest` first.
#[cfg(unix)]
pub(crate) fn replace_file(src: &Path, dest: &Path) -> RarResult<()> {
    fs::rename(src, dest).map_err(RarError::Io)
}

#[cfg(windows)]
pub(crate) fn replace_file(src: &Path, dest: &Path) -> RarResult<()> {
    use std::os::windows::ffi::OsStrExt;

    if !dest.exists() {
        return fs::rename(src, dest).map_err(RarError::Io);
    }
    let dest: Vec<u16> = dest.as_os_str().encode_wide().chain(Some(0)).collect();
    let src: Vec<u16> = src.as_os_str().encode_wide().chain(Some(0)).collect();
    let replaced = unsafe {
        windows_sys::Win32::Storage::FileSystem::ReplaceFileW(
            dest.as_ptr(),
            src.as_ptr(),
            std::ptr::null(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if replaced == 0 {
        Err(RarError::Io(io::Error::last_os_error()))
    } else {
        Ok(())
    }
}

/// Replace `dest` with `src` on WASI (this crate's only non-unix,
/// non-windows target is `wasm32-wasip1-threads`).
///
/// WASI Preview 1 has no atomic "replace" primitive, yet every commit path
/// that reaches here replaces an *existing* archive (append/delete/comment
/// and recovery-record edits, overwrite-on-extract, repair in place).
///
/// Try a plain rename first: where the host rename already overwrites an
/// existing destination it stays atomic and no extra step runs — POSIX hosts
/// rename(2), and Node's WASI (uvwasi) maps `path_rename` to libuv's
/// `MoveFileExW(..., MOVEFILE_REPLACE_EXISTING)` on Windows. Only when the
/// rename still fails and both files are present do we fall back to
/// delete-then-rename (the pre-hardening behavior), which is required by
/// WASI implementations whose rename refuses to overwrite (e.g. shims that
/// surface `EXIST`). The staged temp sibling `src` always exists at commit
/// time, so the `src.exists()` guard keeps the original destination intact
/// on unrelated failures (the data-loss edge fixed by the atomic hardening).
#[cfg(not(any(unix, windows)))]
pub(crate) fn replace_file(src: &Path, dest: &Path) -> RarResult<()> {
    match fs::rename(src, dest) {
        Ok(()) => Ok(()),
        Err(_) if dest.exists() && src.exists() => {
            fs::remove_file(dest)?;
            fs::rename(src, dest).map_err(RarError::Io)
        }
        Err(first) => Err(RarError::Io(first)),
    }
}

/// Flush a file's contents to stable storage. Staged files are synced before
/// they are renamed into place: otherwise a power loss can persist the rename
/// while the bytes it names are still only in the page cache.
pub(crate) fn sync_file(path: &Path) -> RarResult<()> {
    // Windows FlushFileBuffers requires write access. On Unix the stage
    // may already have inherited read-only permissions from the archive.
    let handle = OpenOptions::new().write(true).open(path);
    #[cfg(unix)]
    let handle = match handle {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => File::open(path),
        other => other,
    };
    handle?.sync_all().map_err(RarError::Io)
}

/// The directory holding `path`, with the empty parent that
/// `Path::parent` reports for a bare relative name (`Path::new("bare.rar")
/// .parent()` is `Some("")`, not `None`) normalized to `.`.
///
/// Staging, journaling and the Unix parent-directory fsync all need a real
/// directory: `File::open("")` fails with ENOENT, which used to roll a
/// bare-name multi-volume create back after every volume was staged (the
/// archive vanished and the command errored). Windows/WASI no-op the
/// directory fsync, so only Unix hosts observed it.
pub(crate) fn parent_dir(path: &Path) -> PathBuf {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

/// Flush a directory's entries after renames so the new names survive a
/// power loss. Windows has no portable directory handle to fsync with (and
/// its replace APIs order metadata), so this is a no-op off Unix.
#[cfg(unix)]
pub(super) fn sync_parent_dir(parent: &Path) -> RarResult<()> {
    #[cfg(test)]
    if super::tests::FAIL_PARENT_SYNC.replace(false) {
        return Err(io::Error::other("injected parent sync failure").into());
    }
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    File::open(parent)?.sync_all().map_err(RarError::Io)
}

#[cfg(not(unix))]
pub(super) fn sync_parent_dir(_parent: &Path) -> RarResult<()> {
    Ok(())
}

/// Preserve ordinary Unix access bits, not set-id/sticky bits. A symlink
/// replaced by the transaction does not donate its referent's permissions.
#[cfg(unix)]
pub(crate) fn inherit_mode(src: &Path, dest: &Path) -> RarResult<()> {
    use std::os::unix::fs::PermissionsExt;
    match dest.symlink_metadata() {
        Ok(meta) if meta.is_file() => {
            let mode = meta.permissions().mode() & 0o777;
            fs::set_permissions(src, fs::Permissions::from_mode(mode))?;
        }
        Ok(_) => (),
        Err(err) if err.kind() == io::ErrorKind::NotFound => (),
        Err(err) => return Err(err.into()),
    }
    Ok(())
}

/// Install `src` over `dest` durably: flush the staged bytes first, replace
/// the destination, then flush the parent directory entry (Unix), so a power
/// loss cannot persist the rename ahead of the bytes it names or lose the new
/// name. Used by the single-volume commit and the archive lock path.
pub(crate) fn install_durable(src: &Path, dest: &Path) -> RarResult<()> {
    #[cfg(unix)]
    inherit_mode(src, dest)?;
    sync_file(src)?;
    replace_file(src, dest)?;
    sync_parent_dir(&parent_dir(dest))
}
