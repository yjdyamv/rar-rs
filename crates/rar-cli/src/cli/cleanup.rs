//! Post-success cleanup: remove archived sources (`-df`) or
//! the extracted archive and its volumes (`-da`).

use super::error::{CliError, CliResult, EXIT_DELETE};
use super::name_policy::Collected;
use std::path::PathBuf;

/// Only remove committed sources. Redirects have their own paths, distinct
/// from both the member names and the targets they point to.
pub fn delete_sources(
    members: &[Collected],
    redirect_paths: impl IntoIterator<Item = PathBuf>,
    mut dirs: Vec<PathBuf>,
    recycle: bool,
    outputs: &[PathBuf],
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
        .collect::<std::io::Result<std::collections::HashSet<_>>>()?;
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
    }
    let mut failures = super::recycle::delete_files(&files, recycle);
    dirs.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    dirs.dedup();
    for dir in dirs {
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
pub struct ArchiveCleanup(Vec<(PathBuf, std::fs::Metadata)>);

impl ArchiveCleanup {
    pub fn snapshot(reader: &rar_rs::ArchiveReader) -> Self {
        let files = reader
            .confirmed_volume_paths()
            .into_iter()
            .filter_map(|path| {
                let meta = path.symlink_metadata().ok()?;
                meta.is_file().then_some((path, meta))
            })
            .collect();
        Self(files)
    }

    /// An overwrite can replace a real volume, even the archive itself. Use
    /// the actual destinations (including renamed members), not stored names.
    pub fn delete(self, written: &[PathBuf]) -> CliResult<()> {
        let outputs: std::collections::HashSet<_> = written
            .iter()
            .filter_map(|path| path.canonicalize().ok())
            .collect();
        for (path, before) in self.0 {
            let Ok(current) = path.symlink_metadata() else {
                continue;
            };
            let Ok(absolute) = path.canonicalize() else {
                continue;
            };
            if !current.is_file()
                || before.len() != current.len()
                || before.modified().ok() != current.modified().ok()
                || outputs.contains(&absolute)
            {
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if (before.dev(), before.ino()) != (current.dev(), current.ino()) {
                    continue;
                }
            }
            std::fs::remove_file(&path).map_err(|error| {
                CliError::with_code(
                    format!("-da: cannot delete {}: {error}", path.display()),
                    EXIT_DELETE,
                )
            })?;
        }
        Ok(())
    }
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
    )
    .unwrap_err();
    assert_eq!(error.exit_code(), EXIT_DELETE);
    assert_eq!(std::fs::read(source).unwrap(), b"source");
    assert_eq!(std::fs::read(output).unwrap(), b"archive");
}
