//! Diagnostics and readable data from truncated or corrupt archives.

use crate::support::{RAR_CLI, make_temp_dir};

#[test]
fn keep_broken_installs_the_readable_prefix_of_a_truncated_member() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"hello").unwrap();
    std::fs::write(dir.path().join("b.bin"), vec![0x42u8; 5000]).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-m0", "kb.rar", "a.txt", "b.bin"])
        .status()
        .unwrap();
    assert!(status.success(), "create: {status:?}");
    let path = dir.path().join("kb.rar");
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.truncate(bytes.len() - 200);
    std::fs::write(&path, &bytes).unwrap();

    let kept = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["x", "-idq", "-y", "-kb", "kb.rar", "kept/"])
        .status()
        .unwrap();
    assert_eq!(kept.code(), Some(3), "-kb run: {kept:?}");
    assert_eq!(
        std::fs::metadata(dir.path().join("kept/a.txt"))
            .unwrap()
            .len(),
        5
    );
    let partial = std::fs::metadata(dir.path().join("kept/b.bin"))
        .expect("the prefix must be kept")
        .len();
    assert!(partial > 0 && partial < 5000, "prefix length {partial}");

    let dropped = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["x", "-idq", "-y", "kb.rar", "dropped/"])
        .status()
        .unwrap();
    assert_eq!(dropped.code(), Some(3), "plain run: {dropped:?}");
    assert!(!dir.path().join("dropped/b.bin").exists());
}

#[test]
fn truncated_service_record_reports_like_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("r.bin"), vec![7u8; 200_000]).unwrap();
    let created = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-m0", "q.rar", "r.bin"])
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");

    // Cut the file inside the quick-open record's name, after the member
    // data and the end block.
    let mut bytes = std::fs::read(dir.path().join("q.rar")).unwrap();
    let qo = bytes
        .windows(2)
        .rposition(|window| window == b"QO")
        .expect("quick-open record");
    bytes.truncate(qo + 6);
    std::fs::write(dir.path().join("q.rar"), &bytes).unwrap();

    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    let notice = "Truncated at the service block: quick open information";

    let listed = run(&["l", "q.rar"]);
    assert_eq!(listed.status.code(), Some(1), "{listed:?}");
    assert!(
        String::from_utf8_lossy(&listed.stderr).contains(notice),
        "{listed:?}"
    );
    assert!(String::from_utf8_lossy(&listed.stdout).contains("r.bin"));

    let tested = run(&["t", "-y", "q.rar"]);
    assert_eq!(tested.status.code(), Some(1), "{tested:?}");
    assert!(
        String::from_utf8_lossy(&tested.stderr).contains(notice),
        "{tested:?}"
    );
    assert!(String::from_utf8_lossy(&tested.stdout).contains("Total errors: 1"));

    let extracted = run(&["x", "-y", "q.rar", "out"]);
    assert_eq!(extracted.status.code(), Some(1), "{extracted:?}");
    assert!(
        String::from_utf8_lossy(&extracted.stderr).contains(notice),
        "{extracted:?}"
    );
    assert!(!dir.path().join("out").join("r.bin").exists());
}

/// An archive cut inside a member still lists the members before the cut, but
/// official `l` warns and exits 1 instead of reporting success — the listing
/// is a prefix, not the archive. The notice goes to stderr, once for RAR4 and
/// twice for RAR5 (scan and final pass each report it), with no trailing
/// newline on the last copy.
#[test]
fn listing_a_truncated_archive_warns_instead_of_reporting_success() {
    for (label, extra) in [("rar5", None), ("rar4", Some("-ma4"))] {
        let dir = make_temp_dir();
        let data: Vec<u8> = (0..300_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        std::fs::write(dir.path().join("big.bin"), &data).unwrap();
        let archive = dir.path().join("t.rar");
        let mut command = std::process::Command::new(RAR_CLI);
        command.args(["a", "-idq", "-m0"]);
        if let Some(extra) = extra {
            command.arg(extra);
        }
        let status = command
            .arg(&archive)
            .arg("big.bin")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{label}: create");
        let full = std::fs::read(&archive).unwrap();
        std::fs::write(&archive, &full[..full.len() - 50_000]).unwrap();

        let out = std::process::Command::new(RAR_CLI)
            .arg("l")
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(1),
            "{label}: stdout={stdout} stderr={stderr}"
        );
        assert!(
            stdout.contains("big.bin"),
            "{label}: members before the cut still list: {stdout}"
        );
        assert!(
            stderr.contains("Unexpected end of archive"),
            "{label}: {stderr}"
        );
    }
}

/// A RAR 1.5/2.x archive has no ENDARC block at all, and a RAR 3.x/4.x
/// archive whose ENDARC was cut off ends exactly on a block boundary. Neither
/// is a truncated stream: official `l`/`t` stay silent and exit 0, so warning
/// here would flag every archive our own `-ma15`/`-ma2` writers produce.
#[test]
fn listing_an_archive_that_ends_on_a_block_boundary_is_not_truncated() {
    for label in ["ma15", "ma2", "ma4_no_endarc"] {
        let dir = make_temp_dir();
        std::fs::write(dir.path().join("a.txt"), b"alpha\n".repeat(200)).unwrap();
        let archive = dir.path().join("legacy.rar");
        let switch = if label == "ma4_no_endarc" {
            "-ma4"
        } else if label == "ma15" {
            "-ma15"
        } else {
            "-ma2"
        };
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", "-idq", "-m0", switch])
            .arg(&archive)
            .arg("a.txt")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{label}: create");
        if label == "ma4_no_endarc" {
            let full = std::fs::read(&archive).unwrap();
            assert_eq!(
                &full[full.len() - 7..],
                &[0xc4, 0x3d, 0x7b, 0x00, 0x40, 0x07, 0x00]
            );
            std::fs::write(&archive, &full[..full.len() - 7]).unwrap();
        } else {
            // Our writers omit ENDARC below RAR 3.0; the premise must hold.
            let full = std::fs::read(&archive).unwrap();
            assert_ne!(
                &full[full.len() - 7..],
                &[0xc4, 0x3d, 0x7b, 0x00, 0x40, 0x07, 0x00]
            );
        }

        for command in ["l", "t"] {
            let out = std::process::Command::new(RAR_CLI)
                .arg(command)
                .arg(&archive)
                .current_dir(dir.path())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(
                out.status.code(),
                Some(0),
                "{label}: {command} stdout={stdout} stderr={stderr}"
            );
            assert!(
                !stderr.contains("Unexpected end of archive"),
                "{label}: {command} must not warn: {stderr}"
            );
        }
    }
}

/// `d` on a truncated archive rewrites it into a valid file — here deleting
/// the only member erases the archive — but official still reports that the
/// input was cut and exits 1, and a script must not read that as success.
#[test]
fn deleting_from_a_truncated_archive_warns_and_repairs_it() {
    let dir = make_temp_dir();
    let data: Vec<u8> = (0..300_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    std::fs::write(dir.path().join("big.bin"), &data).unwrap();
    let archive = dir.path().join("t.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-m0"])
        .arg(&archive)
        .arg("big.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let full = std::fs::read(&archive).unwrap();
    std::fs::write(&archive, &full[..full.len() - 50_000]).unwrap();

    let out = std::process::Command::new(RAR_CLI)
        .args(["d", "-y"])
        .arg(&archive)
        .arg("big.bin")
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("Unexpected end of archive"), "{stderr}");
    assert!(
        !archive.exists(),
        "deleting the last member erases the archive"
    );
}

/// A solid member whose compressed data runs past the end of a single-volume
/// file leaves the member pending, exactly like a volume set that lost its
/// next part — but the file itself is truncated, so `l` must warn (official
/// answers 1 here, while a set that lost a part still lists and exits 0).
#[test]
fn listing_a_truncated_solid_archive_warns() {
    let dir = make_temp_dir();
    let data: Vec<u8> = (0..300_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    std::fs::write(dir.path().join("big.bin"), &data).unwrap();
    let archive = dir.path().join("t.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-s", "-m3"])
        .arg(&archive)
        .arg("big.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let full = std::fs::read(&archive).unwrap();
    // The solid stream is tiny, so cut a fraction rather than a byte count.
    std::fs::write(&archive, &full[..full.len() / 2]).unwrap();

    let out = std::process::Command::new(RAR_CLI)
        .arg("l")
        .arg(&archive)
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("Unexpected end of archive"), "{stderr}");
}

/// Flipping a bit inside the end-of-archive block's CRC turns the file into a
/// corrupt archive; both formats report it (exit 3) instead of listing it as
/// if nothing had happened.
#[test]
fn listing_reports_a_corrupt_end_block() {
    // Small members on purpose: a corrupt end block is caught by the
    // tolerant rescan, while a large stored payload makes the rescan land
    // in member data and report the archive as cut instead (`Unexpected end
    // of archive`, still a non-zero exit). Both are diagnostics; this test
    // pins the end-block one.
    for (label, format) in [("rar5", None), ("rar4", Some("-ma4"))] {
        let dir = make_temp_dir();
        std::fs::write(dir.path().join("a.txt"), b"alpha\n".repeat(200)).unwrap();
        std::fs::write(dir.path().join("b.txt"), b"beta\n".repeat(200)).unwrap();
        let archive = dir.path().join(format!("{label}.rar"));
        let mut cmd = std::process::Command::new(RAR_CLI);
        cmd.args(["a", "-idq", "-m3"]);
        if let Some(format) = format {
            cmd.arg(format);
        }
        let status = cmd
            .arg(&archive)
            .arg("a.txt")
            .arg("b.txt")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{label}");

        let mut blob = std::fs::read(&archive).unwrap();
        // Both end blocks are CRC + type + flags (+ size for RAR4) = 7 bytes,
        // so byte `len - 6` sits inside the stored checksum.
        let len = blob.len();
        blob[len - 6] ^= 0xFF;
        std::fs::write(&archive, &blob).unwrap();

        let out = std::process::Command::new(RAR_CLI)
            .arg("l")
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "{label}: {stderr}");
        if format.is_none() {
            assert!(
                stderr.contains("Corrupt header is found"),
                "{label}: {stderr}"
            );
        } else {
            assert!(
                stderr.is_empty(),
                "{label}: official is silent here: {stderr}"
            );
        }
    }
}

/// A RAR4 archive whose trailing partial block header (e.g. a cut ENDARC
/// header, 1..6 remaining bytes) cannot be parsed is a corrupt header:
/// official prints `Corrupt header is found`, still lists/extracts the
/// complete members and exits 3 (with one `t` error), not the
/// `Unexpected end of archive` warning of a mid-payload cut.
#[test]
fn rar4_partial_trailing_header_is_reported_as_corrupt_header() {
    let dir = make_temp_dir();
    let data: Vec<u8> = (0..100u32).map(|i| (i * 7 + 3) as u8).collect();
    std::fs::write(dir.path().join("big.bin"), &data).unwrap();
    let archive = dir.path().join("t.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-m0", "-ma4"])
        .arg(&archive)
        .arg("big.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let full = std::fs::read(&archive).unwrap();
    assert_eq!(&full[full.len() - 1..], &[0]);

    for cut in 1..=6usize {
        std::fs::write(&archive, &full[..full.len() - cut]).unwrap();
        let out = std::process::Command::new(RAR_CLI)
            .arg("l")
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "cut {cut}: {stderr}");
        assert!(
            stderr.contains("Corrupt header is found"),
            "cut {cut}: {stderr}"
        );
        assert!(
            !stderr.contains("Unexpected end of archive"),
            "cut {cut}: {stderr}"
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("big.bin"));
    }

    // The four-byte cut keeps the complete member testable and extractable.
    std::fs::write(&archive, &full[..full.len() - 4]).unwrap();
    let tested = std::process::Command::new(RAR_CLI)
        .arg("t")
        .arg(&archive)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(tested.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&tested.stderr).contains("Corrupt header is found"));
    assert!(String::from_utf8_lossy(&tested.stdout).contains("Total errors: 1"));

    let dest = dir.path().join("out");
    std::fs::create_dir(&dest).unwrap();
    let extracted = std::process::Command::new(RAR_CLI)
        .args(["x", "-idq"])
        .arg(&archive)
        .current_dir(&dest)
        .output()
        .unwrap();
    assert_eq!(extracted.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&extracted.stderr).contains("Corrupt header is found"));
    assert_eq!(std::fs::read(dest.join("big.bin")).unwrap(), data);
}

/// RAR 1.3/1.4 has no tolerant catalog: a member whose declared payload runs
/// past the volume end is still listed (`l` exits 0 silently), and testing /
/// extracting it reports a plain per-member checksum error (exit 3, no
/// `Unexpected end of archive` line).
#[test]
fn rar13_member_data_past_volume_end_reports_checksum_error() {
    for (label, switch, payload) in [
        ("store", "-m0", {
            let mut data = Vec::with_capacity(20_000);
            let mut state = 0x1234_5678u32;
            for _ in 0..20_000 {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                data.push((state >> 24) as u8);
            }
            data
        }),
        (
            "compressed",
            "-m1",
            b"rar13 compressed payload line\n".repeat(1000),
        ),
    ] {
        let dir = make_temp_dir();
        std::fs::write(dir.path().join("big.bin"), &payload).unwrap();
        let archive = dir.path().join("t.rar");
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", "-idq", switch, "-ma13"])
            .arg(&archive)
            .arg("big.bin")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{label}: create");
        let full = std::fs::read(&archive).unwrap();
        let cut = 10usize.min(full.len() - 1);
        std::fs::write(&archive, &full[..full.len() - cut]).unwrap();

        let listed = std::process::Command::new(RAR_CLI)
            .arg("l")
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        let list_err = String::from_utf8_lossy(&listed.stderr);
        assert_eq!(listed.status.code(), Some(0), "{label}: {list_err}");
        assert!(list_err.is_empty(), "{label}: {list_err}");
        assert!(String::from_utf8_lossy(&listed.stdout).contains("big.bin"));

        let tested = std::process::Command::new(RAR_CLI)
            .arg("t")
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        let test_err = String::from_utf8_lossy(&tested.stderr);
        assert_eq!(tested.status.code(), Some(3), "{label}: {test_err}");
        assert!(test_err.contains("- checksum error"), "{label}: {test_err}");
        assert!(
            !test_err.contains("Unexpected end of archive"),
            "{label}: {test_err}"
        );
        assert!(
            String::from_utf8_lossy(&tested.stdout).contains("Total errors: 1"),
            "{label}"
        );

        let dest = dir.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let extracted = std::process::Command::new(RAR_CLI)
            .args(["x", "-idq"])
            .arg(&archive)
            .current_dir(&dest)
            .output()
            .unwrap();
        let extract_err = String::from_utf8_lossy(&extracted.stderr);
        assert_eq!(extracted.status.code(), Some(3), "{label}: {extract_err}");
        assert!(
            extract_err.contains("- checksum error"),
            "{label}: {extract_err}"
        );
        assert!(
            !extract_err.contains("Unexpected end of archive"),
            "{label}: {extract_err}"
        );
        assert!(!dest.join("big.bin").exists(), "{label}: broken file kept");

        if label == "store" {
            let printed = std::process::Command::new(RAR_CLI)
                .args(["p", "-inul"])
                .arg(&archive)
                .output()
                .unwrap();
            assert_eq!(printed.status.code(), Some(3));
            assert_eq!(printed.stdout.len(), payload.len() - cut);
        }
    }
}

/// Extraction reports a truncated archive too: RAR5 exits 1 when the file
/// ends after the member's payload (nothing failed, but the archive is cut),
/// RAR4 exits 3 because the stored payload the header declares is missing.
#[test]
fn extracting_a_truncated_archive_reports_it() {
    for (label, extra, cut, code) in [
        ("rar5", None, 4usize, 1),
        ("rar4", Some("-ma4"), 120_000usize, 3),
    ] {
        let dir = make_temp_dir();
        let data: Vec<u8> = (0..300_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        std::fs::write(dir.path().join("big.bin"), &data).unwrap();
        let archive = dir.path().join("t.rar");
        let mut command = std::process::Command::new(RAR_CLI);
        command.args(["a", "-idq", "-m0"]);
        if let Some(extra) = extra {
            command.arg(extra);
        }
        let status = command
            .arg(&archive)
            .arg("big.bin")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{label}: create");
        let full = std::fs::read(&archive).unwrap();
        std::fs::write(&archive, &full[..full.len() - cut]).unwrap();
        let out_dir = dir.path().join("out");
        std::fs::create_dir(&out_dir).unwrap();

        let out = std::process::Command::new(RAR_CLI)
            .args(["x", "-o+", "-idq"])
            .arg(&archive)
            .current_dir(&out_dir)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{label}: {stderr}");
        assert!(
            stderr.contains("Unexpected end of archive"),
            "{label}: {stderr}"
        );
        if code == 3 {
            assert!(stderr.contains("- checksum error"), "{label}: {stderr}");
        }
    }
}

/// `p` streams the readable prefix of a cut member before reporting it, like
/// official UnRAR: the payload read stops at the end of the file, and the
/// bytes decoded up to that point still belong on stdout.
#[test]
fn printing_a_truncated_member_streams_the_readable_prefix() {
    let dir = make_temp_dir();
    let data: Vec<u8> = (0..300_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    std::fs::write(dir.path().join("big.bin"), &data).unwrap();
    let archive = dir.path().join("p.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-m0"])
        .arg(&archive)
        .arg("big.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "create");
    let full = std::fs::read(&archive).unwrap();
    std::fs::write(&archive, &full[..full.len() - 50_000]).unwrap();

    let out = std::process::Command::new(RAR_CLI)
        .args(["p", "-idq"])
        .arg(&archive)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "{stderr}");
    assert!(
        out.stdout.len() >= 240_000,
        "the readable prefix must reach stdout, got {}",
        out.stdout.len()
    );
    assert!(stderr.contains("Unexpected end of archive"), "{stderr}");
}
