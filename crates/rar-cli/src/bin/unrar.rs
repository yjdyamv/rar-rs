//! unrar — extract and inspect RAR4, RAR5, and RAR7 archives.

#[macro_use]
extern crate rar_cli;

#[allow(unused_imports)]
use rar_cli::cli::{
    archive_ops, attrs, charset, conout, error, input, listfile, name_policy, output, parse,
    password, priority, progress, recycle, runtime, secret, selector, time,
};

use clap::{Args, CommandFactory, Parser, Subcommand};
use error::CliResult;
use std::process;

#[derive(Parser)]
#[command(
    name = "unrar",
    version,
    about = "unrar-rs — extract and inspect RAR archives"
)]
struct Cli {
    #[command(flatten)]
    password: password::PasswordArgs,
    /// Quiet mode: suppress informational messages (like `-idq` / `-inul`)
    #[arg(long, global = true)]
    quiet: bool,
    /// Full mute: suppress every message, errors included (like `-inul`).
    /// The exit code still reflects the outcome.
    #[arg(long, global = true)]
    silent: bool,
    /// Send informational messages to stderr (like `-ierr`)
    #[arg(long, global = true)]
    err: bool,
    /// Dictionary size (like `-md<size>`; accepted for CLI parity; the
    /// decoder uses the dictionary declared by each member)
    #[arg(long = "dict-size", value_name = "SIZE", global = true)]
    #[allow(dead_code)]
    dict_size: Option<String>,
    /// Extraction dictionary cap (like `-mdx<size>`)
    #[arg(long = "dict-extract", value_name = "SIZE", global = true)]
    #[allow(dead_code)]
    dict_extract: Option<String>,
    /// Advanced compression parameters (like `-mc<par>`; accepted for CLI
    /// parity, unused on extraction)
    #[arg(long = "mc", value_name = "PAR", global = true)]
    #[allow(dead_code)]
    mc_params: Option<String>,
    /// Assume Yes on all queries (like `-y`; there are no interactive
    /// prompts, so this selects overwrite-on-extract)
    #[arg(long, global = true)]
    yes: bool,
    /// Save/restore file times (like `-ts[m,c,a][+,-,1]`; repeatable —
    /// on extraction, sets creation/access times in addition to mtime)
    #[arg(long = "ts", value_name = "SPEC", global = true, action = clap::ArgAction::Append)]
    #[allow(dead_code)]
    ts_specs: Vec<String>,
    /// Misc switches (-ilog and compatibility switches)
    #[command(flatten)]
    misc: parse::MiscSwitches,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Extract with full paths
    #[command(visible_alias = "x")]
    Extract(ExtractArgs),
    /// Extract flat (no paths)
    #[command(visible_alias = "e")]
    ExtractFlat(ExtractArgs),
    /// List contents
    #[command(visible_aliases = ["l", "la"])]
    List(ArchiveArgs),
    /// List bare (names only, like `lb`)
    #[command(visible_aliases = ["lb", "lba"])]
    ListBare(ArchiveArgs),
    /// List technical (like `lt`)
    #[command(visible_aliases = ["lt", "lta"])]
    ListTechnical(ArchiveArgs),
    /// Verbosely list contents
    #[command(visible_aliases = ["v", "va"])]
    VerboseList(ArchiveArgs),
    /// Verbosely list bare (like `vb`)
    #[command(visible_aliases = ["vb", "vba"])]
    VerboseListBare(ArchiveArgs),
    /// Verbosely list technical (like `vt`)
    #[command(visible_aliases = ["vt", "vta"])]
    VerboseListTechnical(ArchiveArgs),
    /// Test integrity
    #[command(visible_alias = "t")]
    Test(ArchiveArgs),
    /// Print file to stdout
    #[command(visible_alias = "p")]
    Print(PrintArgs),
    /// A bare archive path is treated as a list command
    #[command(external_subcommand)]
    External(Vec<String>),
}

/// Archive path plus an optional destination directory.
#[derive(Clone, Args)]
struct ExtractArgs {
    #[arg(value_name = "ARCHIVE")]
    archive: String,
    #[arg(long = "stdin-name", value_name = "NAME", hide = true)]
    stdin_name: Option<String>,
    #[arg(long = "dest", value_name = "DEST")]
    dest: Option<String>,
    /// One or more member names to extract; when omitted, every file member
    /// is extracted (or, with `-so`, written to stdout). Member names match
    /// the full stored path, a `*`/`?` mask (masks also match basenames) or
    /// a directory prefix. A trailing argument ending with a path separator
    /// is treated as the destination directory.
    #[arg(value_name = "NAMES")]
    names: Vec<String>,
    /// Output path for extracted files (like `-op<path>`; overrides
    /// the DEST argument when both are given)
    #[arg(long = "output-path", value_name = "PATH")]
    output_path: Option<String>,
    /// Extract without stored paths (like `-ep`; same as the `e` command)
    #[arg(long)]
    flat: bool,
    /// Rename existing destination files automatically (like `-or`):
    /// `name.ext` becomes `name(1).ext`
    #[arg(long = "auto-rename")]
    auto_rename: bool,
    /// Keep broken extracted files (like `-kb`)
    #[arg(long = "keep-broken")]
    keep_broken: bool,
    /// Delete the archive after a successful extraction (like `-da`)
    #[arg(long = "delete-archive")]
    delete_archive: bool,
    /// Extraction threads (like `rar -mt<N>`)
    #[arg(long = "threads", value_name = "N", value_parser = parse::parse_threads)]
    threads: Option<usize>,
    /// Alternate destination: `-ad` appends the archive base name to the
    /// destination, `-ad1` uses the archive's directory with the base name,
    /// `-ad2` the archive's directory itself
    #[arg(
        long = "append-dir",
        value_name = "1|2",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = ""
    )]
    append_dir: Option<String>,
    /// Overwrite mode (like `-o+` / `-o-`)
    #[arg(
        long = "overwrite",
        value_name = "MODE",
        value_parser = ["always", "never"]
    )]
    overwrite: Option<String>,
    /// Extract to stdout instead of writing files (like `-so`); convenient
    /// for piping a member's contents. All file members are concatenated to
    /// stdout (directories are skipped).
    #[arg(long = "stdout")]
    stdout: bool,
    /// Remove PATH from member names when deriving destinations (like
    /// `-ap<path>`: "path is removed from file names when extracting").
    #[arg(long = "archive-path", value_name = "PATH")]
    archive_path: Option<String>,
    /// Reject any member whose declared uncompressed size exceeds SIZE on
    /// extraction (e.g. `--max-unpacked 2g`). Unlimited by default (like
    /// WinRAR); pass a positive SIZE to opt in, or `0` for unlimited. Bounds
    /// both disk extraction and the `-so` stdout stream.
    #[arg(long = "max-unpacked", value_name = "SIZE", value_parser = |s: &str| parse::parse_size(s, parse::SizeSyntax::ByteSuffix))]
    max_unpacked: Option<u64>,
    /// Reject an extraction whose total uncompressed size would exceed SIZE
    /// (e.g. `--max-total-unpacked 20g`), the whole-run companion to
    /// `--max-unpacked` (unlimited by default; `0` also means unlimited).
    #[arg(long = "max-total-unpacked", value_name = "SIZE", value_parser = |s: &str| parse::parse_size(s, parse::SizeSyntax::ByteSuffix))]
    max_total_unpacked: Option<u64>,
}

/// `--max-unpacked` / `--max-total-unpacked` / `-limd` as library extract limits.
fn size_limits(
    args: &ExtractArgs,
    misc: &parse::MiscSwitches,
) -> Result<archive_ops::ExtractLimits, String> {
    archive_ops::ExtractLimits::from_cli(
        args.max_unpacked,
        args.max_total_unpacked,
        misc.disk_write_limit,
    )
}

/// Process-wide extraction settings shared by the `x` and `e` arms.
struct ExtractContext<'a> {
    password: Option<&'a str>,
    ts: &'a time::TsSettings,
    max_dict_size: Option<u64>,
    motw: &'a Option<rar_rs::MarkOfTheWeb>,
    misc: &'a parse::MiscSwitches,
    assume_yes: bool,
}

/// Archive path.
#[derive(Clone, Args)]
struct ArchiveArgs {
    #[arg(value_name = "ARCHIVE")]
    archive: String,
    #[arg(long = "stdin-name", value_name = "NAME", hide = true)]
    stdin_name: Option<String>,
    /// Member names to list/test (empty = every member)
    #[arg(value_name = "NAMES")]
    names: Vec<String>,
}

/// Archive path plus the member(s) to print.
#[derive(Clone, Args)]
struct PrintArgs {
    #[arg(value_name = "ARCHIVE")]
    archive: String,
    #[arg(value_name = "FILE")]
    files: Vec<String>,
    /// Reject any member whose declared uncompressed size exceeds SIZE when
    /// printing to stdout (unlimited by default; `0` also means unlimited).
    #[arg(long = "max-unpacked", value_name = "SIZE", value_parser = |s: &str| parse::parse_size(s, parse::SizeSyntax::ByteSuffix))]
    max_unpacked: Option<u64>,
    /// Reject a print whose total uncompressed size would exceed SIZE
    /// (unlimited by default; `0` also means unlimited).
    #[arg(long = "max-total-unpacked", value_name = "SIZE", value_parser = |s: &str| parse::parse_size(s, parse::SizeSyntax::ByteSuffix))]
    max_total_unpacked: Option<u64>,
}

fn main() {
    let raw = parse::utf8_args_or_exit("unrar");
    // `-limt<sec>` is a RAR-only switch: official UnRAR rejects it as an
    // unknown option (exit 7), so do not let the shared switch table swallow
    // it.
    if let Some(token) = raw.iter().skip(1).find(|arg| arg.starts_with("-limt")) {
        eprintln!("ERROR: Unknown option: {}", &token[1..]);
        process::exit(error::EXIT_BAD_COMMAND);
    }
    // Configuration sources (priority: command line > RARINISWITCHES >
    // rar.ini / .rarrc); normalized first so `-cfg-` and `--no-config` are
    // the same check.
    let cli_args: Vec<String> = raw
        .iter()
        .skip(1)
        .map(|a| {
            // `-ep` means "exclude paths" here (like the `e` command);
            // the shared normalize maps it to the rar-side `-ep`
            // (basename-only add), which does not exist in unrar.
            if a == "-ep" {
                "--flat".to_string()
            } else {
                parse::normalize_switch(a)
            }
        })
        .collect();
    let surface = Cli::command();
    let value_options = parse::value_options(&surface);
    let command = parse::command_name(&cli_args, &value_options);
    let no_config = cli_args.iter().any(|a| a == "--no-config");
    let defaults: Vec<String> = parse::default_switches(command.as_deref(), no_config)
        .iter()
        .map(|a| parse::normalize_switch(a))
        .collect();
    // WinRAR accepts switches before the command; clap's subcommand-scoped
    // options do not, so move that block behind the command token.
    let cli_args = parse::switches_after_command(cli_args, &surface);
    let mut args = parse::merge_default_switches(defaults, cli_args, &value_options);
    // A bare `-p` is WinRAR's password prompt (console, no echo) and also
    // accepts a piped line; resolve it into `--password=<value>` before clap.
    if let Err(e) = password::resolve_bare_password(&mut args) {
        eprintln!();
        eprintln!("unrar: {e}");
        process::exit(error::EXIT_USER_BREAK);
    }
    // `unrar -iver` prints the version and exits (no subcommand needed).
    if args.iter().any(|a| a == "--version-info") {
        println!(
            "UNRAR 7.23 CLI parity (unrar-rs {})",
            env!("CARGO_PKG_VERSION")
        );
        return;
    }
    let cli =
        error::parse_args::<Cli>(std::iter::once("unrar".to_string()).chain(args.iter().cloned()));
    password::zeroize_password_args(&mut args);
    output::QUIET.store(
        cli.quiet || cli.silent,
        std::sync::atomic::Ordering::Relaxed,
    );
    output::SILENT.store(cli.silent, std::sync::atomic::Ordering::Relaxed);
    output::ERR.store(cli.err, std::sync::atomic::Ordering::Relaxed);
    charset::configure(cli.misc.charset.as_deref()).unwrap_or_else(|message| {
        eprintln!("unrar: {message}");
        process::exit(error::EXIT_BAD_COMMAND);
    });
    let mut ctx = runtime::CliContext::new(None);
    if let Err(message) = ctx.install_interrupt_handler()
        && !output::silent()
    {
        eprintln!("unrar: {message}");
    }
    if let Err(e) = run(cli, command.as_deref(), &mut ctx) {
        // Ctrl-C/SIGINT asked the run to stop: cooperative cancellation
        // unwound extraction and cleaned up staging files; report WinRAR's
        // user-break code.
        if ctx.interrupted() {
            info!("User break");
            info!();
            progress::program_aborted();
            process::exit(error::EXIT_USER_BREAK);
        }
        if let Some((limit, current)) = e.disk_write_limit() {
            if !output::silent() {
                conout::print_stderr(format_args!(
                    "\r\nDisk write limit exceeded. Allowed {limit} bytes, current {current} bytes."
                ));
            }
            {
                use std::io::Write as _;
                let _ = std::io::stderr().flush();
                let _ = std::io::stdout().flush();
            }
            process::exit(e.exit_code());
        }
        // A silent outcome (exit code only) was already reported on stdout.
        // `-inul` drops even the error message while keeping the exit code.
        if !e.message().is_empty() && !output::silent() {
            eprintln!("unrar: {e}");
        }
        process::exit(e.exit_code());
    }
}

fn run(cli: Cli, command: Option<&str>, ctx: &mut runtime::CliContext) -> CliResult<()> {
    let log_errors = cli.misc.log_errors.clone();
    let result = run_inner(cli, command, ctx);
    if let Err(e) = &result
        && !e.message().is_empty()
        && let Some(log) = &log_errors
    {
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .and_then(|mut f| {
                use std::io::Write;
                f.write_all(format!("unrar: {e}\n").as_bytes())
            });
    }
    result
}

fn run_inner(cli: Cli, command: Option<&str>, ctx: &mut runtime::CliContext) -> CliResult<()> {
    // WinRAR's `a` list modifier (`la`/`va`/`lba`/`vba`/`lta`/`vta`).
    let has_a = command.is_some_and(|name| name.ends_with('a'));
    if cli.misc.erase_disk {
        return Err("-vd/--erase-disk is not supported; no disk was erased".into());
    }
    // UnRAR rejects `-log` (it is a console RAR switch), like the official
    // binary: "Unknown option: log..." with exit code 7.
    if let Some(spec) = cli.misc.log_specs.first() {
        return Err(error::CliError::with_code(
            format!("Unknown option: log{spec}"),
            error::EXIT_BAD_COMMAND,
        ));
    }
    let password = cli.password.password.as_deref();
    let ts = time::parse_ts_specs(&cli.ts_specs)?;
    let max_dict_size = cli
        .dict_extract
        .as_deref()
        .map(|s| parse::parse_size(s, parse::SizeSyntax::ExtractionDict))
        .transpose()?;
    let motw = parse::mark_web(cli.misc.mark_web.as_deref())?;
    let extract_ctx = ExtractContext {
        password,
        ts: &ts,
        max_dict_size,
        motw: &motw,
        misc: &cli.misc,
        assume_yes: cli.yes,
    };
    match cli.command {
        Command::Extract(args) => archive_ops::for_each_matched_archive(&args.archive, |archive| {
            let mut args = args.clone();
            args.archive = archive.to_string();
            cmd_extract(&args, false, &extract_ctx, ctx)
        }),
        Command::ExtractFlat(args) => {
            archive_ops::for_each_matched_archive(&args.archive, |archive| {
                let mut args = args.clone();
                args.archive = archive.to_string();
                cmd_extract(&args, true, &extract_ctx, ctx)
            })
        }
        Command::List(args) => {
            archive_ops::for_each_matched_archive_lenient(&args.archive, |archive| {
                let mut args = args.clone();
                args.archive = archive.to_string();
                cmd_list(
                    &args,
                    password,
                    &cli.misc,
                    false,
                    archive_ops::ServiceListing::default(),
                    ctx,
                )
            })
        }
        Command::VerboseList(args) => {
            archive_ops::for_each_matched_archive_lenient(&args.archive, |archive| {
                let mut args = args.clone();
                args.archive = archive.to_string();
                cmd_list(
                    &args,
                    password,
                    &cli.misc,
                    true,
                    archive_ops::ServiceListing::default(),
                    ctx,
                )
            })
        }
        Command::ListBare(args) | Command::VerboseListBare(args) => {
            archive_ops::for_each_matched_archive_lenient(&args.archive, |archive| {
                let mut args = args.clone();
                args.archive = archive.to_string();
                cmd_list_bare(
                    &args,
                    password,
                    &cli.misc,
                    archive_ops::ServiceListing::default(),
                    ctx,
                )
            })
        }
        // UnRAR shows NTFS streams only for `lta`/`vta` (its `lt`/`vt` and the
        // single-line modes stay stream-free, unlike Rar.exe).
        Command::ListTechnical(args) | Command::VerboseListTechnical(args) => {
            archive_ops::for_each_matched_archive_lenient(&args.archive, |archive| {
                let mut args = args.clone();
                args.archive = archive.to_string();
                cmd_list_technical(
                    &args,
                    password,
                    &cli.misc,
                    archive_ops::ServiceListing {
                        streams: has_a,
                        eof_marker: has_a,
                    },
                    ctx,
                )
            })
        }
        Command::Test(args) => archive_ops::for_each_matched_archive(&args.archive, |archive| {
            let mut args = args.clone();
            args.archive = archive.to_string();
            cmd_test(&args, password, &cli.misc, ctx)
        }),
        Command::Print(args) => archive_ops::for_each_matched_archive(&args.archive, |archive| {
            let mut args = args.clone();
            args.archive = archive.to_string();
            cmd_print(&args, password, max_dict_size, &cli.misc, ctx)
        }),
        Command::External(ext) => {
            // A bare archive path is not a command: official UnRAR prints
            // usage and exits 7. Listing used to happen silently and dropped
            // any member names or switches after the path.
            let name = ext.first().cloned().unwrap_or_default();
            Err(error::CliError::with_code(
                format!("unknown command: {name}"),
                error::EXIT_BAD_COMMAND,
            ))
        }
    }
}

/// Expand `@listfiles`, open the archive quickly and report its header
/// damage; shared by every listing variant.
fn open_for_listing(
    args: &ArchiveArgs,
    password: Option<&str>,
    misc: &parse::MiscSwitches,
    ctx: &mut crate::runtime::CliContext,
) -> CliResult<(rar_rs::ArchiveReader, Vec<String>)> {
    let names =
        listfile::expand(&args.names, misc.list_files.as_deref()).map_err(error::CliError::from)?;
    let opened = ctx.open(
        std::path::Path::new(&args.archive),
        password,
        archive_ops::OpenPurpose::ListQuick,
    )?;
    let rar = opened.reader;
    archive_ops::report_damage(&rar, &mut ctx.diagnostics);
    archive_ops::report_truncated_service(&rar, true, &mut ctx.diagnostics);
    archive_ops::report_truncated_catalog(&rar, &mut ctx.diagnostics);
    Ok((rar, names))
}

/// Bare list (`lb` / `vb`): member names only.
fn cmd_list_bare(
    args: &ArchiveArgs,
    password: Option<&str>,
    misc: &parse::MiscSwitches,
    service: archive_ops::ServiceListing,
    ctx: &mut crate::runtime::CliContext,
) -> CliResult<()> {
    let (rar, names) = open_for_listing(args, password, misc, ctx)?;
    archive_ops::list_bare(&rar, &args.archive, &names, service);
    ctx.finish_read()
}

/// Technical list (`lt` / `vt`): mtime, sizes, ratio, CRC and method per
/// member, in the spirit of UnRAR's `lt`.
fn cmd_list_technical(
    args: &ArchiveArgs,
    password: Option<&str>,
    misc: &parse::MiscSwitches,
    service: archive_ops::ServiceListing,
    ctx: &mut crate::runtime::CliContext,
) -> CliResult<()> {
    let (mut rar, names) = open_for_listing(args, password, misc, ctx)?;
    archive_ops::list_technical(&mut rar, &args.archive, &names, service);
    ctx.finish_read()
}

/// [`archive_ops::extract_names_and_dest`] against one concrete archive: the `-ad`
/// destination modes derive their per-archive directory from the archive's
/// own path, so a wildcard expansion must resolve per expanded archive,
/// never against the literal mask (a `*` in a directory name is invalid on
/// Windows).
fn resolve_target_for(
    archive: &str,
    args: &ExtractArgs,
    misc: &parse::MiscSwitches,
) -> Result<(Vec<String>, std::path::PathBuf), String> {
    archive_ops::extract_names_and_dest(
        &args.names,
        misc.list_files.as_deref(),
        args.dest.as_deref(),
        args.output_path.as_deref(),
        args.append_dir.as_deref(),
        archive,
    )
}

fn cmd_extract(
    args: &ExtractArgs,
    flat_command: bool,
    ctx: &ExtractContext<'_>,
    cli: &mut crate::runtime::CliContext,
) -> CliResult<()> {
    let limits = size_limits(args, ctx.misc)?;
    // The archive is already concrete: the dispatch layer expanded any
    // archive-name mask (`archive_ops::for_each_matched_archive`).
    let (names, dest) = resolve_target_for(&args.archive, args, ctx.misc)?;
    let request = archive_ops::ExtractRequest {
        names,
        include_masks: ctx.misc.include_masks.clone(),
        exclude_masks: ctx.misc.exclude_masks.clone(),
        skip_encrypted: ctx.misc.skip_encrypted,
        attr_filter: crate::attrs::AttrFilter::from_switches(&ctx.misc.exclude_attrs)?,
        ignore_attributes: ctx.misc.ignore_attr,
        dest,
        flat: flat_command || args.flat,
        stdout: args.stdout,
        threads: args.threads,
        max_dict_size: ctx.max_dict_size,
        max_unpacked_bytes: limits.max_unpacked_bytes,
        max_total_unpacked_bytes: limits.max_total_unpacked_bytes,
        disk_write_limit: limits.disk_write_limit,
        cancel: cli.cancel().cloned(),
        mark_web: ctx.motw.clone(),
        overwrite: args.overwrite.clone(),
        explicit_overwrite_never: args.overwrite.as_deref() == Some("never"),
        assume_yes: ctx.assume_yes,
        auto_rename: args.auto_rename,
        freshen: ctx.misc.freshen,
        update: ctx.misc.update_files,
        keep_broken: args.keep_broken,
        set_mtime: ctx.ts.save_mtime,
        set_creation_time: ctx.ts.save_ctime,
        set_access_time: ctx.ts.save_atime,
        skip_links: ctx.misc.skip_links,
        allow_unsafe_links: ctx.misc.unsafe_links,
        allow_names: ctx.misc.allow_names,
        quiet_answers_yes: false,
        version: parse::version_selection(ctx.misc.version_control.as_deref())?,
        strip_path_prefix: args.archive_path.clone(),
    };
    let stdin_archive = if args.stdin_name.is_some() {
        Some(archive_ops::StdinArchive::read()?)
    } else {
        None
    };
    let archive = stdin_archive.as_ref().map_or_else(
        || args.archive.clone(),
        |spool| spool.path().to_string_lossy().into_owned(),
    );
    extract_one(&archive, &request, ctx.password, args, ctx.misc, cli)
}

/// Extract one archive (the per-archive body of a wildcard expansion or the
/// whole of a plain single-archive run).
fn extract_one(
    archive: &str,
    request: &archive_ops::ExtractRequest,
    password: Option<&str>,
    args: &ExtractArgs,
    misc: &parse::MiscSwitches,
    ctx: &mut crate::runtime::CliContext,
) -> CliResult<()> {
    let opened = ctx.open(
        std::path::Path::new(archive),
        password,
        archive_ops::OpenPurpose::Read,
    )?;
    let mut rar = opened.reader;
    archive_ops::report_damage(&rar, &mut ctx.diagnostics);
    if archive_ops::report_truncated_service(&rar, true, &mut ctx.diagnostics) > 0 {
        crate::archive_ops::report_truncated_service(&rar, false, &mut ctx.diagnostics);
        rar_cli::info!("No files to extract");
        return Err(error::CliError::silent(error::EXIT_WARNING));
    }
    let extracted = match archive_ops::extract(&mut rar, request) {
        Ok(extracted) => extracted,
        Err(error) => {
            // Same mapping as the `rar` binary: a wrong password is 11 with
            // one line per member, a checksum failure is 3 with the member
            // line and (when the payload was cut short) the truncation line.
            // Without it `unrar x` answered 2 with a raw library message.
            if error.exit_code() == error::EXIT_WRONG_PASSWORD {
                crate::archive_ops::start_diagnostics();
                if !crate::output::silent() {
                    let names: Vec<String> = rar
                        .entries()
                        .filter(|entry| {
                            !entry.is_dir()
                                && (request.names.is_empty()
                                    || crate::name_policy::member_matches(
                                        entry.name(),
                                        &request.names,
                                        &[],
                                    ))
                        })
                        .map(|entry| entry.name().to_string())
                        .collect();
                    for name in names
                        .iter()
                        .map(String::as_str)
                        .chain(names.is_empty().then_some(archive))
                    {
                        crate::conout::print_stderr(format_args!(
                            "Incorrect password for {name}\r\n"
                        ));
                    }
                }
                return Err(error::CliError::silent(error::EXIT_WRONG_PASSWORD));
            }
            if let Some((name, truncated)) = archive_ops::checksum_failure(&error) {
                if !crate::output::silent() {
                    crate::archive_ops::start_diagnostics();
                    crate::conout::print_stderr(format_args!("{name:<21}- checksum error\r\n"));
                    if truncated {
                        crate::conout::print_stderr(format_args!("Unexpected end of archive\r\n"));
                    }
                }
                info!("Total errors: {}", if truncated { 2 } else { 1 });
                return Err(error::CliError::silent(error::EXIT_CRC));
            }
            if error.disk_write_limit().is_some() {
                crate::progress::abandon_next_member();
                crate::progress::program_aborted();
                return Err(error);
            }
            return Err(error);
        }
    };
    if let Some(report) = extracted {
        if misc.ntfs_compressed {
            crate::attrs::compress_extracted(report.written());
        }
        if args.delete_archive && args.stdin_name.is_none() {
            parse::delete_archive_set(archive)?;
        }
        if report.written_count() == 0 && report.skipped_count() > 0 {
            // Every member was skipped. `-o-` is a deliberate choice and
            // stays a success (official `UnRAR.exe x -o-` exits 0); `-f`/`-u`
            // narrowing the set down to nothing is "No files to extract"
            // (10). The message is the whole report.
            info!("No files to extract");
            if !request.explicit_overwrite_never {
                return Err(error::CliError::silent(error::EXIT_NO_FILES));
            }
        }
        info!(
            "Extracted {} entries to {}",
            report.written_count(),
            request.dest.display()
        );
        archive_ops::refused_link_exit(&report)?;
        archive_ops::create_refused_exit(&report)?;
        archive_ops::create_corrected_exit(&report)?;
        ctx.finish_read()?;
    }
    Ok(())
}

fn cmd_list(
    args: &ArchiveArgs,
    password: Option<&str>,
    misc: &parse::MiscSwitches,
    verbose: bool,
    service: archive_ops::ServiceListing,
    ctx: &mut crate::runtime::CliContext,
) -> CliResult<()> {
    let (mut rar, names) = open_for_listing(args, password, misc, ctx)?;
    archive_ops::list_entries(&mut rar, &args.archive, &names, verbose, service);
    ctx.finish_read()
}

fn cmd_test(
    args: &ArchiveArgs,
    password: Option<&str>,
    misc: &parse::MiscSwitches,
    ctx: &mut crate::runtime::CliContext,
) -> CliResult<()> {
    let names =
        listfile::expand(&args.names, misc.list_files.as_deref()).map_err(error::CliError::from)?;
    let stdin_archive = if args.stdin_name.is_some() {
        Some(archive_ops::StdinArchive::read()?)
    } else {
        None
    };
    let source = stdin_archive.as_ref().map_or_else(
        || std::path::PathBuf::from(&args.archive),
        |spool| spool.path().to_path_buf(),
    );
    let opened = ctx.open(&source, password, archive_ops::OpenPurpose::Read)?;
    let mut rar = opened.reader;
    archive_ops::report_damage(&rar, &mut ctx.diagnostics);
    archive_ops::report_truncated_service(&rar, true, &mut ctx.diagnostics);
    let report = archive_ops::verify_members(
        &mut rar,
        &names,
        misc.skip_encrypted,
        crate::attrs::AttrFilter::from_switches(&misc.exclude_attrs)?,
        ctx.cancel(),
    )?;
    info!();
    if report.failed() == 0 {
        info!("All {} files OK", report.checked());
        ctx.finish_test()
    } else {
        let code = archive_ops::test_failure_exit_code(&rar, &report);
        Err(error::CliError::with_code(
            format!(
                "{} file(s) failed, {} checked",
                report.failed(),
                report.checked()
            ),
            code,
        ))
    }
}

fn cmd_print(
    args: &PrintArgs,
    password: Option<&str>,
    max_dict_size: Option<u64>,
    misc: &parse::MiscSwitches,
    ctx: &mut crate::runtime::CliContext,
) -> CliResult<()> {
    let limits = archive_ops::ExtractLimits::from_cli(
        args.max_unpacked,
        args.max_total_unpacked,
        misc.disk_write_limit,
    )?;
    let opened = ctx.open(
        std::path::Path::new(&args.archive),
        password,
        archive_ops::OpenPurpose::Read,
    )?;
    let mut rar = opened.reader;
    archive_ops::report_damage(&rar, &mut ctx.diagnostics);
    archive_ops::report_truncated_service(&rar, true, &mut ctx.diagnostics);
    // The tolerant reader `open_reader` above never comes from a missing
    // volume (it refuses those outright), so there is no part to report.
    archive_ops::print_members(
        &mut rar,
        &args.files,
        max_dict_size,
        None,
        limits,
        ctx.cancel(),
    )?;
    ctx.finish_read()
}
