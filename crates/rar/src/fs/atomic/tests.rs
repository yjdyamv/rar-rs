use super::{install_durable, read_write_create, replace_file};

fn commit_files(
    parent: &std::path::Path,
    base: &str,
    install: &[(std::path::PathBuf, std::path::PathBuf)],
    retire: &[std::path::PathBuf],
) -> crate::error::RarResult<()> {
    super::lock::with_commit_lock(parent, base, || {
        super::commit_files_locked(parent, base, install, retire)
    })
}
use std::fs;
use std::path::Path;

/// `Path::new("bare.rar").parent()` is `Some("")`: a bare relative
/// archive name must still yield a real directory to journal and fsync
/// in, or the Unix multi-volume commit rolls back after staging.
#[test]
fn parent_dir_normalizes_an_empty_parent_to_the_current_directory() {
    assert_eq!(super::parent_dir(Path::new("bare.rar")), Path::new("."));
    assert_eq!(super::parent_dir(Path::new("./bare.rar")), Path::new("."));
    assert_eq!(super::parent_dir(Path::new("dir")), Path::new("."));
    assert_eq!(
        super::parent_dir(Path::new("sub/bare.rar")),
        Path::new("sub")
    );
}

#[test]
fn staging_create_never_truncates_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stage.tmp");
    std::fs::write(&path, b"keep").unwrap();

    assert!(read_write_create(&path).is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"keep");
}

#[test]
fn failed_replace_preserves_the_destination() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.tmp");
    let dest = dir.path().join("archive.rar");
    std::fs::write(&dest, b"original").unwrap();

    assert!(replace_file(&missing, &dest).is_err());
    assert_eq!(std::fs::read(dest).unwrap(), b"original");
}

#[test]
fn commit_files_restores_the_old_set_when_a_later_install_fails() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("set.part1.rar");
    let second = dir.path().join("set.part2.rar");
    std::fs::write(&first, b"old-1").unwrap();
    std::fs::write(&second, b"old-2").unwrap();
    let staged_first = dir.path().join(".stage-1");
    std::fs::write(&staged_first, b"new-1").unwrap();
    // The second staged file is deliberately missing so the install
    // fails after the first file already landed.
    let staged_second = dir.path().join(".stage-2");

    let install = vec![
        (staged_first.clone(), first.clone()),
        (staged_second, second.clone()),
    ];
    assert!(commit_files(dir.path(), "set", &install, &[]).is_err());

    assert_eq!(std::fs::read(&first).unwrap(), b"old-1");
    assert_eq!(std::fs::read(&second).unwrap(), b"old-2");
    // The installed file went back to its staged name for the caller's
    // cleanup instead of being lost or left at the final path.
    assert_eq!(std::fs::read(&staged_first).unwrap(), b"new-1");
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| super::is_staging_name(name))
        .collect();
    assert!(leftovers.is_empty(), "backup leftovers: {leftovers:?}");
}

#[test]
fn commit_files_replaces_and_retires_a_set() {
    let dir = tempfile::tempdir().unwrap();
    let keep = dir.path().join("set.part1.rar");
    let extra = dir.path().join("set.part2.rar");
    std::fs::write(&keep, b"old-1").unwrap();
    std::fs::write(&extra, b"old-2").unwrap();
    let staged = dir.path().join(".stage-1");
    std::fs::write(&staged, b"new-1").unwrap();

    commit_files(
        dir.path(),
        "set",
        &[(staged, keep.clone())],
        std::slice::from_ref(&extra),
    )
    .unwrap();
    assert_eq!(std::fs::read(&keep).unwrap(), b"new-1");
    assert!(!extra.exists());
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| super::is_staging_name(name))
        .collect();
    assert!(leftovers.is_empty(), "commit leftovers: {leftovers:?}");
}

#[test]
fn recovery_rolls_back_a_prepared_commit() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let final_path = parent.join("set.part1.rar");
    // The old file was parked and the new one installed, then the writer
    // was killed before the done marker was written.
    let backup = parent.join(".set.part1.rar.rar5bak-x");
    let staged = parent.join(".set.part1.rar.rar5tmp-x.part1.rar");
    std::fs::write(&backup, b"old").unwrap();
    std::fs::write(&final_path, b"new").unwrap();
    std::fs::write(
        super::journal_path(parent, "set"),
        format!(
            "rar5commit v1\nbackup\t{}\t{}\ninstall\t{}\t{}\n",
            backup.file_name().unwrap().to_string_lossy(),
            final_path.file_name().unwrap().to_string_lossy(),
            staged.file_name().unwrap().to_string_lossy(),
            final_path.file_name().unwrap().to_string_lossy(),
        ),
    )
    .unwrap();

    super::recover_interrupted_commit(parent, "set").unwrap();

    assert_eq!(std::fs::read(&final_path).unwrap(), b"old");
    assert!(!backup.exists());
    assert!(!super::journal_path(parent, "set").exists());
}

#[test]
fn recovery_keeps_the_new_set_when_committed() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let final_path = parent.join("set.part1.rar");
    let backup = parent.join(".set.part1.rar.rar5bak-y");
    let staged = parent.join(".set.part1.rar.rar5tmp-y.part1.rar");
    std::fs::write(&backup, b"old").unwrap();
    std::fs::write(&final_path, b"new").unwrap();
    std::fs::write(
        super::journal_path(parent, "set"),
        format!(
            "rar5commit v1\nbackup\t{}\t{}\ninstall\t{}\t{}\n",
            backup.file_name().unwrap().to_string_lossy(),
            final_path.file_name().unwrap().to_string_lossy(),
            staged.file_name().unwrap().to_string_lossy(),
            final_path.file_name().unwrap().to_string_lossy(),
        ),
    )
    .unwrap();
    std::fs::write(super::commit_done_path(parent, "set"), b"").unwrap();

    super::recover_interrupted_commit(parent, "set").unwrap();

    assert_eq!(std::fs::read(&final_path).unwrap(), b"new");
    assert!(!backup.exists());
    assert!(!super::commit_done_path(parent, "set").exists());
    assert!(!super::journal_path(parent, "set").exists());
}

/// A kill between the phase-1 parks leaves some finals parked (backup
/// file present) and later ones untouched (backup file missing even
/// though the journal planned one). Recovery must never delete the
/// untouched final: it is the only copy of the old data.
#[test]
fn recovery_leaves_an_unparked_final_alone_when_the_park_was_interrupted() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let name = |path: &std::path::Path| path.file_name().unwrap().to_string_lossy().into_owned();
    let first = parent.join("set.part1.rar");
    let second = parent.join("set.part2.rar");
    let first_backup = parent.join(".set.part1.rar.rar5bak-x");
    // The second park never ran, so this planned backup does not exist.
    let planned_second_backup = parent.join(".set.part2.rar.rar5bak-x");
    let first_staged = parent.join(".set.part1.rar.rar5tmp-x");
    let second_staged = parent.join(".set.part2.rar.rar5tmp-x");
    std::fs::write(&first_backup, b"old-1").unwrap();
    std::fs::write(&second, b"old-2").unwrap();
    std::fs::write(&first_staged, b"new-1").unwrap();
    std::fs::write(&second_staged, b"new-2").unwrap();
    std::fs::write(
        super::journal_path(parent, "set"),
        format!(
            "rar5commit v1\n\
             backup\t{}\t{}\n\
             backup\t{}\t{}\n\
             install\t{}\t{}\n\
             install\t{}\t{}\n",
            name(&first_backup),
            name(&first),
            name(&planned_second_backup),
            name(&second),
            name(&first_staged),
            name(&first),
            name(&second_staged),
            name(&second),
        ),
    )
    .unwrap();

    super::recover_interrupted_commit(parent, "set").unwrap();

    // The parked original came back; the untouched final stayed put.
    assert_eq!(std::fs::read(&first).unwrap(), b"old-1");
    assert_eq!(std::fs::read(&second).unwrap(), b"old-2");
    assert!(!first_backup.exists());
    assert!(!first_staged.exists());
    assert!(!second_staged.exists());
    assert!(!super::journal_path(parent, "set").exists());
}

/// A kill after all parks but before any install: every final is
/// missing and every backup exists, so recovery restores the complete
/// old set and discards the staged files.
#[test]
fn recovery_restores_every_parked_final_when_no_install_ran() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let name = |path: &std::path::Path| path.file_name().unwrap().to_string_lossy().into_owned();
    let first = parent.join("set.part1.rar");
    let second = parent.join("set.part2.rar");
    let first_backup = parent.join(".set.part1.rar.rar5bak-x");
    let second_backup = parent.join(".set.part2.rar.rar5bak-x");
    let first_staged = parent.join(".set.part1.rar.rar5tmp-x");
    let second_staged = parent.join(".set.part2.rar.rar5tmp-x");
    std::fs::write(&first_backup, b"old-1").unwrap();
    std::fs::write(&second_backup, b"old-2").unwrap();
    std::fs::write(&first_staged, b"new-1").unwrap();
    std::fs::write(&second_staged, b"new-2").unwrap();
    std::fs::write(
        super::journal_path(parent, "set"),
        format!(
            "rar5commit v1\n\
             backup\t{}\t{}\n\
             backup\t{}\t{}\n\
             install\t{}\t{}\n\
             install\t{}\t{}\n",
            name(&first_backup),
            name(&first),
            name(&second_backup),
            name(&second),
            name(&first_staged),
            name(&first),
            name(&second_staged),
            name(&second),
        ),
    )
    .unwrap();

    super::recover_interrupted_commit(parent, "set").unwrap();

    assert_eq!(std::fs::read(&first).unwrap(), b"old-1");
    assert_eq!(std::fs::read(&second).unwrap(), b"old-2");
    assert!(!first_backup.exists());
    assert!(!second_backup.exists());
    assert!(!first_staged.exists());
    assert!(!second_staged.exists());
    assert!(!super::journal_path(parent, "set").exists());
}

/// A file installed where nothing pre-existed (no backup record) is the
/// new set's own bytes and must still be removed on rollback.
#[test]
fn recovery_removes_an_installed_final_with_no_parked_original() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let final_path = parent.join("set.part1.rar");
    let staged = parent.join(".set.part1.rar.rar5tmp-x");
    std::fs::write(&final_path, b"new").unwrap();
    std::fs::write(
        super::journal_path(parent, "set"),
        format!(
            "rar5commit v1\ninstall\t{}\t{}\n",
            staged.file_name().unwrap().to_string_lossy(),
            final_path.file_name().unwrap().to_string_lossy(),
        ),
    )
    .unwrap();

    super::recover_interrupted_commit(parent, "set").unwrap();

    assert!(!final_path.exists(), "a fresh install must be rolled back");
    assert!(!staged.exists());
    assert!(!super::journal_path(parent, "set").exists());
}

#[test]
fn replace_installs_the_staged_file() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("stage.tmp");
    let dest = dir.path().join("archive.rar");
    std::fs::write(&src, b"replacement").unwrap();
    std::fs::write(&dest, b"original").unwrap();

    replace_file(&src, &dest).unwrap();
    assert_eq!(std::fs::read(dest).unwrap(), b"replacement");
    assert!(!src.exists());
}

#[cfg(unix)]
#[test]
fn install_keeps_read_only_and_execute_access_but_not_special_bits() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("archive.sfx");
    let src = dir.path().join("stage.tmp");
    for mode in [0o400, 0o600, 0o750, 0o4700] {
        std::fs::write(&src, b"new").unwrap();
        std::fs::File::create_new(&dest).unwrap();
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(mode)).unwrap();
        install_durable(&src, &dest).unwrap();
        assert_eq!(
            dest.metadata().unwrap().permissions().mode() & 0o7777,
            mode & 0o777
        );
        std::fs::remove_file(&dest).unwrap();
    }
}

#[test]
fn install_durable_replaces_the_destination_and_consumes_the_stage() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("stage.tmp");
    let dest = dir.path().join("archive.rar");
    std::fs::write(&src, b"durable").unwrap();
    std::fs::write(&dest, b"original").unwrap();

    install_durable(&src, &dest).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"durable");
    assert!(!src.exists());
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| super::is_staging_name(name))
        .collect();
    assert!(leftovers.is_empty(), "install leftovers: {leftovers:?}");
}

#[cfg(not(unix))]
#[test]
fn journal_field_escaping_round_trips_controls() {
    for name in [
        "plain",
        "tab\there",
        "line\nbreak",
        "carriage\rreturn",
        "back\\slash",
        "controls\x01\x1f\x7f",
        "all\t\n\\of them\r\x01",
    ] {
        let escaped = super::escape_journal_field(name);
        assert!(
            !escaped.chars().any(char::is_control),
            "escaped field still holds a control character: {escaped:?}"
        );
        assert_eq!(
            super::unescape_journal_field(&escaped).as_deref(),
            Some(name)
        );
    }
    assert!(super::unescape_journal_field("unknown\\x").is_none());
    assert!(super::unescape_journal_field("\\x0").is_none());
    assert!(super::unescape_journal_field("\\xzz").is_none());
    assert!(super::unescape_journal_field("raw\ttab").is_none());
    assert!(super::unescape_journal_field("trailing\\").is_none());
}

#[test]
fn journal_names_must_be_plain_siblings() {
    for bad in ["", ".", "..", "../x", "a/b", "nul\0"] {
        assert!(
            !super::plain_journal_name(std::ffi::OsStr::new(bad)),
            "{bad:?} accepted"
        );
    }
    assert!(super::plain_journal_name(std::ffi::OsStr::new(
        "set.part1.rar"
    )));
    assert!(super::plain_journal_name(std::ffi::OsStr::new(
        ".set.part1.rar.rar5bak-abc"
    )));
    // A backslash is an ordinary character on Unix and a separator on
    // Windows; `C:evil` is drive-relative only on Windows.
    #[cfg(unix)]
    assert!(super::plain_journal_name(std::ffi::OsStr::new("a\\b")));
    #[cfg(windows)]
    assert!(!super::plain_journal_name(std::ffi::OsStr::new("a\\b")));
    #[cfg(windows)]
    assert!(!super::plain_journal_name(std::ffi::OsStr::new("C:evil")));
}

#[test]
fn recovery_ignores_bad_records_and_keeps_the_journal() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("archive");
    std::fs::create_dir(&parent).unwrap();
    let outside = dir.path().join("victim");
    std::fs::write(&outside, b"keep").unwrap();

    let final_path = parent.join("set.part1.rar");
    std::fs::write(&final_path, b"new").unwrap();
    let backup = parent.join(".set.part1.rar.rar5bak-x");
    std::fs::write(&backup, b"old").unwrap();

    // The forward-slash traversal stays rejected on every platform; the
    // escaped backslash traversal is only a traversal on Windows (on Unix
    // it is an ordinary, harmless sibling name). The over-long and
    // unknown-kind records are malformed everywhere.
    let escaped_traversal = "..\\\\..\\\\victim";
    std::fs::write(
        super::journal_path(&parent, "set"),
        format!(
            "rar5commit v2\n\
             install\t../../victim\t../../victim\n\
             install\t{escaped_traversal}\t{escaped_traversal}\n\
             install\thas\textra\tfields\n\
             bogus\tone\ttwo\n\
             backup\t{}\t{}\n",
            backup.file_name().unwrap().to_string_lossy(),
            final_path.file_name().unwrap().to_string_lossy(),
        ),
    )
    .unwrap();

    super::recover_interrupted_commit(&parent, "set").unwrap();

    assert_eq!(std::fs::read(&outside).unwrap(), b"keep");
    // The valid backup record still rolled the parked original back.
    assert_eq!(std::fs::read(&final_path).unwrap(), b"old");
    assert!(!backup.exists());
    // Skipped records keep the journal for inspection instead of being
    // silently forgotten and deleted.
    assert!(super::journal_path(&parent, "set").exists());
}

#[test]
fn recovery_leaves_an_unknown_version_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let final_path = parent.join("set.part1.rar");
    std::fs::write(&final_path, b"new").unwrap();
    let journal = super::journal_path(parent, "set");

    for header in ["rar5commit v9", "rar5commit v1x", "not a journal"] {
        std::fs::write(
            &journal,
            format!("{header}\ninstall\tset.part1.rar\tset.part1.rar\n"),
        )
        .unwrap();
        super::recover_interrupted_commit(parent, "set").unwrap();
        assert_eq!(std::fs::read(&final_path).unwrap(), b"new");
        assert!(journal.exists(), "journal with {header:?} must be kept");
    }
}

#[test]
fn write_commit_journal_escapes_control_characters() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let from = parent.join("bad\rname\x01");
    let to = parent.join("final.rar");

    super::write_commit_journal(parent, "set", &[(from, to)], &[], &[]).unwrap();
    let text = std::fs::read_to_string(super::journal_path(parent, "set")).unwrap();
    assert_eq!(
        text.lines().count(),
        2,
        "records must stay on one line: {text:?}"
    );
    assert!(text.contains("bad\\rname\\x01"), "{text:?}");
}

#[cfg(unix)]
#[test]
fn journal_round_trips_control_and_backslash_names_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let backup = parent.join(".set.part1.rar.rar5bak-\t\n\r\x01\\");
    let final_path = parent.join("set.part1.rar");
    let staged = parent.join(".set.part1.rar.rar5tmp-x");
    std::fs::write(&backup, b"old").unwrap();
    std::fs::write(&final_path, b"new").unwrap();

    let install = vec![(staged, final_path.clone())];
    super::write_commit_journal(
        parent,
        "set",
        &[(backup.clone(), final_path.clone())],
        &install,
        &[],
    )
    .unwrap();
    let text = std::fs::read_to_string(super::journal_path(parent, "set")).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "records must stay on one line: {text:?}");
    assert!(
        lines
            .iter()
            .skip(1)
            .all(|line| line.split('\t').count() == 3),
        "malformed record: {text:?}"
    );
    assert_eq!(
        super::unescape_journal_name(lines[1].split('\t').nth(1).unwrap()).as_deref(),
        Some(backup.file_name().unwrap()),
        "escaped field must round-trip: {text:?}"
    );

    super::recover_interrupted_commit(parent, "set").unwrap();
    assert_eq!(std::fs::read(&final_path).unwrap(), b"old");
    assert!(!backup.exists());
    assert!(!super::journal_path(parent, "set").exists());
}

/// A name with invalid UTF-8 bytes is escaped byte-for-byte on Unix, so
/// recovery restores the original file instead of renaming to the
/// U+FFFD spelling (which could delete or overwrite a different file).
#[cfg(unix)]
#[test]
fn journal_round_trips_non_utf8_names_on_disk() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;

    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let final_path = parent.join(OsString::from_vec(b"caf\xE9.part1.rar".to_vec()));
    let backup = parent.join(OsString::from_vec(b".caf\xE9.part1.rar.rar5bak-x".to_vec()));
    let staged = parent.join(OsString::from_vec(b".caf\xE9.part1.rar.rar5tmp-x".to_vec()));
    // A different file at the lossy (U+FFFD) spelling: the old
    // journal encoded this name, so recovery must not touch it.
    let decoy = parent.join("caf\u{FFFD}.part1.rar");
    std::fs::write(&backup, b"old").unwrap();
    std::fs::write(&final_path, b"new").unwrap();
    std::fs::write(&decoy, b"decoy").unwrap();

    let install = vec![(staged.clone(), final_path.clone())];
    super::write_commit_journal(
        parent,
        "set",
        &[(backup.clone(), final_path.clone())],
        &install,
        &[],
    )
    .unwrap();
    // The journal stays valid UTF-8 and carries the raw byte escaped,
    // never the U+FFFD replacement character.
    let text = std::fs::read_to_string(super::journal_path(parent, "set")).unwrap();
    assert!(!text.contains('\u{FFFD}'), "{text:?}");
    assert!(text.contains("caf\\xe9.part1.rar"), "{text:?}");

    super::recover_interrupted_commit(parent, "set").unwrap();

    assert_eq!(std::fs::read(&final_path).unwrap(), b"old");
    assert_eq!(
        std::fs::read(&decoy).unwrap(),
        b"decoy",
        "the U+FFFD spelling names a different file and must survive"
    );
    assert!(!backup.exists(), "the parked original must be consumed");
    assert!(!staged.exists());
    assert!(!super::journal_path(parent, "set").exists());
}

/// An uncommitted [`super::StagedFile`] removes its staged sibling on
/// drop and leaves the destination untouched.
#[test]
fn staged_file_drops_its_temp_when_uncommitted() {
    use std::io::Write;

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("archive.rar");
    std::fs::write(&dest, b"original").unwrap();

    {
        let (staged, mut file) = super::StagedFile::create(&dest).unwrap();
        file.write_all(b"new").unwrap();
        assert!(staged.path().exists());
    }

    assert_eq!(std::fs::read(&dest).unwrap(), b"original");
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| super::is_staging_name(name))
        .collect();
    assert!(leftovers.is_empty(), "staged leftovers: {leftovers:?}");
}

/// A failed install (here: the destination is a directory) keeps the
/// staged file until drop, so a caller can retry or clean it.
#[test]
fn staged_file_sweeps_the_stage_when_commit_fails() {
    use std::io::Write;

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("t.rar");
    std::fs::create_dir(&dest).unwrap();

    let (staged, mut file) = super::StagedFile::create(&dest).unwrap();
    file.write_all(b"new").unwrap();
    drop(file);
    let staged_path = staged.path().to_path_buf();

    assert!(staged.commit().is_err());
    assert!(
        !staged_path.exists(),
        "the failed commit sweeps its stage immediately"
    );
    assert!(dest.is_dir(), "the destination must stay untouched");
}

#[test]
fn staged_file_commits_over_the_destination() {
    use std::io::Write;

    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("archive.rar");
    std::fs::write(&dest, b"original").unwrap();

    let (staged, mut file) = super::StagedFile::create(&dest).unwrap();
    let staged_path = staged.path().to_path_buf();
    file.write_all(b"durable").unwrap();
    drop(file);
    staged.commit().unwrap();

    assert_eq!(std::fs::read(&dest).unwrap(), b"durable");
    assert!(!staged_path.exists());
}

/// `StagedCopy` copies the original, installs the copy over it on commit
/// and removes an uncommitted copy on drop.
#[test]
fn staged_copy_installs_the_copy_over_the_original() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("archive.rar");
    std::fs::write(&dest, b"original").unwrap();

    let staged_path = {
        let staged = super::StagedCopy::create(&dest).unwrap();
        assert_eq!(std::fs::read(staged.path()).unwrap(), b"original");
        std::fs::write(staged.path(), b"updated").unwrap();
        let staged_path = staged.path().to_path_buf();
        staged.commit().unwrap();
        staged_path
    };

    assert_eq!(std::fs::read(&dest).unwrap(), b"updated");
    assert!(!staged_path.exists());
}

/// A dropped, uncommitted copy leaves the original untouched and cleans
/// up its sibling.
#[test]
fn staged_copy_drops_uncommitted_copies() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("archive.rar");
    std::fs::write(&dest, b"original").unwrap();

    let staged_path = {
        let staged = super::StagedCopy::create(&dest).unwrap();
        let staged_path = staged.path().to_path_buf();
        std::fs::write(&staged_path, b"garbage").unwrap();
        staged_path
    };

    assert_eq!(std::fs::read(&dest).unwrap(), b"original");
    assert!(!staged_path.exists());
}

/// A failed commit sweeps the staged copy immediately and never touches the
/// original.
#[test]
fn staged_copy_sweeps_the_stage_when_commit_fails() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("archive.rar");
    std::fs::write(&dest, b"original").unwrap();

    let staged = super::StagedCopy::create(&dest).unwrap();
    let staged_path = staged.path().to_path_buf();
    std::fs::remove_file(&dest).unwrap();
    std::fs::create_dir(&dest).unwrap();

    assert!(staged.commit().is_err());
    assert!(
        !staged_path.exists(),
        "the failed commit sweeps its stage immediately"
    );
    assert!(dest.is_dir(), "the destination must stay untouched");
}

/// A failed copy removes the reserved sibling instead of leaking it.
#[test]
fn staged_copy_leaves_nothing_behind_when_the_source_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("missing.rar");

    let error = match super::StagedCopy::create(&dest) {
        Ok(_) => panic!("create must fail when the source is missing"),
        Err(error) => error,
    };
    assert!(
        matches!(error, crate::error::RarError::Io(_)),
        "got {error:?}"
    );
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "no staged sibling remains"
    );
}

/// Write a staged sibling for `final_path` the way a lower-level builder
/// would, and hand it to a set with [`super::StagedSet::track`].
fn staged_sibling(final_path: &Path, bytes: &[u8]) -> std::path::PathBuf {
    let (staged, _file) = super::create_temp(final_path).unwrap();
    std::fs::write(&staged, bytes).unwrap();
    staged
}

#[test]
fn staged_set_drops_staged_files_when_uncommitted() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("set.part1.rar");
    let second = dir.path().join("set.part2.rar");
    std::fs::write(&first, b"old-1").unwrap();
    std::fs::write(&second, b"old-2").unwrap();

    let (first_staged, second_staged) = {
        let mut set = super::StagedSet::new(dir.path(), "set").unwrap();
        let first_staged = staged_sibling(&first, b"new-1");
        set.track(first_staged.clone(), &first);
        let second_staged = staged_sibling(&second, b"new-2");
        set.track(second_staged.clone(), &second);
        (first_staged, second_staged)
    };

    assert_eq!(std::fs::read(&first).unwrap(), b"old-1");
    assert_eq!(std::fs::read(&second).unwrap(), b"old-2");
    assert!(!first_staged.exists() && !second_staged.exists());
}

#[test]
fn staged_set_commits_tracked_files() {
    let dir = tempfile::tempdir().unwrap();
    let keep = dir.path().join("set.part1.rar");
    std::fs::write(&keep, b"old-1").unwrap();

    let mut set = super::StagedSet::new(dir.path(), "set").unwrap();
    let staged = staged_sibling(&keep, b"new-1");
    set.track(staged, &keep);
    set.commit().unwrap();

    assert_eq!(std::fs::read(&keep).unwrap(), b"new-1");
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| super::is_staging_name(name))
        .collect();
    assert!(leftovers.is_empty(), "commit leftovers: {leftovers:?}");
}

/// A failed set commit rolls the finals back and the set's drop removes
/// every staged file: no partial set, no leftovers.
#[test]
fn staged_set_failed_commit_cleans_the_staged_files() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("set.part1.rar");
    let second = dir.path().join("set.part2.rar");
    std::fs::write(&first, b"old-1").unwrap();
    std::fs::write(&second, b"old-2").unwrap();

    let mut set = super::StagedSet::new(dir.path(), "set").unwrap();
    let first_staged = staged_sibling(&first, b"new-1");
    set.track(first_staged, &first);
    let second_staged = staged_sibling(&second, b"new-2");
    set.track(second_staged.clone(), &second);
    // Remove the second staged file so the install fails after the first
    // one already landed.
    std::fs::remove_file(&second_staged).unwrap();

    assert!(set.commit().is_err());
    assert_eq!(std::fs::read(&first).unwrap(), b"old-1");
    assert_eq!(std::fs::read(&second).unwrap(), b"old-2");
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| super::is_staging_name(name))
        .collect();
    assert!(leftovers.is_empty(), "leftovers: {leftovers:?}");
}

/// A parked original stays at its parked name after a successful commit
/// while the rebuilt staged file lands at the final path.
#[test]
fn staged_set_commit_keeps_a_parked_original() {
    let dir = tempfile::tempdir().unwrap();
    let final_path = dir.path().join("set.part2.rar");
    let parked = final_path.with_extension("rar.bad");
    std::fs::write(&final_path, b"damaged").unwrap();

    let mut set = super::StagedSet::new(dir.path(), "set").unwrap();
    let staged = staged_sibling(&final_path, b"rebuilt");
    set.track(staged, &final_path);
    set.park(&final_path, parked.clone());
    set.commit().unwrap();

    assert_eq!(std::fs::read(&final_path).unwrap(), b"rebuilt");
    assert_eq!(std::fs::read(&parked).unwrap(), b"damaged");
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| super::is_staging_name(name))
        .collect();
    assert!(leftovers.is_empty(), "commit leftovers: {leftovers:?}");
}

/// A failed commit restores the parked original and the parked name is
/// gone: the damaged volume is never lost, and no `.bad` copy is left.
#[test]
fn staged_set_failed_commit_restores_a_parked_original() {
    let dir = tempfile::tempdir().unwrap();
    let final_path = dir.path().join("set.part2.rar");
    let parked = final_path.with_extension("rar.bad");
    std::fs::write(&final_path, b"damaged").unwrap();

    let mut set = super::StagedSet::new(dir.path(), "set").unwrap();
    let staged = staged_sibling(&final_path, b"rebuilt");
    set.track(staged.clone(), &final_path);
    set.park(&final_path, parked.clone());
    // Remove the staged file so the install fails after the park ran.
    std::fs::remove_file(&staged).unwrap();

    assert!(set.commit().is_err());
    assert_eq!(std::fs::read(&final_path).unwrap(), b"damaged");
    assert!(!parked.exists(), "the parked copy must be moved back");
}

/// A kill between the journaled park and the install: the journal names
/// the park, so recovery removes the new install and returns the parked
/// original to its final name.
#[test]
fn recovery_restores_a_journaled_park() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let final_path = parent.join("set.part2.rar");
    let parked = parent.join("set.part2.rar.bad");
    let staged = parent.join(".set.part2.rar.rar5tmp-x");
    std::fs::write(&parked, b"damaged").unwrap();
    std::fs::write(&final_path, b"rebuilt").unwrap();
    std::fs::write(
        super::journal_path(parent, "set"),
        format!(
            "rar5commit v3\npark\t{}\t{}\ninstall\t{}\t{}\n",
            parked.file_name().unwrap().to_string_lossy(),
            final_path.file_name().unwrap().to_string_lossy(),
            staged.file_name().unwrap().to_string_lossy(),
            final_path.file_name().unwrap().to_string_lossy(),
        ),
    )
    .unwrap();

    super::recover_interrupted_commit(parent, "set").unwrap();

    assert_eq!(std::fs::read(&final_path).unwrap(), b"damaged");
    assert!(!parked.exists());
    assert!(!super::journal_path(parent, "set").exists());
}

/// With the done marker present the committed rebuild wins: the journaled
/// park stays at its parked name (it is the kept damaged original).
#[test]
fn recovery_keeps_a_journaled_park_when_committed() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let final_path = parent.join("set.part2.rar");
    let parked = parent.join("set.part2.rar.bad");
    let staged = parent.join(".set.part2.rar.rar5tmp-x");
    std::fs::write(&parked, b"damaged").unwrap();
    std::fs::write(&final_path, b"rebuilt").unwrap();
    std::fs::write(
        super::journal_path(parent, "set"),
        format!(
            "rar5commit v3\npark\t{}\t{}\ninstall\t{}\t{}\n",
            parked.file_name().unwrap().to_string_lossy(),
            final_path.file_name().unwrap().to_string_lossy(),
            staged.file_name().unwrap().to_string_lossy(),
            final_path.file_name().unwrap().to_string_lossy(),
        ),
    )
    .unwrap();
    std::fs::write(super::commit_done_path(parent, "set"), b"").unwrap();

    super::recover_interrupted_commit(parent, "set").unwrap();

    assert_eq!(std::fs::read(&final_path).unwrap(), b"rebuilt");
    assert_eq!(std::fs::read(&parked).unwrap(), b"damaged");
    assert!(!super::commit_done_path(parent, "set").exists());
    assert!(!super::journal_path(parent, "set").exists());
}

/// A kill between writing the journal and the park rename: the park file
/// is absent and the final still holds the original, so recovery must
/// leave it untouched.
#[test]
fn recovery_leaves_the_final_alone_when_the_park_never_ran() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let final_path = parent.join("set.part2.rar");
    let parked = parent.join("set.part2.rar.bad");
    std::fs::write(&final_path, b"damaged").unwrap();
    std::fs::write(
        super::journal_path(parent, "set"),
        format!(
            "rar5commit v3\npark\t{}\t{}\n",
            parked.file_name().unwrap().to_string_lossy(),
            final_path.file_name().unwrap().to_string_lossy(),
        ),
    )
    .unwrap();

    super::recover_interrupted_commit(parent, "set").unwrap();

    assert_eq!(std::fs::read(&final_path).unwrap(), b"damaged");
    assert!(!parked.exists());
    assert!(!super::journal_path(parent, "set").exists());
}

/// A park whose final vanished before the commit makes the phase-1 rename
/// fail; parks that already ran must be rolled back.
#[test]
fn staged_set_park_rename_failure_restores_earlier_parks() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("set.part1.rar");
    let first_parked = dir.path().join("set.part1.rar.bad");
    let missing = dir.path().join("set.part2.rar");
    let missing_parked = dir.path().join("set.part2.rar.bad");
    std::fs::write(&first, b"damaged-1").unwrap();

    let mut set = super::StagedSet::new(dir.path(), "set").unwrap();
    set.park(&first, first_parked.clone());
    set.park(&missing, missing_parked.clone());

    assert!(set.commit().is_err());
    assert_eq!(std::fs::read(&first).unwrap(), b"damaged-1");
    assert!(
        !first_parked.exists(),
        "the earlier park must be rolled back"
    );
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| super::is_staging_name(name))
        .collect();
    assert!(leftovers.is_empty(), "leftovers: {leftovers:?}");
}

#[cfg(unix)]
thread_local! {
    pub(super) static FAIL_PARENT_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(unix)]
#[test]
fn journal_sync_failure_precedes_the_first_park() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let dest = parent.join("one");
    let staged = staged_sibling(&dest, b"new");
    fs::write(&dest, b"old").unwrap();
    FAIL_PARENT_SYNC.set(true);
    assert!(commit_files(parent, "set", &[(staged.clone(), dest.clone())], &[]).is_err());
    assert_eq!(fs::read(&dest).unwrap(), b"old");
    assert_eq!(fs::read(&staged).unwrap(), b"new");
    assert!(super::journal_path(parent, "set").is_file());
    super::recover_interrupted_commit(parent, "set").unwrap();
    assert_eq!(fs::read(dest).unwrap(), b"old");
    assert_eq!(fs::read_dir(parent).unwrap().count(), 1);
}

#[cfg(unix)]
#[test]
fn recovery_sync_failure_preserves_both_sets_until_the_decision_is_durable() {
    for committed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        let journal = super::journal_path(parent, "set");
        let marker = super::commit_done_path(parent, "set");
        let plan = "rar5commit v3\nbackup\t.one.bak\tone\ninstall\tstage\tone\n";
        fs::write(&journal, plan).unwrap();
        fs::write(parent.join("one"), b"new").unwrap();
        fs::write(parent.join(".one.bak"), b"old").unwrap();
        // A process died just after creating the marker, or unlinking it
        // to undo a failed commit, before syncing the directory.
        if committed {
            fs::write(&marker, b"").unwrap();
        }
        for _ in 0..2 {
            FAIL_PARENT_SYNC.set(true);
            assert!(super::recover_interrupted_commit(parent, "set").is_err());
            assert_eq!(fs::read_to_string(&journal).unwrap(), plan);
            assert_eq!(marker.exists(), committed);
            assert_eq!(fs::read(parent.join("one")).unwrap(), b"new");
            assert_eq!(fs::read(parent.join(".one.bak")).unwrap(), b"old");
        }
        for _ in 0..2 {
            super::recover_interrupted_commit(parent, "set").unwrap();
            let expected = if committed { b"new" } else { b"old" };
            assert_eq!(fs::read(parent.join("one")).unwrap(), expected);
            assert_eq!(fs::read_dir(parent).unwrap().count(), 1);
        }
    }
}

/// A kill after the journal removal but before the marker removal leaves
/// a journal-less done marker; recovery clears it so a later commit
/// killed mid-write is not misread as finished.
#[test]
fn recovery_clears_a_stale_done_marker_without_a_journal() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let marker = super::commit_done_path(parent, "set");
    fs::write(&marker, b"").unwrap();
    #[cfg(unix)]
    {
        FAIL_PARENT_SYNC.set(true);
        assert!(super::recover_interrupted_commit(parent, "set").is_err());
        assert!(marker.exists());
    }
    super::recover_interrupted_commit(parent, "set").unwrap();
    assert!(!marker.exists());
}

#[test]
fn unknown_marker_survives_recovery_and_blocks_commit() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let marker = super::commit_done_path(parent, "set");
    let dest = parent.join("set.part1.rar");
    fs::write(&marker, b"unrelated").unwrap();
    fs::write(&dest, b"old").unwrap();

    super::recover_interrupted_commit(parent, "set").unwrap();
    assert_eq!(fs::read(&marker).unwrap(), b"unrelated");
    let mut set = super::StagedSet::new(parent, "set").unwrap();
    set.track(staged_sibling(&dest, b"new"), &dest);
    assert!(set.commit().is_err());
    assert_eq!(fs::read(marker).unwrap(), b"unrelated");
    assert_eq!(fs::read(dest).unwrap(), b"old");
    assert_eq!(fs::read_dir(parent).unwrap().count(), 2);
}

#[test]
fn commit_never_parks_a_directory() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let dest = parent.join("set.part1.rar");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("keep"), b"keep").unwrap();
    for explicit_park in [false, true] {
        let mut set = super::StagedSet::new(parent, "set").unwrap();
        if explicit_park {
            set.park(&dest, parent.join("set.part1.rar.bad"));
        }
        set.track(staged_sibling(&dest, b"new"), &dest);
        assert!(set.commit().is_err());
        assert_eq!(fs::read(dest.join("keep")).unwrap(), b"keep");
        assert_eq!(fs::read_dir(parent).unwrap().count(), 1);
    }
}

#[test]
fn commit_preserves_occupied_backup_and_park_slots() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let dest = parent.join("set.part1.rar");
    fs::write(&dest, b"old").unwrap();
    for name in [".set.part1.rar.bak", "set.part1.rar.bad"] {
        let occupied = parent.join(name);
        fs::write(&occupied, b"keep").unwrap();
        let mut set = super::StagedSet::new(parent, "set").unwrap();
        if name.ends_with(".bad") {
            set.park(&dest, occupied.clone());
        }
        set.track(staged_sibling(&dest, b"new"), &dest);
        assert!(set.commit().is_err());
        assert_eq!(fs::read(&occupied).unwrap(), b"keep");
        assert_eq!(fs::read(&dest).unwrap(), b"old");
        assert_eq!(fs::read_dir(parent).unwrap().count(), 2);
        fs::remove_file(occupied).unwrap();
    }
}

#[test]
fn failed_marker_creation_undoes_every_completed_move() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let replaced = parent.join("set.part1.rar");
    let damaged = parent.join("set.part2.rar");
    let parked = parent.join("set.part2.rar.bad");
    let missing = parent.join("set.part3.rar");
    let marker = super::commit_done_path(parent, "set");
    fs::write(&replaced, b"old").unwrap();
    fs::write(&damaged, b"damaged").unwrap();

    let mut set = super::StagedSet::new(parent, "set").unwrap();
    set.park(&damaged, parked.clone());
    // Occupy the marker *after* stale-marker cleanup, as the last install.
    for path in [&replaced, &damaged, &missing, &marker] {
        set.track(staged_sibling(path, b"new"), path);
    }
    assert!(set.commit().is_err());
    assert_eq!(fs::read(&replaced).unwrap(), b"old");
    assert_eq!(fs::read(&damaged).unwrap(), b"damaged");
    assert!(!missing.exists());
    assert!(!parked.exists());
    assert_eq!(fs::read_dir(parent).unwrap().count(), 2);
}

#[test]
fn recovery_never_commits_on_a_marker_directory() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let marker = super::commit_done_path(parent, "set");
    let journal = super::journal_path(parent, "set");
    let dest = parent.join("set.part1.rar");
    fs::create_dir(&marker).unwrap();
    fs::write(&dest, b"new").unwrap();
    fs::write(parent.join("original"), b"old").unwrap();
    fs::write(
        &journal,
        "rar5commit v3\nbackup\toriginal\tset.part1.rar\ninstall\tstage\tset.part1.rar\n",
    )
    .unwrap();
    for _ in 0..2 {
        assert!(super::recover_interrupted_commit(parent, "set").is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"old");
        assert!(journal.exists());
    }
    fs::remove_dir(marker).unwrap();
    super::recover_interrupted_commit(parent, "set").unwrap();
    assert!(!journal.exists());
    assert_eq!(fs::read(dest).unwrap(), b"old");
}

#[cfg(unix)]
#[test]
fn recovery_does_not_follow_a_marker_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let target = parent.join("empty");
    fs::write(&target, b"").unwrap();
    let marker = super::commit_done_path(parent, "set");
    std::os::unix::fs::symlink(&target, &marker).unwrap();
    super::recover_interrupted_commit(parent, "set").unwrap();
    assert!(marker.is_symlink());
    fs::write(parent.join("new"), b"new").unwrap();
    assert!(commit_files(parent, "set", &[], &[parent.join("new")]).is_err());
    assert!(marker.is_symlink());
    fs::write(
        super::journal_path(parent, "set"),
        "rar5commit v3\ninstall\tstage\tnew\n",
    )
    .unwrap();
    assert!(super::recover_interrupted_commit(parent, "set").is_err());
    assert!(marker.is_symlink());
    assert!(target.exists());
    assert!(!parent.join("new").exists());
    fs::remove_file(marker).unwrap();
    super::recover_interrupted_commit(parent, "set").unwrap();
    assert!(!super::journal_path(parent, "set").exists());
}

#[test]
fn recovery_retries_blocked_backups_and_parks_without_losing_restored_files() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let journal = super::journal_path(parent, "set");
    let plan = "rar5commit v3\n\
                backup\t.one.bak\tone\n\
                backup\t.two.bak\ttwo\n\
                park\tthree.bad\tthree\n\
                install\ttmp0\tzero\n\
                install\tone\tone\n\
                install\ttmp2\ttwo\n\
                install\ttmp3\tthree\n";
    fs::write(&journal, plan).unwrap();
    // Installation stopped after a fresh volume and a replacement. The
    // two remaining stages must be discarded even if restoration stalls.
    fs::write(parent.join("zero"), b"fresh").unwrap();
    fs::write(parent.join("one"), b"new").unwrap();
    fs::write(parent.join("tmp2"), b"new-2").unwrap();
    fs::write(parent.join("tmp3"), b"new-3").unwrap();
    fs::write(parent.join(".one.bak"), b"first").unwrap();
    fs::write(parent.join(".two.bak"), b"second").unwrap();
    fs::write(parent.join("three.bad"), b"third").unwrap();
    fs::create_dir(parent.join("two")).unwrap();
    fs::create_dir(parent.join("three")).unwrap();

    for (blocked, source, bytes) in [
        ("two", ".two.bak", "second"),
        ("three", "three.bad", "third"),
    ] {
        for _ in 0..2 {
            assert!(super::recover_interrupted_commit(parent, "set").is_err());
            assert_eq!(fs::read(parent.join("one")).unwrap(), b"first");
            for discarded in ["zero", "tmp2", "tmp3"] {
                assert!(!parent.join(discarded).exists());
            }
            assert_eq!(fs::read(parent.join(source)).unwrap(), bytes.as_bytes());
            assert_eq!(fs::read_to_string(&journal).unwrap(), plan);
        }
        fs::remove_dir(parent.join(blocked)).unwrap();
    }
    for _ in 0..2 {
        super::recover_interrupted_commit(parent, "set").unwrap();
        assert_eq!(fs::read(parent.join("one")).unwrap(), b"first");
        assert_eq!(fs::read(parent.join("two")).unwrap(), b"second");
        assert_eq!(fs::read(parent.join("three")).unwrap(), b"third");
        assert_eq!(fs::read_dir(parent).unwrap().count(), 3);
    }
}

#[test]
fn committed_cleanup_keeps_the_marker_and_journal_until_it_can_finish() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let journal = super::journal_path(parent, "set");
    let marker = super::commit_done_path(parent, "set");
    let retired = parent.join(".retired.bak");
    fs::write(&retired, b"old").unwrap();
    let blocked = parent.join(".one.bak");
    let installed = parent.join("two");
    fs::create_dir(&blocked).unwrap();
    fs::write(&installed, b"new").unwrap();
    fs::write(
        &journal,
        "rar5commit v3\n\
         backup\t.retired.bak\tretired\n\
         backup\t.one.bak\tone\n\
         install\tstage\ttwo\n",
    )
    .unwrap();
    fs::write(&marker, b"").unwrap();

    for _ in 0..2 {
        assert!(super::recover_interrupted_commit(parent, "set").is_err());
        assert!(!retired.exists());
        assert_eq!(fs::read(&installed).unwrap(), b"new");
        assert!(journal.exists());
        assert!(marker.is_file());
    }
    assert!(commit_files(parent, "set", &[], std::slice::from_ref(&installed)).is_err());
    fs::remove_dir(blocked).unwrap();
    for _ in 0..2 {
        super::recover_interrupted_commit(parent, "set").unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"new");
        assert_eq!(fs::read_dir(parent).unwrap().count(), 1);
    }
}

/// A name another writer already owns must not turn into a hard failure:
/// `create_temp` re-rolls until it creates a file.
#[test]
fn create_temp_re_rolls_a_taken_name() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("archive.rar");
    // Occupy the first three names the generator would try.
    for attempt in 0..3 {
        std::fs::write(
            dir.path()
                .join(super::temp_name("archive.rar", attempt, "")),
            b"x",
        )
        .unwrap();
    }

    let (path, file) = super::create_temp(&dest).unwrap();
    drop(file);

    assert_eq!(
        path.file_name().unwrap().to_string_lossy(),
        super::temp_name("archive.rar", 3, "")
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"");
    assert_eq!(
        std::fs::read(dir.path().join(".archive.rar.tmp")).unwrap(),
        b"x"
    );
}

/// A *directory* holding the staging name is equally taken. POSIX reports
/// `EEXIST`; Windows reports `ACCESS_DENIED` for `create_new` on a directory,
/// which used to escape as a hard error instead of re-rolling. The directory is
/// not ours to reuse, so it must survive untouched.
#[test]
fn create_temp_re_rolls_a_directory_holding_the_name() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("archive.rar");
    let blocked = dir.path().join(super::temp_name("archive.rar", 0, ""));
    std::fs::create_dir(&blocked).unwrap();
    std::fs::write(blocked.join("kept"), b"x").unwrap();

    let (path, file) = super::create_temp(&dest).unwrap();
    drop(file);

    assert_ne!(path, blocked);
    assert_eq!(
        path.file_name().unwrap().to_string_lossy(),
        super::temp_name("archive.rar", 1, "")
    );
    assert!(blocked.is_dir(), "the occupying directory must survive");
    assert_eq!(std::fs::read(blocked.join("kept")).unwrap(), b"x");
}

/// Temp names must not end in a digit run: `recovery::volumes::rar4` parses the tail of
/// a `.rev` name as a volume counter, and a hex run of 11+ digits used to
/// overflow a 32-bit `usize`. See `docs/PITFALLS.md` ("临时文件名只保证唯一性").
#[test]
fn temp_names_do_not_end_in_a_digit_run() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("archive.rar");
    let (path, file) = super::create_temp(&dest).unwrap();
    drop(file);
    let name = path.file_name().unwrap().to_string_lossy().into_owned();

    // `.archive.rar.tmp`: hidden, the original name kept whole, and the
    // extension last so nothing numeric can be read off the tail.
    assert_eq!(name, ".archive.rar.tmp");
    assert!(name.ends_with(super::primitives::TEMP_EXT), "{name}");
    assert!(name[..name.len() - 4].ends_with(".rar"), "{name}");

    // A collision adds a counter *before* the extension, never after it.
    std::fs::write(dir.path().join(&name), b"taken").unwrap();
    let (second, file) = super::create_temp(&dest).unwrap();
    drop(file);
    let second = second.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(second, ".archive.rar.1.tmp");
    assert!(second.ends_with(super::primitives::TEMP_EXT), "{second}");
    std::fs::remove_file(dir.path().join(&second)).unwrap();
}

/// A name component is capped at 255 bytes, so a temporary sibling must not
/// repeat a long original name in full: a legal 240-byte member has to stay
/// extractable, and the widest volume suffix must still fit after the base.
#[test]
fn temp_names_fit_a_component_next_to_a_long_name() {
    let dir = tempfile::tempdir().unwrap();
    let long = "a".repeat(240) + ".txt";
    let dest = dir.path().join(&long);
    let (sibling, file) = super::create_temp(&dest).unwrap();
    drop(file);
    let sibling_name = sibling.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        sibling_name.len() <= super::primitives::COMPONENT_MAX,
        "temp sibling is {} bytes: {sibling_name}",
        sibling_name.len()
    );
    // The extension and the hidden leading dot always survive truncation.
    assert!(
        sibling_name.ends_with(super::primitives::TEMP_EXT),
        "{sibling_name}"
    );
    assert!(sibling_name.starts_with('.'), "{sibling_name}");
    // …and so does the collision counter, even on the last attempt.
    let last = super::temp_name(&long, 999, "");
    assert!(last.ends_with(".999.tmp"), "{last}");
    assert!(last.len() <= super::primitives::COMPONENT_MAX, "{last}");

    // A staged volume base must leave room for the widest part suffix.
    let base = "b".repeat(240);
    let staged = super::temp_name(&base, 0, super::VOLUME_TAIL);
    let longest = format!("{staged}{}", super::VOLUME_TAIL);
    assert!(
        longest.len() <= super::primitives::COMPONENT_MAX,
        "staged volume is {} bytes: {longest}",
        longest.len()
    );

    // A short name is passed through untouched.
    assert_eq!(super::temp_name("set", 0, ""), ".set.tmp");
    assert_eq!(super::temp_name("set", 12, ""), ".set.12.tmp");
    assert_eq!(
        super::primitives::shortened_to("short.txt", 64),
        "short.txt"
    );
}

/// Truncation must land on a character boundary: a CJK name is 3 bytes per
/// character, so a byte budget can split one.
#[test]
fn temp_name_truncation_is_char_boundary_safe() {
    let base = "中文名称".repeat(60); // 720 bytes
    let name = super::temp_name(&base, 999, super::VOLUME_TAIL);
    assert!(
        name.len() <= super::primitives::COMPONENT_MAX,
        "{}",
        name.len()
    );
    assert!(name.ends_with(".999.tmp"));
    // Every character is either part of the original name or the suffix,
    // which can only hold if the slice stayed on a boundary.
    assert!(
        name.chars()
            .all(|c| "中文名称".contains(c) || c.is_ascii() || c == '.'),
        "{name}"
    );
}

#[cfg(any(unix, windows))]
#[test]
#[ignore = "subprocess entry point for commit_lock_excludes_other_processes"]
fn commit_lock_contender() {
    if !Path::new(".rar-rs-test-contender").is_file() {
        return;
    }
    let parent = Path::new("");
    assert!(super::recover_interrupted_commit(parent, "set").is_err());
    assert!(commit_files(parent, "set", &[], &[parent.join("one")]).is_err());
    // Exclusion is per journal namespace, not per directory.
    super::with_commit_lock(Path::new("."), "other", || Ok(())).unwrap();
    fs::write("contended", b"ok").unwrap();
}

#[cfg(any(unix, windows))]
#[test]
fn commit_lock_excludes_other_processes() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let writing = super::journal::journal_writing_path(parent, "set");
    let one = parent.join("one");
    fs::write(&one, b"old").unwrap();
    super::with_commit_lock(parent, "set", || {
        fs::write(&writing, b"partial")?;
        let sentinel = parent.join(".rar-rs-test-contender");
        fs::write(&sentinel, b"child")?;
        let output = std::process::Command::new(super::crash_tests::test_exe()?)
            .args([
                "--exact",
                "--ignored",
                "fs::atomic::tests::commit_lock_contender",
            ])
            .current_dir(parent)
            .output()?;
        fs::remove_file(sentinel)?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(fs::read(parent.join("contended"))?, b"ok");
        assert_eq!(fs::read(&writing)?, b"partial");
        assert_eq!(fs::read(&one)?, b"old");
        Ok(())
    })
    .unwrap();
    super::recover_interrupted_commit(parent, "set").unwrap();
    assert!(!writing.exists());
    commit_files(parent, "set", &[], &[one]).unwrap();
    assert_eq!(fs::read_dir(parent).unwrap().count(), 1);
}

#[test]
fn commit_lock_covers_recovery_of_a_published_journal_and_staged_sets() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let one = parent.join("one");
    let journal = super::journal_path(parent, "set");
    let mut set = super::StagedSet::new(parent, "set").unwrap();
    set.track(staged_sibling(&one, b"other"), &one);
    super::with_commit_lock(parent, "set", || {
        assert!(set.commit().is_err());
        let plan = b"rar5commit v3\ninstall\tstage\tone\n";
        fs::write(&journal, plan)?;
        fs::write(&one, b"new")?;
        assert!(super::recover_interrupted_commit(parent, "set").is_err());
        assert_eq!(fs::read(&one)?, b"new");
        assert_eq!(fs::read(&journal)?, plan);
        Ok(())
    })
    .unwrap();
    // The owner is gone but its journal still governs this destination.
    assert!(super::with_commit_lock::<()>(parent, "set", || panic!("stale install")).is_err());
    super::recover_interrupted_commit(parent, "set").unwrap();
    assert_eq!(fs::read_dir(parent).unwrap().count(), 0);
}

#[test]
fn commit_lock_never_replaces_an_unrelated_entry() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let path = super::lock::lock_path(parent, "set");
    for bytes in [
        b"".as_slice(),
        b"unrelated",
        b"rar-rs commit lock v1",
        b"rar-rs commit lock v2\n",
        b"rar-rs commit lock v1\nextra",
        #[cfg(not(unix))]
        b"rar-rs commit lock v1\n",
    ] {
        fs::write(&path, bytes).unwrap();
        assert!(super::with_commit_lock(parent, "set", || Ok(())).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(fs::read_dir(parent).unwrap().count(), 1);
    }
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(super::acquire_archive_lock(parent, "set").is_err());
    assert!(path.is_dir());
    #[cfg(unix)]
    {
        fs::remove_dir(&path).unwrap();
        let target = parent.join("target");
        fs::write(&target, b"rar-rs commit lock v1\n").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(super::acquire_archive_lock(parent, "set").is_err());
        assert_eq!(fs::read_link(&path).unwrap(), target);
        assert_eq!(fs::read(&target).unwrap(), b"rar-rs commit lock v1\n");
    }
}

#[test]
fn long_commit_names_are_distinct_under_the_legacy_lock() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let common = "a".repeat(241);
    let first = format!("{common}1");
    let second = format!("{common}2");
    for path in [
        super::journal_path,
        super::commit_done_path,
        super::journal::journal_writing_path,
    ] {
        assert_ne!(path(parent, &first), path(parent, &second));
        let name = path(parent, &first);
        let leaf = name.file_name().unwrap().to_str().unwrap();
        assert!(super::is_staging_name(leaf));
        assert!(leaf.len() <= super::primitives::COMPONENT_MAX);
        let digest = leaf.strip_prefix('.').unwrap().split('.').next().unwrap();
        assert_ne!(name, path(parent, digest));
    }
    let guard = super::acquire_archive_lock(parent, &first).unwrap();
    assert_eq!(
        super::lock::lock_path(parent, &first),
        parent.join(format!(".{common}.commit.lock"))
    );
    assert!(super::acquire_archive_lock(parent, &second).is_err());
    drop(guard);
    super::acquire_archive_lock(parent, &second)
        .map(drop)
        .unwrap();
}

#[test]
fn long_commit_recovery_keeps_the_neighbors_decision() {
    for common in ["a".repeat(242), "b".repeat(245), "字".repeat(81)] {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        let first = format!("{common}1");
        let second = format!("{common}2");
        let installed = parent.join(format!("{first}.rar"));
        let marker = super::commit_done_path(parent, &first);
        let journal = super::journal_path(parent, &first);
        fs::write(&installed, b"committed").unwrap();
        fs::write(
            &journal,
            format!("rar5commit v3\ninstall\tstage\t{first}.rar\n"),
        )
        .unwrap();
        fs::write(&marker, b"").unwrap();
        super::recover_interrupted_commit(parent, &second).unwrap();
        assert!(marker.is_file() && journal.is_file());
        let other = parent.join(format!("{second}.rar"));
        fs::write(&other, b"old").unwrap();
        let mut set = super::StagedSet::new(parent, &second).unwrap();
        set.track(staged_sibling(&other, b"new"), &other);
        set.commit().unwrap();
        assert!(marker.is_file() && journal.is_file());
        super::recover_interrupted_commit(parent, &first).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"committed");
        assert_eq!(fs::read(&other).unwrap(), b"new");
        assert_eq!(fs::read_dir(parent).unwrap().count(), 2);
    }
}

#[test]
fn legacy_long_commit_recovery_never_guesses_the_marker_owner() {
    // The old marker can also alias a shorter base ending immediately
    // before a UTF-8 character that didn't fit in the 242-byte budget.
    for (common, suffix) in [("a".repeat(242), "1"), ("b".repeat(239), "🦀")] {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        let first = format!("{common}{suffix}");
        let installed = parent.join(format!("{first}.rar"));
        let marker = parent.join(format!(".{common}.commit.done"));
        let journal = parent.join(format!(".{first}.commit.j"));
        let plan = format!("rar5commit v3\ninstall\tstage\t{first}.rar\n");
        fs::write(&installed, b"committed").unwrap();
        fs::write(&journal, &plan).unwrap();
        fs::write(&marker, b"").unwrap();
        for neighbor in [format!("{common}2"), common] {
            super::recover_interrupted_commit(parent, &neighbor).unwrap();
            assert!(marker.is_file());
        }
        assert!(super::recover_interrupted_commit(parent, &first).is_err());
        assert!(super::acquire_archive_lock(parent, &first).is_err());
        assert!(commit_files(parent, &first, &[], std::slice::from_ref(&installed)).is_err());
        assert!(marker.is_file());
        fs::remove_file(&marker).unwrap();
        assert!(super::recover_interrupted_commit(parent, &first).is_err());
        assert_eq!(fs::read_to_string(&journal).unwrap(), plan);
        assert_eq!(fs::read(&installed).unwrap(), b"committed");
    }
}

#[test]
fn legacy_long_marker_cannot_commit_a_new_unfinished_install() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let common = "a".repeat(245);
    let base = format!("{common}1");
    let installed = parent.join(format!("{base}.rar"));
    let marker = parent.join(format!(".{}.commit.done", &common[..242]));
    let writing = parent.join(format!(".{}.commit.j.tmp", &common[..241]));
    fs::write(&marker, b"").unwrap();
    fs::write(&writing, b"legacy").unwrap();
    super::write_commit_journal(
        parent,
        &base,
        &[],
        &[(parent.join("stage"), installed.clone())],
        &[],
    )
    .unwrap();
    fs::write(&installed, b"partial").unwrap();
    super::recover_interrupted_commit(parent, &base).unwrap();
    assert!(!installed.exists());
    assert!(marker.is_file());
    assert_eq!(fs::read(&writing).unwrap(), b"legacy");

    // Beyond the journal budget, even the old plan is shared by both bases.
    let legacy = parent.join(format!(".{common}.commit.j"));
    fs::write(&legacy, b"rar5commit v3\n").unwrap();
    for neighbor in [base, format!("{common}2")] {
        assert!(super::recover_interrupted_commit(parent, &neighbor).is_err());
    }
    assert!(marker.is_file() && legacy.is_file());
}
