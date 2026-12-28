//! SFX conversion and the `default.sfx` module lookup.

use std::io::Read as _;

use crate::args::{ArchiveArgs, SfxArgs};
use crate::error::{self, CliResult};
use crate::output;
use rar_cli::info;
/// Convert an archive to or from SFX (like `rar s` / `rar s-`).
pub(crate) fn cmd_sfx_strip(args: &ArchiveArgs) -> CliResult<()> {
    let archive_path = &args.archive;
    let input = std::fs::read(archive_path).map_err(|e| format!("read: {e}"))?;
    // `sfx_offset_of` only returns an offset that begins a parseable main
    // header, so a signature that is merely *present* (a random executable, or
    // our own stub's embedded constants) yields `None` here instead of a bogus
    // slice — WinRAR reports "Bad archive" and writes nothing. That rule lives
    // in `detect`; the CLI must not re-implement it.
    let sfx_offset = rar_rs::sfx_offset_of(&input)
        .ok_or_else(|| format!("{archive_path} is not an SFX archive"))?;
    let payload = &input[sfx_offset..];
    let base = [".exe", ".EXE", ".sfx", ".SFX"]
        .into_iter()
        .find_map(|suffix| archive_path.strip_suffix(suffix))
        .map(|b| b.to_string())
        .unwrap_or_else(|| format!("{archive_path}.plain"));
    let out_path = format!("{base}.rar");
    rar_cli::cli::temp::replace_sibling(std::path::Path::new(&out_path), "sfx", payload)
        .map_err(|e| format!("write: {e}"))?;
    info!("Removed SFX module: {out_path}");
    Ok(())
}

/// Convert an archive to SFX (like `rar s`).
pub(crate) fn cmd_sfx(args: &SfxArgs, assume_yes: bool) -> CliResult<()> {
    let archive_path = &args.archive;
    let input = std::fs::read(archive_path).map_err(|e| format!("read: {e}"))?;
    if input.starts_with(rar_rs::detect::RAR13_SIGNATURE) {
        return Err(
            "SFX is not supported for RAR 1.3/1.4 archives (official tools only accept the DOS-era stub)"
                .into(),
        );
    }
    // `s` converts one standalone archive. A volume set needs `a -sfx`, which
    // puts the module on the first volume and keeps the `.partN.rar` chain;
    // wrapping only volume 1 here would leave a half-converted set on disk.
    if rar_rs::discover_volumes(std::path::Path::new(archive_path)).len() > 1 {
        return Err(format!(
            "{archive_path} is part of a volume set; create a self-extracting set with `a -sfx` instead of `s`"
        )
        .into());
    }

    // Creation: prepend the SFX module.
    let module_bytes = match &args.module {
        Some(m) => read_sfx_module(m, false)?,
        None => read_default_sfx_module()?,
    };
    let base = std::path::Path::new(archive_path)
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".to_string());
    let out_path = format!("{base}.{}", sfx_extension());
    // Never clobber an existing executable -- and `<base>.exe` is very likely
    // someone's program -- without `-y`. WinRAR asks its console overwrite
    // question here and aborts with "Program aborted" (255) when the answer
    // cannot be read, so a non-interactive `rar s` fails the same way instead
    // of silently replacing a program.
    if !assume_yes && std::path::Path::new(&out_path).exists() {
        match confirm_sfx_overwrite(&out_path)? {
            Some(true) => {}
            Some(false) => {
                info!("Done");
                return Ok(());
            }
            None => {
                info!("Program aborted");
                return Err(error::CliError::silent(error::EXIT_USER_BREAK));
            }
        }
    }
    // Official `rar s` re-serializes the embedded archive (shortest member size
    // fields, rebuilt quick-open catalog, no inline recovery record, recomputed
    // locator), so mirror it rather than prepending the module verbatim.
    let payload = rar_rs::wire::reserialize_for_sfx(&input);
    let mut out = Vec::with_capacity(module_bytes.len() + payload.len());
    out.extend_from_slice(&module_bytes);
    out.extend_from_slice(&payload);
    rar_cli::cli::temp::replace_sibling(std::path::Path::new(&out_path), "sfx", &out)
        .map_err(|e| format!("write: {e}"))?;
    make_executable(std::path::Path::new(&out_path));
    info!("Created {out_path}");
    Ok(())
}

/// Prepend the SFX module to an existing archive *in place* (create-time
/// `-sfx[name]`). Idempotent for archives that already carry a module.
pub(crate) fn prepend_module_in_place(
    archive: &std::path::Path,
    module: Option<&str>,
) -> CliResult<()> {
    let input = std::fs::read(archive).map_err(|e| format!("read: {e}"))?;
    let module_bytes = match module {
        Some(m) if !m.is_empty() => read_sfx_module(m, false)?,
        _ => read_default_sfx_module()?,
    };
    let payload = &input[rar_rs::sfx_offset_of(&input).unwrap_or(0)..];
    let mut out = Vec::with_capacity(module_bytes.len() + payload.len());
    out.extend_from_slice(&module_bytes);
    out.extend_from_slice(payload);
    rar_cli::cli::temp::replace_sibling(archive, "sfxtmp", &out)
        .map_err(|e| format!("write: {e}"))?;
    make_executable(archive);
    Ok(())
}

/// On Unix a self-extracting archive has to be executable to run, so mark it
/// like official `rar s` does: grant an execute bit wherever the matching read
/// bit is set. A no-op on Windows, where the `.exe` extension suffices.
#[cfg(unix)]
pub(crate) fn make_executable(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(metadata) = std::fs::metadata(path) {
        let mut permissions = metadata.permissions();
        let mode = permissions.mode();
        permissions.set_mode(mode | ((mode & 0o444) >> 2));
        let _ = std::fs::set_permissions(path, permissions);
    }
}

#[cfg(not(unix))]
pub(crate) fn make_executable(_path: &std::path::Path) {}

/// The extension WinRAR gives an SFX archive on this platform: `.exe` on
/// Windows, `.sfx` elsewhere (official `rar s` on Linux writes `name.sfx`).
pub(crate) fn sfx_extension() -> &'static str {
    if cfg!(windows) { "exe" } else { "sfx" }
}

/// WinRAR's `s` overwrite question: `Overwrite <name> ?` followed by its
/// `[Y]es, [N]o, [A]ll, n[E]ver, [R]ename, [Q]uit` line, printed on stdout even
/// under `-idq`. `Some(true)` replaces the file, `Some(false)` leaves it alone
/// and the run still succeeds, and `None` means the answer could not be read --
/// the caller reports "Program aborted" and exits 255, exactly what the official
/// tool does without a console. An unrecognized answer asks again, like WinRAR;
/// `r`/rename is not implemented and asks again too.
fn confirm_sfx_overwrite(path: &str) -> CliResult<Option<bool>> {
    use std::io::Write;

    // Only ask when someone can answer: a headless run has no console, and the
    // read below would otherwise block it forever.
    if !output::interactive() {
        return Ok(None);
    }
    loop {
        print!("Overwrite {path} ?\n[Y]es, [N]o, [A]ll, n[E]ver, [R]ename, [Q]uit ");
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).unwrap_or(0) == 0 {
            return Ok(None);
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" | "a" | "all" => return Ok(Some(true)),
            "n" | "no" | "e" | "never" => return Ok(Some(false)),
            "q" | "quit" => return Ok(None),
            _ => continue,
        }
    }
}

/// Largest SFX module we accept; official stubs are under a megabyte and our
/// console stub is a few megabytes, so anything larger is a mistake or abuse.
const MAX_SFX_MODULE_BYTES: u64 = 64 * 1024 * 1024;

/// Read a module only if it is a regular, bounded file that other local users
/// cannot modify. Explicit `-sfx<module>` paths may be arbitrary data (tests
/// and custom stubs), while automatically discovered modules must also look
/// like a native executable image.
fn read_sfx_module(path: &str, require_executable_image: bool) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("read module: {e}"))?;
    let metadata = file.metadata().map_err(|e| format!("read module: {e}"))?;
    if !metadata.is_file() {
        return Err(format!("module {path} is not a regular file"));
    }
    if metadata.len() > MAX_SFX_MODULE_BYTES {
        return Err(format!("module {path} is too large"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o022 != 0 {
            return Err(format!("module {path} is writable by other users"));
        }
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    let mut reader = file.take(MAX_SFX_MODULE_BYTES + 1);
    reader
        .read_to_end(&mut bytes)
        .map_err(|e| format!("read module: {e}"))?;
    if bytes.len() as u64 > MAX_SFX_MODULE_BYTES {
        return Err(format!("module {path} is too large"));
    }
    if require_executable_image && !is_executable_image(&bytes) {
        return Err(format!("module {path} is not an executable image"));
    }
    Ok(bytes)
}

fn is_executable_image(bytes: &[u8]) -> bool {
    if bytes.starts_with(b"MZ") || bytes.starts_with(b"\x7fELF") {
        return true;
    }
    if let Some(head) = bytes.first_chunk::<4>() {
        return matches!(
            u32::from_ne_bytes(*head),
            0xFEED_FACE | 0xCEFA_EDFE | 0xFEED_FACF | 0xCFFA_EDFE
        );
    }
    false
}

/// Locate and read an SFX module. Our own console stub (`rar-sfx[.exe]` next
/// to the running `rar`, or `$RAR_SFX_STUB`) is preferred so SFX creation needs
/// no WinRAR install; the official modules are a fallback (Windows console
/// `WinCon.SFX` before the GUI `Default.SFX`; Linux `default.sfx`). Candidates
/// that fail validation are skipped rather than trusted.
fn read_default_sfx_module() -> Result<Vec<u8>, String> {
    for candidate in sfx_module_candidates() {
        if let Ok(bytes) = read_sfx_module(&candidate, true) {
            return Ok(bytes);
        }
    }
    Err("default.sfx not found (use -sfx<module>)".to_string())
}

fn sfx_module_candidates() -> Vec<String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(explicit) = std::env::var("RAR_SFX_STUB") {
        candidates.push(explicit);
    }
    if let Ok(current) = std::env::current_exe()
        && let Some(dir) = current.parent()
    {
        let name = if cfg!(windows) {
            "rar-sfx.exe"
        } else {
            "rar-sfx"
        };
        candidates.push(dir.join(name).to_string_lossy().into_owned());
    }
    if let Ok(home) = std::env::var("HOME") {
        candidates.push(format!("{home}/default.sfx"));
    }
    candidates.push("/usr/lib/default.sfx".to_string());
    candidates.push("/usr/local/lib/default.sfx".to_string());
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Registry::{
            HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RegCloseKey, RegOpenKeyW, RegQueryValueExW,
        };
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            let mut hkey = std::ptr::null_mut();
            let key: Vec<u16> = "Software\\WinRAR"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let status = unsafe { RegOpenKeyW(root, key.as_ptr(), &mut hkey) };
            if status == 0 {
                let mut buf = [0u16; 1024];
                let mut size = (buf.len() * 2) as u32;
                let value: Vec<u16> = "exe32".encode_utf16().chain(std::iter::once(0)).collect();
                let status = unsafe {
                    RegQueryValueExW(
                        hkey,
                        value.as_ptr(),
                        std::ptr::null(),
                        std::ptr::null_mut(),
                        buf.as_mut_ptr() as *mut u8,
                        &mut size,
                    )
                };
                if status == 0 {
                    let len = (size / 2) as usize;
                    let dir = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
                    candidates.push(format!("{dir}\\WinCon.SFX"));
                    candidates.push(format!("{dir}\\Default.SFX"));
                }
                unsafe { RegCloseKey(hkey) };
            }
        }
        for pf in [
            std::env::var("ProgramFiles").ok(),
            std::env::var("ProgramFiles(x86)").ok(),
        ]
        .into_iter()
        .flatten()
        {
            candidates.push(format!("{pf}\\WinRAR\\WinCon.SFX"));
            candidates.push(format!("{pf}\\WinRAR\\Default.SFX"));
        }
    }
    candidates
}

#[cfg(test)]
mod tests {
    use super::{is_executable_image, read_sfx_module};

    #[test]
    fn executable_image_check_accepts_native_magics_only() {
        assert!(is_executable_image(b"MZ\x90\x00"));
        assert!(is_executable_image(b"\x7fELF\x02\x01"));
        assert!(is_executable_image(&[0xce, 0xfa, 0xed, 0xfe, 0]));
        assert!(!is_executable_image(b"DUMMY-SFX-STUB-BYTES"));
        assert!(!is_executable_image(b""));
    }

    #[test]
    fn explicit_modules_may_be_arbitrary_small_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("module.sfx");
        std::fs::write(&path, b"DUMMY-SFX-STUB-BYTES").unwrap();
        let bytes = read_sfx_module(path.to_str().unwrap(), false).unwrap();
        assert_eq!(bytes, b"DUMMY-SFX-STUB-BYTES");
    }

    #[test]
    fn discovered_modules_require_an_executable_image() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("default.sfx");
        std::fs::write(&path, b"DUMMY-SFX-STUB-BYTES").unwrap();
        assert!(read_sfx_module(path.to_str().unwrap(), true).is_err());
        std::fs::write(&path, b"MZSTUB").unwrap();
        assert!(read_sfx_module(path.to_str().unwrap(), true).is_ok());
    }

    #[test]
    fn modules_must_be_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_sfx_module(dir.path().to_str().unwrap(), false).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn modules_writable_by_other_users_are_rejected() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("module.sfx");
        std::fs::write(&path, b"MZSTUB").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        let error = read_sfx_module(path.to_str().unwrap(), false).expect_err("world-writable");
        assert!(error.contains("writable by other users"), "{error}");
    }
}
