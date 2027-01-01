//! Post-success cleanup: remove archived sources (`-df`) or
//! the extracted archive and its volumes (`-da`).

use super::error::{CliError, CliResult, EXIT_DELETE};
use super::name_policy::Collected;
use rar_rs::internal::staging::{self, FileProof};
use std::path::{Path, PathBuf};

pub fn refused(error: impl std::fmt::Display) -> CliError {
    CliError::with_fixed_code(format!("cleanup refused: {error}"), EXIT_DELETE)
}

pub fn locked<T>(first: &Path, action: impl FnOnce() -> CliResult<T>) -> CliResult<T> {
    staging::with_cleanup_lock(first, action).map_err(refused)?
}

/// Only remove committed sources. Redirects have their own paths, distinct
/// from both the member names and the targets they point to.
pub fn delete_sources(
    members: &[Collected],
    redirect_paths: impl IntoIterator<Item = PathBuf>,
    mut dirs: Vec<PathBuf>,
    recycle: bool,
    outputs: &[PathBuf],
    check: impl Fn(&Path) -> CliResult<()>,
) -> CliResult<()> {
    let mut files = Vec::new();
    for item in members {
        if item.is_dir {
            dirs.push(item.path.clone());
        } else {
            files.push(item.path.clone());
        }
    }
    for path in redirect_paths {
        // Windows unlinks directory symlinks and junctions with RemoveDirectory.
        #[cfg(windows)]
        if !recycle
            && std::fs::symlink_metadata(&path).is_ok_and(|meta| {
                use std::os::windows::fs::FileTypeExt;
                meta.file_type().is_symlink_dir()
            })
        {
            dirs.push(path);
            continue;
        }
        files.push(path);
    }
    // Installation can replace an input link with a regular output. Check
    // the final paths, including renamed SFX volumes, before deleting *any*
    // source. An unresolved output is not safe to clean up around either.
    let outputs = outputs
        .iter()
        .map(|path| path.canonicalize())
        .collect::<std::io::Result<std::collections::HashSet<_>>>()
        .map_err(refused)?;
    for path in files.iter().chain(&dirs) {
        if path
            .canonicalize()
            .is_ok_and(|absolute| outputs.contains(&absolute))
        {
            return Err(CliError::with_code(
                format!("cannot delete archive output {}", path.display()),
                EXIT_DELETE,
            ));
        }
        check(path)?;
    }
    let mut failures = if recycle {
        super::recycle::delete_files(&files, true)
    } else {
        let mut failures = Vec::new();
        for file in &files {
            check(file)?;
            failures.extend(super::recycle::delete_files(
                std::slice::from_ref(file),
                false,
            ));
        }
        failures
    };
    dirs.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    dirs.dedup();
    for dir in dirs {
        check(&dir)?;
        // Never recursively delete excluded files left in a source directory.
        if let Err(error) = std::fs::remove_dir(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            failures.push((dir, error));
        }
    }
    for (path, error) in &failures {
        eprintln!("rar: cannot delete {}: {error}", path.display());
    }
    if !failures.is_empty() {
        return Err(CliError::with_code(
            format!("-df: {} source(s) could not be deleted", failures.len()),
            EXIT_DELETE,
        ));
    }
    Ok(())
}

/// `-da` must never discover candidates in the output of extraction.
pub struct ArchiveCleanup {
    volumes: Vec<(PathBuf, FileProof)>,
    entries: usize,
}

impl ArchiveCleanup {
    /// Keep the catalog and input evidence in one publication generation.
    /// Never hold this lock over extraction, overwrite prompts or logging.
    pub fn open(
        ctx: &mut super::runtime::CliContext,
        path: &Path,
        password: Option<&str>,
        delete: bool,
    ) -> CliResult<(rar_rs::ArchiveReader, Option<Self>)> {
        let mut read = || {
            ctx.open(path, password, super::archive_ops::OpenPurpose::Read)
                .map(|o| o.reader)
        };
        if !delete {
            return Ok((read()?, None));
        }
        locked(path, || {
            let reader = read()?;
            let cleanup = Self::snapshot(&reader)?;
            Ok((reader, Some(cleanup)))
        })
    }

    fn snapshot(reader: &rar_rs::ArchiveReader) -> CliResult<Self> {
        let mut volumes = Vec::new();
        for path in reader.confirmed_volume_paths() {
            let proof = FileProof::capture(&path).map_err(refused)?;
            if proof.digest().is_none() {
                // A link is not permission to delete the rest of its set.
                volumes.clear();
                break;
            }
            volumes.push((path, proof));
        }
        Ok(Self {
            volumes,
            entries: reader.entries().len(),
        })
    }

    pub fn delete(
        self,
        report: &rar_rs::ExtractionReport,
        cancel: Option<&rar_rs::CancelToken>,
    ) -> CliResult<()> {
        let Some((first, _)) = self.volumes.first() else {
            return Ok(());
        };
        // Explicit partial extraction, skips, and directory-only runs are
        // useful, but none authorizes destruction of the complete archive.
        if report.written_count() == 0
            || !report.is_ok()
            || report.skipped_count() != 0
            || report.refused_count() != 0
        {
            return Ok(());
        }
        locked(first, || {
            if !staging::verify_extraction(report, self.entries).map_err(refused)? {
                return Ok(());
            }
            // A member can intentionally replace a REV. Exempt only that
            // exact destination, never another volume pointing to it.
            let written = report
                .written()
                .iter()
                .map(|p| location(p))
                .collect::<std::io::Result<std::collections::HashSet<_>>>()
                .map_err(refused)?;
            let mut remove = Vec::new();
            for (path, proof) in &self.volumes {
                if written.contains(&location(path).map_err(refused)?) {
                    continue;
                }
                proof
                    .verify(path)
                    .map_err(|e| refused(format!("{}: {e}", path.display())))?;
                remove.push((path, proof));
            }
            if cancel.is_some_and(rar_rs::CancelToken::is_cancelled) {
                return Err(rar_rs::RarError::Cancelled.into());
            }
            // No partial deletion on a failed preflight. External processes
            // can still change a name later, so check again at each unlink.
            for (path, proof) in remove {
                proof.check_entry(path).map_err(refused)?;
                std::fs::remove_file(path)
                    .map_err(|e| refused(format!("-da: cannot delete {}: {e}", path.display())))?;
            }
            Ok(())
        })
    }
}

fn location(path: &Path) -> std::io::Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?;
    Ok(parent.canonicalize()?.join(name))
}

#[cfg(test)]
#[test]
fn delete_sources_checks_final_outputs_before_unlinking_sources() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    let output = dir.path().join("set.sfx");
    std::fs::write(&source, b"source").unwrap();
    std::fs::write(&output, b"archive").unwrap();
    let member = Collected {
        path: source.clone(),
        name: "source".into(),
        is_dir: false,
        level: 0,
    };
    let error = delete_sources(
        &[member],
        [dir.path().join("./set.sfx")],
        Vec::new(),
        false,
        std::slice::from_ref(&output),
        |_| Ok(()),
    )
    .unwrap_err();
    assert_eq!(error.exit_code(), EXIT_DELETE);
    assert_eq!(std::fs::read(source).unwrap(), b"source");
    assert_eq!(std::fs::read(output).unwrap(), b"archive");
}
