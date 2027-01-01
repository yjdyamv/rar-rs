//! `reconstruct_archive`: decode-validated salvage of an archive that
//! carries no recovery record (WinRAR's `rar r` fallback).

#[path = "support/mod.rs"]
mod support;
#[allow(unused_imports)]
use support::*;

use rar_rs::{ArchiveReader, ArchiveVersion, ArchiveWriter, CompressionLevel, EntryWriteOptions};

#[test]
fn reconstruct_rejects_in_place_without_changing_source() {
    let dir = make_temp_dir();
    let src = dir.path().join("original.rar");
    let mut writer = ArchiveWriter::create(&src).unwrap();
    writer.add_bytes_with("a", b"one", store()).unwrap();
    writer.finish().unwrap();
    let before = std::fs::read(&src).unwrap();
    assert!(rar_rs::reconstruct_archive(&src, &src).is_err());
    assert_eq!(std::fs::read(&src).unwrap(), before);
}

#[test]
fn cancelled_reconstruction_preserves_existing_destination() {
    for version in [ArchiveVersion::V50, ArchiveVersion::V29] {
        let dir = make_temp_dir();
        let src = dir.path().join("original.rar");
        let dst = dir.path().join("prior.rar");
        std::fs::write(&dst, b"previous output").unwrap();
        let mut writer =
            ArchiveWriter::create_with(&src, rar_rs::WriterOptions::new().compression(version))
                .unwrap();
        writer.add_bytes_with("a", b"one", store()).unwrap();
        writer.add_bytes_with("b", b"two", store()).unwrap();
        writer.finish().unwrap();
        let token = rar_rs::CancelToken::new();
        let options = rar_rs::RecoveryOptions::new()
            .with_cancel(token.clone())
            .with_progress(move |_, _| token.cancel());
        assert!(matches!(
            rar_rs::reconstruct_archive_with(&src, &dst, options),
            Err(rar_rs::RarError::Cancelled)
        ));
        assert_eq!(std::fs::read(&dst).unwrap(), b"previous output");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}

#[test]
fn reconstruct_duplicate_names_keeps_order_and_monotonic_progress() {
    let dir = make_temp_dir();
    let src = dir.path().join("original.rar");
    let dst = dir.path().join("rebuilt.rar");
    let mut writer = ArchiveWriter::create(&src).unwrap();
    writer.add_bytes_with("a", b"one", store()).unwrap();
    writer.add_bytes_with("a", b"two", store()).unwrap();
    writer.finish().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let options = rar_rs::RecoveryOptions::new()
        .with_progress(move |done, total| tx.send((done, total)).unwrap());
    let report = rar_rs::reconstruct_archive_with(&src, &dst, options).unwrap();
    assert_eq!(names(report.recovered()), ["a", "a"]);
    let events: Vec<_> = rx.try_iter().collect();
    assert_eq!(events.last(), Some(&(6, 6)));
    assert!(events.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    let mut reader = ArchiveReader::open(&dst).unwrap();
    let ids: Vec<_> = reader.entries().map(|entry| entry.id()).collect();
    assert_eq!(reader.read_entry(ids[0]).unwrap(), b"one");
    assert_eq!(reader.read_entry(ids[1]).unwrap(), b"two");
}

#[test]
fn reconstruct_keeps_locked_blocks_without_a_password() {
    let dir = make_temp_dir();
    let src = dir.path().join("locked.rar");
    let dst = dir.path().join("copy.rar");
    let mut writer =
        ArchiveWriter::create_with(&src, rar_rs::WriterOptions::new().password("pw")).unwrap();
    writer.add_directory_as(dir.path(), "empty").unwrap();
    writer
        .add_bytes_with("locked", b"private", store())
        .unwrap();
    writer.finish().unwrap();

    let report = rar_rs::reconstruct_archive(&src, &dst).unwrap();
    assert_eq!(names(report.recovered()), ["empty", "locked"]);
    let mut reader = ArchiveReader::open_with_password(&dst, "pw").unwrap();
    assert!(reader.entries().next().unwrap().is_dir());
    let id = reader.unique_entry("locked").unwrap();
    assert!(reader.entry(id).unwrap().is_encrypted());
    assert_eq!(reader.read_entry(id).unwrap(), b"private");
}

#[test]
fn reconstruct_drops_only_the_damaged_duplicate() {
    let dir = make_temp_dir();
    let src = dir.path().join("duplicates.rar");
    let dst = dir.path().join("copy.rar");
    let mut writer = ArchiveWriter::create(&src).unwrap();
    writer
        .add_bytes_with("a", b"first payload", store())
        .unwrap();
    writer
        .add_bytes_with("a", b"second payload", store())
        .unwrap();
    writer.finish().unwrap();
    let mut bytes = std::fs::read(&src).unwrap();
    let pos = bytes
        .windows(b"first payload".len())
        .position(|w| w == b"first payload")
        .unwrap();
    bytes[pos] ^= 1;
    std::fs::write(&src, bytes).unwrap();

    let report = rar_rs::reconstruct_archive(&src, &dst).unwrap();
    assert_eq!(names(report.dropped()), ["a"]);
    assert_eq!(names(report.recovered()), ["a"]);
    let mut reader = ArchiveReader::open(&dst).unwrap();
    let id = reader.unique_entry("a").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), b"second payload");
}

#[test]
fn reconstruct_reads_password_protected_archives() {
    let dir = make_temp_dir();
    let src = dir.path().join("secret.rar");
    let dst = dir.path().join("rebuilt.secret.rar");
    {
        let mut writer =
            ArchiveWriter::create_with(&src, rar_rs::WriterOptions::new().password("pw")).unwrap();
        writer
            .add_bytes_with("secret.txt", b"secret", store())
            .unwrap();
        writer.finish().unwrap();
    }

    let report =
        rar_rs::reconstruct_archive_with(&src, &dst, rar_rs::RecoveryOptions::new().password("pw"))
            .unwrap();
    assert_eq!(names(report.recovered()), ["secret.txt"]);
    let mut reader = ArchiveReader::open_with_password(&dst, "pw").unwrap();
    let id = reader.unique_entry("secret.txt").unwrap();
    assert!(reader.entry(id).unwrap().is_encrypted());
    assert_eq!(reader.read_entry(id).unwrap(), b"secret");
}

#[test]
fn reconstruct_refuses_plaintext_store_for_encrypted_archives() {
    for (version, headers, directory_only) in [
        (ArchiveVersion::V29, false, false),
        (ArchiveVersion::V50, true, false),
        (ArchiveVersion::V50, true, true),
    ] {
        let dir = make_temp_dir();
        let src = dir.path().join("encrypted.rar");
        let dst = dir.path().join("existing.rar");
        std::fs::write(&dst, b"previous output").unwrap();
        let options = rar_rs::WriterOptions::new()
            .compression(version)
            .password("pw")
            .encrypt_headers(headers);
        let mut writer = ArchiveWriter::create_with(&src, options).unwrap();
        if directory_only {
            writer.add_directory_as(dir.path(), "private").unwrap();
        } else {
            writer
                .add_bytes_with("private", b"secret", store())
                .unwrap();
        }
        writer.finish().unwrap();

        let options = rar_rs::RecoveryOptions::new().password("pw");
        assert!(matches!(
            rar_rs::reconstruct_archive_with(&src, &dst, options),
            Err(rar_rs::RarError::Unsupported(_))
        ));
        assert_eq!(std::fs::read(&dst).unwrap(), b"previous output");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}

#[test]
fn reconstruct_keeps_directory_members_without_file_progress() {
    for version in [ArchiveVersion::V50, ArchiveVersion::V29] {
        for with_file in [false, true] {
            let dir = make_temp_dir();
            let src = dir.path().join("directories.rar");
            let dst = dir.path().join("rebuilt.rar");
            let options = rar_rs::WriterOptions::new().compression(version);
            let mut writer = ArchiveWriter::create_with(&src, options).unwrap();
            writer.add_directory_as(dir.path(), "folder").unwrap();
            if with_file {
                writer.add_bytes_with("file", b"abc", store()).unwrap();
            }
            writer.add_directory_as(dir.path(), "folder/empty").unwrap();
            writer.finish().unwrap();

            let (tx, rx) = std::sync::mpsc::channel();
            let options = rar_rs::RecoveryOptions::new()
                .with_progress(move |done, total| tx.send((done, total)).unwrap());
            let report = rar_rs::reconstruct_archive_with(&src, &dst, options).unwrap();
            let mut expected = vec!["folder"];
            if with_file {
                expected.push("file");
                assert_eq!(rx.try_recv().unwrap(), (3, 3));
            }
            expected.push("folder/empty");
            assert!(rx.try_recv().is_err());
            assert!(report.is_ok());
            assert_eq!(names(report.recovered()), expected);
            let reader = ArchiveReader::open(&dst).unwrap();
            assert_eq!(reader.entries().count(), expected.len());
            for (entry, name) in reader.entries().zip(expected) {
                assert_eq!(entry.name(), name);
                assert_eq!(entry.is_dir(), name != "file");
            }
        }
    }
}

fn store() -> EntryWriteOptions {
    EntryWriteOptions::new().compression_level(CompressionLevel::STORE)
}

fn names(items: &[String]) -> Vec<&str> {
    items.iter().map(String::as_str).collect()
}

#[test]
fn reconstruct_keeps_every_member_of_a_healthy_archive() {
    let dir = make_temp_dir();
    let src = dir.path().join("a.rar");
    let dst = dir.path().join("rebuilt.a.rar");
    {
        let mut writer = ArchiveWriter::create(&src).unwrap();
        writer.add_bytes_with("f1.txt", b"one", store()).unwrap();
        writer.add_bytes_with("f2.txt", b"two", store()).unwrap();
        writer.finish().unwrap();
    }

    let report = rar_rs::reconstruct_archive(&src, &dst).unwrap();
    assert_eq!(names(report.recovered()), ["f1.txt", "f2.txt"]);
    assert!(report.dropped().is_empty());

    let mut reader = ArchiveReader::open(&dst).unwrap();
    let id1 = reader.unique_entry("f1.txt").unwrap();
    assert_eq!(reader.read_entry(id1).unwrap(), b"one");
    let id2 = reader.unique_entry("f2.txt").unwrap();
    assert_eq!(reader.read_entry(id2).unwrap(), b"two");
}

#[test]
fn reconstruct_drops_a_member_whose_payload_is_damaged() {
    let dir = make_temp_dir();
    let src = dir.path().join("b.rar");
    let dst = dir.path().join("rebuilt.b.rar");
    {
        let mut writer = ArchiveWriter::create(&src).unwrap();
        writer
            .add_bytes_with("good.txt", b"good payload", store())
            .unwrap();
        writer
            .add_bytes_with("bad.txt", b"bad payload!", store())
            .unwrap();
        writer.finish().unwrap();
    }
    // Flip a byte inside bad.txt's stored (STORE) payload.
    let mut bytes = std::fs::read(&src).unwrap();
    let needle = b"bad payload!";
    let pos = bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("stored payload in the archive");
    bytes[pos] ^= 0xFF;
    std::fs::write(&src, &bytes).unwrap();

    let report = rar_rs::reconstruct_archive(&src, &dst).unwrap();
    assert_eq!(names(report.recovered()), ["good.txt"]);
    assert_eq!(names(report.dropped()), ["bad.txt"]);

    let mut reader = ArchiveReader::open(&dst).unwrap();
    assert!(reader.unique_entry("bad.txt").is_err());
    let id = reader.unique_entry("good.txt").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), b"good payload");
}

#[test]
fn reconstruct_salvages_past_a_corrupt_header() {
    let dir = make_temp_dir();
    let src = dir.path().join("c.rar");
    let dst = dir.path().join("rebuilt.c.rar");
    {
        let mut writer = ArchiveWriter::create(&src).unwrap();
        writer.add_bytes_with("f1.txt", b"one", store()).unwrap();
        writer.add_bytes_with("f2.txt", b"two", store()).unwrap();
        writer.add_bytes_with("f3.txt", b"three", store()).unwrap();
        writer.finish().unwrap();
    }
    // Corrupt f2's FILE_HEADER (the bytes holding its name): the strict scan
    // fails, and the salvage scan resyncs to f3's header.
    let mut bytes = std::fs::read(&src).unwrap();
    let pos = bytes
        .windows(6)
        .position(|window| window == b"f2.txt")
        .expect("f2 header name");
    bytes[pos] ^= 0xFF;
    std::fs::write(&src, &bytes).unwrap();

    let report = rar_rs::reconstruct_archive(&src, &dst).unwrap();
    assert!(report.skipped_damage(), "a corrupt header must be reported");
    assert_eq!(names(report.recovered()), ["f1.txt", "f3.txt"]);

    let mut reader = ArchiveReader::open(&dst).unwrap();
    let rebuilt: Vec<String> = reader.entries().map(|e| e.name().to_string()).collect();
    assert_eq!(rebuilt, ["f1.txt", "f3.txt"]);
    let id = reader.unique_entry("f3.txt").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), b"three");
}

#[test]
fn reconstruct_salvages_past_a_corrupt_legacy_header() {
    let dir = make_temp_dir();
    let src = dir.path().join("legacy-dmg.rar");
    let dst = dir.path().join("rebuilt.legacy-dmg.rar");
    {
        let options = rar_rs::WriterOptions::default().compression(ArchiveVersion::V29);
        let mut writer = ArchiveWriter::create_with(&src, options).unwrap();
        writer.add_bytes_with("f1.txt", b"one", store()).unwrap();
        writer.add_bytes_with("f2.txt", b"two", store()).unwrap();
        writer.finish().unwrap();
    }
    // Corrupt f2's FILE_HEAD (the bytes holding its name); the salvage scan
    // must resync to the next valid header.
    let mut bytes = std::fs::read(&src).unwrap();
    let pos = bytes
        .windows(6)
        .position(|window| window == b"f2.txt")
        .expect("f2 header name");
    bytes[pos] ^= 0xFF;
    std::fs::write(&src, &bytes).unwrap();

    let report = rar_rs::reconstruct_archive(&src, &dst).unwrap();
    assert!(
        report.skipped_damage(),
        "a corrupt legacy header must be reported"
    );
    assert!(report.legacy(), "the source is a legacy archive");
    assert_eq!(names(report.recovered()), ["f1.txt"]);

    let mut reader = ArchiveReader::open(&dst).unwrap();
    let id = reader.unique_entry("f1.txt").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), b"one");
    assert!(reader.unique_entry("f2.txt").is_err());
}

#[test]
fn reconstruct_rebuilds_a_legacy_archive_as_rar4() {
    let dir = make_temp_dir();
    let src = dir.path().join("legacy.rar");
    let dst = dir.path().join("rebuilt.legacy.rar");
    {
        let options = rar_rs::WriterOptions::default().compression(ArchiveVersion::V29);
        let mut writer = ArchiveWriter::create_with(&src, options).unwrap();
        writer
            .add_bytes_with("f.txt", b"legacy bytes", store())
            .unwrap();
        writer.finish().unwrap();
    }

    let report = rar_rs::reconstruct_archive(&src, &dst).unwrap();
    assert_eq!(names(report.recovered()), ["f.txt"]);
    assert!(
        report.legacy(),
        "the rebuilt container keeps the legacy family"
    );

    // The rebuilt container is RAR4, not RAR5.
    let bytes = std::fs::read(&dst).unwrap();
    assert_eq!(
        &bytes[..rar_rs::detect::RAR4_SIGNATURE.len()],
        rar_rs::detect::RAR4_SIGNATURE,
        "a legacy source rebuilds as a RAR4 container"
    );

    // Members are stored, and a STORE member in a v29 container carries the
    // official `-m0` `unp_ver` 20 (see `format::rar4::write::member_unp_ver`),
    // so the member reports V20 — a legacy (RAR4) codec, not the container's
    // V29. The container, not the member codec, is what reconstruct preserves.
    let mut reader = ArchiveReader::open(&dst).unwrap();
    let id = reader.unique_entry("f.txt").unwrap();
    let version = reader.entry(id).unwrap().version();
    assert_eq!(
        version,
        ArchiveVersion::V20,
        "a STORE member in a RAR4 container is the -m0 layout"
    );
    assert_eq!(reader.read_entry(id).unwrap(), b"legacy bytes");
}
