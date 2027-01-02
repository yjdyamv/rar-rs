//! Shared startup pipeline for the CLI binaries.
//!
//! `rar` and `unrar` differ in switch normalization and a few binary-specific
//! hooks, but the sequence around them is the same: resolve bare passwords,
//! handle `-iver`, parse with clap, zeroize password arguments, configure
//! output/charset, and install the interrupt handler. Keeping that order in
//! one place prevents the two binaries from drifting apart.

use std::process;

use clap::{Command, FromArgMatches};

use crate::cli::{charset, error, output, parse, password, runtime};

/// Arguments after defaults and switch normalization, ready for clap.
pub struct PreparedArgs {
    pub command: Option<String>,
    pub args: Vec<String>,
}

/// Normalize command-line arguments and merge configured default switches.
///
/// `normalize_arg` expands one command-line token (for example `-id` or
/// `-ep`) and applies switch normalization; `normalize_default` normalizes
/// switches read from configuration; `after_command` runs after
/// `switches_after_command` for binary-specific post-processing.
pub fn prepare_args<F, G, H>(
    raw: &[String],
    surface: &Command,
    normalize_arg: F,
    normalize_default: G,
    after_command: H,
) -> PreparedArgs
where
    F: Fn(&str) -> Vec<String>,
    G: Fn(&str) -> String,
    H: FnOnce(Vec<String>) -> Vec<String>,
{
    // Keep switches literal after `--`: e.g. `a arc.rar -- -weird` must
    // archive the file `-weird`, not normalize it as `-w<work-dir>`.
    let mut cli_args = Vec::new();
    let mut literal = false;
    for arg in raw.iter().skip(1) {
        if literal {
            cli_args.push(arg.clone());
        } else if arg == "--" {
            literal = true;
            cli_args.push(arg.clone());
        } else {
            cli_args.extend(normalize_arg(arg));
        }
    }
    let value_options = parse::value_options(surface);
    let command = parse::command_name(&cli_args, &value_options);
    let no_config = cli_args.iter().any(|a| a == "--no-config");
    let mut defaults: Vec<String> = parse::default_switches(command.as_deref(), no_config)
        .iter()
        .map(|a| normalize_default(a))
        .collect();
    // Only commands declaring header encryption can request a protection
    // change. For every other command -hp supplies the same credential as
    // -p. Fold before filtering, reordering or merging default sources so
    // the last explicit credential wins, even across the command token.
    let writes_headers = command
        .as_deref()
        .and_then(|name| surface.find_subcommand(name))
        .is_some_and(|sub| {
            sub.get_arguments()
                .any(|arg| arg.get_long() == Some("header-encrypt"))
        });
    if !writes_headers {
        let supplied = password::normalize_read_credentials(&mut defaults, false);
        password::normalize_read_credentials(&mut cli_args, supplied);
    }
    let cli_args = parse::switches_after_command(cli_args, surface);
    let cli_args = after_command(cli_args);
    // An empty `-n`/`-x` mask (`-n` with no value) imposes no filter in
    // WinRAR; drop the empty `--include=`/`--exclude=` tokens so it behaves
    // like an absent mask instead of matching nothing.
    let args: Vec<String> = parse::merge_default_switches(defaults, cli_args, &value_options)
        .into_iter()
        .filter(|arg| arg != "--include=" && arg != "--exclude=")
        .collect();
    PreparedArgs { command, args }
}

/// Resolve a bare `-p` (console prompt or piped line) before clap parses it.
pub fn resolve_password_or_exit(program: &str, args: &mut Vec<String>) {
    if let Err(e) = password::resolve_bare_password(args) {
        eprintln!();
        eprintln!("{program}: {e}");
        process::exit(error::EXIT_USER_BREAK);
    }
}

/// Handle `-iver`: print the version line and return `true` when requested.
pub fn print_version_info(args: &[String], text: &str) -> bool {
    if args.iter().any(|a| a == "--version-info") {
        println!("{text}");
        true
    } else {
        false
    }
}

/// Parse arguments with clap, using the binary name as `argv[0]`.
pub fn parse_args<T: FromArgMatches>(program: &str, args: &[String], command: Command) -> T {
    error::parse_args::<T>(
        std::iter::once(program.to_string()).chain(args.iter().cloned()),
        command,
    )
}

/// Apply quiet/silent/error output flags.
pub fn configure_output(quiet: bool, silent: bool, err: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    output::QUIET.store(quiet || silent, Relaxed);
    output::SILENT.store(silent, Relaxed);
    output::ERR.store(err, Relaxed);
}

/// Configure filename charset handling or exit with WinRAR's bad-command code.
pub fn configure_charset_or_exit(program: &str, charset: Option<&str>) {
    if let Err(message) = charset::configure(charset) {
        eprintln!("{program}: {message}");
        process::exit(error::EXIT_BAD_COMMAND);
    }
}

/// Install the Ctrl-C handler, warning unless output is fully muted.
pub fn install_interrupt_handler(program: &str, ctx: &mut runtime::CliContext) {
    if let Err(message) = ctx.install_interrupt_handler()
        && !output::silent()
    {
        eprintln!("{program}: {message}");
    }
}
