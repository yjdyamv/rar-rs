//! Command tokens, switch forms and option validation.

use crate::support::{RAR_CLI, UNRAR_CLI, make_temp_dir};

/// `-htc` (the default CRC32 hash) is accepted on every command, like
/// WinRAR's parser.
#[test]
fn cli_htc_is_accepted_on_read_commands() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"h").unwrap();
    let archive = dir.path().join("h.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    for command in ["t", "l", "x"] {
        let mut probe = std::process::Command::new(RAR_CLI);
        probe.args([command, "-htc", "-idq"]).arg(&archive);
        if command == "x" {
            probe.arg("--dest").arg(dir.path().join("out"));
        }
        let status = probe.current_dir(dir.path()).status().unwrap();
        assert!(status.success(), "{command} -htc must be accepted");
    }
}

/// `-limt<sec>` is RAR-only: official UnRAR rejects it as an unknown option
/// (exit 7) while `rar` accepts the switch.
#[test]
fn cli_limt_is_rar_only() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"body").unwrap();
    let archive = dir.path().join("a.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let rar = std::process::Command::new(RAR_CLI)
        .args(["l", "-limt60", "-idq"])
        .arg(&archive)
        .status()
        .unwrap();
    assert!(rar.success(), "rar must accept -limt");

    let unrar = std::process::Command::new(UNRAR_CLI)
        .args(["l", "-limt60", "-idq"])
        .arg(&archive)
        .status()
        .unwrap();
    assert_eq!(
        unrar.code(),
        Some(7),
        "unrar must reject -limt like the official binary"
    );
}

/// WinRAR accepts the reset modes both bare (`-se`) and as `-s=e`, and the
/// switch is tolerated on read commands.
#[test]
fn cli_solid_reset_alias_forms() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("x1.txt"), b"solid ".repeat(400)).unwrap();
    std::fs::write(dir.path().join("x2.bin"), b"binary ".repeat(400)).unwrap();

    let a = dir.path().join("alias-a.rar");
    let b = dir.path().join("alias-b.rar");
    for (archive, flag) in [(&a, "-s=e"), (&b, "-se")] {
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", flag, "-m5", "-idq"])
            .arg(archive)
            .arg("x1.txt")
            .arg("x2.bin")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{flag} must be accepted");
    }
    assert_eq!(
        std::fs::read(&a).unwrap(),
        std::fs::read(&b).unwrap(),
        "-s=e and -se must select the same reset mode"
    );

    let listing = std::process::Command::new(RAR_CLI)
        .args(["l", "-se"])
        .arg(&a)
        .output()
        .unwrap();
    assert!(listing.status.success(), "read commands accept -se");

    let rejected = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma4", "-s=v", "-m0", "-idq"])
        .arg(dir.path().join("reject.rar"))
        .arg("x1.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(
        !rejected.success(),
        "-ma4 -s=v must be rejected (unrepresentable reset)"
    );
}

/// WinRAR's inline command tokens and stdin mask lists: `rr<N>`, `s<module>`,
/// bare `-rv`, `-x@`, and a combined `-ts` spec must all be accepted rather
/// than rejected as unknown commands or values.
#[test]
fn inline_tokens_and_stdin_masks() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("keep.txt"), b"keep\n").unwrap();
    std::fs::write(dir.path().join("big.bin"), vec![3u8; 20_000]).unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };

    let status = run(&["a", "-y", "-idq", "p0.rar", "big.bin"]).status;
    assert!(status.success());
    // `rr5%`: strength embedded in the command token.
    let out = run(&["rr5%", "p0.rar"]);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Recovery record 5%"), "{stdout:?}");

    // `-x@`: masks come from stdin, one per line.
    let mut child = std::process::Command::new(RAR_CLI)
        .args(["a", "-y", "-idq", "-x@", "x.rar", "big.bin", "keep.txt"])
        .current_dir(dir.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child.stdin.take().unwrap().write_all(b"*.bin\n").unwrap();
    assert!(child.wait().unwrap().success());
    let listing = run(&["l", "x.rar"]);
    assert!(listing.status.success(), "{listing:?}");
    let listing = String::from_utf8_lossy(&listing.stdout);
    assert!(listing.contains("keep.txt"), "{listing:?}");
    assert!(!listing.contains("big.bin"), "{listing:?}");

    // `s<module>`: the module name is part of the command token.
    super::write_fixture_file(dir.path().join("stub.sfx"), b"MZSTUB");
    let out = run(&["sstub.sfx", "p0.rar"]);
    assert!(out.status.success(), "{out:?}");
    let sfx = dir
        .path()
        .join(format!("p0.{}", if cfg!(windows) { "exe" } else { "sfx" }));
    let bytes = std::fs::read(&sfx).unwrap();
    assert!(bytes.starts_with(b"MZSTUB"), "module not prepended");

    // Bare `-rv` asks for the 10% default while creating the volume set.
    let out = run(&["a", "-y", "-idq", "-m0", "-v8k", "-rv", "v.rar", "big.bin"]);
    assert!(out.status.success(), "{out:?}");
    let revs = std::fs::read_dir(dir.path())
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".rev")
        })
        .count();
    assert!(
        revs > 0,
        "bare -rv must create recovery volumes: {out:?} {:?}",
        std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<Vec<_>>()
    );

    // Combined `-ts` kinds: `m1c1p` parses instead of failing.
    let out = run(&["a", "-y", "-idq", "-tsm1c1p", "ts.rar", "keep.txt"]);
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn charset_switch_decodes_lists_encodes_messages_and_comments() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"b").unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    let run_in = |args: &[&str], stdin: &[u8]| {
        use std::io::Write;
        let mut child = std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.as_mut().unwrap().write_all(stdin).unwrap();
        drop(child.stdin.take());
        child.wait_with_output().unwrap()
    };

    assert!(run(&["a", "-idq", "-y", "s.rar", "a.txt"]).status.success());

    // `-scul` reads `@` (stdin) as UTF-16LE even without a BOM.
    let mut list = Vec::new();
    for unit in "a.txt\r\n".encode_utf16() {
        list.extend_from_slice(&unit.to_le_bytes());
    }
    let out = run_in(&["l", "-scul", "s.rar", "@"], &list);
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("a.txt"),
        "{out:?}"
    );

    // `c -scuc`: the comment file is UTF-16LE with a BOM, like WinRAR.
    let mut bom = vec![0xFF, 0xFE];
    for unit in "hi\n".encode_utf16() {
        bom.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::write(dir.path().join("c.txt"), &bom).unwrap();
    let out = run(&["c", "-scuc", "-zc.txt", "s.rar"]);
    assert!(out.status.success(), "{out:?}");

    // `cw -scuc`: UTF-16LE with a BOM in the written file.
    let out = run(&["cw", "-scuc", "s.rar", "outu.txt"]);
    assert!(out.status.success(), "{out:?}");
    let written = std::fs::read(dir.path().join("outu.txt")).unwrap();
    assert_eq!(&written[..2], &[0xFF, 0xFE], "{written:?}");
    let text = String::from_utf16_lossy(
        &written[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect::<Vec<_>>(),
    );
    assert_eq!(text, "hi\n");

    // `lb -scur`: redirected messages become UTF-16LE without a BOM. The
    // object is Windows-only, so other hosts keep the native encoding.
    let out = run(&["lb", "-scur", "s.rar"]);
    assert!(out.status.success(), "{out:?}");
    if cfg!(windows) {
        assert_eq!(&out.stdout[..4], b"a\0.\0", "{:?}", out.stdout);
    } else {
        assert_eq!(out.stdout, b"a.txt\n", "{:?}", out.stdout);
    }

    // A bad or missing charset is rejected with exit 7.
    assert_eq!(run(&["l", "-scx", "s.rar"]).status.code(), Some(7));
    assert_eq!(run(&["l", "-sc", "s.rar"]).status.code(), Some(7));
}

#[test]
fn priority_switch_applies_and_rejects_out_of_range_values() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    let out = run(&["a", "-idq", "-y", "-ri1:10", "p.rar", "a.txt"]);
    assert!(out.status.success(), "{out:?}");
    let out = run(&["a", "-idq", "-y", "-ri16", "p.rar", "a.txt"]);
    assert_eq!(out.status.code(), Some(7), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("priority"));
    let out = run(&["a", "-idq", "-y", "-ri1:2000", "p.rar", "a.txt"]);
    assert_eq!(out.status.code(), Some(7), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("sleep"));
}
