//! Listing, searching, testing and archive info.

use crate::archive_ops;
use crate::args::{ArchiveArgs, ListArgs};
use crate::error;
use crate::error::CliResult;
use crate::parse;
use crate::runtime::CliContext;

/// Expand `@listfiles` in a list/test command's member filter.
fn filter_names(args: &ListArgs, misc: &parse::MiscSwitches) -> CliResult<Vec<String>> {
    crate::listfile::expand(&args.names, misc.list_files.as_deref())
}

/// Run a listing body over the volumes of the set when bare `-v`
/// ([`parse::MiscSwitches::auto_volumes`]) is active, otherwise over the single
/// archive path given on the command line.
///
/// WinRAR's bare `-v` "list all volumes" is per-volume: it scans each volume
/// file and prints the file headers found in it (a multi-volume member appears
/// once per volume, exactly like opening that volume on its own). Starting
/// from `set.part3.rar` lists volumes 3..N, so the slice keeps the given
/// volume as the first one.
fn for_each_listed_volume<F>(
    args: &ListArgs,
    misc: &parse::MiscSwitches,
    mut list: F,
    ctx: &mut CliContext,
) -> CliResult<()>
where
    F: FnMut(&mut rar_rs::ArchiveReader, &str, &[String]) -> CliResult<()>,
{
    let names = filter_names(args, misc)?;
    if !misc.auto_volumes {
        let opened = ctx.open(
            std::path::Path::new(&args.archive),
            args.password.read_password(),
            archive_ops::OpenPurpose::ListQuick,
        )?;
        let mut rar = opened.reader;
        archive_ops::report_damage(&rar, &mut ctx.diagnostics);
        archive_ops::report_truncated_service(&rar, true, &mut ctx.diagnostics);
        archive_ops::report_truncated_catalog(&rar, &mut ctx.diagnostics);
        list(&mut rar, &args.archive, &names)?;
        write_list_logs(misc, &rar, &args.archive, &names)?;
        return ctx.finish_read();
    }
    let mut volumes = rar_rs::discover_volumes(std::path::Path::new(&args.archive));
    if volumes.is_empty() {
        volumes.push(std::path::PathBuf::from(&args.archive));
    }
    // `discover_volumes` always starts at part 1; bare `-v` starts at the
    // volume named on the command line.
    if let Some(start) = volumes
        .iter()
        .position(|path| path == std::path::Path::new(&args.archive))
    {
        volumes.drain(..start);
    }
    for path in volumes {
        let name = path.to_string_lossy().into_owned();
        let opened = ctx.open(
            &path,
            args.password.read_password(),
            archive_ops::OpenPurpose::ListQuick,
        )?;
        let mut rar = opened.reader;
        archive_ops::report_damage(&rar, &mut ctx.diagnostics);
        archive_ops::report_truncated_service(&rar, true, &mut ctx.diagnostics);
        archive_ops::report_truncated_catalog(&rar, &mut ctx.diagnostics);
        list(&mut rar, &name, &names)?;
        write_list_logs(misc, &rar, &name, &names)?;
    }
    ctx.finish_read()
}
/// Find a string in member contents (like `rar i[i|c|h|t]=<str>`).
///
/// The needle is attached to the command: `rar i<str> archive.rar` for the
/// simplified form, or `rar ic=<str> archive.rar` with modifiers. Output
/// matches WinRAR: one `Found  <archive> / <member>` line per matching
/// member, then a single context line indented by two spaces. Text mode
/// shows the matched line (up to 69 bytes from its start, control bytes as
/// spaces); hex mode shows a small window around the match with the matched
/// bytes dash-joined. `-idq` silences the trailer.
pub(crate) fn cmd_find(
    cmd: &str,
    args: &[String],
    password: Option<&str>,
    ctx: &mut CliContext,
) -> CliResult<()> {
    if args.is_empty() {
        return Err("usage: rar i[i|c|h|t]=<string> <archive.rar>".into());
    }
    let spec = &cmd[1..];
    let (modifiers, needle_text) = match spec.split_once('=') {
        Some((modifiers, needle)) => (modifiers, needle),
        None => ("", spec),
    };
    let case_sensitive = modifiers.contains('c');
    let hex = modifiers.contains('h');
    // `t` searches the member bytes as ANSI/OEM as well as UTF-16.
    let wide = modifiers.contains('t');
    let mut needle: Vec<u8> = if hex {
        let digits: String = needle_text
            .chars()
            .filter(|c| c.is_ascii_hexdigit())
            .collect();
        if !digits.len().is_multiple_of(2) {
            return Err("hex search string must have an even number of digits".into());
        }
        (0..digits.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).unwrap())
            .collect()
    } else {
        needle_text.as_bytes().to_vec()
    };
    let folded = |bytes: &[u8]| -> Vec<u8> {
        if case_sensitive {
            bytes.to_vec()
        } else {
            bytes.to_ascii_lowercase()
        }
    };
    needle = folded(&needle);

    let archive_path = &args[0];
    let masks = &args[1..];
    let opened = ctx
        .open(
            std::path::Path::new(archive_path),
            password,
            archive_ops::OpenPurpose::Read,
        )
        .map_err(|e| format!("open: {e}"))?;
    let mut rar = opened.reader;
    archive_ops::report_damage(&rar, &mut ctx.diagnostics);
    archive_ops::report_truncated_service(&rar, true, &mut ctx.diagnostics);
    let entries: Vec<(rar_rs::EntryId, String)> = rar
        .entries()
        .filter(|entry| !entry.is_dir())
        .filter(|entry| crate::name_policy::member_matches(entry.name(), masks, &[]))
        .map(|entry| (entry.id(), entry.name().to_string()))
        .collect();
    // A member whose payload cannot be read (truncated archive, CRC mismatch)
    // is a failure to report and exit 3, not a member to skip silently.
    let mut failures: Vec<(String, rar_rs::RarError)> = Vec::new();
    for (id, name) in entries {
        let data = match rar.read_entry(id) {
            Ok(data) => data,
            Err(error) => {
                failures.push((name, error));
                continue;
            }
        };
        let haystack = folded(&data);
        let mut hit = if needle.is_empty() {
            Some(0)
        } else {
            haystack
                .windows(needle.len())
                .position(|window| window == needle.as_slice())
        };
        if hit.is_none() && wide && !needle.is_empty() {
            let mut wide_needle: Vec<u8> = Vec::with_capacity(needle.len() * 2);
            for byte in &needle {
                wide_needle.push(*byte);
                wide_needle.push(0);
            }
            hit = haystack
                .windows(wide_needle.len())
                .position(|window| window == wide_needle.as_slice());
        }
        let Some(position) = hit else {
            continue;
        };
        rar_cli::info!("Found  {archive_path} / {name}");
        if needle.is_empty() {
            continue;
        }
        let context = if hex {
            hex_context(&data, position, needle.len())
        } else {
            text_context(&data, position)
        };
        rar_cli::info!("  {context}");
    }
    rar_cli::info!("Done");
    if !failures.is_empty() {
        let code = archive_ops::report_member_failures(
            failures.iter().map(|(name, error)| (name.clone(), error)),
        );
        return Err(error::CliError::silent(code));
    }
    ctx.finish_read()
}

/// The WinRAR text-mode context line: from the start of the matched line,
/// at most 69 bytes, control bytes replaced by spaces, with one trailing
/// space when the window reached the end of the member.
fn text_context(data: &[u8], position: usize) -> String {
    const WIDTH: usize = 69;
    let start = data[..position]
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |newline| newline + 1);
    let end = (start + WIDTH).min(data.len());
    let mut out: String = data[start..end]
        .iter()
        .map(|&byte| {
            if byte < 0x20 || byte == 0x7f {
                ' '
            } else {
                byte as char
            }
        })
        .collect();
    if end == data.len() {
        // WinRAR adds one trailing space when the window reaches EOF.
        out.push(' ');
    }
    out
}

/// The WinRAR hex-mode context line: five bytes either side of the match,
/// printable bytes as text (`?` otherwise), then the bytes as hex with the
/// matched run joined by dashes.
fn hex_context(data: &[u8], position: usize, length: usize) -> String {
    let start = position.saturating_sub(5);
    let end = (position + length + 5).min(data.len());
    let window = &data[start..end];
    let match_start = position - start;
    let match_end = match_start + length.min(data.len() - position);
    let mut text = String::new();
    for &byte in window {
        text.push(if (0x20..0x7f).contains(&byte) {
            byte as char
        } else {
            '?'
        });
    }
    let mut hex = String::new();
    for (index, byte) in window.iter().enumerate() {
        if index > 0 {
            hex.push(if index > match_start && index < match_end {
                '-'
            } else {
                ' '
            });
        }
        hex.push_str(&format!("{byte:02x}"));
    }
    format!("{text} ( {hex} )")
}

/// Verbose list (like `rar v`): adds the packed size, ratio and checksum
/// columns.
pub(crate) fn cmd_verbose_list(
    args: &ListArgs,
    misc: &parse::MiscSwitches,
    service: archive_ops::ServiceListing,
    ctx: &mut CliContext,
) -> CliResult<()> {
    for_each_listed_volume(
        args,
        misc,
        |rar, name, names| {
            archive_ops::list_entries(rar, name, names, true, service);
            Ok(())
        },
        ctx,
    )
}

/// Test archive contents (like `rar t`), optionally filtered to the
/// requested member names.
pub(crate) fn cmd_test(
    args: &ListArgs,
    misc: &parse::MiscSwitches,
    ctx: &mut CliContext,
) -> CliResult<()> {
    let names = filter_names(args, misc)?;
    let stdin_archive = if args.stdin_name.is_some() {
        Some(archive_ops::StdinArchive::read()?)
    } else {
        None
    };
    let source = stdin_archive.as_ref().map_or_else(
        || std::path::PathBuf::from(&args.archive),
        |spool| spool.path().to_path_buf(),
    );
    let opened = ctx
        .open(
            &source,
            args.password.read_password(),
            archive_ops::OpenPurpose::Read,
        )
        .map_err(|e| e.context("open"))?;
    let mut rar = opened.reader;
    archive_ops::report_damage(&rar, &mut ctx.diagnostics);
    let service_truncated =
        archive_ops::report_truncated_service(&rar, true, &mut ctx.diagnostics) > 0;
    // Official `t` reports an unmatched mask before the archive line.
    let catalog_has_members = rar.entries().next().is_some();
    if catalog_has_members
        && !names.is_empty()
        && !rar
            .entries()
            .any(|entry| crate::name_policy::member_matches(entry.name(), &names, &[]))
    {
        crate::progress::banner();
        rar_cli::info!("No files to extract");
        return Err(error::CliError::silent(error::EXIT_NO_FILES));
    }
    let max_dict_size =
        crate::extract::dict_cap(args.dict_extract.as_deref(), args.dict_size.as_deref())?;
    crate::progress::begin("Testing", &format!("Testing archive {}", args.archive));
    let guard = crate::progress::FinishGuard::new("All OK");
    let report = match archive_ops::verify_members(
        &mut rar,
        &names,
        misc.skip_encrypted,
        crate::attrs::AttrFilter::from_switches(&misc.exclude_attrs)?,
        max_dict_size,
        misc.memory_limit,
        ctx.cancel(),
    ) {
        Ok(report) => report,
        Err(error) => {
            if error.memory_usage_limit().is_some() {
                guard.disarm();
                crate::progress::finish("All OK", false);
                crate::progress::program_aborted();
            }
            return Err(error);
        }
    };
    guard.disarm();
    if !archive_ops::MULTI_ARCHIVE.load(std::sync::atomic::Ordering::Relaxed)
        && report.failed() == 0
        && !service_truncated
    {
        crate::progress::finish("All OK", true);
    }
    if service_truncated {
        // WinRAR counts the cut record once, after the members verified.
        rar_cli::info!("Total errors: 1");
        return Err(error::CliError::silent(error::EXIT_WARNING));
    }
    if report.failed() == 0 {
        // Every member verified, but the archive still stopped before its end
        // block: official warns and exits 1 (the members carry no error of
        // their own, so nothing else would report it).
        if archive_ops::report_truncated_catalog(&rar, &mut ctx.diagnostics) > 0 {
            return Err(error::CliError::silent(error::EXIT_WARNING));
        }
        // Every member verified, but a header had to be trusted anyway:
        // official reports 2 extra "errors" per damaged header.
        ctx.finish_test()
    } else {
        if !archive_ops::MULTI_ARCHIVE.load(std::sync::atomic::Ordering::Relaxed) {
            // Close the member line without an OK; the diagnostics follow.
            crate::progress::finish("All OK", false);
        }
        let code = archive_ops::test_failure_exit_code(&rar, &report);
        Err(error::CliError::silent(code))
    }
}

pub(crate) fn cmd_list(
    args: &ListArgs,
    misc: &parse::MiscSwitches,
    service: archive_ops::ServiceListing,
    ctx: &mut CliContext,
) -> CliResult<()> {
    for_each_listed_volume(
        args,
        misc,
        |rar, name, names| {
            archive_ops::list_entries(rar, name, names, false, service);
            Ok(())
        },
        ctx,
    )
}

/// Bare list (`lb` / `vb`): member names only.
pub(crate) fn cmd_list_bare(
    args: &ListArgs,
    misc: &parse::MiscSwitches,
    service: archive_ops::ServiceListing,
    ctx: &mut CliContext,
) -> CliResult<()> {
    for_each_listed_volume(
        args,
        misc,
        |rar, name, names| {
            archive_ops::list_bare(rar, name, names, service);
            Ok(())
        },
        ctx,
    )
}

/// Technical list (`lt` / `vt`): mtime, attributes, sizes, ratio, CRC and
/// method per member, in the spirit of the official `rar lt`.
pub(crate) fn cmd_list_technical(
    args: &ListArgs,
    misc: &parse::MiscSwitches,
    service: archive_ops::ServiceListing,
    ctx: &mut CliContext,
) -> CliResult<()> {
    for_each_listed_volume(
        args,
        misc,
        |rar, name, names| {
            archive_ops::list_technical(rar, name, names, service);
            Ok(())
        },
        ctx,
    )
}

/// `-log` for the listing commands: every listed member name.
fn write_list_logs(
    misc: &parse::MiscSwitches,
    rar: &rar_rs::ArchiveReader,
    archive: &str,
    names: &[String],
) -> CliResult<()> {
    let logs = crate::log::specs_from(misc)?;
    if logs.is_empty() {
        return Ok(());
    }
    let listed: Vec<String> = rar
        .entries()
        .filter(|entry| archive_ops::matches_filter(entry.name(), names))
        .map(|entry| entry.name().to_string())
        .collect();
    crate::log::write_protected_logs(
        &logs,
        &[std::path::PathBuf::from(archive)],
        &listed,
        &crate::log::archive_paths(rar),
    )
}

pub(crate) fn cmd_info(args: &ArchiveArgs, ctx: &mut CliContext) -> CliResult<()> {
    let opened = ctx.open(
        std::path::Path::new(&args.archive),
        args.password.read_password(),
        archive_ops::OpenPurpose::ListQuick,
    )?;
    let rar = opened.reader;
    archive_ops::report_damage(&rar, &mut ctx.diagnostics);
    archive_ops::report_truncated_service(&rar, true, &mut ctx.diagnostics);
    // `rar i` reads the members to report its sums, so a truncated archive is
    // an error (exit 3), not a listing warning.
    let truncated = archive_ops::report_truncated_catalog(&rar, &mut ctx.diagnostics);

    let files: Vec<_> = rar.entries().filter(|e| !e.is_dir()).collect();
    let dirs: Vec<_> = rar.entries().filter(|e| e.is_dir()).collect();
    let total_size: u64 = files.iter().map(|e| e.unpacked_size()).sum();
    let total_packed: u64 = files.iter().map(|e| e.packed_size()).sum();

    println!("Archive: {}", args.archive);
    println!("Files:   {}", files.len());
    println!("Dirs:    {}", dirs.len());
    println!("Size:    {} bytes", total_size);
    println!("Packed:  {} bytes", total_packed);
    if total_size > 0 {
        println!(
            "Ratio:   {:.1}%",
            total_packed as f64 / total_size as f64 * 100.0
        );
    }
    // WinRAR has no archive-statistics command and no way to ask whether a
    // record is present, so this line is an extension on top of the format's
    // own rule: the locator's `QO` offset is non-zero.
    println!(
        "Quick open: {}",
        if rar.has_quick_open() { "yes" } else { "no" }
    );

    if truncated > 0 {
        return Err(error::CliError::silent(error::EXIT_CRC));
    }
    ctx.finish_read()
}

/// Split an archive name into its Windows-style base name and the extension
/// WinRAR sorts by. The extension is the text after the *last* dot of the
/// base name, so `.hidden` has the extension `hidden` and a trailing dot
/// (`c.`) has none — both measured against `rar a -s`.
pub(crate) fn name_extension(name: &str) -> (&str, &str) {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match base.rsplit_once('.') {
        Some((stem, ext)) => (stem, ext),
        None => (base, ""),
    }
}

/// WinRAR's in-group member order: base name first (case-insensitively),
/// then the member's size, then the whole name so members with the same base
/// name in different directories stay in a fixed order. Measured against
/// `rar a -s`: `zzz\a.log` sorts before `b.log`, which sorts before
/// `aaa\c.log` (the directory prefix does not participate), and two members
/// with the same base name are ordered by size, smaller first, with the
/// whole name deciding equal sizes.
fn solid_name_key(name: &str, size: u64) -> (String, u64, String) {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    (base.to_lowercase(), size, name.to_lowercase())
}

/// Uncompressed size of a collected entry, or 0 when it cannot be read (a
/// link, a vanished path): the tie-break only orders members that share a
/// base name, so a wrong guess never reorders unrelated members.
fn collected_size(c: &crate::name_policy::Collected) -> u64 {
    std::fs::metadata(&c.path).map(|m| m.len()).unwrap_or(0)
}

/// Default solid member order (no `rarfiles.lst`): WinRAR groups members by
/// extension, case-insensitively and with the empty extension first, and
/// sorts each group by [`solid_name_key`]. Directory entries are not passed
/// here — the caller appends them last, like WinRAR.
pub(crate) fn sort_solid_by_extension(collected: &mut [crate::name_policy::Collected]) {
    collected.sort_by_cached_key(|c| {
        let (_, ext) = name_extension(&c.name);
        let (base, size, full) = solid_name_key(&c.name, collected_size(c));
        (ext.to_lowercase(), base, size, full)
    });
}

/// Depth of an archive name in the directory tree (`sub/f.txt` is 1). Used to
/// emit directory entries the way WinRAR does.
fn name_depth(name: &str) -> usize {
    name.bytes().filter(|b| *b == b'/' || *b == b'\\').count()
}

/// Directory entries, deepest first: WinRAR writes them level by level from
/// the bottom of the tree, so `a/b/c` precedes `a/b`, which precedes `a`
/// (measured against `rar a -s` with nested trees). Inside one level the
/// caller's order is kept (`sort_solid_by_extension` when sorting is on, the
/// collection order otherwise), so this is a stable sort by depth.
pub(crate) fn sort_directories_deepest_first(collected: &mut [crate::name_policy::Collected]) {
    collected.sort_by_key(|c| std::cmp::Reverse(name_depth(&c.name)));
}

/// Whether a rarfiles.lst mask selects a member. WinRAR matches the mask
/// against the *base* name only: `f*.txt` selects `sub/f1.txt`, and a mask
/// that carries a directory part (`sub/*.txt`) selects nothing. Masks count
/// the same as with `-x`/`-n`, so `*` also crosses separators.
fn rarfiles_mask_matches(mask: &str, name: &str) -> bool {
    let name = name.trim_start_matches("./");
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    crate::name_policy::mask_match(mask, base)
}

/// Reorder `collected` according to a rarfiles.lst mask list (`None` =
/// `$default` position). Each file is placed in the group of its
/// highest-priority matching mask: the earliest mask wins, except that a
/// mask whose match set is a subset of another's takes priority over it
/// regardless of position (WinRAR rule). Files matching nothing go to
/// `$default`, or to the end when there is no `$default`. Inside a group
/// members follow [`solid_name_key`], like WinRAR (a subset group still moves
/// ahead of its superset, so `f*.cpp` before `*.cpp`).
pub(crate) fn apply_rarfiles_order(
    collected: &mut Vec<crate::name_policy::Collected>,
    masks: &[Option<String>],
) {
    use std::cmp::Ordering;

    // Match set of each mask over the current file set (the subset rule
    // is evaluated against these sets). Masks match the archive name
    // with any leading `./` component stripped.
    let match_sets: Vec<Vec<usize>> = masks
        .iter()
        .map(|m| {
            let pat = m.as_deref();
            collected
                .iter()
                .enumerate()
                .filter(|(_, c)| pat.is_some_and(|p| rarfiles_mask_matches(p, &c.name)))
                .map(|(i, _)| i)
                .collect()
        })
        .collect();
    let default_pos = masks.iter().position(|m| m.is_none());

    // Highest-priority mask per file.
    let best: Vec<usize> = collected
        .iter()
        .map(|c| {
            let matched: Vec<usize> = masks
                .iter()
                .enumerate()
                .filter(|(_, m)| {
                    m.as_deref()
                        .is_some_and(|p| rarfiles_mask_matches(p, &c.name))
                })
                .map(|(mi, _)| mi)
                .collect();
            if matched.is_empty() {
                return default_pos.unwrap_or(masks.len());
            }
            matched
                .into_iter()
                .min_by(|&a, &b| {
                    let a_sub = match_sets[a].iter().all(|x| match_sets[b].contains(x));
                    let b_sub = match_sets[b].iter().all(|x| match_sets[a].contains(x));
                    match (a_sub, b_sub) {
                        (true, false) => Ordering::Less,
                        (false, true) => Ordering::Greater,
                        _ => a.cmp(&b),
                    }
                })
                .unwrap()
        })
        .collect();

    let mut order: Vec<usize> = (0..collected.len()).collect();
    order.sort_by_cached_key(|&i| {
        let c = &collected[i];
        let (_, ext) = name_extension(&c.name);
        let (base, size, full) = solid_name_key(&c.name, collected_size(c));
        (best[i], ext.to_lowercase(), base, size, full)
    });
    let reordered: Vec<crate::name_policy::Collected> =
        order.into_iter().map(|i| collected[i].clone()).collect();
    *collected = reordered;
}

/// The archive family `path` opens as, judged exactly the way the readers do:
/// `detect::find_archive_start_reader` skips a stub's embedded signature
/// constants for the real archive, so this can never disagree with what `open`
/// will pick. Streams the file in bounded chunks.
fn archive_family_of(path: &std::path::Path) -> Option<rar_rs::detect::ArchiveFamily> {
    let mut f = std::fs::File::open(path).ok()?;
    rar_rs::detect::find_archive_start_reader(&mut f)
        .ok()?
        .map(|start| start.family)
}

/// Whether `path` is (or wraps) a RAR 1.5-4.x archive. Judged by the reader's
/// own detection, so a RAR4 SFX whose stub embeds the RAR5 constant earlier in
/// the file is still RAR4 rather than being read as RAR5.
pub(crate) fn is_rar4_file(path: &std::path::Path) -> bool {
    matches!(
        archive_family_of(path),
        Some(rar_rs::detect::ArchiveFamily::Rar15To40)
    )
}

/// Whether `path` is a DOS-era RAR 1.3/1.4 archive: the weak `RE~^` signature
/// and no strong signature the reader would open instead.
pub(crate) fn is_rar13_file(path: &std::path::Path) -> bool {
    matches!(
        archive_family_of(path),
        Some(rar_rs::detect::ArchiveFamily::Rar13To14)
    )
}

#[cfg(test)]
mod tests {
    use super::{is_rar4_file, is_rar13_file};

    /// A minimal valid RAR4 main header (13 bytes) with a correct 16-bit
    /// `HEAD_CRC`, so `find_archive_start` accepts it.
    fn rar4_main_header() -> [u8; 13] {
        let mut header = [0u8; 13];
        header[2] = 0x73;
        header[5] = 0x0d;
        let crc = (crc32fast::hash(&header[2..]) & 0xffff) as u16;
        header[..2].copy_from_slice(&crc.to_le_bytes());
        header
    }

    fn write(dir: &tempfile::TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// The classification follows the reader, not the earliest magic byte: a
    /// stub that holds the RAR5 constant *before* the RAR4 one (as our own
    /// `rar-sfx` rodata can) must still report the real RAR4 archive. The old
    /// "earliest signature wins" scan returned `false` here.
    #[test]
    fn classifies_through_a_stub_embedded_signature() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = b"stub bytes ".to_vec();
        bytes.extend_from_slice(rar_rs::detect::RAR5_SIGNATURE);
        bytes.extend_from_slice(&[0x41u8; 16]);
        bytes.extend_from_slice(rar_rs::detect::RAR4_SIGNATURE);
        bytes.extend_from_slice(&rar4_main_header());
        let path = write(&dir, "wrapped.sfx", &bytes);
        assert!(is_rar4_file(&path));
        assert!(!is_rar13_file(&path));
    }

    #[test]
    fn classifies_plain_rar4_and_rar13_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut rar4 = rar_rs::detect::RAR4_SIGNATURE.to_vec();
        rar4.extend_from_slice(&rar4_main_header());
        let rar4_path = write(&dir, "plain.rar", &rar4);
        assert!(is_rar4_file(&rar4_path));
        assert!(!is_rar13_file(&rar4_path));

        let rar13_path = write(&dir, "old.rar", b"RE~^payload");
        assert!(is_rar13_file(&rar13_path));
        assert!(!is_rar4_file(&rar13_path));
    }

    #[test]
    fn a_missing_file_is_neither() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.rar");
        assert!(!is_rar4_file(&missing));
        assert!(!is_rar13_file(&missing));
    }
}
