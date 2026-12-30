//! WinRAR argument-order parity: switches before the command, repeated
//! switches (last wins) and configuration-source default insertion.

use crate::support::{RAR_CLI, UNRAR_CLI, make_temp_dir};

/// A sign or stray character in a date/period filter is rejected instead of
/// being silently dropped (`-ta-2020` must not mean the year 2020). Valid
/// forms still work.
#[test]
fn cli_negative_and_stray_filter_values_are_rejected() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    for sw in ["-ta-2020", "-tb-2020", "-tk-2020", "-tn-5d", "-to-5d"] {
        let out = std::process::Command::new(RAR_CLI)
            .args(["a", sw, "-idq"])
            .arg(dir.path().join("rejected.rar"))
            .arg(dir.path().join("f.txt"))
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(!out.status.success(), "{sw} must be rejected");
    }
    for sw in ["-ta2020-01-01", "-tn30d"] {
        let out = std::process::Command::new(RAR_CLI)
            .args(["a", sw, "-idq"])
            .arg(dir.path().join("accepted.rar"))
            .arg(dir.path().join("f.txt"))
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{sw} must be accepted: {out:?}");
    }
}

/// Hostile / malformed values for the numeric and time-filter switches must be
/// rejected cleanly: a real exit code (never a signal/abort) and no panic, and
/// the negative forms specifically must not be read as valid input.
#[test]
fn cli_hostile_switch_values_exit_cleanly() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    let cases = [
        "-mt-1",
        "-mt0",
        "-mt",
        "-mt1.5",
        "-mt99999999999999999999",
        "-m-1",
        "-m6",
        "-m9",
        "-v-1",
        "-v1x",
        "-v99999999999999999999",
        "-sl-1",
        "-sm-1",
        "-rr-1",
        "-rv-1",
        "-ta-2020",
        "-tb-2020",
        "-tk-2020",
        "-tn-1d",
        "-to-1d",
        "-tnabc",
        "-ta1.5",
        "-md-1",
        "-mdabc",
        "-ma-1",
    ];
    for sw in cases {
        let out = std::process::Command::new(RAR_CLI)
            .args(["a", sw, "-idq"])
            .arg(dir.path().join("h.rar"))
            .arg(dir.path().join("f.txt"))
            .current_dir(dir.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.code().is_some(), "{sw} crashed: {out:?}");
        assert!(
            !stderr.contains("panicked") && !stderr.contains("RUST_BACKTRACE"),
            "{sw} panicked: {stderr}"
        );
        // `-mdx` is an extraction-only dictionary cap; WinRAR ignores it on a
        // create, so it is the one value that may be accepted here.
        assert!(!out.status.success(), "{sw} must be rejected");
    }

    // `-v0` means "no volume split" in WinRAR, so it must succeed and leave a
    // single archive.
    let out = std::process::Command::new(RAR_CLI)
        .args(["a", "-v0", "-idq"])
        .arg(dir.path().join("v0.rar"))
        .arg(dir.path().join("f.txt"))
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "-v0: {out:?}");
    assert!(dir.path().join("v0.rar").exists());

    // Extraction-only switches are ignored on `a` (like WinRAR) but parsed on
    // `x`, where a hostile value must still be rejected cleanly.
    let archive = dir.path().join("base.rar");
    std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg(dir.path().join("f.txt"))
        .current_dir(dir.path())
        .status()
        .unwrap();
    for sw in [
        "-mdx-1",
        "--max-unpacked=-1",
        "--max-total-unpacked=garbage",
    ] {
        let out = std::process::Command::new(RAR_CLI)
            .args(["x", sw, "-idq"])
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.code().is_some(), "{sw} crashed: {out:?}");
        assert!(
            !stderr.contains("panicked") && !stderr.contains("RUST_BACKTRACE"),
            "{sw} panicked: {stderr}"
        );
        assert!(!out.status.success(), "{sw} must be rejected on x");
    }
}

/// `-mt`/`--threads` accept any positive count, with no upper cap — a deliberate
/// divergence from official `Rar.exe`/`UnRAR.exe` (which reject `-mt65`+). The
/// worker pool clamps to the host, so `-mt100` just works on a big box.
#[test]
fn cli_accepts_large_thread_counts() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    let archive = dir.path().join("mt.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-mt100", "-idq"])
        .arg(&archive)
        .arg(dir.path().join("f.txt"))
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "rar a -mt100 must be accepted");

    let status = std::process::Command::new(UNRAR_CLI)
        .args(["t", "--threads", "100", "-idq"])
        .arg(&archive)
        .status()
        .unwrap();
    assert!(status.success(), "unrar t --threads 100 must be accepted");
}

/// `-p<pwd>` / `-m<N>` given before the command work like WinRAR, and the
/// `unrar` binary keeps its own pre-command switch handling.
#[test]
fn cli_switches_before_command_apply() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();

    // -m0 before the command applies the store level ("level 0" message).
    let archive = dir.path().join("before-m.rar");
    let out = std::process::Command::new(RAR_CLI)
        .args(["-m0", "a"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "rar -m0 a must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("level 0"),
        "-m0 before the command must apply, got: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    // -p<password> before the command encrypts the archive.
    let encrypted = dir.path().join("before-p.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["-psecret", "a", "-idq"])
        .arg(&encrypted)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "rar -psecret a must succeed");
    let mut rar =
        rar_rs::ArchiveReader::open_with(&encrypted, rar_rs::OpenOptions::new().password("secret"))
            .unwrap();
    let id = rar.unique_entry("f.txt").unwrap();
    assert_eq!(rar.read_entry(id).unwrap(), b"x");

    // unrar accepts the same pre-command password form.
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["-psecret", "l", "-idq"])
        .arg(&encrypted)
        .status()
        .unwrap();
    assert!(status.success(), "unrar -psecret l must succeed");
}

/// Run the `rar` binary and capture its output.
fn run(args: &[&str], cwd: &std::path::Path) -> std::process::Output {
    std::process::Command::new(RAR_CLI)
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap()
}

/// Run `program` with `stdin` piped in and its output captured.
fn run_with_stdin(
    cwd: &std::path::Path,
    program: &str,
    args: &[&str],
    stdin: &[u8],
) -> std::process::Output {
    use std::io::Write;
    let mut child = std::process::Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    child.wait_with_output().unwrap()
}

/// A bare `-p` asks for the password instead of failing, and — like the
/// official tools — also takes it from redirected stdin: Rar.txt's
/// `rar -p texts.rar *.txt < psw.txt` sets the file's contents as the password.
#[test]
fn cli_bare_password_is_prompted_and_read_from_stdin() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"payload").unwrap();
    let run_with_stdin = |program: &str, args: &[&str], stdin: &[u8]| {
        run_with_stdin(dir.path(), program, args, stdin)
    };

    // Create with a piped password; the trailing newline is not part of it.
    let out = run_with_stdin(
        RAR_CLI,
        &["a", "-m0", "-p", "-idq", "p.rar", "f.txt"],
        b"piped
",
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut archive = rar_rs::ArchiveReader::open_with(
        dir.path().join("p.rar"),
        rar_rs::OpenOptions::new().password("piped"),
    )
    .expect("the prompted password must decrypt the archive");
    let id = archive.unique_entry("f.txt").unwrap();
    assert_eq!(archive.read_entry(id).unwrap(), b"payload");

    // Extract with the same piped password, under WinRAR's prompt text.
    let out = run_with_stdin(
        UNRAR_CLI,
        &["x", "-p", "-idq", "--dest", "out", "p.rar"],
        b"piped
",
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read(dir.path().join("out").join("f.txt")).unwrap(),
        b"payload"
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Enter password: "),
        "the prompt must use the official wording, got: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    // A wrong entry is a wrong password (exit 11), not a syntax error.
    let out = run_with_stdin(
        UNRAR_CLI,
        &["x", "-p", "--dest", "wrong", "p.rar"],
        b"nope
",
    );
    assert_eq!(
        out.status.code(),
        Some(11),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Closed stdin aborts (255, WinRAR's user break) rather than encrypting or
    // decrypting with an empty password.
    let out = run_with_stdin(UNRAR_CLI, &["x", "-p", "-idq", "p.rar"], b"");
    assert_eq!(
        out.status.code(),
        Some(255),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("no password was entered"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A bare `-hp` asks for the password its header encryption needs (Rar.txt:
/// "-hp[p] … similar to -p[pwd]"), and the prompted value encrypts headers too.
#[test]
fn cli_bare_header_encryption_prompts_for_a_password() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"secret payload").unwrap();

    let out = run_with_stdin(
        dir.path(),
        RAR_CLI,
        &["a", "-m0", "-hp", "-idq", "hp.rar", "f.txt"],
        b"hppw
",
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Headers are encrypted, so a listing without the password cannot even
    // see the file names (that is what -hp buys over -p).
    let out = run(&["l", "-idq", "hp.rar"], dir.path());
    assert!(
        !out.status.success(),
        "an -hp archive must not list without a password: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    // `-idq` would suppress the table itself, so list without it here.
    let out = run(&["l", "-phppw", "hp.rar"], dir.path());
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("f.txt"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// Repeated switches are tolerated with last-wins semantics, like WinRAR.
#[test]
fn cli_repeated_switches_last_wins() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();

    // The last -m wins in both directions.
    let level = dir.path().join("rep-level.rar");
    let out = std::process::Command::new(RAR_CLI)
        .args(["a", "-m5", "-m0"])
        .arg(&level)
        .arg("f.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("level 0"),
        "the last -m must win, got: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let out = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-m5"])
        .arg(dir.path().join("rep-level2.rar"))
        .arg("f.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("level 5"));

    // -s -s stays solid, -y -y extracts.
    let solid = dir.path().join("rep-solid.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-s", "-s", "-idq"])
        .arg(&solid)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "rar a -s -s must succeed");
    assert!(
        rar_rs::ArchiveReader::open(&solid).unwrap().is_solid(),
        "-s -s must still create a solid archive"
    );

    let out_dir = dir.path().join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-y", "-y", "-idq", "--dest"])
        .arg(&out_dir)
        .arg(&solid)
        .status()
        .unwrap();
    assert!(status.success(), "rar x -y -y must succeed");
    assert_eq!(std::fs::read(out_dir.join("f.txt")).unwrap(), b"x");

    // Repeated single-value switches do not hard-fail; the last one wins. A
    // repeated numeric option is accepted...
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-md1m", "-md2m", "-idq"])
        .arg(dir.path().join("rep-md.rar"))
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "rar a -md1m -md2m must succeed");

    // ...and the -o order decides the overwrite policy (the last one wins),
    // like WinRAR: `-o+ -o-` keeps the existing file, `-o- -o+` replaces it.
    for (flags, kept_stale) in [(["-o+", "-o-"], true), (["-o-", "-o+"], false)] {
        let dest = dir
            .path()
            .join(if kept_stale { "o-never" } else { "o-always" });
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("f.txt"), b"STALE").unwrap();
        let status = std::process::Command::new(RAR_CLI)
            .args(["x"])
            .args(flags)
            .arg("-idq")
            .arg(&solid)
            .arg(format!("{}{}", dest.display(), std::path::MAIN_SEPARATOR))
            .status()
            .unwrap();
        let got = std::fs::read(dest.join("f.txt")).unwrap();
        if kept_stale {
            // The last -o is `-o-` (never): the existing file is kept, and
            // because every member was skipped the run reports "No files to
            // extract" (10), like `Rar.exe x -o-`.
            assert_eq!(got, b"STALE", "{flags:?}: the last -o (never) must win");
            assert_eq!(
                status.code(),
                Some(10),
                "{flags:?}: -o- skipping everything is \"No files to extract\""
            );
        } else {
            // The last -o is `-o+` (always): the existing file is replaced.
            assert_eq!(got, b"x", "{flags:?}: the last -o (always) must win");
            assert!(status.success(), "{flags:?}: an overwrite succeeds");
        }
    }
}

/// `--no-config` disables the configuration sources exactly like `-cfg-`,
/// and duplicated defaults collapse instead of failing every command.
#[test]
fn cli_no_config_and_duplicate_defaults() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();

    // A duplicated default switch is deduplicated (last wins).
    let duplicated = dir.path().join("dup-env.rar");
    let out = std::process::Command::new(RAR_CLI)
        .env("RARINISWITCHES", "-s -s")
        .args(["a", "-idq"])
        .arg(&duplicated)
        .arg("f.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "a duplicated RARINISWITCHES switch must not fail: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(rar_rs::ArchiveReader::open(&duplicated).unwrap().is_solid());

    // --no-config disables RARINISWITCHES (default level 3, not 0).
    for flag in ["--no-config", "-cfg-"] {
        let archive = dir.path().join(format!("noconf{}.rar", flag.len()));
        let out = std::process::Command::new(RAR_CLI)
            .env("RARINISWITCHES", "-m0")
            .args([flag, "a"])
            .arg(&archive)
            .arg("f.txt")
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{flag}");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("level 3"),
            "{flag} must ignore RARINISWITCHES, got: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}

/// Defaults from configuration sources land after the real command even
/// when an option value precedes it (`--work-dir . a`).
#[test]
fn cli_default_switch_insertion_skips_option_values() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();

    let archive = dir.path().join("merge.rar");
    let out = std::process::Command::new(RAR_CLI)
        .env("RARINISWITCHES", "-m0")
        .args(["--work-dir", ".", "a"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "defaults must be inserted after the command: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("level 0"),
        "the default -m0 must apply, got: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(archive.exists());
}

/// `u` / `m` accept the compression switches their create sibling takes:
/// `-m<N>` reaches the appended members and `-s` is accepted.
#[test]
fn cli_update_and_move_accept_compression_switches() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f1.txt"), b"one").unwrap();
    let archive = dir.path().join("up.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("f1.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    std::fs::write(dir.path().join("f2.txt"), b"two").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["u", "-m0", "-idq"])
        .arg(&archive)
        .arg("f2.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "rar u -m0 must succeed");
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let f2 = rar.entry(rar.unique_entry("f2.txt").unwrap()).unwrap();
    assert_eq!(
        f2.packed_size(),
        f2.unpacked_size(),
        "-m0 must store the appended member"
    );

    // A genuinely new member: a bare re-run would be a no-op, which now exits
    // 10 like `Rar.exe`.
    std::fs::write(dir.path().join("f2b.txt"), b"two-b").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["u", "-s", "-idq"])
        .arg(&archive)
        .arg("f2b.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "rar u -s must be accepted");

    // `a -u` delegates through the same args, so -m reaches it too.
    std::fs::write(dir.path().join("f3.txt"), b"three").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-u", "-m0", "-idq"])
        .arg(&archive)
        .arg("f3.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "rar a -u -m0 must succeed");
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let f3 = rar.entry(rar.unique_entry("f3.txt").unwrap()).unwrap();
    assert_eq!(f3.packed_size(), f3.unpacked_size());

    // A move that creates the archive honors -m and -s.
    std::fs::write(dir.path().join("m1.txt"), b"move").unwrap();
    let moved = dir.path().join("move.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["m", "-m0", "-s", "-idq"])
        .arg(&moved)
        .arg("m1.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "rar m -m0 -s must succeed");
    assert!(!dir.path().join("m1.txt").exists(), "the source is removed");
    let rar = rar_rs::ArchiveReader::open(&moved).unwrap();
    assert!(rar.is_solid(), "m -s must create a solid archive");
    let m1 = rar.entry(rar.unique_entry("m1.txt").unwrap()).unwrap();
    assert_eq!(m1.packed_size(), m1.unpacked_size());
}

/// `rar x -mdx<size>` parses and extracts (the cap only matters for
/// dictionaries above 4 GiB).
#[test]
fn cli_extract_accepts_mdx_dictionary_cap() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    let archive = dir.path().join("mdx.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    for (switch, out_name) in [("-mdx8g", "out_mdx"), ("-md8g", "out_md")] {
        let out_dir = dir.path().join(out_name);
        std::fs::create_dir_all(&out_dir).unwrap();
        let status = std::process::Command::new(RAR_CLI)
            .args(["x", switch, "-idq", "--dest"])
            .arg(&out_dir)
            .arg(&archive)
            .status()
            .unwrap();
        assert!(status.success(), "rar x {switch} must be accepted");
        assert_eq!(std::fs::read(out_dir.join("f.txt")).unwrap(), b"x");
    }
}

/// Decode one RAR5 vint at `pos`, advancing past it.
fn take_vint(data: &[u8], pos: &mut usize) -> u64 {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = data[*pos];
        *pos += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return value;
        }
        shift += 7;
    }
}

/// Encode a RAR5 vint.
fn put_vint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return out;
        }
        out.push(byte | 0x80);
    }
}

/// Rewrite a small v50 STORE archive's file header into a v70 header that
/// declares WinRAR's 5 GiB dictionary (the size a `-md6g` request is capped
/// to), recomputing the header CRC. STORE decoding never allocates that
/// window, so the test stays small while exercising the real cap path.
fn promote_store_dictionary_to_5g(path: &std::path::Path) {
    let mut archive = std::fs::read(path).unwrap();
    let mut pos = 8; // signature
    loop {
        let block_start = pos;
        pos += 4; // header CRC32
        let body_size = take_vint(&archive, &mut pos) as usize;
        let body_start = pos;
        let body_end = body_start + body_size;
        let body = &archive[body_start..body_end];
        let mut p = 0;
        let block_type = take_vint(body, &mut p);
        let flags = take_vint(body, &mut p);
        let mut data_size = 0u64;
        if flags & 1 != 0 {
            let _extra_size = take_vint(body, &mut p);
        }
        if flags & 2 != 0 {
            data_size = take_vint(body, &mut p);
        }
        if block_type != 2 {
            pos = body_end + data_size as usize;
            continue;
        }
        let file_flags = take_vint(body, &mut p);
        let _unpacked = take_vint(body, &mut p);
        let _attrs = take_vint(body, &mut p);
        if file_flags & 2 != 0 {
            p += 4;
        }
        if file_flags & 4 != 0 {
            p += 4;
        }
        let comp_info_start = p;
        let _old_comp_info = take_vint(body, &mut p);
        // v70: version 1, STORE method, base 4 GiB (index 15) + 8/32 = 5 GiB.
        let new_comp_info = 1u64 | (15u64 << 10) | (8u64 << 15);
        let mut new_body = body[..comp_info_start].to_vec();
        new_body.extend(put_vint(new_comp_info));
        new_body.extend_from_slice(&body[p..]);
        let mut framed = put_vint(new_body.len() as u64);
        framed.extend_from_slice(&new_body);
        let crc = crc32fast::hash(&framed);
        let mut block = crc.to_le_bytes().to_vec();
        block.extend_from_slice(&framed);
        archive.splice(block_start..body_end, block);
        std::fs::write(path, archive).unwrap();
        return;
    }
}

/// A >4 GiB dictionary (from a WinRAR `-md6g` archive) is refused by default
/// like official 7.30, with the size and exact switches in the message; both
/// `-mdx5g` and `-md5g` raise the cap for `x` and `t` in `rar` and `unrar`.
#[cfg(target_pointer_width = "64")]
#[test]
fn over_4gib_dictionary_reports_exact_switch_and_md_also_raises_cap() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"hello v70\n").unwrap();
    let archive = dir.path().join("bigdict.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    promote_store_dictionary_to_5g(&archive);

    for binary in [RAR_CLI, UNRAR_CLI] {
        let out = std::process::Command::new(binary)
            .args(["x", "-o+", "--dest"])
            .arg(dir.path().join("out_default"))
            .arg(&archive)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{binary} must refuse >4 GiB");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            text.contains("dictionary size 5g")
                && text.contains("4 GiB extraction cap")
                && text.contains("use -mdx5g or -md5g to extract anyway"),
            "{binary}: {text}"
        );

        let out = std::process::Command::new(binary)
            .arg("t")
            .arg(&archive)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{binary} t must refuse >4 GiB");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            text.contains("use -mdx5g or -md5g to extract anyway")
                && !text.contains("checksum error"),
            "{binary} t: {text}"
        );

        // Below 4 GiB WinRAR's tolerant parser accepts up to 1/32 above a
        // power of two; the exact boundary stays a hard rejection.
        let out = std::process::Command::new(binary)
            .args(["x", "-mdx528m", "-idq"])
            .arg(&archive)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(7), "{binary} -mdx528m");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("Unknown option: mdx528m"),
            "{binary} -mdx528m"
        );
        let out = std::process::Command::new(binary)
            .args(["x", "-mdx527m", "-idq"])
            .arg(&archive)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(8), "{binary} -mdx527m");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("-mdx5g or -md5g"),
            "{binary} -mdx527m"
        );

        for (switch, name) in [
            ("-mdx5g", "out_mdx"),
            ("-md5g", "out_md"),
            ("-mdx5.5g", "out_mdx_frac"),
            ("-md5.5g", "out_md_frac"),
        ] {
            for command in ["x", "e"] {
                let dest = dir.path().join(format!("{name}_{command}"));
                std::fs::create_dir_all(&dest).unwrap();
                let out = std::process::Command::new(binary)
                    .args([command, switch, "-o+", "-idq", "--dest"])
                    .arg(&dest)
                    .arg(&archive)
                    .output()
                    .unwrap();
                assert!(
                    out.status.success(),
                    "{binary} {command} {switch}: {}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"hello v70\n");
            }

            let out = std::process::Command::new(binary)
                .args(["t", switch, "-idq"])
                .arg(&archive)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{binary} t {switch}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );

            let out = std::process::Command::new(binary)
                .args(["p", switch, "-idq"])
                .arg(&archive)
                .arg("a.txt")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{binary} p {switch}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(out.stdout, b"hello v70\n");
        }
    }
}

/// Malformed `-md`/`-mdx` values answer like WinRAR 7.30: `Unknown option`
/// and exit 7 on both binaries, not a generic parse failure.
#[test]
fn invalid_dictionary_cap_switches_match_winrar_unknown_option() {
    let dir = make_temp_dir();
    let archive = dir.path().join("unused.rar");
    let cases = [
        ("-mdx", "Unknown option: mdx"),
        ("-md", "Unknown option: md"),
        ("-mdxabc", "Unknown option: mdxabc"),
        ("-mdx-1", "Unknown option: mdx-1"),
        ("-mdx0g", "Unknown option: mdx0g"),
        ("-mdx528m", "Unknown option: mdx528m"),
        ("-mdabc", "Unknown option: mdabc"),
    ];
    for binary in [RAR_CLI, UNRAR_CLI] {
        for (switch, expected) in cases {
            let out = std::process::Command::new(binary)
                .args(["x", switch])
                .arg(&archive)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(7), "{binary} {switch}: {stderr}");
            assert!(stderr.contains(expected), "{binary} {switch}: {stderr}");
        }
    }
}

/// WinRAR's dictionary parsing on creation: binary units, fractional parts
/// dropped, powers of two (and its 1/32 tolerance) below 4 GiB, and
/// `-mdx` validated even on commands that ignore it.
#[test]
fn dictionary_switches_follow_winrar_fraction_and_range_rules() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("big.bin"), vec![0u8; 1024 * 1024]).unwrap();
    for (switch, want_log) in [("-md1.5", 3u8), ("-md2.5m", 4), ("-md128k", 0)] {
        let archive = dir
            .path()
            .join(format!("d{}.rar", switch.trim_start_matches('-')));
        let out = run(
            &["a", switch, "-idq", archive.to_str().unwrap(), "big.bin"],
            dir.path(),
        );
        assert!(
            out.status.success(),
            "{switch}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let entry = rar.entry(rar.unique_entry("big.bin").unwrap()).unwrap();
        assert_eq!(entry.comp_dict_size(), want_log, "{switch}");
    }
    for (switch, expected) in [
        ("-md3m", "Unknown option: md3m"),
        ("-md5", "Unknown option: md5"),
        ("-md3g", "Unknown option: md3g"),
        ("-mdxabc", "Unknown option: mdxabc"),
        ("-mdx3g", "Unknown option: mdx3g"),
    ] {
        let archive = dir.path().join("bad.rar");
        let out = run(
            &["a", switch, "-idq", archive.to_str().unwrap(), "big.bin"],
            dir.path(),
        );
        assert_eq!(out.status.code(), Some(7), "{switch}: {out:?}");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(text.contains(expected), "{switch}: {text}");
    }
    // Valid but ignored on create/listing, like WinRAR.
    for args in [
        vec!["a", "-mdx1.5g", "-idq", "ignored.rar", "big.bin"],
        vec!["l", "-mdx1.5g", "ignored.rar"],
        vec!["l", "-md4224m", "ignored.rar"],
    ] {
        let out = run(&args, dir.path());
        assert!(out.status.success(), "{args:?}: {out:?}");
    }
    // Invalid `-md` on a listing command is rejected too.
    for switch in ["-mdxabc", "-mdx3g", "-mdabc", "-md3g", "-md5"] {
        let out = run(&["l", switch, "ignored.rar"], dir.path());
        assert_eq!(out.status.code(), Some(7), "{switch}: {out:?}");
    }
}

/// `-s-` disables solid mode and the last `-s`/`-s-` wins, like WinRAR.
#[test]
fn s_minus_disables_solid_and_last_one_wins() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    for (flags, want_solid) in [
        (vec!["-s-"], false),
        (vec!["-s", "-s-"], false),
        (vec!["-s-", "-s"], true),
        (vec!["-s", "-s"], true),
    ] {
        let archive = dir.path().join(format!("s{}.rar", want_solid));
        let out = std::process::Command::new(RAR_CLI)
            .args(["a", "-idq"])
            .args(&flags)
            .arg(&archive)
            .arg("f.txt")
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{flags:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            rar_rs::ArchiveReader::open(&archive).unwrap().is_solid(),
            want_solid,
            "{flags:?}"
        );
    }
}

/// Bare `-o` is WinRAR's ask/default overwrite mode; it participates in
/// last-wins with `-o+`/`-o-` instead of being an unknown switch.
#[test]
fn bare_o_selects_the_default_overwrite_mode() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"new").unwrap();
    let archive = dir.path().join("o.rar");
    assert!(
        run(
            &["a", "-idq", archive.to_str().unwrap(), "f.txt"],
            dir.path()
        )
        .status
        .success()
    );
    for (binary_index, binary) in [RAR_CLI, UNRAR_CLI].into_iter().enumerate() {
        for (case_index, (flags, stale)) in [
            (vec!["-o"], true),
            (vec!["-o+", "-o"], true),
            (vec!["-o", "-o+"], false),
        ]
        .into_iter()
        .enumerate()
        {
            let dest = dir.path().join(format!("out-{binary_index}-{case_index}"));
            std::fs::create_dir_all(&dest).unwrap();
            std::fs::write(dest.join("f.txt"), b"OLD").unwrap();
            let out = std::process::Command::new(binary)
                .args(["x"])
                .args(&flags)
                .arg(&archive)
                .arg(&dest)
                .output()
                .unwrap();
            assert!(
                out.status.code().is_some() && out.status.code() != Some(7),
                "{binary} {flags:?}: usage error: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let got = std::fs::read(dest.join("f.txt")).unwrap();
            assert_eq!(
                got,
                if stale { b"OLD" } else { b"new" },
                "{binary} {flags:?}"
            );
        }
    }
}

/// Contradictory/overlapping extraction switches follow WinRAR: empty `-n`
/// imposes no filter, `-f` wins over `-u` in either order, and `-or` vs
/// `-o+`/`-o-` is decided by the last switch.
#[test]
fn conflicting_extraction_switches_follow_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"new").unwrap();
    let archive = dir.path().join("c.rar");
    assert!(
        run(
            &["a", "-idq", archive.to_str().unwrap(), "f.txt"],
            dir.path()
        )
        .status
        .success()
    );

    // Empty `-n` must not filter everything out.
    let all = dir.path().join("all");
    std::fs::create_dir_all(&all).unwrap();
    let out = run(
        &[
            "x",
            "-n",
            "-idq",
            "--dest",
            all.to_str().unwrap(),
            archive.to_str().unwrap(),
        ],
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(std::fs::read(all.join("f.txt")).unwrap(), b"new");

    // Both timestamp switches strip down to freshen: a missing destination
    // stays missing in either order.
    for flags in [["-f", "-u"], ["-u", "-f"]] {
        let dest = dir.path().join(format!(
            "fu-{}-{}",
            flags[0].trim_start_matches('-'),
            flags[1].trim_start_matches('-')
        ));
        std::fs::create_dir_all(&dest).unwrap();
        let mut args = vec!["x", "-idq"];
        args.extend(flags);
        args.extend(["--dest", dest.to_str().unwrap(), archive.to_str().unwrap()]);
        let out = run(&args, dir.path());
        assert_eq!(out.status.code(), Some(10), "{flags:?}: {out:?}");
        assert!(!dest.join("f.txt").exists(), "{flags:?}");
    }

    for (binary_index, binary) in [RAR_CLI, UNRAR_CLI].into_iter().enumerate() {
        for (case_index, (flags, stale, renamed)) in [
            (vec!["-or", "-o+"], false, false),
            (vec!["-o+", "-or"], true, true),
            (vec!["-or", "-o-"], true, false),
        ]
        .into_iter()
        .enumerate()
        {
            let dest = dir.path().join(format!("ov-{binary_index}-{case_index}"));
            std::fs::create_dir_all(&dest).unwrap();
            std::fs::write(dest.join("f.txt"), b"OLD").unwrap();
            let out = std::process::Command::new(binary)
                .args(["x", "-idq"])
                .args(&flags)
                .arg("--dest")
                .arg(&dest)
                .arg(&archive)
                .output()
                .unwrap();
            assert!(
                out.status.code().is_some() && out.status.code() != Some(7),
                "{binary} {flags:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                std::fs::read(dest.join("f.txt")).unwrap(),
                if stale { b"OLD" } else { b"new" },
                "{binary} {flags:?}"
            );
            assert_eq!(
                dest.join("f(1).txt").exists(),
                renamed,
                "{binary} {flags:?}"
            );
        }
    }
}

/// Extension-less archive arguments infer `.rar`/`.part1.rar` even when the
/// literal path exists as a directory, while an existing extension-less
/// regular file is still opened literally.
#[test]
fn extensionless_archive_arguments_infer_rar_names() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    std::fs::create_dir(dir.path().join("d")).unwrap();
    assert!(
        run(&["a", "-idq", "d.rar", "f.txt"], dir.path())
            .status
            .success()
    );
    // `d` is a directory, but WinRAR resolves `d.rar` for the archive argument.
    let out = run(&["l", "-idq", "d"], dir.path());
    assert!(out.status.success(), "{out:?}");

    // Existing extension-less regular file: open literally, not `<name>.rar`.
    std::fs::rename(dir.path().join("d.rar"), dir.path().join("raw")).unwrap();
    let out = run(&["l", "-idq", "raw"], dir.path());
    assert!(out.status.success(), "{out:?}");

    // Missing extension-less name: error names the inferred `.rar` file.
    let out = run(&["l", "missingname"], dir.path());
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("missingname.rar"), "{text}");
}

/// `rv` on a single-volume archive and `rc` without `.rev` files are exit-0
/// no-ops in WinRAR (the former with a stderr note).
#[test]
fn recovery_commands_without_a_volume_set_or_revs_are_noops() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    assert!(
        run(&["a", "-idq", "a.rar", "f.txt"], dir.path())
            .status
            .success()
    );
    let out = run(&["rv", "a.rar"], dir.path());
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("a.rar is not volume"),
        "{out:?}"
    );
    let out = run(&["rc", "a.rar"], dir.path());
    assert!(out.status.success(), "{out:?}");
}

/// Unwritable archive destination is WinRAR's create error (exit 9) with a
/// `Cannot create <path>` diagnostic, not a generic I/O failure.
#[test]
fn missing_output_directory_is_a_create_error() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    let out = run(&["a", "-idq", "missingdir/out.rar", "f.txt"], dir.path());
    assert_eq!(out.status.code(), Some(9), "{out:?}");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("Cannot create missingdir/out.rar"), "{text}");
    // Freshen does not create an archive, but an unusable output path is
    // still the create error (exit 9), not "No files" (exit 10).
    let out = run(&["f", "-idq", "missingdir/out.rar", "f.txt"], dir.path());
    assert_eq!(out.status.code(), Some(9), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Cannot create missingdir/out.rar"),
        "{out:?}"
    );
}

/// WinRAR's `*.*` also matches extensionless names, and an implicit `*.*`
/// on `a`/`m` selects the top-level files (hidden included) without moving
/// or archiving directories.
#[test]
fn wildcard_star_dot_star_matches_extensionless_files_like_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"dot").unwrap();
    std::fs::write(dir.path().join("noext"), b"none").unwrap();
    std::fs::write(dir.path().join(".hidden"), b"hidden").unwrap();
    std::fs::create_dir(dir.path().join("dir")).unwrap();
    std::fs::write(dir.path().join("dir").join("in.txt"), b"in").unwrap();

    let all = dir.path().join("all.rar");
    let out = run(&["a", "-idq", all.to_str().unwrap()], dir.path());
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&all).unwrap();
    let mut names: Vec<String> = rar
        .entries()
        .filter(|entry| !entry.is_dir())
        .map(|entry| entry.name().to_string())
        .collect();
    names.sort();
    assert_eq!(names, [".hidden", "f.txt", "noext"]);

    let mv_dir = dir.path().join("mv");
    std::fs::create_dir_all(mv_dir.join("dir")).unwrap();
    for name in ["f.txt", "noext", ".hidden"] {
        std::fs::write(mv_dir.join(name), b"x").unwrap();
    }
    std::fs::write(mv_dir.join("dir").join("in.txt"), b"in").unwrap();
    let moved = mv_dir.join("m.rar");
    let out = run(&["m", "-idq", moved.to_str().unwrap()], &mv_dir);
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&moved).unwrap();
    let mut names: Vec<String> = rar
        .entries()
        .filter(|entry| !entry.is_dir())
        .map(|entry| entry.name().to_string())
        .collect();
    names.sort();
    assert_eq!(names, [".hidden", "f.txt", "noext"]);
    assert!(mv_dir.join("dir").join("in.txt").is_file());
    for name in ["f.txt", "noext", ".hidden"] {
        assert!(!mv_dir.join(name).exists(), "{name} should have moved");
    }
}

/// `u`/`f`/`m` without file arguments imply `*.*`; a mixed missing source
/// during `u`/`f` still applies the real changes but ends with exit 10.
#[test]
fn update_freshen_and_move_imply_all_and_report_missing_sources() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"old").unwrap();
    let archive = dir.path().join("u.rar");
    assert!(
        run(
            &["a", "-idq", archive.to_str().unwrap(), "a.txt"],
            dir.path()
        )
        .status
        .success()
    );
    std::fs::write(dir.path().join("a.txt"), b"new").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"added").unwrap();
    let out = run(&["u", "-idq", archive.to_str().unwrap()], dir.path());
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let mut names: Vec<String> = rar
        .entries()
        .filter(|entry| !entry.is_dir())
        .map(|entry| entry.name().to_string())
        .collect();
    names.sort();
    assert_eq!(names, ["a.txt", "b.txt"]);

    // Freshen all existing: replaces a.txt, does not add b.txt.
    let freshen = dir.path().join("f.rar");
    std::fs::write(dir.path().join("a.txt"), b"old").unwrap();
    assert!(
        run(
            &["a", "-idq", freshen.to_str().unwrap(), "a.txt"],
            dir.path()
        )
        .status
        .success()
    );
    std::fs::write(dir.path().join("a.txt"), b"newer").unwrap();
    let out = run(&["f", "-idq", freshen.to_str().unwrap()], dir.path());
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&freshen).unwrap();
    let entries: Vec<String> = rar
        .entries()
        .filter(|entry| !entry.is_dir())
        .map(|entry| entry.name().to_string())
        .collect();
    assert_eq!(entries, ["a.txt"]);

    // Mixed missing source in update: add new file, warn, exit 10.
    std::fs::write(dir.path().join("c.txt"), b"c").unwrap();
    let out = run(
        &["u", "-idq", archive.to_str().unwrap(), "nope.txt", "c.txt"],
        dir.path(),
    );
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("Cannot open nope.txt"));

    // Move with no arguments moves everything in the current directory.
    let move_dir = dir.path().join("move-all");
    std::fs::create_dir_all(&move_dir).unwrap();
    std::fs::write(move_dir.join("x.txt"), b"x").unwrap();
    std::fs::write(move_dir.join("y.txt"), b"y").unwrap();
    let moved = move_dir.join("m.rar");
    let out = run(&["m", "-idq", moved.to_str().unwrap()], &move_dir);
    assert!(out.status.success(), "{out:?}");
    assert!(!move_dir.join("x.txt").exists());
    assert!(!move_dir.join("y.txt").exists());
    let rar = rar_rs::ArchiveReader::open(&moved).unwrap();
    assert_eq!(rar.entries().filter(|entry| !entry.is_dir()).count(), 2);
}

/// `rar m` with a missing source still moves the present files, warns
/// `Cannot open <name>`, and exits 10 like WinRAR; all-missing moves create
/// nothing and also exit 10.
#[test]
fn move_missing_sources_warn_after_moving_present_ones() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let archive = dir.path().join("m.rar");
    let out = run(
        &["m", "-idq", archive.to_str().unwrap(), "nope.txt", "a.txt"],
        dir.path(),
    );
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("Cannot open nope.txt"));
    assert!(
        !dir.path().join("a.txt").exists(),
        "the present source moved"
    );
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    assert_eq!(rar.entries().filter(|entry| !entry.is_dir()).count(), 1);

    let only_missing = dir.path().join("none.rar");
    let out = run(
        &["m", "-idq", only_missing.to_str().unwrap(), "nope.txt"],
        dir.path(),
    );
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    assert!(!only_missing.exists(), "no archive for all-missing move");
}

/// Explicit `-p-` on encrypted data is WinRAR's wrong-password error (exit 11
/// plus `Incorrect password for ...`), unlike an absent `-p` (exit 12).
#[test]
fn explicit_p_minus_on_encrypted_is_wrong_password() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"secret").unwrap();
    for args in [
        vec!["a", "-idq", "-psecret", "enc.rar", "f.txt"],
        vec!["a", "-idq", "-hpsecret", "-psecret", "hdr.rar", "f.txt"],
        vec!["a", "-idq", "plain.rar", "f.txt"],
    ] {
        let out = run(&args, dir.path());
        assert!(out.status.success(), "{args:?}: {out:?}");
    }
    let enc = dir.path().join("enc.rar");
    let hdr = dir.path().join("hdr.rar");
    let plain = dir.path().join("plain.rar");
    for (binary_index, binary) in [RAR_CLI, UNRAR_CLI].into_iter().enumerate() {
        let checks: Vec<(Vec<String>, &str)> = vec![
            (
                vec![
                    "x".into(),
                    "-idq".into(),
                    "-p-".into(),
                    enc.display().to_string(),
                ],
                "f.txt",
            ),
            (
                vec![
                    "t".into(),
                    "-idq".into(),
                    "-p-".into(),
                    enc.display().to_string(),
                ],
                "f.txt",
            ),
            (
                vec![
                    "p".into(),
                    "-idq".into(),
                    "-p-".into(),
                    enc.display().to_string(),
                    "f.txt".into(),
                ],
                "f.txt",
            ),
            (
                vec![
                    "l".into(),
                    "-idq".into(),
                    "-p-".into(),
                    hdr.display().to_string(),
                ],
                "hdr.rar",
            ),
            (
                vec![
                    "x".into(),
                    "-idq".into(),
                    "-p-".into(),
                    hdr.display().to_string(),
                ],
                "hdr.rar",
            ),
            (
                vec![
                    "t".into(),
                    "-idq".into(),
                    "-p-".into(),
                    hdr.display().to_string(),
                ],
                "hdr.rar",
            ),
        ];
        for (case_index, (args, expected_name)) in checks.into_iter().enumerate() {
            let cwd = dir
                .path()
                .join(format!("pminus-{binary_index}-{case_index}"));
            std::fs::create_dir_all(&cwd).unwrap();
            let out = std::process::Command::new(binary)
                .args(&args)
                .current_dir(&cwd)
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(11), "{binary} {args:?}: {out:?}");
            let stderr = String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n");
            assert!(
                stderr.contains("Incorrect password for ") && stderr.contains(expected_name),
                "{binary} {args:?}: {stderr}"
            );
        }
        let cwd = dir.path().join(format!("pminus-plain-{binary_index}"));
        std::fs::create_dir_all(&cwd).unwrap();
        let out = std::process::Command::new(binary)
            .args(["x", "-idq", "-p-"])
            .arg(&plain)
            .current_dir(&cwd)
            .output()
            .unwrap();
        assert!(out.status.success(), "{binary} plain -p-: {out:?}");
        assert_eq!(std::fs::read(cwd.join("f.txt")).unwrap(), b"secret");
    }
}

/// `--` ends switch parsing so `-dash.txt` can be archived or selected as a
/// literal member name through the pre-clap switch filter.
#[test]
fn double_dash_allows_dash_prefixed_member_and_source() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("-dash.txt"), b"dash").unwrap();
    let archive = dir.path().join("d.rar");
    let out = run(
        &["a", "-idq", archive.to_str().unwrap(), "--", "-dash.txt"],
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let entries: Vec<String> = rar
        .entries()
        .filter(|entry| !entry.is_dir())
        .map(|entry| entry.name().to_string())
        .collect();
    assert_eq!(entries, ["-dash.txt"]);
    std::fs::remove_file(dir.path().join("-dash.txt")).unwrap();
    let out = run(
        &["x", "-idq", archive.to_str().unwrap(), "--", "-dash.txt"],
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        std::fs::read(dir.path().join("-dash.txt")).unwrap(),
        b"dash"
    );
}

/// WinRAR clamps tiny positive `-v` requests to its ~1 KiB minimum volume
/// size: a small archive stays single, a larger one still splits instead of
/// erroring on the tiny header budget.
#[test]
fn tiny_volume_size_is_clamped_to_the_minimum_like_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("small.bin"), vec![7u8; 200]).unwrap();
    let small = dir.path().join("tiny.rar");
    let out = run(
        &[
            "a",
            "-idq",
            "-m0",
            "-v1b",
            small.to_str().unwrap(),
            "small.bin",
        ],
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    assert!(small.is_file());
    assert!(!dir.path().join("tiny.part1.rar").exists());

    std::fs::write(
        dir.path().join("large.bin"),
        (0..3000).map(|i| (i * 37 % 256) as u8).collect::<Vec<u8>>(),
    )
    .unwrap();
    let large = dir.path().join("large.rar");
    let out = run(
        &[
            "a",
            "-idq",
            "-m0",
            "-v1b",
            large.to_str().unwrap(),
            "large.bin",
        ],
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    let volumes = rar_rs::discover_volumes(&large);
    assert!(
        volumes.len() > 1,
        "large member must still split: {volumes:?}"
    );
    let rar = rar_rs::ArchiveReader::open(&large).unwrap();
    assert_eq!(rar.entries().next().unwrap().name(), "large.bin");
}

/// `-@-` disables listfile expansion like `-@`, a missing `@listfile` is the
/// open error (exit 6), and `-cl`/`-cu` follow last-one-wins on `a` and `ch`.
#[test]
fn listfile_switch_forms_and_case_switch_order_match_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("Ab.txt"), b"x").unwrap();
    std::fs::write(dir.path().join("names.lst"), b"Ab.txt\n").unwrap();

    // -@- behaves like -@: the @name is a literal source, which does not exist.
    let out = run(
        &["a", "-idq", "-@-", "nolist.rar", "@names.lst"],
        dir.path(),
    );
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("@names.lst"), "{text}");

    // A missing listfile is WinRAR's open error (exit 6), not a generic 2.
    let out = run(&["a", "-idq", "missinglist.rar", "@nope.lst"], dir.path());
    assert_eq!(out.status.code(), Some(6), "{out:?}");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("Cannot open nope.lst"), "{text}");

    for (flags, expected) in [(["-cl", "-cu"], "AB.TXT"), (["-cu", "-cl"], "ab.txt")] {
        let archive = dir.path().join(format!("case-{expected}.rar"));
        let mut args = vec!["a", "-idq"];
        args.extend(flags);
        args.extend([archive.to_str().unwrap(), "Ab.txt"]);
        let out = run(&args, dir.path());
        assert!(out.status.success(), "{flags:?}: {out:?}");
        let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let names: Vec<String> = rar
            .entries()
            .filter(|entry| !entry.is_dir())
            .map(|entry| entry.name().to_string())
            .collect();
        assert_eq!(names, [expected], "{flags:?}");
    }

    let archive = dir.path().join("case-AB.TXT.rar");
    let out = run(
        &["ch", "-idq", "-cl", "-cu", archive.to_str().unwrap()],
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    assert_eq!(rar.entries().next().unwrap().name(), "AB.TXT");
    let out = run(
        &["ch", "-idq", "-cu", "-cl", archive.to_str().unwrap()],
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    assert_eq!(rar.entries().next().unwrap().name(), "ab.txt");
}

/// A missing `-z<file>` comment source is WinRAR's open error (exit 6), not a
/// generic fatal error, while a create that already wrote the archive still
/// leaves it in place.
#[test]
fn missing_comment_file_is_an_open_error() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    for args in [
        vec!["a", "-zmissing.txt", "-idq", "c.rar", "f.txt"],
        vec!["c", "-zmissing.txt", "c.rar"],
    ] {
        let out = run(&args, dir.path());
        assert_eq!(out.status.code(), Some(6), "{args:?}: {out:?}");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(text.contains("Cannot open missing.txt"), "{args:?}: {text}");
    }
}

/// Non-Unicode argv must produce a clean error, not a panic (`std::env::args`
/// panics on invalid UTF-8).
#[cfg(unix)]
#[test]
fn cli_non_unicode_arguments_do_not_panic() {
    use std::os::unix::ffi::OsStringExt;

    let dir = make_temp_dir();
    let out = std::process::Command::new(RAR_CLI)
        .arg("a")
        .arg(dir.path().join("nonutf.rar"))
        .arg(std::ffi::OsString::from_vec(vec![0xff, 0xfe]))
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("panicked"),
        "invalid UTF-8 argv must not panic: {stderr}"
    );
    assert!(
        !out.status.success(),
        "a missing source file must fail cleanly"
    );
}

/// A switch value is whatever the user types after the switch letter: it can
/// overflow, be non-numeric, have the wrong shape or be empty. Every such form
/// must come back as a clean rejection -- a non-zero exit and a normal
/// message -- never a panic, an index-out-of-bounds, an arithmetic overflow or
/// a hang. The broad sweep only asks "did it terminate cleanly"; the curated
/// list pins that a value reaching a strict parser really is rejected.
#[test]
fn cli_malformed_switch_values_are_rejected_without_panicking() {
    use std::process::Stdio;

    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"probe").unwrap();
    let archive = dir.path().join("t.rar");
    let created = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-idq"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(created.success(), "fixture archive must build");

    // A child that reads stdin (a bare `-p`/`-z`/`@`) must see EOF, not the
    // test runner's terminal, so a prompt cannot hang the suite.
    let run = |token: &str| -> std::process::Output {
        std::process::Command::new(RAR_CLI)
            .arg("a")
            .arg(token)
            .arg(&archive)
            .arg("f.txt")
            .current_dir(dir.path())
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let assert_clean = |token: &str, output: &std::process::Output| {
        assert!(
            output.status.code().is_some(),
            "{token}: child was killed by a signal"
        );
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        for marker in [
            "panicked",
            "RUST_BACKTRACE",
            "index out of bounds",
            "attempt to",
            "slice index",
        ] {
            assert!(
                !combined.contains(marker),
                "{token}: `{marker}` leaked: {combined}"
            );
        }
    };

    let long = "9".repeat(200);
    let junk = [
        "",
        "-",
        "%",
        "1.5",
        "abc",
        "0x10",
        "18446744073709551616",
        long.as_str(),
    ];
    let prefixes = [
        "-m", "-v", "-ta", "-tb", "-tk", "-tn", "-to", "-ts", "-sl", "-sm", "-mc", "-ma", "-md",
        "-mdx", "-mt", "-ms", "-ap", "-ag", "-hp", "-rv", "-sc", "-e", "-x", "-n", "-z", "-p",
    ];
    let mut swept = 0usize;
    for prefix in prefixes {
        for value in junk {
            let token = format!("{prefix}{value}");
            let output = run(&token);
            assert_clean(&token, &output);
            swept += 1;
        }
    }
    assert!(swept >= 200, "battery shrank unexpectedly: {swept}");

    // Values no create-scoped switch of this shape can accept must be refused,
    // proving the value reaches the parser instead of being silently dropped
    // (a switch an unrelated command does not declare is dropped by design).
    for token in [
        "-m9",
        "-mabc",
        "-m-1",
        "-m99999999999999999999",
        "-vabc",
        "-v1x2",
        "-v99999999999999999999999",
        "-taabc",
        "-ta99999999999999999999",
        "-tbabc",
        "-mt0",
        "-mtabc",
        "-mt999999999999999999999",
        "-mdabc",
        "-md1x",
        "-sl1x",
        "-sm1x",
        "-rv1x",
        "-tk1x",
    ] {
        let output = run(token);
        assert_clean(token, &output);
        assert!(
            !output.status.success(),
            "{token}: a malformed value must be rejected, not accepted: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// `--` before the archive keeps a source that begins with a known switch
/// letter literal (`-weird` must not become `-w eird`).
#[test]
fn double_dash_before_archive_keeps_switch_like_source_literal() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("-weird"), b"w").unwrap();
    let archive = dir.path().join("dash.rar");
    let out = run(
        &["a", "-idq", "--", archive.to_str().unwrap(), "-weird"],
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let names: Vec<String> = rar
        .entries()
        .map(|entry| entry.name().to_string())
        .collect();
    assert_eq!(names, ["-weird"]);
}

/// `-o-` on `a`/`u`/`m` skips existing archive members (still adding new
/// ones), leaves skipped sources on disk, and exits 10 when nothing remains.
#[test]
fn overwrite_never_skips_existing_members_on_add_update_and_move() {
    let dir = make_temp_dir();
    for command in ["a", "u", "m"] {
        let case = dir.path().join(format!("overwrite-{command}"));
        std::fs::create_dir_all(&case).unwrap();
        std::fs::write(case.join("a.txt"), b"old").unwrap();
        let archive = case.join("arc.rar");
        assert!(
            run(&["a", "-idq", archive.to_str().unwrap(), "a.txt"], &case)
                .status
                .success()
        );
        std::fs::write(case.join("a.txt"), b"new").unwrap();
        std::fs::write(case.join("c.txt"), b"c").unwrap();

        let out = run(
            &[
                command,
                "-idq",
                "-o-",
                archive.to_str().unwrap(),
                "a.txt",
                "c.txt",
            ],
            &case,
        );
        assert!(out.status.success(), "{command} mixed: {out:?}");
        let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let mut names: Vec<String> = rar
            .entries()
            .map(|entry| entry.name().to_string())
            .collect();
        names.sort();
        assert_eq!(names, ["a.txt", "c.txt"], "{command}: names");
        let id = rar.unique_entry("a.txt").unwrap();
        let a = rar.read_entry(id).unwrap();
        assert_eq!(a, b"old", "{command}: existing member must stay old");
        assert!(
            case.join("a.txt").is_file(),
            "{command}: skipped source stays"
        );
        if command == "m" {
            assert!(!case.join("c.txt").exists(), "m: the added source is moved");
        } else {
            assert!(
                case.join("c.txt").is_file(),
                "{command}: added source stays on disk"
            );
        }

        // Only the already-archived member: nothing left to do, exit 10.
        let out = run(
            &[command, "-idq", "-o-", archive.to_str().unwrap(), "a.txt"],
            &case,
        );
        assert_eq!(
            out.status.code(),
            Some(10),
            "{command} only existing: {out:?}"
        );
        let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let id = rar.unique_entry("a.txt").unwrap();
        assert_eq!(
            rar.read_entry(id).unwrap(),
            b"old",
            "{command}: skipped source must still not replace the member"
        );
    }
}

/// Locking an already-locked archive is a CLI error (exit 4), even though
/// the library lock call itself is idempotent.
#[test]
fn locking_an_already_locked_archive_exits_4() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let archive = dir.path().join("locked.rar");
    assert!(
        run(
            &["a", "-idq", archive.to_str().unwrap(), "a.txt"],
            dir.path()
        )
        .status
        .success()
    );
    let first = run(&["k", "-idq", archive.to_str().unwrap()], dir.path());
    assert!(first.status.success(), "{first:?}");
    let second = run(&["k", "-idq", archive.to_str().unwrap()], dir.path());
    assert_eq!(second.status.code(), Some(4), "{second:?}");
    let text = String::from_utf8_lossy(&second.stderr);
    assert!(text.contains("Locked archive"), "{text}");
}

/// WinRAR 7.30 treats a non-archive with a `.rar` suffix as `Bad archive`
/// (13), while other extensions / extensionless files are "not RAR archive"
/// (exit 10).
#[test]
fn non_rar_extension_is_not_rar_archive_exit_10() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("bad.rar"), b"not rar").unwrap();
    std::fs::write(dir.path().join("bad.txt"), b"not rar").unwrap();

    for command in ["t", "x", "p"] {
        let extra = if command == "p" {
            vec!["f"]
        } else {
            Vec::new()
        };
        let mut args = vec![command, "-idq", "bad.rar"];
        args.extend(extra);
        let out = run(&args, dir.path());
        assert_eq!(out.status.code(), Some(13), "{args:?}: {out:?}");

        let mut args = vec![command, "-idq", "bad.txt"];
        if command == "p" {
            args.push("f");
        }
        let out = run(&args, dir.path());
        assert_eq!(out.status.code(), Some(10), "{args:?}: {out:?}");
    }

    let verbose = run(&["t", "bad.txt"], dir.path());
    assert_eq!(verbose.status.code(), Some(10), "{verbose:?}");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&verbose.stdout),
        String::from_utf8_lossy(&verbose.stderr)
    );
    assert!(text.contains("bad.txt is not RAR archive"), "{text}");
    assert!(text.contains("No files to extract"), "{text}");
}

/// A no-op `u`/`f`/`ch` on a locked archive still reports exit 4, like
/// WinRAR, instead of silently succeeding because there were no changes.
#[test]
fn locked_archive_rejects_noop_update_freshen_and_change() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let archive = dir.path().join("locked.rar");
    assert!(
        run(
            &["a", "-idq", archive.to_str().unwrap(), "a.txt"],
            dir.path()
        )
        .status
        .success()
    );
    assert!(
        run(&["k", "-idq", archive.to_str().unwrap()], dir.path())
            .status
            .success()
    );
    for args in [
        vec!["u", "-idq", archive.to_str().unwrap(), "a.txt"],
        vec!["f", "-idq", archive.to_str().unwrap(), "a.txt"],
        vec!["ch", "-idq", archive.to_str().unwrap()],
    ] {
        let out = run(&args, dir.path());
        assert_eq!(out.status.code(), Some(4), "{args:?}: {out:?}");
    }
}
