use crate::support::{
    RAR_CLI, UNRAR_CLI, make_temp_dir, pseudo_random_bytes, sfx_stub, status_retrying_busy,
};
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

/// `-df` removes the source directories too, deepest first, and keeps the
/// ones that still hold files the archive did not take (WinRAR prints
/// `Cannot delete src\sub` and stays at exit 0).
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
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-df", "-idq", "-ma5", "-m0", "-x*.log"])
        .arg(&archive)
        .arg("src")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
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

/// SFX archives take the platform's executable extension (`.exe` on Windows,
/// `.sfx` elsewhere), matching official `rar s`.
fn sfx_ext() -> &'static str {
    if cfg!(windows) { "exe" } else { "sfx" }
}

/// `rar s` converts an archive to SFX (prepending an SFX module) and `rar s-`
/// strips it back; the resulting `.exe` must still extract byte-identically.
/// A self-made module keeps the test independent of a WinRAR installation.
#[test]
fn cli_sfx_roundtrip_with_module() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"sfx payload").unwrap();
    let module = dir.path().join("module.sfx");
    std::fs::write(&module, b"DUMMY-SFX-STUB-BYTES").unwrap();

    let archive = dir.path().join("base.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let status = std::process::Command::new(RAR_CLI)
        .args(["s", "--sfx-module"])
        .arg(&module)
        .arg("base.rar")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "s must convert the archive to SFX");
    let sfx = dir.path().join(format!("base.{}", sfx_ext()));
    assert!(sfx.exists(), "the SFX archive must be created");
    let sfx_len = std::fs::metadata(&sfx).unwrap().len();
    assert!(sfx_len > std::fs::metadata(&archive).unwrap().len());

    // The .exe file extracts byte-identically (our extractor skips the
    // module prefix).
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-idq"])
        .arg(&sfx)
        .args(["--dest"])
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success(), "unrar must extract the .exe file");
    assert_eq!(std::fs::read(out.join("f.txt")).unwrap(), b"sfx payload");

    // `rar s-` strips the module back to a plain archive.
    let status = std::process::Command::new(RAR_CLI)
        .args(["s-"])
        .arg(format!("base.{}", sfx_ext()))
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "s- must strip the SFX module");
    let mut rar = rar_rs::ArchiveReader::open(dir.path().join("base.rar")).unwrap();
    let f_id = rar.unique_entry("f.txt").unwrap();
    assert_eq!(rar.read_entry(f_id).unwrap(), b"sfx payload");
}

/// `rar s-` on a file that is not an SFX archive must fail without writing a
/// bogus `.rar` -- including when the file merely happens to contain the RAR
/// signature (WinRAR reports "Bad archive" here and leaves no output).
#[test]
fn cli_sfx_strip_rejects_non_archive() {
    let dir = make_temp_dir();

    // (a) an executable with no RAR signature at all
    std::fs::write(dir.path().join("nosfx.exe"), b"MZ just a program").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["s-", "nosfx.exe"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(!status.success(), "s- must fail on a non-SFX executable");
    assert!(
        !dir.path().join("nosfx.rar").exists(),
        "s- must not write a bogus .rar"
    );

    // (b) an executable that merely contains the 8-byte RAR5 signature
    let mut fake = vec![0x41u8; 64];
    fake.extend_from_slice(b"Rar!\x1a\x07\x01\x00");
    fake.extend_from_slice(&[0x42u8; 64]);
    std::fs::write(dir.path().join("fake.exe"), &fake).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["s-", "fake.exe"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(!status.success(), "s- must reject an incidental signature");
    assert!(
        !dir.path().join("fake.rar").exists(),
        "s- must not slice at a stray signature"
    );
}

/// `rar s` must not silently overwrite an existing `<base>.exe` (WinRAR asks
/// first): without a console the official tool answers its prompt with EOF and
/// aborts (255), `n` leaves the file, `y` and `-y` replace it.
#[test]
fn cli_sfx_asks_before_replacing_an_existing_exe() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"sfx payload").unwrap();
    let module = dir.path().join("module.sfx");
    std::fs::write(&module, b"DUMMY-SFX-STUB-BYTES").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(dir.path().join("base.rar"))
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let sfx_path = dir.path().join(format!("base.{}", sfx_ext()));
    std::fs::write(&sfx_path, b"EXISTING-PROGRAM").unwrap();

    // No console: WinRAR's prompt reads end-of-input and the run aborts with
    // "Program aborted" and exit 255, leaving the program alone.
    let out = std::process::Command::new(RAR_CLI)
        .args(["s", "--sfx-module"])
        .arg(&module)
        .arg("base.rar")
        .current_dir(dir.path())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(255), "headless s must abort");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Program aborted"),
        "the abort must be reported"
    );
    assert_eq!(
        std::fs::read(&sfx_path).unwrap(),
        b"EXISTING-PROGRAM",
        "the existing executable must be untouched"
    );

    // A terminal is not available to the test binary, so the prompt is forced
    // on and answered from a file, like the `r` prompt tests do.
    for (answer, replaced) in [("n", false), ("y", true)] {
        let reply = dir.path().join(format!("reply-{answer}.txt"));
        std::fs::write(&reply, format!("{answer}\n")).unwrap();
        let out = std::process::Command::new(RAR_CLI)
            .args(["s", "--sfx-module"])
            .arg(&module)
            .arg("base.rar")
            .current_dir(dir.path())
            .env("RAR_RS_FORCE_PROMPT", "1")
            .stdin(std::fs::File::open(&reply).unwrap())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "answer {answer}");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("Overwrite base.") && text.contains("[Y]es, [N]o"),
            "answer {answer}: {text}"
        );
        assert_eq!(
            std::fs::read(&sfx_path).unwrap() != b"EXISTING-PROGRAM",
            replaced,
            "answer {answer}: {text}"
        );
        if replaced {
            std::fs::write(&sfx_path, b"EXISTING-PROGRAM").unwrap();
        }
    }

    let status = std::process::Command::new(RAR_CLI)
        .args(["s", "-y", "--sfx-module"])
        .arg(&module)
        .arg("base.rar")
        .current_dir(dir.path())
        .stdin(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "s -y must overwrite");
    assert_ne!(std::fs::read(&sfx_path).unwrap(), b"EXISTING-PROGRAM");
}

/// `rar s`/`s-` round-trips a RAR 1.5-4.x archive too: `s-` must find the
/// 7-byte RAR4 signature, not only RAR5's.
#[test]
fn cli_sfx_roundtrip_rar4() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"rar4 sfx").unwrap();
    let module = dir.path().join("module.sfx");
    std::fs::write(&module, b"DUMMY-SFX-STUB-BYTES").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma4", "-idq"])
        .arg(dir.path().join("base.rar"))
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let status = std::process::Command::new(RAR_CLI)
        .args(["s", "--sfx-module"])
        .arg(&module)
        .arg("base.rar")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    std::fs::remove_file(dir.path().join("base.rar")).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["s-"])
        .arg(format!("base.{}", sfx_ext()))
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "s- must strip a RAR4 SFX");
    let mut rar = rar_rs::ArchiveReader::open(dir.path().join("base.rar")).unwrap();
    let f_id = rar.unique_entry("f.txt").unwrap();
    assert_eq!(rar.read_entry(f_id).unwrap(), b"rar4 sfx");
}

/// Our bundled console stub is a real self-extractor: an SFX built with it runs
/// headlessly and writes the members byte-identically (no WinRAR required).
#[test]
fn cli_sfx_stub_self_extracts() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"hello sfx").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg("base.rar")
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let status = std::process::Command::new(RAR_CLI)
        .args(["s", "--sfx-module"])
        .arg(sfx_stub())
        .arg("base.rar")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "s must convert with our stub");
    let sfx = dir.path().join(format!("base.{}", sfx_ext()));
    assert!(sfx.exists(), "the SFX archive must exist");

    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let mut command = std::process::Command::new(&sfx);
    command.current_dir(&out);
    let status = status_retrying_busy(&mut command);
    assert!(status.success(), "the SFX stub must self-extract");
    assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"hello sfx");
}

/// The bundled stub embeds the crate's container-signature constants in its
/// rodata, so the SFX bytes hold both magics *before* the real archive.
/// Detection must report the payload's family and offset (what `is_rar4_file`
/// and `rar s-` rely on), never a byte of the module.
#[test]
fn cli_sfx_family_follows_the_payload_not_the_stub() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"rar4 sfx").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma4", "-idq"])
        .arg("base.rar")
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let status = std::process::Command::new(RAR_CLI)
        .args(["s", "--sfx-module"])
        .arg(sfx_stub())
        .arg("base.rar")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "s must convert with our stub");

    let bytes = std::fs::read(dir.path().join(format!("base.{}", sfx_ext()))).unwrap();
    let (family, offset) =
        rar_rs::detect::find_archive_start(&bytes, rar_rs::detect::SFX_SCAN_LIMIT)
            .expect("the embedded payload must be detected");
    assert_eq!(family, rar_rs::detect::ArchiveFamily::Rar15To40);
    assert!(offset > 0, "the module prefix must be skipped");
    assert_eq!(Some(offset), rar_rs::sfx_offset_of(&bytes));
}

/// `-sfx` renames the first volume to the stub name. A queued `-z` comment must
/// land on that final `.exe`, not the `.rar` that no longer exists.
#[test]
fn cli_create_sfx_keeps_archive_comment() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"payload").unwrap();
    std::fs::write(dir.path().join("c.txt"), b"hello-comment").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-sfx", "-zc.txt", "-idq"])
        .env("RAR_SFX_STUB", sfx_stub())
        .arg("cm.rar")
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "-sfx with a comment must succeed");
    let sfx = dir.path().join(format!("cm.{}", sfx_ext()));
    assert!(sfx.exists(), "the SFX archive must exist");
    let mut reader = rar_rs::ArchiveReader::open(&sfx).unwrap();
    assert_eq!(
        reader.comment().unwrap().as_deref(),
        Some(&b"hello-comment"[..])
    );
}

/// `s` converts one standalone archive; a volume set would be half-converted
/// (only volume 1 wrapped), so it is refused in favour of `a -sfx`.
#[test]
fn cli_sfx_convert_rejects_a_volume_set() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("big.bin"), pseudo_random_bytes(80_000, 7)).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-v16k", "-idq", "set.rar", "big.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(
        dir.path().join("set.part2.rar").exists(),
        "precondition: a set"
    );

    let out = std::process::Command::new(RAR_CLI)
        .args(["s", "-idq", "set.part1.rar"])
        .env("RAR_SFX_STUB", sfx_stub())
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(!out.status.success(), "s must refuse a volume set");
    assert!(
        !dir.path().join(format!("set.part1.{}", sfx_ext())).exists(),
        "no SFX may be written for a set"
    );
}

/// The bundled stub mirrors WinRAR's console SFX: an archive password can be
/// set with `-p<pwd>` or typed at the no-echo prompt, and closing stdin at the
/// prompt aborts with WinRAR's exit 12.
#[test]
fn cli_sfx_stub_handles_encrypted_archives() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("s.txt"), b"secret payload").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-sfx", "-ppw", "-idq"])
        .env("RAR_SFX_STUB", sfx_stub())
        .arg("enc.rar")
        .arg("s.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let sfx = dir.path().join(format!("enc.{}", sfx_ext()));

    // `-p<pwd>` answers without prompting.
    let flag = dir.path().join("flag");
    std::fs::create_dir(&flag).unwrap();
    let status = std::process::Command::new(&sfx)
        .arg("-ppw")
        .current_dir(&flag)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        std::fs::read(flag.join("s.txt")).unwrap(),
        b"secret payload"
    );

    // Typed at the prompt.
    std::fs::write(dir.path().join("pw.txt"), b"pw\n").unwrap();
    let typed = dir.path().join("typed");
    std::fs::create_dir(&typed).unwrap();
    let status = std::process::Command::new(&sfx)
        .current_dir(&typed)
        .stdin(std::process::Stdio::from(
            std::fs::File::open(dir.path().join("pw.txt")).unwrap(),
        ))
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        std::fs::read(typed.join("s.txt")).unwrap(),
        b"secret payload"
    );

    // EOF at the prompt aborts (exit 12) and writes nothing.
    let empty = dir.path().join("empty.txt");
    std::fs::write(&empty, b"").unwrap();
    let aborted = dir.path().join("aborted");
    std::fs::create_dir(&aborted).unwrap();
    let status = std::process::Command::new(&sfx)
        .current_dir(&aborted)
        .stdin(std::process::Stdio::from(
            std::fs::File::open(&empty).unwrap(),
        ))
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(12));
    assert!(!aborted.join("s.txt").exists());
}

/// `-t` verifies, `-v` lists the members and `-?` prints the help.
#[test]
fn cli_sfx_stub_test_list_and_help() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"payload").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-sfx", "-idq"])
        .env("RAR_SFX_STUB", sfx_stub())
        .arg("plain.rar")
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let sfx = dir.path().join(format!("plain.{}", sfx_ext()));

    let test = std::process::Command::new(&sfx)
        .arg("-t")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(test.status.success());
    assert!(String::from_utf8_lossy(&test.stdout).contains("All OK"));

    let list = std::process::Command::new(&sfx)
        .arg("-v")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(list.status.success());
    let listed = String::from_utf8_lossy(&list.stdout);
    assert!(
        listed.contains("a.txt"),
        "listing should name the member: {listed}"
    );

    let help = std::process::Command::new(&sfx)
        .arg("-?")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("-x"));
}

/// An existing destination is asked about (`Yes`/`No`/...); `-o+`/`-o-` skip the
/// question, and `Q`/EOF at the prompt aborts with exit 12.
#[test]
fn cli_sfx_stub_overwrite_prompt() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"new payload").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-sfx", "-idq"])
        .env("RAR_SFX_STUB", sfx_stub())
        .arg("plain.rar")
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let sfx = dir.path().join(format!("plain.{}", sfx_ext()));

    let case = |name: &str, answer: Option<&str>, extra: &[&str]| {
        let out = dir.path().join(name);
        std::fs::create_dir(&out).unwrap();
        std::fs::write(out.join("a.txt"), b"OLD").unwrap();
        let mut command = std::process::Command::new(&sfx);
        command.args(extra).current_dir(&out);
        match answer {
            Some(answer) => {
                let path = dir.path().join(format!("{name}.in"));
                std::fs::write(&path, answer).unwrap();
                command.stdin(std::process::Stdio::from(
                    std::fs::File::open(path).unwrap(),
                ));
            }
            None => {
                command.stdin(std::process::Stdio::null());
            }
        }
        let status = command.status().unwrap();
        (status.code(), std::fs::read(out.join("a.txt")).unwrap())
    };

    assert_eq!(
        case("yes", Some("y\n"), &[]),
        (Some(0), b"new payload".to_vec())
    );
    assert_eq!(case("no", Some("n\n"), &[]), (Some(0), b"OLD".to_vec()));
    assert_eq!(case("eof", None, &[]), (Some(12), b"OLD".to_vec()));
    assert_eq!(
        case("oplus", Some("n\n"), &["-o+"]),
        (Some(0), b"new payload".to_vec())
    );
    assert_eq!(
        case("ominus", Some("y\n"), &["-o-"]),
        (Some(0), b"OLD".to_vec())
    );
}

/// `unrar x -ep` (and the `--flat` spelling) extracts basenames without the
/// stored tree, like the `e` command; the non-flat `x` keeps the tree.
#[test]
fn cli_unrar_x_flat_flag_extracts_basenames() {
    let dir = make_temp_dir();
    std::fs::create_dir_all(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub/a.txt"), b"payload").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "flat.rar", "sub/a.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let nested = dir.path().join("nested");
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-idq", "flat.rar", "--dest"])
        .arg(&nested)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(nested.join("sub/a.txt").exists());

    let flat = dir.path().join("flat");
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-ep", "-idq", "flat.rar", "--dest"])
        .arg(&flat)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read(flat.join("a.txt")).unwrap(), b"payload");
    assert!(!flat.join("sub").exists(), "-ep must drop the stored tree");
}

/// `--max-unpacked` / `--max-total-unpacked`: opt-in ceilings on the bytes a
/// disk extraction may write. Without them extraction is unbounded, matching
/// WinRAR/UnRAR; with them an oversized member (or run) fails with the limit
/// exit code instead of filling the disk, which is the CLI's only guard
/// against a decompression bomb. Both binaries accept the switches, and a
/// per-member cap larger than the total cap is a usage error rather than a
/// silent no-op.
#[test]
fn cli_extract_size_guards_bound_disk_growth() {
    let dir = make_temp_dir();
    let payload = "x".repeat(4096);
    std::fs::write(dir.path().join("a.txt"), &payload).unwrap();
    std::fs::write(dir.path().join("b.txt"), &payload).unwrap();
    let archive = dir.path().join("guarded.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .args(["a.txt", "b.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "archive creation must succeed");

    // Per-member cap below the member size: exit 8 (limit), nothing written.
    let rejected = dir.path().join("per-file-rejected");
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "--max-unpacked", "1k", "-idq"])
        .arg(&archive)
        .arg("--dest")
        .arg(&rejected)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(
        status.code(),
        Some(8),
        "an over-cap member must fail with the limit exit code"
    );
    assert!(
        !rejected.join("a.txt").exists(),
        "a rejected member must not be left on disk"
    );

    // A cap above the member size extracts normally.
    let ok = dir.path().join("per-file-ok");
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "--max-unpacked", "8k", "-idq"])
        .arg(&archive)
        .arg("--dest")
        .arg(&ok)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "a generous cap must not block extraction");
    assert_eq!(std::fs::read(ok.join("a.txt")).unwrap(), payload.as_bytes());

    // Total cap: each member fits on its own, the pair does not.
    let total = dir.path().join("total-rejected");
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "--max-total-unpacked", "6k", "-idq"])
        .arg(&archive)
        .arg("--dest")
        .arg(&total)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(
        status.code(),
        Some(8),
        "the whole-run cap must be enforced too"
    );

    // `unrar` accepts the same switches (same `ExtractRequest` owner).
    let unrar_out = dir.path().join("unrar-rejected");
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["x", "--max-unpacked", "1k", "-idq"])
        .arg(&archive)
        .arg("--dest")
        .arg(&unrar_out)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(
        status.code(),
        Some(8),
        "unrar must honor --max-unpacked as well"
    );

    // A per-member cap larger than the total cap is a usage error (exit 2).
    let status = std::process::Command::new(RAR_CLI)
        .args([
            "x",
            "--max-unpacked",
            "2g",
            "--max-total-unpacked",
            "1g",
            "-idq",
        ])
        .arg(&archive)
        .arg("--dest")
        .arg(dir.path().join("bad-limits"))
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(
        status.code(),
        Some(2),
        "an inconsistent pair of caps must be rejected up front"
    );
}
