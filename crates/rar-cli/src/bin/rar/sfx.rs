//! SFX conversion and the `default.sfx` module lookup.

use std::fs::File;
use std::io::{Read, Seek as _, SeekFrom, Write};
use std::path::Path;

use crate::args::{ArchiveArgs, SfxArgs};
use crate::error::{self, CliResult};
use crate::output;
use rar_cli::info;

/// Which strong RAR signature prefix a malformed input carries.
#[derive(Clone, Copy)]
enum StraySignature {
    Rar4,
    Rar5,
}

/// Scan for a RAR4/RAR5 signature prefix that does not start a valid archive.
/// `sfx_offset_of_reader` returns `None` both for a non-RAR file and for a
/// file holding only a stray signature; this separates the two cases.
fn stray_rar_signature(path: &Path) -> Option<StraySignature> {
    use std::io::Read;
    let Ok(mut file) = File::open(path) else {
        return None;
    };
    const NEEDLE: &[u8] = b"Rar!\x1a\x07";
    let mut buffer = vec![0u8; 1 << 20];
    let mut tail: Vec<u8> = Vec::new();
    loop {
        let Ok(read) = file.read(&mut buffer) else {
            return None;
        };
        if read == 0 {
            return None;
        }
        let mut scan = tail.clone();
        scan.extend_from_slice(&buffer[..read]);
        if scan.len() >= NEEDLE.len() {
            for i in 0..=scan.len() - NEEDLE.len() {
                if &scan[i..i + NEEDLE.len()] != NEEDLE {
                    continue;
                }
                match scan.get(i + NEEDLE.len()) {
                    Some(0) => return Some(StraySignature::Rar4),
                    Some(1) => return Some(StraySignature::Rar5),
                    Some(_) => {}
                    None => break,
                }
            }
        }
        tail = scan[scan.len().saturating_sub(NEEDLE.len())..].to_vec();
    }
}

/// Convert an archive to or from SFX (like `rar s` / `rar s-`).
pub(crate) fn cmd_sfx_strip(args: &ArchiveArgs) -> CliResult<()> {
    let resolved_archive = crate::archive_ops::resolve_archive_path(&args.archive);
    let archive_path = &resolved_archive;
    if !Path::new(archive_path).exists() {
        return Err(crate::archive_ops::missing_archive_error(Path::new(
            archive_path,
        )));
    }
    let mut input = File::open(archive_path).map_err(|e| format!("read: {e}"))?;
    let file_len = input.metadata().map_err(|e| format!("read: {e}"))?.len();
    // `sfx_offset_of_reader` only returns an offset that begins a parseable
    // main header, so a signature that is merely *present* (a random
    // executable, or our own stub's embedded constants) yields `None` here
    // instead of a bogus slice — WinRAR reports "Bad archive" and writes
    // nothing. That rule lives in `detect`; the CLI streams it instead of
    // re-implementing it.
    let sfx_offset =
        match rar_rs::detect::sfx_offset_of_reader(&mut input).map_err(|e| format!("read: {e}"))? {
            Some(offset) => offset,
            None => {
                match stray_rar_signature(Path::new(archive_path)) {
                    // A non-RAR file with no archive signature is WinRAR's
                    // `Bad archive` no-op (exit 0), not a failed conversion.
                    None => {
                        crate::edit::report_bad_archive_noop(Path::new(archive_path))?;
                        return Ok(());
                    }
                    // A stray RAR5 signature makes official report a broken
                    // archive header and exit 1; RAR4 uses the corrupt-header
                    // wording and exit 3. Both leave no output behind.
                    Some(StraySignature::Rar5) => {
                        if !output::silent() {
                            eprintln!("Unexpected end of archive");
                            eprintln!("Main archive header is corrupt");
                            eprintln!("ERROR: Bad archive {archive_path}");
                        }
                        return Err(error::CliError::silent(1));
                    }
                    Some(StraySignature::Rar4) => {
                        if !output::silent() {
                            eprintln!("Corrupt header is found");
                            eprintln!("Main archive header is corrupt");
                            eprintln!("ERROR: Bad archive {archive_path}");
                        }
                        return Err(error::CliError::silent(3));
                    }
                }
            }
        };
    // A plain archive (payload at offset 0) has no module to remove: official
    // `s-` reports it as not SFX and exits 0 without writing anything.
    if sfx_offset == 0 {
        return Ok(());
    }
    let base = [".exe", ".EXE", ".sfx", ".SFX"]
        .into_iter()
        .find_map(|suffix| archive_path.strip_suffix(suffix))
        .map(|b| b.to_string())
        .unwrap_or_else(|| format!("{archive_path}.plain"));
    let out_path = format!("{base}.rar");
    replace_staged(Path::new(&out_path), "sfx", |output| {
        copy_file_range(&mut input, sfx_offset, file_len - sfx_offset, output)
    })?;
    info!("Removed SFX module: {out_path}");
    Ok(())
}

/// Convert an archive to SFX (like `rar s`).
pub(crate) fn cmd_sfx(args: &SfxArgs, assume_yes: bool) -> CliResult<()> {
    let resolved_archive = crate::archive_ops::resolve_archive_path(&args.archive);
    let archive_path = &resolved_archive;
    if !Path::new(archive_path).exists() {
        return Err(crate::archive_ops::missing_archive_error(Path::new(
            archive_path,
        )));
    }
    let input = std::fs::read(archive_path).map_err(|e| format!("read: {e}"))?;
    if input.starts_with(rar_rs::detect::RAR13_SIGNATURE) {
        return Err(
            "SFX is not supported for RAR 1.3/1.4 archives (official tools only accept the DOS-era stub)"
                .into(),
        );
    }
    // Official `s` on a non-RAR file reports Bad archive on stderr and exits 0
    // without touching anything (checked before looking up the SFX module).
    if rar_rs::detect::sfx_offset_of(&input).is_none() {
        if !output::silent() {
            eprintln!("ERROR: Bad archive {archive_path}");
        }
        return Ok(());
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
    let mut module = match &args.module {
        Some(m) => open_sfx_module(m, false)?,
        None => open_default_sfx_module()?,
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
    drop(input);
    replace_staged(Path::new(&out_path), "sfx", |output| {
        module.copy_to(output)?;
        output
            .write_all(&payload)
            .map_err(|e| format!("write: {e}"))?;
        Ok(())
    })?;
    make_executable(Path::new(&out_path));
    info!("Created {out_path}");
    Ok(())
}

/// Keep a handle rather than copying an arbitrary-size stub into memory.
/// The staged archive may be erased by replacement of its last member.
pub(crate) fn existing_prefix(path: &Path) -> CliResult<Option<(File, u64)>> {
    let mut input = File::open(path)?;
    let Some(len) = rar_rs::detect::sfx_offset_of_reader(&mut input)?.filter(|&n| n > 0) else {
        return Ok(None);
    };
    input.rewind()?;
    Ok(Some((input, len)))
}

pub(crate) fn module_prefix(module: &str) -> CliResult<(File, u64)> {
    let module = if module.is_empty() {
        open_default_sfx_module()?
    } else {
        open_sfx_module(module, false)?
    };
    Ok((module.file, module.len))
}

/// Prepend the SFX module to an existing archive *in place* (create-time
/// `-sfx[name]`). Idempotent for archives that already carry a module.
pub(crate) fn prepend_module_in_place(
    archive: &std::path::Path,
    module: Option<&str>,
) -> CliResult<()> {
    let mut input = File::open(archive).map_err(|e| format!("read: {e}"))?;
    let file_len = input.metadata().map_err(|e| format!("read: {e}"))?.len();
    let mut module = match module {
        Some(m) if !m.is_empty() => open_sfx_module(m, false)?,
        _ => open_default_sfx_module()?,
    };
    let payload_offset = rar_rs::detect::sfx_offset_of_reader(&mut input)
        .map_err(|e| format!("read: {e}"))?
        .unwrap_or(0);
    replace_staged(archive, "sfxtmp", |output| {
        module.copy_to(output)?;
        copy_file_range(
            &mut input,
            payload_offset,
            file_len - payload_offset,
            output,
        )
    })?;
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

/// An opened SFX module. Streamed from disk so the module size is not bounded
/// by RAM (debug builds of `rar-sfx` are larger than release builds).
#[derive(Debug)]
struct SfxModule {
    file: File,
    len: u64,
    path: String,
}

impl SfxModule {
    fn copy_to(&mut self, output: &mut impl Write) -> Result<(), String> {
        let shrank = format!("read module: {} shrank while copying", self.path);
        copy_exact(&mut self.file, self.len, output, "read module", &shrank)
    }
}

/// Open a module only if it is a regular file that other local users cannot
/// modify. Explicit `-sfx<module>` paths may be arbitrary data (tests and
/// custom stubs), while automatically discovered modules must also look like a
/// native executable image. The file is streamed later rather than read into
/// memory.
fn open_sfx_module(path: &str, require_executable_image: bool) -> Result<SfxModule, String> {
    let mut file = File::open(path).map_err(|e| format!("read module: {e}"))?;
    let metadata = file.metadata().map_err(|e| format!("read module: {e}"))?;
    if !metadata.is_file() {
        return Err(format!("module {path} is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o022 != 0 {
            return Err(format!("module {path} is writable by other users"));
        }
    }
    if require_executable_image {
        let mut head = [0u8; 4];
        let mut filled = 0usize;
        while filled < head.len() {
            let n = read_some(&mut file, &mut head[filled..])
                .map_err(|error| format!("read module: {error}"))?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        if !is_executable_image(&head[..filled]) {
            return Err(format!("module {path} is not an executable image"));
        }
        file.seek(SeekFrom::Start(0))
            .map_err(|e| format!("read module: {e}"))?;
    }
    Ok(SfxModule {
        file,
        len: metadata.len(),
        path: path.to_string(),
    })
}

fn read_some(reader: &mut impl Read, buf: &mut [u8]) -> std::io::Result<usize> {
    loop {
        match reader.read(buf) {
            Ok(n) => return Ok(n),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

fn is_executable_image(bytes: &[u8]) -> bool {
    if bytes.starts_with(b"MZ") || bytes.starts_with(b"\x7fELF") {
        return true;
    }
    if bytes.len() < 4 {
        return false;
    }
    let head = [bytes[0], bytes[1], bytes[2], bytes[3]];
    matches!(
        u32::from_ne_bytes(head),
        0xFEED_FACE | 0xCEFA_EDFE | 0xFEED_FACF | 0xCFFA_EDFE
    )
}

/// Locate and open an SFX module. Our own console stub (`rar-sfx[.exe]` next
/// to the running `rar`, or `$RAR_SFX_STUB`) is preferred so SFX creation needs
/// no WinRAR install; the official modules are a fallback (Windows console
/// `WinCon.SFX` before the GUI `Default.SFX`; Linux `default.sfx`). Candidates
/// that fail validation are skipped rather than trusted.
fn open_default_sfx_module() -> Result<SfxModule, String> {
    for candidate in sfx_module_candidates() {
        if let Ok(module) = open_sfx_module(&candidate, true) {
            return Ok(module);
        }
    }
    Err("default.sfx not found (use -sfx<module>)".to_string())
}

fn copy_file_range(
    input: &mut File,
    offset: u64,
    len: u64,
    output: &mut File,
) -> Result<(), String> {
    input
        .seek(SeekFrom::Start(offset))
        .map_err(|e| format!("read: {e}"))?;
    copy_exact(input, len, output, "read", "read: unexpected end of file")
}

fn copy_exact(
    input: &mut impl Read,
    len: u64,
    output: &mut impl Write,
    read_context: &str,
    eof_message: &str,
) -> Result<(), String> {
    let mut remaining = len;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let want = usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(buf.len());
        let n = read_some(input, &mut buf[..want])
            .map_err(|error| format!("{read_context}: {error}"))?;
        if n == 0 {
            return Err(eof_message.to_string());
        }
        output
            .write_all(&buf[..n])
            .map_err(|error| format!("write: {error}"))?;
        remaining -= n as u64;
    }
    Ok(())
}

fn replace_staged(
    target: &Path,
    tag: &str,
    write: impl FnOnce(&mut File) -> Result<(), String>,
) -> Result<(), String> {
    let (staged, mut file) =
        rar_cli::cli::temp::new_sibling(target, tag).map_err(|e| format!("write: {e}"))?;
    let result = (|| -> Result<(), String> {
        write(&mut file)?;
        file.sync_all().map_err(|e| format!("write: {e}"))?;
        Ok(())
    })();
    drop(file);
    if let Err(error) = result {
        let _ = std::fs::remove_file(&staged);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&staged, target) {
        let _ = std::fs::remove_file(&staged);
        return Err(format!("write: {error}"));
    }
    Ok(())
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
    use super::{is_executable_image, open_sfx_module};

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
        let mut module = open_sfx_module(path.to_str().unwrap(), false).unwrap();
        let mut bytes = Vec::new();
        module.copy_to(&mut bytes).unwrap();
        assert_eq!(bytes, b"DUMMY-SFX-STUB-BYTES");
    }

    #[test]
    fn discovered_modules_require_an_executable_image() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("default.sfx");
        std::fs::write(&path, b"DUMMY-SFX-STUB-BYTES").unwrap();
        assert!(open_sfx_module(path.to_str().unwrap(), true).is_err());
        std::fs::write(&path, b"MZSTUB").unwrap();
        assert!(open_sfx_module(path.to_str().unwrap(), true).is_ok());
    }

    #[test]
    fn modules_must_be_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        assert!(open_sfx_module(dir.path().to_str().unwrap(), false).is_err());
    }

    #[test]
    fn modules_are_not_bounded_by_the_old_memory_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.sfx");
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(65 * 1024 * 1024).unwrap();
        drop(file);
        let module = open_sfx_module(path.to_str().unwrap(), false).unwrap();
        assert_eq!(module.len, 65 * 1024 * 1024);
    }

    #[cfg(unix)]
    #[test]
    fn modules_writable_by_other_users_are_rejected() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("module.sfx");
        std::fs::write(&path, b"MZSTUB").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        let error = open_sfx_module(path.to_str().unwrap(), false).expect_err("world-writable");
        assert!(error.contains("writable by other users"), "{error}");
    }
}
