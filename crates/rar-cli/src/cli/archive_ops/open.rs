//! The one archive-opening policy table for the CLI binaries.

use std::path::{Path, PathBuf};

use rar_rs::{ArchiveReader, CancelToken, ScanStrategy};

use crate::cli::error::{CliError, CliResult};

use super::diagnostics::ArchiveDiagnostics;

/// Why a command is opening an archive; this selects the fallback policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenPurpose {
    /// Read/extract/test/list: salvage damaged containers, refuse missing sets.
    Read,
    /// Rewrite an existing archive from a staged copy.
    CreateSource,
    /// Stream `p` output, keeping the present prefix of a missing set.
    Print,
    /// Header-only listing: prefer the quick-open catalog.
    ListQuick,
}

/// Typed open request shared by every CLI command.
pub struct OpenRequest<'a> {
    pub path: &'a Path,
    pub password: Option<&'a str>,
    pub cancel: Option<&'a CancelToken>,
    pub purpose: OpenPurpose,
}

/// A successfully opened archive plus the diagnostics it implies.
pub struct OpenedArchive {
    pub reader: ArchiveReader,
    /// Absent volume named when `Print` salvaged a set with a missing part.
    pub missing_volume: Option<PathBuf>,
    pub diagnostics: ArchiveDiagnostics,
}

impl OpenedArchive {
    /// Merge this archive's initial diagnostics into a run context.
    pub fn absorb_diagnostics(self, diagnostics: &mut ArchiveDiagnostics) -> ArchiveReader {
        diagnostics.absorb(self.diagnostics);
        self.reader
    }
}

impl OpenPurpose {
    fn strategy(self) -> ScanStrategy {
        match self {
            Self::ListQuick => ScanStrategy::QuickOpenComplete,
            Self::Read | Self::CreateSource | Self::Print => ScanStrategy::Full,
        }
    }

    fn salvage_on_missing_volume(self) -> bool {
        matches!(
            self,
            Self::Read | Self::CreateSource | Self::Print | Self::ListQuick
        )
    }
}

/// Open an archive according to the purpose's strict/salvage policy.
pub fn open_archive(request: &OpenRequest<'_>) -> CliResult<OpenedArchive> {
    let path = request.path;
    let classify_non_rar_extension =
        matches!(request.purpose, OpenPurpose::Read | OpenPurpose::Print);
    let strict = open_with_strategy(request, request.purpose.strategy());
    let (reader, missing_volume) = match strict {
        Ok(reader) => (reader, None),
        Err(strict) => {
            let missing_volume_error = strict.missing_volume_member().is_some();
            match request.purpose {
                OpenPurpose::CreateSource if missing_volume_error => {
                    return Err(super::cannot_modify_volume());
                }
                OpenPurpose::Read if missing_volume_error => {
                    return Err(super::bad_archive_error(
                        path,
                        strict,
                        classify_non_rar_extension,
                    ));
                }
                OpenPurpose::ListQuick => match open_salvage(request) {
                    Ok(reader) => (reader, None),
                    Err(_) => {
                        return Err(super::bad_archive_error(
                            path,
                            strict,
                            classify_non_rar_extension,
                        ));
                    }
                },
                OpenPurpose::Print => {
                    if !request.purpose.salvage_on_missing_volume() {
                        return Err(super::bad_archive_error(
                            path,
                            strict,
                            classify_non_rar_extension,
                        ));
                    }
                    match open_salvage(request) {
                        Ok(reader) => {
                            let missing = if missing_volume_error {
                                super::missing_volume_after_set(path)
                            } else {
                                None
                            };
                            (reader, missing)
                        }
                        Err(_) => {
                            return Err(super::bad_archive_error(
                                path,
                                strict,
                                classify_non_rar_extension,
                            ));
                        }
                    }
                }
                OpenPurpose::Read | OpenPurpose::CreateSource => match open_salvage(request) {
                    Ok(reader) => (reader, None),
                    Err(_) => {
                        return Err(super::bad_archive_error(
                            path,
                            strict,
                            classify_non_rar_extension,
                        ));
                    }
                },
            }
        }
    };
    let diagnostics = ArchiveDiagnostics::from_reader(&reader);
    Ok(OpenedArchive {
        reader,
        missing_volume,
        diagnostics,
    })
}

fn open_with_strategy(
    request: &OpenRequest<'_>,
    strategy: ScanStrategy,
) -> CliResult<ArchiveReader> {
    let path = request.path;
    let open = |candidate: &Path| {
        let mut options = rar_rs::OpenOptions::new().scan_strategy(strategy);
        if let Some(password) = request.password {
            options = options.password(password);
        }
        if let Some(token) = request.cancel {
            options = options.with_cancel(token);
        }
        ArchiveReader::open_with(candidate, options)
    };
    let first = match open(path) {
        Ok(rar) => return Ok(rar),
        Err(error) => error,
    };
    // WinRAR infers `.rar` / `.part1.rar` for an extension-less argument even
    // when that path exists as a directory, and reports the inferred name when
    // neither exists. An existing regular file is still opened literally (a
    // non-RAR file keeps its "not a RAR archive" error instead of looking for
    // `<name>.rar`).
    let literal_file = std::fs::metadata(path).is_ok_and(|meta| meta.is_file());
    if path.extension().is_none() && !literal_file {
        let mut inferred_error = None;
        for candidate in super::inferred_archive_paths(path) {
            match open(&candidate) {
                Ok(rar) => return Ok(rar),
                Err(error) => {
                    if inferred_error.is_none() {
                        inferred_error = Some(error);
                    }
                }
            }
        }
        if let Some(error) = inferred_error {
            return Err(CliError::from_rar(
                error,
                crate::cli::error::FailureSite::OpenRead,
            ));
        }
    }
    Err(CliError::from_rar(
        first,
        crate::cli::error::FailureSite::OpenRead,
    ))
}

fn open_salvage(request: &OpenRequest<'_>) -> Result<ArchiveReader, rar_rs::RarError> {
    let mut salvage = rar_rs::SalvageOptions::new();
    if let Some(password) = request.password {
        salvage = salvage.password(password);
    }
    if let Some(token) = request.cancel {
        salvage = salvage.with_cancel(token);
    }
    ArchiveReader::open_salvage_with(request.path, salvage)
}
