//! The one archive-opening policy table for the CLI binaries.

use std::path::{Path, PathBuf};

use rar_rs::{ArchiveReader, CancelToken, ScanStrategy};

use crate::error::{CliError, CliResult};

use super::diagnostics::ArchiveDiagnostics;

/// Why a command is opening an archive; this selects the fallback policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OpenPurpose {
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
pub(crate) struct OpenRequest<'a> {
    pub(crate) path: &'a Path,
    pub(crate) password: Option<&'a str>,
    pub(crate) cancel: Option<&'a CancelToken>,
    pub(crate) purpose: OpenPurpose,
}

/// A successfully opened archive plus the diagnostics it implies.
pub(crate) struct OpenedArchive {
    pub(crate) reader: ArchiveReader,
    /// Absent volume named when `Print` salvaged a set with a missing part.
    pub(crate) missing_volume: Option<PathBuf>,
    pub(crate) diagnostics: ArchiveDiagnostics,
}

impl OpenedArchive {
    /// Merge this archive's initial diagnostics into a run context.
    pub(crate) fn absorb_diagnostics(self, diagnostics: &mut ArchiveDiagnostics) -> ArchiveReader {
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
pub(crate) fn open_archive(request: &OpenRequest<'_>) -> CliResult<OpenedArchive> {
    let path = request.path;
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
                    return Err(super::bad_archive_error(path, strict));
                }
                OpenPurpose::ListQuick => match open_salvage(request) {
                    Ok(reader) => (reader, None),
                    Err(_) => return Err(strict),
                },
                OpenPurpose::Print => {
                    if !request.purpose.salvage_on_missing_volume() {
                        return Err(super::bad_archive_error(path, strict));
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
                        Err(_) => return Err(super::bad_archive_error(path, strict)),
                    }
                }
                OpenPurpose::Read | OpenPurpose::CreateSource => match open_salvage(request) {
                    Ok(reader) => (reader, None),
                    Err(_) => return Err(super::bad_archive_error(path, strict)),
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
    if !path.exists() && path.extension().is_none() {
        for candidate in super::inferred_archive_paths(path) {
            if let Ok(rar) = open(&candidate) {
                return Ok(rar);
            }
        }
    }
    Err(CliError::from_rar(
        first,
        crate::error::FailureSite::OpenRead,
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
