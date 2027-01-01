//! Extraction destinations, overwrite policy and password handling.

use crate::support::{RAR_CLI, UNRAR_CLI, make_temp_dir, set_mtime, set_mtime_ago};

/// `-ad1` puts each archive into its own directory next to the archive;
/// `-ad2` extracts straight into the archive's directory. Both ignore the
/// destination parameter.
#[test]
fn cli_ad1_ad2_pick_the_archive_directory() {
    let dir = make_temp_dir();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub").join("g.txt"), b"g").unwrap();
    let archive = dir.path().join("sub").join("a.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("sub/g.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    for (mode, expected) in [
        (
            "-ad",
            dir.path().join("out").join("a").join("sub").join("g.txt"),
        ),
        (
            "-ad1",
            dir.path().join("sub").join("a").join("sub").join("g.txt"),
        ),
        ("-ad2", dir.path().join("sub").join("sub").join("g.txt")),
    ] {
        let out = dir.path().join("out");
        let _ = std::fs::remove_dir_all(&out);
        let status = std::process::Command::new(RAR_CLI)
            .args(["x", mode, "-idq", "--dest"])
            .arg(&out)
            .arg(&archive)
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{mode} extraction");
        assert!(expected.exists(), "{mode}: expected {}", expected.display());
        let _ = std::fs::remove_file(&expected);
    }
}

/// Overwrite policy: with no `-y`/`-o±` (no interactive prompt) extraction
/// skips existing files, `-y`/`-o+` overwrite and `-o-` skips, matching
/// WinRAR's non-interactive outcomes.
#[test]
fn cli_extract_overwrite_defaults_to_skip() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"new").unwrap();
    let archive = dir.path().join("ow.rar");
    assert!(
        std::process::Command::new(RAR_CLI)
            .args(["a", "-idq"])
            .arg(&archive)
            .arg("f.txt")
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let out_file = out.join("f.txt");

    for (label, extra, expected, code) in [
        ("default", vec!["-idq"], "old", 10),
        ("-y", vec!["-y", "-idq"], "new", 0),
        ("-o+", vec!["-o+", "-idq"], "new", 0),
        // `-o-` skipping every member is "No files to extract" (10), like
        // official UnRAR 6.23/7.30.
        ("-o-", vec!["-o-", "-idq"], "old", 10),
    ] {
        std::fs::write(&out_file, b"old").unwrap();
        let mut command = std::process::Command::new(UNRAR_CLI);
        command.args(["x"]).args(&extra).arg(&archive);
        command.arg("--dest").arg(&out);
        // Detach stdin: this exercises the non-interactive overwrite default
        // (skip), so the child must not inherit a terminal and block on the
        // interactive prompt when the suite runs from a console.
        command.stdin(std::process::Stdio::null());
        let status = command.current_dir(dir.path()).status().unwrap();
        assert_eq!(
            status.code(),
            Some(code),
            "{label}: exit code parity with official UnRAR"
        );
        assert_eq!(
            std::fs::read(&out_file).unwrap(),
            expected.as_bytes(),
            "{label}"
        );
    }
}

/// Exit-code parity for the two ways a run can write nothing: an explicit
/// `-o-` and `-f`/`-u` narrowing the set down to nothing. Measured on 6.23
/// and 7.30: `Rar.exe x -o-`, `UnRAR.exe x -o-` and `x -f`/`x -u` all report
/// `No files to extract` (exit 10) once every selected member is skipped.
#[test]
fn cli_all_skipped_exit_codes_match_the_official_tools() {
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.txt"), b"new-a\n").unwrap();
    std::fs::write(src.join("b.txt"), b"new-b\n").unwrap();
    let archive = dir.path().join("code.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma5", "-m0", "-r", "-idq"])
        .arg(&archive)
        .arg("src")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "create the fixture archive");

    // `mode` is the timestamp shape copied into the destination before the
    // run: `older` leaves everything in place under -f/-u, `newer` makes the
    // destinations skip themselves.
    for (binary_index, binary) in [RAR_CLI, UNRAR_CLI].into_iter().enumerate() {
        for (mode, flags, expected) in [
            ("older", vec!["-o-", "-idq"], 10),
            ("older", vec!["-f", "-idq"], 0),
            ("older", vec!["-u", "-idq"], 0),
            ("newer", vec!["-o-", "-idq"], 10),
            ("newer", vec!["-f", "-idq"], 10),
            ("newer", vec!["-u", "-idq"], 10),
        ] {
            let out = dir.path().join(format!(
                "out-{binary_index}-{mode}-{}",
                flags[0].trim_start_matches('-')
            ));
            std::fs::create_dir_all(out.join("src")).unwrap();
            for name in ["a.txt", "b.txt"] {
                std::fs::write(out.join("src").join(name), b"local\n").unwrap();
            }
            // `older` predates the archive members (so `-f`/`-u` replace them
            // and something is written), `newer` postdates them (so every
            // destination skips itself and nothing is written).
            for name in ["a.txt", "b.txt"] {
                let path = out.join("src").join(name);
                if mode == "older" {
                    set_mtime_ago(&path, 86_400);
                } else {
                    let soon = std::time::SystemTime::now() + std::time::Duration::from_secs(600);
                    let since = soon
                        .duration_since(std::time::UNIX_EPOCH)
                        .expect("the host clock is after the epoch");
                    set_mtime(&path, since);
                }
            }
            let status = std::process::Command::new(binary)
                .arg("x")
                .args(&flags)
                .arg(&archive)
                .arg("--dest")
                .arg(&out)
                .current_dir(dir.path())
                .status()
                .unwrap();
            assert_eq!(
                status.code(),
                Some(expected),
                "{binary} {mode} {flags:?}: exit code parity with the official tools"
            );
        }
    }
}

/// `-mes` skips encrypted members instead of failing. A mixed archive cannot
/// be produced through the CLI (the password is archive-wide), so this checks
/// the two observable ends: all-encrypted is "No files to extract" (10), and
/// an unencrypted archive is untouched.
#[test]
fn mes_skips_encrypted_members_on_extract_and_test() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("e.txt"), b"encrypted").unwrap();
    std::fs::write(dir.path().join("p.txt"), b"plain").unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&["a", "-y", "-idq", "-psecret", "enc.rar", "e.txt"]);
    assert!(out.status.success(), "{out:?}");
    let out = run(&["a", "-y", "-idq", "plain.rar", "p.txt"]);
    assert!(out.status.success(), "{out:?}");

    let out = run(&["x", "-mes", "-y", "enc.rar", "out/"]);
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("No files to extract"),
        "{out:?}"
    );
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("encrypted"),
        "{out:?}"
    );

    let out = run(&["t", "-mes", "-y", "enc.rar"]);
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("No files to extract"),
        "{out:?}"
    );

    // Without `-mes` the missing password stays fatal (exit 12).
    let out = run(&["x", "-y", "enc.rar", "out2/"]);
    assert_eq!(out.status.code(), Some(12), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("encrypted"),
        "{out:?}"
    );

    let out = run(&["x", "-mes", "-y", "plain.rar", "out3/"]);
    assert!(out.status.success(), "{out:?}");
    assert!(dir.path().join("out3/p.txt").is_file());
}

/// `-si` feeds the archive itself through stdin; the ARCHIVE argument is only
/// a label for messages.
#[test]
fn stdin_archive_extracts_and_tests() {
    use std::process::Stdio;

    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"alpha").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"beta").unwrap();
    let out = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-y", "-idq", "s.rar", "a.txt", "b.txt"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let bytes = std::fs::read(dir.path().join("s.rar")).unwrap();

    use std::io::Write;
    let piped = |program: &str, args: &[&str]| {
        let mut child = std::process::Command::new(program)
            .current_dir(dir.path())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&bytes).unwrap();
        child.wait_with_output().unwrap()
    };

    let out = piped(RAR_CLI, &["x", "-si", "-y", "dummy.rar", "from-stdin/"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        std::fs::read(dir.path().join("from-stdin").join("a.txt")).unwrap(),
        b"alpha"
    );
    assert_eq!(
        std::fs::read(dir.path().join("from-stdin").join("b.txt")).unwrap(),
        b"beta"
    );

    let out = piped(RAR_CLI, &["t", "-si", "-y", "dummy.rar"]);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Testing archive dummy.rar"), "{stdout}");
    assert!(stdout.contains("All OK"), "{stdout}");

    let out = piped(UNRAR_CLI, &["x", "-si", "-y", "dummy.rar", "unrar-src/"]);
    assert!(out.status.success(), "{out:?}");
    assert!(dir.path().join("unrar-src").join("b.txt").is_file());
}

#[test]
fn existing_directory_without_separator_is_the_destination() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    std::fs::create_dir(dir.path().join("dest")).unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    assert!(run(&["a", "-idq", "-y", "d.rar", "a.txt"]).status.success());
    let out = run(&["x", "-idq", "-y", "d.rar", "dest"]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        dir.path().join("dest/a.txt").exists(),
        "extracted into dest"
    );
    // A name that is not on disk stays a member mask, and a miss is exit 10.
    let out = run(&["x", "-idq", "-y", "d.rar", "gone"]);
    assert_eq!(out.status.code(), Some(10), "{out:?}");
}

#[test]
fn wrong_password_names_each_member_like_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("e1.bin"), vec![1u8; 300]).unwrap();
    std::fs::write(dir.path().join("e2.bin"), vec![2u8; 300]).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args([
            "a", "-idq", "-pSecret", "-m0", "enc.rar", "e1.bin", "e2.bin",
        ])
        .status()
        .unwrap();
    assert!(status.success(), "create: {status:?}");

    for command in ["t", "x", "e"] {
        let output = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args([command, "-idq", "-pbad", "enc.rar"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(11), "{command}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
        assert!(
            stderr.contains("Incorrect password for e1.bin")
                && stderr.contains("Incorrect password for e2.bin"),
            "{command}: {stderr:?}"
        );
        assert!(!stderr.contains("checksum error"), "{command}: {stderr:?}");
    }

    let masked = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["x", "-idq", "-pbad", "enc.rar", "e2.bin"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&masked.stderr);
    assert!(
        stderr.contains("Incorrect password for e2.bin"),
        "{stderr:?}"
    );
    assert!(!stderr.contains("e1.bin"), "{stderr:?}");
}

/// Without a console and without `-y`/`-o+`, an existing destination is
/// skipped (and the run reports it as "nothing extracted", exit 10). It used
/// to be replaced silently, which no script asked for; official asks and dies
/// on the unanswerable read instead.
#[test]
fn extracting_without_a_console_skips_an_existing_file() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"from-archive\n").unwrap();
    let archive = dir.path().join("s.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let dest = dir.path().join("out");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("a.txt"), b"existing\n").unwrap();
    let run = |extra: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .arg("x")
            .args(extra)
            .arg(&archive)
            .current_dir(&dest)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    };
    let skipped = run(&[]);
    assert_eq!(skipped.status.code(), Some(10));
    assert_eq!(
        std::fs::read(dest.join("a.txt")).unwrap(),
        b"existing\n",
        "the file must stay untouched"
    );
    let replaced = run(&["-o+"]);
    assert_eq!(replaced.status.code(), Some(0));
    assert_eq!(
        std::fs::read(dest.join("a.txt")).unwrap(),
        b"from-archive\n"
    );
}
