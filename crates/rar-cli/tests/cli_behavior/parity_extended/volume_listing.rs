//! Listing individual volumes, complete sets and sets with missing parts.

use crate::support::{RAR_CLI, make_temp_dir};

/// WinRAR's volume-set listing semantics: only the members with data in the
/// opened volume, fragment packed/ratio/CRC columns and a numbered
/// `Details:` suffix.
#[test]
fn cli_volume_set_listing_matches_winrar() {
    let dir = make_temp_dir();
    let mut state = 0x9e37_79b9u32;
    let big: Vec<u8> = (0..30_000)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        })
        .collect();
    std::fs::write(dir.path().join("big.bin"), &big).unwrap();
    std::fs::write(dir.path().join("tail.txt"), b"tail member\r\n").unwrap();

    let archive = dir.path().join("mv.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "--volume-size=8k", "-idq"])
        .arg(&archive)
        .arg("big.bin")
        .arg("tail.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let volumes = rar_rs::discover_volumes(&archive);
    assert!(volumes.len() >= 2, "{} volumes", volumes.len());

    let run = |command: &str, target: &std::path::Path| {
        let out = std::process::Command::new(RAR_CLI)
            .arg(command)
            .arg(target)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let first = run("l", &archive);
    assert!(first.contains("Details: RAR 5, volume 1"), "{first}");
    assert!(first.contains("big.bin"), "{first}");
    assert!(
        !first.contains("tail.txt"),
        "volume 1 must not list members that start later:\n{first}"
    );

    let verbose = run("v", &archive);
    assert!(verbose.contains("-->"), "first fragment marker:\n{verbose}");

    let last = volumes.last().unwrap();
    let verbose = run("v", last);
    assert!(verbose.contains("tail.txt"), "{verbose}");
    assert!(verbose.contains("<--"), "last fragment marker:\n{verbose}");
    let listing = run("l", last);
    assert!(
        listing.contains(&format!("Details: RAR 5, volume {}", volumes.len())),
        "{listing}"
    );
}

/// Bare `-v` (no size) takes no value: on a create it is volume-size
/// autodetection (WinRAR yields a single archive on a fixed disk, ours must
/// too — it used to consume the archive path as a size), and on `l`/`v` it
/// lists every volume of the set. The all-volumes listing is the per-volume
/// scan concatenated, matching WinRAR.
#[test]
fn cli_bare_v_autodetects_and_lists_every_volume() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.bin"), vec![b'a'; 12_000]).unwrap();
    std::fs::write(dir.path().join("b.bin"), vec![b'b'; 12_000]).unwrap();

    // `-v` with no size must not eat the archive path as its value.
    let single = dir.path().join("single.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-v", "-idq"])
        .arg(&single)
        .arg("a.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "bare -v create failed");
    assert!(single.is_file());
    assert!(
        !dir.path().join("single.part1.rar").exists(),
        "autodetection on a fixed disk must not split"
    );

    // A real multi-volume set for the `-v` listing.
    let archive = dir.path().join("mv.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "--volume-size=8k", "-idq"])
        .arg(&archive)
        .args(["a.bin", "b.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let volumes = rar_rs::discover_volumes(&archive);
    assert!(volumes.len() >= 2, "{} volumes", volumes.len());

    let run = |args: &[&str]| {
        let out = std::process::Command::new(RAR_CLI)
            .args(args)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let all = run(&["lb", "-v", archive.to_str().unwrap()]);
    let mut per_volume = String::new();
    for volume in &volumes {
        per_volume.push_str(&run(&["lb", volume.to_str().unwrap()]));
    }
    assert_eq!(all, per_volume, "bare -v must list every volume in order");
}

/// `lb` prints a split member's name exactly once, on the first volume and on
/// each continuation volume — matching WinRAR 4.20/6.23/7.23 (both `Rar.exe`
/// and `UnRAR.exe`). The old PLAN note that `Rar.exe lb` skips a cross-volume
/// member did not hold for any of them.
#[test]
fn cli_bare_list_prints_split_member_on_every_volume() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("small.txt"), b"tiny").unwrap();
    std::fs::write(dir.path().join("big.bin"), vec![b'A'; 200_000]).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args([
            "a",
            "-m0",
            "-v64k",
            "-idq",
            "set.rar",
            "small.txt",
            "big.bin",
        ])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let list = |volume: &str| -> Vec<String> {
        let output = std::process::Command::new(RAR_CLI)
            .args(["lb", volume])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{volume}");
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect()
    };
    assert_eq!(
        list("set.part1.rar"),
        ["small.txt", "big.bin"],
        "the first volume lists every member, including the split one"
    );
    assert_eq!(
        list("set.part2.rar"),
        ["big.bin"],
        "a continuation volume lists the split member by name"
    );
}

#[test]
fn listing_an_incomplete_rar4_set_lists_what_the_volumes_carry() {
    let dir = make_temp_dir();
    let payload: Vec<u8> = (0..300_000u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
        .collect();
    std::fs::write(dir.path().join("big.bin"), &payload).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-m0", "-ma4", "-v100k", "vol.rar", "big.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let parts: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|entry| {
            entry
                .ok()
                .map(|e| e.file_name().to_string_lossy().into_owned())
        })
        .filter(|name| name.starts_with("vol.part"))
        .collect();
    assert!(parts.len() > 1, "{parts:?}");
    std::fs::remove_file(dir.path().join("vol.part2.rar")).unwrap();

    let output = std::process::Command::new(RAR_CLI)
        .args(["l", "vol.part1.rar"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    // Official 7.23 lists the member from its header and exits 0; we used to
    // print `ERROR: RAR format error: RAR4: split member …` and nothing else.
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
    let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
    assert!(stdout.contains("big.bin"), "{stdout:?}");
    assert!(!stderr.contains("split member"), "{stderr:?}");

    let tested = std::process::Command::new(RAR_CLI)
        .args(["t", "vol.part1.rar"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(tested.status.code(), Some(6), "{tested:?}");

    // `p` streams the bytes the present volumes carry and then reports the
    // missing part, like official: the truncated member used to die in the
    // STORE size check with exit 2 and not a single byte on stdout.
    let printed = std::process::Command::new(RAR_CLI)
        .args(["p", "vol.part1.rar"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(printed.status.code(), Some(6), "{printed:?}");
    assert!(
        printed.stdout.len() > 100_000,
        "printed {} bytes",
        printed.stdout.len()
    );
    let stderr = String::from_utf8_lossy(&printed.stderr).replace("\r\n", "\n");
    assert!(stderr.contains("Cannot find volume"), "{stderr:?}");
    assert!(stderr.contains("- checksum error"), "{stderr:?}");
}

/// Listing a volume set that lost an earlier part, using a volume after the
/// hole, scans the present suffix starting at the named file (official lists
/// that volume's own members, not the first volume's). Covers current RAR5,
/// RAR4 with both volume naming styles, and RAR 1.3/1.4.
#[test]
fn listing_a_volume_after_a_hole_lists_that_volumes_members() {
    struct Case {
        label: &'static str,
        flags: &'static [&'static str],
        first: &'static str,
        hole: &'static str,
        after: &'static str,
        tail: &'static str,
        details_first: &'static str,
        details_after: &'static str,
        details_tail: &'static str,
    }
    let cases = [
        Case {
            label: "rar5",
            flags: &[],
            first: "set.part1.rar",
            hole: "set.part2.rar",
            after: "set.part3.rar",
            tail: "set.part4.rar",
            details_first: "Details: RAR 5, volume 1",
            details_after: "Details: RAR 5, volume 3",
            details_tail: "Details: RAR 5, volume 4",
        },
        Case {
            label: "rar4",
            flags: &["-ma4"],
            first: "set.part1.rar",
            hole: "set.part2.rar",
            after: "set.part3.rar",
            tail: "set.part4.rar",
            details_first: "Details: RAR 4, volume",
            details_after: "Details: RAR 4, volume",
            details_tail: "Details: RAR 4, volume",
        },
        Case {
            label: "rar4-old",
            flags: &["-ma4", "-vn"],
            first: "set.rar",
            hole: "set.r00",
            after: "set.r01",
            tail: "set.r02",
            details_first: "Details: RAR 4, volume",
            details_after: "Details: RAR 4, volume",
            details_tail: "Details: RAR 4, volume",
        },
        Case {
            label: "rar13",
            flags: &["-ma13"],
            first: "set.rar",
            hole: "set.r00",
            after: "set.r01",
            tail: "set.r02",
            details_first: "Details: RAR 1.4, volume",
            details_after: "Details: RAR 1.4, volume",
            details_tail: "Details: RAR 1.4, volume",
        },
    ];
    for Case {
        label,
        flags,
        first,
        hole,
        after,
        tail,
        details_first,
        details_after,
        details_tail,
    } in cases
    {
        let dir = make_temp_dir();
        for name in ["f1.bin", "f2.bin", "f3.bin", "f4.bin", "f5.bin"] {
            let data: Vec<u8> = (0..15_000u32)
                .map(|i| (i.wrapping_mul(37).wrapping_add(name.len() as u32)) as u8)
                .collect();
            super::write_fixture_file(dir.path().join(name), &data);
        }
        let archive = dir.path().join("set.rar");
        let mut command = std::process::Command::new(RAR_CLI);
        command.args(["a", "-idq", "-m0", "-v20k"]);
        command.args(flags);
        command
            .arg(&archive)
            .args(["f1.bin", "f2.bin", "f3.bin", "f4.bin", "f5.bin"]);
        assert!(
            command.current_dir(dir.path()).status().unwrap().success(),
            "{label}: create"
        );
        std::fs::remove_file(dir.path().join(hole)).unwrap();

        let run = |args: &[&str]| {
            std::process::Command::new(RAR_CLI)
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap()
        };
        let bare_names = |output: &std::process::Output| -> Vec<String> {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(|line| line.trim().replace('\\', "/"))
                .filter(|line| !line.is_empty())
                .collect()
        };

        // The first volume still shows the members that begin there; the one
        // continuing into the missing part carries the `-->` marker.
        let first_list = run(&["l", first]);
        assert_eq!(first_list.status.code(), Some(0), "{label}: {first_list:?}");
        let first_stdout = String::from_utf8_lossy(&first_list.stdout);
        assert!(
            first_stdout.contains(details_first),
            "{label}: {first_stdout}"
        );
        assert!(
            first_stdout.contains("f1.bin")
                && first_stdout.contains("f2.bin")
                && !first_stdout.contains("f3.bin"),
            "{label}: {first_stdout}"
        );
        let first_verbose = run(&["v", first]);
        assert_eq!(
            first_verbose.status.code(),
            Some(0),
            "{label}: {first_verbose:?}"
        );
        let first_verbose_stdout = String::from_utf8_lossy(&first_verbose.stdout);
        assert!(
            first_verbose_stdout
                .lines()
                .any(|line| line.contains("f2.bin") && line.contains("-->")),
            "{label}: {first_verbose_stdout}"
        );
        // Testing the first volume must still report the missing next part
        // and exit 6 (the salvage catalog is for listing/printing only).
        let first_test = run(&["t", first]);
        assert_eq!(first_test.status.code(), Some(6), "{label}: {first_test:?}");
        let first_test_stderr = String::from_utf8_lossy(&first_test.stderr);
        assert!(
            first_test_stderr.contains("Cannot find volume") && first_test_stderr.contains(hole),
            "{label}: {first_test_stderr}"
        );

        let bare = run(&["lb", after]);
        assert_eq!(bare.status.code(), Some(0), "{label}: {bare:?}");
        assert!(bare.stderr.is_empty(), "{label}: {bare:?}");
        assert_eq!(bare_names(&bare), ["f3.bin", "f4.bin", "f5.bin"], "{label}");

        let listed = run(&["l", after]);
        assert_eq!(listed.status.code(), Some(0), "{label}: {listed:?}");
        assert!(listed.stderr.is_empty(), "{label}: {listed:?}");
        let stdout = String::from_utf8_lossy(&listed.stdout);
        assert!(
            stdout.contains("f3.bin")
                && stdout.contains("f4.bin")
                && stdout.contains("f5.bin")
                && stdout.contains(details_after),
            "{label}: {stdout}"
        );
        assert!(
            !stdout.contains("f1.bin") && !stdout.contains("f2.bin"),
            "{label}: {stdout}"
        );
        if label == "rar13" {
            // RAR 1.3/1.4 labels the header as a volume but leaves the
            // totals row's volume cell empty, unlike RAR 1.5–4.x.
            assert!(!stdout.contains("volume 3"), "{label}: {stdout}");
        } else {
            assert!(stdout.contains("volume 3"), "{label}: {stdout}");
        }

        // Verbose listing: the leading orphan `<--`, the whole middle member
        // `100%`, and the trailing fragment `-->`.
        let verbose = run(&["v", after]);
        assert_eq!(verbose.status.code(), Some(0), "{label}: {verbose:?}");
        let verbose_stdout = String::from_utf8_lossy(&verbose.stdout);
        assert!(
            verbose_stdout
                .lines()
                .any(|line| line.contains("f3.bin") && line.contains("<--")),
            "{label}: {verbose_stdout}"
        );
        assert!(
            verbose_stdout
                .lines()
                .any(|line| line.contains("f4.bin") && line.contains("100%")),
            "{label}: {verbose_stdout}"
        );
        assert!(
            verbose_stdout
                .lines()
                .any(|line| line.contains("f5.bin") && line.contains("-->")),
            "{label}: {verbose_stdout}"
        );

        let tail_bare = run(&["lb", tail]);
        assert_eq!(tail_bare.status.code(), Some(0), "{label}: {tail_bare:?}");
        assert_eq!(bare_names(&tail_bare), ["f5.bin"], "{label}");

        let tail_list = run(&["l", tail]);
        assert_eq!(tail_list.status.code(), Some(0), "{label}: {tail_list:?}");
        let tail_stdout = String::from_utf8_lossy(&tail_list.stdout);
        assert!(
            tail_stdout.contains("f5.bin")
                && !tail_stdout.contains("f1.bin")
                && tail_stdout.contains(details_tail),
            "{label}: {tail_stdout}"
        );
        // RAR 1.3/1.4 has no host marker and always prints DOS flags; newer
        // containers print Unix modes when the writer stamped a Unix host.
        let file_attrs = if label == "rar13" || cfg!(windows) {
            "..A...."
        } else {
            "-rw-r--r--"
        };
        assert!(
            tail_stdout.lines().any(|line| line.contains(file_attrs)),
            "{label}: {tail_stdout}"
        );
        if label == "rar13" {
            assert!(!tail_stdout.contains("volume 4"), "{label}: {tail_stdout}");
        } else {
            assert!(tail_stdout.contains("volume 4"), "{label}: {tail_stdout}");
        }

        let tail_verbose = run(&["v", tail]);
        assert_eq!(
            tail_verbose.status.code(),
            Some(0),
            "{label}: {tail_verbose:?}"
        );
        let tail_verbose_stdout = String::from_utf8_lossy(&tail_verbose.stdout);
        assert!(
            tail_verbose_stdout
                .lines()
                .any(|line| line.contains("f5.bin") && line.contains("<--")),
            "{label}: {tail_verbose_stdout}"
        );
    }
}
