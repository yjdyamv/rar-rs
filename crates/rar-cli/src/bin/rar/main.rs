//! rar — create, modify, and inspect RAR4, RAR5, and RAR7 archives.

#[macro_use]
extern crate rar_cli;

#[allow(unused_imports)]
use rar_cli::cli::{
    archive_ops, attrs, bootstrap, charset, cleanup, conout, error, input, listfile, name_policy,
    output, parse, password, priority, progress, recycle, runtime, secret, selector, temp, time,
};

mod args;
mod comment;
mod create;
mod edit;
mod extract;
mod filters;
mod links;
mod list;
mod log;
mod recovery;
mod sfx;
mod slots;
mod transaction;
mod update;

#[cfg(test)]
mod tests;

use clap::CommandFactory;
use std::process;

use args::{Cli, Command, RecoveryArgs, RecoveryVolumesArgs, SfxArgs};
use error::{CliResult, FailureSite};

fn main() {
    let raw = parse::utf8_args_or_exit("rar");
    // `-x@`/`-n@` take their masks from stdin, so resolve them before clap
    // parses a value it does not have yet.
    let raw = parse::expand_stdin_masks(raw).unwrap_or_else(|error| {
        eprintln!("rar: read mask list: {error}");
        process::exit(error::EXIT_BAD_COMMAND);
    });
    // Configuration sources (priority: command line > RARINISWITCHES >
    // rar.ini); normalized first so `-cfg-` and `--no-config` are the same
    // check.
    let surface = Cli::command();
    let bootstrap::PreparedArgs { command, mut args } = bootstrap::prepare_args(
        &raw,
        &surface,
        |arg| {
            parse::expand_id_switch(arg)
                .into_iter()
                .map(|arg| parse::normalize_switch(&arg))
                .collect()
        },
        parse::normalize_switch,
        parse::switches_after_external_command,
    );
    // A bare `-p` is WinRAR's password prompt (console, no echo) and also
    // accepts a piped line; resolve it into `--password=<value>` before clap.
    bootstrap::resolve_password_or_exit("rar", &mut args);
    // `rar -iver` prints the version and exits (no subcommand needed).
    if bootstrap::print_version_info(
        &args,
        &format!("RAR 7.30 CLI parity (rar-rs {})", env!("CARGO_PKG_VERSION")),
    ) {
        return;
    }
    let cli = bootstrap::parse_args::<Cli>("rar", &args);
    password::zeroize_password_args(&mut args);
    bootstrap::configure_output(cli.quiet, cli.silent, cli.err);
    progress::configure(&cli.misc.id_flags, cli.quiet, cli.silent, cli.err);
    bootstrap::configure_charset_or_exit("rar", cli.misc.charset.as_deref());
    // WinRAR's `-w<p>` selects the directory used for temporary files and
    // silently ignores a missing one (measured: `-w`, `-w.` and a bad path
    // all succeed). It never changes the working directory, so neither do
    // we: staging files stay next to their target, so an interrupted commit
    // never crosses volumes.
    let _work_dir = cli.work_dir.as_deref();
    if let Some(spec) = cli.misc.priority.as_deref()
        && let Err(message) = priority::apply(spec)
    {
        eprintln!("rar: {message}");
        process::exit(error::EXIT_BAD_COMMAND);
    }
    let log_errors = cli.misc.log_errors.clone();
    // `-limt<sec>` arms the timer before the command opens anything.
    let mut ctx = runtime::CliContext::new(cli.misc.time_limit);
    bootstrap::install_interrupt_handler("rar", &mut ctx);
    if let Err(e) = run(cli, command.as_deref(), &mut ctx) {
        // A `-vp` answer cancelled the set: WinRAR exits 255 (or 12 after a
        // closed stdin) and prints nothing else.
        if let Some(code) = progress::volume_abort_code() {
            process::exit(code);
        }
        // Ctrl-C/SIGINT asked the run to stop: cooperative cancellation
        // unwound extraction and cleaned up staging files; report WinRAR's
        // user-break code. Check it before the `-limt` flag: a SIGINT during
        // a timed run is still a user break.
        if ctx.interrupted() {
            info!("User break");
            info!();
            progress::program_aborted();
            process::exit(error::EXIT_USER_BREAK);
        }
        // `-limt<sec>`: the timer fired, so this is WinRAR's exit 15 rather
        // than the error the cancelled operation happened to surface (the
        // CLI stringifies some errors, losing the category).
        if ctx.timed_out() {
            eprintln!("Timeout exceeded.");
            process::exit(error::EXIT_TIMEOUT);
        }
        if let Some((limit, current)) = e.disk_write_limit() {
            error::report_disk_write_limit(limit, current);
            if let Some(log) = &log_errors {
                let _ = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(log)
                    .and_then(|mut f| {
                        use std::io::Write;
                        f.write_all(
                            format!(
                                "Disk write limit exceeded. Allowed {limit} bytes, current {current} bytes.\n"
                            )
                            .as_bytes(),
                        )
                    });
            }
            process::exit(e.exit_code());
        }
        if let Some((limit, current)) = e.memory_usage_limit() {
            error::report_memory_usage_limit(limit, current);
            if let Some(log) = &log_errors {
                let _ = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(log)
                    .and_then(|mut f| {
                        use std::io::Write;
                        f.write_all(
                            format!(
                                "Memory usage limit exceeded. Allowed {limit} bytes, current {current} bytes.\n"
                            )
                            .as_bytes(),
                        )
                    });
            }
            process::exit(e.exit_code());
        }
        // A silent outcome (exit code only) was already reported on stdout.
        // `-inul` drops even the error message while keeping the exit code.
        if !e.message().is_empty() {
            let line = if e.is_archive_failure() {
                format!("ERROR: {e}")
            } else {
                format!("rar: {e}")
            };
            if !output::silent() {
                eprintln!("{line}");
            }
            if let Some(log) = &log_errors {
                let _ = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(log)
                    .and_then(|mut f| {
                        use std::io::Write;
                        f.write_all(format!("{line}\n").as_bytes())
                    });
            }
        }
        process::exit(e.exit_code());
    }
}

/// Validate `-mdx`/`-md` values on commands that accept them even when the
/// command ignores the switch (WinRAR rejects malformed dictionary switches
/// everywhere with exit 7). Creation-side `-md` keeps its `-ma7` exception and
/// is validated where it is resolved.
fn validate_dictionary_switches(command: &Command) -> CliResult<()> {
    match command {
        Command::Create(args) => {
            archive_ops::dictionary_cap(args.dict_extract.as_deref(), None)?;
        }
        Command::Update(args)
        | Command::Freshen(args)
        | Command::Move(args)
        | Command::MoveFiles(args) => {
            archive_ops::dictionary_cap(args.dict_extract.as_deref(), None)?;
        }
        Command::Extract(args) | Command::ExtractFlat(args) => {
            archive_ops::dictionary_cap(args.dict_extract.as_deref(), args.dict_size.as_deref())?;
        }
        Command::Print(args) => {
            archive_ops::dictionary_cap(args.dict_extract.as_deref(), args.dict_size.as_deref())?;
        }
        Command::Test(args)
        | Command::VerboseList(args)
        | Command::List(args)
        | Command::ListBare(args)
        | Command::ListTechnical(args)
        | Command::VerboseListBare(args)
        | Command::VerboseListTechnical(args) => {
            archive_ops::dictionary_cap(args.dict_extract.as_deref(), args.dict_size.as_deref())?;
        }
        _ => {}
    }
    Ok(())
}

fn run(cli: Cli, command: Option<&str>, ctx: &mut runtime::CliContext) -> CliResult<()> {
    let misc = &cli.misc;
    validate_dictionary_switches(&cli.command)?;
    // WinRAR's `a` list modifier (`la`/`va`/`lba`/`vba`/`lta`/`vta`).
    let has_a = command.is_some_and(|name| name.ends_with('a'));
    if misc.erase_disk {
        return Err("-vd/--erase-disk is not supported; no disk was erased".into());
    }
    match cli.command {
        Command::Create(args) => {
            if let Some(refused) =
                archive_ops::read_only_guard(&args.archive, archive_ops::ReadOnlyFamily::Create)
            {
                return refused;
            }
            // `-f` / `-u` turn `a` into the freshen/update commands, like
            // WinRAR's "a -f is equivalent to f".
            if misc.freshen {
                update::cmd_freshen(&crate::args::as_files_args(&args), misc, ctx)
                    .map_err(|e| e.at_site(FailureSite::OpenCreate))
            } else if misc.update_files {
                update::cmd_update(&crate::args::as_files_args(&args), misc, ctx)
                    .map_err(|e| e.at_site(FailureSite::OpenCreate))
            } else {
                create::cmd_create(&args, misc, ctx).map_err(|e| e.at_site(FailureSite::OpenCreate))
            }
        }
        Command::Update(args) => {
            if let Some(refused) =
                archive_ops::read_only_guard(&args.archive, archive_ops::ReadOnlyFamily::Create)
            {
                return refused;
            }
            update::cmd_update(&args, misc, ctx).map_err(|e| e.at_site(FailureSite::OpenCreate))
        }
        Command::Freshen(args) => {
            if let Some(refused) =
                archive_ops::read_only_guard(&args.archive, archive_ops::ReadOnlyFamily::Create)
            {
                return refused;
            }
            update::cmd_freshen(&args, misc, ctx).map_err(|e| e.at_site(FailureSite::OpenCreate))
        }
        Command::Move(args) => {
            if let Some(refused) =
                archive_ops::read_only_guard(&args.archive, archive_ops::ReadOnlyFamily::Open)
            {
                return refused;
            }
            edit::cmd_move(&args, misc, false, ctx)
        }
        Command::MoveFiles(args) => {
            if let Some(refused) =
                archive_ops::read_only_guard(&args.archive, archive_ops::ReadOnlyFamily::Open)
            {
                return refused;
            }
            edit::cmd_move(&args, misc, true, ctx)
        }
        Command::Delete(args) => {
            if let Some(refused) =
                archive_ops::read_only_guard(&args.archive, archive_ops::ReadOnlyFamily::Open)
            {
                return refused;
            }
            edit::cmd_delete(&args, misc, ctx)
        }
        Command::Rename(args) => {
            if let Some(refused) =
                archive_ops::read_only_guard(&args.archive, archive_ops::ReadOnlyFamily::Open)
            {
                return refused;
            }
            edit::cmd_rename(&args, ctx)
        }
        Command::Change(args) => {
            if let Some(refused) =
                archive_ops::read_only_guard(&args.archive, archive_ops::ReadOnlyFamily::Warn)
            {
                return refused;
            }
            edit::cmd_change(&args, misc, cli.yes, ctx)
        }
        Command::Lock(args) => recovery::cmd_lock(&args, ctx),
        Command::Recovery(args) => {
            if let Some(refused) =
                archive_ops::read_only_guard(&args.archive, archive_ops::ReadOnlyFamily::Warn)
            {
                return refused;
            }
            recovery::cmd_rr(&args, ctx)
        }
        Command::RecoveryVolumes(args) => recovery::cmd_recovery_volumes(&args),
        Command::Repair(args) => recovery::cmd_repair(&args, cli.yes, ctx),
        Command::RebuildVolumes(args) => recovery::cmd_rebuild_volumes(&args, ctx),
        Command::Sfx(args) => sfx::cmd_sfx(&args, cli.yes),
        Command::SfxStrip(args) => sfx::cmd_sfx_strip(&args),
        Command::CommentSet(args) => {
            if let Some(refused) =
                archive_ops::read_only_guard(&args.archive, archive_ops::ReadOnlyFamily::Warn)
            {
                return refused;
            }
            comment::cmd_comment_set(&args, misc, ctx)
        }
        Command::CommentWrite(args) => {
            if let Some(refused) =
                archive_ops::read_only_guard(&args.archive, archive_ops::ReadOnlyFamily::Warn)
            {
                return refused;
            }
            comment::cmd_comment_write(&args, ctx)
        }
        Command::CommentFileSet(args) => {
            if let Some(refused) =
                archive_ops::read_only_guard(&args.archive, archive_ops::ReadOnlyFamily::Warn)
            {
                return refused;
            }
            comment::cmd_file_comment_set(&args, misc, ctx)
        }
        Command::Print(args) => archive_ops::for_each_matched_archive(&args.archive, |archive| {
            let mut args = args.clone();
            args.archive = archive.to_string();
            extract::cmd_print(&args, misc, ctx)
        }),
        Command::Extract(args) => archive_ops::for_each_matched_archive(&args.archive, |archive| {
            let mut args = args.clone();
            args.archive = archive.to_string();
            extract::cmd_extract(&args, misc, cli.yes, ctx)
        }),
        Command::ExtractFlat(args) => {
            archive_ops::for_each_matched_archive(&args.archive, |archive| {
                let mut args = args.clone();
                args.archive = archive.to_string();
                extract::cmd_extract_flat(&args, misc, cli.yes, ctx)
            })
        }
        Command::Test(args) => archive_ops::for_each_matched_archive(&args.archive, |archive| {
            let mut args = args.clone();
            args.archive = archive.to_string();
            list::cmd_test(&args, misc, ctx)
        }),
        Command::VerboseList(args) => {
            archive_ops::for_each_matched_archive_lenient(&args.archive, |archive| {
                let mut args = args.clone();
                args.archive = archive.to_string();
                list::cmd_verbose_list(
                    &args,
                    misc,
                    archive_ops::ServiceListing {
                        streams: has_a,
                        eof_marker: false,
                    },
                    ctx,
                )
            })
        }
        Command::List(args) => {
            archive_ops::for_each_matched_archive_lenient(&args.archive, |archive| {
                let mut args = args.clone();
                args.archive = archive.to_string();
                list::cmd_list(
                    &args,
                    misc,
                    archive_ops::ServiceListing {
                        streams: has_a,
                        eof_marker: false,
                    },
                    ctx,
                )
            })
        }
        Command::ListBare(args) => {
            archive_ops::for_each_matched_archive_lenient(&args.archive, |archive| {
                let mut args = args.clone();
                args.archive = archive.to_string();
                list::cmd_list_bare(
                    &args,
                    misc,
                    archive_ops::ServiceListing {
                        streams: has_a,
                        eof_marker: false,
                    },
                    ctx,
                )
            })
        }
        Command::ListTechnical(args) => {
            archive_ops::for_each_matched_archive_lenient(&args.archive, |archive| {
                let mut args = args.clone();
                args.archive = archive.to_string();
                list::cmd_list_technical(
                    &args,
                    misc,
                    archive_ops::ServiceListing {
                        streams: true,
                        eof_marker: has_a,
                    },
                    ctx,
                )
            })
        }
        Command::VerboseListBare(args) => {
            archive_ops::for_each_matched_archive_lenient(&args.archive, |archive| {
                let mut args = args.clone();
                args.archive = archive.to_string();
                list::cmd_list_bare(
                    &args,
                    misc,
                    archive_ops::ServiceListing {
                        streams: has_a,
                        eof_marker: false,
                    },
                    ctx,
                )
            })
        }
        Command::VerboseListTechnical(args) => {
            archive_ops::for_each_matched_archive_lenient(&args.archive, |archive| {
                let mut args = args.clone();
                args.archive = archive.to_string();
                list::cmd_list_technical(
                    &args,
                    misc,
                    archive_ops::ServiceListing {
                        streams: true,
                        eof_marker: has_a,
                    },
                    ctx,
                )
            })
        }
        Command::Info(args) => list::cmd_info(&args, ctx),
        Command::External(ext) => {
            let name = ext.first().cloned().unwrap_or_default();
            // The external commands (`i<string>`, `rv[N]`) have no clap
            // surface of their own, so their trailing arguments arrive raw:
            // split out a password and the positionals, ignoring the other
            // normalized switches.
            let (password, positionals) = split_external_args(&ext[1..]);
            // `i<string>` (and `ic`/`ih` variants) find strings in members.
            if name.starts_with('i') {
                list::cmd_find(&name, &positionals, password.as_deref(), ctx)
            // WinRAR's canonical `rv[N]` embeds the count in the command
            // token (`rar rv3 data.part01.rar`); route those here.
            } else if name.len() > 2
                && name.starts_with("rv")
                && name[2..].chars().all(|c| c.is_ascii_digit() || c == '%')
            {
                let spec = name[2..].to_string();
                recovery::cmd_recovery_volumes(&RecoveryVolumesArgs {
                    password: password::PasswordArgs { password },
                    archive: positionals.first().cloned().unwrap_or_default(),
                    count_spec: if spec.is_empty() { "10%".into() } else { spec },
                })
            // WinRAR's canonical `rr[N]` embeds the strength in the command
            // token (`rar rr5% data.rar`); `N%` is a percentage, a bare `N`
            // the legacy RAR4 parity-sector count.
            } else if name.len() > 2
                && name.starts_with("rr")
                && name[2..].chars().all(|c| c.is_ascii_digit() || c == '%')
            {
                let spec = &name[2..];
                let (recovery_percent, recovery_sectors) = match spec.strip_suffix('%') {
                    Some(percent) => (
                        Some(percent.parse::<u8>().map_err(|_| {
                            error::CliError::with_code(
                                format!("invalid recovery percent: {name}"),
                                error::EXIT_BAD_COMMAND,
                            )
                        })?),
                        None,
                    ),
                    None => (
                        None,
                        Some(spec.parse::<u32>().map_err(|_| {
                            error::CliError::with_code(
                                format!("invalid recovery sectors: {name}"),
                                error::EXIT_BAD_COMMAND,
                            )
                        })?),
                    ),
                };
                recovery::cmd_rr(
                    &RecoveryArgs {
                        password: password::PasswordArgs { password },
                        archive: positionals.first().cloned().unwrap_or_default(),
                        percent: None,
                        recovery_percent,
                        recovery_sectors,
                    },
                    ctx,
                )
            // `s<module>`: the module name is embedded in the command token
            // (`rar sDefault.SFX data.rar`, spelled `s` + module).
            } else if name.len() > 1 && name.starts_with('s') {
                sfx::cmd_sfx(
                    &SfxArgs {
                        module: Some(name[1..].to_string()),
                        archive: positionals.first().cloned().unwrap_or_default(),
                    },
                    cli.yes,
                )
            } else {
                Err(error::CliError::with_code(
                    format!("unknown command: {name}"),
                    error::EXIT_BAD_COMMAND,
                ))
            }
        }
    }
}

/// Split an external command's trailing arguments into an optional password
/// and the positionals. Normalized switches arrive as their long forms
/// (`-m0` became `--level=0`), so anything starting with `--` is a switch;
/// `--password` accepts both the attached and the spaced value forms.
fn split_external_args(args: &[String]) -> (Option<rar_rs::Password>, Vec<String>) {
    let mut password = None;
    let mut positionals = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if let Some(value) = arg.strip_prefix("--password=") {
            password = Some(rar_rs::Password::from(value));
        } else if arg == "--password" {
            if let Some(value) = iter.next() {
                password = Some(rar_rs::Password::from(value.as_str()));
            }
        } else if arg.starts_with("--") {
            // Another switch: accepted and ignored for these commands.
        } else {
            positionals.push(arg.clone());
        }
    }
    (password, positionals)
}

#[cfg(test)]
mod conout_shadowing {
    use rar_cli::cli::conout::test_capture::{self, serial};

    #[test]
    fn println_outside_conout_routes_through_it() {
        let _serial = serial();
        test_capture::start();
        println!("é");
        let captured = test_capture::take().expect("capture was on");
        assert_eq!(String::from_utf8(captured).unwrap(), "é\n");
    }
}
