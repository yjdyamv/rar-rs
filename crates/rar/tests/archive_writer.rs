use std::path::PathBuf;

use rar_rs::{
    AppendOptions, ArchiveReader, ArchiveVersion, ArchiveWriter, CompressionLevel, DictionarySize,
    EntryWriteOptions, OpenOptions, RarError, RedirectMember, RedirectType, ThreadCount,
    WriteEntry, WriterOptions,
};

fn stored() -> EntryWriteOptions {
    EntryWriteOptions::new().compression_level(CompressionLevel::STORE)
}

#[test]
fn empty_password_options_mean_no_password() {
    let dir = tempfile::tempdir().unwrap();
    for (name, version) in [
        ("rar5.rar", ArchiveVersion::V50),
        ("rar4.rar", ArchiveVersion::V29),
        ("rar13.rar", ArchiveVersion::V14),
    ] {
        let path = dir.path().join(name);
        let options = WriterOptions::new().compression(version).password("");
        let mut writer = ArchiveWriter::create_with(&path, options).unwrap();
        writer
            .add_bytes_with("plain.txt", b"plain", stored())
            .unwrap();
        writer.finish().unwrap();

        let mut reader = ArchiveReader::open(&path).unwrap();
        let id = reader.unique_entry("plain.txt").unwrap();
        assert!(!reader.entry(id).unwrap().is_encrypted(), "{version}");
        assert_eq!(reader.read_entry(id).unwrap(), b"plain", "{version}");
    }

    // Header encryption still refuses an empty password, not treating it as
    // a one-byte key.
    assert!(matches!(
        ArchiveWriter::create_with(
            dir.path().join("invalid.rar"),
            WriterOptions::new().password("").encrypt_headers(true)
        ),
        Err(RarError::InvalidOption(_))
    ));

    // `OpenOptions::password("")` behaves exactly like no password on an
    // encrypted archive (both report the missing-password category).
    let secret = dir.path().join("secret.rar");
    let mut writer = ArchiveWriter::create_with(
        &secret,
        WriterOptions::new().password("pw").encrypt_headers(true),
    )
    .unwrap();
    writer.add_bytes_with("a.txt", b"a", stored()).unwrap();
    writer.finish().unwrap();
    let empty = ArchiveReader::open_with(&secret, OpenOptions::new().password(""))
        .unwrap_err()
        .code();
    let none = ArchiveReader::open(&secret).unwrap_err().code();
    assert_eq!(empty, none);
    assert_eq!(empty, rar_rs::ErrorCode::Encrypted);
}

#[test]
fn validated_value_types_enforce_boundaries_and_mappings() {
    assert_eq!(CompressionLevel::STORE.get(), 0);
    assert_eq!(CompressionLevel::NORMAL.get(), 3);
    assert_eq!(CompressionLevel::BEST.get(), 5);
    assert_eq!(
        CompressionLevel::try_from(0).unwrap(),
        CompressionLevel::STORE
    );
    assert_eq!(
        CompressionLevel::try_from(5).unwrap(),
        CompressionLevel::BEST
    );
    assert!(CompressionLevel::try_from(6).is_err());

    let min = 128 * 1024u64;
    let rar5_max = 4 * 1024 * 1024 * 1024u64;
    let max = 126 * 1024 * 1024 * 1024u64;
    assert!(DictionarySize::try_from(min - 1).is_err());
    assert_eq!(DictionarySize::try_from(min).unwrap(), DictionarySize::MIN);
    assert_eq!(DictionarySize::MIN.rar5_log(), Some(0));
    assert_eq!(
        DictionarySize::from_rar5_log(8).unwrap().bytes(),
        32 * 1024 * 1024
    );
    assert_eq!(DictionarySize::from_rar5_log(15).unwrap().bytes(), rar5_max);
    assert!(DictionarySize::from_rar5_log(16).is_err());
    // Non-power-of-two sizes through 4 GiB are legal as RAR7-only byte
    // dictionaries: the constructor accepts the byte count but reports no
    // RAR5 log (a plain v50 header could not carry it exactly).
    assert_eq!(
        DictionarySize::try_from(3 * 1024 * 1024u64)
            .unwrap()
            .bytes(),
        3 * 1024 * 1024
    );
    assert_eq!(
        DictionarySize::try_from(3 * 1024 * 1024u64)
            .unwrap()
            .rar5_log(),
        None
    );
    assert_eq!(
        DictionarySize::try_from(6 * 1024 * 1024u64)
            .unwrap()
            .rar5_log(),
        None
    );
    assert_eq!(
        DictionarySize::try_from(rar5_max).unwrap().rar5_log(),
        Some(15)
    );
    assert_eq!(
        DictionarySize::try_from(rar5_max + 1).unwrap().rar5_log(),
        None
    );
    assert_eq!(DictionarySize::try_from(max).unwrap(), DictionarySize::MAX);
    assert!(DictionarySize::try_from(max + 1).is_err());

    assert_eq!(ThreadCount::AUTOMATIC.get(), 0);
    assert_eq!(ThreadCount::from(64).get(), 64);
    // No upper cap: a count above the core count is clamped by the worker pool,
    // not refused here.
    assert_eq!(ThreadCount::from(1000).get(), 1000);
}

#[test]
fn writer_options_validate_combinations_before_staging_and_redact_passwords() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid.rar");
    // Quick-open rides along with header encryption now (its record is sealed
    // like the rest of the archive), so the password must still be redacted
    // when another option is rejected. The check runs before anything is
    // staged; a zero volume size can never be honored.
    let options = WriterOptions::new()
        .password("do-not-print")
        .encrypt_headers(true)
        .quick_open(true)
        .volume_size(0);
    let debug = format!("{options:?}");
    assert!(debug.contains("<redacted>"));
    assert!(!debug.contains("do-not-print"));
    assert!(matches!(
        ArchiveWriter::create_with(&path, options),
        Err(RarError::InvalidOption(_))
    ));
    assert!(!path.exists());

    let append_debug = format!("{:?}", AppendOptions::new().password("append-secret"));
    assert!(append_debug.contains("<redacted>"));
    assert!(!append_debug.contains("append-secret"));

    // A RAR4 archive cannot take a dictionary at all.
    assert!(matches!(
        ArchiveWriter::create_with(
            &path,
            WriterOptions::new()
                .compression(ArchiveVersion::V29)
                .dictionary_size(DictionarySize::try_from(4 * 1024 * 1024).unwrap())
        ),
        Err(RarError::InvalidOption(_))
    ));
    assert!(!path.exists());
}

#[test]
fn typed_rar50_big_dictionary_keeps_legacy_auto_semantics() {
    // A > 4 GiB dictionary request on RAR50 is the WinRAR auto mode: the
    // member-size cap decides v50 vs v70. For a small member the typed
    // writer must produce the same bytes as the legacy option struct.
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("payload.bin");
    let payload: Vec<u8> = (0..1024 * 1024).map(|index| (index % 251) as u8).collect();
    std::fs::write(&source, &payload).unwrap();

    let legacy_path = dir.path().join("legacy.rar");
    let mut legacy = ArchiveWriter::create_with(
        &legacy_path,
        WriterOptions::new()
            .dictionary_size(DictionarySize::try_from(6 * 1024 * 1024 * 1024u64).unwrap()),
    )
    .unwrap();
    legacy
        .add_path_with(
            &source,
            EntryWriteOptions::new().compression_level(CompressionLevel::NORMAL),
        )
        .unwrap();
    legacy.finish().unwrap();

    let typed_path = dir.path().join("typed.rar");
    let mut writer = ArchiveWriter::create_with(
        &typed_path,
        WriterOptions::new()
            .dictionary_size(DictionarySize::try_from(6 * 1024 * 1024 * 1024u64).unwrap()),
    )
    .unwrap();
    writer
        .add_path_with(
            &source,
            EntryWriteOptions::new().compression_level(CompressionLevel::NORMAL),
        )
        .unwrap();
    writer.finish().unwrap();

    assert_eq!(
        std::fs::read(legacy_path).unwrap(),
        std::fs::read(typed_path).unwrap()
    );
}

#[test]
fn typed_create_matches_equivalent_legacy_output() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("payload.txt");
    std::fs::write(&source, b"deterministic payload\n".repeat(200)).unwrap();
    let legacy_path = dir.path().join("legacy.rar");
    let typed_path = dir.path().join("typed.rar");

    let mut legacy = ArchiveWriter::create(&legacy_path).unwrap();
    legacy
        .add_path_with(
            &source,
            EntryWriteOptions::new().compression_level(CompressionLevel::NORMAL),
        )
        .unwrap();
    legacy.finish().unwrap();

    let mut typed = ArchiveWriter::create(&typed_path).unwrap();
    typed
        .add_path_with(
            &source,
            EntryWriteOptions::new().compression_level(CompressionLevel::NORMAL),
        )
        .unwrap();
    typed.finish().unwrap();

    assert_eq!(
        std::fs::read(legacy_path).unwrap(),
        std::fs::read(typed_path).unwrap()
    );
}

#[test]
fn typed_create_and_append_abort_on_drop() {
    let dir = tempfile::tempdir().unwrap();
    let create_path = dir.path().join("create-abort.rar");
    {
        let mut writer = ArchiveWriter::create(&create_path).unwrap();
        writer.add_bytes_with("new.txt", b"new", stored()).unwrap();
    }
    assert!(!create_path.exists());

    let append_path = dir.path().join("append-abort.rar");
    let mut legacy = ArchiveWriter::create(&append_path).unwrap();
    legacy.add_bytes_with("old.txt", b"old", stored()).unwrap();
    legacy.finish().unwrap();
    let before = std::fs::read(&append_path).unwrap();
    {
        let mut writer = ArchiveWriter::append(&append_path).unwrap();
        writer.add_bytes_with("new.txt", b"new", stored()).unwrap();
    }
    assert_eq!(std::fs::read(&append_path).unwrap(), before);
}

#[test]
fn failed_add_poisons_and_aborts_the_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("poisoned.rar");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer
        .add_bytes_with("first.txt", b"first", stored())
        .unwrap();

    let missing = dir.path().join("missing.txt");
    let error = writer.add_path_with(&missing, stored()).unwrap_err();
    assert_eq!(error.code(), rar_rs::ErrorCode::Io, "{error:?}");
    assert!(error.io_error().is_some(), "{error:?}");
    let rendered = error.to_string();
    assert!(rendered.contains("read "), "{rendered}");
    assert!(
        rendered.contains(&missing.display().to_string()),
        "{rendered}"
    );
    assert!(matches!(writer.finish(), Err(RarError::InvalidState(_))));
    assert!(!path.exists());
}

#[test]
fn competing_creates_cannot_publish_disjoint_single_and_split_sets() {
    for single_wins in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("set.rar");
        let mut single = ArchiveWriter::create(&path).unwrap();
        let mut split =
            ArchiveWriter::create_with(&path, WriterOptions::new().volume_size(4096)).unwrap();
        single.add_bytes("single", b"one").unwrap();
        split
            .add_bytes_with("split", &[9; 12000], stored())
            .unwrap();
        let (winner, loser) = if single_wins {
            (single, split)
        } else {
            (split, single)
        };
        let installed = winner.finish().unwrap().into_volume_paths();
        assert!(loser.finish().is_err());
        assert_eq!(rar_rs::discover_volumes(&path), installed);
        assert_eq!(
            std::fs::read_dir(temp.path()).unwrap().count(),
            installed.len()
        );
    }
}

#[test]
fn write_report_uses_final_single_and_multivolume_paths() {
    let dir = tempfile::tempdir().unwrap();
    let single = dir.path().join("single.rar");
    let mut writer = ArchiveWriter::create(&single).unwrap();
    writer.add_bytes_with("one.bin", b"one", stored()).unwrap();
    let report = writer.finish().unwrap();
    assert_eq!(report.primary_path(), single);
    assert_eq!(report.volume_paths(), std::slice::from_ref(&single));
    assert_eq!(report.into_volume_paths(), vec![single]);

    let multi = dir.path().join("multi.rar");
    let payload: Vec<u8> = (0..9 * 32 * 1024)
        .map(|index| (index % 251) as u8)
        .collect();
    let mut writer =
        ArchiveWriter::create_with(&multi, WriterOptions::new().volume_size(32 * 1024)).unwrap();
    writer
        .add_bytes_with("many.bin", &payload, stored())
        .unwrap();
    let report = writer.finish().unwrap();
    assert_eq!(report.volume_paths().len(), 10);
    let expected: Vec<PathBuf> = (1..=10)
        .map(|part| dir.path().join(format!("multi.part{part:02}.rar")))
        .collect();
    assert_eq!(report.volume_paths(), expected);
    assert_eq!(report.primary_path(), expected[0]);
    assert!(expected.iter().all(|path| path.exists()));
}

#[test]
fn exact_recovery_volume_generation_is_disarmed_after_close() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("recovery.rar");
    let payload = vec![7u8; 96 * 1024];
    let mut archive = ArchiveWriter::create_with(
        &path,
        WriterOptions::new()
            .volume_size(32 * 1024)
            .recovery_volume_count(1),
    )
    .unwrap();
    archive
        .add_bytes_with("payload.bin", &payload, stored())
        .unwrap();
    archive.finish().unwrap();

    let recovery_path = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|extension| extension == "rev"))
        .expect("recovery volume");
    std::fs::remove_file(&recovery_path).unwrap();
    assert!(!recovery_path.exists());
}

#[test]
fn typed_batch_preserves_duplicates_and_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("batch.rar");
    let source = dir.path().join("source.txt");
    let empty = dir.path().join("empty");
    std::fs::write(&source, b"from disk").unwrap();
    std::fs::create_dir(&empty).unwrap();

    let entries = [
        WriteEntry::Bytes {
            name: "same.txt",
            data: b"first",
            options: stored(),
        },
        WriteEntry::Path {
            path: &source,
            name: Some("middle.txt"),
            options: stored(),
        },
        WriteEntry::Bytes {
            name: "same.txt",
            data: b"second",
            options: stored(),
        },
        WriteEntry::Directory {
            path: &empty,
            name: Some("last"),
        },
    ];
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer.add_batch(&entries).unwrap();
    writer.finish().unwrap();

    let mut reader = ArchiveReader::open(&path).unwrap();
    let names: Vec<_> = reader
        .entries()
        .map(|entry| entry.name().to_owned())
        .collect();
    assert_eq!(names, ["same.txt", "middle.txt", "same.txt", "last"]);
    let duplicate_ids: Vec<_> = reader
        .entries_named("same.txt")
        .map(|entry| entry.id())
        .collect();
    assert_eq!(reader.read_entry(duplicate_ids[0]).unwrap(), b"first");
    assert_eq!(reader.read_entry(duplicate_ids[1]).unwrap(), b"second");
}

#[test]
fn typed_append_roundtrips_and_legacy_drop_still_commits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("append.rar");
    {
        let mut legacy = ArchiveWriter::create(&path).unwrap();
        legacy
            .add_bytes_with("first.txt", b"first", stored())
            .unwrap();
        // Compatibility behavior: legacy Drop still closes and commits.
        legacy.finish().unwrap();
    }
    assert!(path.exists());

    let mut writer = ArchiveWriter::append_with(
        &path,
        AppendOptions::new()
            .dictionary_size(DictionarySize::DEFAULT)
            .thread_count(ThreadCount::AUTOMATIC),
    )
    .unwrap();
    writer
        .add_bytes_with("second.txt", b"second", stored())
        .unwrap();
    let report = writer.finish().unwrap();
    assert_eq!(report.volume_paths(), std::slice::from_ref(&path));

    let mut reader = ArchiveReader::open(&path).unwrap();
    assert_eq!(reader.entries().len(), 2);
    let first = reader.unique_entry("first.txt").unwrap();
    let second = reader.unique_entry("second.txt").unwrap();
    assert_eq!(reader.read_entry(first).unwrap(), b"first");
    assert_eq!(reader.read_entry(second).unwrap(), b"second");
}

#[test]
fn typed_options_reject_combos_the_legacy_layer_would_silently_downgrade() {
    let dir = tempfile::tempdir().unwrap();
    // The legacy writer ignores any dictionary size on RAR4. The typed
    // builder rejects that combination up front instead of writing an archive
    // that did not honor the requested options. (Quick-open is no longer
    // rejected with header-encrypted archives or volume sets: its record is
    // sealed under the archive key, and every volume carries its own catalog.)
    let name = "rar4-dictionary.rar";
    let path = dir.path().join(name);
    let options = WriterOptions::new()
        .compression(ArchiveVersion::V29)
        .dictionary_size(DictionarySize::DEFAULT);
    assert!(
        matches!(
            ArchiveWriter::create_with(&path, options),
            Err(RarError::InvalidOption(_))
        ),
        "{name} must be rejected as an invalid option"
    );
    assert!(!path.exists(), "{name} was staged despite the rejection");

    // The plain RAR4 create (no dictionary override) still works, so the
    // rejection is specific to the silently-ignored option. RAR4 members
    // are added from disk files (the in-memory add_bytes path is RAR5).
    let source = dir.path().join("a.txt");
    std::fs::write(&source, b"a").unwrap();
    let path = dir.path().join("plain-rar4.rar");
    let mut writer =
        ArchiveWriter::create_with(&path, WriterOptions::new().compression(ArchiveVersion::V29))
            .unwrap();
    writer.add_path_with(&source, stored()).unwrap();
    writer.finish().unwrap();
    assert!(path.exists());
}

#[test]
fn append_on_rar4_archives_is_supported() {
    // Stage B (ADR 0005): appending to a single-volume non-solid RAR4
    // archive works through both facades; the original members and their
    // data are preserved and the new member is readable.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rar4.rar");
    {
        let mut archive = ArchiveWriter::create_with(
            &path,
            WriterOptions::new().compression(ArchiveVersion::V29),
        )
        .unwrap();
        let source = dir.path().join("a.txt");
        std::fs::write(&source, b"original").unwrap();
        archive.add_path_with(&source, stored()).unwrap();
        archive.finish().unwrap();
    }
    let payload_new = b"appended member payload".repeat(120);

    // ArchiveWriter::append (the `rar a` path).
    {
        let mut writer = ArchiveWriter::append(&path).unwrap();
        writer
            .add_bytes_with(
                "b.txt",
                &payload_new,
                rar_rs::EntryWriteOptions::new()
                    .compression_level(rar_rs::CompressionLevel::try_from(0).unwrap()),
            )
            .unwrap();
        writer.finish().unwrap();
    }
    let mut reader = ArchiveReader::open(&path).unwrap();
    let b = reader.unique_entry("b.txt").unwrap();
    assert_eq!(reader.read_entry(b).unwrap(), payload_new);
    let a = reader
        .entries()
        .find(|e| e.name().ends_with("a.txt"))
        .unwrap()
        .id();
    assert_eq!(reader.read_entry(a).unwrap(), b"original");

    // Append through the writer facade.
    {
        let mut archive = ArchiveWriter::append(&path).unwrap();
        archive.add_bytes_with("c.txt", b"third", stored()).unwrap();
        archive.finish().unwrap();
    }
    let reader = ArchiveReader::open(&path).unwrap();
    assert!(reader.unique_entry("c.txt").is_ok());
}

#[test]
fn abort_on_drop_leaves_no_data_or_recovery_volume_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("abort-rv.rar");
    {
        let mut writer = ArchiveWriter::create_with(
            &path,
            WriterOptions::new()
                .volume_size(32 * 1024)
                .recovery_volume_count(1),
        )
        .unwrap();
        writer
            .add_bytes_with("payload.bin", &vec![7u8; 96 * 1024], stored())
            .unwrap();
        // Dropped without finish(): the transaction aborts, so neither the
        // data volumes nor the requested .rev files may ever appear.
    }
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        leftovers.is_empty(),
        "aborted transaction left files: {leftovers:?}"
    );
}

/// A failed multi-volume commit must restore the previous volume set
/// byte-for-byte instead of leaving a mix of old and new parts.
#[test]
fn failed_multivolume_commit_restores_the_previous_set() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("atomic.rar");
    let payload: Vec<u8> = (0..9 * 32 * 1024)
        .map(|index| (index % 251) as u8)
        .collect();

    // First set: commit normally and remember its bytes.
    let mut writer =
        ArchiveWriter::create_with(&base, WriterOptions::new().volume_size(32 * 1024)).unwrap();
    writer
        .add_bytes_with("many.bin", &payload, stored())
        .unwrap();
    let old_paths = writer.finish().unwrap().into_volume_paths();
    assert!(old_paths.len() > 1, "expected a real volume set");
    let old_bytes: Vec<Vec<u8>> = old_paths
        .iter()
        .map(|path| std::fs::read(path).unwrap())
        .collect();

    // Second write over the same base. Remove one staged volume that is not
    // the one still open, so the commit fails partway through the install
    // phase after earlier volumes already landed.
    let mut writer =
        ArchiveWriter::create_with(&base, WriterOptions::new().volume_size(32 * 1024)).unwrap();
    writer
        .add_bytes_with("many.bin", &payload, stored())
        .unwrap();
    let mut staged: Vec<PathBuf> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| rar_rs::internal::testing::is_staging_name(&path.to_string_lossy()))
        .collect();
    staged.sort_by_key(|path| part_number(path));
    assert!(staged.len() > 1, "expected staged volumes: {staged:?}");
    std::fs::remove_file(&staged[staged.len() - 2]).unwrap();

    assert!(writer.finish().is_err());

    for (path, bytes) in old_paths.iter().zip(&old_bytes) {
        assert_eq!(
            &std::fs::read(path).unwrap(),
            bytes,
            "{} changed after the failed commit",
            path.display()
        );
    }
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| rar_rs::internal::testing::is_staging_name(name))
        .collect();
    assert!(leftovers.is_empty(), "staging leftovers: {leftovers:?}");
}

/// Overwriting a long volume set with a shorter one must retire the leftover
/// parts of the previous set instead of leaving a mixed, unreadable set.
#[test]
fn shrinking_multivolume_overwrite_retires_stale_parts() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("shrink.rar");
    let payload: Vec<u8> = (0..9 * 32 * 1024)
        .map(|index| (index % 251) as u8)
        .collect();

    let mut writer =
        ArchiveWriter::create_with(&base, WriterOptions::new().volume_size(32 * 1024)).unwrap();
    writer
        .add_bytes_with("many.bin", &payload, stored())
        .unwrap();
    let old = writer.finish().unwrap().into_volume_paths();
    assert!(old.len() > 1);

    let mut writer =
        ArchiveWriter::create_with(&base, WriterOptions::new().volume_size(32 * 1024)).unwrap();
    writer
        .add_bytes_with("small.bin", b"tiny", stored())
        .unwrap();
    let report = writer.finish().unwrap();
    assert_eq!(report.volume_paths().len(), 1);
    // A set that shrank to a single volume is the plain `shrink.rar` (WinRAR
    // demotes it), and the previous set's parts are retired.
    assert_eq!(report.volume_paths()[0].file_name().unwrap(), "shrink.rar");

    let parts: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("shrink.part"))
        .collect();
    assert!(parts.is_empty(), "stale parts left behind: {parts:?}");
}

/// Overwriting a volume set without recovery volumes must retire the
/// previous set's stale `.rev` files, not leave them pointing at data
/// volumes they no longer protect.
#[test]
fn overwriting_a_volume_set_retires_stale_recovery_volumes() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("rv.rar");
    let payload: Vec<u8> = (0..9 * 32 * 1024)
        .map(|index| (index % 251) as u8)
        .collect();

    let mut writer = ArchiveWriter::create_with(
        &base,
        WriterOptions::new()
            .volume_size(32 * 1024)
            .recovery_volume_count(1),
    )
    .unwrap();
    writer
        .add_bytes_with("many.bin", &payload, stored())
        .unwrap();
    writer.finish().unwrap();
    let revs = |dir: &std::path::Path| -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".rev"))
            .collect()
    };
    assert!(!revs(dir.path()).is_empty(), "expected .rev volumes");

    let mut writer =
        ArchiveWriter::create_with(&base, WriterOptions::new().volume_size(32 * 1024)).unwrap();
    writer
        .add_bytes_with("many.bin", &payload, stored())
        .unwrap();
    writer.finish().unwrap();

    let revs = revs(dir.path());
    assert!(revs.is_empty(), "stale .rev left behind: {revs:?}");
}

/// A volume size that cannot fit a member header plus the end block must be
/// rejected instead of spinning the splitter forever.
#[test]
fn tiny_volume_size_is_rejected_instead_of_looping() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("m.bin");
    std::fs::write(&source, vec![7u8; 64 * 1024]).unwrap();
    let level = EntryWriteOptions::new().compression_level(CompressionLevel::NORMAL);

    // Smaller than a member header plus the end block: before the guard this
    // rolled to a fresh volume forever (16 bytes cannot hold the next header
    // either, so neither offset nor volume state ever changes).
    let rar5 = dir.path().join("tiny5.rar");
    let mut writer =
        ArchiveWriter::create_with(&rar5, WriterOptions::new().volume_size(16)).unwrap();
    assert!(writer.add_path_with(&source, level).is_err());
    drop(writer);

    let rar4 = dir.path().join("tiny4.rar");
    let mut writer = ArchiveWriter::create_with(
        &rar4,
        WriterOptions::new()
            .compression(ArchiveVersion::V29)
            .volume_size(16),
    )
    .unwrap();
    assert!(writer.add_path_with(&source, level).is_err());
    drop(writer);

    let leftovers: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name != "m.bin")
        .collect();
    assert!(
        leftovers.is_empty(),
        "tiny-volume run left files: {leftovers:?}"
    );
}

/// Directory headers and redirect members must hit the same tiny-volume
/// guard as file members: reject instead of looping forever (RAR4) or
/// overflowing the volume (RAR5).
#[test]
fn tiny_volume_size_rejects_directory_and_redirect_members() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();

    let rar5 = dir.path().join("tinydir5.rar");
    let mut writer =
        ArchiveWriter::create_with(&rar5, WriterOptions::new().volume_size(16)).unwrap();
    assert!(writer.add_path_with(&sub, stored()).is_err());
    drop(writer);

    let rar4 = dir.path().join("tinydir4.rar");
    let mut writer = ArchiveWriter::create_with(
        &rar4,
        WriterOptions::new()
            .compression(ArchiveVersion::V29)
            .volume_size(16),
    )
    .unwrap();
    assert!(writer.add_path_with(&sub, stored()).is_err());
    drop(writer);

    let redir = dir.path().join("tinyredir.rar");
    let mut writer =
        ArchiveWriter::create_with(&redir, WriterOptions::new().volume_size(16)).unwrap();
    assert!(
        writer
            .add_redirect(RedirectMember::new(
                "link",
                RedirectType::UnixSymlink,
                "target.bin"
            ))
            .is_err()
    );
    drop(writer);
}

/// A RAR5 directory header must roll to a fresh volume when the current one
/// cannot also hold the end-of-archive reserve; the volume limit still holds.
#[test]
fn rar5_directory_header_rolls_to_a_fresh_volume() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("dirmv.rar");
    let volume_size = 4096u64;
    let payload = vec![0x5Au8; (volume_size - 80) as usize];
    let sub = dir.path().join("directory_with_a_long_name");
    std::fs::create_dir(&sub).unwrap();

    let mut writer =
        ArchiveWriter::create_with(&base, WriterOptions::new().volume_size(volume_size)).unwrap();
    writer.add_bytes_with("a.bin", &payload, stored()).unwrap();
    writer
        .add_directory_as(&sub, "directory_with_a_long_name")
        .unwrap();
    writer.finish().unwrap();

    let volumes = rar_rs::discover_volumes(&base);
    assert!(
        volumes.len() >= 2,
        "expected the directory header to roll to a fresh volume"
    );
    for path in &volumes {
        let len = std::fs::metadata(path).unwrap().len();
        assert!(
            len <= volume_size,
            "{} is {len} bytes, over the {volume_size}-byte volume size",
            path.display()
        );
    }
    let mut reader = ArchiveReader::open(&base).unwrap();
    assert_eq!(
        reader
            .read_entry(reader.unique_entry("a.bin").unwrap())
            .unwrap(),
        payload
    );
}

/// An empty file written through the streaming STORE path must still get its
/// member header in the volume set; a zero-length split member used to emit
/// no header at all and vanish from the archive.
#[test]
fn empty_member_survives_multivolume_store_write() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("empty-mv.rar");
    let source = dir.path().join("empty.bin");
    std::fs::write(&source, b"").unwrap();
    let payload = vec![0x33u8; 16 * 1024];

    let mut writer =
        ArchiveWriter::create_with(&base, WriterOptions::new().volume_size(4096)).unwrap();
    writer
        .add_bytes_with("first.bin", &payload, stored())
        .unwrap();
    writer.add_path_with(&source, stored()).unwrap();
    writer.finish().unwrap();

    let mut reader = ArchiveReader::open(&base).unwrap();
    let names: Vec<String> = reader
        .entries()
        .map(|entry| entry.name().to_owned())
        .collect();
    assert!(
        names.iter().any(|name| name == "empty.bin"),
        "the empty member is missing from {names:?}"
    );
    let id = reader.unique_entry("empty.bin").unwrap();
    assert!(reader.read_entry(id).unwrap().is_empty());
    drop(reader);

    let mut archive = ArchiveReader::open(&base).unwrap();
    let report = archive.verify().unwrap();
    assert_eq!((report.passed() + report.failed(), report.failed()), (2, 0));
}

/// A member that starts within its header's worth of bytes from a volume end
/// must roll to a fresh volume and keep its first chunk unflagged: a
/// `BLOCK_FLAG_DATA_CONTINUES` first chunk has no pending member and readers
/// drop it. The sweep walks a member boundary across a volume so at least one
/// iteration lands the next member exactly on the edge.
#[test]
fn split_member_first_chunk_after_a_volume_boundary_keeps_its_member() {
    let dir = tempfile::tempdir().unwrap();
    let volume_size = 4096u64;
    let second = b"tail member".to_vec();

    for extra in 0..220usize {
        let base = dir.path().join(format!("boundary{extra}.rar"));
        let first = vec![0x5Au8; (volume_size as usize) * 2 - 220 + extra];
        let mut writer =
            ArchiveWriter::create_with(&base, WriterOptions::new().volume_size(volume_size))
                .unwrap();
        writer
            .add_bytes_with("first.bin", &first, stored())
            .unwrap();
        writer
            .add_bytes_with("second.bin", &second, stored())
            .unwrap();
        writer.finish().unwrap();

        let mut reader = ArchiveReader::open(&base).unwrap();
        let names: Vec<String> = reader
            .entries()
            .map(|entry| entry.name().to_owned())
            .collect();
        assert_eq!(
            names,
            ["first.bin", "second.bin"],
            "member missing at payload length extra={extra}"
        );
        let id = reader.unique_entry("second.bin").unwrap();
        assert_eq!(
            reader.read_entry(id).unwrap(),
            second,
            "second member corrupt at extra={extra}"
        );
    }
}

#[test]
fn header_encrypted_volumes_roundtrip_a_member_wider_than_a_size_tier() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hp-volumes.rar");
    // 1.5 MB crosses the 1 MiB size-field tier, so every volume's file header
    // reserves five-byte `data_size`/`unpacked_size` fields — three bytes more
    // than the values need. Header encryption then pads those headers to 16
    // bytes, so the per-volume budget has to count both effects; a budget that
    // assumed minimal fields would overflow the requested volume size.
    let payload: Vec<u8> = (0..1_500_000u32).map(|i| (i % 251) as u8).collect();
    let volume_size = 256 * 1024u64;
    {
        let mut writer = ArchiveWriter::create_with(
            &path,
            WriterOptions::new()
                .password("pw")
                .encrypt_headers(true)
                .volume_size(volume_size),
        )
        .unwrap();
        writer
            .add_bytes_with("wide.bin", &payload, stored())
            .unwrap();
        let report = writer.finish().unwrap();
        assert!(
            report.volume_paths().len() > 3,
            "the member must span several volumes"
        );
        for volume in report.volume_paths() {
            let size = std::fs::metadata(volume).unwrap().len();
            assert!(
                size <= volume_size,
                "{}: {size} bytes exceeds the requested volume size",
                volume.display()
            );
        }
    }

    let mut reader = ArchiveReader::open_with(&path, OpenOptions::new().password("pw")).unwrap();
    let entry = reader.unique_entry("wide.bin").unwrap();
    assert_eq!(reader.read_entry(entry).unwrap(), payload);
}

#[test]
fn redirect_member_builder_roundtrips_named_kind_and_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("link.rar");
    let modified = std::time::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, 123_000_000);
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer
        .add_redirect(
            RedirectMember::new("lnk.txt", RedirectType::UnixSymlink, "target.txt")
                .with_mtime(1_700_000_000, Some(123_000_000)),
        )
        .unwrap();
    writer
        .add_redirect(
            RedirectMember::new("hard.txt", RedirectType::Hardlink, "target.txt")
                .with_size(42)
                .with_modified_time(modified),
        )
        .unwrap();
    writer.finish().unwrap();

    let reader = ArchiveReader::open(&path).unwrap();
    let entry = reader
        .entries()
        .find(|entry| entry.name() == "lnk.txt")
        .unwrap();
    let redirect = entry.redirect().expect("named redirect");
    assert_eq!(redirect.kind, RedirectType::UnixSymlink);
    assert_eq!(redirect.target, "target.txt");
    assert_eq!(entry.raw_mtime(), 1_700_000_000);
    assert_eq!(entry.raw_mtime_ns(), Some(123_000_000));
    assert_eq!(entry.modified_time(), Some(modified));

    let hardlink = reader
        .entries()
        .find(|entry| entry.name() == "hard.txt")
        .unwrap();
    let redirect = hardlink.redirect().expect("named redirect");
    assert_eq!(redirect.kind, RedirectType::Hardlink);
    assert_eq!(redirect.target, "target.txt");
    assert_eq!(hardlink.unpacked_size(), 42);
    assert_eq!(hardlink.modified_time(), Some(modified));
}

#[test]
fn entry_time_accessors_match_normalized_components() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("timed.bin");
    std::fs::write(&source, b"timestamped").unwrap();
    let path = dir.path().join("timed.rar");
    let mut writer = ArchiveWriter::create_with(
        &path,
        WriterOptions::new().save_ctime(true).save_atime(true),
    )
    .unwrap();
    writer
        .add_path_as_with(&source, "timed.bin", stored())
        .unwrap();
    writer.finish().unwrap();

    let reader = ArchiveReader::open(&path).unwrap();
    let entry = reader.entries().next().expect("one member");
    let ctime = entry.raw_ctime().expect("ctime recorded");
    let atime = entry.raw_atime().expect("atime recorded");
    assert_eq!(
        entry.created_time(),
        rar_rs::internal::time::system_time_from_unix(ctime.0, i64::from(ctime.1))
    );
    assert_eq!(
        entry.accessed_time(),
        rar_rs::internal::time::system_time_from_unix(atime.0, i64::from(atime.1))
    );
    assert!(entry.modified_time().is_some());
}

#[test]
fn archive_metadata_is_exposed_as_named_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta.rar");
    let mut writer =
        ArchiveWriter::create_with(&path, WriterOptions::new().save_archive_origin(true)).unwrap();
    writer.add_bytes_with("a.txt", b"a", stored()).unwrap();
    writer.finish().unwrap();

    let mut reader = ArchiveReader::open(&path).unwrap();
    let metadata = reader.archive_origin().unwrap().expect("metadata saved");
    assert_eq!(metadata.name, "meta.rar");
    let mut editor = rar_rs::ArchiveEditor::open(&path).unwrap();
    assert_eq!(editor.archive_origin().unwrap(), Some(metadata));
}

#[test]
fn editor_can_save_archive_metadata_with_explicit_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meta-time.rar");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer.add_bytes_with("a.txt", b"a", stored()).unwrap();
    writer.finish().unwrap();

    let pinned = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let mut editor = rar_rs::ArchiveEditor::open(&path).unwrap();
    let id = editor.entries().next().unwrap().id();
    let name = editor.entries().next().unwrap().name().to_string();
    editor
        .apply_with(
            rar_rs::EditPlan::new().rename(id, name),
            rar_rs::EditOptions::new().archive_origin_with_time(true, pinned),
        )
        .unwrap();
    drop(editor);

    let mut reader = ArchiveReader::open(&path).unwrap();
    let metadata = reader.archive_origin().unwrap().expect("record saved");
    assert_eq!(metadata.time, pinned);
}

#[test]
fn add_directory_path_uses_the_basename() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dirs.rar");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer.add_directory(dir.path()).unwrap();
    writer.finish().unwrap();

    let reader = ArchiveReader::open(&path).unwrap();
    let entry = reader.entries().next().expect("directory member");
    assert!(entry.is_dir());
    assert_eq!(
        entry.name(),
        dir.path().file_name().unwrap().to_string_lossy()
    );
}

/// Part number parsed out of a `....partN.rar` staging name.
fn part_number(path: &std::path::Path) -> u64 {
    path.file_name()
        .unwrap()
        .to_string_lossy()
        .rsplit_once(".part")
        .and_then(|(_, tail)| tail.trim_end_matches(".rar").parse().ok())
        .unwrap()
}
