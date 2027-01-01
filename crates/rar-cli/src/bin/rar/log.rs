//! `-log[fmt][=name]`: write archive and processed file names to log files.
//!
//! `A` logs archive names (every volume of a volume set), `F` logs the
//! processed member names, `P` appends to an existing log and `U` writes
//! UTF-16LE. When neither `A` nor `F` is present, `A` is assumed; each
//! switch writes its own file, so repeated `-log` switches are allowed.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error;
use crate::parse;

/// One parsed `-log` switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LogSpec {
    pub archives: bool,
    pub files: bool,
    pub append: bool,
    pub unicode: bool,
    pub path: PathBuf,
}

/// Parse the global `--log` values (one per switch occurrence).
pub(crate) fn specs_from(misc: &parse::MiscSwitches) -> Result<Vec<LogSpec>, String> {
    misc.log_specs.iter().map(|spec| parse_spec(spec)).collect()
}

fn parse_spec(spec: &str) -> Result<LogSpec, String> {
    let (flags, name) = match spec.split_once('=') {
        Some((flags, name)) => (flags, Some(name)),
        None => (spec, None),
    };
    let mut archives = false;
    let mut files = false;
    let mut append = false;
    let mut unicode = false;
    for flag in flags.chars() {
        match flag {
            'A' | 'a' => archives = true,
            'F' | 'f' => files = true,
            'P' | 'p' => append = true,
            'U' | 'u' => unicode = true,
            other => return Err(format!("Unknown option: log{other}")),
        }
    }
    if !archives && !files {
        archives = true;
    }
    let path = name
        .filter(|name| !name.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("rarinfo.log"));
    Ok(LogSpec {
        archives,
        files,
        append,
        unicode,
        path,
    })
}

/// Include ambiguous inputs too. Not having permission to delete a volume
/// does not mean a listing, extraction or edit may truncate it as a log.
pub(crate) fn archive_paths(reader: &rar_rs::ArchiveReader) -> Vec<PathBuf> {
    let report = reader.volume_ownership_report();
    report
        .confirmed_paths()
        .iter()
        .chain(report.unconfirmed_data_paths())
        .chain(report.unconfirmed_recovery_paths())
        .cloned()
        .collect()
}

/// Validation can reject a command before the write plan sees its inputs.
/// Protect explicit paths even when no catalog or glob was opened.
pub(crate) fn protect_request(
    ctx: &mut crate::runtime::CliContext,
    command: &crate::Command,
    misc: &parse::MiscSwitches,
) {
    use crate::Command;
    let protected = &mut ctx.protected_log_paths;
    let (archive, files) = match command {
        Command::Create(a) => {
            if let Some(module) = a.sfx_module.as_deref().filter(|s| !s.is_empty()) {
                protected.push(PathBuf::from(module));
            }
            (&a.archive, &a.files)
        }
        Command::Update(a) | Command::Freshen(a) | Command::Move(a) | Command::MoveFiles(a) => {
            (&a.archive, &a.files)
        }
        _ => return,
    };
    if let Some(comment) = misc.comment_file.as_deref().filter(|s| *s != "-") {
        protected.push(PathBuf::from(comment));
    }
    if misc.log_errors.is_none() {
        // Normal logs only run after collection has resolved the inputs.
        return;
    }
    let path = Path::new(archive);
    protected.push(path.to_owned());
    if path.extension().is_none() {
        protected.push(path.with_extension("rar"));
    }
    protected.extend(rar_rs::discover_volumes(
        crate::archive_ops::resolve_archive_path(archive),
    ));
    protected.extend(
        files
            .iter()
            .filter(|f| !f.contains(['*', '?']))
            .map(PathBuf::from),
    );
}

/// Include skipped inputs: a timestamp or overwrite decision to leave a file
/// alone must not be undone by truncating that same file as the command log.
pub(crate) fn protect_inputs(
    ctx: &mut crate::runtime::CliContext,
    misc: &parse::MiscSwitches,
    archive: &Path,
    sources: &[crate::name_policy::Collected],
) {
    if misc.log_errors.is_some() || !misc.log_specs.is_empty() {
        ctx.protected_log_paths.push(archive.to_owned());
        ctx.protected_log_paths
            .extend(rar_rs::discover_volumes(archive));
        ctx.protected_log_paths
            .extend(sources.iter().map(|item| item.path.clone()));
    }
}

/// Error reporting is best effort. Never append an error to the archive
/// whose bytes we just went to the trouble of preserving, or to a source.
pub(crate) fn append_error(log: Option<&str>, protected: &[PathBuf], message: &str) {
    let Some(log) = log else { return };
    let path = Path::new(log);
    let Ok(mut file) = std::fs::File::options()
        .append(true)
        .open(path)
        .or_else(|e| {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(e);
            }
            // A failed fresh create must not leave an error log in its place.
            let parent = |p: &Path| {
                p.parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(Path::new("."))
                    .canonicalize()
            };
            let dir = parent(path)?;
            if protected
                .iter()
                .any(|p| p.file_name() == path.file_name() && parent(p).is_ok_and(|d| d == dir))
            {
                return Err(e);
            }
            std::fs::File::options()
                .append(true)
                .create_new(true)
                .open(path)
        })
    else {
        return;
    };
    if conflicts(&file, path, protected).is_ok_and(|conflict| !conflict) {
        let _ = writeln!(file, "{message}");
    }
}

/// The input list may include dangling symlinks, an absent set base, or
/// names retired by a repack. Compare the opened log to surviving inputs.
fn conflicts(file: &std::fs::File, path: &Path, inputs: &[PathBuf]) -> std::io::Result<bool> {
    if inputs.is_empty() {
        return Ok(false);
    }
    #[cfg(any(unix, windows))]
    let (identity, of) = {
        let _ = path;
        (
            crate::links::handle_identity(file)?,
            crate::links::file_identity,
        )
    };
    #[cfg(not(any(unix, windows)))]
    let (identity, of) = {
        let _ = file;
        (path.canonicalize()?, Path::canonicalize)
    };
    for input in inputs {
        #[cfg(windows)]
        if input.is_dir() {
            // file_identity opens a file handle without directory access.
            continue;
        }
        match of(input) {
            Ok(id) if id == identity => return Ok(true),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(false)
}

/// Check every log before truncating or appending to any of them. Use the
/// opened handles so changing a symlink cannot redirect the subsequent write.
pub(crate) fn write_protected_logs(
    specs: &[LogSpec],
    archives: &[PathBuf],
    files: &[String],
    outputs: &[PathBuf],
) -> Result<(), error::CliError> {
    write_logs_with_inputs(specs, archives, files, outputs, &[])
}

pub(crate) fn write_logs_with_inputs(
    specs: &[LogSpec],
    archives: &[PathBuf],
    files: &[String],
    outputs: &[PathBuf],
    inputs: &[PathBuf],
) -> Result<(), error::CliError> {
    if specs.is_empty() {
        return Ok(());
    }
    #[cfg(any(unix, windows))]
    let protected = outputs
        .iter()
        .map(|path| crate::links::file_identity(path))
        .collect::<std::io::Result<std::collections::HashSet<_>>>()?;
    #[cfg(not(any(unix, windows)))]
    let protected = outputs
        .iter()
        .map(|path| path.canonicalize())
        .collect::<std::io::Result<std::collections::HashSet<_>>>()?;
    let mut logs = Vec::new();
    for spec in specs {
        if !(spec.archives && !archives.is_empty() || spec.files && !files.is_empty()) {
            continue;
        }
        let file = std::fs::File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .append(spec.append)
            .open(&spec.path)
            .map_err(|err| log_error(spec, err))?;
        #[cfg(any(unix, windows))]
        let identity = crate::links::handle_identity(&file)?;
        #[cfg(not(any(unix, windows)))]
        let identity = spec.path.canonicalize()?;
        if protected.contains(&identity) {
            return Err(error::CliError::with_code(
                format!("Cannot use archive output as log: {}", spec.path.display()),
                error::EXIT_CREATE,
            ));
        }
        if conflicts(&file, &spec.path, inputs)? {
            return Err(error::CliError::with_code(
                format!("Cannot use archive input as log: {}", spec.path.display()),
                error::EXIT_CREATE,
            ));
        }
        logs.push((spec, file));
    }
    for (spec, mut file) in logs {
        let mut text = String::new();
        if spec.archives {
            for archive in archives {
                text.push_str(&archive.display().to_string());
                text.push_str("\r\n");
            }
        }
        if spec.files {
            for file in files {
                text.push_str(file);
                text.push_str("\r\n");
            }
        }
        let bytes: Vec<u8> =
            if let Some(encoded) = crate::charset::encode(&text, crate::charset::OBJECT_LOG) {
                encoded
            } else if spec.unicode {
                let mut bytes = Vec::with_capacity(text.len() * 2);
                for unit in text.encode_utf16() {
                    bytes.extend_from_slice(&unit.to_le_bytes());
                }
                bytes
            } else {
                text.into_bytes()
            };
        // Opening with O_TRUNC used to leave devices such as /dev/null alone.
        if !spec.append && file.metadata()?.is_file() {
            file.set_len(0).map_err(|err| log_error(spec, err))?;
        }
        file.write_all(&bytes).map_err(|err| log_error(spec, err))?;
    }
    Ok(())
}

fn log_error(spec: &LogSpec, err: std::io::Error) -> error::CliError {
    error::CliError::with_code(
        format!("Cannot create {}: {err}", spec.path.display()),
        error::EXIT_CREATE,
    )
}
