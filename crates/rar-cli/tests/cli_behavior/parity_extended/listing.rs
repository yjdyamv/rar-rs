//! Listing formats, modifiers and search output.

use crate::support::{RAR_CLI, UNRAR_CLI, make_temp_dir};

/// `l` / `v` / `lt` render WinRAR's table shape: the `Archive:`/`Details:`
/// preamble, attribute column and per-member technical blocks.
#[test]
fn list_tables_follow_the_official_shape() {
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    #[cfg(unix)]
    super::set_fixture_mode(&src, 0o755);
    super::write_fixture_file(dir.path().join("a.txt"), b"hello");
    super::write_fixture_file(src.join("c.txt"), b"nested");

    let archive = dir.path().join("shape.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .arg("src")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let listing = std::process::Command::new(RAR_CLI)
        .arg("l")
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&listing.stdout);
    assert!(text.contains("Archive:"), "{text}");
    assert!(text.contains("Details: RAR 5"), "{text}");
    assert!(
        text.contains(" Attributes       Size     Date    Time   Name"),
        "{text}"
    );
    assert!(
        text.contains("----------- ----------  ---------- -----  ----"),
        "{text}"
    );
    // The attribute cell follows the host marker the writer stored: Unix
    // modes on Unix, DOS flags on Windows (like WinRAR on each platform).
    let (file_attrs, dir_attrs) = if cfg!(windows) {
        ("..A....", "...D...")
    } else {
        ("-rw-r--r--", "drwxr-xr-x")
    };
    assert!(text.contains(file_attrs), "{text}");
    assert!(text.contains(dir_attrs), "{text}");

    let verbose = std::process::Command::new(RAR_CLI)
        .arg("v")
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&verbose.stdout);
    assert!(text.contains("Checksum"), "{text}");

    let tech = std::process::Command::new(RAR_CLI)
        .arg("lt")
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&tech.stdout);
    let nested = if cfg!(windows) {
        "src\\c.txt"
    } else {
        "src/c.txt"
    };
    assert!(text.contains(&format!("        Name: {nested}")), "{text}");
    assert!(text.contains("        Type: File"), "{text}");
    assert!(text.contains(" Compression: RAR 5.0(v50) -m0"), "{text}");
    let host = if cfg!(windows) {
        "     Host OS: Windows"
    } else {
        "     Host OS: Unix"
    };
    assert!(text.contains(host), "{text}");

    // Unknown `-z...` values are accepted and ignored outside the comment
    // commands, like WinRAR.
    let ignored = std::process::Command::new(RAR_CLI)
        .args(["l", "-zz"])
        .arg(&archive)
        .output()
        .unwrap();
    assert!(ignored.status.success());
    assert!(
        String::from_utf8_lossy(&ignored.stdout).contains("Archive:"),
        "{}",
        String::from_utf8_lossy(&ignored.stdout)
    );
}

/// WinRAR 7.30 accepts the `a` list modifier (`la`/`lba`/`va`/`vba`); we
/// rejected all four as unknown commands (exit 7). Service records are not
/// rendered yet, so an alias matches its plain form.
#[test]
fn cli_a_list_modifiers_are_accepted() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"body\n").unwrap();
    let archive = dir.path().join("a.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let run = |binary: &str, command: &str| {
        let out = std::process::Command::new(binary)
            .arg(command)
            .arg(&archive)
            .output()
            .unwrap();
        assert!(out.status.success(), "{binary} {command} failed: {out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    // Both binaries accept the aliases (official `rar` and `unrar` do). On a
    // stream-free archive the single-line `a` forms match their plain form;
    // the technical `a` forms add the trailing `Service: EOF` marker.
    for binary in [RAR_CLI, UNRAR_CLI] {
        assert_eq!(run(binary, "la"), run(binary, "l"));
        assert_eq!(run(binary, "lba"), run(binary, "lb"));
        assert_eq!(run(binary, "va"), run(binary, "v"));
        assert_eq!(run(binary, "vba"), run(binary, "vb"));
        assert!(run(binary, "lta").contains("Service: EOF"));
        assert!(!run(binary, "lt").contains("Service: EOF"));
        assert!(run(binary, "vta").contains("Service: EOF"));
        assert!(!run(binary, "vt").contains("Service: EOF"));
    }
}

/// Solid archives carry the `, solid` suffix and mark chain continuations
/// with WinRAR's `Flags: solid` line.
#[test]
fn cli_solid_listing_shows_the_archive_and_member_flags() {
    let dir = make_temp_dir();
    std::fs::write(
        dir.path().join("a.txt"),
        b"solid first member payload ".repeat(40),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("b.txt"),
        b"solid second member payload ".repeat(40),
    )
    .unwrap();
    let archive = dir.path().join("solid.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-s", "-m5", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .arg("b.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let listing = std::process::Command::new(RAR_CLI)
        .arg("l")
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&listing.stdout);
    assert!(text.contains("Details: RAR 5, solid"), "{text}");

    let tech = std::process::Command::new(RAR_CLI)
        .arg("lt")
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&tech.stdout);
    assert!(text.contains("       Flags: solid "), "{text}");
}

/// Members without a stored timestamp render `????-??-?? ??:??` in the
/// tables and omit the `Modified:` line in `lt`, like WinRAR.
#[test]
fn cli_listing_marks_missing_timestamps() {
    let dir = make_temp_dir();
    let archive = dir.path().join("nomtime.rar");
    {
        let mut writer =
            rar_rs::ArchiveWriter::create_with(&archive, rar_rs::WriterOptions::new()).unwrap();
        writer
            .add_bytes_with("file.txt", b"payload", rar_rs::EntryWriteOptions::new())
            .unwrap();
        // A redirect created without a time (the pre-2026-09 CLI shape).
        writer
            .add_redirect(rar_rs::RedirectMember::new(
                "link.txt",
                rar_rs::RedirectType::UnixSymlink,
                "file.txt",
            ))
            .unwrap();
        writer.finish().unwrap();
    }

    let listing = std::process::Command::new(RAR_CLI)
        .arg("l")
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&listing.stdout);
    assert!(text.contains("????-??-?? ??:??"), "{text}");

    let tech = std::process::Command::new(RAR_CLI)
        .arg("lt")
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&tech.stdout);
    let link_block = text
        .split("\n\n")
        .find(|block| block.contains("Name: link.txt"))
        .unwrap_or_default();
    assert!(
        !link_block.contains("Modified:"),
        "a member without time has no Modified line:\n{text}"
    );
    assert!(
        text.contains("Modified:"),
        "file.txt keeps its time:\n{text}"
    );
}

#[test]
fn find_string_matches_winrar_output_shape() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"alpha\nMATCH one\nbeta\n").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"nothing here\n").unwrap();
    let archive = dir.path().join("f.rar");
    let run = |args: &[&str], stdin: Option<&[u8]>| {
        use std::io::Write;
        let mut command = std::process::Command::new(RAR_CLI);
        command.args(args).current_dir(dir.path());
        command
            .stdin(if stdin.is_some() {
                std::process::Stdio::piped()
            } else {
                std::process::Stdio::null()
            })
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command.spawn().unwrap();
        if let Some(bytes) = stdin {
            child.stdin.as_mut().unwrap().write_all(bytes).unwrap();
        }
        let output = child.wait_with_output().unwrap();
        (
            output.status,
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    let (status, _, err) = run(&["a", "-idq", "-m0", "f.rar", "a.txt", "b.txt"], None);
    assert!(status.success(), "{err}");
    let _ = &archive;

    let (status, out, _) = run(&["i=match", "f.rar"], None);
    assert!(status.success());
    assert!(out.contains("Found  f.rar / a.txt"), "{out:?}");
    assert!(!out.contains("b.txt"), "{out:?}");
    // Text context starts at the matched line, indented by two spaces.
    assert!(out.contains("  MATCH one beta"), "{out:?}");
    assert!(out.ends_with("Done\n"), "{out:?}");

    let (_, out, _) = run(&["ic=match", "f.rar"], None);
    assert!(!out.contains("Found"), "ic is case sensitive: {out:?}");
    let (_, out, _) = run(&["ic=MATCH", "f.rar"], None);
    assert!(out.contains("Found  f.rar / a.txt"), "{out:?}");

    let (_, out, _) = run(&["ih=4d41544348", "f.rar"], None);
    assert!(out.contains("Found  f.rar / a.txt"), "{out:?}");
    assert!(
        out.contains("4d-41-54-43-48"),
        "hex bytes dash-joined: {out:?}"
    );

    // Trailing member masks restrict the search.
    let (_, out, _) = run(&["i=match", "f.rar", "b.txt"], None);
    assert!(!out.contains("Found"), "{out:?}");

    // A bare `i` uses an empty needle and marks every member.
    let (_, out, _) = run(&["i", "f.rar"], None);
    assert!(out.contains("Found  f.rar / a.txt"), "{out:?}");
    assert!(out.contains("Found  f.rar / b.txt"), "{out:?}");

    // `-idq` silences the report but keeps exit 0.
    let (status, out, _) = run(&["i=match", "-idq", "f.rar"], None);
    assert!(status.success());
    assert!(out.is_empty(), "{out:?}");
}

#[test]
fn details_line_reports_recovery_and_encrypted_headers() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"aaaa").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"bbbb").unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    let details = |args: &[&str]| {
        let out = run(args);
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .find(|line| line.starts_with("Details:"))
            .unwrap_or_default()
            .to_string()
    };
    assert!(
        run(&[
            "a", "-idq", "-y", "-rr5%", "-m3", "-s", "s.rar", "a.txt", "b.txt"
        ])
        .status
        .success()
    );
    assert_eq!(
        details(&["lt", "s.rar"]),
        "Details: RAR 5, solid, recovery record"
    );
    assert!(
        run(&["a", "-idq", "-y", "-hpw", "-rr5%", "e.rar", "a.txt"])
            .status
            .success()
    );
    assert_eq!(
        details(&["lt", "-pw", "e.rar"]),
        "Details: RAR 5, recovery record, encrypted headers"
    );
}
