//! Shared argument processing for `rar` and `unrar`: merge defaults, locate
//! the command and reorder switches according to the clap command tree.

mod compatibility;
mod sizes;
mod switches;

pub use compatibility::{MiscSwitches, mark_web, parse_mark_web, version_selection};
pub use sizes::{
    SizeSyntax, parse_dictionary_bytes, parse_size, parse_threads, rar5_dictionary_log,
};
pub use switches::{expand_id_switch, normalize_switch};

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

/// Replace normalized bare `-x@`/`-n@` with the masks read from standard input.
///
/// WinRAR reads one mask per line from stdin for these spellings (used by
/// wrappers that generate exclude lists on the fly). Reading happens before
/// clap sees the arguments because the value is not known until EOF; empty
/// lines are skipped. Both spellings share the single stdin read.
#[allow(dead_code)]
pub fn expand_stdin_masks(args: Vec<String>, writing: bool) -> std::io::Result<Vec<String>> {
    let options = &args[..args.iter().position(|a| a == "--").unwrap_or(args.len())];
    if !options
        .iter()
        .any(|arg| matches!(arg.as_str(), "--exclude-list=" | "--include-list="))
    {
        return Ok(args);
    }
    if options
        .iter()
        .any(|arg| arg == "--stdin-name" || arg.starts_with("--stdin-name="))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "-si cannot share stdin with a mask list",
        ));
    }
    let option_count = options.len();
    let mut text = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)?;
    let masks: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    // A closed include pipe must not silently turn `m -n@` into moving
    // every file from the current directory. Empty exclusions are harmless.
    if writing && masks.is_empty() && options.iter().any(|arg| arg == "--include-list=") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty -n@ include list on a write command",
        ));
    }
    let mut expanded = Vec::with_capacity(args.len() + masks.len());
    let mut args = args.into_iter();
    for arg in args.by_ref().take(option_count) {
        match arg.as_str() {
            "--exclude-list=" => {
                expanded.extend(masks.iter().map(|mask| format!("--exclude={mask}")))
            }
            "--include-list=" => {
                expanded.extend(masks.iter().map(|mask| format!("--include={mask}")))
            }
            _ => expanded.push(arg),
        }
    }
    expanded.extend(args);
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

#[cfg(test)]
mod tests {
    use super::{command_name, merge_default_switches, switches_after_command, value_options};

    use std::collections::HashSet;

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
}
