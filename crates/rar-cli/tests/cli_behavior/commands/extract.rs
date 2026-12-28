//! Extraction flags and size guards.

#[allow(unused_imports)]
use crate::support::{
    RAR_CLI, UNRAR_CLI, make_temp_dir, pseudo_random_bytes, sfx_stub, status_retrying_busy,
};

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

/// `--max-unpacked` / `--max-total-unpacked`: optional ceilings on the bytes
/// an extraction may write. Like WinRAR 7.30, size is unlimited by default; a
/// positive switch opts in, and an oversized member (or run) fails with the
/// limit exit code instead of filling the disk, which is the CLI's guard
/// against a decompression bomb. `0` (or omitting the switch) means unlimited.
/// Both binaries accept the switches, and a per-member cap larger than the
/// total cap is a usage error rather than a silent no-op.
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

    // `0` removes a cap for a trusted archive (here: both caps).
    let unlimited = dir.path().join("unlimited");
    let status = std::process::Command::new(RAR_CLI)
        .args([
            "x",
            "--max-unpacked",
            "0",
            "--max-total-unpacked",
            "0",
            "-idq",
        ])
        .arg(&archive)
        .arg("--dest")
        .arg(&unlimited)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "explicit 0 must remove the size caps");
    assert_eq!(
        std::fs::read(unlimited.join("a.txt")).unwrap(),
        payload.as_bytes()
    );
}

/// WinRAR's `-limd<size>`: cumulative disk-write limit with official exit
/// code 15 and exact stderr diagnostics. Skipped earlier files count, the
/// offending member is not created, and quiet modes behave like WinRAR 7.30.
#[test]
fn cli_limd_matches_winrar_disk_write_limit() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.bin"), vec![b'a'; 1000]).unwrap();
    std::fs::write(dir.path().join("b.bin"), vec![b'b'; 1000]).unwrap();
    let archive = dir.path().join("limd.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .args(["a.bin", "b.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let out = dir.path().join("out");
    let result = std::process::Command::new(RAR_CLI)
        .args(["x", "-y", "-limd1500"])
        .arg(&archive)
        .arg("--dest")
        .arg(&out)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(15));
    assert!(out.join("a.bin").exists());
    assert!(!out.join("b.bin").exists());
    assert_eq!(
        result.stderr,
        b"\r\nDisk write limit exceeded. Allowed 1500 bytes, current 2000 bytes."
    );
    assert!(
        String::from_utf8_lossy(&result.stdout).contains("Program aborted"),
        "stdout: {:?}",
        String::from_utf8_lossy(&result.stdout)
    );

    // `-idq`: stderr diagnostic stays, stdout (including Program aborted) is
    // silent. `-inul` hides both.
    let quiet_out = dir.path().join("quiet");
    let quiet = std::process::Command::new(RAR_CLI)
        .args(["x", "-y", "-limd1500", "-idq"])
        .arg(&archive)
        .arg("--dest")
        .arg(&quiet_out)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(quiet.status.code(), Some(15));
    assert!(quiet.stdout.is_empty());
    assert_eq!(
        quiet.stderr,
        b"\r\nDisk write limit exceeded. Allowed 1500 bytes, current 2000 bytes."
    );

    let silent_out = dir.path().join("silent");
    let silent = std::process::Command::new(RAR_CLI)
        .args(["x", "-y", "-limd1500", "-inul"])
        .arg(&archive)
        .arg("--dest")
        .arg(&silent_out)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(silent.status.code(), Some(15));
    assert!(silent.stdout.is_empty());
    assert!(silent.stderr.is_empty());
    assert!(silent_out.join("a.bin").exists());

    // `unrar` shares the same contract and exit code.
    let unrar_out = dir.path().join("unrar-out");
    let unrar = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-y", "-limd1500"])
        .arg(&archive)
        .arg("--dest")
        .arg(&unrar_out)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(unrar.status.code(), Some(15));
    assert!(unrar_out.join("a.bin").exists());
    assert!(!unrar_out.join("b.bin").exists());
    assert_eq!(
        unrar.stderr,
        b"\r\nDisk write limit exceeded. Allowed 1500 bytes, current 2000 bytes."
    );

    // `p` streams the first member, then aborts before the second, with no
    // extra trailer bytes on stdout.
    let p = std::process::Command::new(RAR_CLI)
        .args(["p", "-limd1500"])
        .arg(&archive)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(p.status.code(), Some(15));
    assert_eq!(p.stdout, vec![b'a'; 1000]);
    assert_eq!(
        p.stderr,
        b"\r\nDisk write limit exceeded. Allowed 1500 bytes, current 2000 bytes."
    );

    // Bare `-limd` and `-limd0` mean unlimited.
    let unlimited = dir.path().join("unlimited");
    let ok = std::process::Command::new(RAR_CLI)
        .args(["x", "-y", "-limd"])
        .arg(&archive)
        .arg("--dest")
        .arg(&unlimited)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        ok.status.success(),
        "stderr: {:?}",
        String::from_utf8_lossy(&ok.stderr)
    );
    assert_eq!(
        std::fs::read(unlimited.join("b.bin")).unwrap(),
        vec![b'b'; 1000]
    );
}
