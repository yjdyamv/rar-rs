//! Shared helpers for the `rar` and `unrar` binaries.

use clap::Args;
use std::collections::{HashMap, HashSet};

/// Collect the process arguments as UTF-8, refusing a non-UTF-8 token instead
/// of replacing it with U+FFFD (which could name a different file).
pub fn utf8_args_or_exit(program: &str) -> Vec<String> {
    std::env::args_os()
        .map(|arg| match arg.into_string() {
            Ok(text) => text,
            Err(arg) => {
                eprintln!("{program}: argument is not valid UTF-8: {arg:?}");
                std::process::exit(crate::cli::error::EXIT_BAD_COMMAND);
            }
        })
        .collect()
}

/// Long options that may legitimately repeat (kept out of the default
/// switch deduplication).
const REPEATABLE_LONG: &[&str] = &[
    "ts",
    "exclude",
    "include",
    "exclude-list",
    "include-list",
    "tn-filter",
    "to-filter",
    "id",
    "priority",
];

/// Long-option key of a normalized argument (`--name=value` -> `name`).
fn long_key(arg: &str) -> Option<String> {
    let rest = arg.strip_prefix("--")?;
    Some(rest.split('=').next().unwrap_or(rest).to_string())
}

/// Merge lower-priority default switches (configuration file, then
/// `RARINISWITCHES`) with the command line: single-value options given
/// on the command line suppress the same default option (WinRAR
/// priority: command line > RARINISWITCHES > configuration file), and
/// repeated single-value defaults collapse to the last one (so a
/// duplicated `-s` in a configuration source cannot fail every command).
/// The defaults are inserted right after the subcommand token (clap
/// subcommand-scoped options must not appear before the subcommand).
pub fn merge_default_switches(
    defaults: Vec<String>,
    cli_args: Vec<String>,
    value_options: &HashSet<String>,
) -> Vec<String> {
    let cli_keys: HashSet<String> = cli_args
        .iter()
        .filter_map(|a| long_key(a))
        .filter(|k| !REPEATABLE_LONG.contains(&k.as_str()))
        .collect();
    let defaults: Vec<String> = defaults
        .into_iter()
        .filter(|a| match long_key(a) {
            Some(k) if !REPEATABLE_LONG.contains(&k.as_str()) => !cli_keys.contains(&k),
            _ => true,
        })
        .collect();
    let defaults = dedupe_defaults(defaults, value_options);
    if defaults.is_empty() {
        return cli_args;
    }
    let pos = command_index(&cli_args, value_options)
        .map(|p| p + 1)
        .unwrap_or(0);
    let mut merged = Vec::with_capacity(defaults.len() + cli_args.len());
    merged.extend(cli_args[..pos].iter().cloned());
    merged.extend(defaults);
    merged.extend(cli_args[pos..].iter().cloned());
    merged
}

/// Collapse repeated single-value default switches, keeping the last
/// occurrence: `RARINISWITCHES` (appended after the configuration file)
/// wins over `rar.ini`, matching WinRAR's source priority. Repeatable
/// switches and stray values keep their order.
fn dedupe_defaults(defaults: Vec<String>, value_options: &HashSet<String>) -> Vec<String> {
    let keep: HashSet<String> = REPEATABLE_LONG.iter().map(|s| (*s).to_string()).collect();
    dedupe_last_wins(defaults, value_options, &keep)
}

/// Collapse repeated single-value switches to their **last** occurrence,
/// WinRAR's "the last switch wins" rule: `-o+ -o-` overwrites never, `-md1m
/// -md2m` uses 2m. Repeatable options (`keep`, by name without the `--`) and
/// stray values keep their order. A split value (`--dest a --dest b`) drops
/// with its switch, so it never strands as a positional.
fn dedupe_last_wins(
    list: Vec<String>,
    value_options: &HashSet<String>,
    keep: &HashSet<String>,
) -> Vec<String> {
    let mut spans: HashMap<String, (usize, usize)> = HashMap::new();
    let mut drop = vec![false; list.len()];
    let mut index = 0;
    while index < list.len() {
        let arg = &list[index];
        if arg == "--" {
            break;
        }
        let mut end = index + 1;
        if let Some(key) = long_key(arg)
            && !keep.contains(&key)
        {
            if !arg.contains('=') && value_options.contains(&format!("--{key}")) {
                end = (index + 2).min(list.len());
            }
            if let Some((start, stop)) = spans.insert(key, (index, end)) {
                for slot in &mut drop[start..stop] {
                    *slot = true;
                }
            }
        }
        index = end;
    }
    list.into_iter()
        .enumerate()
        .filter_map(|(index, arg)| (!drop[index]).then_some(arg))
        .collect()
}

/// Unit grammar for a CLI size switch. The three syntaxes are intentionally
/// different because WinRAR's switches are: making the grammar explicit stops
/// `-v100` (thousands of bytes), `-mdx8` (GiB) and `--max-unpacked 8`
/// (bytes) from being confused at a call site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // each binary uses its own subset of the shared grammars
pub enum SizeSyntax {
    /// Optional binary `k`/`m`/`g`/`t` suffix; no suffix means bytes.
    ByteSuffix,
    /// WinRAR `-v` size: fractions allowed; lowercase binary, uppercase
    /// decimal thousands; `b` bytes; no suffix means thousands of bytes.
    WinRarVolume,
    /// WinRAR `-limd`/`-limm` resource limits: same fractions/units as `-v`,
    /// except no suffix means bytes and an empty value means unlimited (`0`).
    WinRarLimit,
    /// WinRAR `-mdx` extraction dictionary cap: optional binary suffix; no
    /// suffix means GiB.
    ExtractionDict,
    /// WinRAR `-md` used on an extraction/test command: optional binary
    /// suffix; no suffix means MiB.
    DictionaryMebi,
}

/// Parse a CLI size using the explicit unit grammar for its switch.
pub fn parse_size(spec: &str, syntax: SizeSyntax) -> Result<u64, String> {
    match syntax {
        SizeSyntax::ByteSuffix => parse_byte_suffix(spec),
        SizeSyntax::WinRarVolume => parse_winrar_volume(spec),
        SizeSyntax::WinRarLimit => parse_winrar_limit(spec),
        SizeSyntax::ExtractionDict => parse_extraction_dict(spec),
        SizeSyntax::DictionaryMebi => parse_dictionary_mebi(spec),
    }
}

/// Parse a WinRAR dictionary size into its raw byte count. Units are binary
/// and case-insensitive; no unit uses `default_unit`. WinRAR drops any
/// fractional part (`-md1.5` and `-md1.9` both request 1 MiB).
pub fn parse_dictionary_bytes(s: &str, default_unit: u64) -> Result<u64, String> {
    let s = s.trim();
    let (num, mult) = match s.chars().last() {
        Some('k') | Some('K') => (&s[..s.len() - 1], 1024u64),
        Some('m') | Some('M') => (&s[..s.len() - 1], 1024 * 1024),
        Some('g') | Some('G') => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, default_unit),
    };
    let (whole, fraction) = match num.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (num, ""),
    };
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || (num.contains('.') && fraction.is_empty())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(format!("invalid dictionary size: {s}"));
    }
    whole
        .parse::<u64>()
        .map_err(|_| format!("invalid dictionary size: {s}"))?
        .checked_mul(mult)
        .ok_or_else(|| format!("dictionary size is too large: {s}"))
}

/// WinRAR's dictionary-size validity rule: below 4 GiB the size must be a
/// power of two from 128 KiB upwards, or within the first 1/32 increment above
/// one (WinRAR's own tolerant parser, e.g. `-mdx129m` and `-mdx513m` are
/// accepted while `-mdx3m` and `-mdx600m` are "Unknown option"). Larger
/// dictionaries use the RAR7 non-power-of-two byte encoding.
fn dictionary_size_is_valid(bytes: u64) -> bool {
    if bytes == 0 {
        return false;
    }
    if bytes > 4 * 1024 * 1024 * 1024 {
        return true;
    }
    if bytes < 128 * 1024 {
        return false;
    }
    let power = 1u64 << (63 - bytes.leading_zeros());
    bytes == power || bytes - power < power / 32
}

/// The RAR5 dictionary log for a valid <= 4 GiB size (the lower power of two
/// when WinRAR's tolerance accepted a value just above one).
pub fn rar5_dictionary_log(bytes: u64) -> Option<u8> {
    if !(128 * 1024..=4 * 1024 * 1024 * 1024).contains(&bytes) {
        return None;
    }
    let power = 1u64 << (63 - bytes.leading_zeros());
    if bytes != power && bytes - power >= power / 32 {
        return None;
    }
    Some((power.trailing_zeros() - 17) as u8)
}

fn parse_dict_with_default_unit(s: &str, default_unit: u64) -> Result<u64, String> {
    let bytes = parse_dictionary_bytes(s, default_unit)?;
    if !dictionary_size_is_valid(bytes) {
        return Err(format!("invalid dictionary size: {s}"));
    }
    Ok(bytes)
}

fn parse_extraction_dict(s: &str) -> Result<u64, String> {
    parse_dict_with_default_unit(s, 1024 * 1024 * 1024)
}

fn parse_dictionary_mebi(s: &str) -> Result<u64, String> {
    parse_dict_with_default_unit(s, 1024 * 1024)
}

/// Parse a thread count for `-mt` / `--threads`: any positive integer, with no
/// upper cap. This deliberately does *not* follow official `Rar.exe`/`UnRAR.exe`
/// (which reject `-mt65`+): the worker pool clamps the count to the host's
/// available parallelism and falls back to one thread, so `-mt100` on a
/// 128-core box just works. Only zero and non-numbers are rejected.
pub fn parse_threads(s: &str) -> Result<usize, String> {
    let n: usize = s
        .parse()
        .map_err(|_| format!("invalid thread count: {s}"))?;
    if n == 0 {
        return Err(format!("invalid thread count: {s}"));
    }
    Ok(n)
}

fn parse_byte_suffix(s: &str) -> Result<u64, String> {
    let s = s.trim();
    // Slicing off the last byte is sound because every suffix arm matched an
    // ASCII character, so `s.len() - 1` is a char boundary in those arms.
    let (num, mult) = match s.chars().last() {
        Some('k') | Some('K') => (&s[..s.len() - 1], 1024u64),
        Some('m') | Some('M') => (&s[..s.len() - 1], 1024 * 1024),
        Some('g') | Some('G') => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        Some('t') | Some('T') => (&s[..s.len() - 1], 1024 * 1024 * 1024 * 1024),
        _ => (s, 1),
    };
    num.parse::<u64>()
        .map_err(|_| format!("invalid size: {s}"))?
        .checked_mul(mult)
        .ok_or_else(|| format!("size is too large: {s}"))
}

fn parse_winrar_size(s: &str, default_mult: f64, empty_is_zero: bool) -> Result<u64, String> {
    let s = s.trim();
    if empty_is_zero && s.is_empty() {
        return Ok(0);
    }
    let (num, mult) = match s.chars().last() {
        Some('b') | Some('B') => (&s[..s.len() - 1], 1f64),
        Some('k') => (&s[..s.len() - 1], 1024f64),
        Some('K') => (&s[..s.len() - 1], 1000f64),
        Some('m') => (&s[..s.len() - 1], 1024f64 * 1024f64),
        Some('M') => (&s[..s.len() - 1], 1_000_000f64),
        Some('g') => (&s[..s.len() - 1], 1024f64 * 1024f64 * 1024f64),
        Some('G') => (&s[..s.len() - 1], 1_000_000_000f64),
        Some('t') => (&s[..s.len() - 1], 1024f64 * 1024f64 * 1024f64 * 1024f64),
        Some('T') => (&s[..s.len() - 1], 1_000_000_000_000f64),
        _ => (s, default_mult),
    };
    let value: f64 = num.parse().map_err(|_| format!("invalid size: {s}"))?;
    if !value.is_finite() || value < 0.0 {
        return Err(format!("invalid size: {s}"));
    }
    let bytes = (value * mult).round();
    if bytes >= (u64::MAX as f64) {
        return Err(format!("size is too large: {s}"));
    }
    Ok(bytes as u64)
}

fn parse_winrar_volume(s: &str) -> Result<u64, String> {
    parse_winrar_size(s, 1000f64, false)
}

fn parse_winrar_limit(s: &str) -> Result<u64, String> {
    // Bare `-limd` and `-limd0` both mean "no limit" in WinRAR.
    parse_winrar_size(s, 1f64, true)
}

/// Long options that may consume a separate value token, collected from
/// the whole command tree (root and every subcommand). Options that demand
/// `=` (like `-hp`/`-ad`) never take the following token, so they are not
/// listed.
pub fn value_options(cmd: &clap::Command) -> HashSet<String> {
    fn walk(cmd: &clap::Command, out: &mut HashSet<String>) {
        for arg in cmd.get_arguments() {
            if arg.get_action().takes_values()
                && !arg.is_require_equals_set()
                && let Some(long) = arg.get_long()
            {
                out.insert(format!("--{long}"));
            }
        }
        for sub in cmd.get_subcommands() {
            walk(sub, out);
        }
    }
    let mut out = HashSet::new();
    walk(cmd, &mut out);
    out
}

/// Option names that may legitimately repeat: repeatable `Vec`-backed
/// arguments (clap `Append`/`Count`) plus `REPEATABLE_LONG`. Everything else
/// is collapsed to its last occurrence by `dedupe_last_wins`, WinRAR's "the
/// last switch wins". Names are without the leading `--`.
pub fn repeatable_names(cmd: &clap::Command) -> HashSet<String> {
    fn walk(cmd: &clap::Command, out: &mut HashSet<String>) {
        for arg in cmd.get_arguments() {
            if matches!(
                arg.get_action(),
                clap::ArgAction::Append | clap::ArgAction::Count
            ) && let Some(long) = arg.get_long()
            {
                out.insert(long.to_string());
            }
        }
        for sub in cmd.get_subcommands() {
            walk(sub, out);
        }
    }
    let mut out: HashSet<String> = REPEATABLE_LONG.iter().map(|s| (*s).to_string()).collect();
    walk(cmd, &mut out);
    out
}

/// Every subcommand name and alias of `cmd`, used to decide whether a
/// token can be a command when reordering switches that precede it.
pub fn subcommand_names(cmd: &clap::Command) -> HashSet<String> {
    let mut out = HashSet::new();
    for sub in cmd.get_subcommands() {
        out.insert(sub.get_name().to_string());
        out.extend(sub.get_all_aliases().map(str::to_string));
    }
    out
}

/// Index of the subcommand token: WinRAR's first argument that is neither
/// a switch nor a switch value. Values of value-taking long options are
/// skipped, so `--work-dir . a` still lands on `a` and not on `.`.
pub fn command_index(args: &[String], value_options: &HashSet<String>) -> Option<usize> {
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            return None;
        }
        if let Some(name) = arg.strip_prefix("--") {
            if !name.contains('=') && value_options.contains(&format!("--{name}")) {
                index += 1;
            }
            index += 1;
            continue;
        }
        if arg.starts_with('-') {
            index += 1;
            continue;
        }
        return Some(index);
    }
    None
}

/// The subcommand name of a normalized argument list (without the program
/// name), used to select `switches_<command>` entries.
pub fn command_name(args: &[String], value_options: &HashSet<String>) -> Option<String> {
    command_index(args, value_options).map(|index| args[index].clone())
}

/// Move switches given before the subcommand behind it, matching WinRAR's
/// order-independent switch parsing (`rar -m5 -s a book.rar`). Root-level
/// switches (already accepted before a subcommand) stay where they are so
/// a switch repeated on both sides keeps its old, tolerated behavior;
/// option values stay attached to their switch. Commands this binary does
/// not define (external `i<string>`/`rv<N>` forms, a bare archive path)
/// are left untouched: their remaining arguments are not parsed as
/// switches.
pub fn switches_after_command(args: Vec<String>, cmd: &clap::Command) -> Vec<String> {
    let value_options = value_options(cmd);
    let keep = repeatable_names(cmd);
    let args = drop_undeclared(reorder_switches(args, cmd), cmd);
    dedupe_last_wins(args, &value_options, &keep)
}

/// The reordering half of [`switches_after_command`].
fn reorder_switches(args: Vec<String>, cmd: &clap::Command) -> Vec<String> {
    let value_options = value_options(cmd);
    let mut root: HashSet<String> = cmd
        .get_arguments()
        .filter_map(|arg| arg.get_long().map(|long| format!("--{long}")))
        .collect();
    // Clap auto-adds `--help` to every command, so it is a root-level option
    // even though it does not show up in `get_arguments` on the un-built
    // surface. Keeping it in the root prefix makes `unrar --help x arc`
    // print help instead of being moved behind the command (where the
    // help-first pass would still work, but from the subcommand's page).
    root.insert("--help".to_string());
    let Some(index) = command_index(&args, &value_options) else {
        return args;
    };
    if index == 0 || !subcommand_names(cmd).contains(args[index].as_str()) {
        return args;
    }
    let mut root_prefix = Vec::new();
    let mut moved = Vec::new();
    let mut cursor = 0;
    while cursor < index {
        let arg = &args[cursor];
        let key = long_key(arg);
        let takes_value = key
            .as_ref()
            .is_some_and(|key| !arg.contains('=') && value_options.contains(&format!("--{key}")));
        let end = if takes_value {
            (cursor + 2).min(index)
        } else {
            cursor + 1
        };
        let belongs_to_root = key
            .as_ref()
            .is_some_and(|key| root.contains(&format!("--{key}")));
        if belongs_to_root {
            root_prefix.extend_from_slice(&args[cursor..end]);
        } else {
            moved.extend_from_slice(&args[cursor..end]);
        }
        cursor = end;
    }
    let mut reordered = root_prefix;
    reordered.push(args[index].clone());
    reordered.extend(moved);
    reordered.extend(args[index + 1..].iter().cloned());
    reordered
}

/// Drop translated switches the target subcommand does not declare.
///
/// WinRAR's parser accepts every known switch on every command and simply
/// ignores the ones that command does not use (`rar l -m5` lists the archive;
/// `-m5` means nothing there). Clap is strict per command, so without this an
/// irrelevant-but-valid switch was a hard usage error — the parser laxity is
/// one of the few places where copying WinRAR is the *only* compatible
/// behavior, and it is the deliberate exception to this CLI's rule that a
/// switch is never silently dropped.
///
/// Only `--name[=value]` tokens are considered, and each is self-contained
/// (every translation attaches its value with `=`), so dropping one never
/// strands a following token. Non-switch arguments — the archive path, member
/// names, selectors — are never touched. The switches this CLI rejects on
/// purpose (`-dr`, `-dw`, `-vd`) are declared where they would apply, so they
/// still reach their explicit refusal.
fn drop_undeclared(args: Vec<String>, cmd: &clap::Command) -> Vec<String> {
    let value_options = value_options(cmd);
    let Some(index) = command_index(&args, &value_options) else {
        return args;
    };
    // The command token may be the first argument (`rar l -m5`), which is the
    // common case: unlike the reordering pass there is nothing to move, but
    // everything to check.
    if !subcommand_names(cmd).contains(args[index].as_str()) {
        return args;
    }
    // Only the subcommand's own arguments and the root's *global* switches
    // are legal after the command token; a root-level non-global option
    // (`--volume-size`) written after the command is rejected by clap, and
    // WinRAR would have ignored it on a command that does not use it.
    let mut allowed: HashSet<String> = cmd
        .get_arguments()
        .filter(|arg| arg.is_global_set())
        .filter_map(|arg| arg.get_long().map(|long| format!("--{long}")))
        .collect();
    if let Some(sub) = cmd.find_subcommand(&args[index]) {
        allowed.extend(
            sub.get_arguments()
                .filter_map(|arg| arg.get_long().map(|long| format!("--{long}"))),
        );
    }
    // Markers this CLI consumes before clap ever parses: a bare `-p` becomes
    // `--password-prompt`, which `password::reject_bare_password` inspects to
    // refuse an unencrypted archive. Clap has no such option, so it must not
    // be filtered away.
    allowed.insert("--password-prompt".to_string());
    // Clap auto-adds `--help` to every subcommand, so it can never be an
    // undeclared option. Without this, `l --help` was silently dropped and
    // the list ran (or failed on a missing archive) instead of showing help.
    allowed.insert("--help".to_string());

    // Everything up to and including the command token is already legal where
    // it sits (a root option written before its subcommand); only the block
    // behind the command is checked against what the subcommand declares.
    let mut out: Vec<String> = args[..=index].to_vec();
    let mut cursor = index + 1;
    while cursor < args.len() {
        let arg = &args[cursor];
        // Everything after `--` is a positional argument, including tokens
        // that look like switches (`-dash.txt`).
        if arg == "--" {
            out.extend_from_slice(&args[cursor..]);
            break;
        }
        let key = long_key(arg);
        let known = key
            .as_ref()
            .is_none_or(|key| allowed.contains(&format!("--{key}")));
        // An undeclared option spelled with a split value (`--dest out`) takes
        // its value down with it; leaving the value behind would turn it into
        // a positional.
        let split_value = !known
            && !arg.contains('=')
            && key.is_some_and(|key| value_options.contains(&format!("--{key}")));
        if known {
            out.push(arg.clone());
        }
        cursor += if split_value { 2 } else { 1 };
    }
    out
}

/// Move a normalized switch block that precedes an external subcommand token
/// (`i<string>`, `rv<N>`) behind it. Clap only knows the declared
/// subcommands, so `rar -p123 iREADME arc` would otherwise be rejected as a
/// root option while the external handlers expect their switches after the
/// token. Any non-switch token before the external one (a real subcommand)
/// leaves the arguments untouched.
///
/// The `unrar` binary shares this module but has no external commands.
#[allow(dead_code)]
pub fn switches_after_external_command(args: Vec<String>) -> Vec<String> {
    let is_external = |arg: &str| -> bool {
        arg == "i"
            || (arg.len() > 1 && arg.starts_with('i'))
            || (arg.len() >= 2
                && (arg.starts_with("rv") || arg.starts_with("rr"))
                && arg[2..].chars().all(|c| c.is_ascii_digit() || c == '%'))
            // `s<module>` converts the archive with the named SFX module.
            || (arg.len() > 1 && arg.starts_with('s') && !arg.starts_with("--"))
    };
    // The command token is the first argument that is not a switch; anything
    // earlier is WinRAR's "switches before the command" form.
    let Some(index) = args.iter().position(|arg| !arg.starts_with("--")) else {
        return args;
    };
    if !is_external(&args[index]) {
        return args;
    }
    // clap hands an external subcommand every remaining argument verbatim,
    // flags included. Top-level switches (`-idq`) must sit in front of the
    // token for the global parser; subcommand-scoped ones (`-p<pw>`,
    // `-rr<N>`) must stay right after it, where the external splitter reads
    // them.
    let mut globals: Vec<String> = Vec::new();
    let mut locals: Vec<String> = Vec::new();
    let mut rest: Vec<String> = Vec::new();
    for (position, arg) in args.iter().enumerate() {
        if position == index {
            continue;
        }
        if !arg.starts_with("--") {
            rest.push(arg.clone());
            continue;
        }
        let global = arg == "--quiet"
            || arg == "--silent"
            || arg == "--err"
            || arg == "--no-config"
            || arg.starts_with("--id=");
        if global {
            globals.push(arg.clone());
        } else {
            locals.push(arg.clone());
        }
    }
    if globals.is_empty() && locals.is_empty() {
        return args;
    }
    let mut reordered = globals;
    reordered.push(args[index].clone());
    reordered.extend(locals);
    reordered.extend(rest);
    reordered
}

/// Replace a bare `-x@`/`-n@` with the masks read from standard input.
///
/// WinRAR reads one mask per line from stdin for these spellings (used by
/// wrappers that generate exclude lists on the fly). Reading happens before
/// clap sees the arguments because the value is not known until EOF; empty
/// lines are skipped. Both spellings share the single stdin read.
#[allow(dead_code)]
pub fn expand_stdin_masks(args: Vec<String>) -> std::io::Result<Vec<String>> {
    if !args.iter().any(|arg| arg == "-x@" || arg == "-n@") {
        return Ok(args);
    }
    let mut text = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)?;
    let masks: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let mut expanded = Vec::with_capacity(args.len() + masks.len());
    for arg in args {
        match arg.as_str() {
            "-x@" => expanded.extend(masks.iter().map(|mask| format!("--exclude={mask}"))),
            "-n@" => expanded.extend(masks.iter().map(|mask| format!("--include={mask}"))),
            _ => expanded.push(arg),
        }
    }
    Ok(expanded)
}

/// Read the configuration file (`rar.ini` next to the executable on
/// Windows, `~/.rarrc` on Unix) and return the `switches` /
/// `switches_<command>` entries (raw, unnormalized).
fn config_file_switches(command: Option<&str>) -> Vec<String> {
    let path: Option<std::path::PathBuf> = {
        #[cfg(windows)]
        {
            std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|d| d.join("rar.ini")))
        }
        #[cfg(unix)]
        {
            std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".rarrc"))
        }
        #[cfg(not(any(windows, unix)))]
        {
            None
        }
    };
    let Some(path) = path else { return Vec::new() };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut global = Vec::new();
    let mut specific = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let switches: Vec<String> = value.split_whitespace().map(|s| s.to_string()).collect();
        if key.trim() == "switches" {
            global = switches;
        } else if let Some(rest) = key.trim().strip_prefix("switches_")
            && Some(rest) == command
        {
            specific = switches;
        }
    }
    global.into_iter().chain(specific).collect()
}

/// Default switches for a run: configuration file entries plus the
/// `RARINISWITCHES` environment variable (raw, unnormalized), with
/// `-cfg-` disabling both.
pub fn default_switches(command: Option<&str>, no_config: bool) -> Vec<String> {
    if no_config {
        return Vec::new();
    }
    let mut out = config_file_switches(command);
    if let Some(env) = std::env::var_os("RARINISWITCHES") {
        out.extend(
            env.to_string_lossy()
                .split_whitespace()
                .map(|s| s.to_string()),
        );
    }
    out
}
/// Lower-value WinRAR switches accepted for CLI parity. Most are no-ops
/// in this implementation (platform-specific or informational); a few
/// are wired in `rar`/`unrar`:
/// - `owner` (`-ow`): save owner/group on Unix (numeric ids)
/// - `ts_preserve` (`-tsp`): restore source access times on Unix
/// - `log_errors` (`-ilog`): append errors to a log file
#[derive(Args, Default)]
pub struct MiscSwitches {
    /// Message detail flags (`-idc`/`-idd`/`-idn`/`-idp`; accepted,
    /// `-idq` is the only effective message switch here)
    #[arg(global = true, long = "id", value_name = "FLAG", action = clap::ArgAction::Append)]
    #[allow(dead_code)]
    pub id_flags: Vec<String>,
    /// Clear the Archive attribute after archiving (`-ac`; Windows-only)
    #[arg(global = true, long = "clear-attr")]
    #[allow(dead_code)]
    pub clear_attr: bool,
    /// Ignore file attributes (`-ai`; we never set them on extract)
    #[arg(global = true, long = "ignore-attr")]
    #[allow(dead_code)]
    pub ignore_attr: bool,
    /// Exclude/include attribute masks (`-e[+]<attr>`, repeatable)
    #[arg(
        global = true,
        long = "exclude-attrs",
        value_name = "MASK",
        action = clap::ArgAction::Append
    )]
    pub exclude_attrs: Vec<String>,
    /// Skip encrypted members instead of stopping (`-mes`)
    #[arg(global = true, long = "skip-encrypted")]
    pub skip_encrypted: bool,
    /// Save NTFS streams (`-os`; Windows-only)
    #[arg(global = true, long = "save-streams")]
    pub save_streams: bool,
    /// Only add files with the Archive attribute set (`-ao`; Windows-only,
    /// accepted)
    #[arg(global = true, long = "archive-attr")]
    #[allow(dead_code)]
    pub archive_attr: bool,
    /// Set the NTFS Compressed attribute on extracted files (`-oc`;
    /// Windows-only, accepted)
    #[arg(global = true, long = "ntfs-compressed")]
    #[allow(dead_code)]
    pub ntfs_compressed: bool,
    /// Use large memory pages (`-mlp`; accepted)
    #[arg(global = true, long = "large-pages")]
    #[allow(dead_code)]
    pub large_pages: bool,
    /// Open shared files (`-dh`; accepted)
    #[arg(global = true, long = "shared-files")]
    #[allow(dead_code)]
    pub shared_files: bool,
    /// Charset for list files (`-sc<charset>l`; accepted)
    #[arg(
        global = true,
        long = "charset",
        value_name = "SET",
        overrides_with = "charset"
    )]
    #[allow(dead_code)]
    pub charset: Option<String>,
    /// Use CRC32 hash records (`-htc`; the default, accepted on every
    /// command like WinRAR)
    #[arg(global = true, long = "hash-crc")]
    #[allow(dead_code)]
    pub hash_crc: bool,
    /// Disable / enable `@listfile` processing (`-@` / `-@+`)
    #[arg(
        global = true,
        long = "list-files",
        value_name = "+",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "",
        overrides_with = "list_files"
    )]
    pub list_files: Option<String>,
    /// Exclude mask (repeatable, like `-x<mask>`); global, as in WinRAR
    #[arg(
        global = true,
        long = "exclude",
        value_name = "MASK",
        action = clap::ArgAction::Append
    )]
    pub exclude_masks: Vec<String>,
    /// Include mask (repeatable, like `-n<mask>`); global, as in WinRAR
    #[arg(
        global = true,
        long = "include",
        value_name = "MASK",
        action = clap::ArgAction::Append
    )]
    pub include_masks: Vec<String>,
    /// Exclude masks read from a list file (repeatable, like `-x@listfile`)
    #[arg(
        global = true,
        long = "exclude-list",
        value_name = "FILE",
        action = clap::ArgAction::Append
    )]
    pub exclude_list_files: Vec<String>,
    /// Include masks read from a list file (repeatable, like `-n@listfile`)
    #[arg(
        global = true,
        long = "include-list",
        value_name = "FILE",
        action = clap::ArgAction::Append
    )]
    pub include_list_files: Vec<String>,
    /// Allow potentially incompatible names (`-oni`; Windows-only)
    #[arg(global = true, long = "allow-names")]
    #[allow(dead_code)]
    pub allow_names: bool,
    /// Task priority and sleep (`-ri<P>[:<S>]`; Windows-only)
    #[arg(
        global = true,
        long = "priority",
        value_name = "P[:S]",
        overrides_with = "priority"
    )]
    #[allow(dead_code)]
    pub priority: Option<String>,
    /// Pause before each volume (`-vp`; no interactive prompts here)
    #[arg(global = true, long = "pause-volumes")]
    #[allow(dead_code)]
    pub pause_volumes: bool,
    /// Bare `-v`: volume-size autodetection on create (a fixed disk yields a
    /// single archive, which is what we do) and "list every volume" on
    /// `l`/`v`.
    #[arg(global = true, long = "auto-volumes")]
    pub auto_volumes: bool,
    /// Abort a long operation once this many seconds have elapsed
    /// (`-limt<sec>`; WinRAR reports exit 15).
    #[arg(global = true, long = "time-limit", value_name = "SEC")]
    pub time_limit: Option<u64>,
    /// Abort extraction once cumulative bytes written to disk would exceed
    /// SIZE (`-limd<size>`; WinRAR reports exit 15; `0` or bare removes the
    /// limit)
    #[arg(global = true, long = "disk-write-limit", value_name = "SIZE", value_parser = |s: &str| parse_size(s, SizeSyntax::WinRarLimit))]
    pub disk_write_limit: Option<u64>,
    /// Abort extraction when a compressed member's decoding dictionary
    /// exceeds SIZE (`-limm<size>`; WinRAR reports exit 15; `0` or bare
    /// removes the limit)
    #[arg(global = true, long = "memory-limit", value_name = "SIZE", value_parser = |s: &str| parse_size(s, SizeSyntax::WinRarLimit))]
    pub memory_limit: Option<u64>,
    /// Erase disk contents before creating volume (`-vd`; removable
    /// media only, never touched)
    #[arg(global = true, long = "erase-disk")]
    #[allow(dead_code)]
    pub erase_disk: bool,
    /// Save identical files as references (`-oi[0-4][:<minsize>]`; create
    /// side; accepted as a no-op on extraction)
    #[arg(global = true, long = "identical", value_name = "OPTS", num_args = 0..=1, default_missing_value = "", require_equals = true, overrides_with = "identical")]
    pub identical: Option<String>,
    /// Propagate Mark of the Web from the archive to extracted files
    /// (`-om[-|1][=ext;ext]`; Windows only)
    #[arg(global = true, long = "mark-web", value_name = "OPTS", num_args = 0..=1, default_missing_value = "", require_equals = true, overrides_with = "mark_web")]
    pub mark_web: Option<String>,
    /// Encryption parameters (`-me<par>`; accepted)
    #[arg(
        global = true,
        long = "me",
        value_name = "PAR",
        overrides_with = "me_params"
    )]
    #[allow(dead_code)]
    pub me_params: Option<String>,
    /// Skip symbolic links when archiving or extracting (`-ol-`)
    #[arg(global = true, long = "skip-links")]
    pub skip_links: bool,
    /// Extract links with dangerous targets as-is (`-ola`; disables the
    /// link safety checks)
    #[arg(global = true, long = "unsafe-links")]
    pub unsafe_links: bool,
    /// Freshen files (`-f`; `a -f` is equivalent to the `f` command)
    #[arg(global = true, long = "freshen")]
    pub freshen: bool,
    /// Update files (`-u`; `a -u` is equivalent to the `u` command)
    #[arg(global = true, long = "update-files")]
    pub update_files: bool,
    /// Lock the archive (`-k`)
    #[arg(global = true, long = "lock")]
    pub lock: bool,
    /// How the solid chain splits (`-sd`/`-sv`/`-se`, also `-s=d`/`-s=v`/
    /// `-s=e`): `continuous` keeps the statistics across the whole archive,
    /// `volume` resets them at each volume boundary and `extension` resets
    /// them when the member's file extension changes. Any of them enables
    /// solid mode; `off` is the unset default (`-s`/`-s=` are the only other
    /// enablers, so a bare `-sd` must not collapse into the default).
    /// Accepted on every command, like WinRAR's parser.
    #[arg(
        global = true,
        long = "solid-reset",
        value_name = "MODE",
        default_value = "off",
        value_parser = ["off", "continuous", "volume", "extension"]
    )]
    pub solid_reset: String,
    /// Read the comment from a file (`-z<file>`; a bare `-z` reads stdin).
    /// Used by the comment and create commands, accepted and ignored
    /// elsewhere
    #[arg(global = true, long = "comment-file", value_name = "FILE")]
    #[allow(dead_code)]
    pub comment_file: Option<String>,
    /// Write archive/file names to a log file (`-log[AFPU]*[=name]`; rar
    /// only — UnRAR rejects the switch like the official one)
    #[arg(global = true, long = "log", value_name = "SPEC", action = clap::ArgAction::Append)]
    pub log_specs: Vec<String>,
    /// Archive metadata save/restore (`-am[s,r]`; accepted)
    #[arg(
        global = true,
        long = "archive-meta",
        value_name = "SPEC",
        overrides_with = "archive_meta"
    )]
    #[allow(dead_code)]
    pub archive_meta: Option<String>,
    /// Preserve the archive's original name and creation time (`-am[s]`).
    #[arg(global = true, long = "save-archive-metadata")]
    pub save_archive_metadata: bool,
    /// Rename the archive back to its saved name and time (`-amr`, `ch`).
    #[arg(global = true, long = "restore-archive-meta")]
    pub restore_archive_meta: bool,
    /// Log errors to a file (`-ilog[name]`; default `rar.log`)
    #[arg(global = true, long = "log-errors", num_args = 0..=1, default_missing_value = "", require_equals = true, overrides_with = "log_errors")]
    pub log_errors: Option<String>,
    /// File version control (`-ver[n]`; keep old versions on update)
    #[arg(global = true, long = "version-control", value_name = "N")]
    pub version_control: Option<String>,
    /// Save owner/group on Unix (`-ow`)
    #[arg(global = true, long = "owner")]
    pub owner: bool,
    /// Preserve the source files' access time when archiving (`-tsp`)
    #[arg(global = true, long = "ts-preserve")]
    pub ts_preserve: bool,
    /// Display the version and quit (`-iver`)
    #[arg(global = true, long = "version-info")]
    pub version_info: bool,
    /// Ignore the configuration file and RARINISWITCHES (`-cfg-`)
    #[arg(global = true, long = "no-config")]
    #[allow(dead_code)]
    pub no_config: bool,
    /// Send archive by email (`-ieml[.][addr]`; never performed)
    #[arg(global = true, long = "email", value_name = "ADDR")]
    #[allow(dead_code)]
    pub email: Option<String>,
    /// Turn the PC off after the operation (`-ioff[n]`; never performed)
    #[arg(global = true, long = "power-off", value_name = "N")]
    #[allow(dead_code)]
    pub power_off: Option<String>,
    /// Notification sounds (`-isnd[-]`; no sounds are played)
    #[arg(global = true, long = "sound", value_name = "FLAG")]
    #[allow(dead_code)]
    pub sound: Option<String>,
}

impl MiscSwitches {
    #[allow(dead_code)] // only the `rar` binary consumes these
    /// `-ams` (and bare `-am`) asks the writer to save the archive's
    /// original name and creation time. The legacy `--archive-meta=<spec>`
    /// spelling is kept for compatibility.
    pub fn saves_archive_metadata(&self) -> bool {
        self.save_archive_metadata || matches!(self.archive_meta.as_deref(), Some("") | Some("s"))
    }

    /// `-amr`: restore the saved name and time (`ch` only).
    #[allow(dead_code)]
    pub fn restores_archive_metadata(&self) -> bool {
        self.restore_archive_meta || matches!(self.archive_meta.as_deref(), Some("r"))
    }
}

/// Exact rar switch spellings and the clap long option they map to. A long
/// value may already carry its own `=value` (`-ad1`, `-o+`), `-idq` maps to
/// `--quiet` (informational messages only) and `-inul` to `--silent` (every
/// message, errors included, matching the official switch).
const EXACT_SWITCHES: &[(&str, &str)] = &[
    ("-da", "--delete-archive"),
    ("-df", "--delete-after"),
    ("-t", "--test-after"),
    ("-as", "--sync-archive"),
    ("-ds", "--no-sort"),
    ("-se", "--solid-reset=extension"),
    ("-sv", "--solid-reset=volume"),
    ("-sd", "--solid-reset=continuous"),
    ("-so", "--stdout"),
    ("-htb", "--blake2"),
    ("-htc", "--hash-crc"),
    ("-ao", "--archive-attr"),
    ("-oc", "--ntfs-compressed"),
    ("-mlp", "--large-pages"),
    ("-m", "--level"),
    ("-p", "--password-prompt"),
    ("-p-", "--password="),
    ("-hp", "--header-encrypt"),
    ("-ag", "--auto-name"),
    ("-dh", "--shared-files"),
    ("-dr", "--recycle-bin"),
    ("-dw", "--wipe"),
    ("-vp", "--pause-volumes"),
    ("-vd", "--erase-disk"),
    ("-vn", "--old-numbering"),
    ("-v-", "--no-volumes"),
    ("-v", "--auto-volumes"),
    ("-s", "--solid"),
    ("-ep", "--basename-only"),
    ("-ep1", "--exclude-base-dir"),
    ("-ep2", "--full-paths"),
    ("-ep3", "--full-paths-drive"),
    ("-r", "--recurse"),
    ("-r0", "--recurse-zero"),
    ("-r-", "--no-recurse"),
    ("-cl", "--lowercase"),
    ("-cu", "--uppercase"),
    ("-y", "--yes"),
    ("-idq", "--quiet"),
    ("-inul", "--silent"),
    ("-ierr", "--err"),
    ("-iver", "--version-info"),
    ("-cfg-", "--no-config"),
    ("-idc", "--id=c"),
    ("-idd", "--id=d"),
    ("-idn", "--id=n"),
    ("-idp", "--id=p"),
    ("-@", "--list-files="),
    ("-@-", "--list-files="),
    ("-@+", "--list-files=+"),
    ("-ac", "--clear-attr"),
    ("-ai", "--ignore-attr"),
    ("-os", "--save-streams"),
    ("-oni", "--allow-names"),
    ("-ow", "--owner"),
    ("-o+", "--overwrite=always"),
    ("-o-", "--overwrite=never"),
    ("-o", "--overwrite=ask"),
    ("-or", "--auto-rename"),
    ("-kb", "--keep-broken"),
    ("-tk", "--keep-time"),
    ("-tl", "--set-latest-time"),
    ("-tsp", "--ts-preserve"),
    ("-ol-", "--skip-links"),
    ("-ola", "--unsafe-links"),
    ("-ol", "--links"),
    ("-oh", "--hardlinks"),
    ("-f", "--freshen"),
    ("-u", "--update-files"),
    ("-k", "--lock"),
    ("-ed1", "--no-empty-dirs1"),
    ("-ed", "--no-empty-dirs"),
    ("-c-", "--no-comment"),
    ("-ad", "--append-dir"),
    ("-ad1", "--append-dir=1"),
    ("-ad2", "--append-dir=2"),
];

/// Prefix rar switches and the `--long=` template their remainder is
/// appended to. **Sorted by descending prefix length** so a longer, more
/// specific switch always wins (`-mcl` before `-mc`, `-ver` before `-v`,
/// `-ep4` before `-e`); `prefix_table_is_longest_first` pins the order.
const PREFIX_SWITCHES: &[(&str, &str)] = &[
    ("-ieml", "--email="),
    ("-ilog", "--log-errors="),
    ("-ioff", "--power-off="),
    ("-isnd", "--sound="),
    ("-limd", "--disk-write-limit="),
    ("-limm", "--memory-limit="),
    ("-limt", "--time-limit="),
    ("-mcl", "--long-match="),
    ("-mdx", "--dict-extract="),
    ("-ep4", "--exclude-prefix="),
    ("-sfx", "--sfx-module="),
    ("-ver", "--version-control="),
    // `-mes` is the only supported `-me` parameter and is its own switch;
    // it must be matched before the `-me` prefix form (and, like every
    // four-character prefix, before the three-character entries).
    ("-mes", "--skip-encrypted"),
    ("-ams", "--save-archive-metadata"),
    ("-amr", "--restore-archive-meta"),
    ("-log", "--log="),
    ("-mt", "--threads="),
    ("-ms", "--store-types="),
    ("-mc", "--mc="),
    ("-me", "--me="),
    ("-ma", "--archive-format="),
    ("-md", "--dict-size="),
    ("-ap", "--archive-path="),
    ("-x@", "--exclude-list="),
    ("-n@", "--include-list="),
    ("-hp", "--header-encrypt="),
    ("-rv", "--recovery-volumes="),
    ("-sc", "--charset="),
    ("-ri", "--priority="),
    ("-oi", "--identical="),
    ("-om", "--mark-web="),
    ("-am", "--archive-meta="),
    ("-op", "--output-path="),
    ("-ta", "--after="),
    ("-tb", "--before="),
    ("-tn", "--tn-filter="),
    ("-to", "--to-filter="),
    ("-tk", "--keep-time="),
    ("-ts", "--ts="),
    ("-ag", "--auto-name="),
    ("-sl", "--size-less="),
    ("-sm", "--size-more="),
    ("-si", "--stdin-name="),
    ("-m", "--level="),
    ("-p", "--password="),
    ("-v", "--volume-size="),
    ("-x", "--exclude="),
    ("-n", "--include="),
    ("-w", "--work-dir="),
    ("-e", "--exclude-attrs="),
    ("-z", "--comment-file="),
];

/// Normalize rar-style switches (`-htb`, `-ep1`, `-m3`, `-ap<path>`, ...)
/// into clap long options. clap short flags are single characters, so the
/// multi-character rar forms are mapped here; the single-character forms
/// (`-m`, `-p`, `-v`, `-s`) keep their rar spelling via `short`.
///
/// Simple spellings live in `EXACT_SWITCHES` and `PREFIX_SWITCHES`; only
/// the three that need real logic stay as code below.
/// Expand a combined `-id` switch into its letters.
///
/// WinRAR accepts `-idcdp` as one token meaning `-idc -idd -idp`, but
/// [`normalize_switch`] maps one token to one long option, so the split has to
/// happen first. Only letters WinRAR defines for `-id` are split (`c`, `d`,
/// `n`, `p`, `q`); anything else is left alone and rejected by clap as before.
#[allow(dead_code)] // shared by both binaries; only `rar` expands `-id*`
pub fn expand_id_switch(arg: &str) -> Vec<String> {
    if let Some(rest) = arg.strip_prefix("-id")
        && rest.chars().count() > 1
        && rest
            .chars()
            .all(|c| matches!(c, 'c' | 'd' | 'n' | 'p' | 'q'))
    {
        return rest.chars().map(|c| format!("-id{c}")).collect();
    }
    vec![arg.to_string()]
}

pub fn normalize_switch(arg: &str) -> String {
    // Official `rar`/`unrar` answer `-?` with the command and switch help —
    // the same display clap renders for `--help` — so translate the WinRAR
    // spelling onto it. `--help` is already a clap flag everywhere (root and
    // subcommands), so this works with and without a command and exits 0.
    if arg == "-?" {
        return "--help".into();
    }
    // `-s=<mode>` maps one letter to a full long; `-qo` distinguishes `-`;
    // and `-rr` mixes a percent (`-rr10%`, bare `-rr`/`-rr%` = 3%) with a
    // legacy RAR4 parity-sector count (`-rr10`), which `create` turns into a
    // percentage for RAR5. All three are measured against 6.23.
    if arg == "-s-" {
        return "--no-solid".into();
    }
    if let Some(rest) = arg.strip_prefix("-s=") {
        return match rest {
            "d" => "--solid-reset=continuous".into(),
            "v" => "--solid-reset=volume".into(),
            "e" => "--solid-reset=extension".into(),
            other => format!("--solid-params={other}"),
        };
    }
    if let Some(rest) = arg.strip_prefix("-qo") {
        return match rest {
            "-" => "--no-quick-open".into(),
            // A bare `-qo` spells out WinRAR's default (a record only where a
            // long data run earns one); `-qo+` forces it everywhere.
            "" => "--quick-open-auto".into(),
            _ => "--quick-open".into(),
        };
    }
    // A bare `-rv` (no count) asks for WinRAR's 10% default; keep the value
    // attached so the archive positional is not eaten as the count.
    if arg == "-rv" {
        return "--recovery-volumes=10%".into();
    }
    if let Some(rest) = arg.strip_prefix("-rr") {
        match rest.strip_suffix('%') {
            Some("") => return "--recovery-percent=3".into(),
            Some(percent) => return format!("--recovery-percent={percent}"),
            None => {}
        }
        if rest.is_empty() {
            return "--recovery-percent=3".into();
        }
        return format!("--recovery-sectors={rest}");
    }

    for &(switch, long) in EXACT_SWITCHES {
        if switch == arg {
            return long.to_string();
        }
    }
    for &(prefix, long) in PREFIX_SWITCHES {
        if let Some(rest) = arg.strip_prefix(prefix) {
            return format!("{long}{rest}");
        }
    }
    arg.to_string()
}

/// Parse the normalized `--mark-web` value (`-om[-|1][=ext;ext]`), or `None`
/// when the switch is absent.
pub fn mark_web(spec: Option<&str>) -> Result<Option<rar_rs::MarkOfTheWeb>, String> {
    match spec {
        Some(spec) => parse_mark_web(spec),
        None => Ok(None),
    }
}

/// `-ver[n]` selection (see [`crate::cli::archive_ops::VersionSelection`]): absent = the
/// current version only, bare `-ver` = every version (`name;N` kept in the
/// output name), `-verN` = version `N` only under the plain name (WinRAR).
pub fn version_selection(
    spec: Option<&str>,
) -> Result<crate::cli::archive_ops::VersionSelection, String> {
    match spec {
        None => Ok(crate::cli::archive_ops::VersionSelection::Current),
        Some("") => Ok(crate::cli::archive_ops::VersionSelection::All),
        Some(value) => value
            .parse::<u64>()
            .map(crate::cli::archive_ops::VersionSelection::Only)
            .map_err(|_| format!("invalid -ver value: {value}")),
    }
}

/// Parse the normalized `--mark-web` value (`-om[-|1][=ext;ext]`).
///
/// Returns `Ok(None)` for the off form (`-om-`); the extension list, when
/// present, is lowercased and stripped of leading dots.
pub fn parse_mark_web(spec: &str) -> Result<Option<rar_rs::MarkOfTheWeb>, String> {
    let (flags, list) = match spec.split_once('=') {
        Some((flags, list)) => (flags, Some(list)),
        None => (spec, None),
    };
    let all_fields = match flags {
        "" => false,
        "1" => true,
        "-" => return Ok(None),
        other => return Err(format!("Unknown option: om{other}")),
    };
    let extensions = list.and_then(|list| {
        let extensions: Vec<String> = list
            .split(';')
            .map(|ext| ext.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|ext| !ext.is_empty())
            .collect();
        (!extensions.is_empty()).then_some(extensions)
    });
    let mark = rar_rs::MarkOfTheWeb {
        all_fields,
        extensions,
    };
    Ok(Some(mark))
}

/// Print an informational message unless quiet mode is on (errors and
/// requested output — listings, prints — always print). With `-ierr` the
/// message goes to stderr.
#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => {
        if !$crate::cli::output::QUIET.load(std::sync::atomic::Ordering::Relaxed) {
            if $crate::cli::output::ERR.load(std::sync::atomic::Ordering::Relaxed) {
                eprintln!($($arg)*);
            } else {
                println!($($arg)*);
            }
        }
    };
}

/// Delete the source directories an archiving run took, deepest first.
///
/// WinRAR's `-df` removes the source directories too, not just the files it
/// archived: `Rar.exe a -df arc.rar src` leaves nothing behind, and a
/// directory that still holds files the archive did not take (an `-x`
/// exclusion, say) prints `Cannot delete src\sub` / `Directory is not empty`
/// and keeps exit 0. Only a failure to delete a *file* is an error.
#[allow(dead_code)] // only `rar` archives; `unrar` shares this module
pub fn delete_empty_source_dirs<'a>(dirs: impl IntoIterator<Item = &'a std::path::Path>) {
    let mut dirs: Vec<&std::path::Path> = dirs.into_iter().collect();
    dirs.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    dirs.dedup();
    for dir in dirs {
        match std::fs::remove_dir(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            // Not empty, or in use: WinRAR warns and carries on.
            Err(_) => {}
        }
    }
}

/// `-da`: remove the archive after extraction, WinRAR 7.30 style — the whole
/// volume set plus the `.rev` recovery volumes of the set. It runs once the
/// extraction completed (WinRAR deletes even when every member was skipped); a
/// failed extraction returns early and never reaches it.
pub fn delete_archive_set(archive: &str) -> crate::cli::error::CliResult<()> {
    let path = std::path::Path::new(archive);
    let mut victims: Vec<std::path::PathBuf> = rar_rs::discover_volumes(path);
    if victims.is_empty() {
        victims.push(path.to_path_buf());
    }
    // `.rev` recovery volumes share the set's base name: derive it from the
    // first volume (`arc.part01.rar` / `arc.rar` / `arc.r00` -> `arc`) and take
    // only names continuing it with `.` or a digit, so an unrelated
    // `arc_other.rev` is left alone.
    if let (Some(parent), Some(name)) = (victims[0].parent(), victims[0].file_name())
        && let Some(base) = volume_base(&name.to_string_lossy())
        && let Ok(entries) = std::fs::read_dir(if parent.as_os_str().is_empty() {
            std::path::Path::new(".")
        } else {
            parent
        })
    {
        let lower_base = base.to_ascii_lowercase();
        for entry in entries.flatten() {
            let stem = entry.file_name().to_string_lossy().into_owned();
            let lower = stem.to_ascii_lowercase();
            if !lower.ends_with(".rev") || !lower.starts_with(&lower_base) {
                continue;
            }
            let rest = &stem[base.len()..];
            if rest.starts_with('.') || rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                victims.push(entry.path());
            }
        }
    }
    victims.sort();
    victims.dedup();
    for victim in &victims {
        std::fs::remove_file(victim).map_err(|error| {
            crate::cli::error::CliError::with_code(
                format!("-da: cannot delete {}: {error}", victim.display()),
                crate::cli::error::EXIT_DELETE,
            )
        })?;
    }
    Ok(())
}

/// Volume base name of `arc.part01.rar` / `arc.rar` / `arc.r00`, or `None` when
/// the name is none of the set-naming shapes.
fn volume_base(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    if let Some(rest) = lower.strip_suffix(".rar") {
        if let Some(part) = rest.rfind(".part") {
            let digits = &rest[part + 5..];
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                return Some(name[..part].to_string());
            }
        }
        return Some(name[..rest.len()].to_string());
    }
    let bytes = lower.as_bytes();
    if bytes.len() >= 5
        && bytes[bytes.len() - 4] == b'.'
        && (b'r'..=b'z').contains(&bytes[bytes.len() - 3])
        && bytes[bytes.len() - 2].is_ascii_digit()
        && bytes[bytes.len() - 1].is_ascii_digit()
    {
        return Some(name[..name.len() - 4].to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{
        SizeSyntax, command_name, merge_default_switches, normalize_switch, parse_size,
        parse_threads, switches_after_command, value_options,
    };
    use std::collections::HashSet;

    #[test]
    fn winrar_volume_sizes_use_their_own_units_and_fractions() {
        let parse = |s| parse_size(s, SizeSyntax::WinRarVolume);
        assert_eq!(parse("100k"), Ok(102_400));
        assert_eq!(parse("100K"), Ok(100_000));
        assert_eq!(parse("1m"), Ok(1_048_576));
        assert_eq!(parse("1M"), Ok(1_000_000));
        assert_eq!(parse("1.5m"), Ok(1_572_864));
        assert_eq!(parse("1.5k"), Ok(1_536));
        assert_eq!(parse("100000"), Ok(100_000_000));
        assert_eq!(parse("512b"), Ok(512));
        assert!(parse("1.5x").is_err());
        assert!(parse("-1m").is_err());
    }

    #[test]
    fn limd_sizes_match_winrar_units_and_empty_means_unlimited() {
        let parse = |s| parse_size(s, SizeSyntax::WinRarLimit);
        assert_eq!(parse(""), Ok(0));
        assert_eq!(parse("0"), Ok(0));
        assert_eq!(parse("1000"), Ok(1000));
        assert_eq!(parse("1000b"), Ok(1000));
        assert_eq!(parse("1.5k"), Ok(1536));
        assert_eq!(parse("1.5K"), Ok(1500));
        assert_eq!(parse("1m"), Ok(1_048_576));
        assert_eq!(parse("1M"), Ok(1_000_000));
        assert_eq!(parse("1g"), Ok(1_073_741_824));
        assert_eq!(parse("1G"), Ok(1_000_000_000));
        assert!(parse("1.5x").is_err());
        assert!(parse("-1").is_err());
        assert!(parse("nan").is_err());
    }

    #[test]
    fn mcl_is_normalized_before_the_shorter_mc_prefix() {
        assert_eq!(normalize_switch("-mcl"), "--long-match=");
        assert_eq!(normalize_switch("-mcl123"), "--long-match=123");
        assert_eq!(normalize_switch("-mc123"), "--mc=123");
    }

    #[test]
    fn password_switch_forms_remain_distinct() {
        assert_eq!(normalize_switch("-p"), "--password-prompt");
        assert_eq!(normalize_switch("-p-"), "--password=");
        assert_eq!(normalize_switch("-psecret"), "--password=secret");
    }

    #[test]
    fn mdx_size_parsing_checks_units_validation_and_overflow() {
        let parse = |s| parse_size(s, SizeSyntax::ExtractionDict);
        for (spec, want) in [
            ("128k", 128 * 1024),
            ("2m", 2 * 1024 * 1024),
            ("2", 2 * 1024 * 1024 * 1024),
            ("129m", 129 * 1024 * 1024),
            ("513m", 513 * 1024 * 1024),
            ("1.5g", 1024 * 1024 * 1024),
            ("5.5g", 5 * 1024 * 1024 * 1024),
        ] {
            assert_eq!(parse(spec), Ok(want), "{spec}");
        }
        for bad in [
            "0",
            "0g",
            "64k",
            "2k",
            "3m",
            "600m",
            "3g",
            "1.",
            ".5g",
            "18446744073709551615g",
        ] {
            assert!(parse(bad).is_err(), "{bad} must be rejected");
        }
    }

    #[test]
    fn md_extraction_size_defaults_to_mebibytes() {
        let parse = |s| parse_size(s, SizeSyntax::DictionaryMebi);
        assert_eq!(parse("5"), Err("invalid dictionary size: 5".to_string()));
        assert_eq!(parse("4"), Ok(4 * 1024 * 1024));
        assert_eq!(parse("1.9"), Ok(1024 * 1024));
        assert_eq!(parse("2.5m"), Ok(2 * 1024 * 1024));
        assert_eq!(parse("5g"), Ok(5 * 1024 * 1024 * 1024));
        assert_eq!(parse("5.001G"), Ok(5 * 1024 * 1024 * 1024));
        assert!(parse("18446744073709551615g").is_err());
        assert!(parse("3g").is_err());
    }

    /// Any positive count, no upper cap (deliberate divergence from official,
    /// which rejects `-mt65`+); zero and non-numbers are rejected. The worker
    /// pool clamps large values to the host, so `-mt100` is fine.
    #[test]
    fn thread_count_is_any_positive_integer() {
        assert_eq!(parse_threads("1"), Ok(1));
        assert_eq!(parse_threads("100"), Ok(100));
        assert_eq!(parse_threads("65535"), Ok(65535));
        for bad in ["0", "-1", "1.5", ""] {
            assert!(parse_threads(bad).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn attached_si_value_normalizes() {
        assert_eq!(normalize_switch("-sidata.bin"), "--stdin-name=data.bin");
        assert_eq!(normalize_switch("-si"), "--stdin-name=");
        assert_eq!(normalize_switch("-@"), "--list-files=");
        assert_eq!(normalize_switch("-@+"), "--list-files=+");
    }

    #[test]
    fn command_scan_skips_option_values() {
        let cmd = clap::Command::new("t")
            .arg(
                clap::Arg::new("work")
                    .long("work-dir")
                    .action(clap::ArgAction::Set),
            )
            .subcommand(
                clap::Command::new("a").arg(
                    clap::Arg::new("level")
                        .long("level")
                        .action(clap::ArgAction::Set),
                ),
            );
        let options = value_options(&cmd);
        let args: Vec<String> = ["--work-dir", ".", "--level", "5", "a", "arc.rar"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(command_name(&args, &options).as_deref(), Some("a"));
        // Root switches stay before the command; subcommand switches move
        // behind it with their split values attached.
        assert_eq!(
            switches_after_command(args, &cmd),
            ["--work-dir", ".", "a", "--level", "5", "arc.rar"]
        );
    }

    #[test]
    fn undeclared_switch_takes_its_split_value_with_it() {
        // `--level` belongs to `a`, so on `l` it is not declared. Both the
        // switch and the value it was spelled with must go, or the value would
        // be read as the archive positional.
        let cmd = clap::Command::new("t")
            .subcommand(
                clap::Command::new("a").arg(
                    clap::Arg::new("level")
                        .long("level")
                        .action(clap::ArgAction::Set),
                ),
            )
            .subcommand(
                clap::Command::new("l").arg(clap::Arg::new("archive").action(clap::ArgAction::Set)),
            );
        let args: Vec<String> = ["l", "--level", "5", "arc.rar"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(switches_after_command(args, &cmd), ["l", "arc.rar"]);

        // A switch the command does declare keeps its value.
        let cmd = clap::Command::new("t").subcommand(
            clap::Command::new("l")
                .arg(
                    clap::Arg::new("dest")
                        .long("dest")
                        .action(clap::ArgAction::Set),
                )
                .arg(clap::Arg::new("archive").action(clap::ArgAction::Set)),
        );
        let args: Vec<String> = ["l", "--dest", "out", "arc.rar"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            switches_after_command(args, &cmd),
            ["l", "--dest", "out", "arc.rar"]
        );
    }

    #[test]
    fn default_switches_dedupe_keeps_the_last_value() {
        let options = HashSet::new();
        let merged = merge_default_switches(
            vec!["--level=1".into(), "--level=5".into()],
            vec!["a".into(), "arc.rar".into()],
            &options,
        );
        assert_eq!(merged, ["a", "--level=5", "arc.rar"]);

        let options: HashSet<String> = ["--password".to_string()].into_iter().collect();
        let merged = merge_default_switches(
            vec![
                "--password".into(),
                "old".into(),
                "--password".into(),
                "new".into(),
            ],
            vec!["a".into(), "arc.rar".into()],
            &options,
        );
        assert_eq!(merged, ["a", "--password", "new", "arc.rar"]);
    }

    /// The prefix scan relies on the table being sorted by descending prefix
    /// length: a shorter entry before a longer one would shadow it.
    #[test]
    fn prefix_table_is_longest_first() {
        use super::PREFIX_SWITCHES;
        for pair in PREFIX_SWITCHES.windows(2) {
            assert!(
                pair[0].0.len() >= pair[1].0.len(),
                "{} must not precede {}",
                pair[1].0,
                pair[0].0
            );
        }
    }

    /// The order-sensitive mappings a hand-ordered if-chain used to encode:
    /// a longer prefix must win, and an exact spelling must beat a prefix.
    #[test]
    fn switch_tables_resolve_the_order_sensitive_forms() {
        for (input, expected) in [
            ("-mlp", "--large-pages"),
            ("-mcl5", "--long-match=5"),
            ("-mc5", "--mc=5"),
            ("-mdx10m", "--dict-extract=10m"),
            ("-md1m", "--dict-size=1m"),
            ("-ma4", "--archive-format=4"),
            ("-msjpg", "--store-types=jpg"),
            ("-mt8", "--threads=8"),
            ("-m5", "--level=5"),
            ("-m", "--level"),
            ("-ver5", "--version-control=5"),
            ("-vn", "--old-numbering"),
            ("-v-", "--no-volumes"),
            ("-v", "--auto-volumes"),
            ("-v5m", "--volume-size=5m"),
            ("-limt10", "--time-limit=10"),
            ("-limd1.5k", "--disk-write-limit=1.5k"),
            ("-limd", "--disk-write-limit="),
            ("-limm1.5k", "--memory-limit=1.5k"),
            ("-limm", "--memory-limit="),
            ("-log=name", "--log==name"),
            ("-ep4src", "--exclude-prefix=src"),
            ("-ep2", "--full-paths"),
            ("-e+rh", "--exclude-attrs=+rh"),
            ("-s", "--solid"),
            ("-s-", "--no-solid"),
            ("-se", "--solid-reset=extension"),
            ("-s=e", "--solid-reset=extension"),
            ("-s=x", "--solid-params=x"),
            ("-scuc", "--charset=uc"),
            ("-si-", "--stdin-name=-"),
            ("-sl1k", "--size-less=1k"),
            ("-sm1k", "--size-more=1k"),
            ("-sfxmod", "--sfx-module=mod"),
            ("-t", "--test-after"),
            ("-tsp", "--ts-preserve"),
            ("-ts1", "--ts=1"),
            ("-tk", "--keep-time"),
            ("-tk20250101", "--keep-time=20250101"),
            ("-p", "--password-prompt"),
            ("-p-", "--password="),
            ("-psecret", "--password=secret"),
            ("-qo", "--quick-open-auto"),
            ("-qo+", "--quick-open"),
            ("-qo-", "--no-quick-open"),
            ("-rr", "--recovery-percent=3"),
            ("-rr%", "--recovery-percent=3"),
            ("-rr10%", "--recovery-percent=10"),
            ("-rr10", "--recovery-sectors=10"),
            ("-ol-", "--skip-links"),
            ("-ola", "--unsafe-links"),
            ("-ol", "--links"),
            ("-o+", "--overwrite=always"),
            ("-o-", "--overwrite=never"),
            ("-o", "--overwrite=ask"),
            ("-or", "--auto-rename"),
            ("-opout", "--output-path=out"),
            ("-x@list", "--exclude-list=list"),
            ("-n@list", "--include-list=list"),
            ("-x*.tmp", "--exclude=*.tmp"),
            ("-n*.txt", "--include=*.txt"),
            ("-iemlme@x", "--email=me@x"),
            ("-ioff60", "--power-off=60"),
            ("-isnd-", "--sound=-"),
            ("-ilogerr", "--log-errors=err"),
            ("-hp", "--header-encrypt"),
            ("-hpsecret", "--header-encrypt=secret"),
            ("-rv3", "--recovery-volumes=3"),
            ("-agfmt", "--auto-name=fmt"),
            ("-mes", "--skip-encrypted"),
            ("-ams", "--save-archive-metadata"),
            ("-amr", "--restore-archive-meta"),
        ] {
            assert_eq!(normalize_switch(input), expected, "{input}");
        }
        // An unknown switch is left for clap to reject.
        assert_eq!(normalize_switch("-unknown"), "-unknown");
    }
}
