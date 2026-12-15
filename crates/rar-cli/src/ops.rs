//! Shared archive operations for the `rar` and `unrar` binaries.
//!
//! Both binaries include this file with `#[path]`, so opening a reader,
//! member selection, extraction, listing and printing live in one place.
//! Only the per-binary switch surface (argument structs) and the message
//! wording stay in the binaries.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::{CliError, CliResult};
use crate::output;
use rar_rs::version::ArchiveVersion;
use rar_rs::{
    ArchiveReader, Entry, EntryId, ExtractOptions, ExtractionReport, ReadOptions, ScanStrategy,
};

/// Process-wide `-limt<sec>` deadline flag. It is installed on every archive
/// the CLI opens, so a long read or write returns
/// [`RarError::Cancelled`](rar_rs::RarError::Cancelled) at its next
/// per-member/per-block checkpoint instead of running to completion.
static TIME_LIMIT: OnceLock<Arc<AtomicBool>> = OnceLock::new();

/// Arm WinRAR's `-limt<sec>`: after `seconds` the shared flag is set and the
/// running archive operation aborts. Zero is WinRAR's "no limit".
///
/// RAR-only: `unrar` rejects `-limt` (official UnRAR does too), so the
/// function is dead in that binary.
#[allow(dead_code)]
pub fn install_time_limit(seconds: u64) {
    if seconds == 0 {
        return;
    }
    let flag = Arc::new(AtomicBool::new(false));
    if TIME_LIMIT.set(flag.clone()).is_err() {
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(seconds));
        flag.store(true, Ordering::Relaxed);
    });
}

/// The `-limt` flag as a library [`CancelToken`](rar_rs::CancelToken), or
/// `None` when no limit was requested. Installed once in the open/create
/// options of the command's archive handle.
pub fn time_limit_token() -> Option<rar_rs::CancelToken> {
    TIME_LIMIT.get().cloned().map(rar_rs::CancelToken::from)
}

/// Whether the `-limt` timer fired (so the CLI reports exit 15, not a user
/// break). RAR-only, like [`install_time_limit`].
#[allow(dead_code)]
pub fn timed_out() -> bool {
    TIME_LIMIT
        .get()
        .is_some_and(|flag| flag.load(Ordering::Relaxed))
}

/// [`ArchiveWriter::create_with`](rar_rs::ArchiveWriter::create_with) with the
/// `-limt` cancel flag installed. RAR-only (unrar never writes).
#[allow(dead_code)]
pub fn create_writer(
    path: impl AsRef<Path>,
    mut options: rar_rs::WriterOptions,
) -> rar_rs::RarResult<rar_rs::ArchiveWriter> {
    if let Some(token) = time_limit_token() {
        options = options.with_cancel(token);
    }
    rar_rs::ArchiveWriter::create_with(path, options)
}

/// [`ArchiveWriter::append_with`](rar_rs::ArchiveWriter::append_with) with the
/// `-limt` cancel flag installed. RAR-only (unrar never writes).
#[allow(dead_code)]
pub fn append_writer(
    path: impl AsRef<Path>,
    mut options: rar_rs::AppendOptions,
) -> rar_rs::RarResult<rar_rs::ArchiveWriter> {
    if let Some(token) = time_limit_token() {
        options = options.with_cancel(token);
    }
    rar_rs::ArchiveWriter::append_with(path, options)
}

/// Quiet labels (`-idq` / `-inul`) suppress the listing tables entirely,
/// like WinRAR's `l`/`v`/`lt`.
fn listing_quiet() -> bool {
    crate::output::QUIET.load(Ordering::Relaxed)
}

/// Open an archive for reading with a full catalog scan, tolerating corrupt
/// plaintext block headers: the RAR5 scanner resyncs past them and keeps the
/// members that still parse.
///
/// WinRAR does this for every read command. Listing a RAR5 archive whose
/// second file header is corrupt prints `Corrupt header is found`,
/// `src\f2.txt - the file header is corrupt`, then lists the members on both
/// sides of the damage and exits 3; `x` extracts the readable members. Our
/// strict scan instead aborts with `CRC mismatch in block header` and leaves
/// nothing to list or extract. Header-encrypted archives and legacy
/// containers keep the strict behavior (their headers cannot be resynced).
///
/// A salvage scan that actually had to resync leaves
/// `salvage_damaged` set, so the command can still report the damage
/// (exit 3) and has to print the resync notice itself.
pub fn open_reader(path: impl AsRef<Path>, password: Option<&str>) -> CliResult<ArchiveReader> {
    let path = path.as_ref();
    match open_reader_with_strategy(path, password, ScanStrategy::Full) {
        Ok(reader) => Ok(reader),
        // A missing volume is not damage to salvage from: the tolerant scan
        // drops the member whose data continues past the last volume, and an
        // empty catalog then made `t` exit 10 without a word while `x` exited 0
        // (measured with the last part deleted). Official names the absent
        // part and the member it breaks, and exits 6 - see `bad_archive_error`.
        Err(strict) if strict.missing_volume_member().is_some() => {
            Err(bad_archive_error(path, strict))
        }
        Err(strict) => match open_reader_salvage(path, password) {
            Ok(reader) => Ok(reader),
            Err(_) => Err(bad_archive_error(path, strict)),
        },
    }
}

/// Like [`open_reader`], but a set with a missing part is reported against
/// `report` - the path the user typed - with `exit_code`.
///
/// The write commands open a staged copy of the archive (`.vol.tmp`), so the
/// staged name must never reach the output: the RAR4 path used to answer
/// `Cannot find volume …\.vol.tmp\vol.part2.rar` plus a `checksum error`.
/// Official answers 4 (`Cannot modify volume`) for these; we refuse the whole
/// set rather than fork a new archive the way official does when the base name
/// is given (see the `一致拒绝` entries in `PLAN.md`).
#[allow(dead_code)] // only the `rar` binary writes; `unrar` shares this module
pub(crate) fn open_reader_for_write(
    path: impl AsRef<Path>,
    password: Option<&str>,
) -> CliResult<ArchiveReader> {
    let path = path.as_ref();
    match open_reader_with_strategy(path, password, ScanStrategy::Full) {
        Ok(reader) => Ok(reader),
        Err(strict) if strict.missing_volume_member().is_some() => {
            Err(crate::ops::cannot_modify_volume())
        }
        Err(strict) => match open_reader_salvage(path, password) {
            Ok(reader) => Ok(reader),
            Err(_) => Err(bad_archive_error(path, strict)),
        },
    }
}

/// Open for `p`: a set with a missing part keeps the tolerant catalog so the
/// payload of the present volumes can still be streamed before the report -
/// official prints volume 1's bytes, then `Cannot find volume <part>` and
/// exits 6 (measured on 7.23).
///
/// The second element names the absent part, and only when the *strict* open
/// refused the set because of it. A complete volume set also has no file after
/// its last part, so deriving "missing" from the file names alone would report
/// every `part1` invocation as broken (and turn a successful `p` into exit 6).
#[allow(dead_code)] // only the `rar` binary prints members
pub(crate) fn open_reader_for_print(
    path: impl AsRef<Path>,
    password: Option<&str>,
) -> CliResult<(ArchiveReader, Option<std::path::PathBuf>)> {
    let path = path.as_ref();
    match open_reader_with_strategy(path, password, ScanStrategy::Full) {
        Ok(reader) => Ok((reader, None)),
        Err(strict) if strict.missing_volume_member().is_some() => {
            match open_reader_salvage(path, password) {
                Ok(reader) => Ok((reader, missing_volume_after_set(path))),
                Err(_) => Err(bad_archive_error(path, strict)),
            }
        }
        Err(strict) => match open_reader_salvage(path, password) {
            Ok(reader) => Ok((reader, None)),
            Err(_) => Err(bad_archive_error(path, strict)),
        },
    }
}

/// How a command answers a write-protected archive (official 7.23, measured):
/// `a`/`u` report `Cannot create <name>` and exit 9, `d` refuses to open it
/// (`<name> is read-only`, `Cannot open <name>`, exit 6), and `ch`/`c`/`rr`
/// print `<name> is read-only` and leave the file alone (exit 0).
#[allow(dead_code)] // the `unrar` binary shares this module and never writes
pub(crate) enum ReadOnlyFamily {
    Create,
    Open,
    Warn,
}

/// Refuse to touch a read-only archive before the command stages anything.
///
/// `None` means "go ahead": the path is not an existing file (a mask, or a
/// missing archive, which the command reports itself) or the attribute is not
/// set. Without this `d` deleted the archive outright on Windows - unlinking
/// ignores the attribute that `replace_file` respects.
#[allow(dead_code)]
pub(crate) fn read_only_guard(
    path: impl AsRef<Path>,
    family: ReadOnlyFamily,
) -> Option<CliResult<()>> {
    let path = path.as_ref();
    let metadata = std::fs::metadata(path).ok()?;
    if !path.is_file() || !metadata.permissions().readonly() {
        return None;
    }
    if !crate::output::silent() {
        crate::conout::print_stderr(format_args!("{} is read-only\r\n", path.display()));
        if matches!(family, ReadOnlyFamily::Create | ReadOnlyFamily::Open) {
            let verb = if matches!(family, ReadOnlyFamily::Create) {
                "Cannot create"
            } else {
                "Cannot open"
            };
            crate::conout::print_stderr(format_args!("{verb} {}\r\n", path.display()));
        }
    }
    Some(match family {
        ReadOnlyFamily::Warn => Ok(()),
        ReadOnlyFamily::Open => Err(CliError::silent(crate::error::EXIT_OPEN)),
        ReadOnlyFamily::Create => Err(CliError::silent(crate::error::EXIT_CREATE)),
    })
}

/// Refuse a write on a volume set, in official's words: `ch` and `rr` on a set
/// that lost a part exit 0 for the official tools because they rewrite that one
/// volume, while every set-level command here repacks the whole set, so an
/// incomplete set has to be refused instead.
pub(crate) fn cannot_modify_volume() -> crate::error::CliError {
    crate::error::CliError::with_code("Cannot modify volume", crate::error::EXIT_LOCKED)
}

/// Whether `path` starts a RAR5 payload (an SFX prefix is skipped). The
/// single-volume surgeries rewrite raw blocks, so they must know the wire
/// format before an editor is open — which is exactly the case a set with a
/// missing part never reaches.
#[allow(dead_code)] // `unrar` shares this module and never rewrites an archive
pub(crate) fn volume_is_rar5(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    rar_rs::sfx_offset_of(&bytes).is_some_and(|offset| {
        bytes.get(offset..offset + rar_rs::detect::RAR5_SIGNATURE.len())
            == Some(rar_rs::detect::RAR5_SIGNATURE)
    })
}

/// Format failures read `Bad archive <name>` like WinRAR; everything else
/// keeps the library's message and its own exit code.
fn bad_archive_error(path: &Path, error: crate::error::CliError) -> crate::error::CliError {
    // A member whose data needs a volume that is not there is not a bad
    // archive: official tools name the absent part, the member it breaks, and
    // exit 6 (measured on 6.23 and 7.23 for RAR5 and RAR4, last part and
    // middle part missing). The name comes from the same parser the library
    // uses to refuse such a set.
    if let Some(member) = error.missing_volume_member() {
        if !crate::output::silent() {
            // The discovery stops at the first gap, so the part after the last
            // one found is the one official names (`part5` for a five-part set
            // whose last file was deleted, `part2` when the hole is earlier).
            let volume = rar_rs::discover_volumes(path)
                .last()
                .and_then(|last| missing_volume_after(last));
            if let Some(volume) = volume {
                start_diagnostics();
                crate::conout::print_stderr(format_args!(
                    "Cannot find volume {}\r\n",
                    volume.display()
                ));
            }
            crate::conout::print_stderr(format_args!("{member:<21}- checksum error\r\n"));
        }
        return crate::error::CliError::silent(crate::error::EXIT_OPEN);
    }
    if error.exit_code() == crate::error::EXIT_BAD_ARCHIVE {
        return crate::error::CliError::with_code(
            format!("Bad archive {}", path.display()),
            crate::error::EXIT_BAD_ARCHIVE,
        );
    }
    error
}

/// Re-open an archive with the tolerant RAR5 scan (see [`open_reader`]).
///
/// Only `rar_rs` can tell whether the salvaged catalog skipped a damaged
/// block, so the caller decides what the notice and the exit code should be.
fn open_reader_salvage(
    path: &Path,
    password: Option<&str>,
) -> Result<ArchiveReader, rar_rs::RarError> {
    let mut salvage = rar_rs::SalvageOptions::new();
    if let Some(password) = password {
        salvage = salvage.password(password);
    }
    if let Some(token) = time_limit_token() {
        salvage = salvage.with_cancel(token);
    }
    ArchiveReader::open_salvage_with(path, salvage)
}

/// Open an archive for a *listing* command, preferring the RAR5 quick-open
/// record and transparently falling back to a full scan when the archive has
/// none, like WinRAR.
///
/// Listing does not need member data, but it does need the *whole* member
/// list, which the quick-open record does not carry: WinRAR caches a header
/// only for members whose packed data run exceeds 4 KiB, so directories,
/// empty and small members are absent from it. The opener therefore always
/// finishes with a header-only scan when the record could be partial, which
/// keeps the cost at O(record + headers) with no payload reads.
pub fn open_reader_quick(
    path: impl AsRef<Path>,
    password: Option<&str>,
) -> CliResult<ArchiveReader> {
    let path = path.as_ref();
    // The quick opener deliberately keeps the salvage retry for a set with a
    // missing part: official `l` still lists what the present volumes carry and
    // exits 0 (measured on 6.23 and 7.23), so a strict refusal here would break
    // the listing to fix a test/extract problem.
    match open_reader_with_strategy(path, password, ScanStrategy::QuickOpenComplete) {
        Ok(reader) => Ok(reader),
        Err(strict) => match open_reader_salvage(path, password) {
            Ok(reader) => Ok(reader),
            Err(_) => Err(strict),
        },
    }
}

/// Whether any catalogued member came from a corrupt file header, and print
/// WinRAR's damage report for it.
///
/// The official tool treats a corrupt *file header* as damage to report, not
/// as a member to drop: it keeps the member (its data is usually intact),
/// prints the archive-level line `Corrupt header is found` once for RAR5,
/// then `<name> - the file header is corrupt` for every such member. Legacy
/// containers have no resync at all, so they print only the per-member
/// lines; the last line carries no newline, exactly like the official tool,
/// which expects the next message to continue it.
///
/// Returns how many members came from a corrupt header: a read command must
/// complete normally and then exit 3 ([`finish_read`]), while a command that
/// would rewrite the archive must refuse (see [`refuse_damaged`]).
/// Set when the archive ends inside a service record. Listing, testing and
/// extraction report it and exit 1 (WinRAR's non-fatal error code).
pub static TRUNCATED_SERVICE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Print WinRAR's service-truncation notice and remember it for the exit
/// code. Returns 1 when a notice was printed (or suppressed by `-inul`).
pub fn report_truncated_service(rar: &ArchiveReader, final_notice: bool) -> usize {
    let Some(name) = rar.truncated_service() else {
        return 0;
    };
    TRUNCATED_SERVICE.store(true, std::sync::atomic::Ordering::Relaxed);
    if crate::output::SILENT.load(std::sync::atomic::Ordering::Relaxed) {
        return 1;
    }
    start_diagnostics();
    crate::conout::print_stderr(format_args!("Unexpected end of archive\r\n"));
    if final_notice {
        // The official notice ends without a newline; the next message is
        // expected to continue the line.
        crate::conout::print_stderr(format_args!("Truncated at the service block: {name}"));
    } else {
        crate::conout::print_stderr(format_args!("Truncated at the service block: {name}\r\n"));
    }
    1
}

/// Set when the archive's last full scan stopped before the end-of-archive
/// block, so the member list is a prefix of the archive. Listing reports it
/// and exits 1, like the service-block notice above.
pub static TRUNCATED_CATALOG: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Print WinRAR's `Unexpected end of archive` notice for a truncated catalog
/// and remember it for the exit code. Returns 1 when a notice was printed (or
/// suppressed by `-inul`).
///
/// The official tool prints it on stderr, once for RAR4 and twice for RAR5
/// (the scan and the final pass each report it), always with a leading blank
/// line and without a trailing newline on the last copy.
pub fn report_truncated_catalog(rar: &ArchiveReader) -> usize {
    if !rar.catalog_truncated() {
        return 0;
    }
    report_truncated_notice(rar.family())
}

/// The notice alone, for callers that hold an editor rather than a reader.
///
/// `d`/`rn` rewrite the archive, so the result is a valid file, but official
/// still tells the user that the archive it read was cut (exit 1) and the
/// script needs the same signal.
pub fn report_truncated_notice(family: rar_rs::detect::ArchiveFamily) -> usize {
    TRUNCATED_CATALOG.store(true, std::sync::atomic::Ordering::Relaxed);
    if crate::output::SILENT.load(std::sync::atomic::Ordering::Relaxed) {
        return 1;
    }
    start_diagnostics();
    match family {
        rar_rs::detect::ArchiveFamily::Rar5Plus => {
            crate::conout::print_stderr(format_args!(
                "Unexpected end of archive\r\nUnexpected end of archive"
            ));
        }
        _ => crate::conout::print_stderr(format_args!("Unexpected end of archive")),
    }
    1
}

#[must_use]
pub fn report_damage(rar: &ArchiveReader) -> usize {
    let family = rar.family();
    let damaged: Vec<String> = rar
        .entries()
        .filter(|entry| entry.damaged())
        .map(|entry| entry.name().to_string())
        .collect();
    let main_damaged = rar.main_header_damaged();
    let end_damaged = rar.end_header_damaged();
    if damaged.is_empty() && !main_damaged && !end_damaged {
        return 0;
    }
    if crate::output::SILENT.load(std::sync::atomic::Ordering::Relaxed) {
        // `-inul` silences every message, but the exit code still reports
        // the damage.
        return damaged.len().max(1);
    }
    let rar5 = family == rar_rs::detect::ArchiveFamily::Rar5Plus;
    if damaged.is_empty() && !main_damaged && !rar5 {
        // A corrupt RAR4 end-of-archive block: official only sets exit 3 and
        // prints nothing at all. RAR5 does print `Corrupt header is found`.
        return 1;
    }
    // The report opens a new line first, like the official tool, so the
    // notice never continues the line the command was writing.
    crate::conout::print_stderr(format_args!("\r\n"));
    if rar5 {
        // The end-of-archive case prints this line alone, with no trailing
        // newline, exactly like official.
        if damaged.is_empty() && !main_damaged {
            crate::conout::print_stderr(format_args!("Corrupt header is found"));
        } else {
            crate::conout::print_stderr(format_args!("Corrupt header is found\r\n"));
        }
    }
    if main_damaged {
        crate::conout::print_stderr(format_args!("Main archive header is corrupt"));
        return damaged.len().max(1);
    }
    // An empty list reaches here only for a corrupt RAR5 end-of-archive block,
    // whose notice is the `Corrupt header is found` line printed above.
    let last = damaged.len().saturating_sub(1);
    for (index, name) in damaged.iter().enumerate() {
        if index < last {
            crate::conout::print_stderr(format_args!("{name} - the file header is corrupt\r\n"));
        } else {
            crate::conout::print_stderr(format_args!("{name} - the file header is corrupt"));
        }
    }
    damaged.len().max(1)
}

/// Finish a read command that already printed its results: a damaged catalog
/// is a warning, so the members are still listed/extracted and only the exit
/// code says something was wrong.
pub fn finish_read(damaged: usize) -> CliResult<()> {
    use std::sync::atomic::Ordering::Relaxed;
    if TRUNCATED_SERVICE.load(Relaxed) || TRUNCATED_CATALOG.load(Relaxed) {
        return Err(CliError::silent(crate::error::EXIT_WARNING));
    }
    if damaged == 0 {
        return Ok(());
    }
    Err(CliError::silent(crate::error::EXIT_CRC))
}

/// Finish `t`: official counts two extra errors per damaged header (the
/// header is corrupt even though the data verifies).
pub fn finish_test(damaged: usize) -> CliResult<()> {
    if damaged == 0 {
        return Ok(());
    }
    println!("Total errors: {}", damaged * 2);
    Err(CliError::silent(crate::error::EXIT_CRC))
}

/// Refuse to rewrite a damaged archive, like WinRAR's update and append
/// commands: the damage report first, then `Corrupt archive - use 'Repair'
/// command` and `Program aborted` (exit 3). The archive is left untouched.
#[allow(dead_code)] // `unrar` has no command that rewrites an archive
pub fn refuse_damaged(rar: &ArchiveReader) -> CliResult<()> {
    if report_damage(rar) == 0 {
        return Ok(());
    }
    eprintln!("Corrupt archive - use 'Repair' command");
    crate::info!("Program aborted");
    Err(CliError::silent(crate::error::EXIT_CRC))
}

/// [`open_reader`] with an explicit catalog-scan strategy.
fn open_reader_with_strategy(
    path: impl AsRef<Path>,
    password: Option<&str>,
    strategy: ScanStrategy,
) -> CliResult<ArchiveReader> {
    let path = path.as_ref();
    let open = |candidate: &Path| {
        let mut options = rar_rs::OpenOptions::new().scan_strategy(strategy);
        if let Some(password) = password {
            options = options.password(password);
        }
        if let Some(token) = time_limit_token() {
            options = options.with_cancel(token);
        }
        ArchiveReader::open_with(candidate, options)
    };
    let first = match open(path) {
        Ok(rar) => return Ok(rar),
        Err(error) => error,
    };
    if !path.exists() && path.extension().is_none() {
        for candidate in inferred_archive_paths(path) {
            if let Ok(rar) = open(&candidate) {
                return Ok(rar);
            }
        }
    }
    Err(crate::error::open_error(first))
}

/// The archive names WinRAR infers for an extension-less read request:
/// `<path>.rar`, then the `<path>.part1.rar` first volume.
///
/// Both names are built with raw `OsString`s, so a non-UTF-8 host path
/// (legal on Unix) is probed exactly as spelled; a `display()` /
/// `to_string_lossy` hop would rewrite it to U+FFFD and never resolve.
fn inferred_archive_paths(path: &Path) -> Vec<PathBuf> {
    let mut rar = path.to_path_buf();
    rar.set_extension("rar");
    let part1 = match path.file_name() {
        Some(name) => {
            let mut name = name.to_os_string();
            name.push(".part1.rar");
            path.with_file_name(name)
        }
        None => {
            let mut name = path.as_os_str().to_os_string();
            name.push(".part1.rar");
            PathBuf::from(name)
        }
    };
    vec![rar, part1]
}

/// WinRAR's integer `Ratio` cell (`0%` for directories and empty members).
fn ratio_percent(size: u64, packed: u64) -> String {
    if size == 0 {
        "0%".to_string()
    } else {
        format!("{}%", u128::from(packed) * 100 / u128::from(size))
    }
}

/// The volume a listing was opened from: WinRAR's table listings show only
/// the members with data in that volume, with per-fragment columns for
/// members split across volumes.
#[derive(Clone, Copy)]
struct VolumeView {
    index: usize,
    count: usize,
    /// 1-based number of the volume the user named, as WinRAR prints it in a
    /// legacy set's totals row. The position in `discover_volumes` usually
    /// gives it, but discovery stops at a hole: `set.part4.rar` in a set that
    /// lost `part2` is not in the list at all, and its number has to come
    /// from the file name.
    number: usize,
}

impl VolumeView {
    fn of(archive: &str) -> Self {
        let path = std::path::Path::new(archive);
        let volumes = rar_rs::discover_volumes(path);
        let opened = path.file_name();
        let index = opened
            .and_then(|name| {
                let name = name.to_string_lossy();
                volumes.iter().position(|volume| {
                    volume.file_name().is_some_and(|candidate| {
                        candidate.to_string_lossy().eq_ignore_ascii_case(&name)
                    })
                })
            })
            .unwrap_or(0);
        let number = if volumes.len() > 1 {
            index + 1
        } else {
            opened
                .and_then(|name| volume_number_from_name(&name.to_string_lossy()))
                .unwrap_or(1)
        };
        Self {
            index,
            count: volumes.len(),
            number,
        }
    }

    /// The chunk of `entry` that lives in the opened volume, with its
    /// position in the member's chunk list and its stored checksum; `None`
    /// when the member has no data in this volume (WinRAR omits it).
    fn fragment(&self, entry: &Entry<'_>) -> Option<(usize, u64, Option<u32>)> {
        let chunks = entry.chunks();
        if self.count <= 1 {
            let chunk = chunks.first()?;
            return Some((0, chunk.packed_size, chunk.crc32_val));
        }
        let position = chunks
            .iter()
            .position(|chunk| chunk.volume_index == self.index)?;
        let chunk = &chunks[position];
        Some((position, chunk.packed_size, chunk.crc32_val))
    }

    fn includes(&self, entry: &Entry<'_>) -> bool {
        self.count <= 1 || self.fragment(entry).is_some()
    }

    /// WinRAR's Ratio cell for a fragment: `-->`/`<->`/`<--` for members
    /// split across volumes, the integer percentage otherwise.
    fn ratio_cell(&self, entry: &Entry<'_>, position: usize, packed: u64) -> String {
        let chunks = entry.chunks();
        if self.count > 1 && chunks.len() > 1 {
            return if position == 0 {
                "-->".to_string()
            } else if position + 1 == chunks.len() {
                "<--".to_string()
            } else {
                "<->".to_string()
            };
        }
        ratio_percent(entry.unpacked_size(), packed)
    }

    /// Whether this fragment starts the member in the opened volume; the
    /// totals rows count only those members, like WinRAR.
    fn starts_here(&self, position: usize) -> bool {
        position == 0
    }

    /// Whether the fragment is the member's last chunk (the one carrying
    /// the whole-member checksum).
    fn is_final_fragment(&self, entry: &Entry<'_>, position: usize) -> bool {
        position + 1 == entry.chunks().len()
    }
}

/// The `Archive:` / `Details:` preamble of the table listings.
fn list_preamble(rar: &mut ArchiveReader, archive: &str, view: &VolumeView, technical: bool) {
    println!("Archive: {archive}");
    println!("Details: {}", archive_details(rar, view));
    if let Ok(Some(metadata)) = rar.archive_origin() {
        println!("Original name: {}", metadata.name);
        println!(
            "Original time: {}",
            archive_metadata_time(metadata.time, technical)
        );
    }
    println!();
}

/// `-ams` timestamp cell: `l` prints minutes (`YYYY-MM-DD HH:MM`), `lt` adds
/// seconds and the ninth-digit nanosecond field WinRAR shows.
fn archive_metadata_time(time: std::time::SystemTime, technical: bool) -> String {
    let since_epoch = time
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = u32::try_from(since_epoch.as_secs()).unwrap_or(u32::MAX);
    let stamp = crate::time::format_local_time(secs);
    if technical {
        format!("{stamp},{:09}", since_epoch.subsec_nanos())
    } else {
        stamp[..16].to_string()
    }
}

/// WinRAR's `Details:` container label with its `, solid` / `, volume`
/// annotations.
fn archive_details(rar: &mut ArchiveReader, view: &VolumeView) -> String {
    let first = rar.entries().next();
    let version = first.map(|entry| entry.version());
    let mut details = match version {
        Some(rc) if rc.is_rar13() => "RAR 1.4",
        // The whole legacy RAR 1.5–4.x container reports as one family
        // (`RAR 4`), whatever the member `unp_ver`: verified against UnRAR
        // 6.23, which labels `-ma15`/`-ma2`/`-ma4` archives alike.
        Some(rc) if rc.is_rar15_to40() => "RAR 4",
        Some(ArchiveVersion::V70)
            if first
                .and_then(|entry| entry.dict_size_bytes())
                .is_some_and(|size| size > 4 << 30) =>
        {
            "RAR 7"
        }
        _ => "RAR 5",
    }
    .to_string();
    if rar.is_solid() {
        details.push_str(", solid");
    }
    let has_recovery = rar.recovery_record().ok().flatten().is_some();
    if has_recovery {
        details.push_str(", recovery record");
    }
    if rar.headers_encrypted() {
        details.push_str(", encrypted headers");
    }
    // A set that lost a part still is a volume set: WinRAR keeps the label.
    if view.count > 1 || rar.is_volume_set() {
        let rar5 = matches!(version, Some(rc) if rc.is_rar50_plus());
        if rar5 {
            details.push_str(&format!(", volume {}", view.number));
        } else {
            details.push_str(", volume");
        }
    }
    details
}

/// DOS/Windows attribute flags in WinRAR's `lt` column order: `I` (not
/// content indexed), `A`, `D`, `S`, `H`, `R`.
fn dos_attributes(attrs: u32) -> String {
    let mut chars = [b'.'; 7];
    if attrs & 0x2000 != 0 {
        chars[0] = b'I';
    }
    if attrs & 0x20 != 0 {
        chars[2] = b'A';
    }
    if attrs & 0x10 != 0 {
        chars[3] = b'D';
    }
    if attrs & 0x04 != 0 {
        chars[4] = b'S';
    }
    if attrs & 0x02 != 0 {
        chars[5] = b'H';
    }
    if attrs & 0x01 != 0 {
        chars[6] = b'R';
    }
    String::from_utf8(chars.to_vec()).expect("ascii attribute cells")
}

/// POSIX mode string (`-rw-r--r--`) for Unix-host members.
fn unix_attributes(attrs: u64) -> String {
    // RAR5 stores the mode directly; RAR 1.5–4.x keeps it in the high word.
    let mode = if attrs & 0o170000 != 0 {
        attrs
    } else {
        attrs >> 16
    };
    let mut out = String::with_capacity(10);
    out.push(match mode & 0o170000 {
        0o040000 => 'd',
        0o120000 => 'l',
        0o010000 => 'p',
        0o020000 => 'c',
        0o060000 => 'b',
        _ => '-',
    });
    for (shift, special) in [(6u32, 0o4000u64), (3, 0o2000), (0, 0o1000)] {
        let bits = (mode >> shift) & 7;
        out.push(if bits & 4 != 0 { 'r' } else { '-' });
        out.push(if bits & 2 != 0 { 'w' } else { '-' });
        let exec = bits & 1 != 0;
        let flagged = mode & special != 0;
        out.push(match (exec, flagged) {
            (true, true) if shift == 0 => 't',
            (true, true) => 's',
            (false, true) if shift == 0 => 'T',
            (false, true) => 'S',
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    out
}

fn attributes_cell(entry: &Entry<'_>) -> String {
    let unix_host = if entry.version().is_rar13() {
        false
    } else if entry.version().is_rar15_to40() {
        // Raw RAR4 host table: 3 = Unix, 4 = Mac.
        matches!(entry.host_os_raw(), 3 | 4)
    } else {
        entry.host_os() == 1
    };
    if unix_host {
        unix_attributes(entry.attributes())
    } else {
        dos_attributes(entry.attributes() as u32)
    }
}

/// WinRAR omits `Host OS` for RAR 1.3/1.4 members; legacy members show
/// their raw host (DOS/OS-2/Windows/Unix/Mac).
fn host_os_cell(entry: &Entry<'_>) -> Option<&'static str> {
    if entry.version().is_rar13() {
        return None;
    }
    Some(entry.host_os_name())
}

fn format_byte_count(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    if bytes.is_multiple_of(GIB) {
        format!("{}g", bytes / GIB)
    } else if bytes.is_multiple_of(MIB) {
        format!("{}m", bytes / MIB)
    } else if bytes.is_multiple_of(KIB) {
        format!("{}k", bytes / KIB)
    } else {
        format!("{bytes}")
    }
}

/// Dictionary size for the `-md=` suffix, per container family.
fn dictionary_size(entry: &Entry<'_>) -> Option<String> {
    if entry.is_dir() {
        return None;
    }
    let version = entry.version();
    if version.is_rar13() {
        return Some("64k".to_string());
    }
    if version.is_rar15_to40() {
        // Window-bits field (7 marks a directory, handled above).
        let bits = entry.comp_dict_size();
        if bits > 6 {
            return None;
        }
        return Some(format_byte_count((64 * 1024) << bits));
    }
    let bytes = entry
        .dict_size_bytes()
        .unwrap_or((128 * 1024) << entry.comp_dict_size());
    Some(format_byte_count(bytes))
}

/// WinRAR's `Compression:` cell (`RAR 5.0(v50) -m3 -md=4m`).
fn compression_cell(entry: &Entry<'_>) -> String {
    let version = entry.version();
    let (family, tag) = if version.is_rar13() {
        // WinRAR labels the RAR 1.3/1.4 codec "RAR 5.0(v13)".
        ("RAR 5.0", "v13")
    } else if version.is_rar15_to40() {
        ("RAR 1.5", version.as_str())
    } else if version == ArchiveVersion::V70
        && entry.dict_size_bytes().is_some_and(|size| size > 4 << 30)
    {
        ("RAR 7.0", "v70")
    } else {
        ("RAR 5.0", "v50")
    };
    let mut cell = format!("{family}({tag}) -m{}", entry.method());
    if let Some(dict) = dictionary_size(entry) {
        cell.push_str(" -md=");
        cell.push_str(&dict);
    }
    cell
}

/// The date/time column pair (`YYYY-MM-DD`, `HH:MM`) WinRAR prints;
/// `????-??-??` / `??:??` when the member carries no time.
fn list_stamp(entry: &Entry<'_>) -> (String, String) {
    if !entry.has_mtime() {
        return ("????-??-??".to_string(), "??:??".to_string());
    }
    let stamp = member_stamp(entry);
    (stamp[..10].to_string(), stamp[11..16].to_string())
}

/// Member timestamp in the container's own time convention: RAR5 stores UTC
/// (rendered local), RAR 1.3–4.x stores DOS local time (rendered as-is).
fn member_stamp(entry: &Entry<'_>) -> String {
    member_stamp_at(entry, entry.raw_mtime())
}

/// A member timestamp in the container's own time convention (see
/// [`member_stamp`]); used for `Created:`/`Accessed:` too.
fn member_stamp_at(entry: &Entry<'_>, secs: u32) -> String {
    let version = entry.version();
    if version.is_rar13_to40() {
        crate::time::format_civil_time(secs)
    } else {
        crate::time::format_local_time(secs)
    }
}

/// Member name as WinRAR displays it: separators translated to the platform
/// convention while the stored form stays `/`.
fn display_name(name: &str) -> String {
    if cfg!(windows) {
        name.replace('/', "\\")
    } else {
        name.to_string()
    }
}

/// The name WinRAR prints for a member: the stored name, plus `;version` when
/// the VERSION extra record marks it as an old version (WinRAR `-ver`). The
/// record is what distinguishes an old version from a plain member, so the
/// suffix comes from the header, not from the stored name. Version 0 is the
/// current member (WinRAR writes the record for it too) and prints bare.
fn entry_display_name(entry: &rar_rs::EntryMetadata) -> String {
    match entry.file_version() {
        Some(version) if version > 0 => display_name(&format!("{};{version}", entry.name())),
        _ => display_name(entry.name()),
    }
}

/// Whether a member passes the requested name filter (empty = everything).
pub(crate) fn matches_filter(member: &str, names: &[String]) -> bool {
    names.is_empty()
        || names
            .iter()
            .any(|selector| crate::selector::name_matches(member, selector))
}

/// Bare list (`lb` / `vb`): member names only (of the opened volume).
/// Which service records a listing renders: WinRAR's technical modes show
/// NTFS alternate data streams by default, and its `a` list modifier asks for
/// them on the single-line modes (`la`/`va`/`lba`/`vba`).
#[derive(Clone, Copy, Default, Debug)]
pub struct ServiceListing {
    /// Render NTFS alternate data stream rows.
    pub streams: bool,
    /// Render the trailing `Service: EOF` marker (`lta`/`vta`).
    pub eof_marker: bool,
}

/// The requested member's streams, grouped by owner catalog index.
fn streams_by_owner(
    rar: &ArchiveReader,
    service: ServiceListing,
) -> std::collections::HashMap<usize, Vec<rar_rs::StreamInfo>> {
    let mut by_owner: std::collections::HashMap<usize, Vec<rar_rs::StreamInfo>> =
        std::collections::HashMap::new();
    if service.streams {
        for stream in rar.streams() {
            by_owner.entry(stream.owner_index).or_default().push(stream);
        }
    }
    by_owner
}

/// `RAR 5.0(v50) -m3 -md=128k` for a stream block.
fn stream_compression_cell(stream: &rar_rs::StreamInfo) -> String {
    format!(
        "RAR 5.0(v50) -m{} -md={}",
        stream.method,
        format_byte_count((128 * 1024) << stream.dict_size_log)
    )
}

pub fn list_bare(rar: &ArchiveReader, archive: &str, names: &[String], service: ServiceListing) {
    if listing_quiet() {
        return;
    }
    let view = VolumeView::of(archive);
    let streams = streams_by_owner(rar, service);
    for (index, entry) in rar.entries().enumerate() {
        if !matches_filter(entry.name(), names) || !view.includes(&entry) {
            continue;
        }
        println!("{}", entry_display_name(&entry));
        for stream in streams.get(&index).into_iter().flatten() {
            println!("STM{}", stream.name);
        }
    }
}

/// Standard list (`l`), or the verbose variant with the packed/ratio/CRC
/// columns (`v`), in WinRAR's table shape. On a volume set only the members
/// with data in the opened volume are listed, with per-fragment columns.
pub fn list_entries(
    rar: &mut ArchiveReader,
    archive: &str,
    names: &[String],
    verbose: bool,
    service: ServiceListing,
) {
    if listing_quiet() {
        return;
    }
    let view = VolumeView::of(archive);
    let streams = streams_by_owner(rar, service);
    list_preamble(rar, archive, &view, false);

    let mut total_size = 0u64;
    let mut total_packed = 0u64;
    let mut shown = 0usize;
    let mut row = |entry: &Entry<'_>, position: usize, packed: u64, fragment_crc: Option<u32>| {
        let (date, time) = list_stamp(entry);
        let attrs = attributes_cell(entry);
        let name = entry_display_name(entry);
        if verbose {
            let checksum = if entry.version().is_rar13() {
                if entry.is_dir() {
                    String::new()
                } else {
                    "????????".to_string()
                }
            } else if view.is_final_fragment(entry, position) {
                entry
                    .crc32()
                    .map(|crc| format!("{crc:08X}"))
                    .unwrap_or_default()
            } else {
                fragment_crc
                    .map(|crc| format!("{crc:08X}"))
                    .unwrap_or_default()
            };
            println!(
                "{attrs:>11} {:>10} {:>10} {:>4}  {date} {time}  {checksum:>8}  {name}",
                entry.unpacked_size(),
                packed,
                view.ratio_cell(entry, position, packed),
            );
        } else {
            println!(
                "{attrs:>11} {:>10}  {date} {time}  {name}",
                entry.unpacked_size(),
            );
        }
        if view.starts_here(position) {
            total_size += entry.unpacked_size();
            shown += 1;
        }
        total_packed += packed;
    };

    if verbose {
        println!(" Attributes       Size     Packed Ratio    Date    Time   Checksum  Name");
        println!("----------- ---------- ---------- ----- ---------- -----  --------  ----");
    } else {
        println!(" Attributes       Size     Date    Time   Name");
        println!("----------- ----------  ---------- -----  ----");
    }
    for (index, entry) in rar.entries().enumerate() {
        if !matches_filter(entry.name(), names) || !view.includes(&entry) {
            continue;
        }
        let (position, packed, fragment_crc) = view.fragment(&entry).expect("included above");
        row(&entry, position, packed, fragment_crc);
        // WinRAR's `la`/`va` add one row per stream, after its owner.
        for stream in streams.get(&index).into_iter().flatten() {
            println!(
                "{:>11} {:>10}  {:>10} {:>5}  STM{}",
                ".B", stream.unpacked_size, "", "", stream.name
            );
        }
    }
    // Legacy sets annotate the totals row like WinRAR (`volume N`); RAR5/RAR7
    // leave the cell empty. A set missing a part keeps the annotation, which
    // is why this asks the container rather than the number of files found.
    let legacy = !matches!(rar.family(), rar_rs::detect::ArchiveFamily::Rar5Plus);
    let volume_cell = (legacy && (view.count > 1 || rar.is_volume_set()))
        .then(|| format!("volume {}", view.number));
    let volume_cell = volume_cell.as_deref().unwrap_or("");
    let total_ratio = ratio_percent(total_size, total_packed);
    if verbose {
        println!("----------- ---------- ---------- ----- ---------- -----  --------  ----");
        println!(
            "{:>11} {:>10} {:>10} {:>4}  {volume_cell:<10} {:>5}  {:>8}  {shown}",
            "", total_size, total_packed, total_ratio, "", ""
        );
    } else {
        println!("----------- ----------  ---------- -----  ----");
        println!(
            "{:>11} {:>10}  {volume_cell:<10} {:>5}  {shown}",
            "", total_size, ""
        );
    }
    println!();
}

/// Technical list (`lt` / `vt`): WinRAR's per-member block shape (fragment
/// values when listing one volume of a set).
pub fn list_technical(
    rar: &mut ArchiveReader,
    archive: &str,
    names: &[String],
    service: ServiceListing,
) {
    if listing_quiet() {
        return;
    }
    let view = VolumeView::of(archive);
    let streams = streams_by_owner(rar, service);
    list_preamble(rar, archive, &view, true);
    for (index, entry) in rar.entries().enumerate() {
        if !matches_filter(entry.name(), names) || !view.includes(&entry) {
            continue;
        }
        let (position, packed, fragment_crc) = view.fragment(&entry).expect("included above");
        println!("{:>12}: {}", "Name", entry_display_name(&entry));
        println!("{:>12}: {}", "Type", member_type_cell(&entry));
        if let Some(redirect) = entry.redirect() {
            println!("{:>12}: {}", "Target", redirect.target);
        }
        if !entry.is_dir() {
            println!("{:>12}: {}", "Size", entry.unpacked_size());
            println!("{:>12}: {}", "Packed size", packed);
            println!(
                "{:>12}: {}",
                "Ratio",
                view.ratio_cell(&entry, position, packed)
            );
        }
        if entry.has_mtime() {
            println!(
                "{:>12}: {},{:09}",
                "Modified",
                member_stamp(&entry),
                entry.raw_mtime_ns().unwrap_or(0)
            );
        }
        // WinRAR lists the creation and access times after the modification
        // time when the archive carries them (RAR5 FILE_TIME records and RAR
        // 1.5-4.x extended-time fields alike).
        if let Some((secs, ns)) = entry.raw_ctime() {
            println!(
                "{:>12}: {},{:09}",
                "Created",
                member_stamp_at(&entry, secs as u32),
                ns
            );
        }
        if let Some((secs, ns)) = entry.raw_atime() {
            println!(
                "{:>12}: {},{:09}",
                "Accessed",
                member_stamp_at(&entry, secs as u32),
                ns
            );
        }
        println!("{:>12}: {}", "Attributes", attributes_cell(&entry));
        // RAR 1.5-4.x per-member comment (`rar cf`); WinRAR 4.20 prints it as a
        // `Comment:` line under the member. RAR5 has no such block.
        if let Some(comment) = entry.comment()
            && !comment.is_empty()
        {
            println!("{:>12}: {}", "Comment", String::from_utf8_lossy(comment));
        }
        if !entry.version().is_rar13() {
            let is_final = view.is_final_fragment(&entry, position);
            let label = if is_final { "CRC32" } else { "Pack-CRC32" };
            let crc = if is_final {
                entry.crc32()
            } else {
                fragment_crc
            };
            if let Some(crc) = crc {
                println!("{:>12}: {crc:08X}", label);
            }
        }
        if let Some(host) = host_os_cell(&entry) {
            println!("{:>12}: {host}", "Host OS");
        }
        println!("{:>12}: {}", "Compression", compression_cell(&entry));
        if let Some(version) = entry.file_version().filter(|version| *version > 0) {
            println!("{:>12}: {version}", "File version");
        }
        if entry.comp_solid() && !entry.version().is_rar13() {
            // WinRAR marks chain continuations, with a trailing space after
            // the value.
            println!("{:>12}: solid ", "Flags");
        }
        println!();
        // Technical listings show the member's NTFS streams as their own
        // blocks, like WinRAR's `lt`/`vt`.
        for stream in streams.get(&index).into_iter().flatten() {
            println!("{:>12}: {}", "Name", "STM");
            println!("{:>12}: {}", "Type", "NTFS alternate data stream");
            println!("{:>12}: {}", "Target", stream.name);
            println!("{:>12}: {}", "Size", stream.unpacked_size);
            println!("{:>12}: {}", "Packed size", stream.compressed_size);
            println!(
                "{:>12}: {}",
                "Ratio",
                ratio_percent(stream.unpacked_size, stream.compressed_size)
            );
            println!("{:>12}: {}", "Attributes", ".B");
            if let Some(crc) = stream.crc32 {
                println!("{:>12}: {crc:08X}", "CRC32");
            }
            if let Some(host) = host_os_cell(&entry) {
                println!("{:>12}: {host}", "Host OS");
            }
            println!("{:>12}: {}", "Compression", stream_compression_cell(stream));
            println!();
        }
    }
    if service.eof_marker {
        println!("{:>12}: {}", "Service", "EOF");
        println!();
    }
}

/// WinRAR's `Type:` cell: redirect members carry their link kind, other
/// entries are files or directories.
fn member_type_cell(entry: &Entry<'_>) -> &'static str {
    match entry.redirect().map(|redirect| redirect.kind) {
        Some(rar_rs::RedirectType::UnixSymlink) => "Unix symbolic link",
        Some(rar_rs::RedirectType::WindowsSymlink) => "Windows symbolic link",
        Some(rar_rs::RedirectType::WindowsJunction) => "NTFS junction point",
        Some(rar_rs::RedirectType::Hardlink) => "Hard link",
        Some(rar_rs::RedirectType::FileCopy) => "File copy",
        _ if entry.is_dir() => "Directory",
        _ => "File",
    }
}

/// Expand `@listfiles` and resolve the extraction target. The last argument
/// is the destination when it ends with a path separator and `--dest` was
/// not given; `-op<path>` overrides it and `-ad` appends the archive name.
pub fn extract_names_and_dest(
    names: &[String],
    list_files: Option<&str>,
    dest: Option<&str>,
    output_path: Option<&str>,
    append_dir: Option<&str>,
    archive: &str,
) -> Result<(Vec<String>, std::path::PathBuf), String> {
    let mut names = crate::listfile::expand(names, list_files)?;
    let dest_given = dest.is_some();
    let mut dest = dest.unwrap_or(".").to_string();
    // WinRAR takes the last argument as the destination when it ends with a
    // separator **or** names an existing directory (measured on 6.23:
    // `x a.rar existing-dir` extracts into it; a name that does not exist on
    // disk stays a member mask).
    if !dest_given
        && let Some(last) = names.last()
        && (last
            .chars()
            .next_back()
            .is_some_and(std::path::is_separator)
            || std::path::Path::new(last).is_dir())
    {
        dest = names.pop().expect("checked above");
    }
    let base = output_path.unwrap_or(&dest);
    let mode = crate::output::parse_append_dir(append_dir)?;
    Ok((names, crate::output::extract_dest(base, archive, mode)))
}

/// Verify the whole archive or the selected members. A name matching no
/// member is a hard error.
pub fn verify_members(
    rar: &mut ArchiveReader,
    names: &[String],
    skip_encrypted: bool,
    attr_filter: crate::attrs::AttrFilter,
) -> CliResult<rar_rs::VerificationReport> {
    let mut options = verify_options();
    if rar.entries().next().is_none()
        && let Some(code) = missing_volume_exit(rar)
    {
        return Err(CliError::silent(code));
    }
    if names.is_empty() {
        if skip_encrypted || !attr_filter.is_empty() {
            let ids: Vec<EntryId> = rar
                .entries()
                .filter(|entry| {
                    (!skip_encrypted || !entry.is_encrypted())
                        && attr_filter.keeps(entry.attributes())
                })
                .map(|entry| entry.id())
                .collect();
            if ids.is_empty() {
                crate::info!("No files to extract");
                return Err(CliError::silent(crate::error::EXIT_NO_FILES));
            }
            options = install_progress(rar, Some(&ids), options);
            return rar
                .verify_ids_with(&ids, options)
                .map_err(|e| CliError::from(e).context("test"));
        }
        options = install_progress(rar, None, options);
        return rar
            .verify_with(options)
            .map_err(|e| CliError::from(e).context("test"));
    }
    let ids = crate::selector::select_entries(
        rar.entries()
            .filter(|entry| !entry.is_dir())
            .map(|entry| (entry.id(), entry.metadata().name())),
        names,
    );
    if ids.is_empty() {
        crate::info!("No files to extract");
        return Err(CliError::silent(crate::error::EXIT_NO_FILES));
    }
    let ids: Vec<EntryId> = if skip_encrypted || !attr_filter.is_empty() {
        let kept: Vec<EntryId> = ids
            .into_iter()
            .filter(|id| {
                rar.entries()
                    .find(|entry| entry.id() == *id)
                    .is_none_or(|entry| {
                        (!skip_encrypted || !entry.is_encrypted())
                            && attr_filter.keeps(entry.attributes())
                    })
            })
            .collect();
        if kept.is_empty() {
            crate::info!("No files to extract");
            return Err(CliError::silent(crate::error::EXIT_NO_FILES));
        }
        kept
    } else {
        ids
    };
    options = install_progress(rar, Some(&ids), options);
    rar.verify_ids_with(&ids, options)
        .map_err(|e| CliError::from(e).context("test"))
}

/// Install the WinRAR-format progress callbacks when the display is active.
///
/// The catalog indices used as keys are exactly what the extraction and
/// verification loops pass to the per-member sinks. Directories are excluded:
/// they never produce bytes and would desynchronize the sequential
/// completion matching. `wanted` limits the display to the selected members;
/// `None` means the whole archive.
trait InstallProgress: Sized {
    fn install_progress_sinks(self) -> Self;
}

impl InstallProgress for ExtractOptions {
    fn install_progress_sinks(self) -> Self {
        self.with_progress(|_, total| crate::progress::member_finished(total))
            .with_member_progress(crate::progress::member_bytes)
    }
}

impl InstallProgress for ReadOptions {
    fn install_progress_sinks(self) -> Self {
        self.with_progress(|_, total| crate::progress::member_finished(total))
            .with_member_progress(crate::progress::member_bytes)
    }
}

fn install_progress<T: InstallProgress>(
    rar: &ArchiveReader,
    wanted: Option<&[EntryId]>,
    options: T,
) -> T {
    if !crate::progress::enabled() {
        return options;
    }
    let members: Vec<(usize, String)> = rar
        .entries()
        .enumerate()
        .filter(|(_, entry)| !entry.is_dir())
        .filter(|(_, entry)| wanted.is_none_or(|ids| ids.contains(&entry.id())))
        .map(|(index, entry)| (index, entry.name().to_string()))
        .collect();
    crate::progress::set_members(members);
    // Two signals: `on_member_bytes` paints the in-flight percentages (bytes
    // a decoder actually produced; the library reports it before the member
    // CRC is checked, so it never closes the line), and `on_progress` marks
    // the member as verified so `  OK ` appears only after a successful
    // decode. The library suppresses `on_progress` for members that were
    // skipped or refused, so the sequential completion matching stays
    // aligned with `members`. Either callback forces the serial paths the
    // display needs.
    options.install_progress_sinks()
}

/// Print each failing member and return the exit code scripts expect: the
/// first failure's category (CRC 3, wrong password 11, ...) instead of a
/// generic error, or the fatal code when nothing failed. Both `t`
/// implementations share this; only their summary line differs.
/// Print WinRAR's per-member failure diagnostics and return the exit code.
///
/// Official tools write `<name> - checksum error` (name padded to 21 columns)
/// to **stderr** for every bad member, add a separate `Unexpected end of
/// archive` line when the payload was cut short, and end stdout with
/// `Total errors: <n>` counting the checksum plus the truncation line. The run
/// exits 3 (CRC) even when the underlying library error is a truncated
/// payload. `-inul` suppresses the whole report.
/// The member name and whether the payload was cut short, for the two
/// integrity failures WinRAR reports as `<name> - checksum error`.
pub fn checksum_failure(error: &CliError) -> Option<(String, bool)> {
    let message = error.message();
    // Streaming paths prefix the member name (`<name>: CRC mismatch in
    // <name>: …`), so locate the phrase instead of stripping a prefix.
    if let Some(at) = message.find("CRC mismatch in ") {
        let rest = &message[at + "CRC mismatch in ".len()..];
        return rest
            .split_once(':')
            .map(|(name, _)| (name.to_string(), false));
    }
    if let Some(at) = message.find("packed payload is truncated") {
        // `<name>: packed payload is truncated` (verification and streaming
        // paths differ only in whether `RAR format error: ` precedes it).
        let head = message[..at].trim_end_matches(": ").trim();
        let name = head.rsplit(": ").next().unwrap_or(head);
        return Some((name.to_string(), true));
    }
    None
}

/// The 1-based number WinRAR labels a volume file with: `set.part4.rar` → 4,
/// the old-numbering first volume `set.rar` → 1, `set.r03` → 4 (old numbering
/// starts at `.r00` for the second volume).
fn volume_number_from_name(name: &str) -> Option<usize> {
    let lowered = name.to_ascii_lowercase();
    if let Some(marker) = lowered.find(".part") {
        let digits_start = marker + ".part".len();
        let digits: String = lowered[digits_start..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if !digits.is_empty() {
            return digits.parse().ok();
        }
    }
    if lowered.ends_with(".rar") {
        return Some(1);
    }
    let (_, tail) = lowered.rsplit_once(".r")?;
    if tail.len() == 2 && tail.bytes().all(|byte| byte.is_ascii_digit()) {
        return tail.parse::<usize>().ok().map(|index| index + 2);
    }
    None
}

/// The next part WinRAR would open when the set the user named ends after its
/// first volume and no member could be read.
///
/// `discover_volumes` stops at the first gap, so a single discovered path with
/// a `.part<number>.` spelling means every later part is absent. Some of them
/// may have been deleted (`Cannot find volume vol.part2.rar`, exit 6).
fn missing_volume_after(first: &std::path::Path) -> Option<std::path::PathBuf> {
    let name = first.file_name()?.to_str()?;
    let lowered = name.to_ascii_lowercase();
    let marker = lowered.find(".part")?;
    let digits_start = marker + ".part".len();
    let digits_len = lowered[digits_start..]
        .bytes()
        .take_while(u8::is_ascii_digit)
        .count();
    if digits_len == 0 {
        return None;
    }
    let number: u64 = name[digits_start..digits_start + digits_len].parse().ok()?;
    let width = digits_len;
    let extension = &name[digits_start + digits_len..];
    if !extension.starts_with('.') {
        return None;
    }
    let next = format!(
        "{}{:0width$}{}",
        &name[..digits_start],
        number + 1,
        extension,
        width = width
    );
    Some(first.with_file_name(next))
}

/// `.rev` recovery volumes that belong to the set whose first data volume is
/// `first`, sorted by name. A rebuild regenerates the same number of parity
/// volumes, so the count is all the rebuild needs (the percent that produced
/// them is not recoverable from the files).
#[allow(dead_code)]
pub(crate) fn recovery_volumes_of(first: &std::path::Path) -> Vec<std::path::PathBuf> {
    let Some(name) = first.file_name().and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    let parent = first
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let base = name
        .split_once(".part")
        .map(|(base, _)| base)
        .or_else(|| name.strip_suffix(".rar"))
        .unwrap_or(name);
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut volumes: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| rar_rs::internal::rev_name_belongs_to_set(parent, base, name))
        })
        .collect();
    volumes.sort();
    volumes
}

/// The part a set still needs, if it is not on disk: discovery stops at the
/// first gap, so a set that lost its *last* file reports every present part and
/// the hole is after them (official names that part: `part5` for a five-part
/// set whose last file was deleted).
fn missing_volume_after_set(path: &Path) -> Option<std::path::PathBuf> {
    let discovered = rar_rs::discover_volumes(path);
    let expected = missing_volume_after(discovered.last()?)?;
    (!expected.exists()).then_some(expected)
}

/// `p` on a set that lost a volume: stream what the present volumes still hold
/// and then report the missing part, matching the official tools' partial
/// output. The strict catalog refused the set, so the caller's reader came from
/// a salvage scan: it carries the truncated member with the chunks of every
/// present volume (RAR4 and RAR5 both publish it), which is exactly the prefix
/// official tools put on stdout before complaining.
fn print_missing_volume_prefix(
    rar: &mut ArchiveReader,
    expected: &Path,
    files: &[String],
    max_dict_size: Option<u64>,
) -> CliResult<()> {
    let options = stdout_read_options(max_dict_size);
    let wanted: Vec<_> = crate::selector::select_entries(
        rar.entries()
            .filter(|entry| !entry.is_dir())
            .map(|entry| (entry.id(), entry.metadata().name())),
        files,
    );
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut last_name = String::new();
    for id in wanted {
        let name = rar
            .entry(id)
            .map_err(|error| CliError::from(error).context("resolve archive member"))?
            .name()
            .to_string();
        last_name = name.clone();
        if rar
            .copy_entry_to_with(id, &mut out, options.clone())
            .is_err()
        {
            // The salvaged catalog stops exactly where the missing volume
            // begins; that is the report below, not an error for the caller
            // to re-wrap. What the present volumes produced still belongs on
            // stdout, and the buffered writer would drop it on the way out.
            let _ = out.flush();
            break;
        }
    }
    let _ = out.flush();
    let member = if last_name.is_empty() {
        rar.entries()
            .next()
            .map(|entry| entry.name().to_string())
            .unwrap_or_default()
    } else {
        last_name
    };
    start_diagnostics();
    // The volume line does not depend on knowing the member: an archive whose
    // present volumes end inside a member may still carry no entry, and
    // reporting nothing at all would look like success.
    if !member.is_empty() {
        crate::progress::abandon_member(&member);
    }
    crate::conout::print_stderr(format_args!(
        "Cannot find volume {}     \r\n",
        expected.display()
    ));
    if !member.is_empty() {
        crate::conout::print_stderr(format_args!("{member:<21}- checksum error\r\n"));
        crate::info!("Total errors: 2");
    }
    Err(CliError::silent(crate::error::EXIT_OPEN))
}

pub fn missing_volume_exit(rar: &ArchiveReader) -> Option<i32> {
    if !rar.entries().next().is_none() {
        return None;
    }
    let discovered = rar_rs::discover_volumes(rar.path());
    let expected = missing_volume_after(discovered.last()?)?;
    if expected.exists() {
        return None;
    }
    // The strict catalog is empty when the set ends mid-volume, but the
    // first volume still carries the member header. Official tools name the
    // member that continues into the missing part, so salvage a catalog just
    // to recover it.
    let name = rar
        .entries()
        .next()
        .map(|entry| entry.name().to_string())
        .or_else(|| {
            open_reader_quick(rar.path(), None).ok().and_then(|reader| {
                reader
                    .entries()
                    .next()
                    .map(|entry| entry.name().to_string())
            })
        });
    if !crate::output::silent() {
        if let Some(name) = name.as_deref() {
            crate::progress::abandon_member(name);
        }
        start_diagnostics();
        crate::conout::print_stderr(format_args!(
            "Cannot find volume {}     \r\n",
            expected.display()
        ));
        if let Some(name) = name {
            crate::conout::print_stderr(format_args!("{name:<21}- checksum error\r\n"));
            crate::info!("Total errors: 2");
        }
    }
    Some(crate::error::EXIT_OPEN)
}

/// One blank line separates the diagnostics from whatever was printed before
/// (a progress block, `p` payload); official tools emit it once per run, not
/// once per archive when a mask matches several.
pub fn start_diagnostics() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static STARTED: AtomicBool = AtomicBool::new(false);
    if !STARTED.swap(true, Ordering::Relaxed)
        && !crate::output::silent()
        && (!crate::progress::enabled() || !crate::progress::any_member_started())
    {
        crate::conout::print_stderr(format_args!("\r\n"));
    }
}

pub fn report_member_failures<'a>(
    failures: impl Iterator<Item = (String, &'a rar_rs::RarError)>,
) -> i32 {
    let mut errors = 0usize;
    let mut code = crate::error::EXIT_FATAL;
    if failures.size_hint().0 > 0 || failures.size_hint().1.is_none() {
        start_diagnostics();
    }
    for (name, error) in failures {
        let text = error.to_string();
        let truncated = text.contains("truncated");
        if errors == 0 {
            code = match error.code() {
                rar_rs::ErrorCode::CrcMismatch
                | rar_rs::ErrorCode::HashMismatch
                | rar_rs::ErrorCode::Format
                | rar_rs::ErrorCode::Io => crate::error::EXIT_CRC,
                other => crate::error::exit_code_for(other),
            };
        }
        if !crate::output::silent() {
            if matches!(
                error.code(),
                rar_rs::ErrorCode::WrongPassword | rar_rs::ErrorCode::Encrypted
            ) && text.to_ascii_lowercase().contains("password")
            {
                crate::conout::print_stderr(format_args!("Incorrect password for {name}\r\n"));
            } else {
                crate::conout::print_stderr(format_args!("{name:<21}- checksum error\r\n"));
            }
        }
        errors += 1;
        if matches!(error.code(), rar_rs::ErrorCode::WrongPassword) {
            code = crate::error::EXIT_WRONG_PASSWORD;
        }
        if truncated {
            if !crate::output::silent() {
                crate::conout::print_stderr(format_args!("Unexpected end of archive\r\n"));
            }
            errors += 1;
        }
    }
    crate::info!("Total errors: {errors}");
    code
}

/// `t` on a verification report (see [`report_member_failures`]).
pub fn test_failure_exit_code(rar: &ArchiveReader, report: &rar_rs::VerificationReport) -> i32 {
    report_member_failures(report.failures().iter().map(|failure| {
        let name = rar
            .entry(failure.entry_id())
            .map(|entry| entry.name().to_string())
            .unwrap_or_else(|_| "<unknown>".to_string());
        (name, failure.error())
    }))
}

/// Verification streams every member to a sink, so the in-memory size caps
/// guarding the materializing read API do not apply (official `Rar.exe t`
/// tests members of any size). The dictionary cap stays: it bounds decoder
/// memory.
pub(crate) fn verify_options() -> ReadOptions {
    ReadOptions::new().unlimited_unpacked_bytes()
}

/// Options for `p`/`x -so`: a size cap would only truncate what the caller
/// asked to see, and a cut member's readable prefix still belongs on stdout —
/// official Rar streams it and then reports. Only the volume-cut case differs;
/// nothing is left on disk.
fn stdout_read_options(max_dict_size: Option<u64>) -> ReadOptions {
    ReadOptions::new()
        .unlimited_unpacked_bytes()
        .max_dict_size(max_dict_size.or(Some(ReadOptions::DEFAULT_MAX_DICT_SIZE)))
        .allow_truncated(true)
}

/// Extraction size guards: reject a member (or a whole run) whose declared
/// uncompressed size exceeds the given byte count. Disk extraction is
/// otherwise unbounded like WinRAR/UnRAR, which is the right default for a
/// desktop archiver but leaves a decompression bomb free to fill the disk;
/// these switches let an untrusted archive be handled with a ceiling.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExtractLimits {
    /// Largest declared size of a single member (`None` = unlimited).
    pub max_unpacked_bytes: Option<u64>,
    /// Largest total declared size across the run (`None` = unlimited).
    pub max_total_unpacked_bytes: Option<u64>,
}

impl ExtractLimits {
    /// Refuse any limit that no member could ever satisfy, so a mistyped
    /// guard fails the command instead of silently extracting nothing.
    pub fn validate(self) -> Result<Self, String> {
        if let Some(limit) = self.max_total_unpacked_bytes
            && let Some(per_file) = self.max_unpacked_bytes
            && per_file > limit
        {
            return Err(format!(
                "--max-unpacked ({per_file}) is larger than --max-total-unpacked ({limit})"
            ));
        }
        for (name, limit) in [
            ("--max-unpacked", self.max_unpacked_bytes),
            ("--max-total-unpacked", self.max_total_unpacked_bytes),
        ] {
            if limit == Some(0) {
                return Err(format!("{name} must be greater than zero"));
            }
        }
        Ok(self)
    }
}

/// How `-ver[n]` selects members carrying a VERSION extra record.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub enum VersionSelection {
    /// Only the current version; older ones are silently left alone
    /// (WinRAR's default).
    #[default]
    Current,
    /// Every version, written as `name;N` (`-ver` without a number).
    All,
    /// Only this version, written under the plain name (`-verN`).
    Only(u64),
}

/// One extraction request: the four `x`/`e` arms of both binaries build this
/// value and hand it to [`extract`], so the flag-to-options assembly for
/// disk extraction has one owner.
// Deliberately not `Default`: every field is assembled from CLI switches, and
// the one literal that ended in `..Default::default()` silently zeroed the
// `-x`/`-n` masks when the extract request forgot to fill them (the switch
// worked, the filter ran, and the masks were empty). Exhaustive literals turn
// a forgotten field into a compile error at every construction site instead.
pub struct ExtractRequest {
    /// Members to extract (empty = every entry).
    pub names: Vec<String>,
    /// `-n<mask>` / `-n@<list>` masks: keep only members matching one.
    pub include_masks: Vec<String>,
    /// `-x<mask>` / `-x@<list>` masks: drop members matching one.
    pub exclude_masks: Vec<String>,
    /// Skip encrypted members instead of stopping at them (`-mes`).
    pub skip_encrypted: bool,
    /// `-e[+]<attr>` masks over stored attributes.
    pub attr_filter: crate::attrs::AttrFilter,
    /// `-ai`: leave filesystem attributes alone instead of restoring them.
    pub ignore_attributes: bool,
    /// Destination directory (unused by the stdout mode).
    pub dest: PathBuf,
    /// Flat extraction (basename only, like `e`).
    pub flat: bool,
    /// Write the selected members to stdout (like `-so`) instead of files.
    pub stdout: bool,
    /// Extraction worker count (like `-mt<N>`).
    pub threads: Option<usize>,
    /// Raised dictionary cap (like `-mdx<N>`).
    pub max_dict_size: Option<u64>,
    /// Guard on the uncompressed size of a single member
    /// (`--max-unpacked`); `None` = unbounded, like WinRAR/UnRAR.
    pub max_unpacked_bytes: Option<u64>,
    /// Guard on the total uncompressed size of the run
    /// (`--max-total-unpacked`); `None` = unbounded.
    pub max_total_unpacked_bytes: Option<u64>,
    /// Mark of the Web propagation (like `-om`).
    pub mark_web: Option<rar_rs::MarkOfTheWeb>,
    /// Overwrite policy (like `-o+` / `-o-`).
    pub overwrite: Option<String>,
    /// `-y`: overwrite instead of skip when no explicit `-o` was given.
    pub assume_yes: bool,
    /// An explicit `-o-` chose the overwrite policy. A run that writes
    /// nothing because `-o-` skipped every member is a success; one narrowed
    /// to nothing by `-f`/`-u` is the official "No files to extract" (10).
    pub explicit_overwrite_never: bool,
    /// Rename an existing destination instead of overwriting (like `-or`).
    pub auto_rename: bool,
    /// Freshen (`-f`): replace only existing, older destinations.
    pub freshen: bool,
    /// Update (`-u`): like freshen, but extract missing destinations too.
    pub update: bool,
    /// Keep partially extracted files on decode failure (like `-kb`).
    pub keep_broken: bool,
    /// Restore the modification time from the header (WinRAR's default;
    /// `-ts-`/`-tsm-` clear it).
    pub set_mtime: bool,
    /// Skip link/copy redirect members (like `-ol-`).
    pub skip_links: bool,
    /// Extract links with dangerous targets as-is (like `-ola`).
    pub allow_unsafe_links: bool,
    /// Restore the creation time from FILE_TIME records (like `-tsc`).
    pub set_creation_time: bool,
    /// Restore the last-access time from FILE_TIME records (like `-tsa`).
    pub set_access_time: bool,
    /// Quiet mode (`-idq`) answers prompts with Yes instead of keeping the
    /// non-interactive default. `rar` does — measured, it replaces an existing
    /// file without asking — while `unrar` keeps asking (measured, it still
    /// prints its replacement prompt under `-idq`).
    pub quiet_answers_yes: bool,
    /// `-ver[n]` selection policy (see [`VersionSelection`]).
    pub version: VersionSelection,
    /// `-oni`: keep Windows-hostile member names as written.
    pub allow_names: bool,
    /// `-ap<path>` on extraction: remove the prefix from member names when
    /// deriving destination paths (WinRAR: "path is removed from file
    /// names").
    pub strip_path_prefix: Option<String>,
}

impl ExtractRequest {
    /// The library options for this request. Disk extraction is fully
    /// streaming, so no size cap is needed to keep memory bounded (matching
    /// UnRAR and WinRAR, which extract members of any size); the dictionary
    /// cap stays, because it bounds decoder memory and WinRAR itself refuses
    /// dictionaries over 4 GiB unless `-mdx` raises it. The two
    /// `--max-*-unpacked` guards are opt-in ceilings on *disk* growth —
    /// absent them, a decompression bomb is unconstrained.
    fn options(&self) -> ExtractOptions {
        let mut options = ExtractOptions::new()
            .path_layout(if self.flat {
                rar_rs::PathLayout::Flat
            } else {
                rar_rs::PathLayout::Preserve
            })
            .max_unpacked_bytes(self.max_unpacked_bytes)
            .max_total_unpacked_bytes(self.max_total_unpacked_bytes)
            .max_dict_size(
                self.max_dict_size
                    .or(Some(ExtractOptions::DEFAULT_MAX_DICT_SIZE)),
            )
            .mark_web(self.mark_web.clone())
            .keep_broken(self.keep_broken)
            .set_mtime(self.set_mtime)
            .set_creation_time(self.set_creation_time)
            .set_access_time(self.set_access_time)
            .skip_links(self.skip_links)
            .allow_unsafe_links(self.allow_unsafe_links)
            .ignore_attributes(self.ignore_attributes)
            .allow_incompatible_names(self.allow_names)
            .file_version_suffix(
                matches!(self.version, VersionSelection::All)
                    || self
                        .names
                        .iter()
                        .any(|name| split_version_selector(name).is_some()),
            )
            .strip_path_prefix(self.strip_path_prefix.clone());
        // `-mt<N>`: scoped to this extraction, like the writer's.
        if let Some(threads) = self.threads {
            options = options.thread_count(rar_rs::ThreadCount::from(threads));
        }
        // `-f`/`-u` decide overwrites by timestamp themselves; without them
        // the non-interactive default is skip-except-`-y`. An explicit `-o-`
        // still wins.
        let policy = if (self.freshen || self.update) && self.overwrite.as_deref() != Some("never")
        {
            if self.update {
                rar_rs::ExistingFilePolicy::Update
            } else {
                rar_rs::ExistingFilePolicy::Freshen
            }
        } else if self.auto_rename {
            rar_rs::ExistingFilePolicy::Rename
        } else if output::skip_existing(self.overwrite.as_deref(), self.assume_yes, false) {
            rar_rs::ExistingFilePolicy::Skip
        } else {
            rar_rs::ExistingFilePolicy::Overwrite
        };
        options = options.existing_files(policy);
        options
    }

    /// Whether the interactive prompt owns the overwrite decision: only in
    /// the default mode, with no explicit `-y` / `-o±` / `-or` and no
    /// timestamp mode (`-f` / `-u`) deciding instead.
    fn wants_prompt(&self) -> bool {
        !self.freshen
            && !self.update
            && !self.assume_yes
            && !self.auto_rename
            && self.overwrite.is_none()
    }
}

/// Run one extraction request: install the thread budget and Mark of the
/// Web, then either stream the selected members to stdout or extract them to
/// disk. The report is `None` for the stdout mode (nothing lands on disk).
pub fn extract(
    rar: &mut ArchiveReader,
    request: &ExtractRequest,
) -> CliResult<Option<ExtractionReport>> {
    if request.stdout {
        extract_to_stdout(rar, &request.names, request.max_dict_size)?;
        return Ok(None);
    }
    let mut options = request.options();
    if request.wants_prompt() {
        if output::quiet() && request.quiet_answers_yes {
            // `rar -idq` answers its prompts with Yes: an existing destination
            // is replaced without asking.
            options = options.existing_files(rar_rs::ExistingFilePolicy::Overwrite);
        } else if output::interactive() {
            // WinRAR's console mode: ask about every existing destination. The
            // callback carries the "All" state for this run.
            let all = std::sync::Arc::new(output::OverwriteAllState::new(0));
            options = options.existing_files(rar_rs::ExistingFilePolicy::Ask(std::sync::Arc::new(
                move |path: &std::path::Path| output::prompt_overwrite(path, &all),
            )));
        } else {
            // No console and no `-y`/`-o+`: WinRAR prints the question and
            // then dies on the unanswerable read; we skip instead, so a
            // script never replaces a file it did not ask about (`-o+`
            // clears skipping and keeps overwriting).
            options = options.existing_files(rar_rs::ExistingFilePolicy::Skip);
        }
    }
    let report = extract_members(rar, request, options)?;
    Ok(Some(report))
}

/// Whether `-ver[n]` selects this entry: version 0 / no VERSION record is the
/// current member, which every mode keeps.
fn version_allowed(entry: &rar_rs::EntryMetadata, version: VersionSelection) -> bool {
    let file_version = entry.file_version().unwrap_or(0);
    match version {
        VersionSelection::Current => file_version == 0,
        VersionSelection::All => true,
        VersionSelection::Only(n) => file_version == n,
    }
}

/// Split a `name;N` selector (WinRAR's explicit file-version selection) into
/// its stored name and version; other selectors are returned as-is.
fn split_version_selector(name: &str) -> Option<(&str, u64)> {
    let (base, version) = name.rsplit_once(';')?;
    version.parse::<u64>().ok().map(|version| (base, version))
}

/// Extract the whole archive, or only the members whose stored path, mask or
/// directory prefix matches one of `names` (see [`crate::selector`]), using
/// the same options. Directory entries are selected too, so selecting a
/// stored directory also materializes an empty one. The writer's own report
/// says which files were written and which the skip-existing policy left
/// untouched (the `Skipping` lines print from it); "written" counts files and
/// created links, not directories or `-ol-` links. A name matching nothing is
/// a hard error, so a mistyped selector is never silently swallowed or
/// treated as a destination directory.
/// An archive read from stdin (`-si` on `x`/`e`/`t`), spooled to a temporary
/// file because the reader needs a seekable source. The temporary file is
/// removed on drop.
pub(crate) struct StdinArchive {
    path: std::path::PathBuf,
}

impl StdinArchive {
    /// Copy stdin to a uniquely named temporary file.
    pub(crate) fn read() -> CliResult<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path =
            std::env::temp_dir().join(format!("rar-rs-stdin-{}-{nanos}.rar", std::process::id()));
        let copy = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&path)?;
            std::io::copy(&mut std::io::stdin().lock(), &mut file)?;
            file.sync_all()
        })();
        if let Err(error) = copy {
            let _ = std::fs::remove_file(&path);
            return Err(crate::error::CliError::with_code(
                format!("read stdin: {error}"),
                crate::error::EXIT_BAD_COMMAND,
            ));
        }
        Ok(Self { path })
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for StdinArchive {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn extract_members(
    rar: &mut ArchiveReader,
    request: &ExtractRequest,
    mut options: ExtractOptions,
) -> CliResult<ExtractionReport> {
    let (names, include_masks, exclude_masks) = (
        &request.names[..],
        &request.include_masks[..],
        &request.exclude_masks[..],
    );
    let (dest, version, explicit_overwrite_never) = (
        &request.dest,
        request.version,
        request.explicit_overwrite_never,
    );
    let wanted: Vec<EntryId> = if names.is_empty() {
        rar.entries()
            .filter(|entry| version_allowed(entry, version))
            .map(|entry| entry.id())
            .collect()
    } else {
        // `name;N` selects one version explicitly; the rest go through the
        // shared selector with the version policy applied, so `f.txt` does
        // not drag an old `f.txt;1` along on a default extraction.
        let mut plain: Vec<String> = Vec::new();
        let mut explicit: Vec<(&str, u64)> = Vec::new();
        for name in names {
            match split_version_selector(name) {
                Some((base, version)) => explicit.push((base, version)),
                None => plain.push(name.clone()),
            }
        }
        let mut wanted = Vec::new();
        if !plain.is_empty() {
            wanted.extend(crate::selector::select_entries(
                rar.entries()
                    .filter(|entry| version_allowed(entry, version))
                    .map(|entry| (entry.id(), entry.metadata().name())),
                &plain,
            ));
        }
        for (base, version) in explicit {
            for entry in rar.entries() {
                if entry.name() == base && entry.file_version().unwrap_or(0) == version {
                    wanted.push(entry.id());
                }
            }
        }
        wanted.dedup();
        if wanted.is_empty() {
            crate::info!("No files to extract");
            return Err(CliError::silent(crate::error::EXIT_NO_FILES));
        }
        wanted
    };

    // `-ap<prefix>`: once the switch is present, official UnRAR and Rar match
    // NO command-line mask at all — `x -apsrc <anything>` prints "No files to
    // extract" and exits 10 on 7.23, including the Rar.txt `DOCS\ENG\*.*`
    // example. The `-n`/`-x` switch masks keep matching the unstripped names.
    if request.strip_path_prefix.is_some() && !names.is_empty() {
        crate::info!("No files to extract");
        return Err(CliError::silent(crate::error::EXIT_NO_FILES));
    }

    // `-n` / `-x` and their `@list` forms filter the *selected* members by the
    // path as stored, which is what WinRAR does; before this every mask was
    // ignored on extraction (verified against 7.23).
    let wanted: Vec<EntryId> =
        if include_masks.is_empty() && exclude_masks.is_empty() && request.attr_filter.is_empty() {
            wanted
        } else {
            let mut kept = Vec::with_capacity(wanted.len());
            for id in wanted {
                let Some(entry) = rar.entries().find(|entry| entry.id() == id) else {
                    continue;
                };
                if crate::name_policy::member_matches(
                    entry.metadata().name(),
                    include_masks,
                    exclude_masks,
                ) && request.attr_filter.keeps(entry.attributes())
                {
                    kept.push(id);
                }
            }
            // Filtering every selected member away is "No files to extract" (10),
            // exactly like a command-line mask that matched nothing (`x -nd1`
            // measured against 7.23; UnRAR and Rar agree). An explicit `-o-`
            // stays a success.
            if kept.is_empty() && !explicit_overwrite_never {
                crate::info!("No files to extract");
                return Err(CliError::silent(crate::error::EXIT_NO_FILES));
            }
            kept
        };

    // `-mes`: encrypted members are skipped, not fatal. The filter runs after
    // name/mask selection so an all-encrypted selection is "No files to
    // extract" (10), like official Rar on both `x` and `t`.
    let wanted: Vec<EntryId> = if request.skip_encrypted {
        let kept: Vec<EntryId> = wanted
            .into_iter()
            .filter(|id| {
                rar.entries()
                    .find(|entry| entry.id() == *id)
                    .is_none_or(|entry| !entry.is_encrypted())
            })
            .collect();
        if kept.is_empty() {
            crate::info!("No files to extract");
            return Err(CliError::silent(crate::error::EXIT_NO_FILES));
        }
        kept
    } else {
        wanted
    };

    if wanted.is_empty()
        && rar.entries().next().is_none()
        && let Some(code) = missing_volume_exit(rar)
    {
        return Err(CliError::silent(code));
    }

    options = install_progress(rar, Some(&wanted), options);
    let report = rar
        .extract_ids_with(&wanted, dest, options)
        .map_err(CliError::from)?;
    // WinRAR warns on stderr for every reserved device name it corrects, and
    // `-idq` does not suppress it.
    for _ in report.corrected() {
        eprintln!("WARNING: Attempting to correct the invalid file or directory name");
    }
    // WinRAR reports an overwrite decision only through its prompt: a
    // skipped member prints nothing (measured with `-o-`, and with an
    // interactive `n` on a console).
    for path in report.refused() {
        crate::info!(
            "Skipping the potentially unsafe {} link",
            display_name(&path.to_string_lossy())
        );
    }
    Ok(report)
}

/// WinRAR's exit for a completed disk extraction: a link refused because its
/// target escapes the destination is a *warning*, exit 1, even though the
/// rest of the archive extracted (`UnRAR` prints its `Skipping the potentially
/// unsafe ... link` line and returns 1). Ordinary `-o-` skips are not a
/// warning — they still exit 0, like WinRAR — and the "every member skipped"
/// case is exit 10, reported by the callers themselves.
pub fn refused_link_exit(report: &ExtractionReport) -> CliResult<()> {
    if report.refused_count() > 0 {
        return Err(CliError::silent(crate::error::EXIT_WARNING));
    }
    Ok(())
}

/// Expand an archive-name mask against the filesystem (official `x a*.rar`
/// extracts every matching archive). The literal parent directory plus a
/// filename mask via the shared matcher; results are sorted, files only.
/// A volume set whose first volume is also in the list is represented by
/// that first volume alone — official `x set.part*.rar` extracts the set
/// exactly once (measured against 7.23).
pub fn expand_archive_mask(archive: &str) -> Vec<String> {
    if !archive.contains('*') && !archive.contains('?') {
        return vec![archive.to_string()];
    }
    let normalized = archive.replace('\\', "/");
    let (parent, mask) = match normalized.rfind('/') {
        Some(index) => (&normalized[..index], &normalized[index + 1..]),
        None => (".", normalized.as_str()),
    };
    let mut matches: Vec<String> = std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().map(|t| t.is_file()).unwrap_or(false))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| crate::selector::mask_match(mask, name))
        .map(|name| {
            if parent == "." {
                name
            } else {
                format!("{parent}/{name}")
            }
        })
        .collect();
    matches.sort();
    // Compare as `Path`s, not as strings: `matches` is built with `/` above,
    // while `discover_volumes` returns a `PathBuf` whose display form uses the
    // native separator (`sub\set.part1.rar` on Windows). A string set made
    // every prefixed mask lose the dedup and reprocess each volume.
    let expanded: std::collections::HashSet<std::path::PathBuf> =
        matches.iter().map(std::path::PathBuf::from).collect();
    matches
        .into_iter()
        .filter(|archive| {
            let volumes = rar_rs::discover_volumes(std::path::Path::new(archive));
            match volumes.first() {
                Some(first) => {
                    first.as_path() == std::path::Path::new(archive)
                        || !expanded.contains(first.as_path())
                }
                None => true,
            }
        })
        .collect()
}

/// Whether the current command expands to more than one archive.
pub static MULTI_ARCHIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Run an archive-taking command once per expansion of an archive-name mask.
/// Official `x/t/p a*.rar` process every matching archive in one run: the
/// good ones carry on past a bad one (`ERROR: Bad archive <name>` + "Total
/// errors: 1" is printed per bad archive) and the run ends with the first
/// error's code. A mask matching no archive is "No files to extract" (10).
pub fn for_each_matched_archive<F>(spec: &str, mut op: F) -> CliResult<()>
where
    F: FnMut(&str) -> CliResult<()>,
{
    let archives = expand_archive_mask(spec);
    let masked = archives.len() > 1 || spec.contains(['*', '?']);
    MULTI_ARCHIVE.store(masked, std::sync::atomic::Ordering::Relaxed);
    if masked {
        crate::progress::banner();
    }
    if archives.is_empty() {
        return Err(CliError::silent(crate::error::EXIT_NO_FILES));
    }
    let mut first_error: Option<CliError> = None;
    let mut errors = 0usize;
    let mut any_opened = false;
    // A later archive whose members all exist (the default skip-existing) or
    // whose members the -f/-u masks filtered away reports "no files" — in a
    // multi-archive run that is not fatal: official carries on with the
    // remaining archives (the -o+ run over them exits 0, measured). The run
    // ends 10 only when EVERY archive came up empty.
    let mut any_extracted = false;
    for archive in &archives {
        match op(archive) {
            Ok(()) => {
                any_extracted = true;
                any_opened = true;
            }
            Err(e) if e.exit_code() == crate::error::EXIT_NO_FILES => {
                // The all-skipped variant carries an empty message and was
                // already reported ("No files to extract") by the op; a
                // member-mask no-match has a real message and prints here.
                if !e.message().is_empty() && !crate::output::silent() {
                    eprintln!("ERROR: {e}");
                }
            }
            Err(e) => {
                if !e.message().is_empty() && !crate::output::silent() {
                    eprintln!("ERROR: {e}");
                }
                if e.exit_code() == crate::error::EXIT_BAD_ARCHIVE
                    && e.message().starts_with("Bad archive ")
                {
                    errors += 1;
                } else {
                    any_opened = true;
                }
                first_error.get_or_insert(CliError::silent(e.exit_code()));
            }
        }
    }
    if masked && errors > 0 {
        if any_opened {
            crate::info!("Total errors: {errors}");
        } else {
            crate::info!("No files to extract");
        }
    }
    match first_error {
        Some(e) => Err(e),
        None if any_extracted => Ok(()),
        None => Err(CliError::silent(crate::error::EXIT_NO_FILES)),
    }
}

/// The listing commands (`l`/`lb`/`lt`/`v`/`vb`/`vt`) with an archive-name
/// mask: a bad archive in the mask is reported on stderr but never reaches
/// the exit code — official `l a*.rar` with a corrupt archive among the
/// matches lists the good ones and exits 0, and so does `l <corrupt>.rar`
/// alone ("..x.rar is not RAR archive", measured against 7.23). A mask that
/// matches nothing is an empty listing and also exits 0 (measured 6.23/7.23);
/// a *literal* missing archive keeps exit 10. Every other error keeps its
/// code: a damaged member's listing is 3 (both pinned by the suite).
pub fn for_each_matched_archive_lenient<F>(spec: &str, mut op: F) -> CliResult<()>
where
    F: FnMut(&str) -> CliResult<()>,
{
    let archives = expand_archive_mask(spec);
    if archives.is_empty() {
        return Ok(());
    }
    for archive in &archives {
        if let Err(e) = op(archive) {
            if e.exit_code() == crate::error::EXIT_BAD_ARCHIVE {
                if !e.message().is_empty() && !crate::output::silent() {
                    eprintln!("ERROR: {e}");
                }
            } else {
                return Err(e);
            }
        }
    }
    Ok(())
}

/// A plain-overwrite run whose destination name was occupied by a directory:
/// official Rar/UnRAR print `Cannot create <name>` per member, keep going
/// with the rest, and end the run with the create-error code 9 (measured
/// against 7.23).
pub fn create_refused_exit(report: &ExtractionReport) -> CliResult<()> {
    for path in report.create_refused() {
        crate::info!("Cannot create {}", display_name(&path.to_string_lossy()));
    }
    if report.create_refused_count() > 0 {
        return Err(CliError::silent(crate::error::EXIT_CREATE));
    }
    Ok(())
}

/// Members whose literal name the host rejected (invalid characters like
/// `*`): official Rar/UnRAR print `Cannot create <name>`, correct every
/// invalid character to `_`, extract under the corrected name, and end the
/// run with the create-error code 9 (measured against 7.23). The member
/// itself was extracted.
pub fn create_corrected_exit(report: &ExtractionReport) -> CliResult<()> {
    for name in report.create_corrected() {
        crate::info!("Cannot create {}", display_name(name));
        crate::info!("WARNING: Attempting to correct the invalid file or directory name");
    }
    if report.create_corrected_count() > 0 {
        return Err(CliError::silent(crate::error::EXIT_CREATE));
    }
    Ok(())
}

/// Extract every file member to stdout, concatenated (`-so`), for piping.
/// Informational messages are suppressed by the caller so the stream stays
/// clean.
fn extract_to_stdout(
    rar: &mut ArchiveReader,
    names: &[String],
    max_dict_size: Option<u64>,
) -> CliResult<()> {
    let wanted = crate::selector::select_entries(
        rar.entries()
            .filter(|entry| !entry.is_dir())
            .map(|entry| (entry.id(), entry.metadata().name())),
        names,
    );
    if wanted.is_empty() && !names.is_empty() {
        // `x -so` keeps stdout empty for payload consumers.
        return Err(CliError::silent(crate::error::EXIT_NO_FILES));
    }

    let options = stdout_read_options(max_dict_size);
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for id in wanted {
        let name = rar
            .entry(id)
            .map_err(|error| CliError::from(error).context("resolve archive member"))?
            .name()
            .to_string();
        rar.copy_entry_to_with(id, &mut out, options.clone())
            .map_err(|error| CliError::from(error).context(format!("read {name}")))?;
    }
    out.flush().map_err(CliError::from)
}

/// Print the selected members -- every file member when `files` is empty --
/// to stdout in archive order (`p`). The selectors follow the shared
/// member-selection rules (stored path, mask or directory prefix); several
/// names print their union, like `Rar`/`UnRAR` (which also emit archive
/// order, not the order the names were given in).
pub fn print_members(
    rar: &mut ArchiveReader,
    files: &[String],
    max_dict_size: Option<u64>,
    missing_volume: Option<&Path>,
) -> CliResult<()> {
    let wanted: Vec<_> = crate::selector::select_entries(
        rar.entries()
            .filter(|entry| !entry.is_dir())
            .map(|entry| (entry.id(), entry.metadata().name())),
        files,
    );
    // A set that lost a part streams what the present volumes carry and then
    // reports the missing part. Both formats publish the truncated member in
    // the tolerant catalog (RAR4 `SplitMerge`, RAR5 `rebuild_catalog_capped`),
    // so the chunks of the present volumes are readable.
    if let Some(expected) = missing_volume {
        return print_missing_volume_prefix(rar, expected, files, max_dict_size);
    }
    if rar.entries().next().is_none()
        && let Some(code) = missing_volume_exit(rar)
    {
        return Err(CliError::silent(code));
    }
    if wanted.is_empty() && !files.is_empty() {
        return Err(CliError::silent(crate::error::EXIT_NO_FILES));
    }

    let options = stdout_read_options(max_dict_size);
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for id in wanted {
        let name = rar
            .entry(id)
            .map_err(|error| CliError::from(error).context("resolve archive member"))?
            .name()
            .to_string();
        if let Err(error) = rar.copy_entry_to_with(id, &mut out, options.clone()) {
            let error = CliError::from(error).context(name);
            // What the decoder managed to produce before failing still belongs
            // on stdout (official streams the readable prefix, then reports),
            // and the buffered writer would drop it on the way out.
            let _ = out.flush();
            // `p` streams payload to stdout, so diagnostics go to stderr with
            // the blank line official tools put before them.
            if let Some((member, truncated)) = checksum_failure(&error) {
                start_diagnostics();
                if !crate::output::silent() {
                    crate::conout::print_stderr(format_args!("{member:<21}- checksum error\r\n"));
                    if truncated {
                        crate::conout::print_stderr(format_args!("Unexpected end of archive\r\n"));
                    }
                }
                return Err(CliError::silent(crate::error::EXIT_CRC));
            }
            return Err(error);
        }
    }
    out.flush().map_err(CliError::from)
}

#[cfg(test)]
mod tests {
    use super::{
        ExtractRequest, VersionSelection, extract_names_and_dest, inferred_archive_paths,
        split_version_selector, verify_options,
    };
    use rar_rs::{ExtractOptions, ReadOptions};

    /// An exhaustive request. `ExtractRequest` has no `Default` on purpose, so
    /// a new field makes every construction site - this one included - say
    /// what it means instead of silently becoming empty.
    fn request() -> ExtractRequest {
        ExtractRequest {
            names: Vec::new(),
            include_masks: Vec::new(),
            exclude_masks: Vec::new(),
            skip_encrypted: false,
            attr_filter: Default::default(),
            ignore_attributes: false,
            dest: std::path::PathBuf::new(),
            flat: false,
            stdout: false,
            threads: None,
            max_dict_size: None,
            max_unpacked_bytes: None,
            max_total_unpacked_bytes: None,
            mark_web: None,
            overwrite: None,
            assume_yes: false,
            explicit_overwrite_never: false,
            auto_rename: false,
            freshen: false,
            update: false,
            keep_broken: false,
            set_mtime: true,
            skip_links: false,
            allow_unsafe_links: false,
            set_creation_time: false,
            set_access_time: false,
            quiet_answers_yes: false,
            version: VersionSelection::Current,
            allow_names: false,
            strip_path_prefix: None,
        }
    }

    /// `-ver` all keeps the version in the output name, `-verN` does not, and
    /// an explicit `name;N` selector keeps it like WinRAR.
    #[test]
    fn version_suffix_follows_the_policy_and_explicit_selectors() {
        let all = ExtractRequest {
            version: VersionSelection::All,
            ..request()
        };
        assert!(format!("{:?}", all.options()).contains("file_version_suffix: true"));

        let only = ExtractRequest {
            version: VersionSelection::Only(2),
            ..request()
        };
        assert!(format!("{:?}", only.options()).contains("file_version_suffix: false"));

        let explicit = ExtractRequest {
            names: vec!["f.txt;2".to_string()],
            ..request()
        };
        assert!(format!("{:?}", explicit.options()).contains("file_version_suffix: true"));
    }

    /// Only a trailing `;<number>` is a version selector.
    #[test]
    fn version_selectors_split_from_plain_names() {
        assert_eq!(split_version_selector("f.txt;3"), Some(("f.txt", 3)));
        assert_eq!(split_version_selector("f.txt"), None);
        assert_eq!(split_version_selector("f.txt;x"), None);
    }

    /// `-limt<sec>` arms a timer whose flag the archive operations observe.
    #[test]
    fn time_limit_flag_fires_after_the_deadline() {
        assert!(!super::timed_out());
        super::install_time_limit(1);
        std::thread::sleep(std::time::Duration::from_millis(1200));
        assert!(super::timed_out(), "the -limt timer must set the flag");
    }

    /// `t` streams every member to a sink, so the materializing read caps
    /// must be off (otherwise > 4 GiB members / > 32 GiB archives fail while
    /// official `Rar.exe t` succeeds); the dictionary cap bounds decoder
    /// memory and stays.
    #[test]
    fn verify_options_drop_the_read_size_caps() {
        let options = verify_options();
        let rendered = format!("{options:?}");
        assert!(rendered.contains("max_unpacked_bytes: None"), "{rendered}");
        assert!(
            rendered.contains("max_total_unpacked_bytes: None"),
            "{rendered}"
        );
        assert!(
            rendered.contains(&format!(
                "max_dict_size: Some({})",
                ReadOptions::DEFAULT_MAX_DICT_SIZE
            )),
            "{rendered}"
        );
    }

    /// `lt`/`v` render the DOS attribute cell in WinRAR's column order; the
    /// not-content-indexed bit is the first column (`I.A....`).
    #[test]
    fn dos_attribute_column_renders_the_not_content_indexed_bit() {
        assert_eq!(super::dos_attributes(0x20), "..A....");
        assert_eq!(super::dos_attributes(0x2020), "I.A....");
        assert_eq!(super::dos_attributes(0x10), "...D...");
    }

    /// Disk extraction streams, so the request clears the in-memory size caps
    /// (the old `rar x`/`rar e` arms kept the 4 GiB/32 GiB read defaults,
    /// refusing members `unrar x` extracted) and keeps the dictionary cap;
    /// an explicit `-mdx` cap wins over the default.
    #[test]
    fn extraction_request_clears_the_read_size_caps() {
        let options = request().options();
        let rendered = format!("{options:?}");
        assert!(rendered.contains("max_unpacked_bytes: None"), "{rendered}");
        assert!(
            rendered.contains("max_total_unpacked_bytes: None"),
            "{rendered}"
        );
        assert!(
            rendered.contains(&format!(
                "max_dict_size: Some({})",
                ExtractOptions::DEFAULT_MAX_DICT_SIZE
            )),
            "{rendered}"
        );

        let raised = 8 * 1024 * 1024 * 1024;
        let request = ExtractRequest {
            max_dict_size: Some(raised),
            ..request()
        };
        let rendered = format!("{:?}", request.options());
        assert!(
            rendered.contains(&format!("max_dict_size: Some({raised})")),
            "{rendered}"
        );
    }

    /// A positional extraction destination is recognized through
    /// `std::path::is_separator`: `/` everywhere, `\` only on Windows. On
    /// Unix `dest\` is a valid member selector and must not create a
    /// literal `dest\` directory.
    #[test]
    fn positional_destination_follows_the_host_separator() {
        let (names, dest) =
            extract_names_and_dest(&["dest/".into()], None, None, None, None, "p.rar").unwrap();
        assert!(names.is_empty());
        assert_eq!(dest, std::path::Path::new("dest"));

        let (names, dest) =
            extract_names_and_dest(&["dest\\".into()], None, None, None, None, "p.rar").unwrap();
        if cfg!(windows) {
            assert!(names.is_empty());
            assert_eq!(dest, std::path::Path::new("dest"));
        } else {
            assert_eq!(names, ["dest\\"]);
            assert_eq!(dest, std::path::Path::new("."));
        }
    }

    /// Inference appends the `.rar` / `.part1.rar` names through raw
    /// `OsString`s: `<path>.rar` replaces an existing extension while
    /// `<path>.part1.rar` keeps the spelling, and a non-UTF-8 Unix path is
    /// not rewritten to U+FFFD.
    #[test]
    fn inferred_archive_paths_keep_the_raw_path_bytes() {
        use std::path::{Path, PathBuf};

        assert_eq!(
            inferred_archive_paths(Path::new("foo")),
            vec![PathBuf::from("foo.rar"), PathBuf::from("foo.part1.rar")]
        );
        assert_eq!(
            inferred_archive_paths(Path::new("dir/bar.tar")),
            vec![
                PathBuf::from("dir/bar.rar"),
                PathBuf::from("dir/bar.tar.part1.rar"),
            ]
        );
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let candidates =
                inferred_archive_paths(Path::new(std::ffi::OsStr::from_bytes(b"caf\xE9")));
            assert_eq!(candidates[0].as_os_str().as_bytes(), b"caf\xE9.rar");
            assert_eq!(candidates[1].as_os_str().as_bytes(), b"caf\xE9.part1.rar");
        }
    }
}
