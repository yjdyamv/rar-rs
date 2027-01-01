//! `rar a` creation switches and replacement behaviour.

#[allow(unused_imports)]
use crate::support::{
    RAR_CLI, UNRAR_CLI, make_temp_dir, pseudo_random_bytes, run_rar, sfx_stub, status_retrying_busy,
};
#[cfg(unix)]
use std::os::unix::fs::symlink as symlink_file;
#[cfg(windows)]
use std::os::windows::fs::symlink_file;

// ── -ms / -df / -t / -ep4 / -as / -or and `rar a` replace (WinRAR 7.23) ──

/// `-ms<list>` stores matching files without compression (WinRAR: level 0
/// for the listed extensions/masks, everything else compresses).
#[test]
fn cli_store_types_ms_stores_matching_files() {
    let dir = make_temp_dir();
    let txt = dir.path().join("a.txt");
    let bin = dir.path().join("b.bin");
    std::fs::write(&txt, b"aaaa".repeat(200)).unwrap();
    std::fs::write(&bin, pseudo_random_bytes(8 * 1024, 3)).unwrap();

    let archive = dir.path().join("ms.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-msbin", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .arg("b.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let b_id = rar.unique_entry("b.bin").unwrap();
    let b = rar.entry(b_id).unwrap();
    assert_eq!(b.method(), 0, "-msbin must store b.bin");
    let a_id = rar.unique_entry("a.txt").unwrap();
    let a = rar.entry(a_id).unwrap();
    assert_eq!(a.method(), 3, "a.txt must still compress");
    assert_eq!(rar.read_entry(b_id).unwrap(), std::fs::read(&bin).unwrap());
    assert_eq!(rar.read_entry(a_id).unwrap(), std::fs::read(&txt).unwrap());
}

/// `-f` / `-u` on extraction: freshen replaces only existing destinations
/// older than the archived member (missing ones are skipped); update also
/// extracts missing ones. Both used to be silent no-ops.
#[test]
fn cli_freshen_and_update_extraction() {
    let dir = make_temp_dir();
    let base = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
    let file = dir.path().join("f.txt");
    std::fs::write(&file, b"v1").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(base)
        .unwrap();
    let archive = dir.path().join("f.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let dest = |name: &str, content: &[u8], mtime: Option<std::time::SystemTime>| {
        let path = dir.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("f.txt"), content).unwrap();
        if let Some(mtime) = mtime {
            std::fs::File::options()
                .write(true)
                .open(path.join("f.txt"))
                .unwrap()
                .set_modified(mtime)
                .unwrap();
        }
        path
    };

    // Missing destination: freshen skips it (exit 10, like official), update
    // extracts it.
    let missing = dir.path().join("missing");
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-f", "-idq"])
        .arg(&archive)
        .arg("--dest")
        .arg(&missing)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(10));
    assert!(
        !missing.join("f.txt").exists(),
        "-f must not extract a missing destination"
    );
    let updated = dir.path().join("updated");
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-u", "-idq"])
        .arg(&archive)
        .arg("--dest")
        .arg(&updated)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        std::fs::read(updated.join("f.txt")).unwrap(),
        b"v1",
        "-u must add a missing destination"
    );

    // Older destination: replaced by both.
    let older = dest(
        "older",
        b"stale",
        Some(base - std::time::Duration::from_secs(10)),
    );
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-f", "-idq"])
        .arg(&archive)
        .arg("--dest")
        .arg(&older)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read(older.join("f.txt")).unwrap(), b"v1");

    // Newer destination: left untouched by both (all skipped -> exit 10).
    let newer = dest(
        "newer",
        b"fresh",
        Some(base + std::time::Duration::from_secs(10)),
    );
    for flag in ["-f", "-u"] {
        let status = std::process::Command::new(RAR_CLI)
            .args(["x", flag, "-idq"])
            .arg(&archive)
            .arg("--dest")
            .arg(&newer)
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(10), "{flag}: all members skipped");
        assert_eq!(
            std::fs::read(newer.join("f.txt")).unwrap(),
            b"fresh",
            "{flag} must leave a newer destination untouched"
        );
    }
}

/// `-df` deletes the source files after archiving (the archive keeps them).
#[test]
fn cli_delete_after_df_removes_sources() {
    let dir = make_temp_dir();
    let file = dir.path().join("gone.txt");
    std::fs::write(&file, b"will be deleted").unwrap();
    let archive = dir.path().join("df.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-df", "-idq"])
        .arg(&archive)
        .arg("gone.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(!file.exists(), "-df must delete the source");
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let gone_id = rar.unique_entry("gone.txt").unwrap();
    assert_eq!(rar.read_entry(gone_id).unwrap(), b"will be deleted");
}

/// A source that cannot be deleted must surface as a failure, not a silent
/// success: a non-writable parent directory blocks `remove_file` on Unix.
/// `-df` reports WinRAR 7.30's delete error (14), not the generic warning 1.
#[cfg(unix)]
#[test]
fn cli_delete_after_reports_sources_it_could_not_delete() {
    use std::os::unix::fs::PermissionsExt;

    let dir = make_temp_dir();
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let file = sub.join("locked.txt");
    std::fs::write(&file, b"locked").unwrap();

    let archive = dir.path().join("locked.rar");
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o555)).unwrap();
    let output = std::process::Command::new(RAR_CLI)
        .args(["a", "-df", "-idq"])
        .arg(&archive)
        .arg("sub/locked.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(14),
        "an undeleted source must exit 14, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(file.exists(), "the locked source survives");

    // The archive was still written and holds the member.
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let id = rar.unique_entry("sub/locked.txt").unwrap();
    assert_eq!(rar.read_entry(id).unwrap(), b"locked");

    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(any(unix, windows))]
#[test]
fn cli_delete_after_df_removes_hardlink_aliases() {
    for command in ["a", "u"] {
        let dir = make_temp_dir();
        let cwd = dir.path();
        std::fs::write(cwd.join("keep"), b"body").unwrap();
        if command == "u" {
            assert!(run_rar(&["a", "set.rar", "keep"], cwd).status.success());
        }
        for name in ["first", "alias"] {
            std::fs::hard_link(cwd.join("keep"), cwd.join(name)).unwrap();
        }
        let output = run_rar(&[command, "-df", "-oh", "set.rar", "first", "alias"], cwd);
        assert!(output.status.success(), "{output:?}");
        assert!(!cwd.join("first").exists());
        assert!(!cwd.join("alias").exists());
        assert_eq!(std::fs::read(cwd.join("keep")).unwrap(), b"body");
        let archive = rar_rs::ArchiveReader::open(cwd.join("set.rar")).unwrap();
        let alias = archive
            .entry(archive.unique_entry("alias").unwrap())
            .unwrap();
        assert_eq!(alias.redirect().unwrap().target, "first");
    }
}

#[cfg(any(unix, windows))]
#[test]
fn cli_delete_after_df_removes_only_archived_symlinks() {
    for command in ["a", "u"] {
        let dir = make_temp_dir();
        let cwd = dir.path();
        std::fs::write(cwd.join("target"), b"keep").unwrap();
        if command == "u" {
            assert!(run_rar(&["a", "set.rar", "target"], cwd).status.success());
        }
        symlink_file("target", cwd.join("link")).unwrap();
        symlink_file("missing", cwd.join("dangling")).unwrap();
        symlink_file("target", cwd.join("skip")).unwrap();
        let output = run_rar(
            &[
                command, "-df", "-ol", "-xskip", "set.rar", "link", "dangling", "skip",
            ],
            cwd,
        );
        assert!(output.status.success(), "{output:?}");
        assert!(cwd.join("skip").is_symlink());
        assert_eq!(std::fs::read(cwd.join("target")).unwrap(), b"keep");
        let archive = rar_rs::ArchiveReader::open(cwd.join("set.rar")).unwrap();
        for (name, target) in [("link", "target"), ("dangling", "missing")] {
            assert!(!cwd.join(name).is_symlink());
            let entry = archive.entry(archive.unique_entry(name).unwrap()).unwrap();
            assert_eq!(entry.redirect().unwrap().target, target);
        }
    }
}

#[cfg(unix)]
#[test]
fn cli_freshen_df_uses_dangling_link_timestamp_unless_skipped() {
    let dir = make_temp_dir();
    let cwd = dir.path();
    let item = cwd.join("item");
    std::fs::write(&item, b"old").unwrap();
    crate::support::set_mtime_ago(&item, 120);
    assert!(run_rar(&["a", "set.rar", "item"], cwd).status.success());
    let before = std::fs::read(cwd.join("set.rar")).unwrap();
    std::fs::remove_file(&item).unwrap();
    std::os::unix::fs::symlink("missing", &item).unwrap();

    let skipped = run_rar(&["f", "-df", "-ol-", "set.rar", "item"], cwd);
    assert_eq!(skipped.status.code(), Some(10), "{skipped:?}");
    assert_eq!(std::fs::read(cwd.join("set.rar")).unwrap(), before);
    assert!(item.is_symlink());

    let output = run_rar(&["f", "-df", "-ol", "set.rar", "item"], cwd);
    assert!(output.status.success(), "{output:?}");
    assert!(!item.is_symlink());
    let archive = rar_rs::ArchiveReader::open(cwd.join("set.rar")).unwrap();
    let entry = archive
        .entry(archive.unique_entry("item").unwrap())
        .unwrap();
    assert_eq!(entry.redirect().unwrap().target, "missing");
}

#[cfg(unix)]
#[test]
fn cli_delete_after_df_sync_retains_replacement_redirect() {
    let dir = make_temp_dir();
    let cwd = dir.path();
    std::fs::write(cwd.join("item"), b"old").unwrap();
    assert!(run_rar(&["a", "set.rar", "item"], cwd).status.success());
    std::fs::remove_file(cwd.join("item")).unwrap();
    std::os::unix::fs::symlink("missing", cwd.join("item")).unwrap();
    let output = run_rar(&["a", "-as", "-df", "-ol", "set.rar", "item"], cwd);
    assert!(output.status.success(), "{output:?}");
    assert!(!cwd.join("item").is_symlink());
    let archive = rar_rs::ArchiveReader::open(cwd.join("set.rar")).unwrap();
    let entry = archive
        .entry(archive.unique_entry("item").unwrap())
        .unwrap();
    assert_eq!(entry.redirect().unwrap().target, "missing");
}

#[cfg(any(unix, windows))]
#[test]
fn cli_delete_after_df_rejects_dangling_output_as_source() {
    let dir = make_temp_dir();
    let cwd = dir.path();
    symlink_file("missing", cwd.join("set.rar")).unwrap();
    let alias = if cfg!(windows) {
        "./SET.RAR"
    } else {
        "./set.rar"
    };
    assert!(cwd.join(alias).is_symlink());
    std::fs::write(cwd.join("keep"), b"original").unwrap();
    for source in [alias, "keep"] {
        let output = run_rar(&["a", "-ol", "-df", "set.rar", source], cwd);
        assert!(!output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("cannot resolve output link"));
        assert!(cwd.join("set.rar").is_symlink());
        assert!(!cwd.join("missing").exists());
        assert_eq!(std::fs::read(cwd.join("keep")).unwrap(), b"original");
    }
}

/// `-df` removes directories deepest first and reports exit 14 for directories
/// that still hold excluded files.
#[test]
fn cli_delete_after_df_removes_empty_source_directories() {
    let dir = make_temp_dir();
    let tree = dir.path().join("src");
    std::fs::create_dir_all(tree.join("sub/deep")).unwrap();
    std::fs::create_dir(tree.join("emptydir")).unwrap();
    std::fs::write(tree.join("a.txt"), b"a").unwrap();
    std::fs::write(tree.join("sub/b.txt"), b"b").unwrap();
    std::fs::write(tree.join("sub/deep/d.txt"), b"d").unwrap();
    std::fs::write(tree.join("sub/keep.log"), b"k").unwrap();

    let archive = dir.path().join("dfdirs.rar");
    let output = std::process::Command::new(RAR_CLI)
        .args(["a", "-df", "-idq", "-ma5", "-m0", "-xsrc/sub/keep.log"])
        .arg(&archive)
        .arg("src")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(14), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot delete src"));
    // `src` and `src/sub` survive because they still hold excluded files;
    // the emptied `sub/deep` and `emptydir` do not.
    assert!(tree.join("sub/keep.log").exists());
    assert!(!tree.join("sub/deep").exists(), "emptied dirs must go");
    assert!(!tree.join("emptydir").exists(), "empty dirs must go");
    assert!(!tree.join("a.txt").exists());

    // Without an exclusion the whole tree disappears.
    let archive = dir.path().join("dfall.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-df", "-idq", "-ma5", "-m0"])
        .arg(&archive)
        .arg("src")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(!tree.exists(), "-df must remove the empty source tree");
}

/// `-t` tests the archive right after creating it.
#[test]
fn cli_test_after_t_validates_new_archive() {
    let dir = make_temp_dir();
    let file = dir.path().join("t.txt");
    std::fs::write(&file, b"test after payload").unwrap();
    let archive = dir.path().join("t.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-t", "-idq"])
        .arg(&archive)
        .arg("t.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "-t must succeed on a healthy archive");
}

/// `-ep4<path>` excludes the path prefix from stored names.
#[test]
fn cli_exclude_prefix_ep4_strips_prefix() {
    let dir = make_temp_dir();
    std::fs::create_dir_all(dir.path().join("sub/dir")).unwrap();
    std::fs::write(dir.path().join("sub/dir/f.txt"), b"data").unwrap();
    let archive = dir.path().join("ep4.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ep4sub", "-idq"])
        .arg(&archive)
        .arg("sub/dir/f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<String>>(),
        ["dir/f.txt"]
    );
    let dir_id = rar.unique_entry("dir/f.txt").unwrap();
    assert_eq!(rar.read_entry(dir_id).unwrap(), b"data");
    drop(rar);

    // A member whose name is exactly the excluded prefix keeps its own entry
    // (the `sub` directory, or a file named `sub`) instead of being cleared
    // and dropped -- matching WinRAR.
    let dir_archive = dir.path().join("ep4-dir.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ep4sub", "-idq"])
        .arg(&dir_archive)
        .arg("sub")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let rar = rar_rs::ArchiveReader::open(&dir_archive).unwrap();
    let names: Vec<String> = rar.entries().map(|e| e.name().to_string()).collect();
    assert!(
        names.iter().any(|name| name == "sub"),
        "the prefix directory entry must be kept: {names:?}"
    );
    assert!(names.iter().any(|name| name == "dir/f.txt"), "{names:?}");
    assert!(
        !names.iter().any(|name| name.starts_with("sub/")),
        "the path prefix must still be stripped from members: {names:?}"
    );
}

/// `-as` synchronizes an existing archive: members not in the file list
/// are dropped.
#[test]
fn cli_sync_archive_as_drops_stale_members() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    std::fs::write(dir.path().join("keep.txt"), b"keep").unwrap();
    let archive = dir.path().join("as.rar");
    let run = |files: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(["a", "-as", "-idq"])
            .arg(&archive)
            .args(files)
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    };
    assert!(run(&["a.txt", "keep.txt"]));
    assert!(run(&["a.txt"])); // keep.txt is stale now
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<String>>(),
        ["a.txt"]
    );
}

/// `rar a` on an existing archive replaces same-named members (WinRAR
/// update semantics) and preserves the others.
#[test]
fn cli_a_replaces_same_named_members() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"old version").unwrap();
    std::fs::write(dir.path().join("keep.txt"), b"keep").unwrap();
    let archive = dir.path().join("upd.rar");
    let run = |files: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(["a", "-idq"])
            .arg(&archive)
            .args(files)
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    };
    assert!(run(&["a.txt", "keep.txt"]));
    std::fs::write(dir.path().join("a.txt"), b"new version").unwrap();
    assert!(run(&["a.txt"]));
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    // Note: the replaced member moves to the end (delete + re-add);
    // WinRAR keeps the original position. Member sets must match.
    let mut names: Vec<String> = rar.entries().map(|e| e.name().to_string()).collect();
    names.sort();
    assert_eq!(names, ["a.txt", "keep.txt"]);
    let a_id = rar.unique_entry("a.txt").unwrap();
    assert_eq!(rar.read_entry(a_id).unwrap(), b"new version");
}

/// The accepted-for-parity switches (`-ds`, `-s=g`, `-htc`, `-mcx`, `-me`,
/// `-oc`, `-mlp`, `-dh`) must be accepted without changing the outcome.
#[test]
fn cli_accepts_parity_switches() {
    let dir = make_temp_dir();
    let file = dir.path().join("p.txt");
    std::fs::write(&file, b"parity switch payload").unwrap();
    let archive = dir.path().join("par.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args([
            "a", "-ds", "-s=g", "-htc", "-mcx", "-me", "-oc", "-mlp", "-dh", "-idq",
        ])
        .arg(&archive)
        .arg("p.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let p_id = rar.unique_entry("p.txt").unwrap();
    assert_eq!(rar.read_entry(p_id).unwrap(), b"parity switch payload");
}

/// `unrar x -or` renames colliding destinations like WinRAR: `a.txt`
/// becomes `a(1).txt`.
#[test]
fn cli_or_auto_renames_colliding_destinations() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"archive content").unwrap();
    let archive = dir.path().join("or.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("a.txt"), b"old file").unwrap();
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-or", "-idq"])
        .arg(&archive)
        .args(["--dest"])
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"old file");
    assert_eq!(
        std::fs::read(out.join("a(1).txt")).unwrap(),
        b"archive content"
    );
}

#[cfg(any(unix, windows))]
#[test]
fn cli_delete_after_df_protects_final_sfx_output() {
    let dir = make_temp_dir();
    let cwd = dir.path();
    let name = if cfg!(windows) { "set.exe" } else { "set.sfx" };
    let output = cwd.join(name);
    std::fs::write(cwd.join("payload"), b"archive me").unwrap();
    std::fs::write(cwd.join("module.sfx"), b"module").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            cwd.join("module.sfx"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    std::fs::write(cwd.join("other"), b"unrelated").unwrap();
    symlink_file("other", &output).unwrap();
    let result = run_rar(
        &[
            "a",
            "-ma5",
            "-sfxmodule.sfx",
            "-ol",
            "-df",
            "set.rar",
            "payload",
            name,
        ],
        cwd,
    );
    assert_eq!(result.status.code(), Some(13), "{result:?}");
    assert!(!cwd.join("set.rar").exists());
    assert_eq!(output.read_link().unwrap(), std::path::Path::new("other"));
    assert_eq!(std::fs::read(cwd.join("other")).unwrap(), b"unrelated");
    assert_eq!(std::fs::read(cwd.join("payload")).unwrap(), b"archive me");
    std::fs::remove_file(&output).unwrap();
    let result = run_rar(
        &[
            "a",
            "-ma5",
            "-sfxmodule.sfx",
            "-ol",
            "-df",
            "set.rar",
            "payload",
        ],
        cwd,
    );
    assert!(result.status.success(), "{result:?}");
    assert!(!cwd.join("payload").exists());
    let mut archive = rar_rs::ArchiveReader::open(output).unwrap();
    let id = archive.unique_entry("payload").unwrap();
    assert_eq!(archive.read_entry(id).unwrap(), b"archive me");
}

#[test]
fn cli_move_refuses_logs_on_committed_data_and_recovery_volumes() {
    for log in ["-log=set.part2.rar", "-logp=set.part1.rev"] {
        let dir = make_temp_dir();
        std::fs::write(dir.path().join("data"), vec![1; 90_000]).unwrap();
        let moved = run_rar(
            &[
                "a", "-df", "-ma5", "-m0", "-v32k", "-rv1", log, "set.rar", "data",
            ],
            dir.path(),
        );
        assert_eq!(moved.status.code(), Some(9), "{moved:?}");
        assert!(dir.path().join("data").exists());
        let reader = rar_rs::ArchiveReader::open(dir.path().join("set.part1.rar")).unwrap();
        assert_eq!(
            reader
                .volume_ownership_report()
                .confirmed_recovery_paths()
                .len(),
            1
        );
        let tested = run_rar(&["t", "set.rar"], dir.path());
        assert!(tested.status.success(), "{tested:?}");
    }
}

#[test]
fn cli_move_refuses_log_aliases_before_writing_any_logs_or_deleting_sources() {
    let check = |command: &str, log: &str| {
        let dir = make_temp_dir();
        std::fs::write(dir.path().join("f"), b"data").unwrap();
        std::fs::write(dir.path().join("other"), b"untouched").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("set.rar", dir.path().join("alias")).unwrap();
        let moved = run_rar(&[command, "-log=other", log, "set.rar", "f"], dir.path());
        assert_eq!(moved.status.code(), Some(9), "{moved:?}");
        assert_eq!(
            std::fs::read(dir.path().join("other")).unwrap(),
            b"untouched"
        );
        assert_eq!(std::fs::read(dir.path().join("f")).unwrap(), b"data");
        let tested = run_rar(&["t", "set.rar"], dir.path());
        assert!(tested.status.success(), "{tested:?}");
    };
    check("m", "-log=set.rar");
    #[cfg(unix)]
    check("mf", "-log=alias");
}
