//! Contract tests for the renamed/typed public API: cancellation tokens,
//! entry kinds, checksums, panic-isolated progress callbacks and the symmetric
//! codec surface.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rar_rs::*;

#[test]
fn cancel_token_lifecycle_and_arc_bridge() {
    let token = CancelToken::new();
    assert!(!token.is_cancelled());
    let clone = token.clone();
    token.cancel();
    assert!(token.is_cancelled());
    assert!(clone.is_cancelled(), "clones share the same flag");
    token.reset();
    assert!(!clone.is_cancelled());

    let flag = Arc::new(AtomicBool::new(false));
    let bridged = CancelToken::from(flag.clone());
    assert!(!bridged.is_cancelled());
    flag.store(true, Ordering::Relaxed);
    assert!(bridged.is_cancelled());
}

#[test]
fn entry_kind_and_checksum_distinguish_members() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kinds.rar");
    let sub = dir.path().join("subdir");
    std::fs::create_dir_all(&sub).unwrap();

    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer.add_bytes("a.txt", b"payload").unwrap();
    writer.add_directory(&sub).unwrap();
    writer
        .add_redirect(RedirectMember::new(
            "link",
            RedirectType::WindowsJunction,
            "subdir",
        ))
        .unwrap();
    writer.finish().unwrap();

    let reader = ArchiveReader::open(&path).unwrap();
    let entries: Vec<_> = reader.entries().collect();
    assert_eq!(entries.len(), 3);

    assert_eq!(entries[0].kind(), EntryKind::File);
    assert!(!entries[0].is_dir());
    assert_eq!(
        entries[0].checksum(),
        Some(Checksum::Crc32(crc32fast::hash(b"payload")))
    );

    assert_eq!(entries[1].kind(), EntryKind::Directory);
    assert!(entries[1].is_dir());

    let link = entries[2];
    assert_eq!(
        link.kind(),
        EntryKind::Redirect(RedirectType::WindowsJunction)
    );
    assert!(
        !link.is_dir(),
        "a junction redirect must not report is_dir(), even though its header carries the directory bit"
    );
    let redirect = link.redirect().expect("redirect record");
    assert_eq!(redirect.kind, RedirectType::WindowsJunction);
    assert_eq!(redirect.target, "subdir");
}

#[test]
fn panicking_progress_callback_does_not_poison_or_abort_extraction() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("progress-panic.rar");
    {
        let mut writer = ArchiveWriter::create(&path).unwrap();
        writer.add_bytes("a.bin", &vec![0x41u8; 100_000]).unwrap();
        writer.add_bytes("b.bin", &vec![0x42u8; 100_000]).unwrap();
        writer.finish().unwrap();
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let options = ExtractOptions::new().with_progress(move |_, _| {
        let call = seen.fetch_add(1, Ordering::Relaxed);
        if call == 0 {
            panic!("user progress callback panic");
        }
    });
    let cloned_options = options.clone();
    let out = dir.path().join("out");
    let mut reader = ArchiveReader::open(&path).unwrap();
    let report = reader
        .extract_all_with(&out, options)
        .expect("a panicking display callback must not fail extraction");
    assert_eq!(report.written().len(), 2);
    assert_eq!(std::fs::read(out.join("a.bin")).unwrap().len(), 100_000);
    assert_eq!(std::fs::read(out.join("b.bin")).unwrap().len(), 100_000);

    // Reusing a clone (same shared sink) must still report: the sink lock
    // recovered from the first callback's panic, and later events keep arriving.
    let after_first_run = calls.load(Ordering::Relaxed);
    let out2 = dir.path().join("out2");
    let mut reader = ArchiveReader::open(&path).unwrap();
    let report = reader
        .extract_all_with(&out2, cloned_options)
        .expect("reused options must keep reporting");
    assert_eq!(report.written().len(), 2);
    assert!(
        calls.load(Ordering::Relaxed) > after_first_run,
        "later progress events must still flow through the shared sink"
    );
}

#[test]
fn codec_decode_options_roundtrip_and_version_queries() {
    let data: Vec<u8> = (0..50_000u32).map(|i| (i % 251) as u8).collect();
    let dictionary = DictionarySize::from_rar5_log(3).unwrap();
    let packed = encode(&data, EncodeOptions::new(3, dictionary.rar5_log().unwrap())).unwrap();
    let decoded = decode(
        &packed,
        DecodeOptions::new(3, data.len() as u64, dictionary),
    )
    .unwrap();
    assert_eq!(decoded, data);

    assert_eq!(ArchiveVersion::V14.family(), ArchiveFamily::Rar13To14);
    assert_eq!(ArchiveVersion::V29.family(), ArchiveFamily::Rar15To40);
    assert_eq!(ArchiveVersion::V70.family(), ArchiveFamily::Rar5Plus);
    assert_eq!(ArchiveVersion::V70.codec(), Codec::Rar70);
    assert_eq!(ArchiveVersion::V20.codec(), Codec::Rar20);
    assert_eq!(
        "4".parse::<CompressionLevel>().unwrap(),
        CompressionLevel::GOOD
    );
    assert_eq!(CompressionLevel::GOOD.to_string(), "4");

    let dir = tempfile::tempdir().unwrap();
    let archive_path = dir.path().join("sig.rar");
    let mut writer = ArchiveWriter::create(&archive_path).unwrap();
    writer.add_bytes("a.txt", b"hello").unwrap();
    writer.finish().unwrap();
    let archive_bytes = std::fs::read(&archive_path).unwrap();
    let start = detect::find_archive_start(&archive_bytes, detect::SFX_SCAN_LIMIT).unwrap();
    assert_eq!(start.family, ArchiveFamily::Rar5Plus);
    assert_eq!(start.offset, 0);
}

#[test]
fn recovery_options_normalize_empty_password_and_reject_password_on_rebuild() {
    assert_eq!(
        RecoveryOptions::new().password("").without_password(),
        RecoveryOptions::new()
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.part1.rar");
    let err =
        rebuild_missing_volumes_with(&path, RecoveryOptions::new().password("secret")).unwrap_err();
    assert!(matches!(err, RarError::InvalidOption(_)), "{err:?}");
}
