//! SFX creation, conversion and console stub behaviour.

#[allow(unused_imports)]
use crate::support::{
    RAR_CLI, UNRAR_CLI, copy_sfx_stub, make_temp_dir, pseudo_random_bytes, secure_module,
    status_retrying_busy,
};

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
    secure_module(&module);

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

/// An SFX payload beyond the old 8 MiB scan window must still be found and
/// extracted; file-backed detection scans the stream instead of a fixed head.
#[test]
fn cli_sfx_payload_past_legacy_scan_window_is_found() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"large sfx payload").unwrap();
    let module = dir.path().join("module.sfx");
    let mut stub = vec![0u8; rar_rs::detect::SFX_SCAN_LIMIT + 4096];
    stub[..2].copy_from_slice(b"MZ");
    std::fs::write(&module, stub).unwrap();
    secure_module(&module);

    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "base.rar", "f.txt"])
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
    assert!(
        status.success(),
        "s must accept a stub past the legacy scan window"
    );

    let sfx = dir.path().join(format!("base.{}", sfx_ext()));
    let out = std::process::Command::new(RAR_CLI)
        .args(["l", "-idq"])
        .arg(&sfx)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "rar l must classify a large-stub SFX: {out:?}"
    );

    let dest = dir.path().join("out");
    std::fs::create_dir_all(&dest).unwrap();
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-idq"])
        .arg(&sfx)
        .args(["--dest"])
        .arg(&dest)
        .status()
        .unwrap();
    assert!(
        status.success(),
        "unrar x must find the payload past a large stub"
    );
    assert_eq!(
        std::fs::read(dest.join("f.txt")).unwrap(),
        b"large sfx payload"
    );
}

/// `rar s-` on a non-RAR file reports WinRAR's `Bad archive` no-op (exit 0)
/// without writing a bogus `.rar`; a file that merely contains the RAR
/// signature is rejected without slicing it.
#[test]
fn cli_sfx_strip_rejects_non_archive() {
    let dir = make_temp_dir();

    // (a) an executable with no RAR signature at all
    std::fs::write(dir.path().join("nosfx.exe"), b"MZ just a program").unwrap();
    let out = std::process::Command::new(RAR_CLI)
        .args(["s-", "nosfx.exe"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("ERROR: Bad archive nosfx.exe"), "{out:?}");
    assert!(
        !dir.path().join("nosfx.rar").exists(),
        "s- must not write a bogus .rar"
    );

    // (b) an executable that merely contains the 8-byte RAR5 signature
    let mut fake = vec![0x41u8; 64];
    fake.extend_from_slice(b"Rar!\x1a\x07\x01\x00");
    fake.extend_from_slice(&[0x42u8; 64]);
    std::fs::write(dir.path().join("fake.exe"), &fake).unwrap();
    let out = std::process::Command::new(RAR_CLI)
        .args(["s-", "fake.exe"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("Unexpected end of archive")
            && stderr.contains("Main archive header is corrupt")
            && stderr.contains("ERROR: Bad archive fake.exe"),
        "{out:?}"
    );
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
    secure_module(&module);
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
    secure_module(&module);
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
        .arg(copy_sfx_stub(dir.path()))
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
        .arg(copy_sfx_stub(dir.path()))
        .arg("base.rar")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "s must convert with our stub");

    let bytes = std::fs::read(dir.path().join(format!("base.{}", sfx_ext()))).unwrap();
    let start = rar_rs::detect::find_archive_start(&bytes, rar_rs::detect::SFX_SCAN_LIMIT)
        .expect("the embedded payload must be detected");
    assert_eq!(start.family, rar_rs::detect::ArchiveFamily::Rar15To40);
    assert!(start.offset > 0, "the module prefix must be skipped");
    assert_eq!(Some(start.offset), rar_rs::sfx_offset_of(&bytes));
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
        .env("RAR_SFX_STUB", copy_sfx_stub(dir.path()))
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
        .env("RAR_SFX_STUB", copy_sfx_stub(dir.path()))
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
        .env("RAR_SFX_STUB", copy_sfx_stub(dir.path()))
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
        .env("RAR_SFX_STUB", copy_sfx_stub(dir.path()))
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
        .env("RAR_SFX_STUB", copy_sfx_stub(dir.path()))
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

/// Missing SFX inputs exit 10; `s-` on a plain archive is a no-op (exit 0)
/// and writes no bogus `.plain.rar` copy.
#[test]
fn cli_sfx_missing_input_and_plain_strip_are_noops() {
    let dir = make_temp_dir();
    for command in ["s", "s-"] {
        let out = std::process::Command::new(RAR_CLI)
            .args([command, "-idq", "missing.rar"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(10), "{command}: {out:?}");
    }
    std::fs::write(dir.path().join("a.txt"), b"x").unwrap();
    assert!(
        std::process::Command::new(RAR_CLI)
            .args(["a", "-idq", "plain.rar", "a.txt"])
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    let out = std::process::Command::new(RAR_CLI)
        .args(["s-", "-idq", "plain.rar"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(!dir.path().join("plain.rar.plain.rar").exists());
}
