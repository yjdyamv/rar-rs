//! Post-success cleanup: remove archived source directories (`-df`) or
//! the extracted archive and its volumes (`-da`).

/// Delete the source directories an archiving run took, deepest first.
///
/// WinRAR's `-df` removes the source directories too, not just the files it
/// archived: `Rar.exe a -df arc.rar src` leaves nothing behind, and a
/// directory that still holds files the archive did not take (an `-x`
/// exclusion, say) prints `Cannot delete src\sub` / `Directory is not empty`
/// and keeps exit 0. Only a failure to delete a *file* is an error.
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
