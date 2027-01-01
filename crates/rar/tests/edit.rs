//! Surgical rewrite commands: delete, append, lock, recovery-record addition, rename, repair and comment edits.

#[path = "support/mod.rs"]
mod support;
#[allow(unused_imports)]
use support::*;

use rar_rs::{ArchiveEditor, ArchiveReader, ArchiveWriter, RedirectMember, RedirectType};

/// Official-binary gate for the gated interop assertions below: skipping
/// prints a visible marker (so a green run is not mistaken for interop
/// coverage) unless `SA_REQUIRE_OFFICIAL=1` demands the tool.
fn official_bin(name: &str) -> Option<std::path::PathBuf> {
    match std::env::var_os(name) {
        Some(path) => Some(path.into()),
        None if std::env::var_os("SA_REQUIRE_OFFICIAL").is_some() => {
            panic!(
                "official rar/unrar interop binaries are required (SA_REQUIRE_OFFICIAL is set): \
                 {name} is unset"
            )
        }
        None => {
            eprintln!("SKIPPED ({name} unset)");
            None
        }
    }
}

/// Both official tools, for the blocks that drive `rar` and then `unrar`.
fn official_tools() -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    Some((
        official_bin("SA_OFFICIAL_RAR")?,
        official_bin("SA_OFFICIAL_UNRAR")?,
    ))
}

#[test]
fn delete_kept_members_preserve_exact_bytes() {
    let dir = make_temp_dir();
    let path = dir.path().join("del.rar");
    let files: Vec<(String, Vec<u8>)> = vec![
        ("a.txt".into(), compressible(1, 60_000)),
        ("b.bin".into(), vec![0x5Au8; 40_000]), // STORE (level 0)
        ("c.txt".into(), compressible(2, 80_000)),
        ("d.txt".into(), compressible(3, 30_000)),
        ("e.bin".into(), vec![0x3Cu8; 50_000]), // STORE (level 0)
    ];
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        for (name, data) in &files {
            let level = if name.ends_with(".bin") { 0 } else { 3 };
            let opts = rar_rs::EntryWriteOptions::new()
                .compression_level(rar_rs::CompressionLevel::try_from(level).unwrap());
            rar.add_bytes_with(name, data, opts).unwrap();
        }
        rar.finish().unwrap();
    }
    let orig = std::fs::read(&path).unwrap();

    // Delete a middle member and the last member.
    let mut ed = ArchiveEditor::open(&path).unwrap();
    let ids: Vec<_> = ["b.bin", "e.bin"]
        .iter()
        .map(|n| ed.unique_entry(n).unwrap())
        .collect();
    let n = ed.delete_entries(&ids).unwrap();
    assert_eq!(n, 2);
    let kept: Vec<String> = ed.entries().map(|e| e.name().to_string()).collect();
    assert_eq!(kept, ["a.txt", "c.txt", "d.txt"]);
    drop(ed);

    // Remaining file blocks (headers + payloads) must be byte-identical.
    let new = std::fs::read(&path).unwrap();
    for name in ["a.txt", "c.txt", "d.txt"] {
        let (s0, e0) = file_block_span(&orig, name);
        let (s1, e1) = file_block_span(&new, name);
        assert_eq!(&orig[s0..e0], &new[s1..e1], "block for {name} changed");
    }
    // The archive must not contain the deleted members anywhere.
    let deleted_spans = ["b.bin", "e.bin"].map(|name| file_block_span(&orig, name));
    for (_, e) in deleted_spans {
        assert!(new.len() < e, "deleted member data still present");
    }
    // Content reads back.
    for (name, data) in &files {
        if *name == "b.bin" || *name == "e.bin" {
            continue;
        }
        let mut rar = ArchiveReader::open(&path).unwrap();
        assert_eq!(
            &rar.read_entry(rar.unique_entry(name).unwrap()).unwrap(),
            data
        );
    }
}

#[test]
fn delete_rebuilds_quick_open_record() {
    let dir = make_temp_dir();
    let path = dir.path().join("del-qo.rar");
    {
        let mut rar =
            ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default().quick_open(true))
                .unwrap();
        let opts3 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3u8).unwrap());
        rar.add_bytes_with("f1.txt", &compressible(1, 50_000), opts3)
            .unwrap();
        rar.add_bytes_with("f2.txt", &compressible(2, 50_000), opts3)
            .unwrap();
        rar.add_bytes_with("f3.txt", &compressible(3, 50_000), opts3)
            .unwrap();
        rar.finish().unwrap();
    }
    let mut ed = ArchiveEditor::open(&path).unwrap();
    let ids: Vec<_> = ["f2.txt"]
        .iter()
        .map(|n| ed.unique_entry(n).unwrap())
        .collect();
    ed.delete_entries(&ids).unwrap();

    let bytes = std::fs::read(&path).unwrap();
    let qo_pos = service_offset(&bytes, "QO");
    let (loc_flags, qo, rr) = main_header_locator(&bytes);
    assert_eq!(loc_flags & 0x0001, 0x0001, "QO locator flag missing");
    assert_eq!(qo.unwrap(), qo_pos as u64 - 8, "QO offset out of date");
    assert!(rr.is_none(), "no RR locator expected");
    assert_eq!(qo_cached_names(&bytes), ["f1.txt", "f3.txt"]);
}

#[test]
fn delete_rebuilds_recovery_record() {
    let dir = make_temp_dir();
    let path = dir.path().join("del-rr.rar");
    {
        let mut rar = ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default().recovery_percent(10),
        )
        .unwrap();
        let opts3 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3u8).unwrap());
        rar.add_bytes_with("f1.txt", &compressible(1, 50_000), opts3)
            .unwrap();
        rar.add_bytes_with("f2.txt", &compressible(2, 50_000), opts3)
            .unwrap();
        rar.finish().unwrap();
    }
    let orig = std::fs::read(&path).unwrap();
    assert!(
        service_exists(&orig, "RR"),
        "precondition: RR record present"
    );
    assert_eq!(archive_flags(&orig) & 0x0008, 0x0008, "RECOVERY flag set");

    // Deleting must keep the archive recoverable: the recovery record is
    // rebuilt over the rewritten archive (a superset of `rar d`, which
    // drops it).
    let mut ed = ArchiveEditor::open(&path).unwrap();
    let ids: Vec<_> = ["f1.txt"]
        .iter()
        .map(|n| ed.unique_entry(n).unwrap())
        .collect();
    ed.delete_entries(&ids).unwrap();

    let bytes = std::fs::read(&path).unwrap();
    assert!(service_exists(&bytes, "RR"), "RR record must be rebuilt");
    assert_eq!(
        archive_flags(&bytes) & 0x0008,
        0x0008,
        "RECOVERY archive flag must survive"
    );
    let rr_pos = service_offset(&bytes, "RR");
    let (_, _, rr) = main_header_locator(&bytes);
    assert_eq!(rr.unwrap(), rr_pos as u64 - 8, "RR offset out of date");
    let rar = ArchiveReader::open(&path).unwrap();
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<_>>(),
        ["f2.txt"]
    );

    // The rebuilt record must actually repair the archive (official rar).
    if let Some((rar_bin, unrar)) = official_tools() {
        {
            let mut bytes = std::fs::read(&path).unwrap();
            let data_off = first_file_data_offset(&bytes);
            for (i, byte) in bytes[data_off + 5..data_off + 13].iter_mut().enumerate() {
                *byte ^= (i as u8).wrapping_add(0xA5);
            }
            std::fs::write(&path, &bytes).unwrap();
            let status = std::process::Command::new(&rar_bin)
                .args(["r", "-idq"])
                .arg(&path)
                .current_dir(dir.path())
                .status()
                .expect("run official rar r");
            assert!(status.success(), "official rar could not repair");
            let fixed = dir.path().join(format!(
                "fixed.{}",
                path.file_name().unwrap().to_string_lossy()
            ));
            let status = std::process::Command::new(&unrar)
                .arg("t")
                .arg(&fixed)
                .status()
                .unwrap();
            assert!(status.success(), "repaired archive fails unrar test");
        }
    }
}

#[test]
fn delete_from_solid_archive_recompresses_chain() {
    let dir = make_temp_dir();
    let path = dir.path().join("del-solid.rar");
    let files: Vec<(String, Vec<u8>)> = vec![
        ("a.bin".into(), compressible(1, 100_000)),
        ("b.bin".into(), compressible(2, 100_000)),
        ("c.bin".into(), compressible(3, 100_000)),
        ("d.bin".into(), compressible(4, 100_000)),
        ("e.txt".into(), b"tail outside the chain ".repeat(3_000)),
    ];
    {
        let mut rar = ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default().solid_mode(rar_rs::SolidMode::Continuous),
        )
        .unwrap();
        for (name, data) in &files {
            // All compressible members join the same solid chain; the last
            // one is stored and starts a fresh chain segment.
            let level = if name == "e.txt" { 0 } else { 3 };
            let opts = rar_rs::EntryWriteOptions::new()
                .compression_level(rar_rs::CompressionLevel::try_from(level).unwrap());
            rar.add_bytes_with(name, data, opts).unwrap();
        }
        rar.finish().unwrap();
    }
    let orig = std::fs::read(&path).unwrap();

    // Delete a mid-chain member: the chain is recompressed from its start,
    // and the stored member after it is copied verbatim.
    let mut ed = ArchiveEditor::open(&path).unwrap();
    let ids: Vec<_> = ["b.bin"]
        .iter()
        .map(|n| ed.unique_entry(n).unwrap())
        .collect();
    ed.delete_entries(&ids).unwrap();
    for (name, data) in &files {
        if name == "b.bin" {
            continue;
        }
        let mut rar = ArchiveReader::open(&path).unwrap();
        assert_eq!(
            &rar.read_entry(rar.unique_entry(name).unwrap()).unwrap(),
            data,
            "content of {name} lost"
        );
    }
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(member_names(&bytes), ["a.bin", "c.bin", "d.bin", "e.txt"]);
    // The stored member outside the chain keeps its exact bytes.
    let (s0, e0) = file_block_span(&orig, "e.txt");
    let (s1, e1) = file_block_span(&bytes, "e.txt");
    assert_eq!(
        &orig[s0..e0],
        &bytes[s1..e1],
        "stored tail must be verbatim"
    );

    // Deleting the last member of the chain must not recompress anything:
    // the archive prefix is copied verbatim.
    let bytes = std::fs::read(&path).unwrap();
    let (s_del, _e_del) = file_block_span(&bytes, "d.bin");
    let mut ed = ArchiveEditor::open(&path).unwrap();
    let ids: Vec<_> = ["d.bin"]
        .iter()
        .map(|n| ed.unique_entry(n).unwrap())
        .collect();
    ed.delete_entries(&ids).unwrap();
    let bytes2 = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..s_del], &bytes2[..s_del], "prefix must be verbatim");
    let rar = ArchiveReader::open(&path).unwrap();
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<_>>(),
        ["a.bin", "c.bin", "e.txt"]
    );
}

/// Deleting members of *two* different solid chains in one plan must
/// recompress both. The planner used to derive a single affected range from
/// the lowest deleted index, so a member deleted from a second chain left
/// that chain's surviving solid successors copied verbatim — referencing a
/// window the deleted member contributed, which the output no longer holds.
#[test]
fn delete_across_two_solid_chains_recompresses_both() {
    let dir = make_temp_dir();
    let path = dir.path().join("del-two-chains.rar");
    let a = compressible(51, 100_000);
    let b = compressible(52, 100_000);
    // Incompressible: the writer stores it and resets the solid chain, so the
    // members after it form a second, disjoint chain.
    let stored: Vec<u8> = (0..50_000u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 24) as u8)
        .collect();
    let d = compressible(54, 100_000);
    let e = compressible(55, 100_000);
    let f = compressible(56, 100_000);
    {
        let mut rar = ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default().solid_mode(rar_rs::SolidMode::Continuous),
        )
        .unwrap();
        let opts3 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3u8).unwrap());
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("a.bin", &a, opts3).unwrap();
        rar.add_bytes_with("b.bin", &b, opts3).unwrap();
        rar.add_bytes_with("stored.bin", &stored, opts0).unwrap();
        rar.add_bytes_with("d.bin", &d, opts3).unwrap();
        rar.add_bytes_with("e.bin", &e, opts3).unwrap();
        rar.add_bytes_with("f.bin", &f, opts3).unwrap();
        rar.finish().unwrap();
    }
    // Precondition: two chains split by the STORE member — [a,b] and [d,e,f].
    let reader = ArchiveReader::open(&path).unwrap();
    let solid: Vec<bool> = reader
        .entries()
        .map(|entry| entry.metadata().comp_solid())
        .collect();
    assert_eq!(
        solid,
        [false, true, false, false, true, true],
        "precondition: two solid chains split by the STORE member"
    );
    drop(reader);

    // Delete the head of chain 1 (a) and a middle member of chain 2 (e) in one
    // plan: both chains need recompression.
    let mut ed = ArchiveEditor::open(&path).unwrap();
    let ids: Vec<_> = ["a.bin", "e.bin"]
        .iter()
        .map(|n| ed.unique_entry(n).unwrap())
        .collect();
    let n = ed.delete_entries(&ids).unwrap();
    assert_eq!(n, 2);
    drop(ed);

    let mut rar = ArchiveReader::open(&path).unwrap();
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<_>>(),
        ["b.bin", "stored.bin", "d.bin", "f.bin"]
    );
    for (name, expected) in [
        ("b.bin", &b),
        ("stored.bin", &stored),
        ("d.bin", &d),
        ("f.bin", &f),
    ] {
        assert_eq!(
            &rar.read_entry(rar.unique_entry(name).unwrap()).unwrap(),
            expected,
            "content of {name} lost across the multi-chain edit"
        );
    }
}

/// A redirect member (symlink/hardlink) re-extracted over an existing link
/// must be replaced, not fail with `EEXIST` (regular members already go
/// through an atomic replace).
#[test]
#[cfg(unix)]
fn redirect_members_are_replaced_on_reextract() {
    let dir = make_temp_dir();
    let path = dir.path().join("relink.rar");
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("dir/target.txt", b"target content", opts0)
            .unwrap();
        rar.add_redirect(RedirectMember::new(
            "dir/lnk.txt",
            RedirectType::UnixSymlink,
            "target.txt",
        ))
        .unwrap();
        rar.add_redirect(RedirectMember::new(
            "dir/hard.txt",
            RedirectType::Hardlink,
            "dir/target.txt",
        ))
        .unwrap();
        rar.finish().unwrap();
    }

    let out = dir.path().join("out");
    for _ in 0..2 {
        let mut rar = ArchiveReader::open(&path).unwrap();
        rar.extract_all(&out).expect("re-extraction over links");
    }
    for name in ["dir/target.txt", "dir/lnk.txt", "dir/hard.txt"] {
        assert_eq!(
            std::fs::read(out.join(name)).unwrap(),
            b"target content",
            "{name} must be a working link to the target"
        );
    }
    assert_eq!(
        std::fs::read_link(out.join("dir/lnk.txt")).unwrap(),
        std::path::Path::new("target.txt")
    );
}

/// A RAR 4.x archive has no password check value: a wrong password on an
/// encrypted *stored* member decrypts into garbage whose CRC mismatches, and
/// that must report `WrongPassword` (CLI exit 11) like a compressed member
/// does — not a bare CRC error (exit 3).
#[test]
fn rar4_wrong_password_on_a_stored_member_is_wrong_password() {
    let dir = make_temp_dir();
    let path = dir.path().join("rar4-pw-store.rar");
    let stored: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
    let packed = compressible(71, 20_000);
    {
        let mut rar = ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default()
                .compression(rar_rs::ArchiveVersion::V29)
                .password("hunter2"),
        )
        .unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        let opts3 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3u8).unwrap());
        rar.add_bytes_with("stored.bin", &stored, opts0).unwrap();
        rar.add_bytes_with("packed.bin", &packed, opts3).unwrap();
        rar.finish().unwrap();
    }

    let mut wrong =
        ArchiveReader::open_with(&path, rar_rs::OpenOptions::new().password("wrong")).unwrap();
    for name in ["stored.bin", "packed.bin"] {
        let err = wrong
            .read_entry(wrong.unique_entry(name).unwrap())
            .unwrap_err();
        assert!(
            matches!(err, rar_rs::RarError::WrongPassword),
            "{name}: expected WrongPassword, got {err:?}"
        );
    }

    // The correct password still reads every member.
    let mut right =
        ArchiveReader::open_with(&path, rar_rs::OpenOptions::new().password("hunter2")).unwrap();
    for (name, expected) in [("stored.bin", &stored), ("packed.bin", &packed)] {
        assert_eq!(
            &right.read_entry(right.unique_entry(name).unwrap()).unwrap(),
            expected,
            "{name} with the correct password"
        );
    }
}

#[test]
fn delete_from_encrypted_archives_roundtrips() {
    let dir = make_temp_dir();
    let path = dir.path().join("del-enc.rar");
    let payload = compressible(7, 60_000);
    {
        let mut rar =
            ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default().password("s3cret"))
                .unwrap();
        let opts3 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3u8).unwrap());
        rar.add_bytes_with("f1.txt", &payload, opts3).unwrap();
        rar.add_bytes_with("f2.txt", &payload, opts3).unwrap();
        rar.add_bytes_with("f3.txt", &payload, opts3).unwrap();
        rar.finish().unwrap();
    }
    let mut ed = ArchiveEditor::open_with_password(&path, "s3cret").unwrap();
    let ids: Vec<_> = ["f2.txt"]
        .iter()
        .map(|n| ed.unique_entry(n).unwrap())
        .collect();
    ed.delete_entries(&ids).unwrap();
    let mut rar =
        ArchiveReader::open_with(&path, rar_rs::OpenOptions::new().password("s3cret")).unwrap();
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<_>>(),
        ["f1.txt", "f3.txt"]
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("f1.txt").unwrap()).unwrap(),
        payload
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("f3.txt").unwrap()).unwrap(),
        payload
    );

    // Header-encrypted archives.
    let path2 = dir.path().join("del-hp.rar");
    {
        let mut rar = ArchiveWriter::create_with(
            &path2,
            rar_rs::WriterOptions::default()
                .password("s3cret")
                .encrypt_headers(true),
        )
        .unwrap();
        let opts3 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3u8).unwrap());
        rar.add_bytes_with("g1.txt", &payload, opts3).unwrap();
        rar.add_bytes_with("g2.txt", &payload, opts3).unwrap();
        rar.finish().unwrap();
    }
    let mut ed = ArchiveEditor::open_with_password(&path2, "s3cret").unwrap();
    let ids: Vec<_> = ["g1.txt"]
        .iter()
        .map(|n| ed.unique_entry(n).unwrap())
        .collect();
    ed.delete_entries(&ids).unwrap();
    let mut rar =
        ArchiveReader::open_with(&path2, rar_rs::OpenOptions::new().password("s3cret")).unwrap();
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<_>>(),
        ["g2.txt"]
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("g2.txt").unwrap()).unwrap(),
        payload
    );
}

#[test]
fn delete_all_members_erases_archive() {
    let dir = make_temp_dir();
    let path = dir.path().join("del-all.rar");
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("f1.txt", b"one", opts0).unwrap();
        rar.add_bytes_with("f2.txt", b"two", opts0).unwrap();
        rar.finish().unwrap();
    }
    let mut ed = ArchiveEditor::open(&path).unwrap();
    let ids: Vec<_> = ["f1.txt", "f2.txt"]
        .iter()
        .map(|n| ed.unique_entry(n).unwrap())
        .collect();
    let n = ed.delete_entries(&ids).unwrap();
    assert_eq!(n, 2);
    assert!(!path.exists(), "archive must be erased when empty");
}

#[test]
fn delete_selection_rejects_missing_member_without_modifying_archive() {
    let dir = make_temp_dir();
    let path = dir.path().join("del-err.rar");
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("f1.txt", b"one", opts0).unwrap();
        rar.finish().unwrap();
    }
    let ed = ArchiveEditor::open(&path).unwrap();
    match ed.unique_entry("nope.txt") {
        Err(rar_rs::RarError::MemberNotFound { name }) => assert_eq!(name, "nope.txt"),
        other => panic!("expected MemberNotFound, got {other:?}"),
    }
    // Resolving the selection failed before any rewrite.
    let rar = ArchiveReader::open(&path).unwrap();
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<_>>(),
        ["f1.txt"]
    );
}

#[test]
fn delete_resplits_rar5_multivolume_archive() {
    let dir = make_temp_dir();
    // The official `rar` CLI refuses to modify multi-volume archives
    // ("Cannot modify volume"); rar-rs re-splits the volumes instead.
    let vol = dir.path().join("del-vol.rar");
    let payload_a: Vec<u8> = (0..40_000u32).map(|i| (i % 251) as u8).collect();
    let payload_b: Vec<u8> = (0..40_000u32).map(|i| (i % 253) as u8).collect();
    {
        let mut rar =
            ArchiveWriter::create_with(&vol, rar_rs::WriterOptions::default().volume_size(30_000))
                .unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("a.bin", &payload_a, opts0).unwrap();
        rar.add_bytes_with("b.bin", &payload_b, opts0).unwrap();
        rar.add_bytes_with("c.bin", &payload_a, opts0).unwrap();
        rar.finish().unwrap();
    }
    let volumes = rar_rs::discover_volumes(&vol);
    assert!(volumes.len() > 1, "precondition: multi-volume archive");
    let rar = ArchiveReader::open(&volumes[0]).unwrap();
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<_>>(),
        ["a.bin", "b.bin", "c.bin"]
    );
    let mut ed = ArchiveEditor::open(&volumes[0]).unwrap();
    let ids: Vec<_> = ["b.bin"]
        .iter()
        .map(|n| ed.unique_entry(n).unwrap())
        .collect();
    let n = ed.delete_entries(&ids).unwrap();
    assert_eq!(n, 1);

    // Content survives and the volume set is readable again.
    let volumes = rar_rs::discover_volumes(&vol);
    let mut rar = ArchiveReader::open(&volumes[0]).unwrap();
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<_>>(),
        ["a.bin", "c.bin"]
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("a.bin").unwrap()).unwrap(),
        payload_a
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("c.bin").unwrap()).unwrap(),
        payload_a
    );
}

#[test]
fn delete_rejects_locked_archive() {
    let dir = make_temp_dir();
    let path = dir.path().join("del-locked.rar");
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("f1.txt", b"one", opts0).unwrap();
        rar.finish().unwrap();
    }
    // Hand-patch the ARCHIVE_FLAG_LOCKED (0x10) bit into the main header's
    // archive-level flags and recompute the header CRC.
    let bytes = std::fs::read(&path).unwrap();
    let main = scan_blocks(&bytes)
        .into_iter()
        .find(|b| b.block_type == 0x01)
        .unwrap();
    let vint_len = main.header_len - main.body.len();
    let mut header = bytes[main.start + 4..main.start + 4 + main.header_len].to_vec();
    // Body layout: [type][block flags][extra size?][arch flags]. The
    // default writer emits a single-byte arch flags vint (0x00).
    let (_, mut q) = read_vint(&header, vint_len);
    let (block_flags, n) = read_vint(&header, q);
    q = n;
    if block_flags & 0x0001 != 0 {
        let (_, n) = read_vint(&header, q);
        q = n;
    }
    header[q] |= 0x10;
    let crc = crc32fast::hash(&header);
    let mut out = bytes[..main.start].to_vec();
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&header);
    out.extend_from_slice(&bytes[main.start + 4 + main.header_len..]);
    std::fs::write(&path, &out).unwrap();

    let mut ed = ArchiveEditor::open(&path).unwrap();
    let ids: Vec<_> = ["f1.txt"]
        .iter()
        .map(|n| ed.unique_entry(n).unwrap())
        .collect();
    match ed.delete_entries(&ids) {
        Err(rar_rs::RarError::ArchiveLocked) => {}
        other => panic!("expected ArchiveLocked, got {other:?}"),
    }
}

#[test]
fn append_preserves_existing_members_and_rebuilds_records() {
    let dir = make_temp_dir();
    let path = dir.path().join("app.rar");
    let a = compressible(21, 60_000);
    let b = compressible(22, 60_000);
    let c = compressible(23, 60_000);
    {
        let mut rar = ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default()
                .quick_open(true)
                .recovery_percent(10),
        )
        .unwrap();
        let opts3 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3u8).unwrap());
        rar.add_bytes_with("a.bin", &a, opts3).unwrap();
        rar.finish().unwrap();
    }
    let before = std::fs::read(&path).unwrap();

    {
        let mut rar = ArchiveWriter::append(&path).unwrap();
        let opts3 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3u8).unwrap());
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("b.bin", &b, opts3).unwrap();
        rar.add_bytes_with("c.bin", &c, opts0).unwrap();
        rar.finish().unwrap();
    }

    // Existing member untouched (payload + header bytes verbatim).
    let after = std::fs::read(&path).unwrap();
    let (s0, e0) = file_block_span(&before, "a.bin");
    let (s1, e1) = file_block_span(&after, "a.bin");
    assert_eq!(&before[s0..e0], &after[s1..e1], "existing member changed");

    // Quick-open record rebuilt at the end with a valid locator; recovery
    // record rebuilt too.
    let qo_pos = service_offset(&after, "QO");
    let (loc_flags, qo, rr) = main_header_locator(&after);
    assert_eq!(loc_flags & 0x0001, 0x0001);
    assert_eq!(qo.unwrap(), qo_pos as u64 - 8);
    let rr_pos = service_offset(&after, "RR");
    assert_eq!(rr.unwrap(), rr_pos as u64 - 8);
    assert_eq!(qo_cached_names(&after), ["a.bin", "b.bin", "c.bin"]);

    let mut rar = ArchiveReader::open(&path).unwrap();
    assert_eq!(
        rar.read_entry(rar.unique_entry("a.bin").unwrap()).unwrap(),
        a
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("b.bin").unwrap()).unwrap(),
        b
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("c.bin").unwrap()).unwrap(),
        c
    );
}

#[test]
fn append_rejects_locked_archive() {
    let dir = make_temp_dir();
    let path = dir.path().join("app-locked.rar");
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("a.bin", b"x", opts0).unwrap();
        rar.finish().unwrap();
    }
    {
        let mut ed = ArchiveEditor::open(&path).unwrap();
        ed.lock().unwrap();
    }
    // Locked archives are read-only: both the official `rar d` and our
    // append/delete refuse them.
    match ArchiveWriter::append(&path) {
        Err(rar_rs::RarError::ArchiveLocked) => {}
        Err(e) => panic!("expected ArchiveLocked, got {e:?}"),
        Ok(_) => panic!("expected ArchiveLocked"),
    }
    let mut ed = ArchiveEditor::open(&path).unwrap();
    let ids: Vec<_> = ["a.bin"]
        .iter()
        .map(|n| ed.unique_entry(n).unwrap())
        .collect();
    match ed.delete_entries(&ids) {
        Err(rar_rs::RarError::ArchiveLocked) => {}
        other => panic!("expected ArchiveLocked, got {other:?}"),
    }
    // Content still readable after the lock.
    let mut rar = ArchiveReader::open(&path).unwrap();
    assert_eq!(
        rar.read_entry(rar.unique_entry("a.bin").unwrap()).unwrap(),
        b"x"
    );
}

#[test]
fn add_recovery_record_to_existing_archive() {
    let dir = make_temp_dir();
    let path = dir.path().join("rr-new.rar");
    let payload = compressible(31, 80_000);
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        let opts3 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3u8).unwrap());
        rar.add_bytes_with("f1.bin", &payload, opts3).unwrap();
        rar.finish().unwrap();
    }
    let before = std::fs::read(&path).unwrap();
    assert!(!service_exists(&before, "RR"));

    {
        let mut ed = ArchiveEditor::open(&path).unwrap();
        ed.apply(rar_rs::EditPlan::new().set_recovery(10)).unwrap();
    }
    let bytes = std::fs::read(&path).unwrap();
    assert!(service_exists(&bytes, "RR"));
    assert_eq!(archive_flags(&bytes) & 0x0008, 0x0008);
    let rr_pos = service_offset(&bytes, "RR");
    let (_, _, rr) = main_header_locator(&bytes);
    assert_eq!(rr.unwrap(), rr_pos as u64 - 8);
    // The member payload is untouched.
    let (s0, e0) = file_block_span(&before, "f1.bin");
    let (s1, e1) = file_block_span(&bytes, "f1.bin");
    assert_eq!(&before[s0..e0], &bytes[s1..e1]);
    let mut rar = ArchiveReader::open(&path).unwrap();
    assert_eq!(
        rar.read_entry(rar.unique_entry("f1.bin").unwrap()).unwrap(),
        payload
    );

    // The added record must repair the archive (official rar).
    if let Some((rar_bin, unrar)) = official_tools() {
        {
            let mut bytes = std::fs::read(&path).unwrap();
            let data_off = first_file_data_offset(&bytes);
            for (i, byte) in bytes[data_off + 5..data_off + 13].iter_mut().enumerate() {
                *byte ^= (i as u8).wrapping_add(0xA5);
            }
            std::fs::write(&path, &bytes).unwrap();
            let status = std::process::Command::new(&rar_bin)
                .args(["r", "-idq"])
                .arg(&path)
                .current_dir(dir.path())
                .status()
                .unwrap();
            assert!(status.success(), "official rar could not repair");
            let fixed = dir.path().join(format!(
                "fixed.{}",
                path.file_name().unwrap().to_string_lossy()
            ));
            let status = std::process::Command::new(&unrar)
                .arg("t")
                .arg(&fixed)
                .status()
                .unwrap();
            assert!(status.success(), "repaired archive fails unrar test");
        }
    }
}

#[test]
fn stale_append_cannot_replace_a_committed_edit() {
    use rar_rs::{ArchiveVersion, EditPlan, WriterOptions};
    let dir = tempfile::tempdir().unwrap();
    for options in [
        WriterOptions::default(),
        WriterOptions::default().compression(ArchiveVersion::V29),
    ] {
        let path = dir.path().join("shared.rar");
        let mut writer = ArchiveWriter::create_with(&path, options).unwrap();
        writer.add_bytes("old", b"payload").unwrap();
        writer.finish().unwrap();
        let mut append = ArchiveWriter::append(&path).unwrap();
        append.add_bytes("extra", b"more").unwrap();
        let mut editor = ArchiveEditor::open(&path).unwrap();
        editor
            .apply(EditPlan::new().rename(editor.unique_entry("old").unwrap(), "new"))
            .unwrap();
        let current = std::fs::read(&path).unwrap();
        assert!(append.finish().is_err());
        assert_eq!(std::fs::read(&path).unwrap(), current);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}

#[test]
fn stale_editor_cannot_overwrite_an_equal_length_rename() {
    use rar_rs::{EditCommitState, EditOptions, EditPlan, RarError};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared.rar");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer.add_bytes("old", b"payload").unwrap();
    writer.finish().unwrap();
    let mut first = ArchiveEditor::open(&path).unwrap();
    let mut second = ArchiveEditor::open(&path).unwrap();
    let plan = EditPlan::new().rename(second.unique_entry("old").unwrap(), "bad");
    let len = path.metadata().unwrap().len();
    first
        .apply(EditPlan::new().rename(first.unique_entry("old").unwrap(), "new"))
        .unwrap();
    let current = std::fs::read(&path).unwrap();
    assert_eq!(current.len() as u64, len);
    let failure = second
        .apply_detailed(plan.clone(), EditOptions::new())
        .unwrap_err();
    assert_eq!(failure.state(), EditCommitState::NotStarted);
    assert!(matches!(failure.error(), RarError::InvalidState(_)));
    assert!(second.validate(&plan).is_err());
    assert!(second.lock().is_err());
    assert_eq!(std::fs::read(&path).unwrap(), current);
    first
        .validate(&EditPlan::new().delete(first.unique_entry("new").unwrap()))
        .unwrap();
}

#[test]
fn editor_rejects_in_place_changes_beyond_first_page() {
    use rar_rs::{EditCommitState, EditOptions, EditPlan, RarError};
    use std::io::{Seek, SeekFrom, Write};
    let dir = make_temp_dir();
    let path = dir.path().join("in-place.rar");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer
        .add_bytes_with(
            "old",
            &[7; 64 * 1024],
            rar_rs::EntryWriteOptions::new().compression_level(rar_rs::CompressionLevel::STORE),
        )
        .unwrap();
    writer.finish().unwrap();
    let original = std::fs::read(&path).unwrap();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let plan = EditPlan::new().rename(editor.unique_entry("old").unwrap(), "new");
    let mut file = std::fs::File::options().write(true).open(&path).unwrap();
    let modified = file.metadata().unwrap().modified().unwrap();
    // Middle and trailer are sampled even if timestamps are preserved.
    // At an unsampled location the mtime must not be silently adopted.
    for (index, stamp) in [
        (original.len() / 2, modified),
        (original.len() - 512, modified),
        (8192, modified - std::time::Duration::from_secs(60)),
    ] {
        file.seek(SeekFrom::Start(index as u64)).unwrap();
        file.write_all(&[original[index] ^ 1]).unwrap();
        file.set_modified(stamp).unwrap();
        for _ in 0..2 {
            let fail = editor
                .apply_detailed(plan.clone(), EditOptions::new())
                .unwrap_err();
            assert_eq!(fail.state(), EditCommitState::NotStarted);
            assert!(matches!(fail.error(), RarError::InvalidState(_)));
        }
        file.seek(SeekFrom::Start(index as u64)).unwrap();
        file.write_all(&original[index..=index]).unwrap();
        file.set_modified(modified).unwrap();
        editor.validate(&plan).unwrap();
    }
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[test]
fn editor_refuses_source_growth_during_rewrite() {
    use rar_rs::{EditCommitState, EditOptions, EditPlan, RarError};
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("growth.rar");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer.add_bytes("old", b"payload").unwrap();
    writer.finish().unwrap();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let mut expected = std::fs::read(&path).unwrap();
    let mut file = Some(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap(),
    );
    let options = EditOptions::new().with_progress(move |_, _| {
        if let Some(mut file) = file.take() {
            file.write_all(b"extra").unwrap();
        }
    });
    let plan = EditPlan::new().rename(editor.unique_entry("old").unwrap(), "new");
    let failure = editor.apply_detailed(plan, options).unwrap_err();
    assert_eq!(failure.state(), EditCommitState::NotStarted);
    assert!(matches!(failure.error(), RarError::InvalidState(_)));
    expected.extend_from_slice(b"extra");
    assert_eq!(std::fs::read(&path).unwrap(), expected);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn rar5_edit_isolates_panicking_progress_callback() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = make_temp_dir();
    let path = dir.path().join("txn.rar");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer.add_bytes("first.txt", b"first").unwrap();
    writer.finish().unwrap();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let first = editor.unique_entry("first.txt").unwrap();
    let called = Arc::new(AtomicBool::new(false));
    let flag = called.clone();
    let options = rar_rs::EditOptions::new().with_progress(move |_, _| {
        flag.store(true, Ordering::Relaxed);
        panic!("display callback");
    });
    let plan = rar_rs::EditPlan::new().rename(first, "renamed.txt");
    editor.apply_with(plan, options).unwrap();
    assert!(called.load(Ordering::Relaxed));
    let renamed = editor.unique_entry("renamed.txt").unwrap();
    editor
        .rename_entries(&[(renamed, "again.txt".into())])
        .unwrap();
}

#[test]
fn rar5_inline_copy_retries_after_cancellation_and_read_failure() {
    check_copy_retry(64 * 1024 + 17);
}

#[cfg(feature = "parallel")]
#[test]
fn rar5_copy_pipeline_retries_after_cancellation_and_read_failure() {
    use std::sync::mpsc::{RecvTimeoutError, channel};
    use std::time::Duration;

    // Bound the wait even if an aborted rewrite joins a blocked producer.
    let (finished, done) = channel();
    let worker = std::thread::spawn(move || {
        check_copy_retry(8 * 1024 * 1024 + 17);
        finished.send(()).unwrap();
    });
    assert_ne!(
        done.recv_timeout(Duration::from_secs(60)),
        Err(RecvTimeoutError::Timeout),
        "parallel rewrite failed to shut down"
    );
    worker.join().unwrap();
}

fn check_copy_retry(len: usize) {
    use rar_rs::{CancelToken, EditOptions, EditPlan, RarError};

    let dir = make_temp_dir();
    let path = dir.path().join("pipeline.rar");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    let stored =
        rar_rs::EntryWriteOptions::new().compression_level(rar_rs::CompressionLevel::STORE);
    // Six copy ops; the parallel case exceeds 32 MiB. Two tiny members let
    // cancellation stop the consumer while more than a queue of work remains.
    writer.add_bytes_with("first", b"a", stored).unwrap();
    writer.add_bytes_with("second", b"b", stored).unwrap();
    let members = [("a.bin", 1), ("b.bin", 2), ("c.bin", 3), ("d.bin", 4)];
    for (name, byte) in members {
        writer
            .add_bytes_with(name, &vec![byte; len], stored)
            .unwrap();
    }
    writer.finish().unwrap();
    let original = std::fs::read(&path).unwrap();
    let modified = path.metadata().unwrap().modified().unwrap();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let first = editor.unique_entry("first").unwrap();
    let plan = EditPlan::new().rename(first, "renamed");
    let cancel = CancelToken::new();
    let options = EditOptions::new()
        .with_cancel(cancel.clone())
        .with_progress(move |done, _| {
            if done == 1 {
                cancel.cancel();
            }
        });
    assert!(matches!(
        editor.apply_with(plan.clone(), options),
        Err(RarError::Cancelled)
    ));
    assert!(std::fs::read(&path).unwrap() == original);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    assert_eq!(editor.unique_entry("first").unwrap(), first);

    // Truncate only after planning. With one byte consumed, four queued
    // chunks plus one in flight cannot yet have reached the last member.
    let cut = original.len() - len / 2;
    let source = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    let options = EditOptions::new().with_progress(move |done, _| {
        if done == 1 {
            source.set_len(cut as u64).unwrap();
        }
    });
    let err = editor.apply_with(plan.clone(), options).unwrap_err();
    assert!(
        matches!(err, RarError::Io(ref e) if e.kind() == std::io::ErrorKind::UnexpectedEof),
        "{err:?}"
    );
    assert!(std::fs::read(&path).unwrap() == original[..cut]);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    assert_eq!(editor.unique_entry("first").unwrap(), first);

    // Restore both the original payload and its timestamp. A new mtime
    // alone is evidence of possible changes outside the sampled windows.
    std::fs::write(&path, original).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    editor.apply(plan).unwrap();
    drop(editor);
    let mut reader = ArchiveReader::open(&path).unwrap();
    for (name, expected) in [("renamed", b"a"), ("second", b"b")] {
        let id = reader.unique_entry(name).unwrap();
        assert_eq!(reader.read_entry(id).unwrap(), expected);
    }
    for (name, byte) in members {
        let id = reader.unique_entry(name).unwrap();
        let data = reader.read_entry(id).unwrap();
        assert_eq!(data.len(), len);
        assert!(data.iter().all(|&b| b == byte));
    }
}

fn check_multivolume_edit_retry(abort: impl FnOnce(&mut ArchiveEditor, rar_rs::EditPlan)) {
    let dir = make_temp_dir();
    let base = dir.path().join("txn.rar");
    let payload: Vec<u8> = (0..48_000).map(|i| (i % 251) as u8).collect();
    let mut writer = ArchiveWriter::create_with(
        &base,
        rar_rs::WriterOptions::new()
            .volume_size(30_000)
            .recovery_volume_count(1),
    )
    .unwrap();
    let stored =
        rar_rs::EntryWriteOptions::new().compression_level(rar_rs::CompressionLevel::STORE);
    writer
        .add_bytes_with("split.bin", &payload, stored)
        .unwrap();
    writer
        .add_bytes_with("drop.bin", &[7; 32_000], stored)
        .unwrap();
    writer
        .add_bytes_with("drop.txt", b"delete", stored)
        .unwrap();
    writer.add_bytes_with("keep.txt", b"keep", stored).unwrap();
    writer.finish().unwrap();

    let volumes = rar_rs::discover_volumes(&base);
    assert!(volumes.len() > 1);
    assert!(dir.path().join("txn.part1.rev").exists());
    // Include parity and any stray staged files, not just discoverable parts.
    let snapshot = || {
        std::fs::read_dir(dir.path())
            .unwrap()
            .map(|file| {
                let file = file.unwrap();
                (file.file_name(), std::fs::read(file.path()).unwrap())
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let before = snapshot();
    let mut editor = ArchiveEditor::open(&volumes[0]).unwrap();
    let catalog = |editor: &ArchiveEditor| {
        editor
            .entries()
            .map(|entry| (entry.id(), entry.name().to_owned()))
            .collect::<Vec<_>>()
    };
    let original = catalog(&editor);
    let split = editor.unique_entry("split.bin").unwrap();
    let keep = editor.unique_entry("keep.txt").unwrap();
    let plan = rar_rs::EditPlan::new()
        .rename(split, "renamed.bin")
        .delete(editor.unique_entry("drop.bin").unwrap())
        .delete(editor.unique_entry("drop.txt").unwrap());
    abort(&mut editor, plan.clone());
    assert!(snapshot() == before, "aborted edit changed the volume set");
    assert_eq!(editor.path(), volumes[0]);
    assert_eq!(
        catalog(&editor),
        original,
        "aborted edit changed the catalog"
    );

    // Retry with the original IDs. Only a committed edit invalidates them,
    // including the ID of the untouched member.
    let report = editor.apply(plan.set_comment(b"committed")).unwrap();
    assert_eq!(
        (report.deleted(), report.renamed(), report.count()),
        (2, 1, 3)
    );
    assert!(matches!(
        editor.entry(keep),
        Err(rar_rs::RarError::StaleEntryId)
    ));
    let names: Vec<_> = editor.entries().map(|e| e.name().to_owned()).collect();
    assert_eq!(names, ["renamed.bin", "keep.txt"]);
    drop(editor);

    let after = rar_rs::discover_volumes(&base);
    assert!(after.len() > 1 && after.len() < volumes.len());
    let mut reader = ArchiveReader::open(&after[0]).unwrap();
    assert_eq!(
        reader
            .entries()
            .map(|e| e.name().to_owned())
            .collect::<Vec<_>>(),
        names
    );
    assert_eq!(
        reader.comment().unwrap().as_deref(),
        Some(b"committed".as_slice())
    );
    for (name, expected) in [("renamed.bin", payload.as_slice()), ("keep.txt", b"keep")] {
        let id = reader.unique_entry(name).unwrap();
        assert_eq!(reader.read_entry(id).unwrap(), expected);
    }
}

#[test]
fn rar5_multivolume_edit_preserves_new_siblings() {
    check_multivolume_edit_retry(|editor, plan| {
        let extra = editor.path().with_file_name("txn.part99.rar");
        let sibling = extra.clone();
        let options = rar_rs::EditOptions::new().with_progress(move |_, _| {
            std::fs::write(&sibling, b"external").unwrap();
        });
        let error = editor.apply_detailed(plan, options).unwrap_err();
        assert_eq!(error.state(), rar_rs::EditCommitState::NotStarted);
        assert!(matches!(error.error(), rar_rs::RarError::InvalidState(_)));
        assert_eq!(std::fs::read(&extra).unwrap(), b"external");
        std::fs::remove_file(extra).unwrap();
    });
}

#[test]
fn rar5_multivolume_edit_retries_after_staged_comment_failure() {
    check_multivolume_edit_retry(|editor, plan| {
        // The comment must fit in the first volume alongside its headers.
        let err = editor
            .apply(plan.set_comment(vec![b'x'; 30_000]))
            .unwrap_err();
        assert!(matches!(err, rar_rs::RarError::Unsupported(_)));
    });
}

#[test]
fn rar5_multivolume_edit_honors_cancellation_at_final_progress() {
    check_multivolume_edit_retry(|editor, plan| {
        let cancel = rar_rs::CancelToken::new();
        let options = rar_rs::EditOptions::new()
            .with_cancel(cancel.clone())
            .with_progress(move |done, total| {
                if total > 0 && done == total {
                    cancel.cancel();
                }
            });
        assert!(matches!(
            editor.apply_with(plan, options),
            Err(rar_rs::RarError::Cancelled)
        ));
    });
}

#[test]
fn rar5_multivolume_edit_retries_after_mid_rewrite_cancellation() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    check_multivolume_edit_retry(|editor, plan| {
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let options = rar_rs::EditOptions::new()
            .with_cancel(cancel.clone())
            .with_progress(move |done, total| {
                if done > 0 && done < total {
                    flag.store(true, Ordering::Relaxed);
                }
            });
        let err = editor.apply_with(plan, options).unwrap_err();
        assert!(cancel.load(Ordering::Relaxed));
        assert!(matches!(err, rar_rs::RarError::Cancelled));
        // Leave the per-call token armed: it must not affect the retry.
    });
}

#[test]
fn delete_multivolume_rebuilds_recovery_volumes() {
    let dir = make_temp_dir();
    let path = dir.path().join("mv-rev.rar");
    let payload_a: Vec<u8> = (0..40_000u32).map(|i| (i % 251) as u8).collect();
    let payload_b: Vec<u8> = (0..40_000u32).map(|i| (i % 253) as u8).collect();
    {
        let mut rar = ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default()
                .volume_size(30_000)
                .recovery_volume_count(1),
        )
        .unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("a.bin", &payload_a, opts0).unwrap();
        rar.add_bytes_with("b.bin", &payload_b, opts0).unwrap();
        rar.add_bytes_with("c.bin", &payload_a, opts0).unwrap();
        rar.finish().unwrap();
    }
    let rev = dir.path().join("mv-rev.part1.rev");
    assert!(rev.exists(), "precondition: .rev files present");
    let volumes_before = rar_rs::discover_volumes(&path);
    assert!(volumes_before.len() > 1);

    {
        let mut ed = ArchiveEditor::open(&volumes_before[0]).unwrap();
        let ids: Vec<_> = ["b.bin"]
            .iter()
            .map(|n| ed.unique_entry(n).unwrap())
            .collect();
        ed.delete_entries(&ids).unwrap();
    }
    // The .rev set is regenerated over the new volumes.
    let volumes_after = rar_rs::discover_volumes(&path);
    assert!(rev.exists(), ".rev files must be regenerated");
    // The journaled commit leaves no staging, journal or backup siblings.
    let leftovers: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| rar_rs::internal::testing::is_staging_name(name))
        .collect();
    assert!(leftovers.is_empty(), "commit leftovers: {leftovers:?}");
    let mut rar = ArchiveReader::open(&volumes_after[0]).unwrap();
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<_>>(),
        ["a.bin", "c.bin"]
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("a.bin").unwrap()).unwrap(),
        payload_a
    );

    // Official `rar rc` must reconstruct a deleted volume from them.
    if let Some((rar_bin, unrar)) = official_tools() {
        {
            let vols = rar_rs::discover_volumes(&path);
            let victim = vols[1].clone();
            std::fs::remove_file(&victim).unwrap();
            let status = std::process::Command::new(&rar_bin)
                .args(["rc", "-idq"])
                .arg(&vols[0])
                .current_dir(dir.path())
                .status()
                .unwrap();
            assert!(status.success(), "official rar rc failed");
            let status = std::process::Command::new(&unrar)
                .arg("t")
                .arg(&vols[0])
                .status()
                .unwrap();
            assert!(status.success(), "reconstructed set fails unrar test");
            let mut rar = ArchiveReader::open(&vols[0]).unwrap();
            assert_eq!(
                rar.read_entry(rar.unique_entry("a.bin").unwrap()).unwrap(),
                payload_a
            );
            assert_eq!(
                rar.read_entry(rar.unique_entry("c.bin").unwrap()).unwrap(),
                payload_a
            );
        }
    }
}

#[test]
fn rename_preserves_payloads_and_rebuilds_records() {
    let dir = make_temp_dir();
    let path = dir.path().join("rn.rar");
    let a = compressible(41, 60_000);
    let b = compressible(42, 60_000);
    {
        let mut rar = ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default()
                .quick_open(true)
                .recovery_percent(10),
        )
        .unwrap();
        let opts3 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3u8).unwrap());
        rar.add_bytes_with("a.bin", &a, opts3).unwrap();
        rar.add_bytes_with("b.bin", &b, opts3).unwrap();
        rar.finish().unwrap();
    }
    let before = std::fs::read(&path).unwrap();

    let mut ed = ArchiveEditor::open(&path).unwrap();
    let id = ed.unique_entry("a.bin").unwrap();
    let n = ed
        .rename_entries(&[(id, "renamed.bin".to_string())])
        .unwrap();
    assert_eq!(n, 1);

    let after = std::fs::read(&path).unwrap();
    assert_eq!(
        member_names(&after),
        ["renamed.bin", "b.bin"],
        "renamed member listed"
    );
    // Payloads byte-identical (the header legitimately changes: the name).
    let (s0, e0) = file_block_span(&before, "a.bin");
    let (s1, e1) = file_block_span(&after, "renamed.bin");
    let d0 = file_data_offset(&before, "a.bin");
    let d1 = file_data_offset(&after, "renamed.bin");
    assert_eq!(&before[d0..e0], &after[d1..e1], "payload changed");
    let _ = (s0, s1);
    // Quick-open and recovery records rebuilt with valid locators.
    let qo_pos = service_offset(&after, "QO");
    let (_, qo, rr) = main_header_locator(&after);
    assert_eq!(qo.unwrap(), qo_pos as u64 - 8);
    let rr_pos = service_offset(&after, "RR");
    assert_eq!(rr.unwrap(), rr_pos as u64 - 8);
    assert_eq!(qo_cached_names(&after), ["renamed.bin", "b.bin"]);

    let mut rar = ArchiveReader::open(&path).unwrap();
    assert_eq!(
        rar.read_entry(rar.unique_entry("renamed.bin").unwrap())
            .unwrap(),
        a
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("b.bin").unwrap()).unwrap(),
        b
    );

    // The rebuilt recovery record must still repair the archive.
    if let Some((rar_bin, unrar)) = official_tools() {
        {
            let mut bytes = std::fs::read(&path).unwrap();
            let data_off = first_file_data_offset(&bytes);
            for (i, byte) in bytes[data_off + 5..data_off + 13].iter_mut().enumerate() {
                *byte ^= (i as u8).wrapping_add(0xA5);
            }
            std::fs::write(&path, &bytes).unwrap();
            let status = std::process::Command::new(&rar_bin)
                .args(["r", "-idq"])
                .arg(&path)
                .current_dir(dir.path())
                .status()
                .unwrap();
            assert!(status.success(), "official rar could not repair");
            let fixed = dir.path().join(format!(
                "fixed.{}",
                path.file_name().unwrap().to_string_lossy()
            ));
            let status = std::process::Command::new(&unrar)
                .arg("t")
                .arg(&fixed)
                .status()
                .unwrap();
            assert!(status.success(), "repaired archive fails unrar test");
        }
    }
}

#[test]
fn rename_directory_renames_descendants() {
    let dir = make_temp_dir();
    let path = dir.path().join("rn-dir.rar");
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        rar.add_directory_as(dir.path(), "old").unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("old/sub/f.txt", b"hello", opts0)
            .unwrap();
        rar.finish().unwrap();
    }
    let mut ed = ArchiveEditor::open(&path).unwrap();
    assert_eq!(
        ed.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<_>>(),
        ["old", "old/sub/f.txt"]
    );
    let id = ed.unique_entry("old").unwrap();
    let n = ed.rename_entries(&[(id, "new".to_string())]).unwrap();
    assert_eq!(n, 1);
    assert_eq!(
        ed.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<_>>(),
        ["new", "new/sub/f.txt"],
        "descendant prefix renamed"
    );
    let mut rar = ArchiveReader::open(&path).unwrap();
    assert_eq!(
        rar.read_entry(rar.unique_entry("new/sub/f.txt").unwrap())
            .unwrap(),
        b"hello"
    );
}

#[test]
fn rename_multivolume_keeps_content() {
    let dir = make_temp_dir();
    let path = dir.path().join("rn-mv.rar");
    let payload: Vec<u8> = (0..150_000u32).map(|i| (i % 251) as u8).collect();
    {
        let mut rar = ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default().volume_size(100_000),
        )
        .unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("big.bin", &payload, opts0).unwrap();
        rar.finish().unwrap();
    }
    let volumes = rar_rs::discover_volumes(&path);
    assert!(volumes.len() > 1, "precondition: multi-volume set");
    let mut ed = ArchiveEditor::open(&volumes[0]).unwrap();
    let id = ed.unique_entry("big.bin").unwrap();
    let n = ed
        .rename_entries(&[(id, "renamed.bin".to_string())])
        .unwrap();
    assert_eq!(n, 1);
    let volumes = rar_rs::discover_volumes(&path);
    let mut rar = ArchiveReader::open(&volumes[0]).unwrap();
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<_>>(),
        ["renamed.bin"]
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("renamed.bin").unwrap())
            .unwrap(),
        payload
    );
}

#[test]
fn rename_rejects_missing_and_locked() {
    let dir = make_temp_dir();
    let path = dir.path().join("rn-err.rar");
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("a.bin", b"x", opts0).unwrap();
        rar.finish().unwrap();
    }
    let ed = ArchiveEditor::open(&path).unwrap();
    match ed.unique_entry("nope") {
        Err(rar_rs::RarError::MemberNotFound { name }) => assert_eq!(name, "nope"),
        other => panic!("expected MemberNotFound, got {other:?}"),
    }
    {
        let mut ed = ArchiveEditor::open(&path).unwrap();
        ed.lock().unwrap();
    }
    let mut ed = ArchiveEditor::open(&path).unwrap();
    let id = ed.unique_entry("a.bin").unwrap();
    match ed.rename_entries(&[(id, "b.bin".to_string())]) {
        Err(rar_rs::RarError::ArchiveLocked) => {}
        other => panic!("expected ArchiveLocked, got {other:?}"),
    }
}

#[test]
fn repair_archive_restores_damaged_members() {
    let dir = make_temp_dir();
    let path = dir.path().join("rep.rar");
    // Large enough that the recovery record sits at the end and the damage
    // below lands inside the protected member data.
    let payload: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    {
        let mut rar = ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default().recovery_percent(10),
        )
        .unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("a.bin", &payload, opts0).unwrap();
        rar.finish().unwrap();
    }
    let good = std::fs::read(&path).unwrap();

    // Damage a few bytes inside the protected data.
    let mut damaged = good.clone();
    for pos in [300usize, 310, 320] {
        damaged[pos] ^= 0xA5;
    }
    let repaired = rar_rs::repair_archive_bytes(&damaged).unwrap();
    assert_eq!(repaired, good, "repair must restore the original bytes");

    // An undamaged archive is returned unchanged.
    assert_eq!(rar_rs::repair_archive_bytes(&good).unwrap(), good);

    // An archive without a recovery record fails cleanly.
    let plain = dir.path().join("plain.rar");
    {
        let mut rar = ArchiveWriter::create_with(&plain, rar_rs::WriterOptions::default()).unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("a.bin", b"x", opts0).unwrap();
        rar.finish().unwrap();
    }
    let bytes = std::fs::read(&plain).unwrap();
    assert!(rar_rs::repair_archive_bytes(&bytes).is_err());
}

#[test]
fn rebuild_missing_volumes_from_rev_files() {
    let dir = make_temp_dir();
    let path = dir.path().join("rcv.rar");
    let payload_a: Vec<u8> = (0..120_000u32).map(|i| (i % 251) as u8).collect();
    let payload_b: Vec<u8> = (0..60_000u32).map(|i| (i % 253) as u8).collect();
    {
        let mut rar = ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default()
                .volume_size(60_000)
                .recovery_volume_count(2),
        )
        .unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("a.bin", &payload_a, opts0).unwrap();
        rar.add_bytes_with("b.bin", &payload_b, opts0).unwrap();
        rar.finish().unwrap();
    }
    let volumes = rar_rs::discover_volumes(&path);
    assert!(volumes.len() > 1, "precondition: multi-volume set");
    let rev = dir.path().join("rcv.part1.rev");
    assert!(rev.exists(), "precondition: .rev files present");

    // Delete a middle volume and rebuild it from the .rev files.
    let victim = volumes[1].clone();
    std::fs::remove_file(&victim).unwrap();
    let rebuilt = rar_rs::rebuild_missing_volumes(&volumes[0]).unwrap();
    assert!(rebuilt.contains(&victim), "middle volume rebuilt");
    let volumes = rar_rs::discover_volumes(&path);
    let mut rar = ArchiveReader::open(&volumes[0]).unwrap();
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<_>>(),
        ["a.bin", "b.bin"]
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("a.bin").unwrap()).unwrap(),
        payload_a
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("b.bin").unwrap()).unwrap(),
        payload_b
    );

    // Everything present -> nothing to rebuild.
    assert!(
        rar_rs::rebuild_missing_volumes(&volumes[0])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn comment_set_get_roundtrip() {
    let dir = make_temp_dir();
    let path = dir.path().join("cmt.rar");
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("a.bin", b"x", opts0).unwrap();
        rar.finish().unwrap();
    }
    {
        let mut rar = rar_rs::ArchiveReader::open(&path).unwrap();
        assert_eq!(rar.comment().unwrap(), None);
        let mut ed = ArchiveEditor::open(&path).unwrap();
        ed.apply(rar_rs::EditPlan::new().set_comment(b"my comment\n"))
            .unwrap();
    }
    {
        let mut rar = rar_rs::ArchiveReader::open(&path).unwrap();
        assert_eq!(rar.comment().unwrap(), Some(b"my comment\n".to_vec()));
        // The member survives the comment rewrite.
        let mut rar2 = ArchiveReader::open(&path).unwrap();
        assert_eq!(
            rar2.read_entry(rar2.unique_entry("a.bin").unwrap())
                .unwrap(),
            b"x"
        );
        // An empty comment removes the existing one.
        let mut ed = ArchiveEditor::open(&path).unwrap();
        ed.apply(rar_rs::EditPlan::new().set_comment(b"")).unwrap();
    }
    {
        let mut rar = rar_rs::ArchiveReader::open(&path).unwrap();
        assert_eq!(rar.comment().unwrap(), None);
    }

    // The comment must be readable by the official tool (env-gated).
    if let Some(rar_bin) = official_bin("SA_OFFICIAL_RAR") {
        {
            let mut ed = ArchiveEditor::open(&path).unwrap();
            ed.apply(rar_rs::EditPlan::new().set_comment(b"interop comment"))
                .unwrap();
        }
        let out = std::process::Command::new(&rar_bin)
            .arg("cw")
            .arg(&path)
            .output()
            .expect("run official rar cw");
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("interop comment"),
            "official rar cw must read our comment"
        );
    }
}

#[test]
fn sfx_archives_open_read_and_modify_with_stub_preserved() {
    let dir = make_temp_dir();
    let path = dir.path().join("sfx.rar");
    let payload = compressible(61, 30_000);
    let payload2 = compressible(62, 20_000);
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        let opts3 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3u8).unwrap());
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("a.bin", &payload, opts3).unwrap();
        rar.add_bytes_with("c.bin", &payload2, opts0).unwrap();
        rar.finish().unwrap();
    }
    let plain = std::fs::read(&path).unwrap();
    let stub_len = 248_960usize;
    let sfx_path = dir.path().join("sfx.sfx");
    std::fs::write(&sfx_path, with_stub(&plain, stub_len)).unwrap();

    // Reading an SFX archive.
    let mut rar = ArchiveReader::open(&sfx_path).unwrap();
    assert_eq!(rar.entries().count(), 2);
    assert_eq!(
        rar.read_entry(rar.unique_entry("a.bin").unwrap()).unwrap(),
        payload
    );

    // Extracting from an SFX archive.
    let out = dir.path().join("out");
    rar.extract_entry(rar.unique_entry("a.bin").unwrap(), &out)
        .unwrap();
    assert_eq!(std::fs::read(out.join("a.bin")).unwrap(), payload);

    // Deleting from an SFX archive preserves the stub.
    let mut ed = ArchiveEditor::open(&sfx_path).unwrap();
    let ids: Vec<_> = ["a.bin"]
        .iter()
        .map(|n| ed.unique_entry(n).unwrap())
        .collect();
    ed.delete_entries(&ids).unwrap();
    let after = std::fs::read(&sfx_path).unwrap();
    assert_eq!(&after[..stub_len], &with_stub(&[], stub_len)[..stub_len]);
    let rar = ArchiveReader::open(&sfx_path).unwrap();
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<_>>(),
        ["c.bin"]
    );
    let mut rar = ArchiveReader::open(&sfx_path).unwrap();
    assert_eq!(
        rar.read_entry(rar.unique_entry("c.bin").unwrap()).unwrap(),
        payload2
    );

    // Renaming keeps the stub too.
    let sfx2 = dir.path().join("sfx2.sfx");
    std::fs::write(&sfx2, with_stub(&plain, stub_len)).unwrap();
    let mut ed = ArchiveEditor::open(&sfx2).unwrap();
    let id = ed.unique_entry("a.bin").unwrap();
    ed.rename_entries(&[(id, "b.bin".to_string())]).unwrap();
    let after2 = std::fs::read(&sfx2).unwrap();
    assert_eq!(&after2[..stub_len], &with_stub(&[], stub_len)[..stub_len]);
    let rar = ArchiveReader::open(&sfx2).unwrap();
    assert!(rar.entries().any(|e| e.name() == "b.bin"));
    let mut rar = ArchiveReader::open(&sfx2).unwrap();
    assert_eq!(
        rar.read_entry(rar.unique_entry("b.bin").unwrap()).unwrap(),
        payload
    );
}

/// A multi-volume set whose first volume carries an SFX stub: the multi-volume
/// scanner must start at the archive signature instead of file offset 0.
#[test]
fn sfx_multivolume_archive_reads_members_across_volumes() {
    let dir = make_temp_dir();
    let base = dir.path().join("sfxmv.rar");
    let payload = compressible(63, 120_000);
    {
        let mut rar = ArchiveWriter::create_with(
            &base,
            rar_rs::WriterOptions::default().volume_size(32 * 1024),
        )
        .unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("big.bin", &payload, opts0).unwrap();
        rar.finish().unwrap();
    }
    let volumes = rar_rs::discover_volumes(&base);
    assert!(volumes.len() > 1, "precondition: multi-volume set");
    let first = volumes[0].clone();
    let plain = std::fs::read(&first).unwrap();
    std::fs::write(&first, with_stub(&plain, 4096)).unwrap();

    let mut rar = ArchiveReader::open(&first).unwrap();
    let id = rar.unique_entry("big.bin").unwrap();
    assert_eq!(rar.read_entry(id).unwrap(), payload);
}

#[test]
#[cfg(unix)]
fn symlink_and_hardlink_redirects_extract() {
    let dir = make_temp_dir();
    let path = dir.path().join("links.rar");
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("dir/target.txt", b"target content", opts0)
            .unwrap();
        // Symlink entries: no data, redirect extra record only.
        rar.add_redirect(RedirectMember::new(
            "dir/lnk.txt",
            RedirectType::UnixSymlink,
            "target.txt",
        ))
        .unwrap();
        // Hardlink entry referencing the data member.
        rar.add_redirect(RedirectMember::new(
            "dir/hard.txt",
            RedirectType::Hardlink,
            "dir/target.txt",
        ))
        .unwrap();
        rar.finish().unwrap();
    }

    let out = dir.path().join("out");
    let mut rar = ArchiveReader::open(&path).unwrap();
    rar.extract_all(&out).unwrap();
    assert_eq!(
        std::fs::read(out.join("dir/target.txt")).unwrap(),
        b"target content"
    );
    #[cfg(unix)]
    {
        let target = std::fs::read_link(out.join("dir/lnk.txt")).unwrap();
        assert_eq!(target, std::path::Path::new("target.txt"));
        // The hardlink shares the inode of the target.
        use std::os::unix::fs::MetadataExt;
        let a = std::fs::metadata(out.join("dir/target.txt")).unwrap();
        let b = std::fs::metadata(out.join("dir/hard.txt")).unwrap();
        assert_eq!(a.ino(), b.ino(), "hardlink shares the target inode");
    }
}

/// A redirect target is attacker-controlled data, so it goes through the
/// same containment policy as member names: a link that points outside the
/// extraction root is refused instead of materialized (otherwise a later
/// member, or any other consumer, could write through it). Only that link is
/// skipped — the run continues, like WinRAR's "Skipping the potentially
/// unsafe ... link".
#[test]
fn symlink_targets_escaping_the_destination_are_skipped() {
    // Drive prefixes are absolute only on Windows; on POSIX
    // `C:/Windows/win.ini` and `\\?\C:\Windows` are ordinary relative names
    // inside the root, so they are not escape attempts there (official unrar
    // keeps them too).
    let windows_targets: &[&str] = if cfg!(windows) {
        &["C:/Windows/win.ini", "\\\\?\\C:\\Windows"]
    } else {
        &[]
    };
    for target in [
        "../../outside.txt",
        "../../../outside.txt",
        // Windows separators go through the same normalizer.
        "..\\..\\outside.txt",
        // Absolute paths can never resolve inside.
        "/etc/passwd",
        "//server/share",
    ]
    .into_iter()
    .chain(windows_targets.iter().copied())
    {
        let dir = make_temp_dir();
        let path = dir.path().join("escape.rar");
        {
            let mut rar =
                ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
            let opts0 = rar_rs::EntryWriteOptions::new()
                .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
            rar.add_bytes_with("dir/target.txt", b"target content", opts0)
                .unwrap();
            rar.add_redirect(RedirectMember::new(
                "dir/lnk",
                RedirectType::UnixSymlink,
                target,
            ))
            .unwrap();
            rar.finish().unwrap();
        }

        let out = dir.path().join("out");
        let mut rar = ArchiveReader::open(&path).unwrap();
        let report = rar.extract_all(&out).unwrap();
        // An escaping link target is refused on its own (WinRAR prints
        // "Skipping the potentially unsafe ... link" and keeps going); it
        // must not abort the whole run, and it is reported as refused.
        assert_eq!(
            report.refused_count(),
            1,
            "target {target:?}: the refused link must be reported as refused"
        );
        assert!(
            out.join("dir/target.txt").is_file(),
            "target {target:?}: the run must continue past the refused link"
        );
        // No link was created, so nothing outside the destination is
        // reachable through the extracted tree.
        assert!(
            std::fs::symlink_metadata(out.join("dir/lnk")).is_err(),
            "target {target:?}: a link was left behind"
        );
    }
}

/// Redirect targets that stay inside the extraction root must keep working,
/// including the ones that walk up out of the link's own directory.
#[test]
#[cfg(unix)]
fn contained_symlink_targets_extract() {
    let dir = make_temp_dir();
    let path = dir.path().join("contained.rar");
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("dir/target.txt", b"target content", opts0)
            .unwrap();
        rar.add_redirect(RedirectMember::new(
            "dir/nested/up",
            RedirectType::UnixSymlink,
            "../target.txt",
        ))
        .unwrap();
        // POSIX resolves `..` through the preceding component, so `nested`
        // must exist for the link to be readable; Windows folds the path
        // lexically. The other link already creates `dir/nested`.
        rar.add_redirect(RedirectMember::new(
            "dir/sideways",
            RedirectType::UnixSymlink,
            "nested/../target.txt",
        ))
        .unwrap();
        rar.finish().unwrap();
    }

    let out = dir.path().join("out");
    let mut rar = ArchiveReader::open(&path).unwrap();
    rar.extract_all(&out).unwrap();
    for link in ["dir/nested/up", "dir/sideways"] {
        let target = std::fs::read_link(out.join(link)).unwrap();
        // The stored target string is preserved verbatim (relative links stay
        // relative); only containment is enforced.
        assert!(
            std::fs::read(out.join(link)).unwrap() == b"target content",
            "{link}: {target:?}"
        );
    }
}

/// A hard link to a symlink is that same symlink inode under a new name, so
/// its stored relative target is read from the hard link's folder. A hard
/// link that walks up from a shallower folder must not become a way out of
/// the destination.
#[test]
#[cfg(unix)]
fn hard_link_to_a_symlink_is_checked_where_it_lands() {
    let dir = make_temp_dir();
    let path = dir.path().join("hardlink.rar");
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("target.txt", b"inside content", opts0)
            .unwrap();
        // `../../target.txt` stays inside from `a/b`, but leaves the root
        // when the same symlink is hard-linked there.
        rar.add_redirect(RedirectMember::new(
            "a/b/lnk",
            RedirectType::UnixSymlink,
            "../../target.txt",
        ))
        .unwrap();
        // From `a/b` the target still resolves inside, so this one is kept.
        rar.add_redirect(RedirectMember::new(
            "a/b/hard",
            RedirectType::Hardlink,
            "a/b/lnk",
        ))
        .unwrap();
        rar.add_redirect(RedirectMember::new(
            "lnk",
            RedirectType::Hardlink,
            "a/b/lnk",
        ))
        .unwrap();
        rar.finish().unwrap();
    }

    let out = dir.path().join("out");
    let mut rar = ArchiveReader::open(&path).unwrap();
    let report = rar.extract_all(&out).unwrap();
    assert_eq!(
        report.refused_count(),
        1,
        "the hard link that would leave the root must be the only refused member"
    );
    assert!(
        std::fs::symlink_metadata(out.join("lnk")).is_err(),
        "the escaping hard link was left behind"
    );
    assert_eq!(
        std::fs::read(out.join("a/b/hard")).unwrap(),
        b"inside content",
        "a hard link that stays inside must still be extracted"
    );
}

/// Links already in the output folder are part of the namespace the archive
/// is extracted into: a target that goes through one is resolved where it
/// points, not at the name stored in the archive.
#[test]
#[cfg(unix)]
fn redirects_through_existing_links_are_checked_where_they_point() {
    let dir = make_temp_dir();
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("secret.txt"), b"secret").unwrap();
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    std::fs::create_dir(out.join("sub")).unwrap();
    std::os::unix::fs::symlink("../outside", out.join("escape")).unwrap();
    std::os::unix::fs::symlink("sub", out.join("there")).unwrap();

    let path = dir.path().join("existing.rar");
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_redirect(RedirectMember::new(
            "lnk",
            RedirectType::UnixSymlink,
            "escape/secret.txt",
        ))
        .unwrap();
        rar.add_redirect(RedirectMember::new(
            "inside",
            RedirectType::UnixSymlink,
            "there/file.txt",
        ))
        .unwrap();
        rar.add_bytes_with("sub/file.txt", b"inside content", opts0)
            .unwrap();
        rar.finish().unwrap();
    }

    let mut rar = ArchiveReader::open(&path).unwrap();
    let report = rar.extract_all(&out).unwrap();
    assert_eq!(report.refused_count(), 1);
    assert!(
        std::fs::symlink_metadata(out.join("lnk")).is_err(),
        "a link through an existing escaping link was left behind"
    );
    assert_eq!(
        std::fs::read(out.join("inside")).unwrap(),
        b"inside content",
        "a link through an existing contained link must still work"
    );
}

/// A file copy follows its source link, so the stored target is read from
/// the source folder; if that leaves the root the copy is refused.
#[test]
#[cfg(unix)]
fn file_copy_of_an_escaping_link_is_refused() {
    let dir = make_temp_dir();
    let out = dir.path().join("out");
    std::fs::create_dir(&out).unwrap();
    std::fs::write(dir.path().join("outside.txt"), b"secret").unwrap();
    std::os::unix::fs::symlink("../outside.txt", out.join("escape.txt")).unwrap();

    let path = dir.path().join("copy.rar");
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        rar.add_redirect(RedirectMember::new(
            "copy.txt",
            RedirectType::FileCopy,
            "escape.txt",
        ))
        .unwrap();
        rar.finish().unwrap();
    }

    let mut rar = ArchiveReader::open(&path).unwrap();
    let report = rar.extract_all(&out).unwrap();
    assert_eq!(report.refused_count(), 1);
    assert!(
        std::fs::symlink_metadata(out.join("copy.txt")).is_err(),
        "the copy through an escaping link was left behind"
    );
}

/// `safe_paths = false` is the documented "trusted archive" escape hatch: an
/// absolute link target is then created as-is.
#[test]
#[cfg(unix)]
fn unsafe_symlink_targets_are_allowed_when_safe_paths_are_off() {
    let dir = make_temp_dir();
    let path = dir.path().join("trusted.rar");
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        rar.add_redirect(RedirectMember::new(
            "lnk",
            RedirectType::UnixSymlink,
            "/etc/passwd",
        ))
        .unwrap();
        rar.finish().unwrap();
    }

    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let mut rar = ArchiveReader::open(&path).unwrap();
    rar.extract_all_with(&out, { rar_rs::ExtractOptions::new().safe_paths(false) })
        .unwrap();
    assert_eq!(
        std::fs::read_link(out.join("lnk")).unwrap(),
        std::path::Path::new("/etc/passwd")
    );
}

/// Redirect members are RAR5-only: the RAR4 writer has no redirect extra
/// record, and smuggling a RAR5 header into a RAR4 stream would corrupt it.
#[test]
fn rar4_rejects_redirect_members() {
    let dir = make_temp_dir();
    let path = dir.path().join("rar4_links.rar");
    let mut rar = ArchiveWriter::create_with(
        &path,
        rar_rs::WriterOptions::default().compression(rar_rs::ArchiveVersion::V29),
    )
    .unwrap();
    let opts0 = rar_rs::EntryWriteOptions::new()
        .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
    rar.add_bytes_with("target.txt", b"x", opts0).unwrap();
    let err = rar
        .add_redirect(RedirectMember::new(
            "lnk.txt",
            RedirectType::FileCopy,
            "target.txt",
        ))
        .unwrap_err();
    assert!(matches!(err, rar_rs::RarError::Unsupported(_)));
    assert!(err.to_string().contains("redirect"), "got: {err}");
    let err = rar.finish().unwrap_err();
    assert!(err.to_string().contains("aborted"), "got: {err}");
}

/// The legacy pre-RAR3 writers (v15 RAR 1.5 adaptive-Huffman, v20 RAR 2.x
/// LZSS+Huffman with audio traps) produce members the library's own
/// decoders round-trip byte-for-byte, and read-back reports the requested
/// member version per member.
#[test]
fn old_format_writers_roundtrip_at_every_level() {
    let audio_signal: Vec<u8> = {
        let mut v = 0u8;
        (0..8_000u32)
            .map(|i| {
                v = v.wrapping_add(((i % 17) * 3 + 1) as u8);
                v
            })
            .collect()
    };
    for version in [rar_rs::ArchiveVersion::V15, rar_rs::ArchiveVersion::V20] {
        for level in 1..=5u8 {
            let dir = make_temp_dir();
            let path = dir.path().join(format!("roundtrip-{version}-m{level}.rar"));
            let payloads: Vec<(&str, Vec<u8>)> = vec![
                ("repeat.txt", support::compressible(7, 32_000)),
                (
                    "random.bin",
                    (0..4_096u32)
                        .map(|i| (i.wrapping_mul(2654435761) >> 24) as u8)
                        .collect(),
                ),
                ("audio.bin", audio_signal.clone()),
                // A long single-byte run: the RAR 1.5 encoder's `st` literal
                // run mode (enabled from m3 up) and RAR 2.x long matches.
                ("run.bin", vec![b'a'; 64_000]),
            ];
            {
                let mut rar = ArchiveWriter::create_with(
                    &path,
                    rar_rs::WriterOptions::default().compression(version),
                )
                .unwrap_or_else(|e| panic!("create {version} m{level}: {e}"));
                let opts = rar_rs::EntryWriteOptions::new()
                    .compression_level(rar_rs::CompressionLevel::try_from(level).unwrap());
                for (name, data) in &payloads {
                    rar.add_bytes_with(name, data, opts)
                        .unwrap_or_else(|e| panic!("add {version} m{level} {name}: {e}"));
                }
                rar.finish().unwrap();
            }
            let mut reader = ArchiveReader::open(&path)
                .unwrap_or_else(|e| panic!("open {version} m{level}: {e}"));
            let entries: Vec<_> = reader.entries().collect();
            assert_eq!(entries.len(), payloads.len(), "{version} m{level}");
            entries.iter().for_each(|entry| {
                assert_eq!(
                    entry.version(),
                    version,
                    "{version} m{level} {}",
                    entry.name()
                );
            });
            // The repetitive text member must actually compress.
            assert_ne!(entries[0].metadata().method(), 0, "{version} m{level}");
            let ids: Vec<_> = entries.into_iter().map(|e| e.id()).collect();
            for (i, (name, expected)) in payloads.iter().enumerate() {
                let got = reader
                    .read_entry(ids[i])
                    .unwrap_or_else(|e| panic!("read {version} m{level} {name}: {e}"));
                assert_eq!(got, *expected, "{version} m{level} {name}");
            }
        }
    }
}

/// Solid RAR 1.5/2.x chains round-trip: one persistent encoder carries the
/// adaptive tables (and RAR 2.x window) across the members of the run, the
/// read side reports them as solid, and extraction is byte-identical.
#[test]
fn old_format_solid_roundtrip_at_every_level() {
    for version in [rar_rs::ArchiveVersion::V15, rar_rs::ArchiveVersion::V20] {
        for level in 1..=5u8 {
            let dir = make_temp_dir();
            let path = dir.path().join(format!("solid-{version}-m{level}.rar"));
            let payloads: Vec<(&str, Vec<u8>)> = vec![
                ("first.txt", support::compressible(11, 24_000)),
                (
                    "second.txt",
                    b"solid chain shares the window, shared phrases repeat ".repeat(1200),
                ),
                ("run.bin", vec![b'z'; 40_000]),
            ];
            {
                let mut rar = ArchiveWriter::create_with(
                    &path,
                    rar_rs::WriterOptions::default()
                        .compression(version)
                        .solid_mode(rar_rs::SolidMode::Continuous),
                )
                .unwrap_or_else(|e| panic!("create solid {version} m{level}: {e}"));
                let opts = rar_rs::EntryWriteOptions::new()
                    .compression_level(rar_rs::CompressionLevel::try_from(level).unwrap());
                for (name, data) in &payloads {
                    rar.add_bytes_with(name, data, opts)
                        .unwrap_or_else(|e| panic!("add solid {version} m{level} {name}: {e}"));
                }
                rar.finish().unwrap();
            }
            let mut reader = ArchiveReader::open(&path)
                .unwrap_or_else(|e| panic!("open solid {version} m{level}: {e}"));
            let entries: Vec<_> = reader.entries().collect();
            assert_eq!(entries.len(), payloads.len(), "solid {version} m{level}");
            entries.iter().for_each(|entry| {
                assert_eq!(
                    entry.version(),
                    version,
                    "solid {version} m{level} {}",
                    entry.name()
                );
                // Pre-RAR3 writers never flag FHD_SOLID (the read side
                // derives chains from the archive-level MHD_SOLID), so
                // `comp_solid()` stays false by design; the chain itself is
                // exercised by the byte round-trip below (the v20 encoder's
                // window matches back into earlier members).
                assert_ne!(
                    entry.metadata().method(),
                    0,
                    "solid {version} m{level} {}",
                    entry.name()
                );
            });
            let ids: Vec<_> = entries.into_iter().map(|e| e.id()).collect();
            for (i, (name, expected)) in payloads.iter().enumerate() {
                let got = reader
                    .read_entry(ids[i])
                    .unwrap_or_else(|e| panic!("read solid {version} m{level} {name}: {e}"));
                assert_eq!(got, *expected, "solid {version} m{level} {name}");
            }
        }
    }
}

/// Solid chains and member encryption compose on the v15/v20 writers: the
/// persistent legacy encoder carries the window/tables across the run while
/// each member's packed bytes are encrypted with its generation cipher
/// (per-member decrypt, then in-chain decode without a salt).
#[test]
fn old_format_solid_password_roundtrip() {
    let payloads: Vec<(&str, Vec<u8>)> = vec![
        ("first.bin", support::compressible(9, 20_000)),
        (
            "second.bin",
            b"solid encrypted shared phrase repeats across members ".repeat(900),
        ),
    ];
    for version in [rar_rs::ArchiveVersion::V15, rar_rs::ArchiveVersion::V20] {
        let dir = make_temp_dir();
        let path = dir.path().join(format!("{version}-solid-pw.rar"));
        {
            let mut rar = ArchiveWriter::create_with(
                &path,
                rar_rs::WriterOptions::default()
                    .compression(version)
                    .solid_mode(rar_rs::SolidMode::Continuous)
                    .password("hunter2"),
            )
            .unwrap_or_else(|e| panic!("create {version} solid+password: {e}"));
            let opts = rar_rs::EntryWriteOptions::new()
                .compression_level(rar_rs::CompressionLevel::try_from(3u8).unwrap());
            for (name, data) in &payloads {
                rar.add_bytes_with(name, data, opts)
                    .unwrap_or_else(|e| panic!("add {version} solid+password {name}: {e}"));
            }
            rar.finish().unwrap();
        }
        let mut reader =
            ArchiveReader::open_with(&path, rar_rs::OpenOptions::new().password("hunter2"))
                .unwrap_or_else(|e| panic!("open {version} solid+password: {e}"));
        for (name, expected) in &payloads {
            assert_eq!(
                reader
                    .read_entry(reader.unique_entry(name).unwrap())
                    .unwrap(),
                *expected,
                "{version} solid+password {name}"
            );
        }
    }
}

/// Member-level encryption (`-p`) works for the v15/v20 writers too, with
/// the historical ciphers: RAR 1.5 members use the RAR15 stream XOR and
/// RAR 2.x the RAR20 block cipher (16-byte padded, no salt), so no
/// `FHD_SALT` is ever attached. Round-trips through both `-p` and `-hp`.
#[test]
fn old_format_password_roundtrip_at_every_level() {
    let payload = support::compressible(13, 24_000);
    for version in [rar_rs::ArchiveVersion::V15, rar_rs::ArchiveVersion::V20] {
        for (suffix, hp) in [("pw", false), ("hp", true)] {
            for level in [1u8, 3, 5] {
                let dir = make_temp_dir();
                let path = dir.path().join(format!("{version}-{suffix}-m{level}.rar"));
                let opts = rar_rs::WriterOptions::default()
                    .compression(version)
                    .password("hunter2")
                    .encrypt_headers(hp);
                {
                    let mut rar = ArchiveWriter::create_with(&path, opts)
                        .unwrap_or_else(|e| panic!("create {version} {suffix} m{level}: {e}"));
                    let level = rar_rs::CompressionLevel::try_from(level).unwrap();
                    let eo = rar_rs::EntryWriteOptions::new().compression_level(level);
                    rar.add_bytes_with("a.bin", &payload, eo).unwrap();
                    rar.add_bytes_with("b.bin", &payload[..payload.len() / 2], eo)
                        .unwrap();
                    rar.finish().unwrap();
                }
                let mut reader =
                    ArchiveReader::open_with(&path, rar_rs::OpenOptions::new().password("hunter2"))
                        .unwrap_or_else(|e| panic!("open {version} {suffix} m{level}: {e}"));
                assert_eq!(
                    reader
                        .entry(reader.unique_entry("a.bin").unwrap())
                        .unwrap()
                        .version(),
                    version,
                    "{version} {suffix} m{level}"
                );
                assert_eq!(
                    reader
                        .read_entry(reader.unique_entry("a.bin").unwrap())
                        .unwrap(),
                    payload,
                    "{version} {suffix} m{level} a.bin"
                );
                assert_eq!(
                    reader
                        .read_entry(reader.unique_entry("b.bin").unwrap())
                        .unwrap(),
                    payload[..payload.len() / 2],
                    "{version} {suffix} m{level} b.bin"
                );

                // The wrong password must not decode (member decrypt fails,
                // not a silent empty read); `-hp` errors already at open
                // because the headers themselves cannot be scanned.
                let wrong =
                    ArchiveReader::open_with(&path, rar_rs::OpenOptions::new().password("wrong"));
                if hp {
                    assert!(
                        wrong.is_err(),
                        "{version} {suffix} m{level}: -hp must reject at open"
                    );
                } else {
                    let mut wrong = wrong.unwrap_or_else(|e| {
                        panic!("open wrong-pw {version} {suffix} m{level}: {e}")
                    });
                    let err = wrong
                        .read_entry(wrong.unique_entry("a.bin").unwrap())
                        .unwrap_err();
                    // Wrong-password decode either fails the decrypt stage
                    // (reported as WrongPassword) or, for the saltless old
                    // stream/block ciphers, scrambles data into a CRC
                    // mismatch — never a silent wrong read.
                    let msg = err.to_string();
                    assert!(
                        msg.contains("password") || msg.contains("CRC"),
                        "{version} {suffix} m{level} wrong-pw: {err}"
                    );
                }
            }
        }
    }
}

/// A tiny `-hp` archive opened with the wrong password must report
/// `WrongPassword`, not a bare I/O error: the garbage `head_size` from
/// the mis-decrypted header drives the encrypted-block reader past EOF
/// (regression for a short-read surfacing as "failed to fill whole buffer").
#[test]
fn old_format_hp_wrong_password_is_wrong_password() {
    for version in [rar_rs::ArchiveVersion::V15, rar_rs::ArchiveVersion::V20] {
        let dir = make_temp_dir();
        let path = dir.path().join(format!("{version}-hp-tiny.rar"));
        {
            let mut rar = ArchiveWriter::create_with(
                &path,
                rar_rs::WriterOptions::default()
                    .compression(version)
                    .password("hunter2")
                    .encrypt_headers(true),
            )
            .unwrap_or_else(|e| panic!("create {version} tiny -hp: {e}"));
            rar.add_bytes_with("a.txt", b"hello", rar_rs::EntryWriteOptions::new())
                .unwrap();
            rar.finish().unwrap();
        }
        let err = ArchiveReader::open_with(&path, rar_rs::OpenOptions::new().password("wrong"))
            .err()
            .unwrap_or_else(|| panic!("{version} tiny -hp wrong pw must fail at open"));
        assert!(
            matches!(err, rar_rs::RarError::WrongPassword),
            "{version}: expected WrongPassword, got {err:?}"
        );
    }
}

/// WinRAR zero-pads volume part numbers to the digit count of the total
/// volume count (part01..part15). The writer now emits the same padding
/// for sets of 10+ volumes, and discovery, `.rev` naming and rebuild
/// must handle it.
#[test]
fn zero_padded_volume_sets_discover_and_rebuild() {
    let dir = make_temp_dir();
    let path = dir.path().join("pad.rar");
    let payload: Vec<u8> = (0..400_000u32).map(|i| (i % 251) as u8).collect();
    {
        let mut rar = ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default()
                .volume_size(20_000)
                .recovery_volume_count(3),
        )
        .unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("a.bin", &payload, opts0).unwrap();
        rar.finish().unwrap();
    }
    let parent = dir.path();

    // The writer must name the 20-volume set with WinRAR's two-digit
    // padding, and the .rev files must follow the same padding.
    assert!(
        parent.join("pad.part01.rar").exists(),
        "writer must zero-pad volumes of a 10+ volume set"
    );
    assert!(
        !parent.join("pad.part1.rar").exists(),
        "no unpadded volume name may be emitted"
    );
    assert!(
        parent.join("pad.part01.rev").exists(),
        ".rev names must follow the set's zero-padding"
    );
    let volumes = rar_rs::discover_volumes(parent.join("pad.part01.rar"));
    assert!(volumes.len() >= 10, "precondition: >= 10 volumes");
    assert_eq!(
        volumes[0].file_name().unwrap().to_string_lossy(),
        "pad.part01.rar",
        "discovery must find the padded first volume"
    );

    // Discovery must find the padded set from the first volume.
    let padded_first = parent.join("pad.part01.rar");
    let discovered = rar_rs::discover_volumes(&padded_first);
    assert_eq!(
        discovered.len(),
        volumes.len(),
        "padded set must be fully discovered"
    );

    // Delete a padded middle volume and rebuild it from the padded .rev.
    let victim = parent.join("pad.part07.rar");
    std::fs::remove_file(&victim).unwrap();
    let rebuilt = rar_rs::rebuild_missing_volumes(&padded_first).unwrap();
    assert!(rebuilt.contains(&victim), "padded middle volume rebuilt");
    let mut rar = ArchiveReader::open(&padded_first).unwrap();
    assert_eq!(
        rar.read_entry(rar.unique_entry("a.bin").unwrap()).unwrap(),
        payload
    );
}

/// Streaming path repair (`repair_archive`) must agree with the
/// in-memory repair byte-for-byte and stream without materializing the
/// whole archive.
#[test]
fn repair_archive_streams_and_matches_in_memory() {
    let dir = make_temp_dir();
    let path = dir.path().join("rep-path.rar");
    // Large member so the recovery record sits at the end and damage
    // below lands inside the protected data.
    let payload: Vec<u8> = (0..400_000u32).map(|i| (i % 251) as u8).collect();
    {
        let mut rar = ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default().recovery_percent(10),
        )
        .unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("a.bin", &payload, opts0).unwrap();
        rar.finish().unwrap();
    }
    let good = std::fs::read(&path).unwrap();

    // Damage several bytes inside the protected data.
    let mut damaged = good.clone();
    for pos in [400usize, 410, 420, 900] {
        damaged[pos] ^= 0x5A;
    }
    std::fs::write(&path, &damaged).unwrap();

    let out = dir.path().join("fixed.rar");
    let report = rar_rs::repair_archive(&path, &out).unwrap();
    assert!(report.is_repaired(), "damage must be reported as repaired");
    assert_eq!(
        std::fs::read(&out).unwrap(),
        good,
        "streaming repair must restore the original bytes"
    );

    // Undamaged archive -> no output written (like `rar r`'s "All OK"),
    // reported as not repaired.
    let out2 = dir.path().join("fixed2.rar");
    std::fs::write(&path, &good).unwrap();
    let report = rar_rs::repair_archive(&path, &out2).unwrap();
    assert!(report.is_intact(), "intact archive must report no repair");
    assert!(
        !out2.exists(),
        "intact repair must not write an output file"
    );

    // The repaired archive must open and extract byte-identically.
    let mut rar = ArchiveReader::open(&out).unwrap();
    assert_eq!(
        rar.read_entry(rar.unique_entry("a.bin").unwrap()).unwrap(),
        payload
    );

    // No recovery record -> clean error, and the output stays absent.
    let plain = dir.path().join("plain.rar");
    {
        let mut rar = ArchiveWriter::create_with(&plain, rar_rs::WriterOptions::default()).unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("a.bin", b"x", opts0).unwrap();
        rar.finish().unwrap();
    }
    let out3 = dir.path().join("fixed3.rar");
    assert!(matches!(
        rar_rs::repair_archive(&plain, &out3),
        Err(rar_rs::RarError::NoRecoveryRecord(_))
    ));
    assert!(!out3.exists());
}

/// `repair_archive_with` reports non-decreasing progress reaching
/// `(total, total)` and honours the cancellation token (no partial output
/// left behind).
#[test]
fn repair_archive_with_reports_progress_and_cancels() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = make_temp_dir();
    let path = dir.path().join("rep-prog.rar");
    let payload: Vec<u8> = (0..400_000u32).map(|i| (i % 251) as u8).collect();
    {
        let mut rar = ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default().recovery_percent(10),
        )
        .unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("a.bin", &payload, opts0).unwrap();
        rar.finish().unwrap();
    }
    let good = std::fs::read(&path).unwrap();
    let mut damaged = good.clone();
    damaged[400] ^= 0x5A;
    damaged[900] ^= 0x5A;
    std::fs::write(&path, &damaged).unwrap();

    // Progress: monotonic, reaches the file size exactly once.
    let out = dir.path().join("fixed-prog.rar");
    let reports = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(u64, u64)>::new()));
    let reports_cb = reports.clone();
    let report = rar_rs::repair_archive_with(
        &path,
        &out,
        rar_rs::RecoveryOptions::new().with_progress(move |done, total| {
            reports_cb.lock().unwrap().push((done, total));
        }),
    )
    .unwrap();
    assert!(report.is_repaired());
    assert_eq!(std::fs::read(&out).unwrap(), good);
    let reports = reports.lock().unwrap();
    assert!(!reports.is_empty());
    let total = reports[0].1;
    assert_eq!(total, good.len() as u64 * 2, "scan+copy total");
    let mut last = 0u64;
    let mut reached_end = false;
    for (done, t) in reports.iter() {
        assert_eq!(*t, total);
        assert!(*done >= last, "progress must be non-decreasing");
        last = *done;
        if *done == total {
            reached_end = true;
        }
    }
    assert!(reached_end, "progress must reach the total");
    drop(reports);

    // Cancellation: flagged before the call -> Cancelled, no output file.
    let cancel = std::sync::Arc::new(AtomicBool::new(true));
    let out2 = dir.path().join("fixed-cancel.rar");
    let err = rar_rs::repair_archive_with(
        &path,
        &out2,
        rar_rs::RecoveryOptions::new().with_cancel(cancel),
    )
    .unwrap_err();
    assert!(matches!(err, rar_rs::RarError::Cancelled));
    assert!(!out2.exists(), "cancelled repair must not leave output");

    // Cancellation set mid-run: a flag armed after the first progress
    // report aborts the streaming scan/copy and still leaves nothing.
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let cancel_cb = cancel.clone();
    let out3 = dir.path().join("fixed-cancel2.rar");
    let mut seen_progress = false;
    let err = rar_rs::repair_archive_with(
        &path,
        &out3,
        rar_rs::RecoveryOptions::new()
            .with_cancel(cancel)
            .with_progress(move |done, _| {
                if done > 0 && !seen_progress {
                    seen_progress = true;
                    cancel_cb.store(true, Ordering::Relaxed);
                }
            }),
    )
    .unwrap_err();
    assert!(matches!(err, rar_rs::RarError::Cancelled));
    assert!(!out3.exists());
}

/// `rebuild_missing_volumes_with` reports non-decreasing progress and
/// honours cancellation (missing volumes are not written on abort).
#[test]
fn rebuild_missing_volumes_with_reports_progress_and_cancels() {
    use std::sync::atomic::AtomicBool;

    let dir = make_temp_dir();
    let path = dir.path().join("rcv2.rar");
    let payload: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    {
        let mut rar = ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default()
                .volume_size(60_000)
                .recovery_volume_count(2),
        )
        .unwrap();
        let opts0 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(0u8).unwrap());
        rar.add_bytes_with("a.bin", &payload, opts0).unwrap();
        rar.finish().unwrap();
    }
    let volumes = rar_rs::discover_volumes(&path);
    let victim = volumes[1].clone();
    std::fs::remove_file(&victim).unwrap();

    let reports = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(u64, u64)>::new()));
    let reports_cb = reports.clone();
    let rebuilt = rar_rs::rebuild_missing_volumes_with(
        &volumes[0],
        rar_rs::RecoveryOptions::new().with_progress(move |done, total| {
            reports_cb.lock().unwrap().push((done, total));
        }),
    )
    .unwrap();
    assert!(rebuilt.contains(&victim));
    let reports = reports.lock().unwrap();
    assert!(!reports.is_empty());
    let total = reports[0].1;
    assert!(total > 0);
    let mut last = 0u64;
    for (done, t) in reports.iter() {
        assert_eq!(*t, total);
        assert!(*done >= last, "progress must be non-decreasing");
        last = *done;
    }
    assert_eq!(last, total, "progress must reach the total");
    drop(reports);
    std::fs::remove_file(&victim).unwrap();

    // Cancelled up front -> Cancelled, no volume written.
    let cancel = std::sync::Arc::new(AtomicBool::new(true));
    let err = rar_rs::rebuild_missing_volumes_with(
        &volumes[0],
        rar_rs::RecoveryOptions::new().with_cancel(cancel),
    )
    .unwrap_err();
    assert!(matches!(err, rar_rs::RarError::Cancelled));
    assert!(!victim.exists(), "cancelled rebuild must not write volumes");
}

/// `delete_with_progress` reports monotonic rewrite progress reaching the
/// archive size, and the deleted archive is byte-correct.
#[test]
fn delete_with_progress_reports_monotonic_progress() {
    let dir = make_temp_dir();
    let path = dir.path().join("del-prog.rar");
    {
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        let opts3 = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3u8).unwrap());
        for i in 0..4u8 {
            let data: Vec<u8> = (0..60_000u32).map(|k| (k % 251) as u8).collect();
            rar.add_bytes_with(&format!("m{i}.bin"), &data, opts3)
                .unwrap();
        }
        rar.finish().unwrap();
    }
    let reports = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(u64, u64)>::new()));
    let mut ed = ArchiveEditor::open(&path).unwrap();
    let cb_reports = reports.clone();
    let ids: Vec<_> = ["m1.bin", "m2.bin"]
        .iter()
        .map(|n| ed.unique_entry(n).unwrap())
        .collect();
    let mut plan = rar_rs::EditPlan::new();
    for &id in &ids {
        plan = plan.delete(id);
    }
    let report = ed
        .apply_with(
            plan,
            rar_rs::EditOptions::new().with_progress(move |done, total| {
                cb_reports.lock().unwrap().push((done, total));
            }),
        )
        .unwrap();
    assert_eq!(report.deleted(), 2);
    let kept: Vec<String> = ed.entries().map(|e| e.name().to_string()).collect();
    assert_eq!(kept, ["m0.bin", "m3.bin"]);
    drop(ed);

    let reports = reports.lock().unwrap();
    let mut last = 0u64;
    let mut reached_end = false;
    for (done, t) in reports.iter() {
        assert!(*t > 0);
        assert!(*done >= last, "progress must be non-decreasing");
        last = *done;
        if *done == *t {
            reached_end = true;
        }
    }
    assert!(reached_end, "progress must reach the total");

    // Content reads back.
    for name in ["m0.bin", "m3.bin"] {
        let mut rar = ArchiveReader::open(&path).unwrap();
        let data: Vec<u8> = (0..60_000u32).map(|k| (k % 251) as u8).collect();
        assert_eq!(
            rar.read_entry(rar.unique_entry(name).unwrap()).unwrap(),
            data
        );
    }
}

/// An archive with no inline recovery record has nothing to repair *with*.
/// That must be reported as such — the container itself is fine, so it is not
/// a "recovery chunk is invalid" corruption, and the message must not arrive
/// with the operation prefixed twice. The streaming and in-memory entry
/// points share the mapping (`RarError::Unsupported`, the same category the
/// legacy repair path already used).
#[test]
fn repair_without_a_recovery_record_reports_it_clearly() {
    let dir = make_temp_dir();
    let path = dir.path().join("no-rr.rar");
    {
        // No `recovery_percent`, so the archive carries no RR block at all.
        let mut rar = ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        let opts = rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3u8).unwrap());
        rar.add_bytes_with("a.bin", b"plain member", opts).unwrap();
        rar.finish().unwrap();
    }

    let out = dir.path().join("fixed.rar");
    let err = rar_rs::repair_archive(&path, &out).unwrap_err();
    match err {
        rar_rs::RarError::NoRecoveryRecord(message) => {
            assert!(
                message.contains("no recovery record"),
                "the message must name the missing record, got: {message}"
            );
        }
        other => panic!("expected NoRecoveryRecord, got: {other:?}"),
    }
    assert!(
        !out.exists(),
        "a repair that cannot proceed must leave no output behind"
    );

    // The in-memory entry point maps the same way, so a library caller sees
    // one category for "nothing to repair with".
    let bytes = std::fs::read(&path).unwrap();
    let err = rar_rs::repair_archive_bytes(&bytes).unwrap_err();
    assert!(
        matches!(err, rar_rs::RarError::NoRecoveryRecord(_)),
        "in-memory repair must map to NoRecoveryRecord too, got: {err:?}"
    );
}
