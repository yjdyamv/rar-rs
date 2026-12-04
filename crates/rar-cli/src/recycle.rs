//! `-dr`: delete archived sources through the Recycle Bin instead of
//! unlinking them. WinRAR exposes this in its Windows build only; elsewhere
//! the switch is rejected before anything is archived.

use std::path::PathBuf;

/// Remove `paths`. With `recycle` the Windows shell moves them to the
/// Recycle Bin (one `SHFileOperation` call for the whole batch, so a single
/// confirmation-free prompt covers every source); without it they are
/// unlinked. A path that vanished meanwhile is not an error. Returns the
/// failures as `(path, error)`.
pub fn delete_files(paths: &[PathBuf], recycle: bool) -> Vec<(PathBuf, std::io::Error)> {
    if recycle {
        return recycle_files(paths);
    }
    let mut failures = Vec::new();
    for path in paths {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => failures.push((path.clone(), error)),
        }
    }
    failures
}

#[cfg(windows)]
fn recycle_files(paths: &[PathBuf]) -> Vec<(PathBuf, std::io::Error)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW,
        SHFileOperationW,
    };

    let mut existing = Vec::new();
    for path in paths {
        if path.exists() {
            existing.push(path.clone());
        }
    }
    if existing.is_empty() {
        return Vec::new();
    }

    // `pFrom` is a double-NUL-terminated list of absolute paths.
    let mut from: Vec<u16> = Vec::new();
    for path in &existing {
        let absolute = if path.is_absolute() {
            path.clone()
        } else {
            std::env::current_dir().map_or_else(|_| path.clone(), |dir| dir.join(path))
        };
        from.extend(absolute.as_os_str().encode_wide());
        from.push(0);
    }
    from.push(0);

    // SAFETY: `from` outlives the call; every other field stays zeroed.
    let mut operation: SHFILEOPSTRUCTW = unsafe { std::mem::zeroed() };
    operation.wFunc = FO_DELETE;
    operation.pFrom = from.as_ptr();
    operation.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI) as u16;
    let result = unsafe { SHFileOperationW(&raw mut operation) };
    if result == 0 {
        Vec::new()
    } else {
        let error = std::io::Error::from_raw_os_error(result);
        existing
            .into_iter()
            .map(|path| (path, clone_error(&error)))
            .collect()
    }
}

#[cfg(windows)]
fn clone_error(error: &std::io::Error) -> std::io::Error {
    std::io::Error::new(error.kind(), error.to_string())
}

#[cfg(not(windows))]
fn recycle_files(paths: &[PathBuf]) -> Vec<(PathBuf, std::io::Error)> {
    let error = std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "the Recycle Bin is only available on Windows",
    );
    paths
        .iter()
        .map(|path| (path.clone(), clone_error(&error)))
        .collect()
}

#[cfg(not(windows))]
fn clone_error(error: &std::io::Error) -> std::io::Error {
    std::io::Error::new(error.kind(), error.to_string())
}

/// The `-dr` guard shared by `create` and `update`: WinRAR's Recycle Bin is a
/// Windows shell feature, so other targets reject the switch before writing.
pub fn require_windows_recycle_bin(enabled: bool) -> Result<(), &'static str> {
    if enabled && !cfg!(windows) {
        return Err("-dr/--recycle-bin is only available on Windows");
    }
    Ok(())
}
