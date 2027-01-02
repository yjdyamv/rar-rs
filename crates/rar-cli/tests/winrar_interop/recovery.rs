use std::process::Command;

use rar_rs::{
    ArchiveReader, ArchiveWriter, CompressionLevel, EntryWriteOptions, OpenOptions, WriterOptions,
};

use crate::support::{
    file_sha256, rar_bin, rar4_623_bin, run, temp_dir, unrar_bin, unrar_extract, unrar_test,
    write_pattern_file,
};

// ── rv/rc recovery-volume cross-validation (Phase 2.1) ─────────────────────

/// Phase 2.1 cross-validation, direction 1: WinRAR builds the volume set
/// and its `.rev` recovery volumes — both `-rv2` at create time and the
/// standalone `rv` command — we delete a middle volume, and OUR `rc` must
/// rebuild it byte-identically. Both sets use >= 10 volumes, so WinRAR
/// zero-pads the part numbers (part01..partNN); discovery, `.rev`
/// probing and rebuild must handle WinRAR's real naming.
#[test]
fn winrar_rv_then_our_rc_rebuilds_byte_identical() {
    let Some(rar) = rar_bin() else {
        eprintln!("skipped: WinRAR not found");
        return;
    };
    let dir = temp_dir();
    let src = dir.path().join("big.bin");
    write_pattern_file(&src, 1_400_000, 7); // STORE: spans ~14 x 100k volumes

    // (a) Recovery volumes created at archive time with `-rv2`.
    let set_a = dir.path().join("seta.rar");
    let (ok, out) = run(Command::new(&rar)
        .args(["a", "-m0", "-v100k", "-rv2", "-idq"])
        .arg(&set_a)
        .arg("big.bin")
        .current_dir(dir.path()));
    assert!(ok, "WinRAR -rv2 creation failed:\n{out}");
    let first_a = dir.path().join("seta.part01.rar");
    let volumes_a = rar_rs::discover_volumes(&first_a);
    assert!(
        volumes_a.len() >= 10,
        "precondition: >= 10 volumes so WinRAR zero-pads, got {}",
        volumes_a.len()
    );
    assert!(
        dir.path().join("seta.part01.rev").exists(),
        "WinRAR -rv2 must create padded .rev files"
    );

    // Delete a middle volume; our `rc` rebuilds it byte-identically.
    let victim_a = dir.path().join("seta.part07.rar");
    let victim_bytes_a = std::fs::read(&victim_a).unwrap();
    std::fs::remove_file(&victim_a).unwrap();
    let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(["rc", "-idq"])
        .arg(&first_a));
    assert!(ok, "our rar rc failed on WinRAR's padded set:\n{out}");
    assert_eq!(
        std::fs::read(&victim_a).unwrap(),
        victim_bytes_a,
        "our rc must rebuild the WinRAR volume byte-identically"
    );
    if let Some(_unrar) = unrar_bin() {
        let (ok, out) = unrar_test(&first_a, None);
        assert!(ok, "UnRAR rejected the set rebuilt by our rc:\n{out}");
    }

    // (b) Standalone `rv` command on an existing set (default 10%).
    let set_b = dir.path().join("setb.rar");
    let (ok, out) = run(Command::new(&rar)
        .args(["a", "-m0", "-v100k", "-idq"])
        .arg(&set_b)
        .arg("big.bin")
        .current_dir(dir.path()));
    assert!(ok, "WinRAR creation failed:\n{out}");
    let first_b = dir.path().join("setb.part01.rar");
    let (ok, out) = run(Command::new(&rar).args(["rv", "-idq"]).arg(&first_b));
    assert!(ok, "WinRAR rv failed:\n{out}");
    assert!(
        dir.path().join("setb.part01.rev").exists(),
        "WinRAR rv must create padded .rev files"
    );
    let victim_b = dir.path().join("setb.part05.rar");
    let victim_bytes_b = std::fs::read(&victim_b).unwrap();
    std::fs::remove_file(&victim_b).unwrap();
    let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(["rc", "-idq"])
        .arg(&first_b));
    assert!(ok, "our rar rc failed on WinRAR's rv set:\n{out}");
    assert_eq!(
        std::fs::read(&victim_b).unwrap(),
        victim_bytes_b,
        "our rc must rebuild byte-identically"
    );
    if let Some(_unrar) = unrar_bin() {
        let (ok, out) = unrar_test(&first_b, None);
        assert!(ok, "UnRAR rejected the second rebuilt set:\n{out}");
    }

    // Both rebuilt sets must also read back with our own reader.
    for first in [&first_a, &first_b] {
        let mut ar = ArchiveReader::open(first).unwrap();
        let name = ar
            .entries()
            .find(|e| e.name().ends_with("big.bin"))
            .unwrap()
            .name()
            .to_string();
        assert_eq!(
            ar.read_entry(ar.unique_entry(&name).unwrap()).unwrap(),
            std::fs::read(&src).unwrap()
        );
    }
}

/// Phase 2.1 cross-validation, direction 2: we build the volume set and
/// its `.rev` recovery volumes with our own `rv`, then WinRAR's `rc` must
/// reconstruct a deleted volume byte-identically (unpadded set: fewer
/// than 10 volumes).
#[test]
fn our_rv_then_winrar_rc_rebuilds_byte_identical() {
    let Some(rar) = rar_bin() else {
        eprintln!("skipped: WinRAR not found");
        return;
    };
    let dir = temp_dir();
    let src = dir.path().join("big.bin");
    write_pattern_file(&src, 700_000, 11); // STORE: 4 x 200k volumes

    // Our volume set (unpadded part1..part4).
    let set = dir.path().join("ours.rar");
    {
        let mut rar =
            ArchiveWriter::create_with(&set, WriterOptions::default().volume_size(200_000))
                .unwrap();
        rar.add_path_with(
            &src,
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0u8).unwrap()),
        )
        .unwrap();
        rar.finish().unwrap();
    }
    let volumes = rar_rs::discover_volumes(&set);
    assert!(
        (3..10).contains(&volumes.len()),
        "precondition: a small unpadded set, got {}",
        volumes.len()
    );

    // Our `rv` command adds the .rev files (exact count 2). Like WinRAR it
    // addresses the existing first volume; the absent base name `ours.rar`
    // is not a set path.
    let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(["rv", "-idq"])
        .arg(&volumes[0])
        .arg("2"));
    assert!(ok, "our rar rv failed:\n{out}");
    assert!(dir.path().join("ours.part1.rev").exists());
    assert!(dir.path().join("ours.part2.rev").exists());

    // Delete a middle volume; WinRAR `rc` rebuilds it byte-identically.
    let victim = volumes[1].clone();
    let victim_bytes = std::fs::read(&victim).unwrap();
    std::fs::remove_file(&victim).unwrap();
    let (ok, out) = run(Command::new(&rar).args(["rc", "-idq"]).arg(&volumes[0]));
    assert!(ok, "WinRAR rc failed on our set:\n{out}");
    assert_eq!(
        std::fs::read(&victim).unwrap(),
        victim_bytes,
        "WinRAR rc must rebuild our volume byte-identically"
    );

    // Both tools must read the rebuilt set.
    if let Some(_unrar) = unrar_bin() {
        let (ok, out) = unrar_test(&volumes[0], None);
        assert!(ok, "UnRAR rejected the rebuilt set:\n{out}");
    }
    let mut ar = ArchiveReader::open(&volumes[0]).unwrap();
    let name = ar
        .entries()
        .find(|e| e.name().ends_with("big.bin"))
        .unwrap()
        .name()
        .to_string();
    assert_eq!(
        ar.read_entry(ar.unique_entry(&name).unwrap()).unwrap(),
        std::fs::read(&src).unwrap()
    );
}

/// Partial replacement first deletes the large file. The intermediate archive
/// is just one tiny part; the original row count must survive this stage.
#[test]
fn winrar_recovers_after_partial_replacement_reexpands_a_set() {
    let (Some(rar), Some(unrar)) = (rar_bin(), unrar_bin()) else {
        eprintln!("skipped: WinRAR not found");
        return;
    };
    for (version, extra) in [
        ("-ma4", "-vn"),
        ("-ma4", "-idq"),
        ("-ma5", "-hpabc"),
        ("-ma7", "-idq"),
    ] {
        let dir = temp_dir();
        let root = dir.path();
        let write = |args: &[&str]| {
            let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
                .current_dir(root)
                .args(args));
            assert!(ok, "{version} {args:?}: {out}");
        };
        let keep = b"keep".repeat(500);
        std::fs::write(root.join("keep"), &keep).unwrap();
        std::fs::write(root.join("big"), vec![2; 68_000]).unwrap();
        write(&[
            "a", version, extra, "-m0", "-v32k", "-rv1", "-rr5", "set.rar", "big", "keep",
        ]);
        assert_eq!(rar_rs::discover_volumes(root.join("set.rar")).len(), 3);
        let payload = vec![42; 158_000];
        std::fs::write(root.join("big"), &payload).unwrap();
        write(&["a", extra, "-m0", "-df", "-t", "set.rar", "big"]);
        let volumes = rar_rs::discover_volumes(root.join("set.rar"));
        assert!((5..=6).contains(&volumes.len()), "{version}: {volumes:?}");
        assert_eq!(root.join("set.rar").exists(), extra == "-vn");
        assert!(!root.join("big").exists());
        let rows = std::fs::read_dir(root)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "rev"))
            .count();
        assert_eq!(rows, 1, "keep the original -rv1 after growing to 5–6 parts");
        let last = volumes.last().unwrap();
        let bytes = std::fs::read(last).unwrap();
        std::fs::remove_file(last).unwrap();
        let (ok, out) = run(Command::new(&rar)
            .args(["rc", "-idq", "-pabc"])
            .arg(&volumes[0]));
        assert!(ok, "{version}: {out}");
        assert!(
            std::fs::read(last).unwrap() == bytes,
            "{version} repaired tail differs"
        );
        for (name, data) in [("keep", keep), ("big", payload)] {
            let out = Command::new(&unrar)
                .args(["p", "-inul", "-pabc"])
                .arg(&volumes[0])
                .arg(name)
                .output()
                .unwrap();
            assert!(
                out.status.success() && out.stdout == data,
                "{version}: {name}"
            );
        }
    }
}

/// A comment can change both the number and the padding of the volumes
/// after the first writer closes. The official tool
/// must restore the actual final bytes, including the per-part origin.
#[test]
fn winrar_recovers_after_comment_resplits_the_staged_set() {
    let (Some(rar), Some(unrar)) = (rar_bin(), unrar_bin()) else {
        eprintln!("skipped: WinRAR not found");
        return;
    };
    for (size, count) in [(3280, 3), (17200, 10)] {
        let dir = temp_dir();
        let root = dir.path();
        let payload = vec![42; size];
        std::fs::write(root.join("a"), &payload).unwrap();
        std::fs::write(root.join("c"), [b'C'; 900]).unwrap();
        let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
            .current_dir(root)
            .args([
                "a", "-m0", "-v2k", "-rv1", "-zc", "-ams", "-t", "-df", "set.rar", "a",
            ]));
        assert!(ok, "creation failed: {out}");
        let volumes = rar_rs::discover_volumes(root.join("set.rar"));
        assert_eq!(volumes.len(), count);
        assert!(!root.join("a").exists());
        let last = volumes.last().unwrap();
        let bytes = std::fs::read(last).unwrap();
        std::fs::remove_file(last).unwrap();
        let (ok, out) = run(Command::new(&rar).args(["rc", "-idq"]).arg(&volumes[0]));
        assert!(ok, "WinRAR rc failed: {out}");
        assert_eq!(std::fs::read(last).unwrap(), bytes);
        let out = Command::new(&unrar)
            .args(["p", "-inul"])
            .arg(&volumes[0])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, payload);
    }
}

/// Phase 2.1 cross-validation, direction 3: zero-padded volume sets.
/// WinRAR creates a >= 10 volume set (part01..partNN); our `rv` adds
/// `.rev` files named with the set's zero-padding; then both WinRAR's and
/// our `rc` rebuild deleted volumes byte-identically from the same
/// `.rev` files.
#[test]
fn zero_padded_volume_sets_rv_rc_cross_validate() {
    let Some(rar) = rar_bin() else {
        eprintln!("skipped: WinRAR not found");
        return;
    };
    let dir = temp_dir();
    let src = dir.path().join("big.bin");
    write_pattern_file(&src, 1_500_000, 13); // STORE: ~15 x 100k volumes

    // WinRAR creates the padded set (>= 10 volumes -> part01..partNN).
    let set = dir.path().join("pad.rar");
    let (ok, out) = run(Command::new(&rar)
        .args(["a", "-m0", "-v100k", "-idq"])
        .arg(&set)
        .arg("big.bin")
        .current_dir(dir.path()));
    assert!(ok, "WinRAR creation failed:\n{out}");
    let first = dir.path().join("pad.part01.rar");
    let volumes = rar_rs::discover_volumes(&first);
    assert!(
        volumes.len() >= 10,
        "precondition: >= 10 volumes so WinRAR zero-pads, got {}",
        volumes.len()
    );

    // Our `rv` adds .rev files with the set's zero-padding.
    let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(["rv", "-idq"])
        .arg(&first));
    assert!(ok, "our rar rv failed on the padded set:\n{out}");
    assert!(
        dir.path().join("pad.part01.rev").exists() && dir.path().join("pad.part02.rev").exists(),
        "our .rev names must follow the set's zero-padding"
    );
    assert!(
        !dir.path().join("pad.part1.rev").exists(),
        "no unpadded .rev name may be created"
    );

    // WinRAR `rc` rebuilds a deleted volume from our .rev files.
    let victim = dir.path().join("pad.part09.rar");
    let victim_bytes = std::fs::read(&victim).unwrap();
    std::fs::remove_file(&victim).unwrap();
    let (ok, out) = run(Command::new(&rar).args(["rc", "-idq"]).arg(&first));
    assert!(ok, "WinRAR rc failed on our padded .rev files:\n{out}");
    assert_eq!(
        std::fs::read(&victim).unwrap(),
        victim_bytes,
        "WinRAR rc must rebuild from our padded .rev byte-identically"
    );

    // Our `rc` rebuilds a different volume from the same .rev files.
    let victim2 = dir.path().join("pad.part12.rar");
    let victim2_bytes = std::fs::read(&victim2).unwrap();
    std::fs::remove_file(&victim2).unwrap();
    let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(["rc", "-idq"])
        .arg(&first));
    assert!(ok, "our rar rc failed on the padded set:\n{out}");
    assert_eq!(
        std::fs::read(&victim2).unwrap(),
        victim2_bytes,
        "our rc must rebuild from the same .rev files byte-identically"
    );

    // Both tools validate the final set.
    if let Some(_unrar) = unrar_bin() {
        let (ok, out) = unrar_test(&first, None);
        assert!(ok, "UnRAR rejected the rebuilt padded set:\n{out}");
    }
    let mut ar = ArchiveReader::open(&first).unwrap();
    let name = ar
        .entries()
        .find(|e| e.name().ends_with("big.bin"))
        .unwrap()
        .name()
        .to_string();
    assert_eq!(
        ar.read_entry(ar.unique_entry(&name).unwrap()).unwrap(),
        std::fs::read(&src).unwrap()
    );
}

/// Recovery record (`-rr`) + encryption (`-p`): both directions. Single
/// volume only (WinRAR forbids inline recovery records on multi-volume
/// sets, which use `.rev` instead).
#[test]
fn recovery_record_with_encryption_interops() {
    let dir = temp_dir();
    let src = dir.path().join("rr.bin");
    write_pattern_file(&src, 3 * 1024 * 1024, 31);

    // WinRAR -> ours: -rr + -p, then we read with the password.
    if let Some(rar) = rar_bin() {
        let arc = dir.path().join("win_rr.rar");
        let (ok, out) = run(Command::new(&rar)
            .args(["a", "-rr", "-psecret", "-idq"])
            .arg(&arc)
            .arg("rr.bin")
            .current_dir(dir.path()));
        assert!(ok, "WinRAR -rr -p failed:\n{out}");
        let mut ar = ArchiveReader::open_with(&arc, OpenOptions::new().password("secret")).unwrap();
        let name = ar.entries().next().unwrap().name().to_string();
        assert_eq!(
            ar.read_entry(ar.unique_entry(&name).unwrap()).unwrap(),
            std::fs::read(&src).unwrap(),
            "rar-rs read a different file from WinRAR's -rr -p archive"
        );
    }

    // Ours -> WinRAR: recovery_percent + password.
    let arc = dir.path().join("ours_rr.rar");
    {
        let mut rar = ArchiveWriter::create_with(
            &arc,
            WriterOptions::default()
                .password("secret")
                .recovery_percent(10),
        )
        .unwrap();
        rar.add_path_with(
            &src,
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3u8).unwrap()),
        )
        .unwrap();
        rar.finish().unwrap();
    }
    if let Some(_unrar) = unrar_bin() {
        let (ok, out) = unrar_test(&arc, Some("secret"));
        assert!(ok, "UnRAR rejected our -rr -p archive:\n{out}");
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();
        let (ok, out) = unrar_extract(&arc, &dest, Some("secret"));
        assert!(ok, "UnRAR failed to extract our -rr -p archive:\n{out}");
        assert_eq!(
            file_sha256(&dest.join("rr.bin")),
            file_sha256(&src),
            "WinRAR extracted different bytes from our -rr -p archive"
        );
    }
}

/// RAR4 inline recovery records (`-ma4 -rr`) interoperate both ways with
/// WinRAR 6.23 (the last RAR4 writer): WinRAR's `rar r` repairs damage
/// from OUR NEWSUB (0x7a) record byte-identically, and OUR repair path
/// rebuilds a damaged WinRAR-made RAR4 RR archive.
#[test]
fn rar4_recovery_record_interops_with_winrar() {
    let dir = temp_dir();
    // Pseudo-random payload (NOT the periodic pattern: WinRAR 6.23's RAR4
    // repair mis-rebuilds periodic data whether the record is its own or
    // ours, so a byte-identical repair check needs aperiodic bytes).
    let src = dir.path().join("rr4.bin");
    let mut content = Vec::with_capacity(500 * 1024);
    let mut seed = 41u32;
    while content.len() < 500 * 1024 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        content.push((seed >> 24) as u8);
    }
    std::fs::write(&src, &content).unwrap();

    // A stored RAR4 member's payload starts right after the file header,
    // which sits after the 7-byte signature + 13-byte main header. The
    // file header's own head_size field (offset +5 within it) tells where.
    fn payload_offset(raw: &[u8]) -> usize {
        let fh = 7 + 13;
        assert_eq!(&raw[..7], b"Rar!\x1a\x07\x00");
        let hsize = u16::from_le_bytes([raw[fh + 5], raw[fh + 6]]) as usize;
        fh + hsize
    }

    // Ours -> WinRAR: create with -ma4 -rr10%, damage a payload sector, and
    // both OUR repair and WinRAR's `rar r` rebuild it.
    let arc = dir.path().join("our_rr4.rar");
    let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(["a", "-ma4", "-m0", "-rr10%", "-idq"])
        .arg(&arc)
        .arg("rr4.bin")
        .current_dir(dir.path()));
    assert!(ok, "our rar -ma4 -rr10% failed:\n{out}");

    // Our own repair round-trip: damage -> fix -> byte-identical.
    let mut damaged = std::fs::read(&arc).unwrap();
    let start = payload_offset(&damaged);
    damaged[start + 8000..start + 8000 + 128].fill(0x5a);
    let damaged_path = dir.path().join("our_rr4_damaged.rar");
    std::fs::write(&damaged_path, &damaged).unwrap();
    let fixed_path = dir.path().join("our_rr4_fixed.rar");
    let repaired = rar_rs::repair_archive(&damaged_path, &fixed_path).expect("our repair");
    assert!(
        repaired.is_repaired(),
        "our repair must find and fix the damage: {repaired:?}"
    );
    assert_eq!(
        std::fs::read(&fixed_path).unwrap(),
        std::fs::read(&arc).unwrap(),
        "our repair must restore the archive byte-identically"
    );

    // The current RAR repairs the record; only the opposite direction
    // below needs the historical writer for -ma4.
    if let Some(rar) = rar_bin() {
        let (ok, out) = run(Command::new(&rar)
            .args(["r", "-y", "-idq"])
            .arg("our_rr4_damaged.rar")
            .current_dir(dir.path()));
        assert!(ok, "WinRAR r failed on our RAR4 RR archive:\n{out}");
        let win_fixed = dir.path().join("fixed.our_rr4_damaged.rar");
        assert!(
            win_fixed.exists(),
            "WinRAR must write fixed.our_rr4_damaged.rar"
        );
        // The extract check needs `unrar`, which a Windows WinRAR install
        // provides; the Linux tool cache may hold only `rar`, so skip this
        // one check rather than unwrap a missing tool (the same `if let
        // Some(...)` guard the rest of the suite uses).
        if let Some(unrar) = unrar_bin() {
            let out_dir = dir.path().join("win_rr4_out");
            std::fs::create_dir_all(&out_dir).unwrap();
            let (ok, out) = run(Command::new(unrar)
                .args(["x", "-idq", "-o+", "-y"])
                .arg(&win_fixed)
                .arg(&out_dir));
            assert!(ok, "UnRAR x of the WinRAR-fixed archive failed:\n{out}");
            assert_eq!(
                file_sha256(&out_dir.join("rr4.bin")),
                file_sha256(&src),
                "WinRAR rebuilt different bytes from our RAR4 RR record"
            );
        }
    }

    // WinRAR -> ours: WinRAR 6.23 creates the record, we repair damage.
    if let Some(rar) = rar4_623_bin() {
        let warc = dir.path().join("win_rr4.rar");
        let (ok, out) = run(Command::new(&rar)
            .args(["a", "-ma4", "-m0", "-rr10%", "-idq"])
            .arg(&warc)
            .arg("rr4.bin")
            .current_dir(dir.path()));
        assert!(ok, "WinRAR -ma4 -rr10% failed:\n{out}");
        let mut wdamaged = std::fs::read(&warc).unwrap();
        let wstart = payload_offset(&wdamaged);
        wdamaged[wstart + 12345..wstart + 12345 + 96].fill(0xa5);
        let wdamaged_path = dir.path().join("win_rr4_damaged.rar");
        std::fs::write(&wdamaged_path, &wdamaged).unwrap();
        let wfixed_path = dir.path().join("win_rr4_fixed.rar");
        let repaired = rar_rs::repair_archive(&wdamaged_path, &wfixed_path).expect("our repair");
        assert!(
            repaired.is_repaired(),
            "our repair must fix the WinRAR RAR4 RR archive: {repaired:?}"
        );
        let mut ar = ArchiveReader::open(&wfixed_path).unwrap();
        assert_eq!(
            ar.read_entry(ar.unique_entry("rr4.bin").unwrap()).unwrap(),
            std::fs::read(&src).unwrap(),
            "we repaired WinRAR's RAR4 RR archive to different bytes"
        );
    }
}

/// Check entire volumes, not just the payload after the module. RAR4
/// locking also changes bytes covered by both ENDARC and the parity row.
#[test]
fn sfx_recovery_covers_the_final_first_volume() {
    let Some(rar) = rar_bin() else { return };
    let module = rar.with_file_name(if cfg!(windows) {
        "Default.SFX"
    } else {
        "default.sfx"
    });
    if !module.is_file() {
        assert!(
            std::env::var_os("SA_REQUIRE_WINRAR").is_none(),
            "missing {}",
            module.display()
        );
        eprintln!("SKIPPED (no official SFX module)");
        return;
    }
    let module = std::path::absolute(module).unwrap();
    let stub = std::fs::read(&module).unwrap();
    let ours = std::path::Path::new(env!("CARGO_BIN_EXE_rar"));
    for (producer, repair, version) in [
        (ours, rar.as_path(), "-ma4"),
        (ours, rar.as_path(), "-ma5"),
        (rar.as_path(), ours, "-ma5"),
    ] {
        let dir = temp_dir();
        let root = dir.path();
        write_pattern_file(&root.join("data"), 1_500_000, 15);
        let mut create = Command::new(producer);
        create
            .current_dir(root)
            .args(["a", version, "-v1m", "-m0", "-rv1", "-idq"]);
        if version == "-ma4" {
            create.arg("-k");
        }
        let (ok, log) = run(create
            .arg(format!("-sfx{}", module.display()))
            .args(["set.rar", "data"]));
        assert!(ok, "{version}: {log}");
        let first = root.join(if cfg!(windows) {
            "set.part1.exe"
        } else {
            "set.part1.sfx"
        });
        let bytes = std::fs::read(&first).unwrap();
        assert!(bytes.starts_with(&stub));
        assert_eq!(bytes.len(), 1 << 20);
        for victim in [root.join("set.part2.rar"), first.clone()] {
            let expected = file_sha256(&victim);
            std::fs::remove_file(&victim).unwrap();
            let (ok, log) =
                run(Command::new(repair)
                    .current_dir(root)
                    .args(["rc", "-idq", "set.part1.rev"]));
            assert!(ok, "{version}: {log}");
            let rebuilt = if victim.exists() {
                victim.clone()
            } else {
                victim.with_extension("rar")
            };
            assert_eq!(file_sha256(&rebuilt), expected, "{version}: {log}");
            if victim != first {
                assert!(!root.join("set.part1.rar").exists());
            }
        }
    }
}

// ── RAR 1.5–4.x `.rev` (legacy recovery volumes) ──────────────────────────

/// Legacy RAR4 sets: our `rv` output is byte-identical to WinRAR's (the
/// trailer layout our zero-tailed `ENDARC` selects), and each side can
/// rebuild a deleted volume from the other's `.rev` files.
#[test]
fn rar4_recovery_volumes_match_winrar_byte_for_byte() {
    let Some(rar) = rar_bin() else {
        eprintln!("skipped: WinRAR not found");
        return;
    };
    let dir = temp_dir();
    let src = dir.path().join("big.bin");
    write_pattern_file(&src, 400_000, 21);

    // Our RAR4 set (`-ma4`, modern `.partNN.rar` naming).
    let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(["a", "-ma4", "-m0", "-v100k", "-idq"])
        .arg(dir.path().join("r4.rar"))
        .arg("big.bin")
        .current_dir(dir.path()));
    assert!(ok, "our -ma4 creation failed:\n{out}");
    let volumes = rar_rs::discover_volumes(dir.path().join("r4.rar"));
    assert!(volumes.len() >= 4, "expected several volumes");
    let first = volumes[0].clone();

    let ours = dir.path().join("ours");
    let theirs = dir.path().join("theirs");
    std::fs::create_dir_all(&ours).unwrap();
    std::fs::create_dir_all(&theirs).unwrap();
    for volume in &volumes {
        let name = volume.file_name().unwrap();
        std::fs::copy(volume, ours.join(name)).unwrap();
        std::fs::copy(volume, theirs.join(name)).unwrap();
    }
    let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(["rv", "-idq"])
        .arg(ours.join(first.file_name().unwrap()))
        .arg("2"));
    assert!(ok, "our rar rv2 failed:\n{out}");
    let (ok, out) = run(Command::new(&rar)
        .args(["rv2", "-idq"])
        .arg(theirs.join(first.file_name().unwrap())));
    assert!(ok, "WinRAR rv2 failed:\n{out}");

    let our_revs: Vec<_> = std::fs::read_dir(&ours)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".rev"))
        .collect();
    assert!(!our_revs.is_empty());
    for name in &our_revs {
        assert_eq!(
            std::fs::read(ours.join(name)).unwrap(),
            std::fs::read(theirs.join(name)).unwrap(),
            "{name}: our legacy .rev must match WinRAR byte-for-byte"
        );
    }

    // WinRAR rebuilds from OUR .rev.
    let victim_ours = ours.join(volumes[1].file_name().unwrap());
    let saved = std::fs::read(&victim_ours).unwrap();
    std::fs::remove_file(&victim_ours).unwrap();
    let (ok, out) = run(Command::new(&rar)
        .args(["rc", "-idq"])
        .arg(ours.join(first.file_name().unwrap())));
    assert!(ok, "WinRAR rc failed on our .rev files:\n{out}");
    assert_eq!(std::fs::read(&victim_ours).unwrap(), saved);

    // We rebuild from WinRAR's .rev.
    let victim_theirs = theirs.join(volumes[1].file_name().unwrap());
    let saved = std::fs::read(&victim_theirs).unwrap();
    std::fs::remove_file(&victim_theirs).unwrap();
    let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(["rc", "-idq"])
        .arg(theirs.join(first.file_name().unwrap())));
    assert!(ok, "our rc failed on WinRAR's .rev files:\n{out}");
    assert_eq!(std::fs::read(&victim_theirs).unwrap(), saved);
}

/// WinRAR 6.23 creates a RAR4 set; WinRAR 7.30 writes the trailer-format
/// `.rev` files (its zero-tailed `ENDARC` selects that layout); our `rv`
/// output must match them byte-for-byte and our `rc` must rebuild both a
/// missing middle and the short last volume.
#[test]
fn rar4_trailer_layout_matches_and_rebuilds() {
    let Some(rar623) = rar4_623_bin() else {
        eprintln!("skipped: WinRAR 6.23 not cached");
        return;
    };
    let Some(rar) = rar_bin() else {
        eprintln!("skipped: WinRAR not found");
        return;
    };
    let dir = temp_dir();
    let src = dir.path().join("big.bin");
    write_pattern_file(&src, 400_000, 23);

    let (ok, out) = run(Command::new(&rar623)
        .args(["a", "-ma4", "-m0", "-v100k", "-idq"])
        .arg(dir.path().join("t.rar"))
        .arg("big.bin")
        .current_dir(dir.path()));
    assert!(ok, "WinRAR 6.23 creation failed:\n{out}");
    let first = dir.path().join("t.part1.rar");
    let volumes = rar_rs::discover_volumes(&first);
    assert!(volumes.len() >= 4, "expected several volumes");

    let ours = dir.path().join("ours");
    let theirs = dir.path().join("theirs");
    std::fs::create_dir_all(&ours).unwrap();
    std::fs::create_dir_all(&theirs).unwrap();
    for volume in &volumes {
        let name = volume.file_name().unwrap();
        std::fs::copy(volume, ours.join(name)).unwrap();
        std::fs::copy(volume, theirs.join(name)).unwrap();
    }
    let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(["rv", "-idq"])
        .arg(ours.join(first.file_name().unwrap()))
        .arg("2"));
    assert!(ok, "our rar rv2 failed:\n{out}");
    let (ok, out) = run(Command::new(&rar)
        .args(["rv2", "-idq"])
        .arg(theirs.join(first.file_name().unwrap())));
    assert!(ok, "WinRAR rv2 failed:\n{out}");
    for index in 1..=2 {
        let name = format!("t.part{index}.rev");
        assert_eq!(
            std::fs::read(ours.join(&name)).unwrap(),
            std::fs::read(theirs.join(&name)).unwrap(),
            "{name}: trailer .rev must match WinRAR byte-for-byte"
        );
    }

    // Missing middle volume.
    let victim = theirs.join(volumes[1].file_name().unwrap());
    let saved = std::fs::read(&victim).unwrap();
    std::fs::remove_file(&victim).unwrap();
    let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(["rc", "-idq"])
        .arg(theirs.join(first.file_name().unwrap())));
    assert!(ok, "our rc failed on the trailer set:\n{out}");
    assert_eq!(std::fs::read(&victim).unwrap(), saved);

    // Missing short last volume (truncated at ENDARC).
    let victim = theirs.join(volumes.last().unwrap().file_name().unwrap());
    let saved = std::fs::read(&victim).unwrap();
    std::fs::remove_file(&victim).unwrap();
    let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(["rc", "-idq"])
        .arg(theirs.join(first.file_name().unwrap())));
    assert!(ok, "our rc failed on the last volume:\n{out}");
    assert_eq!(std::fs::read(&victim).unwrap(), saved);
}

/// `a -ma4 -v -rv2` at create time: WinRAR's `rc` must rebuild a deleted
/// volume from the `.rev` files our create pipeline emitted.
#[test]
fn rar4_create_rv_winrar_rc_rebuilds() {
    let Some(rar) = rar_bin() else {
        eprintln!("skipped: WinRAR not found");
        return;
    };
    let dir = temp_dir();
    let src = dir.path().join("big.bin");
    write_pattern_file(&src, 400_000, 29);
    let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(["a", "-ma4", "-m0", "-v100k", "-rv2", "-idq"])
        .arg(dir.path().join("cr.rar"))
        .arg("big.bin")
        .current_dir(dir.path()));
    assert!(ok, "our -ma4 -rv2 creation failed:\n{out}");
    let volumes = rar_rs::discover_volumes(dir.path().join("cr.rar"));
    assert!(volumes.len() >= 4, "expected several volumes");
    let first = volumes[0].clone();
    assert!(dir.path().join("cr.part1.rev").exists());
    assert!(dir.path().join("cr.part2.rev").exists());

    let victim = volumes[1].clone();
    let saved = std::fs::read(&victim).unwrap();
    std::fs::remove_file(&victim).unwrap();
    let (ok, out) = run(Command::new(&rar).args(["rc", "-idq"]).arg(&first));
    assert!(ok, "WinRAR rc failed on our create-time .rev files:\n{out}");
    assert_eq!(std::fs::read(&victim).unwrap(), saved);
}

/// RAR5 `.rev` parity: the same byte-identical volume set fed to both `rv3`
/// implementations must yield byte-identical `.rev` files, because the
/// recovery volume encodes the offsets and lengths of the data volumes.
/// Both directions of `rc` then have to rebuild a deleted middle volume.
#[test]
fn rar5_recovery_volumes_match_winrar_byte_for_byte() {
    let Some(rar) = rar_bin() else {
        eprintln!("skipped: WinRAR not found");
        return;
    };
    let dir = temp_dir();
    let src = dir.path().join("big.bin");
    write_pattern_file(&src, 200_000, 37);

    let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(["a", "-m0", "-v32k", "-idq"])
        .arg(dir.path().join("r5.rar"))
        .arg("big.bin")
        .current_dir(dir.path()));
    assert!(ok, "our RAR5 creation failed:\n{out}");
    let volumes = rar_rs::discover_volumes(dir.path().join("r5.rar"));
    assert!(volumes.len() >= 4, "expected several volumes");
    let first = volumes[0].clone();

    let ours = dir.path().join("ours");
    let theirs = dir.path().join("theirs");
    std::fs::create_dir_all(&ours).unwrap();
    std::fs::create_dir_all(&theirs).unwrap();
    for volume in &volumes {
        let name = volume.file_name().unwrap();
        std::fs::copy(volume, ours.join(name)).unwrap();
        std::fs::copy(volume, theirs.join(name)).unwrap();
    }
    let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(["rv", "-idq"])
        .arg(ours.join(first.file_name().unwrap()))
        .arg("3"));
    assert!(ok, "our rar rv3 failed:\n{out}");
    let (ok, out) = run(Command::new(&rar)
        .args(["rv3", "-idq"])
        .arg(theirs.join(first.file_name().unwrap())));
    assert!(ok, "WinRAR rv3 failed:\n{out}");

    let our_revs: Vec<String> = std::fs::read_dir(&ours)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".rev"))
        .collect();
    assert_eq!(
        our_revs.len(),
        3,
        "expected three .rev volumes: {our_revs:?}"
    );
    for name in &our_revs {
        assert_eq!(
            std::fs::read(ours.join(name)).unwrap(),
            std::fs::read(theirs.join(name)).unwrap(),
            "{name}: our RAR5 .rev must match WinRAR byte-for-byte"
        );
    }

    // WinRAR rebuilds a middle volume from OUR .rev files.
    let victim_ours = ours.join(volumes[1].file_name().unwrap());
    let saved = std::fs::read(&victim_ours).unwrap();
    std::fs::remove_file(&victim_ours).unwrap();
    let (ok, out) = run(Command::new(&rar)
        .args(["rc", "-idq"])
        .arg(ours.join(first.file_name().unwrap())));
    assert!(ok, "WinRAR rc failed on our RAR5 .rev files:\n{out}");
    assert_eq!(std::fs::read(&victim_ours).unwrap(), saved);

    // We rebuild a middle volume from WinRAR's .rev files.
    let victim_theirs = theirs.join(volumes[1].file_name().unwrap());
    let saved = std::fs::read(&victim_theirs).unwrap();
    std::fs::remove_file(&victim_theirs).unwrap();
    let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(["rc", "-idq"])
        .arg(theirs.join(first.file_name().unwrap())));
    assert!(ok, "our rc failed on WinRAR's RAR5 .rev files:\n{out}");
    assert_eq!(std::fs::read(&victim_theirs).unwrap(), saved);
}
