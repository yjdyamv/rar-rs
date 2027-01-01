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

/// WinRAR's `-limm<size>`: memory usage is checked against the decoding
/// dictionary of compressed members, with official exit code 15 and exact
/// stderr diagnostics. Store members allocate no dictionary, malformed
/// switches are parsed like `-limd`, and quiet modes behave like WinRAR 7.30.
#[test]
fn cli_limm_matches_winrar_memory_limit() {
    let dir = make_temp_dir();
    let payload = vec![b'x'; 64 * 1024];
    std::fs::write(dir.path().join("a.bin"), &payload).unwrap();

    for (format, archive_name) in [("-ma5", "limm5.rar"), ("-ma4", "limm4.rar")] {
        let archive = dir.path().join(archive_name);
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", "-idq", format, "-m1", "-md128k"])
            .arg(&archive)
            .arg("a.bin")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "archive creation must succeed");

        // 1 KiB < the 128 KiB member dictionary: exit 15, the exact diagnostic
        // on stderr, `Program aborted` on stdout, and no destination created.
        let out = dir.path().join(format!("out-{archive_name}"));
        let result = std::process::Command::new(RAR_CLI)
            .args(["x", "-y", "-limm1k"])
            .arg(&archive)
            .arg("--dest")
            .arg(&out)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(15));
        assert!(!out.join("a.bin").exists());
        assert_eq!(
            result.stderr,
            b"\r\nMemory usage limit exceeded. Allowed 1024 bytes, current 131072 bytes."
        );
        assert!(
            String::from_utf8_lossy(&result.stdout).contains("Program aborted"),
            "stdout: {:?}",
            String::from_utf8_lossy(&result.stdout)
        );

        // `-idq`: stderr diagnostic stays, stdout is silent. `-inul` hides
        // both while keeping exit 15.
        let quiet_out = dir.path().join(format!("quiet-{archive_name}"));
        let quiet = std::process::Command::new(RAR_CLI)
            .args(["x", "-y", "-limm1k", "-idq"])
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
            b"\r\nMemory usage limit exceeded. Allowed 1024 bytes, current 131072 bytes."
        );

        let silent_out = dir.path().join(format!("silent-{archive_name}"));
        let silent = std::process::Command::new(RAR_CLI)
            .args(["x", "-y", "-limm1k", "-inul"])
            .arg(&archive)
            .arg("--dest")
            .arg(&silent_out)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(silent.status.code(), Some(15));
        assert!(silent.stdout.is_empty());
        assert!(silent.stderr.is_empty());

        // `unrar`, `t` and `p` share the contract.
        let unrar_out = dir.path().join(format!("unrar-{archive_name}"));
        let unrar = std::process::Command::new(UNRAR_CLI)
            .args(["x", "-y", "-limm1k"])
            .arg(&archive)
            .arg("--dest")
            .arg(&unrar_out)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(unrar.status.code(), Some(15));
        assert!(!unrar_out.join("a.bin").exists());
        assert_eq!(
            unrar.stderr,
            b"\r\nMemory usage limit exceeded. Allowed 1024 bytes, current 131072 bytes."
        );

        let test = std::process::Command::new(RAR_CLI)
            .args(["t", "-limm1k"])
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(test.status.code(), Some(15));
        assert_eq!(
            test.stderr,
            b"\r\nMemory usage limit exceeded. Allowed 1024 bytes, current 131072 bytes."
        );
        assert!(
            String::from_utf8_lossy(&test.stdout).contains("Program aborted"),
            "stdout: {:?}",
            String::from_utf8_lossy(&test.stdout)
        );

        let print = std::process::Command::new(RAR_CLI)
            .args(["p", "-limm1k"])
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(print.status.code(), Some(15));
        assert!(print.stdout.is_empty());
        assert_eq!(
            print.stderr,
            b"\r\nMemory usage limit exceeded. Allowed 1024 bytes, current 131072 bytes."
        );

        for cli in [RAR_CLI, UNRAR_CLI] {
            for command in [&["p"][..], &["x", "-so"][..]] {
                let both = std::process::Command::new(cli)
                    .args(command)
                    .args(["-limm1k", "-limd1"])
                    .arg(&archive)
                    .current_dir(dir.path())
                    .output()
                    .unwrap();
                assert_eq!(both.status.code(), Some(15));
                assert!(both.stdout.is_empty());
                assert_eq!(both.stderr, print.stderr);

                let disk = std::process::Command::new(cli)
                    .args(command)
                    .args(["-limm128k", "-limd1"])
                    .arg(&archive)
                    .current_dir(dir.path())
                    .output()
                    .unwrap();
                assert_eq!(disk.status.code(), Some(15));
                assert!(disk.stdout.is_empty());
                assert_eq!(
                    disk.stderr,
                    b"\r\nDisk write limit exceeded. Allowed 1 bytes, current 65536 bytes."
                );
            }
        }

        // A limit at the member dictionary size succeeds, and bare/0 mean
        // unlimited.
        for (limit, out_name) in [
            ("-limm128k", format!("at-limit-{archive_name}")),
            ("-limm", format!("bare-{archive_name}")),
            ("-limm0", format!("zero-{archive_name}")),
        ] {
            let ok_out = dir.path().join(out_name);
            let ok = std::process::Command::new(RAR_CLI)
                .args(["x", "-y", limit])
                .arg(&archive)
                .arg("--dest")
                .arg(&ok_out)
                .current_dir(dir.path())
                .output()
                .unwrap();
            assert!(
                ok.status.success(),
                "{limit} must extract: {:?}",
                String::from_utf8_lossy(&ok.stderr)
            );
            assert_eq!(std::fs::read(ok_out.join("a.bin")).unwrap(), payload);
        }

        // Listings accept and ignore the memory limit, like WinRAR.
        let list = std::process::Command::new(RAR_CLI)
            .args(["l", "-limm1k"])
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(list.status.success());
    }

    // A STORE member allocates no decoding dictionary, so a limit below the
    // header's dictionary does not refuse it (WinRAR 7.30).
    let store = dir.path().join("store.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-ma5", "-m0"])
        .arg(&store)
        .arg("a.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let store_out = dir.path().join("store-out");
    let store_ok = std::process::Command::new(RAR_CLI)
        .args(["x", "-y", "-limm1k"])
        .arg(&store)
        .arg("--dest")
        .arg(&store_out)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        store_ok.status.success(),
        "stderr: {:?}",
        String::from_utf8_lossy(&store_ok.stderr)
    );
    assert_eq!(std::fs::read(store_out.join("a.bin")).unwrap(), payload);
}

#[test]
fn cli_limm_propagates_before_missing_volume_diagnostics() {
    let dir = make_temp_dir();
    let root = dir.path();
    std::fs::write(root.join("a.bin"), vec![b'x'; 64 * 1024]).unwrap();
    std::fs::write(root.join("b.bin"), pseudo_random_bytes(30_000, 7)).unwrap();
    let created = std::process::Command::new(RAR_CLI)
        .current_dir(root)
        .args([
            "a", "-idq", "-m1", "-md128k", "-v20k", "set.rar", "a.bin", "b.bin",
        ])
        .status()
        .unwrap();
    assert!(created.success());
    std::fs::remove_file(root.join("set.part2.rar")).unwrap();
    let printed = std::process::Command::new(RAR_CLI)
        .current_dir(root)
        .args(["p", "-limm1k", "set.part1.rar"])
        .output()
        .unwrap();
    assert_eq!(printed.status.code(), Some(15));
    assert!(printed.stdout.is_empty());
    assert_eq!(
        printed.stderr,
        b"\r\nMemory usage limit exceeded. Allowed 1024 bytes, current 131072 bytes."
    );
}

#[test]
fn cli_da_keeps_unrelated_and_extracted_files() {
    for cli in [RAR_CLI, UNRAR_CLI] {
        let dir = make_temp_dir();
        let root = dir.path();
        std::fs::write(root.join("arc.notes.rev"), b"member").unwrap();
        let status = std::process::Command::new(RAR_CLI)
            .current_dir(root)
            .args(["a", "-idq", "arc.rar", "arc.notes.rev"])
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::remove_file(root.join("arc.notes.rev")).unwrap();
        let unrelated = ["arc.spare.rev", "arc1.rev", "arc.part1.rev"];
        for name in unrelated {
            std::fs::write(root.join(name), b"keep").unwrap();
        }
        // An independently valid archive also matches discovery by name.
        std::fs::copy(root.join("arc.rar"), root.join("arc.r00")).unwrap();
        let status = std::process::Command::new(cli)
            .current_dir(root)
            .args(["x", "-da", "-o+", "-idq", "arc.rar"])
            .status()
            .unwrap();
        assert!(status.success());
        assert!(!root.join("arc.rar").exists());
        assert!(root.join("arc.r00").exists());
        assert_eq!(
            std::fs::read(root.join("arc.notes.rev")).unwrap(),
            b"member"
        );
        for name in unrelated {
            assert_eq!(std::fs::read(root.join(name)).unwrap(), b"keep");
        }
    }
}

#[test]
fn cli_da_deletes_verified_sets_but_not_replaced_recovery_volumes() {
    for (cli, format, old) in [
        (RAR_CLI, "-ma5", false),
        (UNRAR_CLI, "-ma4", false),
        (RAR_CLI, "-ma4", true),
    ] {
        let dir = make_temp_dir();
        let root = dir.path();
        let payload = pseudo_random_bytes(72 * 1024, 42);
        let (data, replaced, recovery, fake) = if old {
            (
                ["set.rar", "set.r00", "set.r01"],
                "set1.rev",
                "set2.rev",
                "set3.rev",
            )
        } else {
            (
                ["set.part1.rar", "set.part2.rar", "set.part3.rar"],
                "set.part1.rev",
                "set.part2.rev",
                "set.part3.rev",
            )
        };
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(root.join("src/payload"), &payload).unwrap();
        std::fs::write(root.join("src").join(replaced), b"replacement").unwrap();
        let mut create = std::process::Command::new(RAR_CLI);
        create
            .current_dir(root.join("src"))
            .args(["a", "-idq", format, "-m0", "-v32k", "-rv2"]);
        if old {
            create.arg("-vn");
        }
        let status = create
            .arg(root.join("set.rar"))
            .args(["payload", replaced])
            .status()
            .unwrap();
        assert!(status.success());
        for name in data.into_iter().chain([replaced, recovery]) {
            assert!(root.join(name).is_file(), "expected {name}");
        }
        std::fs::write(root.join(fake), b"not a recovery volume").unwrap();
        let status = std::process::Command::new(cli)
            .current_dir(root)
            .args(["x", "-da", "-o+", "-idq", data[0]])
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(std::fs::read(root.join("payload")).unwrap(), payload);
        assert_eq!(std::fs::read(root.join(replaced)).unwrap(), b"replacement");
        assert_eq!(
            std::fs::read(root.join(fake)).unwrap(),
            b"not a recovery volume"
        );
        for name in data.into_iter().chain([recovery]) {
            assert!(!root.join(name).exists(), "{format} -da left {name}");
        }
    }
}

#[test]
fn cli_log_never_truncates_an_input_or_the_only_extracted_copy() {
    for (command, log) in [
        ("l", "set.rar"),
        ("d", "set.rar"),
        ("x", "set.rar"),
        ("x", "keep"),
    ] {
        let dir = make_temp_dir();
        let root = dir.path();
        let archive = root.join("set.rar");
        let mut writer = rar_rs::ArchiveWriter::create(&archive).unwrap();
        writer.add_bytes("keep", b"original").unwrap();
        writer.add_bytes("other", b"remove").unwrap();
        writer.finish().unwrap();
        let mut run = std::process::Command::new(RAR_CLI);
        run.current_dir(root)
            .arg(command)
            .arg(format!("-log={log}"));
        if command == "x" {
            run.arg("-da");
        }
        run.arg("set.rar");
        if command == "d" {
            run.arg("other");
        }
        let output = run.output().unwrap();
        assert!(!output.status.success(), "{command} -log={log}");
        let mut reader = rar_rs::ArchiveReader::open(&archive).unwrap();
        let keep = reader.unique_entry("keep").unwrap();
        assert_eq!(reader.read_entry(keep).unwrap(), b"original");
        if command == "x" {
            assert_eq!(std::fs::read(root.join("keep")).unwrap(), b"original");
        }
    }
}

#[test]
fn cli_da_reads_but_does_not_delete_mixed_rar14_volumes() {
    let dir = make_temp_dir();
    let root = dir.path();
    let mixed = ["set.part1.rar", "set.part1.r00", "set.part1.r01"];
    let mut writer = rar_rs::ArchiveWriter::create_with(
        root.join("original.rar"),
        rar_rs::WriterOptions::new()
            .compression(rar_rs::ArchiveVersion::V14)
            .volume_size(1024),
    )
    .unwrap();
    writer
        .add_bytes_with(
            "a",
            &[42; 2000],
            rar_rs::EntryWriteOptions::new().compression_level(rar_rs::CompressionLevel::STORE),
        )
        .unwrap();
    let volumes = writer.finish().unwrap().into_volume_paths();
    assert_eq!(volumes.len(), mixed.len());
    for (from, name) in volumes.iter().zip(mixed) {
        std::fs::rename(from, root.join(name)).unwrap();
    }
    std::fs::copy(root.join(mixed[1]), root.join("set.part2.rar")).unwrap();
    std::fs::copy(root.join(mixed[2]), root.join("set.part3.rar")).unwrap();
    let snapshot = || {
        mixed
            .into_iter()
            .chain(["set.part2.rar", "set.part3.rar"])
            .map(|name| std::fs::read(root.join(name)).unwrap())
            .collect::<Vec<_>>()
    };
    let before = snapshot();
    let status = std::process::Command::new(RAR_CLI)
        .current_dir(root)
        .args(["x", "-da", "-idq", mixed[0]])
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read(root.join("a")).unwrap(), [42; 2000]);
    assert_eq!(snapshot(), before);
}

#[test]
fn cli_da_keeps_genuine_recovery_volume_from_another_set() {
    for format in ["-ma5", "-ma4"] {
        let dir = make_temp_dir();
        let root = dir.path();
        for (base, seed) in [("arc.rar", 1), ("other.rar", 2)] {
            std::fs::write(root.join("payload"), pseudo_random_bytes(72 * 1024, seed)).unwrap();
            let status = std::process::Command::new(RAR_CLI)
                .current_dir(root)
                .args(["a", "-idq", format, "-m0", "-v32k", "-rv1", base, "payload"])
                .status()
                .unwrap();
            assert!(status.success());
        }
        // Correct name, size, row and volume counts, but wrong data.
        let other = std::fs::read(root.join("other.part1.rev")).unwrap();
        std::fs::write(root.join("arc.part1.rev"), &other).unwrap();
        let status = std::process::Command::new(UNRAR_CLI)
            .current_dir(root)
            .args(["x", "-da", "-o+", "-idq", "arc.part2.rar"])
            .status()
            .unwrap();
        assert!(status.success());
        assert!(!root.join("arc.part1.rar").exists());
        assert!(!root.join("arc.part2.rar").exists());
        assert!(!root.join("arc.part3.rar").exists());
        assert_eq!(std::fs::read(root.join("arc.part1.rev")).unwrap(), other);
    }
}
