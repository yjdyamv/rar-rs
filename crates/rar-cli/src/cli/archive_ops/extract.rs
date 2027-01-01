//! Extraction orchestration, verification and stdout printing.

use super::*;
use std::io::Write;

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
) -> CliResult<(Vec<String>, std::path::PathBuf)> {
    let mut names = crate::cli::listfile::expand(names, list_files)?;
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
    let mode = crate::cli::output::parse_append_dir(append_dir).map_err(CliError::from)?;
    Ok((names, crate::cli::output::extract_dest(base, archive, mode)))
}

/// Verify the whole archive or the selected members. A name matching no
/// member is a hard error.
pub fn verify_members(
    rar: &mut ArchiveReader,
    names: &[String],
    skip_encrypted: bool,
    attr_filter: crate::cli::attrs::AttrFilter,
    max_dict_size: Option<u64>,
    memory_limit: Option<u64>,
    cancel: Option<&CancelToken>,
) -> CliResult<rar_rs::VerificationReport> {
    let mut options = verify_options(max_dict_size, memory_limit);
    if let Some(token) = cancel {
        options = options.with_cancel(token);
    }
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
                return Err(CliError::silent(crate::cli::error::EXIT_NO_FILES));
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
    let ids = crate::cli::selector::select_entries(
        rar.entries()
            .filter(|entry| !entry.is_dir())
            .map(|entry| (entry.id(), entry.metadata().name())),
        names,
    );
    if ids.is_empty() {
        crate::info!("No files to extract");
        return Err(CliError::silent(crate::cli::error::EXIT_NO_FILES));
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
            return Err(CliError::silent(crate::cli::error::EXIT_NO_FILES));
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
        self.with_progress(|_, total| crate::cli::progress::member_finished(total))
            .with_member_progress(crate::cli::progress::member_bytes)
    }
}

impl InstallProgress for ReadOptions {
    fn install_progress_sinks(self) -> Self {
        self.with_progress(|_, total| crate::cli::progress::member_finished(total))
            .with_member_progress(crate::cli::progress::member_bytes)
    }
}

fn install_progress<T: InstallProgress>(
    rar: &ArchiveReader,
    wanted: Option<&[EntryId]>,
    options: T,
) -> T {
    if !crate::cli::progress::enabled() {
        return options;
    }
    let members: Vec<(usize, String)> = rar
        .entries()
        .enumerate()
        .filter(|(_, entry)| !entry.is_dir())
        .filter(|(_, entry)| wanted.is_none_or(|ids| ids.contains(&entry.id())))
        .map(|(index, entry)| (index, entry.name().to_string()))
        .collect();
    crate::cli::progress::set_members(members);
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
        // RAR 1.3/1.4 reports this as a plain checksum error, without the
        // extra `Unexpected end of archive` line.
        let head = message[..at].trim_end_matches(": ").trim();
        let name = head.rsplit(": ").next().unwrap_or(head);
        return Some((name.to_string(), !message.contains("RAR 1.3:")));
    }
    None
}

/// The 1-based number WinRAR labels a volume file with: `set.part4.rar` → 4,
/// the old-numbering first volume `set.rar` → 1, `set.r03` → 4 (old numbering
/// starts at `.r00` for the second volume).
pub fn volume_number_from_name(name: &str) -> Option<usize> {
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
pub fn missing_volume_after(first: &std::path::Path) -> Option<std::path::PathBuf> {
    let name = first.file_name()?.to_str()?;
    let lowered = name.to_ascii_lowercase();
    if let Some(marker) = lowered.rfind(".part") {
        let digits_start = marker + ".part".len();
        let digits_len = lowered[digits_start..]
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        if digits_len > 0 {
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
            return Some(first.with_file_name(next));
        }
    }
    if let Some(stem) = lowered.strip_suffix(".rar") {
        // Old-style `.rar` / `.r00` / `.r01` … sets: the second volume is
        // `.r00`, not a `.partN` name.
        return Some(first.with_file_name(format!("{}.r00", &name[..stem.len()])));
    }
    let bytes = lowered.as_bytes();
    if bytes.len() < 5
        || bytes[bytes.len() - 4] != b'.'
        || !(b'r'..=b'z').contains(&bytes[bytes.len() - 3])
        || !bytes[bytes.len() - 2].is_ascii_digit()
        || !bytes[bytes.len() - 1].is_ascii_digit()
    {
        return None;
    }
    let stem_end = bytes.len() - 4;
    let letter = bytes[bytes.len() - 3];
    let number = bytes[bytes.len() - 2..]
        .iter()
        .fold(0u32, |acc, digit| acc * 10 + u32::from(digit - b'0'));
    let (letter, number) = if number == 99 {
        // `.r99` advances to `.s00`; past `.z99` there is no next name.
        if letter >= b'z' {
            return None;
        }
        (letter + 1, 0)
    } else {
        (letter, number + 1)
    };
    Some(first.with_file_name(format!(
        "{}.{}{:02}",
        &name[..stem_end],
        char::from(letter),
        number
    )))
}

/// `.rev` recovery volumes that belong to the set whose first data volume is
/// `first`, sorted by name. A rebuild regenerates the same number of parity
/// volumes, so the count is all the rebuild needs (the percent that produced
/// them is not recoverable from the files).
#[allow(dead_code)]
pub fn recovery_volumes_of(first: &std::path::Path) -> Vec<std::path::PathBuf> {
    rar_rs::internal::recovery::recovery_volumes_of(first)
}

/// The part a set still needs, if it is not on disk: discovery stops at the
/// first gap, so a set that lost its *last* file reports every present part and
/// the hole is after them (official names that part: `part5` for a five-part
/// set whose last file was deleted).
pub fn missing_volume_after_set(path: &Path) -> Option<std::path::PathBuf> {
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
    limits: ExtractLimits,
    cancel: Option<&CancelToken>,
) -> CliResult<()> {
    let wanted: Vec<_> = crate::cli::selector::select_entries(
        rar.entries()
            .filter(|entry| !entry.is_dir())
            .map(|entry| (entry.id(), entry.metadata().name())),
        files,
    );
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut last_name = String::new();
    let mut total: u64 = 0;
    let mut disk_written: u64 = 0;
    for id in wanted {
        let (name, size) = {
            let entry = rar
                .entry(id)
                .map_err(|error| CliError::from(error).context("resolve archive member"))?;
            (entry.name().to_string(), entry.unpacked_size())
        };
        last_name = name.clone();
        let remaining = limits
            .max_total_unpacked_bytes
            .map(|limit| limit.saturating_sub(total));
        let options = stdout_read_options(
            max_dict_size,
            limits.memory_limit,
            limits.max_unpacked_bytes,
            remaining,
            cancel,
        );
        disk_written = charge_stdout_disk_limit(rar, id, limits, &options, disk_written, size)?;
        match rar.copy_entry_to_with(id, &mut out, options) {
            Ok(written) => total = total.saturating_add(written),
            Err(error) => {
                // The salvaged catalog stops exactly where the missing volume
                // begins; that is the report below, not an error for the caller
                // to re-wrap. What the present volumes produced still belongs on
                // stdout, and the buffered writer would drop it on the way out.
                let _ = out.flush();
                // A size-limit hit is a real refusal, not the missing volume.
                if error.code() == rar_rs::ErrorCode::LimitExceeded {
                    return Err(CliError::from(error).context(format!("read {name}")));
                }
                break;
            }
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
        crate::cli::progress::abandon_member(&member);
    }
    crate::cli::conout::print_stderr(format_args!(
        "Cannot find volume {}     \r\n",
        expected.display()
    ));
    if !member.is_empty() {
        crate::cli::conout::print_stderr(format_args!("{member:<21}- checksum error\r\n"));
        crate::info!("Total errors: 2");
    }
    Err(CliError::silent(crate::cli::error::EXIT_OPEN))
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
            open_archive(&OpenRequest {
                path: rar.path(),
                password: None,
                cancel: None,
                purpose: OpenPurpose::ListQuick,
            })
            .ok()
            .and_then(|opened| {
                opened
                    .reader
                    .entries()
                    .next()
                    .map(|entry| entry.name().to_string())
            })
        });
    if !crate::cli::output::silent() {
        if let Some(name) = name.as_deref() {
            crate::cli::progress::abandon_member(name);
        }
        start_diagnostics();
        crate::cli::conout::print_stderr(format_args!(
            "Cannot find volume {}     \r\n",
            expected.display()
        ));
        if let Some(name) = name {
            crate::cli::conout::print_stderr(format_args!("{name:<21}- checksum error\r\n"));
            crate::info!("Total errors: 2");
        }
    }
    Some(crate::cli::error::EXIT_OPEN)
}

/// One blank line separates the diagnostics from whatever was printed before
/// (a progress block, `p` payload); official tools emit it once per run, not
/// once per archive when a mask matches several.
pub fn start_diagnostics() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static STARTED: AtomicBool = AtomicBool::new(false);
    if !STARTED.swap(true, Ordering::Relaxed)
        && !crate::cli::output::silent()
        && (!crate::cli::progress::enabled() || !crate::cli::progress::any_member_started())
    {
        crate::cli::conout::print_stderr(format_args!("\r\n"));
    }
}

pub fn report_member_failures<'a>(
    failures: impl Iterator<Item = (String, &'a rar_rs::RarError)>,
) -> i32 {
    let mut errors = 0usize;
    let mut code = crate::cli::error::EXIT_FATAL;
    if failures.size_hint().0 > 0 || failures.size_hint().1.is_none() {
        start_diagnostics();
    }
    for (name, error) in failures {
        let text = error.to_string();
        let truncated = text.contains("truncated") && !text.contains("RAR 1.3:");
        if errors == 0 {
            code = match error.code() {
                rar_rs::ErrorCode::CrcMismatch
                | rar_rs::ErrorCode::HashMismatch
                | rar_rs::ErrorCode::Format
                | rar_rs::ErrorCode::Io => crate::cli::error::EXIT_CRC,
                other => crate::cli::error::exit_code_for(other),
            };
        }
        if !crate::cli::output::silent() {
            if matches!(
                error.code(),
                rar_rs::ErrorCode::WrongPassword | rar_rs::ErrorCode::Encrypted
            ) {
                crate::cli::conout::print_stderr(format_args!("Incorrect password for {name}\r\n"));
            } else if matches!(error.code(), rar_rs::ErrorCode::LimitExceeded) {
                // A resource-cap refusal is not data corruption; print the
                // actionable message instead of a misleading checksum error.
                crate::cli::conout::print_stderr(format_args!("ERROR: {error}\r\n"));
            } else {
                crate::cli::conout::print_stderr(format_args!("{name:<21}- checksum error\r\n"));
            }
        }
        errors += 1;
        if matches!(error.code(), rar_rs::ErrorCode::WrongPassword) {
            code = crate::cli::error::EXIT_WRONG_PASSWORD;
        }
        if truncated {
            if !crate::cli::output::silent() {
                crate::cli::conout::print_stderr(format_args!("Unexpected end of archive\r\n"));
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

/// Parse `-mdx<size>` (no unit = GiB) and `-md<size>` (no unit = MiB) into the
/// extraction dictionary cap. Malformed or zero values answer like WinRAR:
/// `Unknown option: md...` with exit 7.
pub fn dictionary_cap(
    dict_extract: Option<&str>,
    dict_size: Option<&str>,
) -> CliResult<Option<u64>> {
    let parse = |spec: &str, switch: &str, syntax: crate::cli::parse::SizeSyntax| {
        let value = crate::cli::parse::parse_size(spec, syntax).map_err(|_| {
            CliError::with_code(
                format!("Unknown option: {switch}{spec}"),
                crate::cli::error::EXIT_BAD_COMMAND,
            )
        })?;
        if value == 0 {
            return Err(CliError::with_code(
                format!("Unknown option: {switch}{spec}"),
                crate::cli::error::EXIT_BAD_COMMAND,
            ));
        }
        Ok(value)
    };
    let extract = dict_extract
        .map(|spec| parse(spec, "mdx", crate::cli::parse::SizeSyntax::ExtractionDict))
        .transpose()?;
    let size = dict_size
        .map(|spec| parse(spec, "md", crate::cli::parse::SizeSyntax::DictionaryMebi))
        .transpose()?;
    Ok(match (extract, size) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    })
}

/// Verification streams every member to a sink, so the in-memory size caps
/// guarding the materializing read API do not apply (official `Rar.exe t`
/// tests members of any size). The dictionary cap stays (default 4 GiB) and
/// can be raised with `-mdx`/`-md`; it bounds decoder memory.
pub fn verify_options(max_dict_size: Option<u64>, memory_limit: Option<u64>) -> ReadOptions {
    ReadOptions::new()
        .unlimited_unpacked_bytes()
        .max_dict_size(max_dict_size.or(Some(ReadOptions::DEFAULT_MAX_DICT_SIZE)))
        .max_memory_bytes(nonzero_limit(memory_limit))
}

/// Options for `p`/`x -so`: the same per-member and total size caps as disk
/// extraction apply (so a bomb cannot stream forever either), while a cut
/// member's readable prefix still belongs on stdout — official Rar streams it
/// and then reports. Nothing is left on disk.
fn stdout_read_options(
    max_dict_size: Option<u64>,
    memory_limit: Option<u64>,
    max_unpacked_bytes: Option<u64>,
    max_total_unpacked_bytes: Option<u64>,
    cancel: Option<&CancelToken>,
) -> ReadOptions {
    let mut options = ReadOptions::new()
        .max_unpacked_bytes(max_unpacked_bytes)
        // A zero remaining allowance still permits an empty member. The
        // aggregate guard below checks the actual remaining allowance.
        .max_total_unpacked_bytes(nonzero_limit(max_total_unpacked_bytes))
        .max_dict_size(max_dict_size.or(Some(ReadOptions::DEFAULT_MAX_DICT_SIZE)))
        .max_memory_bytes(nonzero_limit(memory_limit))
        .allow_truncated(true);
    if let Some(token) = cancel {
        options = options.with_cancel(token);
    }
    options
}

/// Extraction size guards: reject a member (or a whole run) whose declared
/// uncompressed size exceeds the given byte count. Like WinRAR 7.30 there is
/// no default cap; passing an explicit positive byte count opts in to a guard.
/// `0` (or omitting the switch) means unlimited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExtractLimits {
    /// Largest declared size of a single member (`None` = unlimited).
    pub max_unpacked_bytes: Option<u64>,
    /// Largest total declared size across the run (`None` = unlimited).
    pub max_total_unpacked_bytes: Option<u64>,
    /// Cumulative bytes allowed to be written to disk (`-limd`; `None` =
    /// unlimited), matching WinRAR 7.30.
    pub disk_write_limit: Option<u64>,
    /// Maximum decoding dictionary size (`-limm`; `None` = unlimited),
    /// matching WinRAR 7.30.
    pub memory_limit: Option<u64>,
}

/// Map WinRAR's `0`/absent size cap to `None` (unlimited).
fn nonzero_limit(limit: Option<u64>) -> Option<u64> {
    limit.filter(|&value| value != 0)
}

impl ExtractLimits {
    /// Resolve CLI switch values into effective limits. An absent switch or
    /// `0` leaves that limit unlimited, matching WinRAR; only explicit,
    /// non-zero values impose a cap.
    pub fn from_cli(
        max_unpacked: Option<u64>,
        max_total_unpacked: Option<u64>,
        disk_write_limit: Option<u64>,
        memory_limit: Option<u64>,
    ) -> Result<Self, String> {
        Self {
            max_unpacked_bytes: nonzero_limit(max_unpacked),
            max_total_unpacked_bytes: nonzero_limit(max_total_unpacked),
            disk_write_limit: nonzero_limit(disk_write_limit),
            memory_limit: nonzero_limit(memory_limit),
        }
        .validate()
    }

    /// Refuse a cap smaller than the per-member cap, so a mistyped guard
    /// fails the command instead of silently extracting nothing.
    pub fn validate(self) -> Result<Self, String> {
        if let Some(limit) = self.max_total_unpacked_bytes
            && let Some(per_file) = self.max_unpacked_bytes
            && per_file > limit
        {
            return Err(format!(
                "--max-unpacked ({per_file}) is larger than --max-total-unpacked ({limit})"
            ));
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
/// value and hand it to `extract`, so the flag-to-options assembly for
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
    pub attr_filter: crate::cli::attrs::AttrFilter,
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
    /// (`--max-unpacked`); `None` = unbounded (explicit `0`).
    pub max_unpacked_bytes: Option<u64>,
    /// Guard on the total uncompressed size of the run
    /// (`--max-total-unpacked`); `None` = unbounded (explicit `0`).
    pub max_total_unpacked_bytes: Option<u64>,
    /// Cumulative bytes allowed to be written to disk (`-limd`; `None` or
    /// `0` = unbounded).
    pub disk_write_limit: Option<u64>,
    /// Maximum decoding dictionary size (`-limm`; `None` or `0` = unbounded).
    pub memory_limit: Option<u64>,
    /// Cooperative cancellation token shared with the Ctrl-C / `-limt`
    /// handler. Extraction unwinds and removes staging files when cancelled.
    pub cancel: Option<CancelToken>,
    /// Mark of the Web propagation (like `-om`).
    pub mark_web: Option<rar_rs::MarkOfTheWeb>,
    /// Overwrite policy (like `-o+` / `-o-`).
    pub overwrite: Option<String>,
    /// `-y`: overwrite instead of skip when no explicit `-o` was given.
    pub assume_yes: bool,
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
    /// The library options for this request. Extraction is fully streaming,
    /// so memory stays bounded regardless; the size caps (`ExtractLimits`,
    /// resolved from the CLI switches with safe defaults) bound *output*
    /// growth so a decompression bomb cannot fill the disk or stream forever.
    /// The dictionary cap stays, because it bounds decoder memory and WinRAR
    /// itself refuses dictionaries over 4 GiB unless `-mdx` raises it.
    pub fn options(&self) -> ExtractOptions {
        let mut options = ExtractOptions::new()
            .path_layout(if self.flat {
                rar_rs::PathLayout::Flat
            } else {
                rar_rs::PathLayout::Preserve
            })
            .max_unpacked_bytes(self.max_unpacked_bytes)
            .max_total_unpacked_bytes(self.max_total_unpacked_bytes)
            .max_disk_write_bytes(nonzero_limit(self.disk_write_limit))
            .max_memory_bytes(nonzero_limit(self.memory_limit))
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
        if let Some(token) = &self.cancel {
            options = options.with_cancel(token);
        }
        // `-mt<N>`: scoped to this extraction, like the writer's.
        if let Some(threads) = self.threads {
            options = options.thread_count(rar_rs::ThreadCount::from(threads));
        }
        // `-o` (bare) is WinRAR's default ask mode, same as no switch.
        let overwrite = self.overwrite.as_deref().filter(|mode| *mode != "ask");
        // `-f`/`-u` decide overwrites by timestamp themselves; without them
        // the non-interactive default is skip-except-`-y`. An explicit `-o-`
        // still wins.
        // When both `-f` and `-u` are present, WinRAR behaves like `-f`
        // (freshen, skipping missing destinations) in either order.
        let policy = if (self.freshen || self.update) && overwrite != Some("never") {
            if self.freshen {
                rar_rs::ExistingFilePolicy::Freshen
            } else {
                rar_rs::ExistingFilePolicy::Update
            }
        } else if self.auto_rename {
            rar_rs::ExistingFilePolicy::Rename
        } else if output::skip_existing(overwrite, self.assume_yes, false) {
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
            && self.overwrite.as_deref().is_none_or(|mode| mode == "ask")
    }
}

/// Run one extraction request: install the thread budget and Mark of the
/// Web, then either stream the selected members to stdout or extract them to
/// disk. The report is `None` for the stdout mode (nothing lands on disk).
pub fn extract(
    rar: &mut ArchiveReader,
    request: &ExtractRequest,
    track_outputs: bool,
) -> CliResult<Option<ExtractionReport>> {
    if request.stdout {
        extract_to_stdout(
            rar,
            &request.names,
            request.max_dict_size,
            ExtractLimits {
                max_unpacked_bytes: request.max_unpacked_bytes,
                max_total_unpacked_bytes: request.max_total_unpacked_bytes,
                disk_write_limit: nonzero_limit(request.disk_write_limit),
                memory_limit: nonzero_limit(request.memory_limit),
            },
            request.cancel.as_ref(),
        )?;
        return Ok(None);
    }
    let mut options = request.options();
    if track_outputs {
        options = rar_rs::internal::staging::track_extraction(options);
    }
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
pub fn split_version_selector(name: &str) -> Option<(&str, u64)> {
    let (base, version) = name.rsplit_once(';')?;
    version.parse::<u64>().ok().map(|version| (base, version))
}

/// Extract the whole archive, or only the members whose stored path, mask or
/// directory prefix matches one of `names` (see [`crate::cli::selector`]), using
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
pub struct StdinArchive {
    path: std::path::PathBuf,
}

impl StdinArchive {
    /// Copy stdin to a uniquely named temporary file.
    pub fn read() -> CliResult<Self> {
        let (path, mut file) =
            crate::cli::temp::create_in(&std::env::temp_dir(), "rar-rs-stdin", "rar").map_err(
                |error| {
                    crate::cli::error::CliError::with_code(
                        format!("read stdin: {error}"),
                        crate::cli::error::EXIT_BAD_COMMAND,
                    )
                },
            )?;
        let copy = (|| -> std::io::Result<()> {
            std::io::copy(&mut std::io::stdin().lock(), &mut file)?;
            file.sync_all()
        })();
        drop(file);
        if let Err(error) = copy {
            let _ = std::fs::remove_file(&path);
            return Err(crate::cli::error::CliError::with_code(
                format!("read stdin: {error}"),
                crate::cli::error::EXIT_BAD_COMMAND,
            ));
        }
        Ok(Self { path })
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for StdinArchive {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn charge_stdout_disk_limit(
    rar: &mut ArchiveReader,
    id: EntryId,
    limits: ExtractLimits,
    options: &ReadOptions,
    written: u64,
    size: u64,
) -> CliResult<u64> {
    if let Some(limit) = limits.max_total_unpacked_bytes
        && size > limit.saturating_sub(written)
    {
        return Err(CliError::from(rar_rs::RarError::limit_exceeded(
            limit,
            format!("total unpacked size exceeds {limit} bytes"),
        )));
    }
    let current = written.saturating_add(size);
    if let Some(limit) = limits.disk_write_limit
        && current > limit
    {
        // WinRAR reports a memory refusal first. Let the normal reader check
        // its window before rejecting the declared size, without emitting any
        // bytes. ReadOptions requires a positive cap even at zero remaining.
        if limits.memory_limit.is_some() {
            let cap = limit.saturating_sub(written).max(1);
            let probe = options.clone().max_unpacked_bytes(Some(cap));
            if let Err(error) = rar.copy_entry_to_with(id, &mut std::io::sink(), probe)
                && error.memory_usage_limit().is_some()
            {
                return Err(CliError::from(error));
            }
        }
        return Err(CliError::from(rar_rs::RarError::disk_write_limit_exceeded(
            limit, current,
        )));
    }
    Ok(current)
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
    let (dest, version) = (&request.dest, request.version);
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
            wanted.extend(crate::cli::selector::select_entries(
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
            return Err(CliError::silent(crate::cli::error::EXIT_NO_FILES));
        }
        wanted
    };

    // `-ap<prefix>`: once the switch is present, official UnRAR and Rar match
    // NO command-line mask at all — `x -apsrc <anything>` prints "No files to
    // extract" and exits 10 on 7.30, including the Rar.txt `DOCS\ENG\*.*`
    // example. The `-n`/`-x` switch masks keep matching the unstripped names.
    if request.strip_path_prefix.is_some() && !names.is_empty() {
        crate::info!("No files to extract");
        return Err(CliError::silent(crate::cli::error::EXIT_NO_FILES));
    }

    // `-n` / `-x` and their `@list` forms filter the *selected* members by the
    // path as stored, which is what WinRAR does; before this every mask was
    // ignored on extraction (verified against 7.30).
    let wanted: Vec<EntryId> =
        if include_masks.is_empty() && exclude_masks.is_empty() && request.attr_filter.is_empty() {
            wanted
        } else {
            let mut kept = Vec::with_capacity(wanted.len());
            for id in wanted {
                let Some(entry) = rar.entries().find(|entry| entry.id() == id) else {
                    continue;
                };
                if crate::cli::name_policy::member_matches(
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
            // measured against 7.30; UnRAR and Rar agree), even with `-o-`.
            if kept.is_empty() {
                crate::info!("No files to extract");
                return Err(CliError::silent(crate::cli::error::EXIT_NO_FILES));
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
            return Err(CliError::silent(crate::cli::error::EXIT_NO_FILES));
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
        return Err(CliError::silent(crate::cli::error::EXIT_WARNING));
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
    limits: ExtractLimits,
    cancel: Option<&CancelToken>,
) -> CliResult<()> {
    let wanted = crate::cli::selector::select_entries(
        rar.entries()
            .filter(|entry| !entry.is_dir())
            .map(|entry| (entry.id(), entry.metadata().name())),
        names,
    );
    if wanted.is_empty() && !names.is_empty() {
        // `x -so` keeps stdout empty for payload consumers.
        return Err(CliError::silent(crate::cli::error::EXIT_NO_FILES));
    }

    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut total: u64 = 0;
    let mut disk_written: u64 = 0;
    for id in wanted {
        let (name, size) = {
            let entry = rar
                .entry(id)
                .map_err(|error| CliError::from(error).context("resolve archive member"))?;
            (entry.name().to_string(), entry.unpacked_size())
        };
        let remaining = limits
            .max_total_unpacked_bytes
            .map(|limit| limit.saturating_sub(total));
        let options = stdout_read_options(
            max_dict_size,
            limits.memory_limit,
            limits.max_unpacked_bytes,
            remaining,
            cancel,
        );
        disk_written = charge_stdout_disk_limit(rar, id, limits, &options, disk_written, size)?;
        let written = match rar.copy_entry_to_with(id, &mut out, options) {
            Ok(written) => written,
            Err(error) => {
                let error = CliError::from(error).context(format!("read {name}"));
                if error.exit_code() == crate::cli::error::EXIT_WRONG_PASSWORD {
                    start_diagnostics();
                    if !crate::cli::output::silent() {
                        crate::cli::conout::print_stderr(format_args!(
                            "Incorrect password for {name}\r\n"
                        ));
                    }
                    return Err(CliError::silent(crate::cli::error::EXIT_WRONG_PASSWORD));
                }
                return Err(error);
            }
        };
        total = total.saturating_add(written);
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
    limits: ExtractLimits,
    cancel: Option<&CancelToken>,
) -> CliResult<()> {
    let wanted: Vec<_> = crate::cli::selector::select_entries(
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
        return print_missing_volume_prefix(rar, expected, files, max_dict_size, limits, cancel);
    }
    if rar.entries().next().is_none()
        && let Some(code) = missing_volume_exit(rar)
    {
        return Err(CliError::silent(code));
    }
    if wanted.is_empty() && !files.is_empty() {
        return Err(CliError::silent(crate::cli::error::EXIT_NO_FILES));
    }

    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut total: u64 = 0;
    let mut disk_written: u64 = 0;
    for id in wanted {
        let (name, size) = {
            let entry = rar
                .entry(id)
                .map_err(|error| CliError::from(error).context("resolve archive member"))?;
            (entry.name().to_string(), entry.unpacked_size())
        };
        let remaining = limits
            .max_total_unpacked_bytes
            .map(|limit| limit.saturating_sub(total));
        let options = stdout_read_options(
            max_dict_size,
            limits.memory_limit,
            limits.max_unpacked_bytes,
            remaining,
            cancel,
        );
        disk_written = charge_stdout_disk_limit(rar, id, limits, &options, disk_written, size)?;
        match rar.copy_entry_to_with(id, &mut out, options) {
            Ok(written) => total = total.saturating_add(written),
            Err(error) => {
                let error = CliError::from(error).context(&name);
                // What the decoder managed to produce before failing still belongs
                // on stdout (official streams the readable prefix, then reports),
                // and the buffered writer would drop it on the way out.
                let _ = out.flush();
                if error.exit_code() == crate::cli::error::EXIT_WRONG_PASSWORD {
                    start_diagnostics();
                    if !crate::cli::output::silent() {
                        crate::cli::conout::print_stderr(format_args!(
                            "Incorrect password for {name}\r\n"
                        ));
                    }
                    return Err(CliError::silent(crate::cli::error::EXIT_WRONG_PASSWORD));
                }
                // `p` streams payload to stdout, so diagnostics go to stderr with
                // the blank line official tools put before them.
                if let Some((member, truncated)) = checksum_failure(&error) {
                    start_diagnostics();
                    if !crate::cli::output::silent() {
                        crate::cli::conout::print_stderr(format_args!(
                            "{member:<21}- checksum error\r\n"
                        ));
                        if truncated {
                            crate::cli::conout::print_stderr(format_args!(
                                "Unexpected end of archive\r\n"
                            ));
                        }
                    }
                    return Err(CliError::silent(crate::cli::error::EXIT_CRC));
                }
                return Err(error);
            }
        }
    }
    out.flush().map_err(CliError::from)
}
