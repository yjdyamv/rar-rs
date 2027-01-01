use rar_rs::{CompressionLevel, EntryWriteOptions};

use crate::support::{
    RAR_CLI, UNRAR_CLI, make_temp_dir, pseudo_random_bytes, run_rar, set_mtime, set_mtime_ago,
    skip_on_coarse_mtimes, write_rep_text,
};

/// Member names in stored (archive) order.
fn names_in_order(archive: &std::path::Path) -> Vec<String> {
    rar_rs::ArchiveReader::open(archive)
        .unwrap()
        .entries()
        .map(|entry| entry.name().to_string())
        .collect()
}
// ── update/freshen and miscellaneous switches ─────────────────────────────

#[test]
fn cli_version_control_keeps_previous_versions() {
    let dir = make_temp_dir();
    let file = dir.path().join("ver.txt");
    let archive = dir.path().join("ver.rar");
    let base = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);

    // Pin the source mtimes instead of sleeping between updates: `u`
    // compares them with the archive's stored stamps, so crossing a
    // second boundary is all that matters.
    std::fs::write(&file, b"v1").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(base)
        .unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("ver.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let update = |content: &[u8], seconds: u64, flag: &str| {
        std::fs::write(&file, content).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(base + std::time::Duration::from_secs(seconds))
            .unwrap();
        let status = std::process::Command::new(RAR_CLI)
            .args(["u", flag, "-idq"])
            .arg(&archive)
            .arg("ver.txt")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "u {flag} must succeed");
    };

    /// The id of `ver.txt` at `version` (`None` = the current member).
    fn version_id(rar: &rar_rs::ArchiveReader, version: Option<u64>) -> rar_rs::EntryId {
        rar.entries()
            .find(|entry| entry.name() == "ver.txt" && entry.file_version() == version)
            .unwrap_or_else(|| panic!("ver.txt version {version:?} must be present"))
            .id()
    }

    // First update with -ver: the old version is recorded in the header (the
    // RAR5 VERSION extra record), not in the member name.
    update(b"v2", 10, "-ver");
    {
        let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let id = version_id(&rar, None);
        assert_eq!(rar.read_entry(id).unwrap(), b"v2");
        let id = version_id(&rar, Some(1));
        assert_eq!(rar.read_entry(id).unwrap(), b"v1");
    }

    // Second update renumbers the chain oldest-first, exactly like WinRAR
    // (`;1` holds the oldest data, not the most recently retired copy).
    update(b"v3", 20, "-ver");
    {
        let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let id = version_id(&rar, None);
        assert_eq!(rar.read_entry(id).unwrap(), b"v3");
        let id = version_id(&rar, Some(1));
        assert_eq!(rar.read_entry(id).unwrap(), b"v1");
        let id = version_id(&rar, Some(2));
        assert_eq!(rar.read_entry(id).unwrap(), b"v2");
    }

    // -ver1 caps the history at one previous version.
    update(b"v4", 30, "-ver1");
    {
        let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let id = version_id(&rar, None);
        assert_eq!(rar.read_entry(id).unwrap(), b"v4");
        let id = version_id(&rar, Some(1));
        assert_eq!(rar.read_entry(id).unwrap(), b"v3");
        assert!(!rar.entries().any(|e| e.file_version() == Some(2)));
    }
}

#[test]
fn cli_lock_command_freezes_the_archive_against_edits() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("keep.txt"), b"k").unwrap();
    let archive = dir.path().join("locked.rar");

    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("keep.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let status = std::process::Command::new(RAR_CLI)
        .args(["k"])
        .arg(&archive)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "rar k must succeed on a normal archive");

    // The locked archive refuses further edits but stays readable.
    let status = std::process::Command::new(RAR_CLI)
        .args(["d", "-idq"])
        .arg(&archive)
        .arg("keep.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(!status.success(), "rar d must refuse a locked archive");
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let keep_id = rar.unique_entry("keep.txt").unwrap();
    assert_eq!(rar.read_entry(keep_id).unwrap(), b"k");
    drop(rar);
    match rar_rs::ArchiveWriter::append(&archive) {
        Err(rar_rs::RarError::ArchiveLocked) => {}
        Err(e) => panic!("expected ArchiveLocked after rar k, got {e:?}"),
        Ok(_) => panic!("expected ArchiveLocked after rar k"),
    }
}

#[test]
fn cli_update_encrypted_replacement_uses_the_requested_output_password() {
    for password in [None, Some("-pnew")] {
        let dir = make_temp_dir();
        let cwd = dir.path();
        let source = cwd.join("file");
        std::fs::write(&source, b"old").unwrap();
        set_mtime_ago(&source, 240);
        let created = run_rar(&["a", "-pold", "set.rar", "file"], cwd);
        assert!(created.status.success(), "{created:?}");
        std::fs::write(&source, b"updated").unwrap();
        let mut args = vec!["u"];
        args.extend(password);
        args.extend(["set.rar", "file"]);
        let updated = run_rar(&args, cwd);
        assert!(updated.status.success(), "{updated:?}");
        let mut reader =
            rar_rs::ArchiveReader::open_with_password(cwd.join("set.rar"), "new").unwrap();
        let id = reader.unique_entry("file").unwrap();
        assert_eq!(reader.entry(id).unwrap().is_encrypted(), password.is_some());
        assert_eq!(reader.read_entry(id).unwrap(), b"updated");
    }
}

#[test]
fn cli_update_df_implicit_wildcard_excludes_resolved_archive() {
    let dir = make_temp_dir();
    let cwd = dir.path();
    std::fs::write(cwd.join("seed.txt"), b"seed").unwrap();
    let created = run_rar(&["a", "set.rar", "seed.txt"], cwd);
    assert!(created.status.success(), "{created:?}");
    std::fs::write(cwd.join("added.txt"), b"added").unwrap();

    let updated = run_rar(&["u", "-df", "set"], cwd);
    assert!(updated.status.success(), "{updated:?}");
    assert!(!cwd.join("added.txt").exists());
    assert!(cwd.join("seed.txt").exists());
    let archive = cwd.join("set.rar");
    assert_eq!(names_in_order(&archive), ["seed.txt", "added.txt"]);
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let id = rar.unique_entry("added.txt").unwrap();
    assert_eq!(rar.read_entry(id).unwrap(), b"added");
}

#[test]
fn cli_update_and_freshen_df_match_transformed_names() {
    for (switch, stored) in [
        ("-ep", "File.txt"),
        ("-ep1", "File.txt"),
        ("-ep4dir", "File.txt"),
        ("-apfoo", "foo/dir/File.txt"),
        ("-cl", "dir/file.txt"),
        ("-cu", "DIR/FILE.TXT"),
    ] {
        let dir = make_temp_dir();
        let cwd = dir.path();
        let original = "dir/File.txt";
        let source = cwd.join(original);
        let archive = cwd.join("set.rar");
        std::fs::create_dir(cwd.join("dir")).unwrap();
        std::fs::write(&source, b"old").unwrap();
        set_mtime_ago(&source, 240);
        let created = run_rar(&["a", "set.rar", original], cwd);
        assert!(created.status.success(), "{created:?}");
        let before = std::fs::read(&archive).unwrap();
        std::fs::write(&source, b"added").unwrap();
        set_mtime_ago(&source, 120);

        // The raw path exists in the archive, but the transformed name does not.
        let freshen = run_rar(&["f", "-df", switch, "set.rar", original], cwd);
        assert_eq!(freshen.status.code(), Some(10), "{switch}: {freshen:?}");
        assert_eq!(std::fs::read(&source).unwrap(), b"added");
        assert_eq!(std::fs::read(&archive).unwrap(), before);

        let update = run_rar(&["u", "-df", switch, "set.rar", original], cwd);
        assert!(update.status.success(), "{switch}: {update:?}");
        assert!(!source.exists());
        assert_eq!(names_in_order(&archive), [original, stored]);
        {
            let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
            let id = rar.unique_entry(stored).unwrap();
            assert_eq!(rar.read_entry(id).unwrap(), b"added");
        }

        // Once present, only the transformed member may be refreshed.
        std::fs::write(&source, b"fresh").unwrap();
        let freshen = run_rar(&["f", "-df", switch, "set.rar", original], cwd);
        assert!(freshen.status.success(), "{switch}: {freshen:?}");
        assert!(!source.exists());
        let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let id = rar.unique_entry(original).unwrap();
        assert_eq!(rar.read_entry(id).unwrap(), b"old");
        let id = rar.unique_entry(stored).unwrap();
        assert_eq!(rar.read_entry(id).unwrap(), b"fresh");
    }
}

#[test]
fn cli_update_delegation_preserves_transformed_names() {
    let dir = make_temp_dir();
    let cwd = dir.path();
    std::fs::create_dir(cwd.join("dir")).unwrap();
    let source = cwd.join("dir/File.txt");
    let archive = cwd.join("set.rar");
    for (command, age, content) in [
        (vec!["u"], 240, "created"),
        (vec!["a", "-f"], 120, "freshened"),
        (vec!["a", "-u"], 60, "updated"),
    ] {
        std::fs::write(&source, content).unwrap();
        set_mtime_ago(&source, age);
        let mut args = command;
        args.extend(["-apFoo/BAR/", "-ep", "-cl", "set.rar", "dir/File.txt"]);
        let out = run_rar(&args, cwd);
        assert!(out.status.success(), "{args:?}: {out:?}");
        assert_eq!(names_in_order(&archive), ["foo/bar/file.txt"]);
        let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let id = rar.unique_entry("foo/bar/file.txt").unwrap();
        assert_eq!(rar.read_entry(id).unwrap(), content.as_bytes());
    }
}

#[test]
fn cli_freshen_full_path_wildcards_match_explicit_names() {
    for switch in ["-ep2", "-ep3"] {
        let dir = make_temp_dir();
        let cwd = dir.path();
        std::fs::create_dir(cwd.join("dir")).unwrap();
        let files = ["root.txt", "dir/file.txt"];
        for name in files {
            std::fs::write(cwd.join(name), b"old").unwrap();
            set_mtime_ago(&cwd.join(name), 120);
        }
        let created = run_rar(&["a", switch, "set.rar", files[0], files[1]], cwd);
        assert!(created.status.success(), "{created:?}");
        let archive = cwd.join("set.rar");
        let stored = names_in_order(&archive);
        assert_eq!(stored.len(), 2);
        for name in files {
            assert!(stored.iter().any(|n| n.ends_with(&format!("/{name}"))));
            std::fs::write(cwd.join(name), b"new").unwrap();
        }
        let out = run_rar(&["f", "-df", switch, "set.rar", "*.txt", "dir/*"], cwd);
        assert!(out.status.success(), "{switch}: {out:?}");
        assert!(files.iter().all(|name| !cwd.join(name).exists()));
        let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        for name in stored {
            let id = rar.unique_entry(&name).unwrap();
            assert_eq!(rar.read_entry(id).unwrap(), b"new");
        }
    }
}

#[test]
fn cli_ep1_preserves_explicit_directory_tree() {
    let dir = make_temp_dir();
    let cwd = dir.path();
    std::fs::create_dir_all(cwd.join("dir/nested")).unwrap();
    std::fs::write(cwd.join("dir/a"), b"a").unwrap();
    std::fs::write(cwd.join("dir/nested/b"), b"b").unwrap();
    for (spec, expected) in [
        ("dir", vec!["dir", "dir/a", "dir/nested", "dir/nested/b"]),
        ("dir/nested", vec!["nested", "nested/b"]),
        ("dir/nested/*", vec!["b"]),
    ] {
        let created = run_rar(&["a", "-ep1", "set.rar", spec], cwd);
        assert!(created.status.success(), "{spec}: {created:?}");
        let archive = cwd.join("set.rar");
        let mut names = names_in_order(&archive);
        names.sort();
        assert_eq!(names, expected, "{spec}");
        std::fs::remove_file(archive).unwrap();
    }
}

#[test]
fn cli_update_and_freshen_df_respect_source_lists_and_masks() {
    for (command, include, exclude) in [
        ("u", "-n*.txt", "-xskip.txt"),
        ("u", "-n@include.lst", "-x@exclude.lst"),
        ("f", "-n*.txt", "-xskip.txt"),
        ("f", "-n@include.lst", "-x@exclude.lst"),
    ] {
        let dir = make_temp_dir();
        let cwd = dir.path();
        let existing = ["keep.txt", "skip.txt", "other.bin", "unlisted.txt"];
        for name in existing {
            std::fs::write(cwd.join(name), b"old").unwrap();
            set_mtime_ago(&cwd.join(name), 120);
        }
        let created = run_rar(&["a", "set.rar"], cwd);
        assert!(created.status.success(), "{created:?}");
        for name in existing {
            std::fs::write(cwd.join(name), b"new").unwrap();
        }
        std::fs::write(cwd.join("added.txt"), b"added").unwrap();
        std::fs::write(
            cwd.join("sources.lst"),
            "keep.txt\nskip.txt\nother.bin\nadded.txt\n",
        )
        .unwrap();
        std::fs::write(cwd.join("include.lst"), "*.txt\n").unwrap();
        std::fs::write(cwd.join("exclude.lst"), "skip.txt\n").unwrap();
        let updated = run_rar(
            &[command, "-df", include, exclude, "set.rar", "@sources.lst"],
            cwd,
        );
        assert!(updated.status.success(), "{command}: {updated:?}");
        let mut rar = rar_rs::ArchiveReader::open(cwd.join("set.rar")).unwrap();
        let id = rar.unique_entry("keep.txt").unwrap();
        assert_eq!(rar.read_entry(id).unwrap(), b"new");
        assert!(!cwd.join("keep.txt").exists());
        for name in ["skip.txt", "other.bin", "unlisted.txt"] {
            let id = rar.unique_entry(name).unwrap();
            assert_eq!(rar.read_entry(id).unwrap(), b"old", "{command}: {name}");
            assert!(cwd.join(name).exists(), "{command}: {name}");
        }
        assert_eq!(
            rar.entries_named("added.txt").count(),
            usize::from(command == "u")
        );
        assert_eq!(cwd.join("added.txt").exists(), command == "f");
    }
}

#[test]
fn cli_update_pure_addition_adds_the_missing_member() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("seed.txt"), b"seed").unwrap();
    std::fs::write(dir.path().join("added.txt"), b"added").unwrap();
    let archive = dir.path().join("update-add.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("seed.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let status = std::process::Command::new(RAR_CLI)
        .args(["u", "-idq"])
        .arg(&archive)
        .arg("added.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let seed_id = rar.unique_entry("seed.txt").unwrap();
    assert_eq!(rar.read_entry(seed_id).unwrap(), b"seed");
    let added_id = rar.unique_entry("added.txt").unwrap();
    assert_eq!(rar.read_entry(added_id).unwrap(), b"added");
}

#[test]
fn cli_update_replaces_newer_members_and_adds_missing_members() {
    let dir = make_temp_dir();
    let existing = dir.path().join("existing.txt");
    std::fs::write(&existing, b"old").unwrap();
    set_mtime_ago(&existing, 120);
    let archive = dir.path().join("update-replace.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("existing.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    std::fs::write(&existing, b"new").unwrap();
    std::fs::write(dir.path().join("added.txt"), b"added").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["u", "-idq"])
        .arg(&archive)
        .args(["existing.txt", "added.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let existing_id = rar.unique_entry("existing.txt").unwrap();
    assert_eq!(rar.read_entry(existing_id).unwrap(), b"new");
    let added_id = rar.unique_entry("added.txt").unwrap();
    assert_eq!(rar.read_entry(added_id).unwrap(), b"added");
}

#[test]
fn cli_freshen_replaces_existing_members_without_adding_missing_members() {
    let dir = make_temp_dir();
    let existing = dir.path().join("existing.txt");
    std::fs::write(&existing, b"old").unwrap();
    set_mtime_ago(&existing, 120);
    let archive = dir.path().join("freshen.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("existing.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    std::fs::write(&existing, b"new").unwrap();
    std::fs::write(dir.path().join("missing.txt"), b"missing").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["f", "-idq"])
        .arg(&archive)
        .args(["existing.txt", "missing.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let existing_id = rar.unique_entry("existing.txt").unwrap();
    assert_eq!(rar.read_entry(existing_id).unwrap(), b"new");
    assert!(!rar.entries().any(|e| e.name() == "missing.txt"));
}

#[test]
fn cli_update_and_freshen_expand_directory_arguments() {
    let dir = make_temp_dir();

    let update_tree = dir.path().join("update-tree");
    std::fs::create_dir_all(&update_tree).unwrap();
    std::fs::write(update_tree.join("changed.txt"), b"old").unwrap();
    std::fs::write(update_tree.join("unchanged.txt"), b"same").unwrap();
    set_mtime_ago(&update_tree.join("changed.txt"), 120);
    set_mtime_ago(&update_tree.join("unchanged.txt"), 120);
    let update_archive = dir.path().join("directory-update.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&update_archive)
        .arg("update-tree")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    std::fs::write(update_tree.join("changed.txt"), b"new").unwrap();
    std::fs::write(update_tree.join("added.txt"), b"added").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["u", "-idq"])
        .arg(&update_archive)
        .arg("update-tree")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let mut rar = rar_rs::ArchiveReader::open(&update_archive).unwrap();
    let changed_id = rar.unique_entry("update-tree/changed.txt").unwrap();
    assert_eq!(rar.read_entry(changed_id).unwrap(), b"new");
    let unchanged_id = rar.unique_entry("update-tree/unchanged.txt").unwrap();
    assert_eq!(rar.read_entry(unchanged_id).unwrap(), b"same");
    let added_id = rar.unique_entry("update-tree/added.txt").unwrap();
    assert_eq!(rar.read_entry(added_id).unwrap(), b"added");

    let freshen_tree = dir.path().join("freshen-tree");
    std::fs::create_dir_all(&freshen_tree).unwrap();
    std::fs::write(freshen_tree.join("changed.txt"), b"old").unwrap();
    std::fs::write(freshen_tree.join("unchanged.txt"), b"same").unwrap();
    set_mtime_ago(&freshen_tree.join("changed.txt"), 120);
    set_mtime_ago(&freshen_tree.join("unchanged.txt"), 120);
    let freshen_archive = dir.path().join("directory-freshen.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&freshen_archive)
        .arg("freshen-tree")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    std::fs::write(freshen_tree.join("changed.txt"), b"new").unwrap();
    std::fs::write(freshen_tree.join("missing.txt"), b"missing").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["f", "-idq"])
        .arg(&freshen_archive)
        .arg("freshen-tree")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let mut rar = rar_rs::ArchiveReader::open(&freshen_archive).unwrap();
    let changed_id = rar.unique_entry("freshen-tree/changed.txt").unwrap();
    assert_eq!(rar.read_entry(changed_id).unwrap(), b"new");
    let unchanged_id = rar.unique_entry("freshen-tree/unchanged.txt").unwrap();
    assert_eq!(rar.read_entry(unchanged_id).unwrap(), b"same");
    assert!(
        !rar.entries()
            .any(|e| e.name() == "freshen-tree/missing.txt")
    );
}

#[test]
fn cli_failed_update_preserves_the_original_archive() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("existing.txt"), b"original").unwrap();
    let archive = dir.path().join("transaction.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("existing.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let original = std::fs::read(&archive).unwrap();

    let out = std::process::Command::new(RAR_CLI)
        .args(["u", "-idq"])
        .arg(&archive)
        .arg("missing.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(std::fs::read(&archive).unwrap(), original);

    let out = std::process::Command::new(RAR_CLI)
        .args(["u", "-md3m", "-idq"])
        .arg(&archive)
        .arg("existing.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(std::fs::read(&archive).unwrap(), original);
    assert_eq!(
        std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| rar_rs::internal::testing::is_staging_name(
                &entry.file_name().to_string_lossy()
            ))
            .count(),
        0
    );
}

/// `rar a` replacing a member of an existing archive keeps every other
/// member: delete and append run in one staged transaction.
#[test]
fn cli_a_replace_preserves_other_members() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"old version").unwrap();
    std::fs::write(dir.path().join("keep.txt"), b"keep").unwrap();
    let archive = dir.path().join("replace.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .args(["a.txt", "keep.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    std::fs::write(dir.path().join("a.txt"), b"new version").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let a_id = rar.unique_entry("a.txt").unwrap();
    assert_eq!(rar.read_entry(a_id).unwrap(), b"new version");
    let keep_id = rar.unique_entry("keep.txt").unwrap();
    assert_eq!(rar.read_entry(keep_id).unwrap(), b"keep");
}

/// A failed `rar a` replacement never loses the old member: the delete only
/// lands together with the append. A RAR4 archive with a RAR7-only byte
/// dictionary (`-md8g`) passes option validation but makes the append fail
/// after the delete step, so the original archive must stay byte-identical.
#[test]
fn cli_failed_a_replace_preserves_the_original_archive() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"original").unwrap();
    std::fs::write(dir.path().join("keep.txt"), b"keep").unwrap();
    let archive = dir.path().join("replace-failure.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma4", "-idq"])
        .arg(&archive)
        .args(["a.txt", "keep.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let original = std::fs::read(&archive).unwrap();

    std::fs::write(dir.path().join("a.txt"), b"replacement").unwrap();
    let out = std::process::Command::new(RAR_CLI)
        .args(["a", "-md8g", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(!out.status.success(), "the append must fail");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("RAR4"),
        "unexpected error: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(std::fs::read(&archive).unwrap(), original);

    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let a_id = rar.unique_entry("a.txt").unwrap();
    assert_eq!(rar.read_entry(a_id).unwrap(), b"original");
    let keep_id = rar.unique_entry("keep.txt").unwrap();
    assert_eq!(rar.read_entry(keep_id).unwrap(), b"keep");

    // The transaction rolls back without leaving its staged copy behind.
    assert_eq!(
        std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| rar_rs::internal::testing::is_staging_name(
                &entry.file_name().to_string_lossy()
            ))
            .count(),
        0
    );
}

/// `rar a` on an existing multi-volume set repacks the whole set: the new
/// member lands in a fresh set with the same volume ceiling and every old
/// member stays readable.
#[test]
fn cli_a_repacks_multi_volume_archives() {
    let dir = make_temp_dir();
    let payload = pseudo_random_bytes(16 * 1024, 77);
    std::fs::write(dir.path().join("payload.bin"), &payload).unwrap();
    std::fs::write(dir.path().join("added.txt"), b"added").unwrap();
    let base = dir.path().join("multi-a");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma4", "-v1k", "-idq"])
        .arg(&base)
        .arg("payload.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let volumes = rar_rs::discover_volumes(&base);
    assert!(volumes.len() > 1, "expected a multi-volume archive");

    let out = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&volumes[0])
        .arg("added.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "append to a multi-volume set failed:
{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let after = rar_rs::discover_volumes(&base);
    assert!(after.len() > 1, "the repacked set lost its volumes");
    let mut reader = rar_rs::ArchiveReader::open(&after[0]).unwrap();
    let names: Vec<String> = reader.entries().map(|e| e.name().to_string()).collect();
    assert!(names.contains(&"payload.bin".to_string()), "{names:?}");
    assert!(names.contains(&"added.txt".to_string()), "{names:?}");
    let payload_id = reader.unique_entry("payload.bin").unwrap();
    assert_eq!(reader.read_entry(payload_id).unwrap(), payload);
    let added_id = reader.unique_entry("added.txt").unwrap();
    assert_eq!(reader.read_entry(added_id).unwrap(), b"added");
}

/// `rar u` on a RAR5 multi-volume set also takes the whole-set repack path
/// and accepts the base name as the archive argument.
#[test]
fn cli_update_repacks_rar5_multi_volume_archives() {
    let dir = make_temp_dir();
    let payload = pseudo_random_bytes(16 * 1024, 404);
    std::fs::write(dir.path().join("payload.bin"), &payload).unwrap();
    std::fs::write(dir.path().join("added.txt"), b"added to rar5").unwrap();
    let base = dir.path().join("r5-multi-update");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-v1k", "-idq"])
        .arg(&base)
        .arg("payload.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(rar_rs::discover_volumes(&base).len() > 1);

    let out = std::process::Command::new(RAR_CLI)
        .args(["u", "-idq"])
        .arg(&base)
        .arg("added.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "update of a RAR5 multi-volume set failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let after = rar_rs::discover_volumes(&base);
    assert!(after.len() > 1);
    let mut reader = rar_rs::ArchiveReader::open(&after[0]).unwrap();
    let names: Vec<String> = reader.entries().map(|e| e.name().to_string()).collect();
    assert!(names.contains(&"payload.bin".to_string()), "{names:?}");
    assert!(names.contains(&"added.txt".to_string()), "{names:?}");
    let payload_id = reader.unique_entry("payload.bin").unwrap();
    assert_eq!(reader.read_entry(payload_id).unwrap(), payload);
}

/// `rar u` on a multi-volume set takes the same whole-set repack path.
#[test]
fn cli_update_repacks_multi_volume_archives() {
    let dir = make_temp_dir();
    let payload = pseudo_random_bytes(16 * 1024, 91);
    std::fs::write(dir.path().join("payload.bin"), &payload).unwrap();
    std::fs::write(dir.path().join("added.txt"), b"added").unwrap();
    let base = dir.path().join("multi");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma4", "-v1k", "-idq"])
        .arg(&base)
        .arg("payload.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let volumes = rar_rs::discover_volumes(&base);
    assert!(volumes.len() > 1, "expected a multi-volume archive");

    let out = std::process::Command::new(RAR_CLI)
        .args(["u", "-idq"])
        .arg(&volumes[0])
        .arg("added.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "update of a multi-volume set failed:
{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let after = rar_rs::discover_volumes(&base);
    let mut reader = rar_rs::ArchiveReader::open(&after[0]).unwrap();
    let names: Vec<String> = reader.entries().map(|e| e.name().to_string()).collect();
    assert!(names.contains(&"payload.bin".to_string()), "{names:?}");
    assert!(names.contains(&"added.txt".to_string()), "{names:?}");
    let payload_id = reader.unique_entry("payload.bin").unwrap();
    assert_eq!(reader.read_entry(payload_id).unwrap(), payload);
}

/// RAR5 volume-set append repacks the whole set, exactly like RAR4, and a
/// set addressed by its base name is recognized as existing.
#[test]
fn cli_a_repacks_rar5_multi_volume_append() {
    let dir = make_temp_dir();
    let payload = pseudo_random_bytes(16 * 1024, 303);
    std::fs::write(dir.path().join("payload.bin"), &payload).unwrap();
    let base = dir.path().join("rar5-multi");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-v1k", "-idq"])
        .arg(&base)
        .arg("payload.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let volumes = rar_rs::discover_volumes(&base);
    assert!(volumes.len() > 1, "expected a RAR5 volume set");

    std::fs::write(dir.path().join("added.txt"), b"appended to a volume set").unwrap();
    let out = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&base)
        .arg("added.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "RAR5 multi-volume append failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let after = rar_rs::discover_volumes(&base);
    assert!(after.len() > 1, "the repacked set lost its volumes");
    let mut reader = rar_rs::ArchiveReader::open(&after[0]).unwrap();
    let names: Vec<String> = reader.entries().map(|e| e.name().to_string()).collect();
    assert!(names.contains(&"payload.bin".to_string()), "{names:?}");
    assert!(names.contains(&"added.txt".to_string()), "{names:?}");
    let entry = reader.unique_entry("payload.bin").unwrap();
    assert_eq!(reader.read_entry(entry).unwrap(), payload);
}

/// `rar a` replacing an existing member of a multi-volume set deletes the old
/// version and appends the new one inside the same staged set, so the
/// replacement is all-or-nothing and leaves no duplicate name.
#[test]
fn cli_a_replaces_member_in_multi_volume_archive() {
    let dir = make_temp_dir();
    let original = pseudo_random_bytes(16 * 1024, 101);
    let replacement = pseudo_random_bytes(24 * 1024, 202);
    std::fs::write(dir.path().join("payload.bin"), &original).unwrap();
    let base = dir.path().join("multi-replace");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma4", "-v1k", "-idq"])
        .arg(&base)
        .arg("payload.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let volumes = rar_rs::discover_volumes(&base);
    assert!(volumes.len() > 1, "expected a multi-volume archive");

    std::fs::write(dir.path().join("payload.bin"), &replacement).unwrap();
    let out = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&volumes[0])
        .arg("payload.bin")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "replacement in a multi-volume set failed:
{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let after = rar_rs::discover_volumes(&base);
    let mut reader = rar_rs::ArchiveReader::open(&after[0]).unwrap();
    let names: Vec<String> = reader.entries().map(|e| e.name().to_string()).collect();
    assert_eq!(
        names.iter().filter(|name| *name == "payload.bin").count(),
        1,
        "{names:?}"
    );
    let payload_id = reader.unique_entry("payload.bin").unwrap();
    assert_eq!(reader.read_entry(payload_id).unwrap(), replacement);
}

/// Replacing the last remaining member of a volume set must keep the set
/// split: the staged archive is erased and recreated, and the recreate has
/// to retain the original volume size instead of collapsing to one volume.
#[test]
fn cli_a_replacing_last_member_keeps_volume_set() {
    for format in ["-ma4", "-ma5"] {
        let dir = make_temp_dir();
        let original = pseudo_random_bytes(40 * 1024, 404);
        let replacement = pseudo_random_bytes(40 * 1024, 405);
        std::fs::write(dir.path().join("payload.bin"), &original).unwrap();
        let base = dir.path().join("replace-last");
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", format, "-v8k", "-idq"])
            .arg(&base)
            .arg("payload.bin")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "create failed for {format}");
        let before = rar_rs::discover_volumes(&base);
        assert!(before.len() > 1, "expected a set for {format}");

        std::fs::write(dir.path().join("payload.bin"), &replacement).unwrap();
        let out = std::process::Command::new(RAR_CLI)
            .args(["a", "-idq"])
            .arg(&base)
            .arg("payload.bin")
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "replace failed for {format}:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let after = rar_rs::discover_volumes(&base);
        assert!(
            after.len() > 1,
            "{format}: replacing the last member collapsed the set to one volume"
        );
        let mut reader = rar_rs::ArchiveReader::open(&after[0]).unwrap();
        let names: Vec<String> = reader.entries().map(|e| e.name().to_string()).collect();
        assert_eq!(names, ["payload.bin"], "{format}: {names:?}");
        let entry = reader.unique_entry("payload.bin").unwrap();
        assert_eq!(reader.read_entry(entry).unwrap(), replacement, "{format}");
    }
}

#[test]
fn cli_member_selection_uses_exact_paths_or_masks() {
    let dir = make_temp_dir();
    let archive = dir.path().join("selectors.rar");
    {
        let mut rar =
            rar_rs::ArchiveWriter::create_with(&archive, rar_rs::WriterOptions::default()).unwrap();
        rar.add_bytes_with(
            "a",
            b"A",
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
        )
        .unwrap();
        rar.add_bytes_with(
            "dir/base.txt",
            b"BASE",
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
        )
        .unwrap();
        rar.add_bytes_with(
            "full/path.txt",
            b"FULL",
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
        )
        .unwrap();
        rar.finish().unwrap();
    }

    for binary in [RAR_CLI, UNRAR_CLI] {
        let out = std::process::Command::new(binary)
            .args(["x", "-so"])
            .arg(&archive)
            .arg("data")
            .output()
            .unwrap();
        assert!(!out.status.success(), "{binary} must not match a as data");
        assert!(out.stdout.is_empty());

        // A bare name does not match a nested member: the official tools
        // only match the full stored path, a directory prefix or a mask.
        let out = std::process::Command::new(binary)
            .args(["x", "-so"])
            .arg(&archive)
            .arg("base.txt")
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "{binary} must not match dir/base.txt by basename"
        );
        assert!(out.stdout.is_empty());

        let out = std::process::Command::new(binary)
            .args(["x", "-so"])
            .arg(&archive)
            .arg("*base.txt")
            .output()
            .unwrap();
        assert!(out.status.success(), "{binary} mask selection failed");
        assert_eq!(out.stdout, b"BASE");

        let out = std::process::Command::new(binary)
            .args(["x", "-so"])
            .arg(&archive)
            .arg("dir/base.txt")
            .output()
            .unwrap();
        assert!(out.status.success(), "{binary} full-path selection failed");
        assert_eq!(out.stdout, b"BASE");

        let out = std::process::Command::new(binary)
            .args(["x", "-so"])
            .arg(&archive)
            .arg("full/path.txt")
            .output()
            .unwrap();
        assert!(out.status.success(), "{binary} full-path selection failed");
        assert_eq!(out.stdout, b"FULL");

        let out = std::process::Command::new(binary)
            .args(["x", "-so"])
            .arg(&archive)
            .arg("full\\path.txt")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{binary} backslash path selection failed"
        );
        assert_eq!(out.stdout, b"FULL");
    }
}

#[test]
fn unrar_stdout_honors_the_extraction_dictionary_limit() {
    let dir = make_temp_dir();
    let source = dir.path().join("dict.bin");
    write_rep_text(&source, 8 * 1024 * 1024);
    let archive = dir.path().join("dict-limit.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma7", "-md16m", "-idq"])
        .arg(&archive)
        .arg("dict.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let dict_id = rar.unique_entry("dict.bin").unwrap();
    assert!(rar.entry(dict_id).unwrap().dict_size_bytes() > Some(8 * 1024 * 1024));

    let out = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-so", "-mdx8m"])
        .arg(&archive)
        .arg("dict.bin")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("dictionary"));
}

#[test]
fn cli_misc_switches_are_accepted_and_ilog_logs_errors() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("m.txt"), b"m").unwrap();

    // Platform-specific / informational switches are accepted.
    let archive = dir.path().join("misc.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args([
            "a", "-idc", "-idd", "-idn", "-idp", "-ac", "-ai", "-os", "-scu", "-oni", "-ri5",
            "-vp", "-oi1", "-ams", "-e1", "-ow", "-idq",
        ])
        .arg(&archive)
        .arg("m.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "misc switches must be accepted");

    // Destructive switches whose semantics are not implemented must fail
    // explicitly and leave source data untouched.
    for switch in ["-vd", "-dw"] {
        let out = std::process::Command::new(RAR_CLI)
            .args(["a", switch, "-idq"])
            .arg(dir.path().join(format!("unsafe-{}.rar", &switch[1..])))
            .arg("m.txt")
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(!out.status.success(), "{switch} must be rejected");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("not supported"),
            "{switch}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(dir.path().join("m.txt").exists());
    }

    // -ilog writes the error to the log file.
    let log = dir.path().join("err.log");
    let out = std::process::Command::new(RAR_CLI)
        .arg("a")
        .arg(format!("-ilog{}", log.display()))
        .arg("-idq")
        .arg(dir.path().join("bad.rar"))
        .arg("missing.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        std::fs::read_to_string(&log)
            .unwrap()
            .contains("missing.txt"),
        "-ilog must record the error"
    );
}

/// `u -t -df`: the archive is tested after the update, then the updated
/// sources are deleted. Both switches used to be clap errors on `u`/`f`.
#[test]
fn cli_update_test_after_and_delete_after() {
    let dir = make_temp_dir();
    let file = dir.path().join("u.txt");
    let archive = dir.path().join("u.rar");
    let base = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);

    std::fs::write(&file, b"v1").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(base)
        .unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("u.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    std::fs::write(&file, b"v2").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(base + std::time::Duration::from_secs(10))
        .unwrap();
    let output = std::process::Command::new(RAR_CLI)
        .args(["u", "-t", "-df", "-idq"])
        .arg(&archive)
        .arg("u.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "u -t -df: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!file.exists(), "-df must delete the updated source");
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let id = rar.unique_entry("u.txt").unwrap();
    assert_eq!(rar.read_entry(id).unwrap(), b"v2");
}

/// Recreating a set after every member is replaced must keep the
/// archive-level metadata the old set carried: format, solid flag, header
/// encryption, comment and recovery record.
#[test]
fn cli_a_replacing_last_member_keeps_archive_metadata() {
    for (format, hp) in [("-ma4", false), ("-ma5", false), ("-ma5", true)] {
        let dir = make_temp_dir();
        let original = pseudo_random_bytes(40 * 1024, 406);
        let replacement = pseudo_random_bytes(40 * 1024, 407);
        for name in ["a.bin", "b.bin"] {
            std::fs::write(dir.path().join(name), &original).unwrap();
        }
        let base = dir.path().join("meta");
        let password = hp.then_some("secret");

        let mut create = std::process::Command::new(RAR_CLI);
        create
            .args(["a", format, "-s", "-rr5%", "-v8k", "-idq"])
            .current_dir(dir.path());
        if let Some(pw) = password {
            create.arg(format!("-hp{pw}"));
        }
        let status = create.arg(&base).args(["a.bin", "b.bin"]).status().unwrap();
        assert!(status.success(), "create failed for {format}");

        let first = rar_rs::discover_volumes(&base)[0].clone();
        let mut comment = std::process::Command::new(RAR_CLI);
        comment.current_dir(dir.path()).args(["c"]);
        if let Some(pw) = password {
            comment.arg(format!("-p{pw}"));
        }
        let mut child = comment
            .arg(&first)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        use std::io::Write;
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"kept comment\n")
            .unwrap();
        assert!(child.wait().unwrap().success(), "c failed for {format}");

        for name in ["a.bin", "b.bin"] {
            std::fs::write(dir.path().join(name), &replacement).unwrap();
        }
        let mut replace = std::process::Command::new(RAR_CLI);
        replace.args(["a", "-idq"]);
        if let Some(pw) = password {
            replace.arg(format!("-p{pw}"));
        }
        let out = replace
            .arg(&base)
            .args(["a.bin", "b.bin"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "replace failed for {format}:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let after = rar_rs::discover_volumes(&base);
        assert!(
            after.len() > 1,
            "{format}: replacing the last member collapsed the set to one volume"
        );
        let mut open = rar_rs::OpenOptions::default();
        if let Some(pw) = password {
            open = open.password(pw.to_string());
        }
        let mut reader = rar_rs::ArchiveReader::open_with(&after[0], open).unwrap();
        assert!(reader.is_solid(), "{format}: solid flag was dropped");
        assert_eq!(
            reader.headers_encrypted(),
            hp,
            "{format}: header encryption was dropped"
        );
        assert_eq!(
            reader.comment().unwrap().as_deref(),
            Some(b"kept comment\n".as_slice()),
            "{format}: comment was dropped"
        );
        assert!(
            reader.recovery_record().unwrap().is_some(),
            "{format}: recovery record was dropped"
        );
        let version = reader.entries().next().unwrap().version();
        assert_eq!(
            version.is_rar15_to40(),
            format == "-ma4",
            "{format}: format changed"
        );
        let mut names: Vec<String> = reader.entries().map(|entry| entry.name().into()).collect();
        names.sort();
        assert_eq!(names, ["a.bin", "b.bin"], "{format}");
        let entry = reader.unique_entry("a.bin").unwrap();
        assert_eq!(reader.read_entry(entry).unwrap(), replacement, "{format}");
    }
}

/// `rar u`/`f` refresh a member **in place**, like `Rar.exe`: the refreshed
/// member keeps its slot (delete + append would move it to the end), and a
/// newly added member still lands after the existing members, directory
/// entries last. A member that cannot be replaced in place (a solid chain, a
/// link redirect, a multi-volume set) falls back to delete + append.
#[test]
fn cli_update_keeps_refreshed_member_in_place() {
    let dir = make_temp_dir();
    std::fs::create_dir_all(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("a.txt"), b"old").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"bee").unwrap();
    std::fs::write(dir.path().join("sub/s.txt"), b"ess").unwrap();
    set_mtime_ago(&dir.path().join("a.txt"), 120);
    set_mtime_ago(&dir.path().join("sub/s.txt"), 120);

    let archive = dir.path().join("order.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .args(["a.txt", "b.txt", "sub"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    // Refreshing a.txt keeps it in its slot (`Rar.exe` behaviour).
    std::fs::write(dir.path().join("a.txt"), b"newer").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["u", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let names = names_in_order(&archive);
    assert_eq!(
        names.first().map(String::as_str),
        Some("a.txt"),
        "{names:?}"
    );
    assert_eq!(names.last().map(String::as_str), Some("sub"), "{names:?}");
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let a_id = rar.unique_entry("a.txt").unwrap();
    assert_eq!(rar.read_entry(a_id).unwrap(), b"newer");

    // A newly added member appends behind the trailing `sub` directory entry
    // (Rar.exe keeps directory entries last).
    std::fs::write(dir.path().join("c.txt"), b"see").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["u", "-idq"])
        .arg(&archive)
        .arg("c.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let names = names_in_order(&archive);
    assert_eq!(names.last().map(String::as_str), Some("c.txt"), "{names:?}");
    let dir_pos = names.iter().position(|name| name == "sub").unwrap();
    let added_pos = names.iter().position(|name| name == "c.txt").unwrap();
    assert!(dir_pos < added_pos, "{names:?}");

    // An update with nothing newer to store exits 10, like `Rar.exe`.
    set_mtime_ago(&dir.path().join("a.txt"), 600);
    let status = std::process::Command::new(RAR_CLI)
        .args(["u", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(
        status.code(),
        Some(10),
        "a no-op update must exit 10 like Rar.exe"
    );
}

/// A **solid** archive's refreshed member also keeps its slot: its whole
/// chain is repacked in place, and the members after it still decode against
/// the repacked shared window.
#[test]
fn cli_update_solid_refresh_keeps_member_in_place() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.bin"), vec![b'a'; 48 * 1024]).unwrap();
    std::fs::write(dir.path().join("b.bin"), vec![b'b'; 48 * 1024]).unwrap();
    std::fs::write(dir.path().join("c.bin"), vec![b'c'; 48 * 1024]).unwrap();
    // Backdate b.bin's stored time so the later rewrite is unambiguously newer
    // (otherwise a same-second rewrite reads as a no-op).
    set_mtime_ago(&dir.path().join("b.bin"), 120);
    let archive = dir.path().join("solid.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-s", "-m1", "-idq"])
        .arg(&archive)
        .args(["a.bin", "b.bin", "c.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    std::fs::write(dir.path().join("b.bin"), vec![b'Z'; 40 * 1024]).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["u", "-m1", "-idq"])
        .arg(&archive)
        .arg("b.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        names_in_order(&archive),
        ["a.bin", "b.bin", "c.bin"],
        "the refreshed solid member keeps its slot"
    );
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let a = rar.unique_entry("a.bin").unwrap();
    assert_eq!(rar.read_entry(a).unwrap(), vec![b'a'; 48 * 1024]);
    let b = rar.unique_entry("b.bin").unwrap();
    assert_eq!(rar.read_entry(b).unwrap(), vec![b'Z'; 40 * 1024]);
    let c = rar.unique_entry("c.bin").unwrap();
    assert_eq!(
        rar.read_entry(c).unwrap(),
        vec![b'c'; 48 * 1024],
        "the member after the replaced one still decodes"
    );
}

/// WinRAR compares the full timestamp, not whole seconds: a source rewritten
/// inside the same second as the archived copy is still newer. Comparing
/// seconds only made `u`/`f` report "no files" and keep the stale member
/// (measured against `Rar.exe u` on `-ma4` and `-ma5`).
#[test]
fn cli_update_replaces_a_source_that_changed_within_the_same_second() {
    let dir = make_temp_dir();
    skip_on_coarse_mtimes(dir.path());
    let file = dir.path().join("same-second.txt");
    let base = std::time::Duration::from_secs(1_735_689_600);
    std::fs::write(
        &file, b"aaaa
",
    )
    .unwrap();
    set_mtime(&file, base + std::time::Duration::from_millis(100));
    let archive = dir.path().join("same-second.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma4", "-m0", "-idq"])
        .arg(&archive)
        .arg("same-second.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    std::fs::write(
        &file,
        b"bbbbbbbb
",
    )
    .unwrap();
    set_mtime(&file, base + std::time::Duration::from_millis(900));
    let status = std::process::Command::new(RAR_CLI)
        .args(["u", "-idq"])
        .arg(&archive)
        .arg("same-second.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(
        status.success(),
        "a source newer by nanoseconds must be replaced, not reported as \"no files\""
    );
    let mut reader = rar_rs::ArchiveReader::open(&archive).unwrap();
    let id = reader.unique_entry("same-second.txt").unwrap();
    assert_eq!(
        reader.read_entry(id).unwrap(),
        b"bbbbbbbb
"
    );

    // A second `u` with nothing changed must still report "no files" (10).
    let status = std::process::Command::new(RAR_CLI)
        .args(["u", "-idq"])
        .arg(&archive)
        .arg("same-second.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(10));
}

#[test]
fn cli_update_does_not_use_an_unrelated_r00_as_a_volume_size() {
    for command in ["u", "f"] {
        let dir = make_temp_dir();
        let cwd = dir.path();
        let input = cwd.join("f");
        std::fs::write(&input, b"old").unwrap();
        set_mtime_ago(&input, 240);
        assert!(run_rar(&["a", "-m0", "aa.rar", "f"], cwd).status.success());
        std::fs::write(cwd.join("aa.r00"), b"unrelated").unwrap();
        let payload = vec![42; 100000];
        std::fs::write(&input, &payload).unwrap();
        let result = run_rar(&[command, "-m0", "-df", "aa.rar", "f"], cwd);
        assert!(result.status.success(), "{result:?}");
        let mut reader = rar_rs::ArchiveReader::open(cwd.join("aa.rar")).unwrap();
        assert!(!reader.is_volume_set());
        let id = reader.unique_entry("f").unwrap();
        assert_eq!(reader.read_entry(id).unwrap(), payload);
        assert_eq!(std::fs::read(cwd.join("aa.r00")).unwrap(), b"unrelated");
        assert!(!input.exists());
    }
}

#[test]
fn cli_update_and_freshen_df_duplicate_transformed_sources() {
    for command in ["u", "f"] {
        let dir = make_temp_dir();
        let cwd = dir.path();
        std::fs::write(cwd.join("f"), b"old").unwrap();
        set_mtime_ago(&cwd.join("f"), 240);
        assert!(
            run_rar(&["a", "-ma5", "-s-", "set.rar", "f"], cwd)
                .status
                .success()
        );
        for (folder, contents) in [("a", "first"), ("b", "other")] {
            std::fs::create_dir(cwd.join(folder)).unwrap();
            std::fs::write(cwd.join(folder).join("f"), contents).unwrap();
        }
        let result = run_rar(&[command, "-ep1", "-df", "set.rar", "a/f", "b/f"], cwd);
        assert!(result.status.success(), "{result:?}");
        let mut reader = rar_rs::ArchiveReader::open(cwd.join("set.rar")).unwrap();
        let ids: Vec<_> = reader.entries_named("f").map(|entry| entry.id()).collect();
        assert_eq!(ids.len(), if command == "u" { 2 } else { 1 });
        assert_eq!(reader.read_entry(ids[0]).unwrap(), b"first");
        assert!(!cwd.join("a/f").exists());
        if command == "u" {
            assert_eq!(reader.read_entry(ids[1]).unwrap(), b"other");
            assert!(!cwd.join("b/f").exists());
        } else {
            assert_eq!(std::fs::read(cwd.join("b/f")).unwrap(), b"other");
        }
    }
}

#[test]
fn cli_move_transformed_names_control_conflicts_and_writes() {
    for command in ["m", "mf"] {
        let dir = make_temp_dir();
        let cwd = dir.path();
        let archive = cwd.join("set.rar");
        std::fs::create_dir(cwd.join("a")).unwrap();
        std::fs::write(cwd.join("a/f"), b"new").unwrap();
        std::fs::write(cwd.join("f"), b"old").unwrap();
        assert!(run_rar(&["a", "set.rar", "f"], cwd).status.success());
        let before = std::fs::read(&archive).unwrap();
        let skipped = run_rar(&[command, "-ep", "-o-", "set.rar", "a/f"], cwd);
        assert_eq!(skipped.status.code(), Some(10), "{skipped:?}");
        assert_eq!(std::fs::read(cwd.join("a/f")).unwrap(), b"new");
        assert_eq!(std::fs::read(&archive).unwrap(), before);
        let moved = run_rar(&[command, "-ep", "-apdir", "-o-", "set.rar", "a/f"], cwd);
        assert!(moved.status.success(), "{moved:?}");
        assert!(!cwd.join("a/f").exists());
        std::fs::write(cwd.join("a/f"), b"replacement").unwrap();
        let replaced = run_rar(&[command, "-ep", "set.rar", "a/f"], cwd);
        assert!(replaced.status.success(), "{replaced:?}");
        assert!(!cwd.join("a/f").exists());
        let mut reader = rar_rs::ArchiveReader::open(&archive).unwrap();
        assert_eq!(reader.entries().count(), 2);
        for (name, expected) in [("f", "replacement"), ("dir/f", "new")] {
            let id = reader.unique_entry(name).unwrap();
            assert_eq!(reader.read_entry(id).unwrap(), expected.as_bytes());
        }
    }
}

#[test]
fn cli_move_implicit_at_name_is_not_a_listfile() {
    let dir = make_temp_dir();
    let cwd = dir.path();
    std::fs::create_dir(cwd.join("sub")).unwrap();
    std::fs::write(cwd.join("sub/keep"), b"untouched").unwrap();
    std::fs::write(cwd.join("@paths"), b"sub/keep").unwrap();
    std::fs::write(cwd.join("paths"), b"sub/keep").unwrap();
    let result = run_rar(&["m", "set.rar"], cwd);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(std::fs::read(cwd.join("sub/keep")).unwrap(), b"untouched");
    assert!(!cwd.join("@paths").exists());
    let mut archive = rar_rs::ArchiveReader::open(cwd.join("set.rar")).unwrap();
    let id = archive.unique_entry("@paths").unwrap();
    assert_eq!(archive.read_entry(id).unwrap(), b"sub/keep");
}

#[test]
fn cli_move_ep_only_removes_walked_directories_for_m() {
    for command in ["m", "mf"] {
        let dir = make_temp_dir();
        let cwd = dir.path();
        std::fs::create_dir_all(cwd.join("tree/nested")).unwrap();
        std::fs::create_dir(cwd.join("tree/empty")).unwrap();
        std::fs::create_dir(cwd.join("parent")).unwrap();
        std::fs::write(cwd.join("tree/nested/f"), b"f").unwrap();
        std::fs::write(cwd.join("parent/g"), b"g").unwrap();
        let result = run_rar(&[command, "-ep", "set.rar", "tree", "parent/g"], cwd);
        assert!(result.status.success(), "{result:?}");
        assert_eq!(cwd.join("tree").exists(), command == "mf");
        assert!(cwd.join("parent").is_dir());
        let mut archive = rar_rs::ArchiveReader::open(cwd.join("set.rar")).unwrap();
        assert_eq!(archive.entries().count(), 2);
        for name in ["f", "g"] {
            let id = archive.unique_entry(name).unwrap();
            assert_eq!(archive.read_entry(id).unwrap(), name.as_bytes());
        }
    }
}

#[test]
fn cli_move_skips_only_conflicting_transformed_sources_in_a_tree() {
    for command in ["m", "mf"] {
        let dir = make_temp_dir();
        let cwd = dir.path();
        std::fs::create_dir(cwd.join("a")).unwrap();
        std::fs::write(cwd.join("f"), b"old").unwrap();
        std::fs::write(cwd.join("a/f"), b"kept").unwrap();
        std::fs::write(cwd.join("a/g"), b"moved").unwrap();
        assert!(run_rar(&["a", "set.rar", "f"], cwd).status.success());
        let result = run_rar(&[command, "-ep", "-o-", "set.rar", "a"], cwd);
        // `m` reports that it could not remove the nonempty directory.
        // `mf` never tries to remove directories (RAR 7.30).
        assert_eq!(
            result.status.code(),
            Some(if command == "m" { 14 } else { 0 }),
            "{result:?}"
        );
        assert_eq!(std::fs::read(cwd.join("a/f")).unwrap(), b"kept");
        assert!(!cwd.join("a/g").exists());
        let mut archive = rar_rs::ArchiveReader::open(cwd.join("set.rar")).unwrap();
        assert_eq!(archive.entries().count(), 2);
        for (name, contents) in [("f", "old"), ("g", "moved")] {
            let id = archive.unique_entry(name).unwrap();
            assert_eq!(archive.read_entry(id).unwrap(), contents.as_bytes());
        }
    }
}

#[cfg(unix)]
#[test]
fn cli_move_keeps_directory_links_literal() {
    let dir = make_temp_dir();
    let cwd = dir.path();
    std::fs::create_dir(cwd.join("outside")).unwrap();
    std::fs::write(cwd.join("outside/keep"), b"untouched").unwrap();
    std::os::unix::fs::symlink("outside", cwd.join("link")).unwrap();
    for spec in ["link/*", "link/keep", "outside/keep/"] {
        let result = run_rar(&["m", "set.rar", spec], cwd);
        assert_eq!(result.status.code(), Some(7), "{result:?}");
        assert!(!cwd.join("set.rar").exists());
        assert_eq!(std::fs::read(cwd.join("link/keep")).unwrap(), b"untouched");
    }
    let moved = run_rar(&["m", "set.rar", "link/"], cwd);
    assert!(moved.status.success(), "{moved:?}");
    assert!(!cwd.join("link").is_symlink());
    assert_eq!(
        std::fs::read(cwd.join("outside/keep")).unwrap(),
        b"untouched"
    );
    let archive = rar_rs::ArchiveReader::open(cwd.join("set.rar")).unwrap();
    assert_eq!(archive.entries().count(), 1);
    let link = archive
        .entry(archive.unique_entry("link").unwrap())
        .unwrap();
    assert_eq!(link.redirect().unwrap().target, "outside");
}

#[test]
fn cli_update_and_freshen_pair_duplicate_slots_before_comparing_times() {
    // RAR 7.30: `p -inul set.rar` prints both slots (a name filter prints
    // only the first). An older source consumes its slot, but is not moved.
    for command in ["f", "u"] {
        for older in [None, Some(0), Some(1)] {
            let dir = make_temp_dir();
            let paths = [dir.path().join("a/f"), dir.path().join("b/f")];
            for (index, path) in paths.iter().enumerate() {
                std::fs::create_dir(path.parent().unwrap()).unwrap();
                std::fs::write(path, format!("old{index}")).unwrap();
                set_mtime_ago(path, 3600);
            }
            let created = run_rar(
                &["a", "-ma5", "-s-", "-ep1", "set.rar", "a/f", "b/f"],
                dir.path(),
            );
            assert!(created.status.success(), "{created:?}");
            for (index, path) in paths.iter().enumerate() {
                std::fs::write(path, format!("new{index}")).unwrap();
                if older == Some(index) {
                    set_mtime_ago(path, 7200);
                }
            }
            let updated = run_rar(
                &[command, "-ep1", "-df", "set.rar", "a/f", "b/f"],
                dir.path(),
            );
            assert!(updated.status.success(), "{updated:?}");
            let mut reader = rar_rs::ArchiveReader::open(dir.path().join("set.rar")).unwrap();
            let ids: Vec<_> = reader.entries_named("f").map(|e| e.id()).collect();
            assert_eq!(ids.len(), 2);
            for (index, id) in ids.into_iter().enumerate() {
                let kept = older == Some(index);
                assert_eq!(paths[index].exists(), kept);
                let prefix = if kept { "old" } else { "new" };
                assert_eq!(
                    reader.read_entry(id).unwrap(),
                    format!("{prefix}{index}").as_bytes()
                );
            }
        }
    }
}

#[test]
fn cli_update_and_move_keep_unselected_members_when_part_padding_shrinks() {
    for command in ["m", "u"] {
        let dir = make_temp_dir();
        let replace = dir.path().join("replace");
        std::fs::write(dir.path().join("keep"), vec![1; 64_000]).unwrap();
        std::fs::write(&replace, vec![2; 300_000]).unwrap();
        set_mtime_ago(&replace, 3600);
        let created = run_rar(
            &[
                "a",
                "-ma5",
                "-m0",
                "-v32k",
                "x.partition.rar",
                "keep",
                "replace",
            ],
            dir.path(),
        );
        assert!(created.status.success(), "{created:?}");
        assert!(dir.path().join("x.partition.part01.rar").exists());
        std::fs::write(&replace, vec![3; 65_000]).unwrap();
        let updated = run_rar(
            &[
                command,
                "-m0",
                "-df",
                "-t",
                "x.partition.part01.rar",
                "replace",
            ],
            dir.path(),
        );
        assert!(updated.status.success(), "{updated:?}");
        assert!(!replace.exists());
        let mut reader =
            rar_rs::ArchiveReader::open(dir.path().join("x.partition.part1.rar")).unwrap();
        assert_eq!(reader.entries().len(), 2);
        for (name, bytes) in [("keep", vec![1; 64_000]), ("replace", vec![3; 65_000])] {
            let id = reader.unique_entry(name).unwrap();
            assert_eq!(reader.read_entry(id).unwrap(), bytes);
        }
    }
}

#[test]
fn cli_move_and_update_exclude_existing_set_and_regenerated_recovery_volumes() {
    for command in ["m", "u"] {
        let dir = make_temp_dir();
        std::fs::write(dir.path().join("data"), vec![1; 90_000]).unwrap();
        let created = run_rar(
            &["a", "-ma5", "-m0", "-v32k", "-rv1", "x.part.rar", "data"],
            dir.path(),
        );
        assert!(created.status.success(), "{created:?}");
        std::fs::write(dir.path().join("extra"), b"extra").unwrap();
        let moved = run_rar(
            &[
                command,
                "-m0",
                "-df",
                "x.part.rar",
                "x.part.part1.rev",
                "x.part.part1.rar",
                "extra",
            ],
            dir.path(),
        );
        assert!(moved.status.success(), "{moved:?}");
        assert!(!dir.path().join("extra").exists());
        let reader = rar_rs::ArchiveReader::open(dir.path().join("x.part.part1.rar")).unwrap();
        assert_eq!(reader.entries().len(), 2);
        assert!(reader.unique_entry("extra").is_ok());
        assert_eq!(
            reader.volume_ownership_report().confirmed_recovery_paths(),
            &[dir.path().join("x.part.part1.rev")]
        );
    }
}

#[test]
fn cli_replacement_preserves_old_numbering_for_partition_basenames() {
    for command in ["m", "u"] {
        let dir = make_temp_dir();
        let data = dir.path().join("data");
        std::fs::write(&data, vec![1; 90_000]).unwrap();
        set_mtime_ago(&data, 3600);
        let created = run_rar(
            &[
                "a",
                "-ma4",
                "-vn",
                "-m0",
                "-v32k",
                "x.partition.rar",
                "data",
            ],
            dir.path(),
        );
        assert!(created.status.success(), "{created:?}");
        std::fs::write(&data, vec![2; 100_000]).unwrap();
        let updated = run_rar(
            &[command, "-m0", "-t", "x.partition.rar", "data"],
            dir.path(),
        );
        assert!(updated.status.success(), "{updated:?}");
        assert!(dir.path().join("x.partition.r00").exists());
        let mut reader = rar_rs::ArchiveReader::open(dir.path().join("x.partition.rar")).unwrap();
        assert!(!reader.is_new_numbering());
        let id = reader.unique_entry("data").unwrap();
        assert_eq!(reader.read_entry(id).unwrap(), vec![2; 100_000]);
    }
}

#[test]
fn cli_update_and_move_refuse_log_on_regenerated_recovery_volume() {
    for command in ["m", "u"] {
        let dir = make_temp_dir();
        std::fs::write(dir.path().join("data"), vec![1; 90_000]).unwrap();
        let created = run_rar(
            &["a", "-ma5", "-m0", "-v32k", "-rv1", "set.rar", "data"],
            dir.path(),
        );
        assert!(created.status.success(), "{created:?}");
        std::fs::write(dir.path().join("extra"), b"extra").unwrap();
        let updated = run_rar(
            &[
                command,
                "-m0",
                "-df",
                "-log=set.part1.rev",
                "set.rar",
                "extra",
            ],
            dir.path(),
        );
        assert_eq!(updated.status.code(), Some(9), "{updated:?}");
        assert!(dir.path().join("extra").exists());
        let reader = rar_rs::ArchiveReader::open(dir.path().join("set.part1.rar")).unwrap();
        assert_eq!(
            reader
                .volume_ownership_report()
                .confirmed_recovery_paths()
                .len(),
            1
        );
    }
}
