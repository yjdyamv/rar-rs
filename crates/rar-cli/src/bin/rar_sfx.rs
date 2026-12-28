//! `rar-sfx` — the console self-extractor prepended to SFX archives.
//!
//! The RAR payload is appended to this executable; when run it extracts every
//! member of that payload. `rar a -sfx` / `rar s` embed this binary as the SFX
//! module (`open_default_sfx_module`), so creating an SFX needs no WinRAR install. The
//! GUI stub is out of scope.
//!
//! Its command line follows WinRAR's console SFX module (`WinCon.SFX`): the
//! commands `-x` (extract, the default), `-t` (test), `-v` (list) and `-?`
//! (help), an archive password prompt (no echo, a wrong entry is re-asked) and
//! an interactive overwrite prompt. The destination is the current directory
//! unless one is named. `-p<pwd>`, `-y`/`-o+`/`-o-`/`-or` are honoured beyond
//! the official module, which reads the password only from the prompt.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use rar_rs::{ArchiveReader, CancelToken, ErrorCode, ExtractOptions, OpenOptions, OverwriteChoice};

use rar_cli::cli::{error, secret};

/// The action to take, mirroring WinRAR's SFX commands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Command {
    Extract,
    Test,
    List,
    Help,
}

/// How an existing destination is handled.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Overwrite {
    /// Ask about each existing file (the default).
    Ask,
    /// `-y` / `-o+`: overwrite everything.
    All,
    /// `-o-`: leave existing files untouched.
    Skip,
    /// `-or`: write to `name(N).ext` instead.
    Rename,
}

struct Args {
    command: Command,
    password: Option<String>,
    /// `-p-`: never prompt.
    no_password: bool,
    overwrite: Overwrite,
    destination: PathBuf,
}

fn read_u16(bytes: &[u8], offset: usize, big: bool) -> Option<u16> {
    let raw = bytes.get(offset..offset.checked_add(2)?)?;
    let pair = [raw[0], raw[1]];
    Some(if big {
        u16::from_be_bytes(pair)
    } else {
        u16::from_le_bytes(pair)
    })
}

fn read_u32(bytes: &[u8], offset: usize, big: bool) -> Option<u32> {
    let raw = bytes.get(offset..offset.checked_add(4)?)?;
    let quad = [raw[0], raw[1], raw[2], raw[3]];
    Some(if big {
        u32::from_be_bytes(quad)
    } else {
        u32::from_le_bytes(quad)
    })
}

fn read_u64(bytes: &[u8], offset: usize, big: bool) -> Option<u64> {
    let raw = bytes.get(offset..offset.checked_add(8)?)?;
    let oct = [
        raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
    ];
    Some(if big {
        u64::from_be_bytes(oct)
    } else {
        u64::from_le_bytes(oct)
    })
}

/// Whether the executable image carries data after its last section/segment
/// (an overlay).
///
/// A bare `rar-sfx` and an SFX archive use the same executable; the difference
/// is the appended archive, i.e. the overlay. `sfx_offset_of` cannot tell a
/// payload-less module from a truncated one, the overlay can: nothing appended
/// means there was never an archive.
///
/// The container is the platform's own (PE, ELF, or Mach-O). An unknown
/// container is treated as a bare module: there is no way to tell, and
/// explaining what the binary is beats a bogus CRC failure.
fn has_appended_payload(bytes: &[u8]) -> bool {
    if bytes.starts_with(b"MZ") {
        return pe_overlay(bytes).unwrap_or(true);
    }
    if bytes.starts_with(b"\x7fELF") {
        return elf_overlay(bytes).unwrap_or(true);
    }
    if let Some(overlay) = mach_overlay(bytes) {
        return overlay;
    }
    false
}

fn pe_overlay(bytes: &[u8]) -> Option<bool> {
    let pe = read_u32(bytes, 0x3c, false)? as usize;
    if bytes.get(pe..pe.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    let sections = read_u16(bytes, pe + 6, false)? as usize;
    let optional_header = read_u16(bytes, pe + 20, false)? as usize;
    let table = pe.checked_add(24)?.checked_add(optional_header)?;
    let mut image_end = table.checked_add(sections.checked_mul(40)?)?;
    for index in 0..sections {
        let section = table.checked_add(index.checked_mul(40)?)?;
        let raw_size = read_u32(bytes, section + 16, false)? as usize;
        let raw_ptr = read_u32(bytes, section + 20, false)? as usize;
        image_end = image_end.max(raw_ptr.checked_add(raw_size)?);
    }
    Some(bytes.len() > image_end)
}

fn elf_overlay(bytes: &[u8]) -> Option<bool> {
    if bytes.get(..4)? != b"\x7fELF" {
        return None;
    }
    let class = *bytes.get(4)?;
    let big = match *bytes.get(5)? {
        1 => false,
        2 => true,
        _ => return None,
    };
    // (section table, section entry size, section count, program table,
    // program entry size, program count)
    let (shoff, shentsize, shnum, phoff, phentsize, phnum) = match class {
        1 => (
            read_u32(bytes, 0x20, big)? as u64,
            read_u16(bytes, 0x2e, big)? as usize,
            read_u16(bytes, 0x30, big)? as usize,
            read_u32(bytes, 0x1c, big)? as u64,
            read_u16(bytes, 0x2a, big)? as usize,
            read_u16(bytes, 0x2c, big)? as usize,
        ),
        2 => (
            read_u64(bytes, 0x28, big)?,
            read_u16(bytes, 0x3a, big)? as usize,
            read_u16(bytes, 0x3c, big)? as usize,
            read_u64(bytes, 0x20, big)?,
            read_u16(bytes, 0x36, big)? as usize,
            read_u16(bytes, 0x38, big)? as usize,
        ),
        _ => return None,
    };
    let mut image_end = 0usize;
    let mut cover = |offset: u64, size: u64| -> Option<()> {
        let end = usize::try_from(offset.checked_add(size)?).ok()?;
        image_end = image_end.max(end);
        Some(())
    };
    // The header tables themselves live in the file even when no segment or
    // section claims them.
    cover(phoff, (phentsize as u64).checked_mul(phnum as u64)?)?;
    cover(shoff, (shentsize as u64).checked_mul(shnum as u64)?)?;
    for index in 0..phnum {
        let base = usize::try_from(phoff)
            .ok()?
            .checked_add(index.checked_mul(phentsize)?)?;
        let (offset, filesize) = if class == 1 {
            (
                read_u32(bytes, base + 4, big)? as u64,
                read_u32(bytes, base + 16, big)? as u64,
            )
        } else {
            (
                read_u64(bytes, base + 8, big)?,
                read_u64(bytes, base + 32, big)?,
            )
        };
        cover(offset, filesize)?;
    }
    // Sections cover bytes outside any loadable segment (`.shstrtab`, the
    // section table). `SHT_NOBITS` occupies no file space.
    for index in 0..shnum {
        let base = usize::try_from(shoff)
            .ok()?
            .checked_add(index.checked_mul(shentsize)?)?;
        let (kind, offset, size) = if class == 1 {
            (
                read_u32(bytes, base + 4, big)?,
                read_u32(bytes, base + 16, big)? as u64,
                read_u32(bytes, base + 20, big)? as u64,
            )
        } else {
            (
                read_u32(bytes, base + 4, big)?,
                read_u64(bytes, base + 24, big)?,
                read_u64(bytes, base + 32, big)?,
            )
        };
        if kind != 8 {
            cover(offset, size)?;
        }
    }
    Some(bytes.len() > image_end)
}

fn mach_overlay(bytes: &[u8]) -> Option<bool> {
    match read_u32(bytes, 0, false)? {
        0xfeed_face => mach_thin_overlay(bytes, false, false),
        0xfeed_facf => mach_thin_overlay(bytes, true, false),
        0xcefa_edfe => mach_thin_overlay(bytes, false, true),
        0xcffa_edfe => mach_thin_overlay(bytes, true, true),
        // `FAT_MAGIC`/`FAT_CIGAM` are stored big-endian on disk, so the
        // little-endian read above swaps which one means which.
        0xcafe_babe => mach_fat_overlay(bytes, false),
        0xbeba_feca => mach_fat_overlay(bytes, true),
        _ => None,
    }
}

fn mach_thin_overlay(bytes: &[u8], is_64: bool, big: bool) -> Option<bool> {
    let commands = read_u32(bytes, 16, big)? as usize;
    let commands_size = read_u32(bytes, 20, big)? as usize;
    let header: usize = if is_64 { 32 } else { 28 };
    let mut image_end = header.checked_add(commands_size)?;
    let mut cursor = header;
    for _ in 0..commands {
        let command = read_u32(bytes, cursor, big)?;
        let size = read_u32(bytes, cursor + 4, big)? as usize;
        if size < 8 {
            return None;
        }
        match command {
            // LC_SEGMENT / LC_SEGMENT_64: `fileoff` and `filesize` bound the
            // mapped image (including `__LINKEDIT`, which holds the symbol
            // tables).
            0x1 => {
                let offset = read_u32(bytes, cursor + 32, big)? as usize;
                let length = read_u32(bytes, cursor + 36, big)? as usize;
                image_end = image_end.max(offset.checked_add(length)?);
            }
            0x19 => {
                let offset = usize::try_from(read_u64(bytes, cursor + 40, big)?).ok()?;
                let length = usize::try_from(read_u64(bytes, cursor + 48, big)?).ok()?;
                image_end = image_end.max(offset.checked_add(length)?);
            }
            // LC_SYMTAB, for a binary whose segments do not cover it.
            0x2 => {
                let symoff = read_u32(bytes, cursor + 8, big)? as usize;
                let nsyms = read_u32(bytes, cursor + 12, big)? as usize;
                let stroff = read_u32(bytes, cursor + 16, big)? as usize;
                let strsize = read_u32(bytes, cursor + 20, big)? as usize;
                image_end = image_end.max(symoff.checked_add(nsyms.checked_mul(16)?)?);
                image_end = image_end.max(stroff.checked_add(strsize)?);
            }
            _ => {}
        }
        cursor = cursor.checked_add(size)?;
    }
    Some(bytes.len() > image_end)
}

fn mach_fat_overlay(bytes: &[u8], big: bool) -> Option<bool> {
    let architectures = read_u32(bytes, 4, big)? as usize;
    let table = 8usize.checked_add(architectures.checked_mul(20)?)?;
    let mut image_end = table;
    for index in 0..architectures {
        let base = 8usize.checked_add(index.checked_mul(20)?)?;
        let offset = read_u32(bytes, base + 8, big)? as usize;
        let size = read_u32(bytes, base + 12, big)? as usize;
        image_end = image_end.max(offset.checked_add(size)?);
    }
    Some(bytes.len() > image_end)
}

fn main() -> ExitCode {
    ExitCode::from(run())
}

fn run() -> u8 {
    let args = match parse(std::env::args_os().skip(1)) {
        Ok(args) => args,
        Err(message) => {
            eprintln!("rar-sfx: {message}");
            return 1;
        }
    };
    if args.command == Command::Help {
        print_help();
        return 0;
    }
    let cancel = CancelToken::new();
    let interrupted = Arc::new(AtomicBool::new(false));
    let _ = rar_cli::cli::signal::install(cancel.clone(), interrupted.clone());

    let self_path = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("rar-sfx: cannot locate my own executable: {error}");
            return 1;
        }
    };

    // A bare module (no archive appended yet, or a payload whose main header
    // cannot be parsed) is not an archive: opening it would scan its own
    // executable image for a signature and end in a confusing "CRC mismatch
    // in block header". The official console module prints nothing in that
    // case; say what this binary is instead and exit successfully.
    let bytes = match std::fs::read(&self_path) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("rar-sfx: cannot read my own executable: {error}");
            return 1;
        }
    };
    if rar_rs::sfx_offset_of(&bytes).is_none() {
        if has_appended_payload(&bytes) {
            // An overlay exists but no readable archive header: the payload
            // was appended and then truncated, or its header is damaged.
            // Treating this like a bare module would hide a corrupt archive.
            eprintln!(
                "rar-sfx: no readable archive header in {}; the SFX payload is truncated or corrupt",
                self_path.display()
            );
            return error::EXIT_CRC as u8;
        }
        print_help();
        println!();
        println!("This executable is the SFX module itself; no archive is appended.");
        println!(
            "Append one with `rar a -sfx <archive> <files>` or `rar s <archive>`, or
pass a real SFX archive created that way."
        );
        return 0;
    }

    println!("RAR SFX archive");
    match args.command {
        Command::Extract => println!("Extracting from {}", self_path.display()),
        Command::Test => println!("Testing archive {}", self_path.display()),
        Command::List => println!("Archive: {}", self_path.display()),
        Command::Help => unreachable!("handled above"),
    }

    let (mut password, mut reader) = {
        let initial = if args.no_password {
            None
        } else {
            args.password.clone()
        };
        match open(&self_path, initial, args.no_password, &cancel) {
            Some(pair) => pair,
            None => return aborted(),
        }
    };
    let first = first_name(&reader);

    let code = match args.command {
        Command::List => {
            list(&reader);
            0
        }
        Command::Test => loop {
            match reader.verify() {
                Ok(report) if report.is_ok() => break 0,
                Ok(report) => {
                    eprintln!(
                        "rar-sfx: {} of {} member(s) failed verification",
                        report.failed(),
                        report.checked()
                    );
                    break error::EXIT_CRC as u8;
                }
                Err(error) if needs_password(error.code(), args.no_password) => {
                    if resolve_password(&error, &first, &mut password).is_none() {
                        return aborted();
                    }
                    reader = match reopen(&self_path, &mut password, args.no_password, &cancel) {
                        Some(reader) => reader,
                        None => return aborted(),
                    };
                }
                Err(error) => break report(&error),
            }
        },
        Command::Extract => {
            let options = match args.overwrite {
                Overwrite::All => ExtractOptions::new(),
                Overwrite::Skip => {
                    ExtractOptions::new().existing_files(rar_rs::ExistingFilePolicy::Skip)
                }
                Overwrite::Rename => {
                    ExtractOptions::new().existing_files(rar_rs::ExistingFilePolicy::Rename)
                }
                Overwrite::Ask => ExtractOptions::new()
                    .existing_files(rar_rs::ExistingFilePolicy::Ask(overwrite_prompt())),
            }
            .with_cancel(cancel.clone());
            loop {
                match reader.extract_all_with(&args.destination, options.clone()) {
                    Ok(_) => break 0,
                    Err(error) if needs_password(error.code(), args.no_password) => {
                        if resolve_password(&error, &first, &mut password).is_none() {
                            return aborted();
                        }
                        reader = match reopen(&self_path, &mut password, args.no_password, &cancel)
                        {
                            Some(reader) => reader,
                            None => return aborted(),
                        };
                    }
                    // Answering `Q` (or closing stdin) at the overwrite prompt
                    // aborts, like the official module.
                    Err(error) if error.code() == ErrorCode::Cancelled => {
                        return if interrupted.load(Ordering::SeqCst) {
                            error::EXIT_USER_BREAK as u8
                        } else {
                            aborted()
                        };
                    }
                    Err(error) => break report(&error),
                }
            }
        }
        Command::Help => 0,
    };

    if interrupted.load(Ordering::SeqCst) {
        return error::EXIT_USER_BREAK as u8;
    }
    if code == 0 && matches!(args.command, Command::Extract | Command::Test) {
        println!();
        println!("All OK");
    }
    code
}

/// Open the payload, prompting for a password when one is needed.
///
/// Returns the reader together with the password actually used, or `None` when
/// the user aborted the prompt. A fatal (non-password) error exits directly.
fn open(
    path: &Path,
    mut password: Option<String>,
    no_password: bool,
    cancel: &CancelToken,
) -> Option<(Option<String>, ArchiveReader)> {
    loop {
        match try_open(path, password.as_deref(), cancel) {
            Ok(reader) => return Some((password, reader)),
            Err(error) if needs_password(error.code(), no_password) => {
                resolve_password(&error, "archive", &mut password)?;
            }
            Err(error) => {
                eprintln!("rar-sfx: {error}");
                std::process::exit(error::exit_code_for(error.code()));
            }
        }
    }
}

fn reopen(
    path: &Path,
    password: &mut Option<String>,
    no_password: bool,
    cancel: &CancelToken,
) -> Option<ArchiveReader> {
    loop {
        match try_open(path, password.as_deref(), cancel) {
            Ok(reader) => return Some(reader),
            Err(error) if needs_password(error.code(), no_password) => {
                resolve_password(&error, "archive", password)?;
            }
            Err(error) => {
                eprintln!("rar-sfx: {error}");
                std::process::exit(error::exit_code_for(error.code()));
            }
        }
    }
}

fn try_open(
    path: &Path,
    password: Option<&str>,
    cancel: &CancelToken,
) -> Result<ArchiveReader, rar_rs::RarError> {
    let mut options = OpenOptions::new().with_cancel(cancel);
    if let Some(password) = password {
        options = options.password(password);
    }
    ArchiveReader::open_with(path, options)
}

/// Whether an error means "a (different) password is needed".
fn needs_password(code: ErrorCode, no_password: bool) -> bool {
    !no_password && matches!(code, ErrorCode::Encrypted | ErrorCode::WrongPassword)
}

/// Ask for a password and store it in `password`. `None` means the user
/// aborted (stdin was closed).
fn resolve_password(
    error: &rar_rs::RarError,
    name: &str,
    password: &mut Option<String>,
) -> Option<()> {
    if error.code() == ErrorCode::WrongPassword {
        println!("The specified password is incorrect.");
    }
    match prompt_password(name) {
        Some(entered) => {
            *password = Some(entered);
            Some(())
        }
        None => None,
    }
}

fn first_name(reader: &ArchiveReader) -> String {
    reader
        .entries()
        .next()
        .map(|entry| entry.name().to_string())
        .unwrap_or_else(|| "archive".to_string())
}

/// The friendly family name WinRAR prints after `Details:`.
fn version_label(version: rar_rs::ArchiveVersion) -> &'static str {
    if version.is_rar13() {
        "RAR 1.4"
    } else if version.is_rar15_to40() {
        "RAR 4"
    } else if version == rar_rs::ArchiveVersion::V70 {
        "RAR 7"
    } else {
        "RAR 5"
    }
}

fn list(reader: &ArchiveReader) {
    let version = reader
        .entries()
        .next()
        .map(|entry| version_label(entry.version()))
        .unwrap_or("RAR 5");
    println!("Details: {version}, SFX");
    println!();
    println!("{:>12}  Name", "Size");
    let mut total = 0u64;
    let mut count = 0usize;
    for entry in reader.entries() {
        println!("{:>12}  {}", entry.unpacked_size(), entry.name());
        total += entry.unpacked_size();
        count += 1;
    }
    println!("{:>12}  {} file(s)", total, count);
}

/// The interactive overwrite prompt (WinRAR's `[Y]es, [N]o, [A]ll, n[E]ver,
/// [R]ename, [Q]uit`). `A` and `E` are remembered for the rest of the run.
fn overwrite_prompt() -> Arc<rar_rs::OverwritePrompt> {
    // 0 = ask, 1 = all, 2 = never.
    let state = AtomicU8::new(0);
    Arc::new(move |path: &Path| -> OverwriteChoice {
        match state.load(Ordering::Relaxed) {
            1 => return OverwriteChoice::OverwriteAll,
            2 => return OverwriteChoice::Skip,
            _ => {}
        }
        loop {
            println!(
                "Would you like to replace the existing file {}",
                path.display()
            );
            print!("\n[Y]es, [N]o, [A]ll, n[E]ver, [R]ename, [Q]uit ");
            let _ = io::stdout().flush();
            let mut line = String::new();
            match io::stdin().read_line(&mut line) {
                Ok(0) | Err(_) => return OverwriteChoice::Quit,
                Ok(_) => {}
            }
            match line
                .trim_start()
                .chars()
                .next()
                .map(|c| c.to_ascii_lowercase())
            {
                Some('y') => return OverwriteChoice::Overwrite,
                Some('n') => return OverwriteChoice::Skip,
                Some('a') => {
                    state.store(1, Ordering::Relaxed);
                    return OverwriteChoice::OverwriteAll;
                }
                Some('e') => {
                    state.store(2, Ordering::Relaxed);
                    return OverwriteChoice::Skip;
                }
                Some('r') => return OverwriteChoice::Rename,
                Some('q') => return OverwriteChoice::Quit,
                _ => continue,
            }
        }
    })
}

/// Prompt for a password, reading it without echo. `None` means stdin was
/// closed (the caller aborts).
fn prompt_password(name: &str) -> Option<String> {
    // The shared reader owns the echo-off plumbing (and the 127-character
    // limit); the stub keeps its own wording, which names the archive.
    secret::read_password(&format!("Enter password (will not be echoed) for {name}: "))
        .map(|password| password.to_string())
}

fn aborted() -> u8 {
    println!();
    println!("Program aborted");
    error::EXIT_PASSWORD_REQUIRED as u8
}

fn report(error: &rar_rs::RarError) -> u8 {
    eprintln!("rar-sfx: {error}");
    error::exit_code_for(error.code()) as u8
}

fn parse<I: Iterator<Item = OsString>>(mut arguments: I) -> Result<Args, String> {
    let mut command = Command::Extract;
    let mut command_seen = false;
    let mut args = Args {
        command: Command::Extract,
        password: None,
        no_password: false,
        overwrite: Overwrite::Ask,
        destination: PathBuf::from("."),
    };
    let mut destination_seen = false;
    while let Some(argument) = arguments.next() {
        let text = argument.to_string_lossy();
        match text.as_ref() {
            "-x" | "--extract" => set_command(&mut command, &mut command_seen, Command::Extract)?,
            "-t" | "--test" => set_command(&mut command, &mut command_seen, Command::Test)?,
            "-v" | "--list" => set_command(&mut command, &mut command_seen, Command::List)?,
            "-?" | "-h" | "--help" => set_command(&mut command, &mut command_seen, Command::Help)?,
            "-y" | "-o+" => args.overwrite = Overwrite::All,
            "-o-" => args.overwrite = Overwrite::Skip,
            "-or" => args.overwrite = Overwrite::Rename,
            // Accepted for compatibility; the console stub has no GUI to quiet.
            "-s" => {}
            "-p-" => {
                args.no_password = true;
                args.password = None;
            }
            "-p" => {
                let value = arguments
                    .next()
                    .ok_or_else(|| "-p requires a password value".to_string())?;
                args.password = Some(value.to_string_lossy().into_owned());
            }
            other if other.starts_with("-p") => {
                args.password = Some(other[2..].to_string());
            }
            other if other.starts_with('-') && other.len() > 1 => {
                return Err(format!("unknown option: {other}"));
            }
            _ => {
                if destination_seen {
                    return Err(format!("unexpected argument: {text}"));
                }
                args.destination = PathBuf::from(argument);
                destination_seen = true;
            }
        }
    }
    args.command = command;
    Ok(args)
}

fn set_command(command: &mut Command, seen: &mut bool, value: Command) -> Result<(), String> {
    if *seen {
        return Err("only one command may be given".to_string());
    }
    *command = value;
    *seen = true;
    Ok(())
}

fn print_help() {
    let exe = std::env::args().next().unwrap_or_else(|| "rar-sfx".into());
    println!("RAR SFX archive");
    println!();
    println!("Usage: {exe} [-x|-t|-v|-?] [-p<password>] [-y|-o+|-o-|-or] [destination]");
    println!();
    println!("<Commands>");
    println!("  -x      Extract from archive (default)");
    println!("  -t      Test archive files");
    println!("  -v      Verbosely list contents of archive");
    println!("  -?      Display this help");
    println!();
    println!("<Switches>");
    println!("  -p<pwd>   Set the password (-p- disables the prompt)");
    println!("  -y, -o+   Overwrite existing files (-y is an alias)");
    println!("  -o-       Skip existing files");
    println!("  -or       Rename existing files automatically");
    println!();
    println!("Without a destination the archive extracts into the current directory.");
}

#[cfg(test)]
mod tests {
    use super::has_appended_payload;

    fn put_u16(bytes: &mut [u8], offset: usize, value: u16, big: bool) {
        let raw = if big {
            value.to_be_bytes()
        } else {
            value.to_le_bytes()
        };
        bytes[offset..offset + 2].copy_from_slice(&raw);
    }

    fn put_u32(bytes: &mut [u8], offset: usize, value: u32, big: bool) {
        let raw = if big {
            value.to_be_bytes()
        } else {
            value.to_le_bytes()
        };
        bytes[offset..offset + 4].copy_from_slice(&raw);
    }

    fn put_u64(bytes: &mut [u8], offset: usize, value: u64, big: bool) {
        let raw = if big {
            value.to_be_bytes()
        } else {
            value.to_le_bytes()
        };
        bytes[offset..offset + 8].copy_from_slice(&raw);
    }

    /// A 64-bit little-endian ELF whose section/segment tables end at `0x100`.
    fn elf64_le() -> Vec<u8> {
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[4] = 2;
        bytes[5] = 1;
        put_u32(&mut bytes, 0x20, 0x40, false); // e_phoff
        put_u32(&mut bytes, 0x28, 0x80, false); // e_shoff
        put_u16(&mut bytes, 0x36, 56, false); // e_phentsize
        put_u16(&mut bytes, 0x38, 1, false); // e_phnum
        put_u16(&mut bytes, 0x3a, 64, false); // e_shentsize
        put_u16(&mut bytes, 0x3c, 1, false); // e_shnum
        put_u64(&mut bytes, 0x40 + 8, 0, false); // p_offset
        put_u64(&mut bytes, 0x40 + 32, 0x100, false); // p_filesz
        put_u32(&mut bytes, 0x80 + 4, 8, false); // SHT_NOBITS
        bytes
    }

    /// The 32-bit big-endian counterpart (the class/endianness branches).
    fn elf32_be() -> Vec<u8> {
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[4] = 1;
        bytes[5] = 2;
        put_u32(&mut bytes, 0x1c, 0x34, true); // e_phoff
        put_u32(&mut bytes, 0x20, 0x60, true); // e_shoff
        put_u16(&mut bytes, 0x2a, 32, true); // e_phentsize
        put_u16(&mut bytes, 0x2c, 1, true); // e_phnum
        put_u16(&mut bytes, 0x2e, 40, true); // e_shentsize
        put_u16(&mut bytes, 0x30, 1, true); // e_shnum
        put_u32(&mut bytes, 0x34 + 4, 0, true); // p_offset
        put_u32(&mut bytes, 0x34 + 16, 0x100, true); // p_filesz
        put_u32(&mut bytes, 0x60 + 4, 8, true); // SHT_NOBITS
        bytes
    }

    fn pe_image() -> Vec<u8> {
        let mut bytes = vec![0u8; 0x100];
        bytes[..2].copy_from_slice(b"MZ");
        put_u32(&mut bytes, 0x3c, 0x40, false); // e_lfanew
        bytes[0x40..0x44].copy_from_slice(b"PE\0\0");
        put_u16(&mut bytes, 0x40 + 6, 1, false); // NumberOfSections
        put_u16(&mut bytes, 0x40 + 20, 0, false); // SizeOfOptionalHeader
        put_u32(&mut bytes, 0x40 + 24 + 16, 0x100, false); // SizeOfRawData
        bytes
    }

    fn mach64_le() -> Vec<u8> {
        let mut bytes = vec![0u8; 0x100];
        bytes[..4].copy_from_slice(&0xfeed_facfu32.to_le_bytes());
        put_u32(&mut bytes, 16, 1, false); // ncmds
        put_u32(&mut bytes, 20, 72, false); // sizeofcmds
        put_u32(&mut bytes, 32, 0x19, false); // LC_SEGMENT_64
        put_u32(&mut bytes, 36, 72, false);
        put_u64(&mut bytes, 32 + 40, 0, false); // fileoff
        put_u64(&mut bytes, 32 + 48, 0x100, false); // filesize
        bytes
    }

    /// A universal binary whose one architecture spans the whole file.
    /// `big` is the byte order of the fat header *fields*, which is the
    /// opposite of what the magic says on disk.
    fn mach_fat(big: bool) -> Vec<u8> {
        let mut bytes = vec![0u8; 0x100];
        let magic = if big { 0xcafe_babeu32 } else { 0xbeba_fecau32 };
        bytes[..4].copy_from_slice(&magic.to_be_bytes());
        put_u32(&mut bytes, 4, 1, big); // nfat_arch
        put_u32(&mut bytes, 8 + 8, 0, big); // offset
        put_u32(&mut bytes, 8 + 12, 0x100, big); // size
        bytes
    }

    #[test]
    fn bare_images_have_no_overlay_and_appended_bytes_do() {
        for (name, bare) in [
            ("elf64", elf64_le()),
            ("elf32-be", elf32_be()),
            ("pe", pe_image()),
            ("macho64", mach64_le()),
            ("macho-fat-be", mach_fat(true)),
            ("macho-fat-le", mach_fat(false)),
        ] {
            assert!(!has_appended_payload(&bare), "{name} is a bare image");
            let mut appended = bare.clone();
            appended.extend_from_slice(b"Rar!\x1a\x07\x01\x00");
            assert!(has_appended_payload(&appended), "{name} has an overlay");
        }
    }

    #[test]
    fn unknown_containers_are_treated_as_bare_modules() {
        assert!(!has_appended_payload(b"not an executable format"));
    }
}
