use std::io::Write;

use rar_rs::{CompressionLevel, EntryWriteOptions};

use crate::support::{
    RAR_CLI, UNRAR_CLI, cli_names, make_temp_dir, pseudo_random_bytes, set_mtime, set_mtime_ago,
};
// ── WinRAR CLI parity batch 3: -sl/-sm/-ed, -tn/-to, -si, -tk, -p-/-c-, ──
// ── -ierr, -ad ────────────────────────────────────────────────────────────

#[test]
fn cli_size_and_empty_dir_filters() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("small.txt"), b"12345").unwrap();
    std::fs::write(dir.path().join("big.txt"), vec![b'x'; 5000]).unwrap();
    std::fs::create_dir_all(dir.path().join("emptydir")).unwrap();
    std::fs::create_dir_all(dir.path().join("fulldir")).unwrap();
    std::fs::write(dir.path().join("fulldir").join("inner.txt"), b"i").unwrap();

    // -sl1k: only files smaller than 1 KiB (directories always pass).
    let archive = dir.path().join("sl.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-sl1k", "-idq"])
        .arg(&archive)
        .args(["emptydir", "fulldir", "small.txt", "big.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        cli_names(&archive),
        ["emptydir", "fulldir", "fulldir/inner.txt", "small.txt"]
    );

    // -sm1k: only files larger than 1 KiB.
    let archive = dir.path().join("sm.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-sm1k", "-idq"])
        .arg(&archive)
        .args(["emptydir", "fulldir", "small.txt", "big.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&archive), ["big.txt", "emptydir", "fulldir"]);

    // -ed: no directory records at all (verified against WinRAR 7.30).
    let archive = dir.path().join("ed.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ed", "-idq"])
        .arg(&archive)
        .args(["emptydir", "fulldir", "small.txt", "big.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        cli_names(&archive),
        ["big.txt", "fulldir/inner.txt", "small.txt"]
    );

    // -ed1: only the directories holding no files are dropped, so `fulldir`
    // keeps its record (and its times/attributes) while `emptydir` goes.
    let archive = dir.path().join("ed1.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ed1", "-idq"])
        .arg(&archive)
        .args(["emptydir", "fulldir", "small.txt", "big.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        cli_names(&archive),
        ["big.txt", "fulldir", "fulldir/inner.txt", "small.txt"]
    );
}

/// `-da` (WinRAR 7.30): remove the archive after a successful extraction — the
/// whole volume set and its `.rev` recovery volumes included — and leave it in
/// place when the extraction fails.
#[test]
fn cli_da_deletes_the_archive_after_extraction() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"hello").unwrap();
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();

    let archive = dir.path().join("one.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma5", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-da", "-o+", "-idq"])
        .arg(&archive)
        .args(["--dest"])
        .arg(&out)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(out.join("a.txt").exists(), "the member must be extracted");
    assert!(!archive.exists(), "-da removes the archive");

    // A failed extraction (wrong password) must keep the archive.
    let locked = dir.path().join("locked.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-hpsecret", "-idq"])
        .arg(&locked)
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-da", "-pwrong", "-o+", "-idq"])
        .arg(&locked)
        .args(["--dest"])
        .arg(&out)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(!status.success());
    assert!(locked.exists(), "a failed extraction keeps the archive");
}

/// A `-da` delete failure is WinRAR 7.30's exit 14 (it used to map to the
/// generic fatal 2).
#[cfg(windows)]
#[test]
fn cli_da_delete_failure_exits_14() {
    use std::os::windows::fs::OpenOptionsExt;
    /// `FILE_SHARE_READ`: other handles may read, but not delete.
    const FILE_SHARE_READ: u32 = 0x1;

    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"hello").unwrap();
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let archive = dir.path().join("one.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma5", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    // Hold the archive open without `FILE_SHARE_DELETE`, so extraction reads
    // it but `-da` cannot remove it.
    let _lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&archive)
        .unwrap();
    let output = std::process::Command::new(RAR_CLI)
        .args(["x", "-da", "-o+", "-idq"])
        .arg(&archive)
        .args(["--dest"])
        .arg(&out)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(14),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(out.join("a.txt").exists(), "the member was still extracted");
}

#[test]
fn cli_period_filters_tn_to_match_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("new.txt"), b"n").unwrap();
    std::fs::write(dir.path().join("old.txt"), b"o").unwrap();
    set_mtime_ago(&dir.path().join("old.txt"), 5400); // 1.5 hours ago

    // -tn1h: only files newer than 1 hour.
    let archive = dir.path().join("tn.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-tn1h", "-idq"])
        .arg(&archive)
        .args(["new.txt", "old.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&archive), ["new.txt"]);

    // -to1h: only files older than 1 hour.
    let archive = dir.path().join("to.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-to1h", "-idq"])
        .arg(&archive)
        .args(["new.txt", "old.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&archive), ["old.txt"]);

    // Multiple filters combine with AND: 1h < age <= 2h.
    let archive = dir.path().join("tnandto.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-tn2h", "-to1h", "-idq"])
        .arg(&archive)
        .args(["new.txt", "old.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&archive), ["old.txt"]);

    // Compound period and modifier: -tnc1h30m parses and filters on the
    // creation time (both files were just created, so both match).
    let archive = dir.path().join("tnc.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-tnc1h30m", "-idq"])
        .arg(&archive)
        .args(["new.txt", "old.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&archive), ["new.txt", "old.txt"]);

    // -to with an empty period matches everything (age >= 0).
    let archive = dir.path().join("to0.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-to", "-idq"])
        .arg(&archive)
        .args(["new.txt", "old.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&archive), ["new.txt", "old.txt"]);

    // No match: WinRAR exits 10 and does not create the archive. old.txt
    // (1.5 h old) deterministically fails the 1 s filter.
    let archive = dir.path().join("none.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-tn1s", "-idq"])
        .arg(&archive)
        .arg("old.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(10), "no-match must exit with code 10");
    assert!(!archive.exists(), "no-match must not create the archive");
}

/// Exit codes must distinguish the failure categories scripts care about:
/// wrong password (11), CRC mismatch (3) and a missing archive (2).
#[test]
fn cli_exit_codes_distinguish_failure_categories() {
    let dir = make_temp_dir();

    // Wrong password on an encrypted member: exit 11.
    let encrypted = dir.path().join("enc.rar");
    let mut writer = rar_rs::ArchiveWriter::create_with(
        &encrypted,
        rar_rs::WriterOptions::new().password("hunter2"),
    )
    .unwrap();
    writer
        .add_bytes_with(
            "secret.bin",
            b"top secret payload",
            EntryWriteOptions::new().compression_level(CompressionLevel::STORE),
        )
        .unwrap();
    writer.finish().unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["t", "-pwrong", "-idq"])
        .arg(&encrypted)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(11), "wrong password must exit 11");

    // A damaged STORE payload: exit 3 (CRC).
    let damaged = dir.path().join("crc.rar");
    let payload = b"known payload for the crc damage test".to_vec();
    let mut writer = rar_rs::ArchiveWriter::create(&damaged).unwrap();
    writer
        .add_bytes_with(
            "d.bin",
            &payload,
            EntryWriteOptions::new().compression_level(CompressionLevel::STORE),
        )
        .unwrap();
    writer.finish().unwrap();
    let mut bytes = std::fs::read(&damaged).unwrap();
    let pos = bytes
        .windows(payload.len())
        .position(|window| window == payload.as_slice())
        .expect("payload bytes in archive");
    bytes[pos] ^= 0xFF;
    std::fs::write(&damaged, &bytes).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["t", "-idq"])
        .arg(&damaged)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(3), "damaged payload must exit 3");

    // Missing archive: "no files found" (10), like WinRAR.
    let missing = dir.path().join("missing.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["t", "-idq"])
        .arg(&missing)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(10), "missing archive must exit 10");
}

/// `-idq` keeps error messages on stderr, `-inul` suppresses *every* message
/// while still setting the exit code (official `-inul` = "disable all
/// messages"). A CRC-broken member must therefore stream to stdout on `p`
/// and exit 3 with a clean stderr under `-inul` — the property `rarfile`'s
/// `rar3_decompress` relies on when it synthesizes a temp archive for a
/// 16-bit-CRC RAR 1.5/2.0 comment and reads the decompressed bytes back.
#[cfg(any(unix, windows))]
#[test]
fn cli_inul_suppresses_messages_but_keeps_exit_codes() {
    let dir = make_temp_dir();

    let damaged = dir.path().join("crc.rar");
    let payload = b"known payload for the inul damage test".to_vec();
    let mut writer = rar_rs::ArchiveWriter::create(&damaged).unwrap();
    writer
        .add_bytes_with(
            "d.bin",
            &payload,
            EntryWriteOptions::new().compression_level(CompressionLevel::STORE),
        )
        .unwrap();
    writer.finish().unwrap();
    let mut bytes = std::fs::read(&damaged).unwrap();
    let pos = bytes
        .windows(payload.len())
        .position(|window| window == payload.as_slice())
        .expect("payload bytes in archive");
    bytes[pos] ^= 0xFF;
    std::fs::write(&damaged, &bytes).unwrap();

    // -inul: no message on either stream, data still streamed, exit 3.
    let silent = std::process::Command::new(UNRAR_CLI)
        .args(["p", "-inul"])
        .arg(&damaged)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        silent.status.code(),
        Some(3),
        "-inul keeps the CRC exit code"
    );
    assert!(
        silent.stderr.is_empty(),
        "-inul must not print the error, got: {}",
        String::from_utf8_lossy(&silent.stderr)
    );
    assert_eq!(
        silent.stdout.len(),
        payload.len(),
        "-inul `p` must still stream the (corrupted) member data on stdout"
    );

    // The long form behaves the same as -inul.
    let silent_long = std::process::Command::new(UNRAR_CLI)
        .args(["p", "--silent"])
        .arg(&damaged)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        silent_long.status.code(),
        Some(3),
        "--silent keeps the CRC exit code"
    );
    assert!(!silent_long.stdout.is_empty());
    assert!(silent_long.stderr.is_empty());

    // -idq: informational messages go, errors stay on stderr.
    let quiet = std::process::Command::new(UNRAR_CLI)
        .args(["p", "-idq"])
        .arg(&damaged)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(quiet.status.code(), Some(3));
    assert_eq!(
        quiet.stdout.len(),
        payload.len(),
        "-idq must still stream the member data on stdout"
    );
    assert!(
        String::from_utf8_lossy(&quiet.stderr).contains("checksum error"),
        "-idq must keep the error on stderr, got: {}",
        String::from_utf8_lossy(&quiet.stderr)
    );

    // The rar binary honors -inul for its errors too.
    let rar_silent = std::process::Command::new(RAR_CLI)
        .args(["t", "-inul"])
        .arg(&damaged)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        rar_silent.status.code(),
        Some(3),
        "rar -inul keeps the CRC exit code"
    );
    assert!(
        rar_silent.stderr.is_empty(),
        "rar -inul must be silent, got: {}",
        String::from_utf8_lossy(&rar_silent.stderr)
    );
}

/// WinRAR's exit codes for a bad command line: an unknown switch and an
/// unknown command are both 7 (`unknown option`), while a missing archive is
/// 10 (`no files found`). Clap defaults to 2, which the official tools never
/// emit for these.
#[test]
fn cli_bad_command_lines_match_winrar_exit_codes() {
    let dir = make_temp_dir();

    let unknown_switch = std::process::Command::new(RAR_CLI)
        .args(["l", "-j", "-idq", "irrelevant.rar"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        unknown_switch.status.code(),
        Some(7),
        "unknown switch must exit 7: {}",
        String::from_utf8_lossy(&unknown_switch.stderr)
    );

    for binary in [RAR_CLI, UNRAR_CLI] {
        let unknown_command = std::process::Command::new(binary)
            .arg("zzz")
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(
            unknown_command.status.code(),
            Some(7),
            "unknown command must exit 7 for {binary}"
        );
    }

    let missing = std::process::Command::new(UNRAR_CLI)
        .args(["l", "nope.rar"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        missing.status.code(),
        Some(10),
        "missing archive must exit 10"
    );
}

/// The interactive overwrite prompt (WinRAR's `Y`/`N`/`R`/`Q`). The suite
/// cannot allocate a console, so `RAR_RS_FORCE_OVERWRITE_PROMPT` forces the
/// prompt on and the answer is piped in on stdin.
#[test]
fn cli_interactive_overwrite_prompt() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"archived").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-idq", "arc.rar", "a.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let dest = dir.path().join("out");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("a.txt"), b"on disk").unwrap();

    let extract = |answer: &str| {
        run_with_prompt_answer(dir.path(), &["x", "--dest", "out", "arc.rar"], answer)
    };

    // "y": the archived bytes replace the existing file.
    let out = extract("y\n");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"archived");

    // "n": the existing file is left untouched (all skipped -> exit 10).
    std::fs::write(dest.join("a.txt"), b"on disk").unwrap();
    let out = extract("n\n");
    assert_eq!(out.status.code(), Some(10), "all-skipped run exits 10");
    assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"on disk");

    // "r": a numbered copy is written and the original kept.
    let out = extract("r\n");
    assert!(out.status.success());
    assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"on disk");
    assert_eq!(std::fs::read(dest.join("a(1).txt")).unwrap(), b"archived");

    // "q": the run aborts with the user-break code.
    let out = extract("q\n");
    assert_eq!(out.status.code(), Some(255), "quit exits 255");
}

/// Quiet mode answers WinRAR's prompts with Yes instead of skipping them: an
/// existing destination is replaced without asking, and the run succeeds.
#[test]
fn cli_quiet_mode_overwrites_without_asking() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"archived").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-idq", "arc.rar", "a.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let dest = dir.path().join("out");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("a.txt"), b"on disk").unwrap();

    let out = std::process::Command::new(RAR_CLI)
        .args(["x", "-idq", "--dest", "out", "arc.rar"])
        .current_dir(dir.path())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "quiet mode must not fail");
    assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"archived");
}

/// Run the CLI with one piped answer to the overwrite prompt.
fn run_with_prompt_answer(
    cwd: &std::path::Path,
    args: &[&str],
    answer: &str,
) -> std::process::Output {
    let mut child = std::process::Command::new(RAR_CLI)
        .args(args)
        .env("RAR_RS_FORCE_OVERWRITE_PROMPT", "1")
        .current_dir(cwd)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(answer.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn cli_stdin_name_reads_stdin() {
    let dir = make_temp_dir();
    let archive = dir.path().join("si.rar");
    let mut child = std::process::Command::new(RAR_CLI)
        .args(["a", "-siin.txt", "-idq"])
        .arg(&archive)
        .stdin(std::process::Stdio::piped())
        .current_dir(dir.path())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"hello-stdin")
        .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());

    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<String>>(),
        ["in.txt"]
    );
    let in_id = rar.unique_entry("in.txt").unwrap();
    assert_eq!(rar.read_entry(in_id).unwrap(), b"hello-stdin");
}

#[test]
fn cli_keep_time_preserves_archive_mtime() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    let archive = dir.path().join("tk.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    // Pin the archive mtime instead of sleeping: a broken -tk (which would
    // stamp "now") then differs by years, not by a sub-second sliver.
    let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
    std::fs::File::options()
        .write(true)
        .open(&archive)
        .unwrap()
        .set_modified(past)
        .unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-tk", "-idq"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let after = std::fs::metadata(&archive).unwrap().modified().unwrap();
    assert_eq!(
        after, past,
        "-tk must keep the archive mtime unchanged, got {after:?}"
    );
}

/// WinRAR's parser takes every known switch on every command and ignores the
/// ones that command has no use for, so an irrelevant-but-valid switch must not
/// be a usage error here either (measured on 7.23; a genuinely unknown switch
/// still exits 7).
#[test]
fn cli_irrelevant_official_switches_are_ignored_like_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"payload").unwrap();
    let arc = dir.path().join("arc.rar");
    assert!(
        std::process::Command::new(RAR_CLI)
            .args(["a", "-m0", "-idq"])
            .arg(&arc)
            .arg("f.txt")
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );

    for args in [
        ["l", "-m5"],
        ["l", "-o+"],
        ["l", "-c-"],
        ["t", "-rr10"],
        ["v", "-kb"],
    ] {
        let out = std::process::Command::new(RAR_CLI)
            .args(args)
            .arg(&arc)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?} must be accepted and ignored: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // A switch nobody defines is still an error, exactly like WinRAR's.
    let out = std::process::Command::new(RAR_CLI)
        .args(["l", "-qqq"])
        .arg(&arc)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(7),
        "an unknown switch still exits 7"
    );
}

/// `-v-` cancels volume creation even after a size (WinRAR), while the size
/// alone does split the archive.
#[test]
fn cli_v_minus_cancels_volume_creation() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("big.bin"), vec![0x5c; 200_000]).unwrap();
    let split = dir.path().join("split.rar");
    let single = dir.path().join("single.rar");

    let run = |target: &std::path::Path, cancel: bool| {
        let mut command = std::process::Command::new(RAR_CLI);
        command.args(["a", "-m0", "-v100k", "-idq"]);
        if cancel {
            command.arg("-v-");
        }
        command
            .arg(target)
            .arg("big.bin")
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    };

    assert!(run(&split, false), "a volume size must split the archive");
    assert!(
        dir.path().join("split.part1.rar").exists(),
        "the sized run must produce a volume set"
    );
    assert!(run(&single, true), "-v- must be accepted");
    assert!(single.exists(), "the cancelled run must write one archive");
    assert!(
        !dir.path().join("single.part1.rar").exists(),
        "-v- must cancel the requested volumes"
    );
}

#[test]
fn cli_clear_password_and_no_comment_switches() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();

    // Bare -p asks for the password, like the official tools: redirected stdin
    // supplies one line (`rar -p texts.rar *.txt < psw.txt`), and the archive
    // it creates is encrypted with exactly that line.
    let bare_archive = dir.path().join("bare-p.rar");
    let pw = dir.path().join("pw.txt");
    std::fs::write(
        &pw,
        b"pipedpw
",
    )
    .unwrap();
    let out = std::process::Command::new(RAR_CLI)
        .args(["a", "-p", "-idq"])
        .arg(&bare_archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .stdin(std::fs::File::open(&pw).unwrap())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "bare -p must take the password from stdin: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // File data is encrypted (headers are not, that is what -hp adds), so the
    // archive opens but the member cannot be read without the password.
    let mut plain = rar_rs::ArchiveReader::open(&bare_archive).unwrap();
    let plain_id = plain.unique_entry("f.txt").unwrap();
    assert!(
        plain.read_entry(plain_id).is_err(),
        "the prompted password must actually encrypt the member data"
    );
    let mut rar = rar_rs::ArchiveReader::open_with(
        &bare_archive,
        rar_rs::OpenOptions::new().password("pipedpw"),
    )
    .unwrap();
    let f_id = rar.unique_entry("f.txt").unwrap();
    assert_eq!(rar.read_entry(f_id).unwrap(), b"x");

    // unrar reads the same prompt before it opens anything.
    let out = std::process::Command::new(UNRAR_CLI)
        .args(["t", "-p"])
        .arg("missing.rar")
        .current_dir(dir.path())
        .stdin(std::fs::File::open(&pw).unwrap())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Enter password: "),
        "unrar must ask before opening: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    // A separated long-option value is a real password, not a bare prompt.

    // -p- creates an unencrypted archive (readable without a password).
    let archive = dir.path().join("pm.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-p-", "-idq"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let f_id = rar.unique_entry("f.txt").unwrap();
    assert_eq!(rar.read_entry(f_id).unwrap(), b"x");

    // -c- is accepted on create.
    let archive = dir.path().join("nc.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-c-", "-idq"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&archive), ["f.txt"]);
}

#[test]
fn cli_err_switch_routes_messages_to_stderr() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    let archive = dir.path().join("ierr.rar");
    let out = std::process::Command::new(RAR_CLI)
        .args(["a", "-ierr"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(
        out.stdout.is_empty(),
        "-ierr must send messages to stderr, stdout had: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Created"),
        "-ierr must send the status message to stderr, got: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn cli_append_dir_extracts_under_archive_name() {
    let dir = make_temp_dir();
    let archive = dir.path().join("ad.rar");
    {
        let mut rar =
            rar_rs::ArchiveWriter::create_with(&archive, rar_rs::WriterOptions::default()).unwrap();
        rar.add_bytes_with(
            "f.txt",
            b"x",
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
        )
        .unwrap();
        rar.finish().unwrap();
    }
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-ad", "-idq"])
        .arg(&archive)
        .args(["--dest"])
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(
        out.join("ad").join("f.txt").exists(),
        "-ad must extract under a subdirectory named after the archive"
    );
}

// ── -os NTFS alternate data streams (Windows only) ──────────────────────────

/// `rar a -os` stores a file's NTFS streams and `rar x -os` restores them.
#[cfg(windows)]
#[test]
fn cli_save_streams_roundtrips_ntfs_ads() {
    let dir = make_temp_dir();
    let src = dir.path().join("ads.bin");
    std::fs::write(&src, b"main stream data").unwrap();
    let stream = format!("{}{}", src.display(), ":meta");
    std::fs::write(&stream, b"alternate payload").unwrap();

    let archive = dir.path().join("ads.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-os", "-idq"])
        .arg(&archive)
        .arg("ads.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-os", "-idq", "--dest"])
        .arg(&out)
        .arg(&archive)
        .status()
        .unwrap();
    assert!(status.success());
    let restored = format!("{}{}", out.join("ads.bin").display(), ":meta");
    assert_eq!(std::fs::read(restored).unwrap(), b"alternate payload");
}

/// `-os -m0` (STORE) must store a file's NTFS streams too: the STORE
/// branches used to write the member without its "STM" records, silently
/// dropping them.
#[cfg(windows)]
#[test]
fn cli_save_streams_roundtrips_ntfs_ads_store_mode() {
    let dir = make_temp_dir();
    let src = dir.path().join("ads_store.bin");
    std::fs::write(&src, b"main stream data").unwrap();
    let stream = format!("{}{}", src.display(), ":meta");
    std::fs::write(&stream, b"stored alternate payload").unwrap();

    let archive = dir.path().join("ads_store.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-os", "-m0", "-idq"])
        .arg(&archive)
        .arg("ads_store.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-os", "-idq", "--dest"])
        .arg(&out)
        .arg(&archive)
        .status()
        .unwrap();
    assert!(status.success());
    let restored = format!("{}{}", out.join("ads_store.bin").display(), ":meta");
    assert_eq!(
        std::fs::read(restored).unwrap(),
        b"stored alternate payload"
    );
}

/// `-p` streams are encrypted individually (`-os -ppw`); extraction with the
/// password restores them, extraction without it fails instead of writing
/// plaintext.
#[cfg(windows)]
#[test]
fn cli_save_streams_encrypts_with_password() {
    let dir = make_temp_dir();
    let src = dir.path().join("ads.bin");
    std::fs::write(&src, b"main stream data").unwrap();
    let stream = format!("{}{}", src.display(), ":secret");
    std::fs::write(&stream, b"encrypted alternate payload").unwrap();

    let archive = dir.path().join("ads_p.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-os", "-ppw", "-idq"])
        .arg(&archive)
        .arg("ads.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-os", "-ppw", "-idq", "--dest"])
        .arg(&out)
        .arg(&archive)
        .status()
        .unwrap();
    assert!(status.success());
    let restored = format!("{}{}", out.join("ads.bin").display(), ":secret");
    assert_eq!(
        std::fs::read(restored).unwrap(),
        b"encrypted alternate payload"
    );

    let no_pw = dir.path().join("out_no_pw");
    std::fs::create_dir_all(&no_pw).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-os", "-idq", "--dest"])
        .arg(&no_pw)
        .arg(&archive)
        .status()
        .unwrap();
    assert!(
        !status.success(),
        "extraction without the password must fail"
    );
    assert!(
        !no_pw.join("ads.bin").exists()
            || std::fs::read(format!("{}{}", no_pw.join("ads.bin").display(), ":secret")).is_err(),
        "no plaintext stream may be written without the password"
    );
}

// ── -oh hard links ──────────────────────────────────────────────────────────

/// `rar a -oh` stores the second path of a hard-link group as a redirect
/// (zero packed bytes) and extraction recreates one on-disk file; `-ma4`
/// has no redirect records and stores both files in full, like WinRAR.
#[cfg(any(unix, windows))]
#[test]
fn cli_hardlink_flag_stores_redirects() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("h1.txt"), b"hardlink body").unwrap();
    std::fs::hard_link(dir.path().join("h1.txt"), dir.path().join("h2.txt")).unwrap();

    let archive = dir.path().join("oh.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-oh", "-idq"])
        .arg(&archive)
        .args(["h1.txt", "h2.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let reader = rar_rs::ArchiveReader::open(&archive).unwrap();
    let packed = |name: &str| {
        reader
            .entry(reader.unique_entry(name).unwrap())
            .unwrap()
            .packed_size()
    };
    assert!(packed("h1.txt") > 0);
    assert_eq!(
        packed("h2.txt"),
        0,
        "the second hard link must be a redirect"
    );
    // WinRAR declares the hard-link member's size as the target file's size
    // (the link shares the same data).
    let declared = reader
        .entry(reader.unique_entry("h2.txt").unwrap())
        .unwrap()
        .unpacked_size();
    assert_eq!(
        declared,
        b"hardlink body".len() as u64,
        "a hard link must declare the target size"
    );

    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-idq", "--dest"])
        .arg(&out)
        .arg(&archive)
        .status()
        .unwrap();
    assert!(status.success());
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(out.join("h1.txt"))
            .unwrap();
        f.write_all(b"!").unwrap();
    }
    assert_eq!(
        std::fs::read(out.join("h2.txt")).unwrap(),
        b"hardlink body!",
        "extraction must recreate the hard link"
    );

    // RAR4 has no redirect records: `-ma4 -oh` stores both members fully.
    let archive4 = dir.path().join("oh4.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma4", "-oh", "-idq"])
        .arg(&archive4)
        .args(["h1.txt", "h2.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let reader4 = rar_rs::ArchiveReader::open(&archive4).unwrap();
    let packed4 = |name: &str| {
        reader4
            .entry(reader4.unique_entry(name).unwrap())
            .unwrap()
            .packed_size()
    };
    assert!(packed4("h1.txt") > 0 && packed4("h2.txt") > 0);
}

// ── -oi identical files ─────────────────────────────────────────────────────

/// `rar a -oi` stores the first identical file and a reference for the
/// rest (zero packed bytes); extraction restores the exact bytes. The
/// default 64 KiB threshold, `-oi1:<size>` overrides, `-oi-` and RAR4
/// (which has no redirect records) are covered too.
#[cfg(any(unix, windows))]
#[test]
fn cli_identical_flag_stores_references() {
    let dir = make_temp_dir();
    let data = pseudo_random_bytes(64 * 1024, 11);
    std::fs::write(dir.path().join("i1.bin"), &data).unwrap();
    std::fs::write(dir.path().join("i2.bin"), &data).unwrap();
    let other = pseudo_random_bytes(64 * 1024, 12);
    std::fs::write(dir.path().join("other.bin"), &other).unwrap();

    let archive = dir.path().join("oi.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-oi", "-idq"])
        .arg(&archive)
        .args(["i1.bin", "i2.bin", "other.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let reader = rar_rs::ArchiveReader::open(&archive).unwrap();
    let packed = |name: &str| {
        reader
            .entry(reader.unique_entry(name).unwrap())
            .unwrap()
            .packed_size()
    };
    assert!(packed("i1.bin") > 0);
    assert_eq!(
        packed("i2.bin"),
        0,
        "the second identical file is a reference"
    );
    assert!(
        packed("other.bin") > 0,
        "same-size different bytes are not referenced"
    );

    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-idq", "--dest"])
        .arg(&out)
        .arg(&archive)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read(out.join("i2.bin")).unwrap(), data);

    // -oi- disables the dedup.
    let off = dir.path().join("off.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-oi-", "-idq"])
        .arg(&off)
        .args(["i1.bin", "i2.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let reader = rar_rs::ArchiveReader::open(&off).unwrap();
    assert!(
        reader
            .entry(reader.unique_entry("i2.bin").unwrap())
            .unwrap()
            .packed_size()
            > 0
    );

    // RAR4 has no redirect records: -ma4 -oi stores both files in full.
    let rar4 = dir.path().join("oi4.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma4", "-oi", "-idq"])
        .arg(&rar4)
        .args(["i1.bin", "i2.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let reader = rar_rs::ArchiveReader::open(&rar4).unwrap();
    assert!(
        reader
            .entry(reader.unique_entry("i2.bin").unwrap())
            .unwrap()
            .packed_size()
            > 0
    );

    // -oi1:<minsize> lowers the 64 KiB default threshold.
    let small = pseudo_random_bytes(4096, 13);
    std::fs::write(dir.path().join("s1.bin"), &small).unwrap();
    std::fs::write(dir.path().join("s2.bin"), &small).unwrap();
    let lowered = dir.path().join("lowered.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-oi1:1k", "-idq"])
        .arg(&lowered)
        .args(["s1.bin", "s2.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let reader = rar_rs::ArchiveReader::open(&lowered).unwrap();
    assert_eq!(
        reader
            .entry(reader.unique_entry("s2.bin").unwrap())
            .unwrap()
            .packed_size(),
        0
    );
}

/// `-oi3` lists identical groups and creates no archive; `-oi4` lists the
/// bare duplicate names.
#[cfg(any(unix, windows))]
#[test]
fn cli_identical_listing_modes() {
    let dir = make_temp_dir();
    let data = pseudo_random_bytes(64 * 1024, 21);
    std::fs::write(dir.path().join("g1.bin"), &data).unwrap();
    std::fs::write(dir.path().join("g2.bin"), &data).unwrap();
    std::fs::write(dir.path().join("g3.bin"), &data).unwrap();
    std::fs::write(
        dir.path().join("unique.bin"),
        pseudo_random_bytes(64 * 1024, 22),
    )
    .unwrap();

    let dummy = dir.path().join("dummy.rar");
    let out = std::process::Command::new(RAR_CLI)
        .args(["a", "-oi3"])
        .arg(&dummy)
        .args(["g1.bin", "g2.bin", "g3.bin", "unique.bin"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("g1.bin") && text.contains("g3.bin"), "{text}");
    assert!(!text.contains("unique.bin"), "{text}");
    assert!(text.contains("2 found."), "{text}");
    assert!(!dummy.exists(), "-oi3 must not create an archive");

    let out = std::process::Command::new(RAR_CLI)
        .args(["a", "-oi4"])
        .arg(&dummy)
        .args(["g1.bin", "g2.bin", "g3.bin", "unique.bin"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("g2.bin") && text.contains("g3.bin"), "{text}");
    assert!(
        !text.contains("g1.bin"),
        "-oi4 skips the first file: {text}"
    );
    assert!(!dummy.exists(), "-oi4 must not create an archive");
}

// ── -om Mark of the Web, -me switch surface ─────────────────────────────────

/// `rar x -om` copies the archive's Zone.Identifier stream to extracted
/// files (zone only by default, every field with `-om1`, filtered by
/// `-om=<ext>`), and `unrar x` does the same.
#[cfg(windows)]
#[test]
fn cli_mark_of_the_web_propagation() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"body").unwrap();
    let archive = dir.path().join("motw.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let motw: &[u8] = b"[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl=https://example.com/p\r\n";
    let archive_stream = format!("{}{}", archive.display(), ":Zone.Identifier");
    std::fs::write(&archive_stream, motw).unwrap();

    let extract = |switch: Option<&str>, name: &str| {
        let out = dir.path().join(name);
        std::fs::create_dir_all(&out).unwrap();
        let mut command = std::process::Command::new(RAR_CLI);
        command.arg("x");
        if let Some(switch) = switch {
            command.arg(switch);
        }
        let status = command
            .args(["-idq", "--dest"])
            .arg(&out)
            .arg(&archive)
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::read(format!(
            "{}{}",
            out.join("f.txt").display(),
            ":Zone.Identifier"
        ))
        .ok()
    };

    assert_eq!(
        extract(Some("-om"), "zone").as_deref(),
        Some(b"[ZoneTransfer]\r\nZoneId=3\r\n".as_slice()),
        "-om propagates only the security zone"
    );
    assert_eq!(
        extract(Some("-om1"), "full").as_deref(),
        Some(motw),
        "-om1 copies every field"
    );
    assert_eq!(extract(None, "off"), None, "no switch, no propagation");
    assert_eq!(
        extract(Some("-om=txt"), "txt").as_deref(),
        Some(b"[ZoneTransfer]\r\nZoneId=3\r\n".as_slice()),
        "-om=txt matches the extension"
    );
    assert_eq!(
        extract(Some("-om=exe"), "exe"),
        None,
        "-om=exe must not match .txt"
    );

    let out = dir.path().join("unrar");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-om", "-idq", "--dest"])
        .arg(&out)
        .arg(&archive)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        std::fs::read(format!(
            "{}{}",
            out.join("f.txt").display(),
            ":Zone.Identifier"
        ))
        .unwrap(),
        b"[ZoneTransfer]\r\nZoneId=3\r\n"
    );
}

/// `-me<par>` (including the undocumented `-mes`) is accepted by every
/// command in both binaries, like WinRAR.
#[cfg(any(unix, windows))]
#[test]
fn cli_me_switch_is_accepted_everywhere() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"me").unwrap();
    let archive = dir.path().join("me.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-mes", "-idq"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    for bin in [RAR_CLI, UNRAR_CLI] {
        let status = std::process::Command::new(bin)
            .args(["t", "-mes", "-idq"])
            .arg(&archive)
            .status()
            .unwrap();
        assert!(status.success(), "{bin} t -mes must be accepted");
    }
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-mes", "-idq", "--dest"])
        .arg(&out)
        .arg(&archive)
        .status()
        .unwrap();
    assert!(status.success());
}

// ── -log name logs ──────────────────────────────────────────────────────────

/// `-log` writes archive and/or member names (default `rarinfo.log`), `P`
/// appends, `U` writes UTF-16LE, and it works for create, list, extract
/// and delete.
#[cfg(any(unix, windows))]
#[test]
fn cli_log_writes_archive_and_file_names() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f1.txt"), b"one").unwrap();
    std::fs::write(dir.path().join("f2.txt"), b"two").unwrap();
    let run = |args: &[&str]| {
        let status = std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    };
    let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();

    run(&["a", "-log=arc.txt", "-idq", "log.rar", "f1.txt", "f2.txt"]);
    assert_eq!(read("arc.txt"), "log.rar\r\n");

    run(&[
        "a",
        "-logf=files.txt",
        "-idq",
        "log2.rar",
        "f1.txt",
        "f2.txt",
    ]);
    assert_eq!(read("files.txt"), "f1.txt\r\nf2.txt\r\n");

    run(&["a", "-logAF=both.txt", "-idq", "log3.rar", "f1.txt"]);
    assert_eq!(read("both.txt"), "log3.rar\r\nf1.txt\r\n");

    run(&["a", "-log", "-idq", "log4.rar", "f1.txt"]);
    assert_eq!(read("rarinfo.log"), "log4.rar\r\n");

    // P appends instead of truncating.
    run(&["a", "-logP=arc.txt", "-idq", "log5.rar", "f2.txt"]);
    assert_eq!(read("arc.txt"), "log.rar\r\nlog5.rar\r\n");

    // U writes UTF-16LE (no BOM), like WinRAR.
    run(&["a", "-logU=utf16.txt", "-idq", "log6.rar", "f1.txt"]);
    let bytes = std::fs::read(dir.path().join("utf16.txt")).unwrap();
    let expected: Vec<u8> = "log6.rar\r\n"
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect();
    assert_eq!(bytes, expected);

    run(&["l", "-logf=listed.txt", "-idq", "log.rar"]);
    assert_eq!(read("listed.txt"), "f1.txt\r\nf2.txt\r\n");

    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    run(&[
        "x",
        "-logf=xf.txt",
        "-idq",
        "--dest",
        out.to_str().unwrap(),
        "log.rar",
    ]);
    assert_eq!(read("xf.txt"), "f1.txt\r\nf2.txt\r\n");

    run(&["d", "-logf=df.txt", "-idq", "log2.rar", "f2.txt"]);
    assert_eq!(read("df.txt"), "f2.txt\r\n");
}

/// UnRAR rejects `-log` like the official binary (exit 7), and an
/// unwritable log path fails with the create error code (9).
#[cfg(any(unix, windows))]
#[test]
fn cli_log_is_rejected_by_unrar_and_reports_unwritable_paths() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f1.txt"), b"one").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "log.rar", "f1.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let out = std::process::Command::new(UNRAR_CLI)
        .args(["t", "-log=ux.txt", "-idq", "log.rar"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7), "unrar must reject -log");
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("Unknown option: log=ux.txt"), "{text}");

    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-log=no-such-dir/x.txt", "-idq", "log2.rar", "f1.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(9), "unwritable log paths use exit 9");
}

// ── -mc filter policy ───────────────────────────────────────────────────────

/// `-mc-` disables the automatic delta/x86 filters, `-mcd+` forces delta
/// (matching what auto picks on ramp data), and the switch parser stays as
/// lenient as WinRAR's.
#[cfg(any(unix, windows))]
#[test]
fn cli_mc_filter_policy_controls_filters() {
    let dir = make_temp_dir();
    // A slow random walk (each byte moves by at most 2), which is delta's ideal
    // case: the difference stream is a five-symbol alphabet. LZSS alone gets
    // nothing out of it, because every position differs from the previous one.
    // A plain ramp cannot show the win: it compresses to a few hundred bytes
    // whether or not the filter runs (`match`es at the ramp's period), so
    // `-mc-` and auto tie and the assertion proves nothing.
    let mut ramp = vec![0u8; 64 * 1024];
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut value = 0u8;
    for byte in ramp.iter_mut() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        value = value.wrapping_add((state % 5) as u8).wrapping_sub(2);
        *byte = value;
    }
    std::fs::write(dir.path().join("ramp.bin"), &ramp).unwrap();

    let create = |spec: Option<&str>, archive: &str| {
        let mut command = std::process::Command::new(RAR_CLI);
        command.arg("a");
        if let Some(spec) = spec {
            command.arg(spec);
        }
        let status = command
            .args(["-m3", "-idq", archive, "ramp.bin"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{spec:?}");
        let reader = rar_rs::ArchiveReader::open(dir.path().join(archive)).unwrap();
        reader
            .entry(reader.unique_entry("ramp.bin").unwrap())
            .unwrap()
            .packed_size()
    };

    let auto = create(None, "auto.rar");
    let disabled = create(Some("-mc-"), "disabled.rar");
    let forced = create(Some("-mcd+"), "forced.rar");
    assert!(
        disabled > auto,
        "auto delta must beat disabled filters ({auto} vs {disabled})"
    );
    assert!(
        forced <= auto,
        "forced delta must be at least as good as auto on ramp data ({auto} vs {forced})"
    );

    // lenient forms stay accepted, like WinRAR's parser
    for spec in [
        "-mc5", "-mcz", "-mcl-", "-mcx", "-mcd6+", "-mc6d+", "-mce+", "-mcde+",
    ] {
        let packed = create(Some(spec), "lenient.rar");
        assert!(packed > 0, "{spec}");
    }

    // Forced x86 must still round-trip.
    let archive = dir.path().join("x86.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-mce+", "-idq"])
        .arg(&archive)
        .arg("ramp.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-idq", "--dest"])
        .arg(&out)
        .arg(&archive)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read(out.join("ramp.bin")).unwrap(), ramp);

    // RAR4 honors the same policy: forced delta beats disabled filters.
    let disabled4 = {
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", "-ma4", "-mc-", "-m3", "-idq", "r4off.rar", "ramp.bin"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        let reader = rar_rs::ArchiveReader::open(dir.path().join("r4off.rar")).unwrap();
        reader
            .entry(reader.unique_entry("ramp.bin").unwrap())
            .unwrap()
            .packed_size()
    };
    let forced4 = {
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", "-ma4", "-mcd+", "-m3", "-idq", "r4on.rar", "ramp.bin"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        let reader = rar_rs::ArchiveReader::open(dir.path().join("r4on.rar")).unwrap();
        reader
            .entry(reader.unique_entry("ramp.bin").unwrap())
            .unwrap()
            .packed_size()
    };
    assert!(
        forced4 < disabled4,
        "RAR4 forced delta must beat disabled filters ({disabled4} vs {forced4})"
    );

    // UnRAR accepts the switch as a no-op, like the official binary.
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["t", "-mc-", "-idq"])
        .arg(dir.path().join("auto.rar"))
        .status()
        .unwrap();
    assert!(status.success());
}

// ── command shapes: mf, lta/vta, extract -op/-kb/-or, -qo+/- ────────────────

/// `rar mf` archives the tree like `m` but leaves directories on disk and
/// removes only the files.
#[test]
fn cli_mf_moves_files_and_keeps_directories() {
    let dir = make_temp_dir();
    std::fs::create_dir_all(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("f1.txt"), b"one").unwrap();
    std::fs::write(dir.path().join("sub").join("f2.txt"), b"two").unwrap();

    let archive = dir.path().join("mf.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["mf", "-idq"])
        .arg(&archive)
        .args(["sub", "f1.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(dir.path().join("sub").is_dir(), "directories stay on disk");
    assert!(!dir.path().join("sub").join("f2.txt").exists());
    assert!(!dir.path().join("f1.txt").exists());
    assert_eq!(cli_names(&archive), ["f1.txt", "sub", "sub/f2.txt"]);
}

/// `m` / `mf` clean up with `symlink_metadata`, never `is_dir()`: a symbolic
/// link to a directory is unlinked as a link, and the target tree is never
/// walked — following it would delete files outside the archived tree.
#[cfg(unix)]
#[test]
fn cli_move_does_not_follow_symlinked_directories() {
    let dir = make_temp_dir();
    // The link target lives outside the archived tree and outside the archive.
    std::fs::create_dir_all(dir.path().join("outside")).unwrap();
    std::fs::write(dir.path().join("outside").join("keep.txt"), b"keep").unwrap();
    std::fs::create_dir_all(dir.path().join("tree")).unwrap();
    std::fs::write(dir.path().join("tree").join("f.txt"), b"tree").unwrap();
    std::os::unix::fs::symlink("../outside", dir.path().join("tree").join("link")).unwrap();

    // `mf` archives the tree, removes the files and leaves the directories;
    // the link inside is removed as a link, never entered.
    let archive = dir.path().join("mf-link.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["mf", "-idq"])
        .arg(&archive)
        .arg("tree")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "rar mf must succeed");
    assert!(
        !dir.path().join("tree").join("link").exists(),
        "the link itself is what gets removed"
    );
    assert!(
        dir.path().join("outside").join("keep.txt").exists(),
        "mf must not delete through the link"
    );

    // `m` on a link argument unlinks the link; `remove_dir_all` would fail on
    // the link path (ENOTDIR) and, with the result swallowed, leave it behind.
    std::os::unix::fs::symlink("outside", dir.path().join("linkdir")).unwrap();
    let archive = dir.path().join("m-link.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["m", "-idq"])
        .arg(&archive)
        .arg("linkdir")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "rar m must succeed");
    assert!(!dir.path().join("linkdir").exists(), "the link is removed");
    assert!(dir.path().join("outside").join("keep.txt").exists());
}

/// `m`/`mf` apply the same selection as `a` before deleting sources:
/// include/exclude masks, `@listfiles` and wildcards only archive and remove
/// the selected files.
#[test]
fn cli_move_applies_masks_listfiles_and_wildcards() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("keep.txt"), b"keep").unwrap();
    std::fs::write(dir.path().join("skip.log"), b"skip").unwrap();
    let archive = dir.path().join("exclude.rar");
    let output = std::process::Command::new(RAR_CLI)
        .args(["m", "-x*.log", "-idq"])
        .arg(&archive)
        .args(["keep.txt", "skip.log"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(cli_names(&archive), ["keep.txt"]);
    assert!(!dir.path().join("keep.txt").exists());
    assert!(dir.path().join("skip.log").exists());

    let dir = make_temp_dir();
    std::fs::write(dir.path().join("keep.log"), b"keep").unwrap();
    std::fs::write(dir.path().join("skip.txt"), b"skip").unwrap();
    let archive = dir.path().join("include.rar");
    let output = std::process::Command::new(RAR_CLI)
        .args(["m", "-n*.log", "-idq"])
        .arg(&archive)
        .args(["keep.log", "skip.txt"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(cli_names(&archive), ["keep.log"]);
    assert!(!dir.path().join("keep.log").exists());
    assert!(dir.path().join("skip.txt").exists());

    let dir = make_temp_dir();
    std::fs::write(dir.path().join("listed.txt"), b"listed").unwrap();
    std::fs::write(dir.path().join("other.txt"), b"other").unwrap();
    std::fs::write(dir.path().join("files.lst"), b"listed.txt\n").unwrap();
    let archive = dir.path().join("list.rar");
    let output = std::process::Command::new(RAR_CLI)
        .args(["m", "-idq"])
        .arg(&archive)
        .arg("@files.lst")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(cli_names(&archive), ["listed.txt"]);
    assert!(!dir.path().join("listed.txt").exists());
    assert!(dir.path().join("other.txt").exists());
    assert!(dir.path().join("files.lst").exists());

    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"b").unwrap();
    std::fs::write(dir.path().join("c.log"), b"c").unwrap();
    let archive = dir.path().join("wild.rar");
    let output = std::process::Command::new(RAR_CLI)
        .args(["m", "-idq"])
        .arg(&archive)
        .arg("*.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(cli_names(&archive), ["a.txt", "b.txt"]);
    assert!(!dir.path().join("a.txt").exists());
    assert!(!dir.path().join("b.txt").exists());
    assert!(dir.path().join("c.log").exists());

    let dir = make_temp_dir();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub/f.txt"), b"f").unwrap();
    let archive = dir.path().join("dot.rar");
    let output = std::process::Command::new(RAR_CLI)
        .args(["m", "-idq"])
        .arg(&archive)
        .arg("./sub/f.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(cli_names(&archive), ["sub/f.txt"]);
    assert!(!dir.path().join("sub/f.txt").exists());
}

/// `lta` / `vta` are accepted aliases of `lt` / `vt`.
#[test]
fn cli_lta_vta_aliases_accepted() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f1.txt"), b"one").unwrap();
    let archive = dir.path().join("lt.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("f1.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    for command in ["lt", "lta", "vt", "vta", "lb", "vb"] {
        let out = std::process::Command::new(RAR_CLI)
            .args([command])
            .arg(&archive)
            .output()
            .unwrap();
        assert!(out.status.success(), "{command}");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("f1.txt"), "{command}: {text}");
    }
}

/// `rar x` honors `-op<path>` (output path), `-kb` (keep broken) and `-or`
/// (auto-rename), like UnRAR.
#[test]
fn cli_extract_op_kb_or_switches() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f1.txt"), b"one").unwrap();
    let archive = dir.path().join("x.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("f1.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    // -op<path> overrides --dest.
    let out = dir.path().join("by-op");
    let status = std::process::Command::new(RAR_CLI)
        .arg("x")
        .arg(format!("-op{}", out.display()))
        .args(["-idq", "--dest"])
        .arg(dir.path().join("unused"))
        .arg(&archive)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(out.join("f1.txt").exists());

    // -or renames an existing destination, -kb is accepted.
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-or", "-kb", "-idq", "--dest"])
        .arg(&out)
        .arg(&archive)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(out.join("f1(1).txt").exists(), "-or must create f1(1).txt");
}

/// `rar info` reports whether the main header declares a quick-open record.
#[test]
fn cli_info_reports_quick_open_presence() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f1.txt"), b"one").unwrap();
    for (switch, name, expected) in [
        ("-qo+", "qo.rar", "Quick open: yes"),
        ("-qo-", "noqo.rar", "Quick open: no"),
    ] {
        let archive = dir.path().join(name);
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", switch, "-idq"])
            .arg(&archive)
            .arg("f1.txt")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{switch}");
        let out = std::process::Command::new(RAR_CLI)
            .args(["info"])
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(out.status.success());
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains(expected),
            "{switch}: expected {expected:?} in {stdout}"
        );
    }
}

/// `-qo+` / `-qo-` are accepted (quick-open on/off).
#[test]
fn cli_qo_plus_and_minus_accepted() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f1.txt"), b"one").unwrap();
    for (switch, name) in [("-qo+", "qo.rar"), ("-qo-", "noqo.rar")] {
        let archive = dir.path().join(name);
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", switch, "-idq"])
            .arg(&archive)
            .arg("f1.txt")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{switch}");
        assert_eq!(cli_names(&archive), ["f1.txt"]);
    }
}

// ── a -f / a -u / a -k / -z, -ol- ───────────────────────────────────────────

/// `rar a -f` freshens (existing members only) and `rar a -u` updates (adds
/// missing members too), like the `f` / `u` commands.
#[test]
fn cli_create_freshen_update_switches() {
    let dir = make_temp_dir();
    let f1 = dir.path().join("f1.txt");
    std::fs::write(&f1, b"one").unwrap();
    // Pin the archived mtime instead of sleeping past a wall-clock second.
    set_mtime(&f1, std::time::Duration::from_secs(1_700_000_000));
    let base = dir.path().join("base.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&base)
        .arg("f1.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    std::fs::write(&f1, b"one-newer").unwrap();
    set_mtime(&f1, std::time::Duration::from_secs(1_700_000_002));
    std::fs::write(dir.path().join("f2.txt"), b"two").unwrap();

    // -f: only the existing f1 is replaced, f2 stays out.
    let freshened = dir.path().join("freshen.rar");
    std::fs::copy(&base, &freshened).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-f", "-idq"])
        .arg(&freshened)
        .args(["f1.txt", "f2.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&freshened), ["f1.txt"]);

    // -u: f2 is added and f1 updated.
    let updated = dir.path().join("update.rar");
    std::fs::copy(&base, &updated).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-u", "-idq"])
        .arg(&updated)
        .args(["f1.txt", "f2.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&updated), ["f1.txt", "f2.txt"]);
}

/// `rar a -k` locks the new archive (delete then fails with exit 4) and
/// `-z<file>` attaches an archive comment.
#[test]
fn cli_create_lock_and_comment_switches() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f1.txt"), b"one").unwrap();
    std::fs::write(dir.path().join("comment.txt"), b"archive comment").unwrap();
    let archive = dir.path().join("locked.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-k", "-zcomment.txt", "-idq"])
        .arg(&archive)
        .arg("f1.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let out = std::process::Command::new(RAR_CLI)
        .args(["cw", "locked.rar"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"archive comment");

    let status = std::process::Command::new(RAR_CLI)
        .args(["d", "-idq", "locked.rar", "f1.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(4), "locked archives use exit 4");
}

/// `-ol-` skips symbolic links when archiving and when extracting.
#[cfg(unix)]
#[test]
fn cli_skip_links_switch() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("target.txt"), b"target").unwrap();
    std::os::unix::fs::symlink("target.txt", dir.path().join("lnk.txt")).unwrap();

    let with_links = dir.path().join("links.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ol", "-idq"])
        .arg(&with_links)
        .args(["target.txt", "lnk.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&with_links), ["lnk.txt", "target.txt"]);

    let without = dir.path().join("nolinks.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ol-", "-idq"])
        .arg(&without)
        .args(["target.txt", "lnk.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&without), ["target.txt"]);

    // Extracting the -ol archive with -ol- skips the link member.
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-ol-", "-idq", "--dest"])
        .arg(&out)
        .arg(&with_links)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(
        !out.join("lnk.txt").exists(),
        "-ol- must skip link extraction"
    );
    assert!(out.join("target.txt").exists());
}

/// `-ol-` links are never reported as skipped, even when their destination
/// already exists: the skip-existing policy does not apply to members the
/// switch refuses to write.
#[cfg(unix)]
#[test]
fn cli_skip_links_does_not_report_skipped_links() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("target.txt"), b"target").unwrap();
    std::os::unix::fs::symlink("target.txt", dir.path().join("lnk.txt")).unwrap();
    let archive = dir.path().join("links.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ol", "-idq"])
        .arg(&archive)
        .args(["target.txt", "lnk.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let out = dir.path().join("out");
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-idq", "--dest"])
        .arg(&out)
        .arg(&archive)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(out.join("lnk.txt").exists());

    // The second run sees an existing destination for both members. Nothing is
    // written (`target.txt` is skipped, the link is refused by `-ol-`), so the
    // run ends like WinRAR's "No files to extract" (exit 10, official UnRAR
    // parity) — but the link must stay out of the skip report.
    let output = std::process::Command::new(RAR_CLI)
        .args(["x", "-ol-", "--dest"])
        .arg(&out)
        .arg(&archive)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(10),
        "an all-skipped extraction exits 10, like WinRAR"
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("No files to extract"), "{text}");
    assert!(
        !text.contains("Skipping") && !text.contains("lnk.txt"),
        "-ol- links must stay out of the skip report: {text}"
    );
}

/// Windows/interactive no-op switches are accepted by every command of
/// both binaries, like WinRAR's parser (`-vd` is the documented exception:
/// it is rejected because it would erase removable media).
#[test]
fn cli_noop_switches_accepted_everywhere() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f1.txt"), b"one").unwrap();
    let archive = dir.path().join("noop.rar");
    let switches = [
        "-ac", "-ai", "-ao", "-dh", "-oc", "-oni", "-ri1:1", "-vp", "-ioff", "-isnd", "-ieml",
        "-mlp", "-ams", "-amr", "-scuc",
    ];

    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .args(switches)
        .arg(&archive)
        .arg("f1.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "create with the no-op switches");

    for switch in switches {
        for bin in [RAR_CLI, UNRAR_CLI] {
            let status = std::process::Command::new(bin)
                .args(["t", "-idq", switch])
                .arg(&archive)
                .status()
                .unwrap();
            assert!(status.success(), "{bin} t {switch}");
        }
    }
}

/// Long-form `--mark-web` / `--identical` / `--log-errors` take their value
/// only with `=`; the following positional must stay the archive path
/// instead of being swallowed as the option's value.
#[test]
fn cli_optional_value_long_options_keep_the_positional() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f1.txt"), b"one").unwrap();
    let archive = dir.path().join("optval.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "--mark-web", "--identical", "--log-errors"])
        .arg(&archive)
        .arg("f1.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(
        status.success(),
        "bare long options must not eat the archive path"
    );
    assert_eq!(cli_names(&archive), ["f1.txt"]);
}

/// Listing prefers the RAR5 quick-open record (like WinRAR): a `-qo` archive
/// whose real file header is corrupt still lists, because the headers cached
/// in the QO record are used instead of a full scan. The same archive without
/// `-qo` has no record to fall back on and fails.
#[test]
fn cli_listing_uses_the_quick_open_record() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f1.txt"), b"one").unwrap();
    std::fs::write(dir.path().join("f2.txt"), b"two").unwrap();

    let qo = dir.path().join("qo.rar");
    let plain = dir.path().join("plain.rar");
    for (archive, extra) in [(&qo, Some("-qo+")), (&plain, None)] {
        let mut command = std::process::Command::new(RAR_CLI);
        command.args(["a", "-m0", "-idq"]);
        if let Some(extra) = extra {
            command.arg(extra);
        }
        let status = command
            .arg(archive)
            .args(["f1.txt", "f2.txt"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success());

        // Corrupt the first *real* file header (the one stored before the QO
        // record caches a copy of it).
        let mut bytes = std::fs::read(archive).unwrap();
        let pos = bytes
            .windows(6)
            .position(|window| window == b"f1.txt")
            .expect("f1 header name");
        bytes[pos] ^= 0xFF;
        std::fs::write(archive, &bytes).unwrap();
    }

    // With the record: the cached headers list both members.
    let list = std::process::Command::new(RAR_CLI)
        .args(["lb"])
        .arg(&qo)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "listing must come from the quick-open record:\n{}",
        String::from_utf8_lossy(&list.stderr)
    );
    let names = String::from_utf8_lossy(&list.stdout);
    assert!(
        names.contains("f1.txt") && names.contains("f2.txt"),
        "{names}"
    );

    // Without the record: the corrupt header aborts the full scan.
    let list = std::process::Command::new(RAR_CLI)
        .args(["lb"])
        .arg(&plain)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        list.status.code(),
        Some(3),
        "a full scan must hit the corrupt header"
    );
}

/// Service-block listing: WinRAR's technical modes show NTFS streams (`lt`),
/// `lta`/`vta` add the `Service: EOF` marker, and the `a` modifier adds a
/// stream row to the single-line modes (`la`/`lba`).
#[cfg(windows)]
#[test]
fn cli_service_block_listing_shows_ntfs_streams() {
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let file = src.join("f.txt");
    std::fs::write(&file, b"main").unwrap();
    std::fs::write(format!("{}:ads", file.display()), b"stream payload").unwrap();

    let archive = dir.path().join("s.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-os", "-m0", "-idq"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(&src)
        .status()
        .unwrap();
    assert!(status.success());

    let list = |command: &str| {
        let out = std::process::Command::new(RAR_CLI)
            .arg(command)
            .arg(&archive)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let lt = list("lt");
    assert!(lt.contains("Name: STM"), "{lt}");
    assert!(lt.contains("Target: :ads"), "{lt}");
    assert!(!lt.contains("Service: EOF"), "{lt}");
    assert!(list("lta").contains("Service: EOF"));
    assert!(list("lba").contains("STM:ads"));
    assert!(list("la").contains("STM:ads"));
    assert!(!list("lb").contains("STM"));
    assert!(!list("l").contains("STM"));
}

/// Windows member names that Win32 would normalize (`report.`) or route to a
/// device (`aux`) are corrected the way WinRAR's default does — instead of
/// aborting the whole run with a `Security` error — and `-oni` keeps an exact
/// device name as written.
#[cfg(windows)]
#[test]
fn cli_windows_hostile_names_are_corrected() {
    let dir = make_temp_dir();
    let archive = dir.path().join("names.rar");
    {
        let mut writer = rar_rs::ArchiveWriter::create(&archive).unwrap();
        for (i, name) in ["aux", "aux.txt", "report.", "foo:bar", "sub./x.txt"]
            .iter()
            .enumerate()
        {
            writer
                .add_bytes_with(
                    name,
                    format!("c{i}").as_bytes(),
                    rar_rs::EntryWriteOptions::new(),
                )
                .unwrap();
        }
        writer.finish().unwrap();
    }

    let dest = dir.path().join("out");
    std::fs::create_dir_all(&dest).unwrap();
    let output = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-o+", "-idq", "--dest"])
        .arg(&dest)
        .arg(&archive)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "hostile names must extract, not abort: {}\n{}{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // WinRAR warns about a corrected device name on stderr, even under `-idq`.
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("Attempting to correct the invalid file or directory name"),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut names: Vec<String> = std::fs::read_dir(&dest)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["_aux", "aux.txt", "foo_bar", "report_", "sub_"]);
    assert!(dest.join("sub_").join("x.txt").is_file(), "nested member");

    // `-oni` keeps the exact device name as written.
    let oni = dir.path().join("oni");
    std::fs::create_dir_all(&oni).unwrap();
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-o+", "-idq", "-oni", "--dest"])
        .arg(&oni)
        .arg(&archive)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(
        oni.join("aux").is_file(),
        "-oni must keep the device name literal"
    );
}

/// A file member whose destination is a non-empty directory is WinRAR's
/// create error (exit 9), not the generic fatal 2 it used to be.
#[test]
fn cli_non_empty_directory_is_a_create_error() {
    let dir = make_temp_dir();
    let archive = dir.path().join("a.rar");
    {
        let mut writer = rar_rs::ArchiveWriter::create(&archive).unwrap();
        writer
            .add_bytes_with("f.txt", b"payload", rar_rs::EntryWriteOptions::new())
            .unwrap();
        writer.finish().unwrap();
    }
    let dest = dir.path().join("out");
    std::fs::create_dir_all(dest.join("f.txt")).unwrap();
    std::fs::write(dest.join("f.txt").join("inner"), b"x").unwrap();

    let out = std::process::Command::new(RAR_CLI)
        .args(["x", "-o+", "-idq", "--dest"])
        .arg(&dest)
        .arg(&archive)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(9),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A header-encrypted archive opened with no password exits 12 (password
/// required) in 7.23, while a wrong password stays 11.
#[test]
fn cli_missing_password_exits_12_like_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"body").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-hpsecret", "-idq", "hp.rar", "f.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let status = std::process::Command::new(RAR_CLI)
        .args(["t", "-idq", "hp.rar"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(
        status.code(),
        Some(12),
        "a missing password must exit 12 like Rar.exe"
    );

    let status = std::process::Command::new(RAR_CLI)
        .args(["t", "-pwrong", "-idq", "hp.rar"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(11), "a wrong password must exit 11");
}

/// Library error categories survive the CLI's error seam: a wrong password and
/// a locked archive keep exit 11 / 4 on every command, not only the ones whose
/// path already used the typed conversion.
#[test]
fn cli_library_error_categories_reach_the_exit_code() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"body").unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
            .status
            .code()
    };

    // Wrong password on a header-encrypted archive (`u` used to exit 2).
    assert!(run(&["a", "-hpsecret", "-idq", "hp.rar", "f.txt"]).is_some_and(|c| c == 0));
    assert_eq!(
        run(&["u", "-pwrong", "-idq", "hp.rar", "f.txt"]),
        Some(11),
        "wrong password must be exit 11"
    );

    // Locked archive (`u`/`ch`/`c` used to exit 2).
    assert!(run(&["a", "-idq", "locked.rar", "f.txt"]).is_some_and(|c| c == 0));
    assert!(run(&["k", "-idq", "locked.rar"]).is_some_and(|c| c == 0));
    // Make the source newer than the archived copy so `u` actually plans a
    // replacement (and therefore hits the locked archive).
    let source = dir.path().join("f.txt");
    std::fs::write(&source, b"changed").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(30))
        .unwrap();
    assert_eq!(
        run(&["u", "-idq", "locked.rar", "f.txt"]),
        Some(4),
        "u on a locked archive must be exit 4"
    );
    assert_eq!(
        run(&["ch", "-cu", "-idq", "locked.rar"]),
        Some(4),
        "ch on a locked archive must be exit 4"
    );
    std::fs::write(dir.path().join("c.txt"), b"note").unwrap();
    assert_eq!(
        run(&["c", "-zc.txt", "-idq", "locked.rar"]),
        Some(4),
        "c on a locked archive must be exit 4"
    );
}

// ── Coverage gaps: -op, -ag, @list files ───────────────────────────────────

/// `-op<path>` overrides the extraction base and creates it when missing. The
/// three switches below had no end-to-end test: `-op` had none at all, `-ag` was
/// only covered as a unit test of its formatter, and `@list` files were reached
/// through a single call site.
#[test]
fn cli_output_path_overrides_the_extraction_base() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"alpha").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"beta").unwrap();
    let archive = dir.path().join("op.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .args(["a.txt", "b.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let out = dir.path().join("chosen");
    assert!(!out.exists(), "the output directory must not exist yet");
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-y", "-idq"])
        .arg(format!("-op{}", out.display()))
        .arg(&archive)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"alpha");
    assert_eq!(std::fs::read(out.join("b.txt")).unwrap(), b"beta");
    assert!(
        !dir.path().join("a.txt.1").exists(),
        "members must not also land in the working directory"
    );
}

/// Two halves of the same pipeline, `common::switches_after_command`.
///
/// `drop_undeclared` keeps root globals plus the options the *invoked*
/// subcommand declares, and drops everything else. A declared option that
/// stops surviving there disappears silently - no clap error, no output
/// difference except the missing effect - which is what hid `x --exclude=…`
/// for so long (it was only ever declared on `ExtractArgs`, and declaring it
/// there did not reach the command). Both spellings of the command must
/// therefore behave identically, and the leniency WinRAR shows toward
/// switches it does not know must stay deliberate, not accidental.
#[test]
fn cli_alias_and_unknown_switches_resolve_like_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"alpha").unwrap();
    let archive = dir.path().join("a.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    // `--stdout` (like `-so`) is declared only on the extract subcommands.
    for command in ["x", "extract"] {
        let out = std::process::Command::new(RAR_CLI)
            .args([command, "-y", "--stdout"])
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{command} --stdout failed");
        assert!(
            out.stdout.windows(5).any(|window| window == b"alpha"),
            "{command} --stdout must print the member instead of writing it"
        );
    }

    // `rar x -zzz a.rar` extracts and exits 0 in WinRAR 7.23; keep that.
    for command in ["x", "extract"] {
        let out = dir.path().join(format!("out-{command}"));
        let status = std::process::Command::new(RAR_CLI)
            .args([command, "-y", "-idq", "-zzz"])
            .arg(format!("-op{}", out.display()))
            .arg(&archive)
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{command} -zzz must be ignored");
        assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), b"alpha");
    }
}

#[test]
fn cli_auto_name_stamps_the_archive_name() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"alpha").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-agYYYYMMDD", "stamped.rar", "a.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let created: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("stamped") && name.ends_with(".rar"))
        .collect();
    assert_eq!(created.len(), 1, "one stamped archive, got {created:?}");
    let stamp = &created[0]["stamped".len()..created[0].len() - ".rar".len()];
    assert_eq!(stamp.len(), 8, "YYYYMMDD stamp in {}", created[0]);
    assert!(stamp.chars().all(|c| c.is_ascii_digit()), "{}", created[0]);
}

#[test]
fn cli_list_file_expands_exclusions() {
    let dir = make_temp_dir();
    for name in ["keep.txt", "drop.txt", "other.log"] {
        std::fs::write(dir.path().join(name), b"data").unwrap();
    }
    let archive = dir.path().join("list.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .args(["keep.txt", "drop.txt", "other.log"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    // CRLF line endings and a blank line, which a list written on Windows (or
    // hand-edited) will contain.
    let excludes = dir.path().join("excl.txt");
    std::fs::write(&excludes, "drop.txt\r\n\r\n*.log\r\n").unwrap();
    let out = dir.path().join("excluded");
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-y", "-idq"])
        .arg(format!("-x@{}", excludes.display()))
        .arg(format!("-op{}", out.display()))
        .arg(&archive)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(out.join("keep.txt").exists(), "keep.txt must be extracted");
    assert!(!out.join("drop.txt").exists(), "drop.txt excluded by name");
    assert!(
        !out.join("other.log").exists(),
        "other.log excluded by mask"
    );
}

/// `-?` is the help alias shared with the official tools: it prints the same
/// pages as `--help` and exits 0, with or without a subcommand, in both
/// binaries. WinRAR's manual documents `-?` as "display help on commands and
/// switches", which clap renders for `--help`, so `-?` is translated onto it.
/// The short WinRAR spellings are the canonical subcommand names; long
/// names such as `create` or `extract` remain hidden aliases.
#[test]
fn cli_question_mark_prints_help_like_dash_dash_help() {
    let run_output =
        |bin: &str, args: &[&str]| std::process::Command::new(bin).args(args).output().unwrap();

    for (bin, label) in [(RAR_CLI, "rar"), (UNRAR_CLI, "unrar")] {
        let root = run_output(bin, &["--help"]);
        assert_eq!(root.status.code(), Some(0), "{label} --help exits 0");
        let root_text = String::from_utf8_lossy(&root.stdout);
        assert!(root_text.contains("\n  a ") || root_text.contains("\n  x "));
        assert!(root_text.contains("\n  l"), "{root_text}");
        assert!(!root_text.contains("[alias"), "{root_text}");
        assert!(root_text.contains("\n  -idq"), "{root_text}");
        assert!(!root_text.contains("\n      --quiet"), "{root_text}");
        assert_eq!(root_text.matches("\nOptions:\n").count(), 1, "{root_text}");

        // Bare `-?`, no subcommand: full root help, exit 0, identical to
        // `--help`.
        let bare = run_output(bin, &["-?"]);
        assert_eq!(bare.status.code(), Some(0), "{label} -? exits 0");
        assert_eq!(bare.stdout, root.stdout, "{label} -? == --help");

        // `-?` before a subcommand stays at root scope and prints the root
        // help (clap's help has priority over the command).
        let before = run_output(bin, &["-?", "l"]);
        assert_eq!(before.status.code(), Some(0), "{label} -? l exits 0");
        assert_eq!(before.stdout, root.stdout, "{label} -? l == --help");

        // After a subcommand, `-?` reaches clap (it is never dropped like an
        // undeclared option) and prints the subcommand's help, matching
        // `--help` and `-h`.
        let sub = run_output(bin, &["l", "-?"]);
        assert_eq!(sub.status.code(), Some(0), "{label} l -? exits 0");
        assert_eq!(
            sub.stdout,
            run_output(bin, &["l", "--help"]).stdout,
            "{label} l -? == l --help"
        );
        assert_eq!(
            sub.stdout,
            run_output(bin, &["l", "-h"]).stdout,
            "{label} l -? == l -h"
        );
    }
}
