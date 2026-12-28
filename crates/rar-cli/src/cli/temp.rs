//! Secure temporary-file helpers for CLI staging paths.
//!
//! Staging files used to be created at predictable names with `File::create` /
//! `fs::write`, which follows a pre-created symlink and lets a local attacker
//! overwrite arbitrary files or swap an archive out from under the rename.
//! Everything here is created exclusively (`create_new`, plus `O_NOFOLLOW` and
//! mode `0600` on Unix) with an unpredictable random suffix and retried on
//! collision; callers rename the finished file over the destination.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// How many random names to try before giving up on a collision.
const ATTEMPTS: u32 = 32;

/// Random hex suffix from the OS CSPRNG.
fn random_suffix() -> String {
    let mut bytes = [0u8; 8];
    rand::fill(&mut bytes);
    let mut suffix = String::with_capacity(16);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(suffix, "{byte:02x}");
    }
    suffix
}

/// Open a brand-new file exclusively, mode `0600` and `O_NOFOLLOW` on Unix.
fn open_new(path: &Path) -> io::Result<std::fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path)
}

/// Create a new exclusive file inside `dir` with a random name.
pub fn create_in(
    dir: &Path,
    prefix: &str,
    extension: &str,
) -> io::Result<(PathBuf, std::fs::File)> {
    for _ in 0..ATTEMPTS {
        let path = dir.join(format!("{prefix}-{}.{extension}", random_suffix()));
        match open_new(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create a unique temporary file",
    ))
}

/// Create a staging sibling for `target` (same directory so rename is atomic).
pub fn new_sibling(target: &Path, tag: &str) -> io::Result<(PathBuf, std::fs::File)> {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".to_string());
    for _ in 0..ATTEMPTS {
        let candidate = parent.join(format!(".{name}.{tag}.{}.tmp", random_suffix()));
        match open_new(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create a unique staging file",
    ))
}

/// Write `bytes` to a new exclusive sibling of `target` and fsync it.
pub fn write_sibling(target: &Path, tag: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    let (path, mut file) = new_sibling(target, tag)?;
    let result = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_file(&path);
        return Err(error);
    }
    Ok(path)
}

/// Atomically replace `target` with `bytes` through a secure staging sibling.
pub fn replace_sibling(target: &Path, tag: &str, bytes: &[u8]) -> io::Result<()> {
    let staged = write_sibling(target, tag, bytes)?;
    if let Err(error) = std::fs::rename(&staged, target) {
        let _ = std::fs::remove_file(&staged);
        return Err(error);
    }
    Ok(())
}

/// Copy `source` over `target` through a secure staging sibling, preserving
/// the source's permissions on the staged file.
pub fn replace_with_copy(source: &Path, target: &Path, tag: &str) -> io::Result<()> {
    let metadata = std::fs::metadata(source)?;
    let (staged, mut output) = new_sibling(target, tag)?;
    let copied = (|| -> io::Result<()> {
        let mut input = std::fs::File::open(source)?;
        io::copy(&mut input, &mut output)?;
        output.sync_all()?;
        drop(output);
        std::fs::set_permissions(&staged, metadata.permissions())
    })();
    if let Err(error) = copied {
        let _ = std::fs::remove_file(&staged);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&staged, target) {
        let _ = std::fs::remove_file(&staged);
        return Err(error);
    }
    Ok(())
}
