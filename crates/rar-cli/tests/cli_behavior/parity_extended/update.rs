//! Updating, freshening and rebuilding archives.

use crate::support::{RAR_CLI, make_temp_dir, skip_on_coarse_mtimes};

#[test]
fn update_of_a_missing_archive_creates_it_but_freshen_does_not() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"aaaa").unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    let out = run(&["u", "-idq", "-y", "-m0", "u.rar", "a.txt"]);
    assert!(out.status.success(), "{out:?}");
    assert!(dir.path().join("u.rar").exists());
    let listing = run(&["lt", "u.rar"]);
    assert!(String::from_utf8_lossy(&listing.stdout).contains("-m0"));

    let out = run(&["f", "-idq", "-y", "f.rar", "a.txt"]);
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    assert!(!dir.path().join("f.rar").exists(), "freshen writes nothing");
}

#[test]
fn missing_archive_edit_commands_use_winrar_exit_codes() {
    let dir = make_temp_dir();
    let code = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
            .status
            .code()
    };
    assert_eq!(
        code(&["d", "-idq", "gone.rar", "x"]),
        Some(6),
        "d: Program aborted"
    );
    assert_eq!(code(&["rn", "-idq", "gone.rar", "a", "b"]), Some(10), "rn");
    assert_eq!(code(&["ch", "-idq", "gone.rar"]), Some(10), "ch");
    assert_eq!(code(&["c", "-idq", "gone.rar"]), Some(10), "c");
    assert_eq!(code(&["cw", "-idq", "gone.rar"]), Some(10), "cw");
    assert_eq!(code(&["k", "-idq", "gone.rar"]), Some(10), "k");
    assert_eq!(code(&["r", "-idq", "gone.rar"]), Some(10), "r");
    assert_eq!(code(&["rc", "-idq", "gone.rar"]), Some(10), "rc");
    assert_eq!(code(&["rv", "-idq", "gone.rar"]), Some(10), "rv");

    let out = std::process::Command::new(RAR_CLI)
        .args(["rn", "-idq", "gone.rar", "a", "b"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Cannot open gone.rar"), "{stderr}");
}

#[test]
fn rar4_update_keeps_the_container_version() {
    // Replacing a member used to rebuild the archive from the first entry's
    // `unp_ver`, and a `-m0` member reads back as `unp_ver 20` even inside a
    // RAR 3+ container. The recreated archive then got RAR 2.0 window bits
    // (0x80 instead of 0x20), lost its extended-time area and skipped the
    // ENDARC block. WinRAR 6.23 keeps the container at v29.
    let dir = make_temp_dir();
    let member = dir.path().join("z.bin");
    std::fs::write(&member, [0u8; 5000]).unwrap();
    let run = |args: &[&str]| {
        let out = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    };
    run(&["a", "-idq", "-ma4", "-m0", "u.rar", "z.bin"]);
    std::fs::write(&member, [1u8; 5010]).unwrap();
    run(&["a", "-idq", "-ma4", "-m0", "u.rar", "z.bin"]);

    let bytes = std::fs::read(dir.path().join("u.rar")).unwrap();
    // Signature(7) + MAIN_HEAD(13) then the FILE_HEAD.
    let file_head = 20;
    assert_eq!(&bytes[file_head + 2..file_head + 3], &[0x74]);
    let flags = u16::from_le_bytes([bytes[file_head + 3], bytes[file_head + 4]]);
    assert_eq!(flags, 0x9020, "window bits and extended time must survive");
    assert_eq!(bytes[file_head + 24], 20, "STORE members stay unp_ver 20");
    let tail = &bytes[bytes.len() - 7..];
    assert_eq!(tail[2], 0x7b, "ENDARC block must be written: {tail:02x?}");
}

#[test]
fn update_keeps_a_rar4_archive_in_rar4() {
    // `u` deletes the changed member and, when it was the last one, recreates
    // the archive from the CLI's default `-ma`. Without a detected container
    // version that turned RAR 1.5-4 archives into RAR5.
    let dir = make_temp_dir();
    skip_on_coarse_mtimes(dir.path());
    let member = dir.path().join("y.bin");
    std::fs::write(&member, [0u8; 5000]).unwrap();
    let run = |args: &[&str]| {
        let out = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    };
    run(&["a", "-idq", "-ma4", "u.rar", "y.bin"]);
    std::fs::write(&member, [1u8; 5010]).unwrap();
    run(&["u", "-idq", "u.rar", "y.bin"]);

    let bytes = std::fs::read(dir.path().join("u.rar")).unwrap();
    assert_eq!(bytes[9], 0x73, "main header must stay RAR4");
    let tail = &bytes[bytes.len() - 7..];
    assert_eq!(tail[2], 0x7b, "ENDARC block must be written");
}

#[test]
fn update_keeps_a_volume_sets_shape_when_it_rebuilds() {
    let dir = make_temp_dir();
    skip_on_coarse_mtimes(dir.path());
    let data = vec![0u8; 150_000];
    std::fs::write(dir.path().join("big.bin"), &data).unwrap();
    let create = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-ma4", "-m0", "-v100k", "set.rar", "big.bin"])
        .output()
        .unwrap();
    assert!(create.status.success(), "{create:?}");
    // Touch the member so the update replaces it rather than skipping it.
    {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join("big.bin"))
            .unwrap()
            .write_all(b"z")
            .unwrap();
    }
    let update = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["u", "-idq", "-ma4", "-m0", "set.rar", "big.bin"])
        .output()
        .unwrap();
    assert!(update.status.success(), "{update:?}");
    assert!(dir.path().join("set.part1.rar").exists());
    assert!(
        dir.path().join("set.part2.rar").exists(),
        "a rebuilt set keeps enough volumes for its data"
    );
}

#[test]
fn update_rebuild_keeps_the_recovery_record() {
    for format in ["-ma4", "-ma5"] {
        let dir = make_temp_dir();
        skip_on_coarse_mtimes(dir.path());
        std::fs::write(dir.path().join("r.bin"), vec![7u8; 150_000]).unwrap();
        let created = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args([
                "a", "-idq", "-m0", "-v100k", "-rr5%", format, "v.rar", "r.bin",
            ])
            .output()
            .unwrap();
        assert!(created.status.success(), "{created:?}");
        {
            use std::io::Write;
            std::fs::OpenOptions::new()
                .append(true)
                .open(dir.path().join("r.bin"))
                .unwrap()
                .write_all(b"x")
                .unwrap();
        }
        let updated = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(["u", "-idq", "-m0", format, "v.rar", "r.bin"])
            .output()
            .unwrap();
        assert!(updated.status.success(), "{updated:?}");
        let mut first = rar_rs::ArchiveReader::open(dir.path().join("v.part1.rar")).unwrap();
        assert!(
            first.recovery_record().unwrap().is_some(),
            "{format}: rebuild dropped the record"
        );
        drop(first);
        if format == "-ma4" {
            assert!(
                !dir.path().join("v.part3.rar").exists(),
                "legacy rebuild should keep the two-volume layout"
            );
        }
    }
}

#[test]
fn rebuild_regenerates_the_recovery_volumes() {
    let dir = make_temp_dir();
    skip_on_coarse_mtimes(dir.path());
    std::fs::write(dir.path().join("r.bin"), vec![9u8; 250_000]).unwrap();
    let created = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-m0", "-v100k", "-rv10%", "v.rar", "r.bin"])
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");
    let rev = dir.path().join("v.part1.rev");
    assert!(rev.exists(), "need a recovery volume to carry over");
    {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join("r.bin"))
            .unwrap()
            .write_all(b"x")
            .unwrap();
    }
    let rebuilt = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["u", "-idq", "-m0", "v.rar", "r.bin"])
        .output()
        .unwrap();
    assert!(rebuilt.status.success(), "{rebuilt:?}");
    assert!(
        rev.exists(),
        "a rebuild retires the old .rev, so it has to write a new one"
    );
    assert!(std::fs::metadata(&rev).unwrap().len() > 0);
}

#[test]
fn update_with_nothing_to_do_warns_and_exits_10() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"same").unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    let created = run(&["a", "-idq", "-m0", "u.rar", "f.txt"]);
    assert!(created.status.success(), "{created:?}");

    let out = run(&["u", "-y", "u.rar", "f.txt"]);
    assert_eq!(out.status.code(), Some(10));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Updating archive u.rar"), "{stdout:?}");
    assert!(stdout.contains("WARNING: No files"), "{stdout:?}");
    assert!(
        out.stderr.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );

    let quiet = run(&["u", "-idq", "-y", "u.rar", "f.txt"]);
    assert_eq!(quiet.status.code(), Some(10));
    assert!(
        quiet.stdout.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&quiet.stdout)
    );
    assert!(quiet.stderr.is_empty());
}

#[test]
fn update_rebuild_records_each_volume_name_with_ams() {
    let dir = make_temp_dir();
    skip_on_coarse_mtimes(dir.path());
    std::fs::write(dir.path().join("r.bin"), vec![7u8; 250_000]).unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    let created = run(&["a", "-idq", "-m0", "-v100k", "-ams", "v.rar", "r.bin"]);
    assert!(created.status.success(), "{created:?}");
    {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join("r.bin"))
            .unwrap()
            .write_all(b"x")
            .unwrap();
    }
    let updated = run(&["u", "-idq", "-m0", "-ams", "v.rar", "r.bin"]);
    assert!(updated.status.success(), "{updated:?}");
    let mut part1 = rar_rs::ArchiveReader::open(dir.path().join("v.part1.rar")).unwrap();
    let mut part2 = rar_rs::ArchiveReader::open(dir.path().join("v.part2.rar")).unwrap();
    assert_eq!(
        part1
            .archive_origin()
            .unwrap()
            .map(|metadata| metadata.name),
        Some("v.part1.rar".to_string())
    );
    assert_eq!(
        part2
            .archive_origin()
            .unwrap()
            .map(|metadata| metadata.name),
        Some("v.part2.rar".to_string())
    );
}

#[test]
fn update_rebuild_keeps_encryption_and_the_archive_comment() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("r.bin"), vec![5u8; 250_000]).unwrap();
    std::fs::write(dir.path().join("c.txt"), b"kept comment\n").unwrap();
    let created = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args([
            "a", "-idq", "-m0", "-v100k", "-hppw", "-zc.txt", "v.rar", "r.bin",
        ])
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");
    {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join("r.bin"))
            .unwrap()
            .write_all(b"x")
            .unwrap();
    }
    let updated = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["u", "-idq", "-m0", "-ppw", "v.rar", "r.bin"])
        .output()
        .unwrap();
    assert!(updated.status.success(), "{updated:?}");
    let mut reader = rar_rs::ArchiveReader::open_with(
        dir.path().join("v.part1.rar"),
        rar_rs::OpenOptions::new().password("pw"),
    )
    .unwrap();
    assert!(reader.headers_encrypted(), "rebuild cleared -hp");
    assert_eq!(
        reader.comment().unwrap().as_deref(),
        Some(b"kept comment\n".as_slice())
    );
}
