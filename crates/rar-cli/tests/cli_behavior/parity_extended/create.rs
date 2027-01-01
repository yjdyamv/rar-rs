//! Source selection, archive naming and stored paths.

use crate::support::{RAR_CLI, make_temp_dir};

#[test]
fn cli_mask_list_file_excludes_loaded_masks() {
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("keep.txt"), b"k").unwrap();
    std::fs::write(src.join("drop.tmp"), b"d").unwrap();
    std::fs::write(dir.path().join("masks.lst"), b"*.tmp\n").unwrap();

    let archive = dir.path().join("x.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(format!("-x@{}", dir.path().join("masks.lst").display()))
        .arg(&archive)
        .arg("src")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let names: Vec<String> = rar.entries().map(|e| e.name().to_string()).collect();
    assert!(names.iter().any(|n| n == "src/keep.txt"), "{names:?}");
    assert!(
        !names.iter().any(|n| n == "src/drop.tmp"),
        "mask list must exclude *.tmp: {names:?}"
    );
}

#[test]
fn cli_time_filter_after_only_adds_newer_files() {
    let dir = make_temp_dir();
    let old = dir.path().join("old.txt");
    let new = dir.path().join("new.txt");
    std::fs::write(&old, b"o").unwrap();
    std::fs::write(&new, b"n").unwrap();
    let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
    let times = std::fs::FileTimes::new().set_modified(past);
    std::fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_times(times)
        .unwrap();

    let archive = dir.path().join("ta.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ta20200101", "-idq"])
        .arg(&archive)
        .arg("old.txt")
        .arg("new.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let names: Vec<String> = rar.entries().map(|e| e.name().to_string()).collect();
    assert!(names.iter().any(|n| n == "new.txt"), "{names:?}");
    assert!(
        !names.iter().any(|n| n == "old.txt"),
        "-ta must drop older files: {names:?}"
    );
}

#[test]
fn cli_auto_name_inserts_date_stamp() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ag", "-idq"])
        .arg(dir.path().join("auto.rar"))
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    // The stamp (YYYYMMDDHHMMSS) is inserted before the extension.
    let created: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with("auto") && n.ends_with(".rar") && n.len() > "auto.rar".len()
        })
        .collect();
    assert_eq!(created.len(), 1, "one stamped archive expected");
    let name = created[0].file_name().to_string_lossy().into_owned();
    let stamp = &name["auto".len()..name.len() - ".rar".len()];
    assert_eq!(stamp.len(), 14, "stamp must be YYYYMMDDHHMMSS: {name}");
    assert!(stamp.chars().all(|c| c.is_ascii_digit()), "{name}");
}

#[test]
fn cli_full_paths_ep2_ep3() {
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("f.txt"), b"f").unwrap();

    let archive = dir.path().join("ep2.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ep2", "-idq"])
        .arg(&archive)
        .arg(src.join("f.txt"))
        .status()
        .unwrap();
    assert!(status.success());
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let names: Vec<String> = rar.entries().map(|e| e.name().to_string()).collect();
    assert_eq!(names.len(), 1, "{names:?}");
    let _stored = names[0].clone();
    #[cfg(windows)]
    assert!(
        !_stored.starts_with([
            'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M', 'N', 'O', 'P', 'Q',
            'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z'
        ]) || !_stored.contains(":/"),
        "-ep2 must drop the drive letter: {_stored}"
    );

    let archive3 = dir.path().join("ep3.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ep3", "-idq"])
        .arg(&archive3)
        .arg(src.join("f.txt"))
        .status()
        .unwrap();
    assert!(status.success());
    let rar = rar_rs::ArchiveReader::open(&archive3).unwrap();
    let _stored = rar.entries().next().unwrap().name().to_string();
    #[cfg(windows)]
    assert!(
        _stored.contains("_/") || _stored.contains("_/"),
        "-ep3 must keep the drive as X_: {_stored}"
    );
}

#[test]
fn cli_default_absolute_path_drops_the_drive() {
    // An absolute argument with the default switches must store the path
    // without its Windows drive (the official `rar a` does), not `C:/...`:
    // such a name could never be extracted safely.
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("f.txt"), b"f").unwrap();

    let archive = dir.path().join("abs.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg(src.join("f.txt"))
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let name = rar.entries().next().unwrap().name().to_string();
    assert!(!name.starts_with('/'), "no leading separator: {name}");
    assert!(name.ends_with("src/f.txt"), "keeps the path tail: {name}");
    #[cfg(windows)]
    {
        let starts_with_drive = name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && name.as_bytes().get(1) == Some(&b':');
        assert!(!starts_with_drive, "default must drop the drive: {name}");
        assert!(!name.contains(":/"), "no drive colon in {name}");
    }
}

#[test]
fn cli_r0_descends_wildcards_like_r() {
    // Official 7.23: `a -r0 r0src/*` stores `r0src\top.txt`, `r0src\sub` and
    // `r0src\sub\deep.txt` — for the `a` command `-r0` recurses exactly like
    // `-r` (measured: `-r0 *` and `-r0 d1/*` match at every depth).
    let dir = make_temp_dir();
    let src = dir.path().join("r0src");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("top.txt"), b"t").unwrap();
    std::fs::write(src.join("sub").join("deep.txt"), b"d").unwrap();

    let archive = dir.path().join("r0.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-r0", "-idq"])
        .arg(&archive)
        .arg("r0src/*")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let names: Vec<String> = rar.entries().map(|e| e.name().to_string()).collect();
    assert!(
        names.iter().any(|n| n == "r0src/top.txt"),
        "-r0 must match top-level files: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "r0src/sub/deep.txt"),
        "-r0 recurses like -r: {names:?}"
    );
}

/// `-w<p>` only names the directory RAR uses for temporary files (WinRAR
/// semantics); it must never change where the archive is written, and a
/// missing directory is ignored like WinRAR does.
#[test]
fn cli_work_dir_does_not_relocate_outputs() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"w").unwrap();
    std::fs::create_dir(dir.path().join("work")).unwrap();
    let archive = dir.path().join("w.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-wwork"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(
        archive.exists(),
        "archive must stay in the working directory"
    );
    assert!(!dir.path().join("work").join("w.rar").exists());

    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-wmissing-dir"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(
        status.success(),
        "a missing work directory is ignored, like WinRAR"
    );
}

/// Set a file's modification time to an absolute Unix second, so two runs
/// produce byte-identical headers.
fn set_absolute_mtime(path: &std::path::Path, secs: u64) {
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(time))
        .unwrap();
}

/// `rar m` creating an archive produces the same bytes as `rar a` (and so as
/// official WinRAR): quick-open is on and the main header's locator offset
/// fields use the input-total width, not the 5-byte default.
#[test]
fn cli_move_created_archive_matches_add() {
    let dir = make_temp_dir();
    let a_dir = dir.path().join("a");
    let m_dir = dir.path().join("m");
    std::fs::create_dir_all(&a_dir).unwrap();
    std::fs::create_dir_all(&m_dir).unwrap();
    let members: [(&str, &[u8]); 2] = [
        ("f.txt", b"hello world payload"),
        ("g.bin", b"GGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGG"),
    ];
    for (name, body) in members {
        std::fs::write(a_dir.join(name), body).unwrap();
        std::fs::write(m_dir.join(name), body).unwrap();
        set_absolute_mtime(&a_dir.join(name), 1_600_000_000);
        set_absolute_mtime(&m_dir.join(name), 1_600_000_000);
    }

    let a_archive = a_dir.join("out.rar");
    assert!(
        std::process::Command::new(RAR_CLI)
            .args(["a", "-m0", "-idq"])
            .arg(&a_archive)
            .args(["f.txt", "g.bin"])
            .current_dir(&a_dir)
            .status()
            .unwrap()
            .success()
    );
    let m_archive = m_dir.join("out.rar");
    assert!(
        std::process::Command::new(RAR_CLI)
            .args(["m", "-m0", "-idq"])
            .arg(&m_archive)
            .args(["f.txt", "g.bin"])
            .current_dir(&m_dir)
            .status()
            .unwrap()
            .success()
    );

    assert_eq!(
        std::fs::read(&a_archive).unwrap(),
        std::fs::read(&m_archive).unwrap(),
        "`m` must create the same archive as `a`"
    );
}

#[test]
fn unmatched_masks_report_no_files_without_an_error() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let make = |name: &str| {
        std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(["a", "-idq", "-m0", name, "a.txt"])
            .output()
            .unwrap()
    };
    assert!(make("m.rar").status.success());

    for command in ["t", "x"] {
        let out = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args([command, "m.rar", "nomatch"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(10), "{command}: {out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("No files to extract"),
            "{command}: {stdout}"
        );
        assert!(out.stderr.is_empty(), "{command}: {out:?}");
    }

    // `p` is a payload command: an unmatched selector stays silent.
    let out = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["p", "m.rar", "nomatch"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
}

/// Collecting sources moves a duplicate to its latest position, not just
/// dropping the repeat. The shared collector feeds `a`, `u`, and `f`; these
/// CLI checks lock the observable archive order for all three (`u` adds new
/// files, `f` rejects the in-place path on a RAR4 archive and appends).
#[test]
fn duplicate_explicit_and_directory_member_keeps_the_last_position() {
    let run = |dir: &std::path::Path, args: &[&str]| -> std::process::Output {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap()
    };
    let names = |output: &std::process::Output| -> Vec<String> {
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(|line| line.trim().replace('\\', "/"))
            .filter(|line| !line.is_empty())
            .collect()
    };

    // `a`
    let dir = make_temp_dir();
    std::fs::create_dir_all(dir.path().join("d")).unwrap();
    std::fs::write(dir.path().join("b.txt"), b"b").unwrap();
    std::fs::write(dir.path().join("d/f.txt"), b"f").unwrap();
    std::fs::write(dir.path().join("d/g.txt"), b"g").unwrap();
    let created = run(
        dir.path(),
        &[
            "a", "-idq", "-m0", "-ds", "dup.rar", "d/f.txt", "b.txt", "d",
        ],
    );
    assert!(created.status.success(), "{created:?}");
    let listed = run(dir.path(), &["lb", "dup.rar"]);
    assert_eq!(listed.status.code(), Some(0), "{listed:?}");
    assert_eq!(names(&listed), ["b.txt", "d/f.txt", "d/g.txt", "d"]);

    // `u` (fresh members appended to an existing archive)
    let dir = make_temp_dir();
    std::fs::create_dir_all(dir.path().join("d")).unwrap();
    std::fs::write(dir.path().join("old.txt"), b"old").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"b").unwrap();
    std::fs::write(dir.path().join("d/f.txt"), b"f").unwrap();
    std::fs::write(dir.path().join("d/g.txt"), b"g").unwrap();
    let created = run(dir.path(), &["a", "-idq", "-m0", "upd.rar", "old.txt"]);
    assert!(created.status.success(), "{created:?}");
    let updated = run(
        dir.path(),
        &[
            "u", "-idq", "-m0", "-ds", "upd.rar", "d/f.txt", "b.txt", "d",
        ],
    );
    assert!(updated.status.success(), "{updated:?}");
    let listed = run(dir.path(), &["lb", "upd.rar"]);
    assert_eq!(listed.status.code(), Some(0), "{listed:?}");
    assert_eq!(
        names(&listed),
        ["old.txt", "b.txt", "d/f.txt", "d/g.txt", "d"]
    );

    // `f` on a RAR4 archive: the replacement falls back to delete + append,
    // so the collected order is what ends up in the archive.
    let dir = make_temp_dir();
    std::fs::create_dir_all(dir.path().join("d")).unwrap();
    for name in ["b.txt", "d/f.txt", "d/g.txt"] {
        std::fs::write(dir.path().join(name), b"old").unwrap();
    }
    let created = run(
        dir.path(),
        &[
            "a", "-idq", "-ma4", "-m0", "-ds", "fres.rar", "b.txt", "d/f.txt", "d/g.txt",
        ],
    );
    assert!(created.status.success(), "{created:?}");
    let base = std::time::SystemTime::now();
    for (index, name) in ["b.txt", "d/f.txt", "d/g.txt"].into_iter().enumerate() {
        let path = dir.path().join(name);
        std::fs::write(&path, format!("new {index}")).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(base + std::time::Duration::from_secs(60 * (index as u64 + 2)))
            .unwrap();
    }
    let freshened = run(
        dir.path(),
        &[
            "f", "-idq", "-ma4", "-m0", "-ds", "fres.rar", "d/f.txt", "b.txt", "d",
        ],
    );
    assert!(freshened.status.success(), "{freshened:?}");
    let listed = run(dir.path(), &["lb", "fres.rar"]);
    assert_eq!(listed.status.code(), Some(0), "{listed:?}");
    assert_eq!(names(&listed), ["b.txt", "d/f.txt", "d/g.txt"]);
}

/// `-ap` is stored the way official stores it: separators collapsed to `\`,
/// leading/trailing ones dropped, and a drive colon mapped to `_` (Windows
/// cannot address `C:\win\a.txt` as a name, so it must not go into the
/// archive verbatim). `..` stays, as official keeps it; extraction clamps it.
#[test]
fn archive_path_prefix_is_normalized_like_official() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"alpha\n").unwrap();
    let stored = |prefix: &str| {
        let archive = dir.path().join("p.rar");
        let _ = std::fs::remove_file(&archive);
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", "-idq", &format!("-ap{prefix}")])
            .arg(&archive)
            .arg("a.txt")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        let out = std::process::Command::new(RAR_CLI)
            .arg("lb")
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    // Official writes `\` on Windows and `/` on the Unix ports, and so do we:
    // the prefix is joined with the platform separator by the writer.
    let sep = std::path::MAIN_SEPARATOR;
    assert_eq!(stored("out\\"), format!("out{sep}a.txt"));
    assert_eq!(stored("..\\esc\\"), format!("..{sep}esc{sep}a.txt"));
    assert_eq!(stored("sub\\..\\"), format!("sub{sep}..{sep}a.txt"));
    #[cfg(windows)]
    assert_eq!(stored("C:\\win\\"), "C_\\win\\a.txt");
}
