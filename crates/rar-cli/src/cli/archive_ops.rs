//! Shared archive operations for the `rar` and `unrar` binaries.
//!
//! Both binaries share this module through the crate's internal library, so opening a reader,
//! member selection, extraction, listing and printing live in one place.
//! Only the per-binary switch surface (argument structs) and the message
//! wording stay in the binaries.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::cli::error::{CliError, CliResult};
use crate::cli::output;
use rar_rs::version::ArchiveVersion;
use rar_rs::{
    ArchiveReader, CancelToken, Entry, EntryId, ExtractOptions, ExtractionReport, ReadOptions,
};

mod diagnostics;
mod open;
#[allow(unused_imports)]
pub use diagnostics::{
    ArchiveDiagnostics, refuse_damaged, report_damage, report_truncated_catalog,
    report_truncated_notice, report_truncated_service,
};
#[allow(unused_imports)]
pub use open::{OpenPurpose, OpenRequest, OpenedArchive, open_archive};

mod extract;
mod list;
pub use extract::refused_link_exit;
#[allow(unused_imports)]
pub use extract::{
    ExtractLimits, ExtractRequest, StdinArchive, VersionSelection, checksum_failure,
    dictionary_cap, extract, extract_names_and_dest, missing_volume_after,
    missing_volume_after_set, missing_volume_exit, print_members, recovery_volumes_of,
    report_member_failures, start_diagnostics, test_failure_exit_code, verify_members,
    verify_options,
};
use list::display_name;
#[allow(unused_imports)]
pub use list::matches_filter;
#[allow(unused_imports)]
pub use list::{ServiceListing, list_bare, list_entries, list_technical};

/// Quiet labels (`-idq` / `-inul`) suppress the listing tables entirely,
/// like WinRAR's `l`/`v`/`lt`.
fn listing_quiet() -> bool {
    crate::cli::output::QUIET.load(Ordering::Relaxed)
}

/// How a command answers a write-protected archive (official 7.30, measured):
/// `a`/`u` report `Cannot create <name>` and exit 9, `d` refuses to open it
/// (`<name> is read-only`, `Cannot open <name>`, exit 6), and `ch`/`c`/`rr`
/// print `<name> is read-only` and leave the file alone (exit 0).
#[allow(dead_code)] // the `unrar` binary shares this module and never writes
pub enum ReadOnlyFamily {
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
pub fn read_only_guard(path: impl AsRef<Path>, family: ReadOnlyFamily) -> Option<CliResult<()>> {
    let resolved = resolve_archive_path_buf(path.as_ref());
    let path = resolved.as_path();
    let metadata = std::fs::metadata(path).ok()?;
    if !path.is_file() || !metadata.permissions().readonly() {
        return None;
    }
    if !crate::cli::output::silent() {
        crate::cli::conout::print_stderr(format_args!("{} is read-only\r\n", path.display()));
        if matches!(family, ReadOnlyFamily::Create | ReadOnlyFamily::Open) {
            let verb = if matches!(family, ReadOnlyFamily::Create) {
                "Cannot create"
            } else {
                "Cannot open"
            };
            crate::cli::conout::print_stderr(format_args!("{verb} {}\r\n", path.display()));
        }
    }
    Some(match family {
        ReadOnlyFamily::Warn => Ok(()),
        ReadOnlyFamily::Open => Err(CliError::silent(crate::cli::error::EXIT_OPEN)),
        ReadOnlyFamily::Create => Err(CliError::silent(crate::cli::error::EXIT_CREATE)),
    })
}

/// Resolve an extensionless archive argument the way WinRAR does: when it is
/// not an existing regular file (a directory or a missing name), address
/// `<arg>.rar`; an existing extensionless file stays literal.
pub fn resolve_archive_path(arg: &str) -> String {
    resolve_archive_path_buf(Path::new(arg))
        .to_string_lossy()
        .into_owned()
}

fn resolve_archive_path_buf(path: &Path) -> PathBuf {
    if path.extension().is_none() && !path.is_file() {
        let mut resolved = path.as_os_str().to_os_string();
        resolved.push(".rar");
        PathBuf::from(resolved)
    } else {
        path.to_path_buf()
    }
}

/// Print WinRAR's missing-archive open diagnostic, unless `-inul` mutes it.
pub fn report_cannot_open(path: &Path, detail: Option<&std::io::Error>) {
    if crate::cli::output::silent() {
        return;
    }
    match detail {
        Some(detail) => crate::cli::conout::println_stderr(format_args!(
            "Cannot open {}: {detail}",
            path.display()
        )),
        None => crate::cli::conout::println_stderr(format_args!("Cannot open {}", path.display())),
    }
}

/// Build the standard missing-archive failure (exit 10) after printing the
/// `Cannot open <path>` diagnostic.
pub fn missing_archive_error(path: &Path) -> crate::cli::error::CliError {
    report_cannot_open(path, None);
    crate::cli::error::CliError::silent(crate::cli::error::EXIT_NO_FILES)
}

/// Refuse a write on a volume set, in official's words: `ch` and `rr` on a set
/// that lost a part exit 0 for the official tools because they rewrite that one
/// volume, while every set-level command here repacks the whole set, so an
/// incomplete set has to be refused instead.
pub fn cannot_modify_volume() -> crate::cli::error::CliError {
    crate::cli::error::CliError::with_code("Cannot modify volume", crate::cli::error::EXIT_LOCKED)
}

/// Whether `path` starts a RAR5 payload (an SFX prefix is skipped). The
/// single-volume surgeries rewrite raw blocks, so they must know the wire
/// format before an editor is open — which is exactly the case a set with a
/// missing part never reaches.
#[allow(dead_code)] // `unrar` shares this module and never rewrites an archive
pub fn volume_is_rar5(path: &Path) -> bool {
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
fn bad_archive_error(
    path: &Path,
    error: crate::cli::error::CliError,
    classify_non_rar_extension: bool,
) -> crate::cli::error::CliError {
    // A member whose data needs a volume that is not there is not a bad
    // archive: official tools name the absent part, the member it breaks, and
    // exit 6 (measured on 6.23 and 7.30 for RAR5 and RAR4, last part and
    // middle part missing). The name comes from the same parser the library
    // uses to refuse such a set.
    if let Some(member) = error.missing_volume_member() {
        if !crate::cli::output::silent() {
            // The discovery stops at the first gap, so the part after the last
            // one found is the one official names (`part5` for a five-part set
            // whose last file was deleted, `part2` when the hole is earlier).
            let volume = rar_rs::discover_volumes(path)
                .last()
                .and_then(|last| missing_volume_after(last));
            if let Some(volume) = volume {
                start_diagnostics();
                crate::cli::conout::print_stderr(format_args!(
                    "Cannot find volume {}\r\n",
                    volume.display()
                ));
            }
            crate::cli::conout::print_stderr(format_args!("{member:<21}- checksum error\r\n"));
        }
        return crate::cli::error::CliError::silent(crate::cli::error::EXIT_OPEN);
    }
    if error.exit_code() == crate::cli::error::EXIT_BAD_ARCHIVE {
        // Read/test/print commands in 7.30 treat only an existing `.rar` path
        // as a corrupt RAR (exit 13, `Bad archive`); any other extension
        // (or extensionless file) that is not an archive is WinRAR's "is not
        // RAR archive" / no-files outcome (exit 10). Edit/create commands
        // keep the 13 `Bad archive` classification for every suffix.
        let rar_extension = !classify_non_rar_extension
            || path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("rar"));
        if rar_extension {
            return crate::cli::error::CliError::bad_archive(path);
        }
        return crate::cli::error::CliError::not_rar_archive(path);
    }
    error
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

/// Expand an archive-name mask against the filesystem (official `x a*.rar`
/// extracts every matching archive). The literal parent directory plus a
/// filename mask via the shared matcher; results are sorted, files only.
/// A volume set whose first volume is also in the list is represented by
/// that first volume alone — official `x set.part*.rar` extracts the set
/// exactly once (measured against 7.30).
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
        .filter(|name| crate::cli::selector::mask_match(mask, name))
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
        crate::cli::progress::banner();
    }
    if archives.is_empty() {
        return Err(CliError::silent(crate::cli::error::EXIT_NO_FILES));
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
            Err(e) if e.exit_code() == crate::cli::error::EXIT_NO_FILES => {
                // The all-skipped variant carries an empty message and was
                // already reported ("No files to extract") by the op; a
                // member-mask no-match has a real message and prints here.
                if !e.message().is_empty() && !crate::cli::output::silent() {
                    if e.is_not_rar_archive() {
                        crate::info!("{}", e.message());
                        crate::info!("No files to extract");
                    } else {
                        eprintln!("ERROR: {e}");
                    }
                }
            }
            Err(e) => {
                // A Ctrl-C/SIGINT cancellation is reported by the top-level
                // handler as WinRAR's `User break` / `Program aborted`, not
                // as an `ERROR:` line.
                let interrupted = crate::cli::signal::was_interrupted();
                if !interrupted && !e.message().is_empty() && !crate::cli::output::silent() {
                    eprintln!("ERROR: {e}");
                }
                if e.exit_code() == crate::cli::error::EXIT_BAD_ARCHIVE
                    && e.message().starts_with("Bad archive ")
                {
                    errors += 1;
                } else {
                    any_opened = true;
                }
                // Keep structured, message-less errors (a `-limd` refusal)
                // intact for the top-level handler; only silence errors whose
                // message was already printed above so it is not duplicated.
                let stored = if !interrupted && e.message().is_empty() {
                    e
                } else {
                    CliError::silent(e.exit_code())
                };
                first_error.get_or_insert(stored);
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
        None => Err(CliError::silent(crate::cli::error::EXIT_NO_FILES)),
    }
}

/// The listing commands (`l`/`lb`/`lt`/`v`/`vb`/`vt`) with an archive-name
/// mask: a bad archive in the mask is reported on stderr but never reaches
/// the exit code — official `l a*.rar` with a corrupt archive among the
/// matches lists the good ones and exits 0, and so does `l <corrupt>.rar`
/// alone ("..x.rar is not RAR archive", measured against 7.30). A mask that
/// matches nothing is an empty listing and also exits 0 (measured 6.23/7.30);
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
            if e.is_archive_failure() {
                if !crate::cli::output::silent() {
                    if let Some(path) = e.archive_failure_path() {
                        crate::info!("{path} is not RAR archive");
                    } else if !e.message().is_empty() {
                        crate::info!("{}", e.message());
                    }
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
/// against 7.30).
pub fn create_refused_exit(report: &ExtractionReport) -> CliResult<()> {
    for path in report.create_refused() {
        crate::info!("Cannot create {}", display_name(&path.to_string_lossy()));
    }
    if report.create_refused_count() > 0 {
        return Err(CliError::silent(crate::cli::error::EXIT_CREATE));
    }
    Ok(())
}

/// Members whose literal name the host rejected (invalid characters like
/// `*`): official Rar/UnRAR print `Cannot create <name>`, correct every
/// invalid character to `_`, extract under the corrected name, and end the
/// run with the create-error code 9 (measured against 7.30). The member
/// itself was extracted.
pub fn create_corrected_exit(report: &ExtractionReport) -> CliResult<()> {
    for name in report.create_corrected() {
        crate::info!("Cannot create {}", display_name(name));
        crate::info!("WARNING: Attempting to correct the invalid file or directory name");
    }
    if report.create_corrected_count() > 0 {
        return Err(CliError::silent(crate::cli::error::EXIT_CREATE));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::extract::split_version_selector;
    use super::{
        ExtractRequest, VersionSelection, extract_names_and_dest, inferred_archive_paths,
        verify_options,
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
            disk_write_limit: None,
            memory_limit: None,
            cancel: None,
            mark_web: None,
            overwrite: None,
            assume_yes: false,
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

    /// `t` streams every member to a sink, so the materializing read caps
    /// must be off (otherwise > 4 GiB members / > 32 GiB archives fail while
    /// official `Rar.exe t` succeeds); the dictionary cap bounds decoder
    /// memory and stays.
    #[test]
    fn verify_options_drop_the_read_size_caps() {
        let options = verify_options(None, None);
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
        assert_eq!(super::list::dos_attributes(0x20), "..A....");
        assert_eq!(super::list::dos_attributes(0x2020), "I.A....");
        assert_eq!(super::list::dos_attributes(0x10), "...D...");
    }

    /// Extraction defaults to unlimited size guards (like WinRAR 7.30),
    /// while the dictionary cap stays; explicit limits flow through.
    #[test]
    fn extraction_request_defaults_to_unlimited_and_honors_overrides() {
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
            max_unpacked_bytes: Some(1234),
            max_total_unpacked_bytes: Some(5678),
            ..request()
        };
        let rendered = format!("{:?}", request.options());
        assert!(
            rendered.contains(&format!("max_dict_size: Some({raised})")),
            "{rendered}"
        );
        assert!(
            rendered.contains("max_unpacked_bytes: Some(1234)"),
            "{rendered}"
        );
        assert!(
            rendered.contains("max_total_unpacked_bytes: Some(5678)"),
            "{rendered}"
        );
    }

    /// CLI limits default to unlimited (like WinRAR), explicit positive
    /// switches impose caps, and `0` keeps them unlimited.
    #[test]
    fn cli_limits_default_unlimited_and_switches_impose_caps() {
        let default = super::ExtractLimits::from_cli(None, None, None, None).unwrap();
        assert_eq!(default, super::ExtractLimits::default());
        assert_eq!(default.max_unpacked_bytes, None);
        assert_eq!(default.max_total_unpacked_bytes, None);
        assert_eq!(default.disk_write_limit, None);
        assert_eq!(default.memory_limit, None);
        let zero = super::ExtractLimits::from_cli(Some(0), Some(0), Some(0), Some(0)).unwrap();
        assert_eq!(zero, default);
        let per_only =
            super::ExtractLimits::from_cli(Some(1024), Some(0), Some(1500), Some(2048)).unwrap();
        assert_eq!(per_only.max_unpacked_bytes, Some(1024));
        assert_eq!(per_only.max_total_unpacked_bytes, None);
        assert_eq!(per_only.disk_write_limit, Some(1500));
        assert_eq!(per_only.memory_limit, Some(2048));
        assert!(super::ExtractLimits::from_cli(Some(2_000), Some(1_000), None, None).is_err());
        let total_only = super::ExtractLimits::from_cli(None, Some(6144), None, None).unwrap();
        assert_eq!(total_only.max_unpacked_bytes, None);
        assert_eq!(total_only.max_total_unpacked_bytes, Some(6144));
        let large_per = 64 * 1024 * 1024 * 1024;
        let per_only = super::ExtractLimits::from_cli(Some(large_per), None, None, None).unwrap();
        assert_eq!(per_only.max_unpacked_bytes, Some(large_per));
        assert_eq!(per_only.max_total_unpacked_bytes, None);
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
