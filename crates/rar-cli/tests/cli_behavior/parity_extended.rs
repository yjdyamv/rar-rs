//! Extended WinRAR CLI parity tests grouped by behavior.

use std::path::{Path, PathBuf};

mod archive_layout;
mod create;
mod damaged_archives;
mod extract;
mod filesystem;
mod listing;
mod metadata;
mod read_only;
mod recovery;
mod switches;
mod update;
mod volume_listing;
mod volumes;

/// SFX archives take the platform's executable extension (`.exe` on Windows,
/// `.sfx` elsewhere), matching official `rar s` / `a -sfx`.
fn sfx_ext() -> &'static str {
    if cfg!(windows) { "exe" } else { "sfx" }
}

// Listing assertions and SFX module checks depend on exact fixture permissions,
// not the umask inherited from the test runner.
#[cfg(unix)]
fn set_fixture_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn write_fixture_file(path: impl AsRef<Path>, data: &[u8]) {
    let path = path.as_ref();
    std::fs::write(path, data).unwrap();
    #[cfg(unix)]
    set_fixture_mode(path, 0o644);
}

// Cargo's executable can be group-writable. Only chmod a test-local copy.
fn copy_sfx_stub(dir: &Path) -> PathBuf {
    let path = dir.join("stub.sfx");
    std::fs::copy(crate::support::sfx_stub(), &path).unwrap();
    #[cfg(unix)]
    set_fixture_mode(&path, 0o755);
    path
}
