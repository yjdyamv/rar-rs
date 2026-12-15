use rar_rs::{CompressionLevel, EntryWriteOptions};

use crate::support::{RAR_CLI, UNRAR_CLI, cli_names, create_duplicate_archive, make_temp_dir};
// ── WinRAR CLI parity: quiet mode, ch/p commands, -o-, -z, list variants ──

#[test]
fn cli_quiet_mode_suppresses_informational_output() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    let archive = dir.path().join("q.rar");
    let out = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stdout).is_empty(),
        "-idq must suppress status output, got: {}",
        String::from_utf8_lossy(&out.stdout)
    );

    // Without -idq the status line appears.
    let out = std::process::Command::new(RAR_CLI)
        .args(["a"])
        .arg(dir.path().join("q2.rar"))
        .arg("f.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("Created"));
}

#[test]
fn cli_ch_converts_member_case_like_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("MiXeD.TXT"), b"x").unwrap();
    let archive = dir.path().join("ch.rar");
    {
        let mut rar =
            rar_rs::ArchiveWriter::create_with(&archive, rar_rs::WriterOptions::default()).unwrap();
        rar.add_path_with(
            dir.path().join("MiXeD.TXT"),
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
        )
        .unwrap();
        rar.finish().unwrap();
    }
    assert_eq!(cli_names(&archive), ["MiXeD.TXT"]);
    let status = std::process::Command::new(RAR_CLI)
        .args(["ch", "-cl"])
        .arg(&archive)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&archive), ["mixed.txt"]);
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let mixed_id = rar.unique_entry("mixed.txt").unwrap();
    assert_eq!(rar.read_entry(mixed_id).unwrap(), b"x");
}

#[test]
fn cli_print_writes_member_to_stdout() {
    let dir = make_temp_dir();
    let archive = dir.path().join("p.rar");
    {
        let mut rar =
            rar_rs::ArchiveWriter::create_with(&archive, rar_rs::WriterOptions::default()).unwrap();
        rar.add_bytes_with(
            "a.txt",
            b"hello p",
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
        )
        .unwrap();
        rar.finish().unwrap();
    }
    let out = std::process::Command::new(RAR_CLI)
        .args(["p"])
        .arg(&archive)
        .arg("a.txt")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"hello p");
}

#[test]
fn cli_print_preserves_duplicate_members_and_reports_no_match() {
    let dir = make_temp_dir();
    let archive = dir.path().join("duplicate-print.rar");
    create_duplicate_archive(&archive);
    let expected = b"first payloadsecond payload";

    for binary in [RAR_CLI, UNRAR_CLI] {
        for selector in [Some("same.bin"), None] {
            let mut command = std::process::Command::new(binary);
            command.arg("p").arg(&archive);
            if let Some(selector) = selector {
                command.arg(selector);
            }
            let out = command.output().unwrap();
            assert!(out.status.success(), "{binary} print failed");
            assert_eq!(out.stdout, expected, "{binary} collapsed a duplicate");
        }

        let out = std::process::Command::new(binary)
            .arg("p")
            .arg(&archive)
            .arg("missing.bin")
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "{binary} accepted a missing selector"
        );
        assert_eq!(out.status.code(), Some(10), "{binary}: {out:?}");
        // Official `p` with a selector that matches nothing is silent.
        assert!(
            out.stdout.is_empty() && out.stderr.is_empty(),
            "{binary} printed a message for an unmatched selector"
        );
    }

    let exact_archive = dir.path().join("exact-print.rar");
    let mut rar =
        rar_rs::ArchiveWriter::create_with(&exact_archive, rar_rs::WriterOptions::default())
            .unwrap();
    rar.add_bytes_with(
        "same.bin",
        b"exact",
        EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
    )
    .unwrap();
    rar.add_bytes_with(
        "dir/same.bin",
        b"basename only",
        EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
    )
    .unwrap();
    rar.finish().unwrap();
    // `p` uses the shared member-selection rules: a bare name selects only
    // the member with that exact stored path, a mask matches basenames too
    // (like the official tools).
    for binary in [RAR_CLI, UNRAR_CLI] {
        let out = std::process::Command::new(binary)
            .arg("p")
            .arg(&exact_archive)
            .arg("same.bin")
            .output()
            .unwrap();
        assert!(out.status.success(), "{binary} exact print failed");
        assert_eq!(
            out.stdout, b"exact",
            "{binary} must select the exact stored path only"
        );

        let out = std::process::Command::new(binary)
            .arg("p")
            .arg(&exact_archive)
            .arg("*same.bin")
            .output()
            .unwrap();
        assert!(out.status.success(), "{binary} mask print failed");
        assert_eq!(
            out.stdout, b"exactbasename only",
            "{binary} print must match nested basenames through a mask"
        );
    }
}

#[test]
fn cli_stdout_and_selected_extraction_preserve_duplicate_members() {
    let dir = make_temp_dir();
    let archive = dir.path().join("duplicate-extract.rar");
    create_duplicate_archive(&archive);
    let expected = b"first payloadsecond payload";

    for (index, binary) in [RAR_CLI, UNRAR_CLI].into_iter().enumerate() {
        for selector in [Some("same.bin"), None] {
            let mut command = std::process::Command::new(binary);
            command.args(["x", "-so", "-idq"]).arg(&archive);
            if let Some(selector) = selector {
                command.arg(selector);
            }
            let out = command.output().unwrap();
            assert!(out.status.success(), "{binary} stdout extraction failed");
            assert_eq!(out.stdout, expected, "{binary} collapsed a duplicate");
        }

        let output = dir.path().join(format!("selected-{index}"));
        let out = std::process::Command::new(binary)
            .args(["x", "-o+", "-idq"])
            .arg(&archive)
            .arg("--dest")
            .arg(&output)
            .arg("same.bin")
            .output()
            .unwrap();
        assert!(out.status.success(), "{binary} selected extraction failed");
        assert_eq!(
            std::fs::read(output.join("same.bin")).unwrap(),
            b"second payload",
            "{binary} repeatedly extracted the first duplicate"
        );
    }
}

#[test]
fn cli_overwrite_never_skips_existing_files() {
    let dir = make_temp_dir();
    let archive = dir.path().join("o.rar");
    {
        let mut rar =
            rar_rs::ArchiveWriter::create_with(&archive, rar_rs::WriterOptions::default()).unwrap();
        rar.add_bytes_with(
            "f.txt",
            b"new",
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
        )
        .unwrap();
        rar.finish().unwrap();
    }
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("f.txt"), b"OLD").unwrap();
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-o-"])
        .arg(&archive)
        .args(["--dest"])
        .arg(&out)
        .status()
        .unwrap();
    assert_eq!(
        status.code(),
        Some(0),
        "`-o-` is a deliberate choice: official UnRAR 6.23 exits 0 when it          skipped everything, and so do we"
    );
    assert_eq!(
        std::fs::read(out.join("f.txt")).unwrap(),
        b"OLD",
        "-o- must leave existing files untouched"
    );
}

#[test]
fn cli_comment_file_sets_comment() {
    let dir = make_temp_dir();
    let archive = dir.path().join("z.rar");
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
    std::fs::write(dir.path().join("note.txt"), b"file comment").unwrap();
    // `-z<file>` is a single token (like WinRAR's `-zfile`).
    let status = std::process::Command::new(RAR_CLI)
        .args(["c"])
        .arg(format!("-z{}", dir.path().join("note.txt").display()))
        .arg(&archive)
        .status()
        .unwrap();
    assert!(status.success());
    let out = std::process::Command::new(RAR_CLI)
        .args(["cw"])
        .arg(&archive)
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"file comment");
}

#[test]
fn unrar_list_variants_bare_and_technical() {
    let dir = make_temp_dir();
    let archive = dir.path().join("lt.rar");
    {
        let mut rar =
            rar_rs::ArchiveWriter::create_with(&archive, rar_rs::WriterOptions::default()).unwrap();
        rar.add_bytes_with(
            "a.txt",
            b"aaa",
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
        )
        .unwrap();
        rar.add_bytes_with(
            "b.bin",
            b"bbbb",
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
        )
        .unwrap();
        rar.finish().unwrap();
    }
    let bare = std::process::Command::new(UNRAR_CLI)
        .arg("lb")
        .arg(&archive)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&bare.stdout), "a.txt\nb.bin\n");

    let tech = std::process::Command::new(UNRAR_CLI)
        .arg("lt")
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&tech.stdout);
    assert!(text.contains("a.txt") && text.contains("CRC32"), "{text}");
    // Technical rows carry a CRC column value.
    let row = text.lines().find(|l| l.ends_with("a.txt")).unwrap();
    assert!(!row.trim_start().starts_with("-"), "{row}");
}

/// A bare archive path is not a command: official UnRAR prints usage and
/// exits 7. It used to list silently while dropping any member names or
/// switches that followed the path.
#[test]
fn cli_unrar_bare_archive_is_rejected() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "bare.rar", "f.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    for extra in [&[][..], &["f.txt"][..], &["-idq"][..]] {
        let mut command = std::process::Command::new(UNRAR_CLI);
        command.arg("bare.rar").args(extra).current_dir(dir.path());
        let output = command.output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(7),
            "unrar bare.rar {extra:?} must exit 7, stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

// ── WinRAR-format progress (-id family) ──

/// `a` prints the operation line, one padded member line with in-place
/// percentages, then `Done` — even when stdout is a pipe, like WinRAR.
#[test]
fn progress_matches_winrar_shape_on_a_pipe() {
    let dir = make_temp_dir();
    let data: Vec<u8> = (0..1_200_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(dir.path().join("p.bin"), &data).unwrap();
    let archive = dir.path().join("p.rar");
    let out = std::process::Command::new(RAR_CLI)
        .args(["a"])
        .arg(&archive)
        .arg("p.bin")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.starts_with("\r\nRAR "), "banner: {stdout:?}");
    assert!(stdout.contains("Creating archive"), "op line: {stdout:?}");
    assert!(
        stdout.contains("Adding    p.bin"),
        "member line: {stdout:?}"
    );
    assert!(stdout.contains('\u{8}'), "in-place repaint: {stdout:?}");
    assert!(
        stdout.contains("  OK \r\n"),
        "member terminator: {stdout:?}"
    );
    assert!(stdout.contains("Done\r\n"), "Done: {stdout:?}");
}

/// `-idp`/`-idn`/`-idd`/`-idc` each drop exactly their part, alone and
/// combined (`-idpcd`), matching WinRAR's letters.
#[test]
fn progress_id_letters_and_combined_spelling() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("p.txt"), b"hello").unwrap();
    let archive = dir.path().join("p.rar");
    let run = |flags: &[&str]| {
        let out = std::process::Command::new(RAR_CLI)
            .args(flags)
            .arg("a")
            .arg(&archive)
            .arg("p.txt")
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let plain = run(&[]);
    assert!(plain.contains('%'));
    assert!(plain.contains("Adding    p.txt"));
    assert!(plain.contains("Done"));
    assert!(plain.contains("RAR "));

    let no_percent = run(&["-idp"]);
    assert!(!no_percent.contains('%'), "-idp: {no_percent:?}");
    // The archive exists by now, so the member line says `Updating`.
    assert!(no_percent.contains("p.txt"), "-idp: {no_percent:?}");
    assert!(!no_percent.contains("100%"), "-idp: {no_percent:?}");

    let no_names = run(&["-idn"]);
    assert!(!no_names.contains("Adding"), "-idn: {no_names:?}");

    let no_done = run(&["-idd"]);
    assert!(!no_done.contains("Done"), "-idd: {no_done:?}");

    let no_banner = run(&["-idc"]);
    assert!(!no_banner.starts_with("\r\nRAR "), "-idc: {no_banner:?}");
    assert!(no_banner.contains("p.txt"), "-idc: {no_banner:?}");

    let combined = run(&["-idpcd"]);
    assert!(!combined.contains('%'), "-idpcd: {combined:?}");
    assert!(!combined.contains("Done"), "-idpcd: {combined:?}");
    assert!(!combined.starts_with("\r\nRAR "), "-idpcd: {combined:?}");
}

/// `t` and `x` report per-member bytes in flight and end with `All OK`.
#[test]
fn progress_covers_extract_and_test() {
    let dir = make_temp_dir();
    let data: Vec<u8> = (0..900_000u32).map(|i| (i % 241) as u8).collect();
    std::fs::write(dir.path().join("e.bin"), &data).unwrap();
    let archive = dir.path().join("e.rar");
    let ok = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("e.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(ok.success());

    let out = std::process::Command::new(RAR_CLI)
        .args(["t"])
        .arg(&archive)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Testing archive"), "{stdout:?}");
    assert!(stdout.contains("Testing     e.bin"), "{stdout:?}");
    assert!(stdout.contains("All OK"), "{stdout:?}");

    let dest = dir.path().join("out");
    std::fs::create_dir(&dest).unwrap();
    // A directory argument needs its trailing separator; otherwise the CLI
    // reads it as a member-name mask (WinRAR's rule too).
    let dest_arg = format!("{}{}", dest.display(), std::path::MAIN_SEPARATOR);
    let out = std::process::Command::new(RAR_CLI)
        .args(["x", "-y"])
        .arg(&archive)
        .arg(&dest_arg)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Extracting  e.bin"), "{stdout:?}");
    assert!(stdout.contains("All OK"), "{stdout:?}");
    assert!(dest.join("e.bin").exists());
}

/// Regressions from the adversarial progress review: selective `t` shows its
/// members, an append says `Updating`, RAR4 closes its member lines, `-o-`
/// never claims a skipped member, and a corrupt member gets neither `  OK `
/// nor a run-level `All OK`.
#[test]
fn progress_review_regressions() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("small.txt"), b"hello").unwrap();
    std::fs::write(dir.path().join("big.bin"), vec![7u8; 900_000]).unwrap();
    let archive = dir.path().join("r.rar");
    let a = archive.to_str().unwrap().to_string();
    let run = |args: &[&str]| {
        let out = std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap();
        (
            out.status,
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (status, _, _) = run(&["a", "-y", "-idq", &a, "small.txt", "big.bin"]);
    assert!(status.success());

    // An append labels the member lines with its own verb.
    let (status, out, _) = run(&["a", "-y", &a, "small.txt"]);
    assert!(status.success());
    assert!(out.contains("Updating  small.txt"), "{out:?}");

    // A name-selected `t` reports the selected member, nothing else.
    let (status, out, _) = run(&["t", &a, "big.bin"]);
    assert!(status.success(), "{out:?}");
    assert!(out.contains("Testing     big.bin"), "{out:?}");
    assert!(!out.contains("small.txt"), "{out:?}");

    // RAR4 reports (and closes) one line per member.
    let r4 = dir.path().join("r4.rar");
    let r4 = r4.to_str().unwrap();
    let (status, out, _) = run(&["a", "-y", "-ma4", r4, "small.txt", "big.bin"]);
    assert!(status.success(), "{out:?}");
    assert_eq!(out.matches("  OK ").count(), 2, "{out:?}");

    // `-o-`: a skipped member is never painted as extracted.
    let dest = format!(
        "{}{}",
        dir.path().join("out").display(),
        std::path::MAIN_SEPARATOR
    );
    std::fs::create_dir_all(dir.path().join("out")).unwrap();
    let (status, _, _) = run(&["x", "-y", &a, &dest]);
    assert!(status.success());
    let (_, out, _) = run(&["x", "-o-", &a, &dest]);
    assert!(!out.contains("  OK "), "{out:?}");
    assert!(!out.contains("Skipping"), "{out:?}");

    // A corrupt member must not print `  OK ` before its CRC is checked, and
    // a failed run must not print `All OK`.
    let bad = dir.path().join("bad.rar");
    let bad_arg = bad.to_str().unwrap().to_string();
    let (status, _, _) = run(&["a", "-y", "-idq", "-m0", &bad_arg, "small.txt", "big.bin"]);
    assert!(status.success());
    let mut bytes = std::fs::read(&bad).unwrap();
    let pos = bytes
        .windows(4)
        .position(|window| window == [7, 7, 7, 7])
        .expect("stored payload");
    bytes[pos + 100] ^= 0xff;
    std::fs::write(&bad, &bytes).unwrap();
    let bad_dest = format!(
        "{}{}",
        dir.path().join("bad-out").display(),
        std::path::MAIN_SEPARATOR
    );
    std::fs::create_dir_all(dir.path().join("bad-out")).unwrap();
    let (status, out, err) = run(&["x", "-y", &bad_arg, &bad_dest]);
    assert!(!status.success(), "{out:?} {err:?}");
    assert!(!out.contains("All OK"), "{out:?}");
    assert!(err.contains("checksum error"), "{err:?}");
    assert_eq!(out.matches("  OK ").count(), 1, "{out:?}");
}
