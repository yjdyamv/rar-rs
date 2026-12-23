use crate::support::{RAR_CLI, cli_names, make_temp_dir, make_tree};
#[test]
fn cli_path_switches_and_filters() {
    let dir = make_temp_dir();
    make_tree(dir.path());
    let cases: Vec<(Vec<&str>, Vec<&str>)> = vec![
        // (switches, expected members)
        (
            vec![],
            vec!["f1.txt", "f2.tmp", "sub", "sub/f3.txt", "sub/f4.bin"],
        ),
        (vec!["-ep"], vec!["f1.txt", "f2.tmp", "f3.txt", "f4.bin"]),
        (
            vec!["-x*.tmp"],
            vec!["f1.txt", "sub", "sub/f3.txt", "sub/f4.bin"],
        ),
        (vec!["-n*.txt"], vec!["f1.txt", "sub/f3.txt"]),
        // Include masks take part for directory entries too: `-n*` keeps the
        // tree WinRAR keeps, `-ns*` matches the `sub` directory basename and
        // nothing under it (measured against 6.23).
        (
            vec!["-n*"],
            vec!["f1.txt", "f2.tmp", "sub", "sub/f3.txt", "sub/f4.bin"],
        ),
        (vec!["-ns*"], vec!["sub"]),
        (vec!["-n*f1.txt"], vec!["f1.txt"]),
        (vec!["-xsub/*"], vec!["f1.txt", "f2.tmp", "sub"]),
        (vec!["-xsub"], vec!["f1.txt", "f2.tmp"]),
        (
            vec!["-appre/fix"],
            vec![
                "pre/fix/f1.txt",
                "pre/fix/f2.tmp",
                "pre/fix/sub",
                "pre/fix/sub/f3.txt",
                "pre/fix/sub/f4.bin",
            ],
        ),
        (
            vec!["-x*.bin"],
            vec!["f1.txt", "f2.tmp", "sub", "sub/f3.txt"],
        ),
    ];
    for (switches, expected) in cases {
        let archive = dir.path().join("t.rar");
        let mut cmd = std::process::Command::new(RAR_CLI);
        cmd.arg("a").arg(&archive);
        for sw in &switches {
            cmd.arg(sw);
        }
        cmd.arg("f1.txt").arg("f2.tmp").arg("sub");
        cmd.current_dir(dir.path());
        let status = cmd.status().unwrap();
        assert!(status.success(), "cli failed for {switches:?}");
        let mut expected: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
        expected.sort();
        assert_eq!(cli_names(&archive), expected, "switches {switches:?}");
        std::fs::remove_file(&archive).unwrap();
    }
}

#[test]
fn cli_wildcard_args_and_ep1() {
    let dir = make_temp_dir();
    make_tree(dir.path());
    let archive = dir.path().join("w.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a"])
        .arg(&archive)
        .arg("sub/*")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&archive), ["sub/f3.txt", "sub/f4.bin"]);
    std::fs::remove_file(&archive).unwrap();

    let archive2 = dir.path().join("w2.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ep1"])
        .arg(&archive2)
        .arg("sub/*")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&archive2), ["f3.txt", "f4.bin"]);
    std::fs::remove_file(&archive2).unwrap();
}

/// The switch outputs must be readable by the official tools, and the
/// thread switch must be accepted (env-gated).
#[test]
fn official_validates_cli_switch_archives() {
    let unrar = match std::env::var_os("SA_OFFICIAL_UNRAR") {
        Some(p) => p,
        None => {
            assert!(
                std::env::var_os("SA_REQUIRE_OFFICIAL").is_none(),
                "official unrar interop binary is required (SA_REQUIRE_OFFICIAL is set): set \
                 SA_OFFICIAL_UNRAR"
            );
            eprintln!("SKIPPED (SA_OFFICIAL_UNRAR unset)");
            return;
        }
    };
    let dir = make_temp_dir();
    make_tree(dir.path());
    let archive = dir.path().join("sw.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-mt4", "-x*.tmp", "-appre/fix"])
        .arg(&archive)
        .arg("f1.txt")
        .arg("f2.tmp")
        .arg("sub")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        cli_names(&archive),
        [
            "pre/fix/f1.txt",
            "pre/fix/sub",
            "pre/fix/sub/f3.txt",
            "pre/fix/sub/f4.bin"
        ]
    );
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&archive)
        .status()
        .unwrap();
    assert!(status.success(), "unrar rejected the filtered archive");
}
// ── CLI -r- / -cl / -cu ─────────────────────────────────────────────────────

#[test]
fn cli_recursion_and_case_switches() {
    let dir = make_temp_dir();
    std::fs::create_dir_all(dir.path().join("rdir/sub")).unwrap();
    std::fs::write(dir.path().join("rdir/f1.txt"), b"a").unwrap();
    std::fs::write(dir.path().join("rdir/sub/f2.txt"), b"b").unwrap();
    std::fs::write(dir.path().join("MiXeD.TXT"), b"c").unwrap();

    // -r-: directory arguments store only the directory entry.
    let archive = dir.path().join("r.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-r-"])
        .arg(&archive)
        .arg("rdir")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&archive), ["rdir"]);
    std::fs::remove_file(&archive).unwrap();

    // -cl / -cu: name case conversion.
    let archive = dir.path().join("c.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-cl"])
        .arg(&archive)
        .arg("MiXeD.TXT")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&archive), ["mixed.txt"]);
    std::fs::remove_file(&archive).unwrap();

    let archive = dir.path().join("c2.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-cu"])
        .arg(&archive)
        .arg("MiXeD.TXT")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&archive), ["MIXED.TXT"]);
}

/// Absolute `-ta`/`-tb` filters must keep comparing pre-1970 timestamps as
/// negative Unix seconds instead of clamping them to the epoch.
#[test]
fn cli_time_filters_keep_pre_epoch_mtime() {
    use std::time::{Duration, UNIX_EPOCH};

    let dir = make_temp_dir();
    let old = dir.path().join("old.txt");
    let new = dir.path().join("new.txt");
    std::fs::write(&old, b"old").unwrap();
    std::fs::write(&new, b"new").unwrap();
    // 1960-01-01T00:00:00Z and 2020-01-01T00:00:00Z.
    std::fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(UNIX_EPOCH - Duration::from_secs(315_619_200))
        .unwrap();
    std::fs::File::options()
        .write(true)
        .open(&new)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(1_577_836_800))
        .unwrap();

    for (switch, expected) in [
        ("-ta19610101", vec!["new.txt"]),
        ("-tb19610101", vec!["old.txt"]),
        ("-ta19590101", vec!["new.txt", "old.txt"]),
        ("-tb19590101", vec![]),
    ] {
        let archive = dir.path().join("t.rar");
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", "-idq"])
            .arg(&archive)
            .arg(switch)
            .arg("old.txt")
            .arg("new.txt")
            .current_dir(dir.path())
            .status()
            .unwrap();
        if expected.is_empty() {
            assert_eq!(status.code(), Some(10), "rar failed for {switch}");
            assert!(
                !archive.exists(),
                "no files should be archived for {switch}"
            );
            continue;
        }
        assert!(status.success(), "rar failed for {switch}");
        assert_eq!(cli_names(&archive), expected, "switch {switch}");
        std::fs::remove_file(&archive).unwrap();
    }
}
