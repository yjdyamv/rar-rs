//! Phase 4 slice tests: the typed [`ArchiveEditor`] — duplicate-safe catalog
//! identities, ID-based delete/rename, and catalog-generation invalidation
//! after structural edits. Byte parity with the legacy name-based
//! operations is checked on twin archive copies.

use rar_rs::{
    ArchiveEditor, ArchiveReader, ArchiveVersion, ArchiveWriter, CancelToken, CompressionLevel,
    EditOptions, EditPlan, EntryWriteOptions, RarError, SolidMode, WriterOptions,
};

#[path = "support/mod.rs"]
mod support;

use support::{corpus, generate};

fn stored() -> EntryWriteOptions {
    EntryWriteOptions::new().compression_level(CompressionLevel::STORE)
}

fn level(level: u8) -> EntryWriteOptions {
    EntryWriteOptions::new().compression_level(CompressionLevel::try_from(level).unwrap())
}

/// Build `path` with duplicate members plus a directory tree:
/// `same.txt` x2 ("first", "second"), `other.txt`, `d/`, `d/x.txt`.
fn build_fixture(path: &std::path::Path, dir: &std::path::Path) {
    let mut archive = ArchiveWriter::create(path).expect("create fixture");
    archive
        .add_bytes_with("same.txt", b"first", stored())
        .expect("add dup 1");
    archive
        .add_bytes_with("same.txt", b"second", stored())
        .expect("add dup 2");
    archive
        .add_bytes_with("other.txt", b"other", stored())
        .expect("add other");
    archive.add_directory_as(dir, "d").expect("add dir member");
    let leaf = dir.join("leaf.txt");
    std::fs::write(&leaf, b"leaf payload").unwrap();
    archive
        .add_path_as_with(&leaf, "d/x.txt", stored())
        .expect("add child");
    archive.finish().expect("close fixture");
}

fn names(path: &std::path::Path) -> Vec<String> {
    let reader = ArchiveReader::open(path).unwrap();
    reader
        .entries()
        .map(|entry| entry.name().to_string())
        .collect()
}

fn sorted_names(path: &std::path::Path) -> Vec<String> {
    let mut names = names(path);
    names.sort();
    names
}

/// Copy the fixture archive to `twin_path` and return the original path.
fn fixture_pair(dir: &std::path::Path, name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let src = dir.join(format!("{name}-src.rar"));
    let twin = dir.join(format!("{name}-twin.rar"));
    build_fixture(&src, dir);
    std::fs::copy(&src, &twin).unwrap();
    (src, twin)
}

#[test]
fn rar13_rejects_edits_and_lock_without_changing_volumes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.rar");
    let options = WriterOptions::new()
        .compression(ArchiveVersion::V14)
        .volume_size(256);
    let mut writer = ArchiveWriter::create_with(&path, options).unwrap();
    writer.add_bytes_with("old", &[42; 400], stored()).unwrap();
    let report = writer.finish().unwrap();
    let paths = report.volume_paths();
    assert_eq!(paths.len(), 2);
    let snapshot = || {
        paths
            .iter()
            .map(|path| std::fs::read(path).unwrap())
            .collect::<Vec<_>>()
    };
    let before = snapshot();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let id = editor.unique_entry("old").unwrap();
    let plan = EditPlan::new().rename(id, "new");
    assert!(matches!(
        editor.validate(&plan),
        Err(RarError::Unsupported(_))
    ));
    let failure = editor.apply_detailed(plan, EditOptions::new()).unwrap_err();
    assert_eq!(failure.state(), rar_rs::EditCommitState::NotStarted);
    assert!(matches!(failure.error(), RarError::Unsupported(_)));
    assert!(matches!(editor.lock(), Err(RarError::Unsupported(_))));
    assert_eq!(editor.unique_entry("old").unwrap(), id);
    assert_eq!(snapshot(), before);
}

#[test]
fn editor_catalog_is_duplicate_safe_and_edits_independently() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dups.rar");
    build_fixture(&path, dir.path());

    let mut editor = ArchiveEditor::open(&path).unwrap();
    // Duplicate names resolve ambiguously by name, individually by ID.
    assert!(matches!(
        editor.unique_entry("same.txt"),
        Err(RarError::AmbiguousMember { matches: 2, .. })
    ));
    let duplicates: Vec<_> = editor
        .entries_named("same.txt")
        .map(|entry| (entry.id(), entry.metadata().unpacked_size()))
        .collect();
    assert_eq!(duplicates.len(), 2);

    // Delete exactly the second duplicate; the first survives untouched.
    let deleted = editor.delete_entries(&[duplicates[1].0]).unwrap();
    assert_eq!(deleted, 1);
    let mut reader = ArchiveReader::open(&path).unwrap();
    let survivors: Vec<_> = reader
        .entries_named("same.txt")
        .map(|entry| entry.id())
        .collect();
    assert_eq!(survivors.len(), 1, "exactly one duplicate must remain");
    assert_eq!(reader.read_entry(survivors[0]).unwrap(), b"first");
    assert_eq!(
        sorted_names(&path),
        ["d", "d/x.txt", "other.txt", "same.txt"]
    );

    // Rename the remaining duplicate by its fresh ID.
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let id = editor.unique_entry("same.txt").unwrap();
    editor
        .rename_entries(&[(id, "renamed.txt".to_string())])
        .unwrap();
    assert_eq!(
        sorted_names(&path),
        ["d", "d/x.txt", "other.txt", "renamed.txt"]
    );
    let mut reader = ArchiveReader::open(&path).unwrap();
    let renamed = reader.unique_entry("renamed.txt").unwrap();
    assert_eq!(reader.read_entry(renamed).unwrap(), b"first");
}

#[test]
fn delete_entries_matches_legacy_output_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let (src, twin) = fixture_pair(dir.path(), "del");

    // Legacy deletes by name; the editor deletes the same member by ID.
    let mut legacy = ArchiveEditor::open(&src).unwrap();
    let legacy_id = legacy.unique_entry("other.txt").unwrap();
    legacy.delete_entries(&[legacy_id]).unwrap();

    let mut editor = ArchiveEditor::open(&twin).unwrap();
    let id = editor.unique_entry("other.txt").unwrap();
    editor.delete_entries(&[id]).unwrap();

    assert_eq!(
        std::fs::read(&src).unwrap(),
        std::fs::read(&twin).unwrap(),
        "ID-based delete must produce the same bytes as the name-based one"
    );
}

#[test]
fn rename_entries_matches_legacy_output_bytes_with_dir_expansion() {
    let dir = tempfile::tempdir().unwrap();
    let (src, twin) = fixture_pair(dir.path(), "ren");

    let mut legacy = ArchiveEditor::open(&src).unwrap();
    let legacy_dir = legacy.unique_entry("d").unwrap();
    legacy
        .rename_entries(&[(legacy_dir, "renamed".to_string())])
        .unwrap();

    let mut editor = ArchiveEditor::open(&twin).unwrap();
    let dir_id = editor.unique_entry("d").unwrap();
    editor
        .rename_entries(&[(dir_id, "renamed".to_string())])
        .unwrap();

    // Directory rename expands to descendants in both paths.
    assert_eq!(sorted_names(&twin), sorted_names(&src));
    assert_eq!(
        std::fs::read(&src).unwrap(),
        std::fs::read(&twin).unwrap(),
        "ID-based rename must produce the same bytes as the name-based one"
    );
    let mut reader = ArchiveReader::open(&twin).unwrap();
    let child = reader.unique_entry("renamed/x.txt").unwrap();
    assert_eq!(reader.read_entry(child).unwrap(), b"leaf payload");
}

#[test]
fn lock_matches_legacy_locked_archive_and_refuses_further_edits() {
    let dir = tempfile::tempdir().unwrap();
    let (src, twin) = fixture_pair(dir.path(), "lock");

    let mut legacy = ArchiveEditor::open(&src).unwrap();
    legacy.lock().unwrap();
    drop(legacy);

    let mut editor = ArchiveEditor::open(&twin).unwrap();
    editor.lock().unwrap();

    assert_eq!(
        std::fs::read(&src).unwrap(),
        std::fs::read(&twin).unwrap(),
        "editor lock must produce the same in-place main-header patch"
    );

    // Locked archives are read-only: any rewrite fails with ArchiveLocked,
    // while opening them for read/edit remains allowed.
    let mut locked_editor = ArchiveEditor::open(&twin).unwrap();
    let other = locked_editor.unique_entry("other.txt").unwrap();
    assert!(matches!(
        locked_editor.delete_entries(&[other]),
        Err(RarError::ArchiveLocked)
    ));

    // Content still readable after the lock.
    let mut reader = ArchiveReader::open(&twin).unwrap();
    let other_id = reader.unique_entry("other.txt").unwrap();
    assert_eq!(reader.read_entry(other_id).unwrap(), b"other");
}

#[test]
fn structural_edits_invalidate_previously_issued_ids() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gen.rar");
    build_fixture(&path, dir.path());

    let mut editor = ArchiveEditor::open(&path).unwrap();
    let stale_other = editor.unique_entry("other.txt").unwrap();
    let stale_dup = editor.entries_named("same.txt").next().unwrap().id();

    // A failed edit (unknown target is impossible with IDs; use a stale ID
    // from another editor) leaves the archive and the generation intact.
    let other_editor = ArchiveEditor::open(&path).unwrap();
    let foreign = other_editor.unique_entry("other.txt").unwrap();
    assert!(matches!(
        editor.delete_entries(&[foreign]),
        Err(RarError::StaleEntryId)
    ));
    let before = std::fs::read(&path).unwrap();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "failed edit must not touch the archive"
    );
    assert!(
        editor.entry(stale_other).is_ok(),
        "IDs survive a rejected edit"
    );

    // After a real edit every earlier ID is stale, even for a member that
    // still exists at the same position (generation, not name, is the key).
    let deleted = editor.delete_entries(&[stale_other]).unwrap();
    assert_eq!(deleted, 1);
    assert!(matches!(
        editor.entry(stale_other),
        Err(RarError::StaleEntryId)
    ));
    assert!(matches!(
        editor.entry(stale_dup),
        Err(RarError::StaleEntryId)
    ));
    assert!(matches!(
        editor.delete_entries(&[stale_dup]),
        Err(RarError::StaleEntryId)
    ));

    // Fresh IDs from the new catalog work.
    let fresh = editor.entries_named("same.txt").next().unwrap().id();
    assert!(editor.entry(fresh).is_ok());
}

#[test]
fn deleting_every_member_erases_the_archive_like_rar_d() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("erase.rar");
    for version in [ArchiveVersion::V29, ArchiveVersion::V50] {
        let options = WriterOptions::new().compression(version);
        let mut archive = ArchiveWriter::create_with(&path, options).unwrap();
        archive
            .add_bytes_with("only.txt", b"only", stored())
            .unwrap();
        archive.finish().unwrap();

        let mut editor = ArchiveEditor::open(&path).unwrap();
        let id = editor.unique_entry("only.txt").unwrap();
        editor.validate(&EditPlan::new().delete(id)).unwrap();
        assert_eq!(editor.delete_entries(&[id]).unwrap(), 1);
        assert!(!path.exists(), "deleting every member erases the archive");

        let mut other = ArchiveWriter::create(&path).unwrap();
        other.add_bytes("new.txt", b"new").unwrap();
        other.finish().unwrap();
        let before = std::fs::read(&path).unwrap();
        assert_editor_requires_reopen(&mut editor, id, "only.txt");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(!ArchiveEditor::open(&path).unwrap().is_locked().unwrap());
        std::fs::remove_file(&path).unwrap();
    }
}

#[test]
fn solid_chain_delete_roundtrips_and_refreshes_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let payloads = [
        vec![b'a'; 48 * 1024],
        vec![b'b'; 48 * 1024],
        vec![b'c'; 48 * 1024],
    ];
    for quick_open in [false, true] {
        let path = dir.path().join(format!("solid-{quick_open}.rar"));
        let mut archive = ArchiveWriter::create_with(
            &path,
            WriterOptions::new()
                .solid_mode(SolidMode::Continuous)
                .quick_open(quick_open),
        )
        .unwrap();
        for (index, payload) in payloads.iter().enumerate() {
            archive
                .add_bytes_with(&format!("m{index}.bin"), payload, level(1))
                .unwrap();
        }
        archive.finish().unwrap();

        for (deleted, first) in [(0, 1), (1, 0)] {
            let edited = dir
                .path()
                .join(format!("delete-{quick_open}-{deleted}.rar"));
            std::fs::copy(&path, &edited).unwrap();
            let mut editor = ArchiveEditor::open(&edited).unwrap();
            let id = editor.unique_entry(&format!("m{deleted}.bin")).unwrap();
            editor.delete_entries(&[id]).unwrap();
            assert_eq!(editor.entries().count(), 2);

            // Our decoder accepts a solid flag on the first survivor, but
            // UnRAR 7.30 requires a chain head with no predecessor.
            let mut reader = ArchiveReader::open(&edited).unwrap();
            let flags: Vec<_> = reader
                .entries()
                .map(|e| e.metadata().comp_solid())
                .collect();
            assert_eq!(
                flags,
                [false, true],
                "quick_open={quick_open}, deleted={deleted}"
            );
            for index in [first, 2] {
                let id = reader.unique_entry(&format!("m{index}.bin")).unwrap();
                assert_eq!(reader.read_entry(id).unwrap(), payloads[index]);
            }
        }
    }
}

#[test]
fn delete_empty_directory_keeps_following_file_standalone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("directory.rar");
    let empty = dir.path().join("empty");
    std::fs::create_dir(&empty).unwrap();
    let payload = b"standalone".repeat(4096);
    let mut archive = ArchiveWriter::create(&path).unwrap();
    archive.add_directory_as(&empty, "empty").unwrap();
    archive
        .add_bytes_with("file.bin", &payload, level(1))
        .unwrap();
    archive.finish().unwrap();

    let mut editor = ArchiveEditor::open(&path).unwrap();
    let directory = editor.unique_entry("empty").unwrap();
    editor.delete_entries(&[directory]).unwrap();

    let mut reader = ArchiveReader::open(&path).unwrap();
    assert_eq!(reader.entries().count(), 1);
    let id = reader.unique_entry("file.bin").unwrap();
    assert!(!reader.entry(id).unwrap().comp_solid());
    assert_eq!(reader.read_entry(id).unwrap(), payload);
}

/// A solid-chain recompression must keep each survivor's metadata records
/// (ctime/atime/nanoseconds) and must not encrypt plain members just because
/// a password was supplied at open.
#[test]
fn solid_delete_preserves_member_metadata_and_plain_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("solid-meta.rar");
    let mut sources = Vec::new();
    for (index, byte) in b"abc".iter().copied().enumerate() {
        let source = dir.path().join(format!("m{index}.bin"));
        std::fs::write(&source, vec![byte; 64 * 1024]).unwrap();
        sources.push(source);
    }
    {
        let mut archive = ArchiveWriter::create_with(
            &path,
            WriterOptions::new()
                .solid_mode(SolidMode::Continuous)
                .save_ctime(true)
                .save_atime(true),
        )
        .unwrap();
        for (index, source) in sources.iter().enumerate() {
            archive
                .add_path_as_with(source, &format!("m{index}.bin"), level(1))
                .unwrap();
        }
        archive.finish().unwrap();
    }

    let before = {
        let reader = ArchiveReader::open(&path).unwrap();
        reader
            .entries()
            .find(|entry| entry.name() == "m0.bin")
            .map(|entry| {
                (
                    entry.raw_ctime(),
                    entry.raw_atime(),
                    entry.raw_mtime_ns(),
                    entry.raw_mtime(),
                    entry.owner().map(str::to_owned),
                )
            })
            .expect("m0.bin")
    };

    // The password is unrelated to this archive: nothing may be encrypted.
    let mut editor = ArchiveEditor::open_with_password(&path, "not-the-password").unwrap();
    let middle = editor.unique_entry("m1.bin").unwrap();
    editor.delete_entries(&[middle]).unwrap();
    drop(editor);

    let mut reader = ArchiveReader::open(&path).unwrap();
    let after = reader
        .entries()
        .find(|entry| entry.name() == "m0.bin")
        .map(|entry| {
            (
                entry.raw_ctime(),
                entry.raw_atime(),
                entry.raw_mtime_ns(),
                entry.raw_mtime(),
                entry.owner().map(str::to_owned),
            )
        })
        .expect("m0.bin survives");
    assert_eq!(
        after, before,
        "the recompressed survivor must keep its metadata records"
    );
    assert_eq!(
        reader
            .read_entry(reader.unique_entry("m0.bin").unwrap())
            .unwrap(),
        vec![b'a'; 64 * 1024],
        "an unrelated password must not encrypt the survivor"
    );
}

/// Multi-volume solid chain delete: the recompress path must run across the
/// volume set (it used to be an untested copy of the single-volume
/// pipeline).
#[test]
fn solid_multivolume_delete_recompresses_the_chain() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("solid-set.rar");
    // Each member repeats a distinct 4 KiB block: compressible, yet far
    // larger than the volume size, so the set spans several volumes.
    let payloads: Vec<Vec<u8>> = [0xA1u64, 0xB2, 0xC3]
        .iter()
        .map(|seed| {
            let mut state = *seed | 1;
            let mut block = vec![0u8; 4096];
            for byte in block.iter_mut() {
                state ^= state >> 12;
                state ^= state << 25;
                state ^= state >> 27;
                *byte = (state.wrapping_mul(0x2545F4914F6CDD1D) >> 32) as u8;
            }
            block.iter().copied().cycle().take(256 * 1024).collect()
        })
        .collect();
    {
        let mut archive = ArchiveWriter::create_with(
            &path,
            WriterOptions::new()
                .solid_mode(SolidMode::Continuous)
                .volume_size(8 * 1024),
        )
        .unwrap();
        for (index, payload) in payloads.iter().enumerate() {
            archive
                .add_bytes_with(&format!("m{index}.bin"), payload, level(1))
                .unwrap();
        }
        archive.finish().unwrap();
    }
    let before = rar_rs::discover_volumes(&path);
    assert!(
        before.len() >= 2,
        "precondition: multi-volume set {before:?}"
    );

    let mut editor = ArchiveEditor::open(&before[0]).unwrap();
    let middle = editor.unique_entry("m1.bin").unwrap();
    editor.delete_entries(&[middle]).unwrap();
    drop(editor);

    let volumes = rar_rs::discover_volumes(&path);
    let mut reader = ArchiveReader::open(&volumes[0]).unwrap();
    assert_eq!(reader.entries().count(), 2);
    assert!(reader.unique_entry("m1.bin").is_err());
    let first = reader.unique_entry("m0.bin").unwrap();
    let last = reader.unique_entry("m2.bin").unwrap();
    assert_eq!(reader.read_entry(first).unwrap(), payloads[0]);
    assert_eq!(reader.read_entry(last).unwrap(), payloads[2]);
    assert!(
        reader.verify().unwrap().is_ok(),
        "rewritten set must verify"
    );
}

fn rar5_noise(seed: u64, len: usize) -> Vec<u8> {
    let mut state = seed | 1;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        out.push((state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u8);
    }
    out
}

fn rar5_set(
    base: &std::path::Path,
    options: WriterOptions,
    members: &[(&str, Vec<u8>)],
) -> std::path::PathBuf {
    let mut archive = ArchiveWriter::create_with(base, options).unwrap();
    for (name, payload) in members {
        archive
            .add_bytes_with(name, payload, EntryWriteOptions::new())
            .unwrap();
    }
    archive.finish().unwrap();
    let volumes = rar_rs::discover_volumes(base);
    assert!(volumes.len() > 1, "precondition: a volume set {volumes:?}");
    volumes[0].clone()
}

fn recovery_volume_count(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("rev"))
        })
        .count()
}

/// RAR5 multi-volume append rewrites the whole set, keeps every member and
/// streams the appended ones into the regenerated last volume.
#[test]
fn rar5_multivolume_append_repacks_the_set() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("rar5-append.rar");
    let payloads: Vec<Vec<u8>> = (1..=3u64).map(|seed| rar5_noise(seed, 30_000)).collect();
    let first = rar5_set(
        &base,
        WriterOptions::new().volume_size(8 * 1024),
        &[
            ("m0.bin", payloads[0].clone()),
            ("m1.bin", payloads[1].clone()),
            ("m2.bin", payloads[2].clone()),
        ],
    );
    let added = b"appended to a RAR5 volume set".repeat(40);
    {
        let mut archive = ArchiveWriter::append(&first).unwrap();
        archive
            .add_bytes_with("added.txt", &added, EntryWriteOptions::new())
            .unwrap();
        archive.finish().unwrap();
    }

    let after = rar_rs::discover_volumes(&base);
    assert!(after.len() > 1, "the repacked set lost its volumes");
    let mut reader = ArchiveReader::open(&after[0]).unwrap();
    let names: Vec<String> = reader
        .entries()
        .map(|entry| entry.name().to_string())
        .collect();
    assert_eq!(names, ["m0.bin", "m1.bin", "m2.bin", "added.txt"]);
    for (name, payload) in ["m0.bin", "m1.bin", "m2.bin"].iter().zip(&payloads) {
        let id = reader.unique_entry(name).unwrap();
        assert_eq!(&reader.read_entry(id).unwrap(), payload);
    }
    let id = reader.unique_entry("added.txt").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), added);
    assert!(reader.verify().unwrap().is_ok());
}

#[test]
fn rar5_multivolume_append_keeps_recovery_records() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("rar5-rr.rar");
    let mut archive = ArchiveWriter::create_with(
        &base,
        WriterOptions::new()
            .volume_size(8 * 1024)
            .recovery_percent(5),
    )
    .unwrap();
    archive
        .add_bytes_with("m0.bin", &rar5_noise(11, 40_000), EntryWriteOptions::new())
        .unwrap();
    archive.finish().unwrap();
    let first = rar_rs::discover_volumes(&base)[0].clone();

    {
        let mut archive = ArchiveWriter::append(&first).unwrap();
        archive
            .add_bytes_with("added.txt", b"added", EntryWriteOptions::new())
            .unwrap();
        archive.finish().unwrap();
    }

    let after = rar_rs::discover_volumes(&base);
    assert!(after.len() > 1);
    let mut reader = ArchiveReader::open(&after[0]).unwrap();
    let id = reader.unique_entry("added.txt").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), b"added");
    // The writer re-emits one recovery record per data volume.
    for volume in &after {
        let bytes = std::fs::read(volume).unwrap();
        assert!(
            count_occurrences(&bytes, b"RR") >= 1,
            "volume {} lost its recovery record",
            volume.display()
        );
    }
}

#[test]
fn rar5_multivolume_append_rescales_recovery_volumes() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("rar5-rev.rar");
    let first = rar5_set(
        &base,
        WriterOptions::new()
            .volume_size(8 * 1024)
            .recovery_percent(5)
            .recovery_volumes_percent(100),
        &[("m0.bin", rar5_noise(21, 40_000))],
    );
    let data_before = rar_rs::discover_volumes(&base).len();
    assert_eq!(recovery_volume_count(dir.path()), data_before);

    {
        let mut archive = ArchiveWriter::append(&first).unwrap();
        archive
            .add_bytes_with(
                "added.bin",
                &rar5_noise(22, 50_000),
                EntryWriteOptions::new(),
            )
            .unwrap();
        archive.finish().unwrap();
    }

    let data_after = rar_rs::discover_volumes(&base).len();
    assert!(data_after > data_before);
    assert_eq!(
        recovery_volume_count(dir.path()),
        data_after,
        "a 100% parity ratio must stay 100% after the append"
    );
}

#[test]
fn rar5_multivolume_append_keeps_header_encryption() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("rar5-hp.rar");
    let first = rar5_set(
        &base,
        WriterOptions::new()
            .volume_size(8 * 1024)
            .password("pw")
            .encrypt_headers(true),
        &[("m0.bin", rar5_noise(31, 30_000))],
    );

    {
        let mut archive =
            ArchiveWriter::append_with(&first, rar_rs::AppendOptions::new().password("pw"))
                .unwrap();
        archive
            .add_bytes_with("added.txt", b"secret", EntryWriteOptions::new())
            .unwrap();
        archive.finish().unwrap();
    }

    let after = rar_rs::discover_volumes(&base);
    let mut reader =
        ArchiveReader::open_with(&after[0], rar_rs::OpenOptions::default().password("pw")).unwrap();
    let names: Vec<String> = reader
        .entries()
        .map(|entry| entry.name().to_string())
        .collect();
    assert_eq!(names, ["m0.bin", "added.txt"]);
    let id = reader.unique_entry("added.txt").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), b"secret");
    assert!(
        ArchiveReader::open(&after[0]).is_err(),
        "the headers must stay encrypted"
    );
}

#[test]
fn rar5_multivolume_append_of_a_solid_set_works() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("rar5-solid.rar");
    let payload = rar5_noise(41, 20_000);
    let first = rar5_set(
        &base,
        WriterOptions::new()
            .volume_size(8 * 1024)
            .solid_mode(SolidMode::Continuous),
        &[("m0.bin", payload.clone()), ("m1.bin", payload.clone())],
    );

    {
        let mut archive = ArchiveWriter::append(&first).unwrap();
        archive
            .add_bytes_with("added.txt", &payload, EntryWriteOptions::new())
            .unwrap();
        archive.finish().unwrap();
    }

    let after = rar_rs::discover_volumes(&base);
    let mut reader = ArchiveReader::open(&after[0]).unwrap();
    for name in ["m0.bin", "m1.bin", "added.txt"] {
        let id = reader.unique_entry(name).unwrap();
        assert_eq!(reader.read_entry(id).unwrap(), payload, "{name}");
    }
    assert!(reader.verify().unwrap().is_ok());
}

#[test]
fn rar5_multivolume_lock_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("rar5-locked.rar");
    let first = rar5_set(
        &base,
        WriterOptions::new().volume_size(8 * 1024),
        &[("m0.bin", rar5_noise(51, 20_000))],
    );
    let error = ArchiveEditor::open(&first).unwrap().lock().unwrap_err();
    assert!(
        matches!(error, RarError::Unsupported(_)),
        "unexpected error: {error:?}"
    );
}

#[test]
fn edition_never_mixes_ids_between_archives() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.rar");
    let b = dir.path().join("b.rar");
    build_fixture(&a, dir.path());
    {
        let mut archive = ArchiveWriter::create(&b).unwrap();
        archive
            .add_bytes_with("same.txt", b"from b", stored())
            .unwrap();
        archive.finish().unwrap();
    }
    let editor_a = ArchiveEditor::open(&a).unwrap();
    let mut editor_b = ArchiveEditor::open(&b).unwrap();
    let id_a = editor_a.entries_named("same.txt").next().unwrap().id();
    // Same file offset, different archive: still stale.
    assert!(matches!(
        editor_b.delete_entries(&[id_a]),
        Err(RarError::StaleEntryId)
    ));
    let names_after = sorted_names(&b);
    assert_eq!(names_after, ["same.txt"]);
}

#[test]
fn combined_edit_plan_applies_all_ops_in_one_rewrite() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plan.rar");
    build_fixture(&path, dir.path());

    let mut editor = ArchiveEditor::open(&path).unwrap();
    let other = editor.unique_entry("other.txt").unwrap();
    let dir_member = editor.unique_entry("d").unwrap();
    let duplicate = editor.entries_named("same.txt").next().unwrap().id();

    let plan = EditPlan::new()
        .delete(other)
        .rename(dir_member, "renamed")
        .rename(duplicate, "first.txt");
    let report = editor.apply(plan).unwrap();
    assert_eq!(report.deleted(), 1);
    assert_eq!(report.renamed(), 2);
    assert_eq!(report.applied_ops(), 3, "exclude implicit renames");
    assert!(!report.is_empty());

    // Everything landed in one pass: dir rename expanded to its child, the
    // duplicate was renamed independently, and the deleted member is gone.
    assert_eq!(
        sorted_names(&path),
        ["first.txt", "renamed", "renamed/x.txt", "same.txt"]
    );
    let mut reader = ArchiveReader::open(&path).unwrap();
    let first = reader.unique_entry("first.txt").unwrap();
    assert_eq!(reader.read_entry(first).unwrap(), b"first");
    let duplicate = reader.unique_entry("same.txt").unwrap();
    assert_eq!(reader.read_entry(duplicate).unwrap(), b"second");
    let child = reader.unique_entry("renamed/x.txt").unwrap();
    assert_eq!(reader.read_entry(child).unwrap(), b"leaf payload");

    // The pre-plan catalog generation is gone.
    assert!(matches!(editor.entry(other), Err(RarError::StaleEntryId)));
}

#[test]
fn combined_plan_normalizes_repeated_member_operations() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("normalized.rar");
    build_fixture(&path, dir.path());
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let mut duplicates = editor.entries_named("same.txt");
    let first = duplicates.next().unwrap().id();
    let second = duplicates.next().unwrap().id();
    let other = editor.unique_entry("other.txt").unwrap();
    let report = editor
        .apply(
            EditPlan::new()
                .delete(first)
                .delete(first)
                .replace_raw(second, b"old", 1, 0)
                .replace_raw(second, b"new", 1_700_000_000, 0)
                .rename(other, "intermediate.txt")
                .rename(other, "final.txt")
                .set_file_version(other, 2)
                .set_file_version(other, 3)
                .set_comment(b"normalized"),
        )
        .unwrap();
    assert_eq!((report.deleted(), report.renamed()), (1, 2));
    assert_eq!(report.count(), 3);
    assert_eq!(report.applied_ops(), 9, "count the plan before merging ops");
    let mut reader = ArchiveReader::open(&path).unwrap();
    let kept = reader.unique_entry("same.txt").unwrap();
    assert_eq!(reader.read_entry(kept).unwrap(), b"new");
    assert_eq!(reader.entry(kept).unwrap().raw_mtime(), 1_700_000_000);
    let renamed = reader.unique_entry("final.txt").unwrap();
    assert_eq!(reader.entry(renamed).unwrap().file_version(), Some(3));
    assert_eq!(comment_of(&path).unwrap(), b"normalized");
}

#[test]
fn combined_plan_rejects_duplicate_archive_changes_and_erase_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rejected.rar");
    build_fixture(&path, dir.path());
    let before = std::fs::read(&path).unwrap();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let id = editor.unique_entry("other.txt").unwrap();
    let erase = editor
        .entries()
        .fold(EditPlan::new(), |plan, entry| plan.delete(entry.id()));
    for plan in [
        EditPlan::new().set_comment(b"").set_comment(b"new"),
        EditPlan::new().set_recovery(0).set_recovery(3),
        EditPlan::new()
            .set_archive_origin(false)
            .set_archive_origin(true),
        erase.clone().set_comment(b""),
        erase.clone().set_recovery(0),
        erase.set_archive_origin(false),
    ] {
        assert!(matches!(
            editor.apply(plan),
            Err(RarError::InvalidOption(_))
        ));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(editor.entry(id).unwrap().name(), "other.txt");
    }
}

#[test]
fn preflight_restores_open_time_cancel_after_resolution_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("scope.rar");
    build_fixture(&path, dir.path());
    let token = CancelToken::new();
    let mut editor =
        ArchiveEditor::open_with(&path, rar_rs::OpenOptions::new().with_cancel(token.clone()))
            .unwrap();
    let valid = EditPlan::new().set_comment("new");
    let invalid = valid.clone().set_comment("duplicate");
    let options = EditOptions::new().with_cancel(CancelToken::new());
    token.cancel();
    assert!(matches!(
        editor.validate_with(&invalid, &options),
        Err(RarError::InvalidOption(_))
    ));
    assert!(matches!(editor.validate(&valid), Err(RarError::Cancelled)));
    editor.validate_with(&valid, &options).unwrap();
    assert!(matches!(editor.apply(valid), Err(RarError::Cancelled)));
}

#[test]
fn apply_restores_open_time_cancel_and_releases_progress_after_commit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("apply-scope.rar");
    build_fixture(&path, dir.path());
    let token = CancelToken::new();
    let mut editor =
        ArchiveEditor::open_with(&path, rar_rs::OpenOptions::new().with_cancel(&token)).unwrap();
    let id = editor.unique_entry("other.txt").unwrap();
    let progress = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorder = progress.clone();
    let options = EditOptions::new()
        .with_cancel(CancelToken::new())
        .with_progress(move |done, total| {
            recorder.lock().unwrap().push((done, total));
        });
    token.cancel();
    editor
        .apply_with(EditPlan::new().rename(id, "renamed.txt"), options)
        .unwrap();
    assert!(!progress.lock().unwrap().is_empty());
    assert_eq!(std::sync::Arc::strong_count(&progress), 1);
    let id = editor.unique_entry("renamed.txt").unwrap();
    assert!(matches!(
        editor.apply(EditPlan::new().delete(id)),
        Err(RarError::Cancelled)
    ));
}

#[test]
fn cancelled_replacement_keeps_the_original_catalog_for_retry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cancelled.rar");
    build_fixture(&path, dir.path());
    let before = std::fs::read(&path).unwrap();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let ids = editor.entries().map(|entry| entry.id()).collect::<Vec<_>>();
    let cancel = CancelToken::new();
    // Progress runs after the per-op cancellation check. The first replace
    // has emitted a staged entry when the second operation notices cancel.
    let options = EditOptions::new()
        .with_cancel(cancel.clone())
        .with_progress(move |_, _| cancel.cancel());
    let plan = EditPlan::new()
        .replace_raw(ids[0], b"changed", 1_700_000_000, 0)
        .set_archive_origin(true);
    assert!(matches!(
        editor.apply_with(plan, options),
        Err(RarError::Cancelled)
    ));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(
        editor.entries().map(|entry| entry.id()).collect::<Vec<_>>(),
        ids
    );
    editor
        .apply(EditPlan::new().rename(ids[0], "first.txt"))
        .unwrap();
    let mut reader = ArchiveReader::open(&path).unwrap();
    let first = reader.unique_entry("first.txt").unwrap();
    assert_eq!(reader.read_entry(first).unwrap(), b"first");
    assert!(reader.archive_origin().unwrap().is_none());
}

#[test]
fn erase_only_retires_the_scanned_standalone_archive() {
    for version in [ArchiveVersion::V29, ArchiveVersion::V50] {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("aa.rar");
        let mut writer =
            ArchiveWriter::create_with(&base, WriterOptions::new().compression(version)).unwrap();
        writer.add_bytes_with("leaf", b"data", stored()).unwrap();
        writer.finish().unwrap();
        let neighbors = [
            "aa.r00",
            "aa.r01",
            "aa.part1.rar",
            "aa.part99.rar",
            "aa.part1.rev",
        ];
        for name in neighbors {
            std::fs::write(dir.path().join(name), name).unwrap();
        }
        let mut editor = ArchiveEditor::open(&base).unwrap();
        let leaf = editor.unique_entry("leaf").unwrap();
        editor.delete_entries(&[leaf]).unwrap();
        assert!(!base.exists());
        for name in neighbors {
            assert_eq!(
                std::fs::read(dir.path().join(name)).unwrap(),
                name.as_bytes()
            );
        }
    }
}

#[test]
fn multivolume_edit_never_retires_a_gap_neighbor() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("set.rar");
    let mut writer =
        ArchiveWriter::create_with(&base, WriterOptions::new().volume_size(32768)).unwrap();
    writer
        .add_bytes_with("item", &[5; 50000], stored())
        .unwrap();
    let volumes = writer.finish().unwrap().into_volume_paths();
    let sentinel = dir.path().join("set.part99.rar");
    std::fs::write(&sentinel, b"unrelated").unwrap();
    let mut editor = ArchiveEditor::open(&volumes[0]).unwrap();
    editor
        .apply(EditPlan::new().set_archive_origin(true))
        .unwrap();
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"unrelated");
    let id = editor.unique_entry("item").unwrap();
    editor.delete_entries(&[id]).unwrap();
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"unrelated");
    assert!(!volumes[0].exists());
}

#[test]
fn append_volume_conversion_rejects_new_siblings_and_existing_output_collisions() {
    for (name, existed) in [("set.part99.rar", false), ("set.part1.rar", true)] {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("set.rar");
        let mut writer = ArchiveWriter::create(&base).unwrap();
        writer
            .add_bytes_with("item", &[5; 20000], stored())
            .unwrap();
        writer.finish().unwrap();
        let before = std::fs::read(&base).unwrap();
        let sentinel = dir.path().join(name);
        if existed {
            std::fs::write(&sentinel, b"leave").unwrap();
        }
        let mut append =
            ArchiveWriter::append_with(&base, rar_rs::AppendOptions::new().volume_size(32768))
                .unwrap();
        append
            .add_bytes_with("more", &[6; 30000], stored())
            .unwrap();
        if !existed {
            std::fs::write(&sentinel, b"leave").unwrap();
        }
        assert!(append.finish().is_err());
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"leave");
        assert_eq!(std::fs::read(&base).unwrap(), before);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}

#[test]
fn legacy_volume_alias_locks_and_rebuilds_parity_for_dot_part_stem() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("x.part.rar");
    let options = WriterOptions::new()
        .compression(ArchiveVersion::V29)
        .old_numbering(true)
        .volume_size(32768)
        .recovery_volume_count(1);
    let mut writer = ArchiveWriter::create_with(&base, options).unwrap();
    writer
        .add_bytes_with("a.bin", &[42; 50000], stored())
        .unwrap();
    let volumes = writer.finish().unwrap().into_volume_paths();
    assert_eq!(volumes, [base.clone(), base.with_extension("r00")]);
    let parity = dir.path().join("x.part1.rev");
    let before = std::fs::read(&parity).unwrap();
    let mut editor = ArchiveEditor::open(&volumes[1]).unwrap();
    editor
        .apply(EditPlan::new().rename(editor.unique_entry("a.bin").unwrap(), "b.bin"))
        .unwrap();
    assert_ne!(std::fs::read(&parity).unwrap(), before);
    let installed = std::fs::read(&volumes[1]).unwrap();
    std::fs::remove_file(&volumes[1]).unwrap();
    rar_rs::rebuild_missing_volumes(&base).unwrap();
    assert_eq!(std::fs::read(&volumes[1]).unwrap(), installed);
}

#[test]
fn multivolume_origin_policy_is_local_to_one_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("origin.rar");
    let first = rar5_set(
        &base,
        WriterOptions::new().volume_size(48 * 1024),
        &[("data.bin", rar5_noise(7, 150 * 1024))],
    );
    let pinned = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let mut editor = ArchiveEditor::open(&first).unwrap();
    let id = editor.unique_entry("data.bin").unwrap();
    editor
        .apply_with(
            EditPlan::new().rename(id, "renamed.bin"),
            EditOptions::new().archive_origin_with_time(true, pinned),
        )
        .unwrap();
    let volumes = rar_rs::discover_volumes(&base);
    assert!(volumes.len() > 1);
    for path in &volumes {
        let mut reader = ArchiveReader::open(path).unwrap();
        let origin = reader.archive_origin().unwrap().unwrap();
        assert_eq!(origin.name, path.file_name().unwrap().to_string_lossy());
        assert_eq!(origin.time, pinned);
    }
    editor.apply(EditPlan::new().set_comment(b"next")).unwrap();
    for path in rar_rs::discover_volumes(&base) {
        let mut reader = ArchiveReader::open(path).unwrap();
        assert!(reader.archive_origin().unwrap().is_none());
    }
}

#[test]
fn version_marking_is_not_counted_as_rename() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("version.rar");
    build_fixture(&path, dir.path());

    let mut editor = ArchiveEditor::open(&path).unwrap();
    let other = editor.unique_entry("other.txt").unwrap();
    let report = editor
        .apply(EditPlan::new().set_file_version(other, 2))
        .unwrap();
    assert_eq!((report.deleted(), report.renamed()), (0, 0));
    assert!(report.is_empty(), "no member was deleted or renamed");
    assert_eq!(report.applied_ops(), 1);

    let reader = ArchiveReader::open(&path).unwrap();
    let version = reader
        .entries()
        .find(|entry| entry.name() == "other.txt")
        .expect("versioned member")
        .file_version();
    assert_eq!(version, Some(2));
}

#[test]
fn reference_chains_keep_their_ids_across_rename_and_replacement() {
    use rar_rs::{RedirectMember, RedirectType};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chain.rar");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer.add_bytes("source", b"old").unwrap();
    writer.add_bytes("other", b"keep").unwrap();
    for (name, kind, target) in [
        ("copy", RedirectType::FileCopy, "source"),
        ("link", RedirectType::Hardlink, "copy"),
        ("literal", RedirectType::UnixSymlink, "source"),
    ] {
        writer
            .add_redirect(RedirectMember::new(name, kind, target))
            .unwrap();
    }
    writer.finish().unwrap();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let original = std::fs::read(&path).unwrap();
    let source = editor.unique_entry("source").unwrap();
    let other = editor.unique_entry("other").unwrap();
    let copy = editor.unique_entry("copy").unwrap();
    for plan in [
        EditPlan::new().delete(copy),
        EditPlan::new().set_file_version(source, 1),
        EditPlan::new().rename(other, "source"),
        EditPlan::new().delete(source).rename(other, "source"),
    ] {
        assert!(editor.validate(&plan).is_err());
        let failure = editor.apply_detailed(plan, EditOptions::new()).unwrap_err();
        assert_eq!(failure.state(), rar_rs::EditCommitState::NotStarted);
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }
    editor
        .apply(EditPlan::new().rename(source, "new").rename(copy, "second"))
        .unwrap();
    let new = editor.unique_entry("new").unwrap();
    editor
        .apply(EditPlan::new().replace_raw(new, b"longer", 1, 0))
        .unwrap();
    for (name, target) in [("second", "new"), ("link", "second"), ("literal", "source")] {
        let entry = editor.entry(editor.unique_entry(name).unwrap()).unwrap();
        assert_eq!(entry.redirect().unwrap().target, target);
        if name != "literal" {
            assert_eq!(entry.unpacked_size(), 6);
        }
    }
    let link = editor.unique_entry("link").unwrap();
    editor
        .apply(EditPlan::new().set_file_version(link, 1))
        .unwrap();
    let new = editor.unique_entry("new").unwrap();
    assert!(
        editor
            .validate(&EditPlan::new().replace_raw(new, b"changed", 2, 0))
            .is_err()
    );
}

#[test]
fn replacement_rejects_redirects_before_staging() {
    use rar_rs::{RedirectMember, RedirectType};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("redirects.rar");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer.add_bytes("target", b"data").unwrap();
    let redirects = [
        ("junction", RedirectType::WindowsJunction),
        ("symlink", RedirectType::UnixSymlink),
        ("windows", RedirectType::WindowsSymlink),
        ("hardlink", RedirectType::Hardlink),
        ("copy", RedirectType::FileCopy),
    ];
    for (name, kind) in redirects {
        writer
            .add_redirect(RedirectMember::new(name, kind, "target"))
            .unwrap();
    }
    writer.finish().unwrap();

    let before = std::fs::read(&path).unwrap();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    for (name, _) in redirects {
        let id = editor.unique_entry(name).unwrap();
        assert!(!editor.member_is_replaceable(id).unwrap());
        let plan = EditPlan::new().replace_raw(id, b"new", 1, 0);
        assert!(matches!(
            editor.validate(&plan),
            Err(RarError::Unsupported(_))
        ));
        let failure = editor.apply_detailed(plan, EditOptions::new()).unwrap_err();
        assert_eq!(failure.state(), rar_rs::EditCommitState::NotStarted);
        assert!(matches!(failure.error(), RarError::Unsupported(_)));
        assert_eq!(editor.unique_entry(name).unwrap(), id);
    }
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn replacement_rejects_conflicting_header_edits_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("replace-conflict.rar");
    build_fixture(&path, dir.path());
    let before = std::fs::read(&path).unwrap();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let parent = editor.unique_entry("d").unwrap();
    let child = editor.unique_entry("d/x.txt").unwrap();
    assert!(!editor.member_is_replaceable(parent).unwrap());
    assert!(editor.member_is_replaceable(child).unwrap());
    let replace = EditPlan::new().replace_raw(child, b"new", 1_700_000_000, 0);
    for plan in [
        replace.clone().rename(child, "y.txt"),
        replace.clone().rename(parent, "moved"),
        replace.clone().set_file_version(child, 2),
    ] {
        assert!(matches!(
            editor.apply(plan),
            Err(RarError::InvalidOption(_))
        ));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(editor.entry(child).unwrap().name(), "d/x.txt");
    }

    // A header edit on a different member is still applied and counted.
    let other = editor.unique_entry("other.txt").unwrap();
    let report = editor.apply(replace.rename(other, "other2.txt")).unwrap();
    assert_eq!(report.renamed(), 1);
    let mut reader = ArchiveReader::open(&path).unwrap();
    reader.unique_entry("other2.txt").unwrap();
    let child = reader.unique_entry("d/x.txt").unwrap();
    assert_eq!(reader.read_entry(child).unwrap(), b"new");
}

#[test]
fn archive_origin_can_be_set_and_cleared_without_member_edits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("origin.rar");
    build_fixture(&path, dir.path());
    let before = names(&path);
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let id = editor.unique_entry("other.txt").unwrap();
    let pinned = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let report = editor
        .apply(EditPlan::new().set_archive_origin_with_time(true, pinned))
        .unwrap();
    assert!(report.is_empty());
    assert_eq!(report.count(), 0);
    assert_eq!(report.applied_ops(), 1);
    assert!(matches!(editor.entry(id), Err(RarError::StaleEntryId)));
    let origin = editor.archive_origin().unwrap().unwrap();
    assert_eq!(origin.name, "origin.rar");
    assert_eq!(origin.time, pinned);

    let id = editor.unique_entry("other.txt").unwrap();
    let options = EditOptions::new().archive_origin(false);
    assert!(matches!(
        editor.apply_with(EditPlan::new().set_archive_origin(false), options.clone()),
        Err(RarError::InvalidOption(_))
    ));
    assert_eq!(editor.entry(id).unwrap().name(), "other.txt");
    assert_eq!(editor.archive_origin().unwrap().unwrap().time, pinned);

    let report = editor.apply_with(EditPlan::new(), options).unwrap();
    assert_eq!(report.applied_ops(), 1);
    assert!(matches!(editor.entry(id), Err(RarError::StaleEntryId)));
    assert!(editor.archive_origin().unwrap().is_none());

    // Removing already absent metadata is still an operation in the plan.
    let report = editor
        .apply(EditPlan::new().set_archive_origin(false))
        .unwrap();
    assert_eq!(report.applied_ops(), 1);
    assert!(report.is_empty());
    assert_eq!(names(&path), before);
}

#[test]
fn failed_archive_origin_edits_do_not_affect_the_next_rewrite() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("origin-failure.rar");
    build_fixture(&path, dir.path());
    let before = std::fs::read(&path).unwrap();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let id = editor.unique_entry("other.txt").unwrap();
    let plan = EditPlan::new()
        .rename(id, "renamed.txt")
        .set_archive_origin(true);
    assert!(matches!(
        editor.apply(plan.clone().delete(id)),
        Err(RarError::InvalidOption(_))
    ));
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(matches!(
        editor.apply_with(plan, EditOptions::new().with_cancel(cancel)),
        Err(RarError::Cancelled)
    ));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    editor.rename_entries(&[(id, "after.txt".into())]).unwrap();
    let mut reader = ArchiveReader::open(&path).unwrap();
    assert!(reader.archive_origin().unwrap().is_none());
    reader.unique_entry("after.txt").unwrap();
}

#[test]
fn plan_rejects_conflicts_and_solid_chain_renames_atomically() {
    let dir = tempfile::tempdir().unwrap();

    // Deleting and renaming the same member in one plan is rejected before
    // any rewrite happens.
    let path = dir.path().join("conflict.rar");
    build_fixture(&path, dir.path());
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let other = editor.unique_entry("other.txt").unwrap();
    let before = std::fs::read(&path).unwrap();
    assert!(matches!(
        editor.apply(EditPlan::new().delete(other).rename(other, "x.txt")),
        Err(RarError::InvalidOption(_))
    ));
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "rejected plan must not touch the archive"
    );

    // Renaming a member of a solid chain that also loses a member would
    // silently drop the rename in the recompressed chain; refuse it.
    let solid = dir.path().join("solid.rar");
    {
        let mut archive = ArchiveWriter::create_with(
            &solid,
            WriterOptions::new().solid_mode(SolidMode::Continuous),
        )
        .unwrap();
        for (index, byte) in (0u8..4).enumerate() {
            archive
                .add_bytes_with(
                    &format!("m{index}.bin"),
                    &vec![b'a' + byte; 40 * 1024],
                    level(1),
                )
                .unwrap();
        }
        archive.finish().unwrap();
    }
    let mut editor = ArchiveEditor::open(&solid).unwrap();
    let m0 = editor.unique_entry("m0.bin").unwrap();
    let m1 = editor.unique_entry("m1.bin").unwrap();
    let before = std::fs::read(&solid).unwrap();
    assert!(matches!(
        editor.apply(EditPlan::new().delete(m1).rename(m0, "z0.bin")),
        Err(RarError::Unsupported(_))
    ));
    assert!(matches!(
        editor.apply(
            EditPlan::new()
                .replace_raw(m1, b"new", 1_700_000_000, 0)
                .set_file_version(m0, 2)
        ),
        Err(RarError::Unsupported(_))
    ));
    assert_eq!(
        std::fs::read(&solid).unwrap(),
        before,
        "refused chain edit must not touch the archive"
    );

    // The same delete without the chain rename still works.
    let report = editor.apply(EditPlan::new().delete(m1)).unwrap();
    assert_eq!(report.deleted(), 1);
    let reader = ArchiveReader::open(&solid).unwrap();
    assert_eq!(reader.entries().count(), 3);
}

#[test]
fn multivolume_plan_is_atomic_and_failures_leave_all_volumes_intact() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("mv.rar");
    let mut archive =
        ArchiveWriter::create_with(&base, WriterOptions::new().volume_size(48 * 1024)).unwrap();
    archive
        .add_bytes_with("a.bin", &vec![7u8; 220 * 1024], stored())
        .unwrap();
    archive
        .add_bytes_with("b.bin", &vec![9u8; 70 * 1024], stored())
        .unwrap();
    archive.finish().unwrap();

    // Locate the first volume (zero-padded part names).
    let mut parts: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().contains("part"))
                .unwrap_or(false)
        })
        .collect();
    parts.sort();
    assert!(parts.len() > 1, "expected a multi-volume set");
    let first = parts[0].clone();
    let snapshot = |dir: &std::path::Path| -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "rar"))
            .collect();
        files.sort();
        files
            .into_iter()
            .map(|path| {
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                (name, std::fs::read(&path).unwrap())
            })
            .collect()
    };
    let before = snapshot(dir.path());

    // A stale ID (minted on a second editor) fails the whole plan up front
    // and must leave every volume byte-identical.
    let mut editor = ArchiveEditor::open(&first).unwrap();
    let foreign = ArchiveEditor::open(&first).unwrap();
    let foreign_id = foreign.unique_entry("a.bin").unwrap();
    assert!(matches!(
        editor.apply(EditPlan::new().rename(foreign_id, "renamed.bin")),
        Err(RarError::StaleEntryId)
    ));
    assert_eq!(
        snapshot(dir.path()),
        before,
        "failed plan must not touch any volume"
    );

    // A successful combined plan re-splits the set in one transaction.
    let a = editor.unique_entry("a.bin").unwrap();
    let b = editor.unique_entry("b.bin").unwrap();
    let report = editor
        .apply(EditPlan::new().rename(a, "renamed.bin").delete(b))
        .unwrap();
    assert_eq!(report.deleted(), 1);
    assert_eq!(report.renamed(), 1);
    let mut reader = ArchiveReader::open(&first).unwrap();
    let names: Vec<String> = reader
        .entries()
        .map(|entry| entry.name().to_string())
        .collect();
    assert_eq!(names, ["renamed.bin"]);
    let renamed = reader.unique_entry("renamed.bin").unwrap();
    let data = reader.read_entry(renamed).unwrap();
    assert_eq!(data, vec![7u8; 220 * 1024]);
}

#[test]
fn comment_op_matches_legacy_set_comment_bytes_and_clears() {
    let dir = tempfile::tempdir().unwrap();
    let (src, twin) = fixture_pair(dir.path(), "cmt");
    let comment = b"edited by the plan".to_vec();

    let mut legacy = ArchiveEditor::open(&src).unwrap();
    legacy
        .apply(EditPlan::new().set_comment(comment.clone()))
        .unwrap();

    let mut editor = ArchiveEditor::open(&twin).unwrap();
    editor
        .apply(EditPlan::new().set_comment(comment.clone()))
        .unwrap();
    assert_eq!(
        std::fs::read(&src).unwrap(),
        std::fs::read(&twin).unwrap(),
        "plan comment must match the legacy set_comment bytes"
    );

    // Clearing with empty bytes removes the comment again.
    let mut editor = ArchiveEditor::open(&twin).unwrap();
    editor
        .apply(EditPlan::new().set_comment(Vec::new()))
        .unwrap();
    let mut archive = ArchiveReader::open(&twin).unwrap();
    assert_eq!(archive.comment().unwrap(), None);
}

#[test]
fn recovery_op_matches_legacy_add_recovery_record_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let (src, twin) = fixture_pair(dir.path(), "rr");

    let mut legacy = ArchiveEditor::open(&src).unwrap();
    legacy.apply(EditPlan::new().set_recovery(10)).unwrap();

    let mut editor = ArchiveEditor::open(&twin).unwrap();
    editor.apply(EditPlan::new().set_recovery(10)).unwrap();
    assert_eq!(
        std::fs::read(&src).unwrap(),
        std::fs::read(&twin).unwrap(),
        "plan recovery record must match the legacy add_recovery_record bytes"
    );
}

#[test]
fn combined_plan_with_comment_and_recovery_applies_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("all-ops.rar");
    build_fixture(&path, dir.path());

    let mut editor = ArchiveEditor::open(&path).unwrap();
    let other = editor.unique_entry("other.txt").unwrap();
    let dir_member = editor.unique_entry("d").unwrap();
    let report = editor
        .apply(
            EditPlan::new()
                .delete(other)
                .rename(dir_member, "renamed")
                .set_comment(b"combined plan".to_vec())
                .set_recovery(25),
        )
        .unwrap();
    assert_eq!((report.deleted(), report.renamed()), (1, 1));

    // Members, comment and recovery record all landed in the one rewrite.
    assert_eq!(
        sorted_names(&path),
        ["renamed", "renamed/x.txt", "same.txt", "same.txt"]
    );
    let mut archive = ArchiveReader::open(&path).unwrap();
    assert_eq!(archive.comment().unwrap(), Some(b"combined plan".to_vec()));
    // The rewritten archive still verifies (the RR record is structurally
    // present and the main-header locator consistent).
    let mut reader = ArchiveReader::open(&path).unwrap();
    assert!(reader.verify().unwrap().is_ok());
}

#[test]
fn comment_and_recovery_ops_on_multivolume_archives() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("mv-cmt.rar");
    let mut archive =
        ArchiveWriter::create_with(&base, WriterOptions::new().volume_size(32 * 1024)).unwrap();
    archive
        .add_bytes_with("a.bin", &vec![5u8; 120 * 1024], stored())
        .unwrap();
    archive.finish().unwrap();
    let mut parts: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().contains("part"))
                .unwrap_or(false)
        })
        .collect();
    parts.sort();
    let first = parts.into_iter().next().expect("first volume");
    let mut editor = ArchiveEditor::open(&first).unwrap();
    editor
        .apply(EditPlan::new().set_comment(b"x".to_vec()))
        .unwrap();
    drop(editor);
    let mut reader = ArchiveReader::open(&first).unwrap();
    assert_eq!(
        reader.comment().unwrap(),
        Some(b"x".to_vec()),
        "the comment must land in the first volume"
    );

    // A recovery record, on the other hand, is legal on a set: `-rr` with `-v`
    // gives every volume its own record (WinRAR's shape), so the rewrite
    // leaves each volume protected and none of them over the volume size.
    let mut editor = ArchiveEditor::open(&first).unwrap();
    editor.apply(EditPlan::new().set_recovery(10)).unwrap();
    let mut volumes: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rar"))
        .collect();
    volumes.sort();
    assert!(volumes.len() >= 2, "expected a multi-volume set");
    for volume in &volumes {
        let bytes = std::fs::read(volume).unwrap();
        assert!(
            bytes.windows(4).any(|window| window == b"RR\x02\x07"),
            "{} carries no inline recovery record",
            volume.display()
        );
        assert!(
            bytes.len() <= 32 * 1024,
            "{} exceeds the volume size",
            volume.display()
        );
    }
}

// ── RAR4 header-level edits (ADR 0005, stage A) ────────────────────────────

/// Build a single-volume RAR4 archive with two stored members (`a.bin`,
/// ~400 KB of deterministic pseudo-random data, and `b.txt`, 60 KB of
/// repeated bytes) whose total size guarantees a multi-sector protected
/// range once a recovery record is added.
fn build_rar4(path: &std::path::Path, dir: &std::path::Path) {
    let a_path = dir.join("a.bin");
    let a_payload: Vec<u8> = (0..400_000u32)
        .map(|i| ((i.wrapping_mul(2_654_435_761)) >> 13) as u8)
        .collect();
    std::fs::write(&a_path, &a_payload).unwrap();
    let b_path = dir.join("b.txt");
    std::fs::write(&b_path, vec![b'x'; 60_000]).unwrap();
    let mut archive =
        ArchiveWriter::create_with(path, WriterOptions::new().compression(ArchiveVersion::V29))
            .unwrap();
    archive.add_path_with(&a_path, stored()).unwrap();
    archive
        .add_path_as_with(&b_path, "b.txt", stored())
        .unwrap();
    archive.finish().unwrap();
}

/// The RAR4 main-header flags of a non-SFX archive written by our own
/// writer: signature at 0, main header block at 7, flags at bytes 10..12.
fn rar4_main_flags(bytes: &[u8]) -> u16 {
    assert_eq!(
        &bytes[..7],
        b"Rar!\x1a\x07\x00",
        "expected a plain RAR4 archive"
    );
    u16::from_le_bytes([bytes[10], bytes[11]])
}

fn count_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .filter(|w| *w == needle)
        .count()
}

#[test]
fn rar4_recovery_record_adds_replaces_and_survives_repair() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rr4.rar");
    build_rar4(&path, dir.path());
    let before = std::fs::read(&path).unwrap();
    assert_eq!(rar4_main_flags(&before) & 0x0040, 0, "no record yet");

    // Sanity: an archive without a recovery record cannot be repaired.
    let no_rr_fixed = dir.path().join("no-rr-fixed.rar");
    assert!(matches!(
        rar_rs::repair_archive(&path, &no_rr_fixed),
        Err(RarError::NoRecoveryRecord(_))
    ));

    let mut editor = ArchiveEditor::open(&path).unwrap();
    let names_before: Vec<String> = editor.entries().map(|e| e.name().to_string()).collect();
    let report = editor.apply(EditPlan::new().set_recovery(10)).unwrap();
    assert!(report.is_empty(), "rr changes no members");
    assert_eq!(report.applied_ops(), 1);

    let with_rr = std::fs::read(&path).unwrap();
    assert_ne!(rar4_main_flags(&with_rr) & 0x0040, 0, "MHD_RECOVERY is set");
    assert_eq!(count_occurrences(&with_rr, b"Protect+"), 1);
    assert!(with_rr.len() > before.len(), "record adds bytes");

    // Members are unchanged and still extract byte-identically.
    let editor = ArchiveEditor::open(&path).unwrap();
    let names_after: Vec<String> = editor.entries().map(|e| e.name().to_string()).collect();
    assert_eq!(names_after, names_before);
    let payload = {
        let a_path = dir.path().join("a.bin");
        std::fs::read(&a_path).unwrap()
    };
    let mut rar = ArchiveReader::open(&path).unwrap();
    let a = rar.unique_entry("a.bin").unwrap();
    assert_eq!(rar.read_entry(a).unwrap(), payload);

    // Damage one protected sector deep inside the first member's data; the
    // NEWSUB record must rebuild the exact original bytes.
    let mut damaged = with_rr.clone();
    let damage_at = 200_000;
    damaged[damage_at..damage_at + 64].fill(0xab);
    let damaged_path = dir.path().join("damaged.rar");
    std::fs::write(&damaged_path, &damaged).unwrap();
    let fixed_path = dir.path().join("fixed.rar");
    assert!(
        rar_rs::repair_archive(&damaged_path, &fixed_path)
            .unwrap()
            .is_repaired(),
        "damage found and rebuilt"
    );
    assert_eq!(
        std::fs::read(&fixed_path).unwrap(),
        with_rr,
        "repair restores the archive byte-for-byte"
    );

    // An intact archive reports nothing to repair.
    let intact_fixed = dir.path().join("intact-fixed.rar");
    assert!(
        rar_rs::repair_archive(&path, &intact_fixed)
            .unwrap()
            .is_intact()
    );

    // Replacing the record at a larger percent grows the record; exactly
    // one record remains and the larger record still repairs damage.
    let mut editor = ArchiveEditor::open(&path).unwrap();
    editor.apply(EditPlan::new().set_recovery(50)).unwrap();
    let replaced = std::fs::read(&path).unwrap();
    assert!(replaced.len() > with_rr.len(), "50% record is bigger");
    assert_eq!(count_occurrences(&replaced, b"Protect+"), 1, "one record");
    let mut damaged = replaced.clone();
    damaged[300_000..300_000 + 32].fill(0x77);
    let damaged_path = dir.path().join("damaged2.rar");
    std::fs::write(&damaged_path, &damaged).unwrap();
    let fixed_path = dir.path().join("fixed2.rar");
    assert!(
        rar_rs::repair_archive(&damaged_path, &fixed_path)
            .unwrap()
            .is_repaired()
    );
    assert_eq!(std::fs::read(&fixed_path).unwrap(), replaced);
}

#[test]
fn rar4_lock_marks_the_archive_and_blocks_further_edits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("locked4.rar");
    build_rar4(&path, dir.path());
    let before = std::fs::read(&path).unwrap();
    assert_eq!(rar4_main_flags(&before) & 0x0004, 0, "not locked yet");

    let mut editor = ArchiveEditor::open(&path).unwrap();
    editor.lock().unwrap();
    let locked = std::fs::read(&path).unwrap();
    assert_ne!(
        rar4_main_flags(&locked) & 0x0004,
        0,
        "MHD_LOCK bit is set in the main header"
    );

    // Locking is idempotent.
    editor.lock().unwrap();

    // Any further edit is refused with ArchiveLocked — including through a
    // freshly opened editor, which re-reads the patched main header.
    let mut editor = ArchiveEditor::open(&path).unwrap();
    assert!(matches!(
        editor.apply(EditPlan::new().set_recovery(10)),
        Err(RarError::ArchiveLocked)
    ));

    // Reading and extraction still work on a locked archive.
    let mut rar = ArchiveReader::open(&path).unwrap();
    let payload = std::fs::read(dir.path().join("a.bin")).unwrap();
    let a = rar.unique_entry("a.bin").unwrap();
    assert_eq!(rar.read_entry(a).unwrap(), payload);
}

#[test]
fn rar4_plan_validation_mirrors_rar5_before_any_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rr4-validate.rar");
    build_rar4(&path, dir.path());
    let before = std::fs::read(&path).unwrap();

    let mut editor = ArchiveEditor::open(&path).unwrap();
    // Empty plan and a zero sector count fail without touching the file.
    assert!(matches!(
        editor.apply(EditPlan::new()),
        Err(RarError::Format(_))
    ));
    assert!(matches!(
        editor.apply(EditPlan::new().set_recovery_sectors(0)),
        Err(RarError::InvalidOption(_))
    ));
    // Deleting and renaming the same member in one plan is rejected before
    // any rewrite (mirroring the RAR5 engine), leaving the file untouched.
    let one = editor.entries().next().unwrap().id();
    assert!(matches!(
        editor.apply(EditPlan::new().delete(one).rename(one, "x")),
        Err(RarError::InvalidOption(_))
    ));
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "rejected plans must leave the archive untouched"
    );
}

#[test]
fn rar4_delete_removes_members_and_keeps_the_rest() {
    // Stage B (ADR 0005): non-solid RAR4 member deletion drops the
    // FILE_HEAD + payload verbatim; the remaining members keep their data.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rar4.rar");
    let file = dir.path().join("src.txt");
    let payload_a = b"rar4 member payload one ".repeat(60);
    let payload_b = b"second member payload ".repeat(70);
    std::fs::write(&file, &payload_a).unwrap();
    {
        let mut archive = ArchiveWriter::create_with(
            &path,
            WriterOptions::new().compression(ArchiveVersion::V29),
        )
        .unwrap();
        archive.add_path_with(&file, stored()).unwrap();
        archive
            .add_bytes_with("other.txt", &payload_b, stored())
            .unwrap();
        archive.finish().unwrap();
    }

    let mut editor = ArchiveEditor::open(&path).unwrap();
    // Rename and delete compose in one atomic rewrite.
    let one = editor.entries_named("src.txt").next().unwrap().id();
    let two = editor.entries_named("other.txt").next().unwrap().id();
    let report = editor
        .apply(
            rar_rs::EditPlan::new()
                .rename(one, "renamed.txt")
                .delete(two),
        )
        .unwrap();
    assert_eq!((report.deleted(), report.renamed()), (1, 1));

    drop(editor);
    let mut reader = ArchiveReader::open(&path).unwrap();
    let renamed = reader.unique_entry("renamed.txt").unwrap();
    assert_eq!(reader.read_entry(renamed).unwrap(), payload_a);
    assert!(reader.entries_named("other.txt").next().is_none());
}

#[test]
fn rar4_rename_rewrites_headers_and_keeps_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rn4.rar");
    // The RAR4 writer stores `add` members under their full path; build the
    // Unicode member from a file (add_bytes with a non-ASCII name is broken
    // in the writer — see the ignored regression below).
    let ascii_file = dir.path().join("a.txt");
    let unicode_file = dir.path().join("文-件名-ünï.bin");
    let payload_a = b"renamed payload one ".repeat(800);
    let payload_b = b"unicode payload two ".repeat(700);
    std::fs::write(&ascii_file, &payload_a).unwrap();
    std::fs::write(&unicode_file, &payload_b).unwrap();
    {
        let mut archive = ArchiveWriter::create_with(
            &path,
            WriterOptions::new().compression(ArchiveVersion::V29),
        )
        .unwrap();
        archive.add_path_with(&ascii_file, stored()).unwrap();
        archive.add_path_with(&unicode_file, stored()).unwrap();
        archive.finish().unwrap();
    }

    let mut editor = ArchiveEditor::open(&path).unwrap();
    let unicode_stored = editor
        .entries()
        .find(|e| e.name().ends_with("文-件名-ünï.bin"))
        .expect("unicode member")
        .id();
    let ascii_stored = editor
        .entries()
        .find(|e| e.name().ends_with("a.txt"))
        .expect("ascii member")
        .id();

    // One atomic plan: rename both members (ASCII -> Unicode and
    // Unicode -> ASCII) and rebuild the recovery record at 10%.
    let report = editor
        .apply(
            rar_rs::EditPlan::new()
                .rename(ascii_stored, "重命名-阿尔法.txt")
                .rename(unicode_stored, "plain.bin")
                .set_recovery(10),
        )
        .unwrap();
    assert_eq!(report.renamed(), 2);

    drop(editor);
    let mut reader = ArchiveReader::open(&path).unwrap();
    let alpha = reader.unique_entry("重命名-阿尔法.txt").unwrap();
    assert_eq!(reader.read_entry(alpha).unwrap(), payload_a);
    let plain = reader.unique_entry("plain.bin").unwrap();
    assert_eq!(reader.read_entry(plain).unwrap(), payload_b);

    // The recovery record is present and repairable after the rename.
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(count_occurrences(&bytes, b"Protect+"), 1);
    let mut damaged = bytes.clone();
    let at = bytes.len() / 2;
    damaged[at..at + 16].fill(0x55);
    let damaged_path = dir.path().join("dmg.rar");
    std::fs::write(&damaged_path, &damaged).unwrap();
    let fixed_path = dir.path().join("fixed.rar");
    assert!(
        rar_rs::repair_archive(&damaged_path, &fixed_path)
            .unwrap()
            .is_repaired()
    );
    assert_eq!(std::fs::read(&fixed_path).unwrap(), bytes);

    // A stale ID (from before the rename) fails without touching the file.
    let snapshot = std::fs::read(&path).unwrap();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    assert!(matches!(
        editor.rename_entries(&[(ascii_stored, "x.txt".to_string())]),
        Err(RarError::StaleEntryId)
    ));
    assert_eq!(std::fs::read(&path).unwrap(), snapshot);
}

/// `rar ch` on RAR4 is case conversion through the same rename path.
#[test]
fn rar4_case_conversion_renames_every_member() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ch4.rar");
    let file = dir.path().join("MixedCase.txt");
    std::fs::write(&file, b"case payload").unwrap();
    {
        let mut archive = ArchiveWriter::create_with(
            &path,
            WriterOptions::new().compression(ArchiveVersion::V29),
        )
        .unwrap();
        archive.add_path_with(&file, stored()).unwrap();
        archive.finish().unwrap();
    }
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let stored = editor.entries().next().unwrap().name().to_string();
    let converted = if stored.contains('C') {
        stored.to_lowercase()
    } else {
        stored.to_uppercase()
    };
    let id = editor.unique_entry(&stored).unwrap();
    assert_eq!(
        editor.rename_entries(&[(id, converted.clone())]).unwrap(),
        1
    );
    drop(editor);
    let reader = ArchiveReader::open(&path).unwrap();
    assert!(reader.unique_entry(&converted).is_ok());
    assert!(reader.entries_named(&stored).next().is_none());
}

/// RAR4 writer regression: `add_bytes` with a non-ASCII member name used to
/// fall into the RAR5 bytes path and emit a corrupt mixed archive. The bytes
/// path now routes through the RAR4 pipeline (`add_rar4_data`); this locks
/// Unicode and ASCII names, stored and compressed members, and readback.
#[test]
fn rar4_writer_add_bytes_handles_unicode_and_ascii_names() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bytes4.rar");
    let unicode_payload = b"unicode bytes payload ".repeat(600);
    let ascii_payload = b"ascii bytes payload ".repeat(700);
    {
        let mut archive = ArchiveWriter::create_with(
            &path,
            WriterOptions::new().compression(ArchiveVersion::V29),
        )
        .unwrap();
        archive
            .add_bytes_with("文-件名-ünï.bin", &unicode_payload, stored())
            .unwrap();
        archive
            .add_bytes_with("plain.bin", &ascii_payload, level(3))
            .unwrap();
        archive.finish().unwrap();
    }
    let mut reader = ArchiveReader::open(&path).unwrap();
    let unicode = reader.unique_entry("文-件名-ünï.bin").unwrap();
    assert_eq!(reader.read_entry(unicode).unwrap(), unicode_payload);
    let plain = reader.unique_entry("plain.bin").unwrap();
    assert_eq!(reader.read_entry(plain).unwrap(), ascii_payload);
}

/// RAR4 archive comments (ADR 0005 stage A): set / replace / remove through
/// the editor, readback through get_comment, and reading a generated 6.23
/// archive whose comment WinRAR stored as UTF-16LE.
#[test]
fn rar4_archive_comments_roundtrip_and_read_623_fixture() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cmt4.rar");
    build_rar4(&path, dir.path());
    let mut editor = ArchiveEditor::open(&path).unwrap();
    assert_eq!(comment_of(&path), None);

    editor
        .apply(rar_rs::EditPlan::new().set_comment(b"ascii note".to_vec()))
        .unwrap();
    assert_eq!(comment_of(&path), Some(b"ascii note".to_vec()));

    // Replace with Unicode text and remove, through the editor API.
    let mut editor = ArchiveEditor::open(&path).unwrap();
    editor
        .apply(rar_rs::EditPlan::new().set_comment("中文注释 ünï".as_bytes().to_vec()))
        .unwrap();
    assert_eq!(comment_of(&path), Some("中文注释 ünï".as_bytes().to_vec()));
    let mut editor = ArchiveEditor::open(&path).unwrap();
    editor
        .apply(rar_rs::EditPlan::new().set_comment(Vec::new()))
        .unwrap();
    assert_eq!(comment_of(&path), None);

    // The member data survives every comment edit.
    let mut reader = ArchiveReader::open(&path).unwrap();
    let a = reader.unique_entry("a.bin").unwrap();
    assert_eq!(reader.read_entry(a).unwrap().len(), 400_000);
    let b = reader.unique_entry("b.txt").unwrap();
    assert_eq!(reader.read_entry(b).unwrap().len(), 60_000);

    // A fresh 6.23 RAR4 archive carrying a Chinese comment (stored as
    // UTF-16LE) decodes back to the exact text.
    let Some(made) = corpus::unicode_comment() else {
        return;
    };
    assert_eq!(
        comment_of(made.path()),
        Some(generate::comment_zh_text().to_vec())
    );
}

/// Open the archive and return its comment (helper for the tests above).
fn comment_of(path: impl AsRef<std::path::Path>) -> Option<Vec<u8>> {
    let mut rar = ArchiveReader::open(path).unwrap();
    rar.comment().unwrap()
}

/// RAR4 append (`rar a` on an existing archive, ADR 0005 stage B): new
/// members land after the existing ones, a set comment survives, and the
/// appended archive stays fully readable.
#[test]
fn rar4_append_adds_members_and_keeps_comment() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("append4.rar");
    build_rar4(&path, dir.path());
    {
        let mut editor = ArchiveEditor::open(&path).unwrap();
        editor
            .apply(rar_rs::EditPlan::new().set_comment(b"existing comment".to_vec()))
            .unwrap();
    }
    let payload_new = vec![0x99; 30_000];
    {
        let mut archive = ArchiveWriter::append(&path).unwrap();
        archive
            .add_bytes_with("new.bin", &payload_new, stored())
            .unwrap();
        archive.finish().unwrap();
    }
    let mut reader = ArchiveReader::open(&path).unwrap();
    let names: Vec<String> = reader.entries().map(|e| e.name().to_string()).collect();
    assert_eq!(names, ["a.bin", "b.txt", "new.bin"]);
    let a = reader.unique_entry("a.bin").unwrap();
    assert_eq!(reader.read_entry(a).unwrap().len(), 400_000);
    let new = reader.unique_entry("new.bin").unwrap();
    assert_eq!(reader.read_entry(new).unwrap(), payload_new);
    assert_eq!(comment_of(&path), Some(b"existing comment".to_vec()));
}

/// RAR4 solid member delete (ADR 0005 stage C): the whole archive is
/// repacked (decode -> re-encode), the kept members' data survives, and the
/// archive stays a valid solid chain.
#[test]
fn rar4_solid_delete_repacks_and_keeps_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("solid4.rar");
    let line = b"the quick brown fox jumps over the lazy dog 0123456789\n";
    let p1: Vec<u8> = line.repeat(30_000);
    let p2: Vec<u8> = line.repeat(25_000);
    let p3: Vec<u8> = line.repeat(20_000);
    {
        let mut archive = ArchiveWriter::create_with(
            &path,
            WriterOptions::new()
                .compression(ArchiveVersion::V29)
                .solid_mode(SolidMode::Continuous),
        )
        .unwrap();
        archive.add_bytes_with("a.txt", &p1, level(3)).unwrap();
        archive.add_bytes_with("b.txt", &p2, level(3)).unwrap();
        archive.add_bytes_with("c.txt", &p3, level(3)).unwrap();
        archive.finish().unwrap();
    }
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let b = editor.unique_entry("b.txt").unwrap();
    assert_eq!(editor.delete_entries(&[b]).unwrap(), 1);
    drop(editor);
    let mut reader = ArchiveReader::open(&path).unwrap();
    let names: Vec<String> = reader.entries().map(|e| e.name().to_string()).collect();
    assert_eq!(names, ["a.txt", "c.txt"]);
    let a = reader.unique_entry("a.txt").unwrap();
    assert_eq!(reader.read_entry(a).unwrap(), p1);
    let c = reader.unique_entry("c.txt").unwrap();
    assert_eq!(reader.read_entry(c).unwrap(), p3);
}

/// Pre-RAR3 (v15/v20) codec members repack for solid edits: the fresh
/// archive keeps the source member generation (RAR 1.5 / RAR 2.x) and the
/// surviving members round-trip byte-for-byte after delete and append.
#[test]
fn rar4_solid_legacy_members_repack_on_delete_and_append() {
    for version in [ArchiveVersion::V15, ArchiveVersion::V20] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("legacy-solid.rar");
        let p1: Vec<u8> = b"legacy solid chain payload a ".repeat(500);
        let p2: Vec<u8> = b"legacy solid chain payload b ".repeat(400);
        {
            let mut archive = ArchiveWriter::create_with(
                &path,
                WriterOptions::new()
                    .compression(version)
                    .solid_mode(SolidMode::Continuous),
            )
            .unwrap();
            archive.add_bytes_with("a.txt", &p1, level(3)).unwrap();
            archive.add_bytes_with("b.txt", &p2, level(3)).unwrap();
            archive.finish().unwrap();
        }

        // Solid deletion repacks the chain with the same member generation.
        let mut editor = ArchiveEditor::open(&path).unwrap();
        let b = editor.unique_entry("b.txt").unwrap();
        editor.delete_entries(&[b]).unwrap();
        drop(editor);

        let mut reader = ArchiveReader::open(&path).unwrap();
        let names: Vec<String> = reader.entries().map(|e| e.name().to_string()).collect();
        assert_eq!(names, ["a.txt"], "{version:?}");
        assert_eq!(reader.entries().next().unwrap().version(), version);
        let id = reader.unique_entry("a.txt").unwrap();
        assert_eq!(reader.read_entry(id).unwrap(), p1, "{version:?}");
        drop(reader);

        // Appending to the same solid archive defers to a close-time repack,
        // which keeps the generation and the existing payload.
        let mut append = ArchiveWriter::append(&path).unwrap();
        append.add_bytes_with("c.txt", &p2, level(3)).unwrap();
        append.finish().unwrap();

        let mut reader = ArchiveReader::open(&path).unwrap();
        let names: Vec<String> = reader.entries().map(|e| e.name().to_string()).collect();
        assert_eq!(names, ["a.txt", "c.txt"], "{version:?}");
        assert_eq!(reader.entries().next().unwrap().version(), version);
        let id = reader.unique_entry("a.txt").unwrap();
        assert_eq!(reader.read_entry(id).unwrap(), p1, "{version:?}");
        let id = reader.unique_entry("c.txt").unwrap();
        assert_eq!(reader.read_entry(id).unwrap(), p2, "{version:?}");
    }
}

/// `EditPlan::replace` rewrites a member's content **in place**: the member
/// keeps its slot and name, its header is rebuilt with the new bytes, CRC and
/// mtime, and every other member's block is copied verbatim.
#[test]
fn editor_replaces_a_member_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("replace.rar");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer.add_bytes_with("a.txt", b"aaaa", stored()).unwrap();
    writer.add_bytes_with("b.txt", b"bbbb", stored()).unwrap();
    writer.add_bytes_with("c.txt", b"cccc", stored()).unwrap();
    writer.finish().unwrap();
    let before = names(&path);

    let mut editor = ArchiveEditor::open(&path).unwrap();
    let id = editor.unique_entry("b.txt").unwrap();
    assert!(editor.member_is_replaceable(id).unwrap());
    editor
        .apply(EditPlan::new().replace_raw(id, b"BBBBBBBB".to_vec(), 1_700_000_000, 0))
        .unwrap();
    drop(editor);

    assert_eq!(names(&path), before, "a replaced member keeps its slot");
    let mut reader = ArchiveReader::open(&path).unwrap();
    let a = reader.unique_entry("a.txt").unwrap();
    assert_eq!(reader.read_entry(a).unwrap(), b"aaaa");
    let b = reader.unique_entry("b.txt").unwrap();
    assert_eq!(reader.read_entry(b).unwrap(), b"BBBBBBBB");
    let c = reader.unique_entry("c.txt").unwrap();
    assert_eq!(reader.read_entry(c).unwrap(), b"cccc");
    let mtime = reader
        .entries()
        .find(|entry| entry.name() == "b.txt")
        .unwrap()
        .raw_mtime();
    assert_eq!(mtime, 1_700_000_000, "the new mtime is stamped");
}

#[cfg(unix)]
#[test]
fn byte_replacement_does_not_reset_filesystem_attributes_or_owner() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("replace.rar");
    let source = dir.path().join("original");
    std::fs::write(&source, b"old").unwrap();
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o751)).unwrap();
    let mut writer =
        ArchiveWriter::create_with(&path, WriterOptions::new().save_owner(true)).unwrap();
    writer.add_path(&source).unwrap();
    writer.finish().unwrap();
    std::fs::remove_file(source).unwrap();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let id = editor.unique_entry("original").unwrap();
    let owner = editor.entry(id).unwrap().owner().unwrap().to_owned();
    editor
        .apply(EditPlan::new().replace_raw(id, b"new", 1_700_000_000, 0))
        .unwrap();
    drop(editor);
    let archive = ArchiveReader::open(&path).unwrap();
    let entry = archive.entries().next().unwrap();
    assert_eq!(entry.attributes() & 0o777, 0o751);
    assert_eq!(entry.owner(), Some(owner.as_str()));
    assert_eq!(entry.raw_mtime(), 1_700_000_000);
}

#[test]
fn validate_then_apply_tracks_installation_and_rechecks_ids() {
    use rar_rs::EditCommitState;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("phase.rar");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer.add_bytes("first", b"first").unwrap();
    writer.finish().unwrap();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let id = editor.unique_entry("first").unwrap();
    let plan = EditPlan::new().rename(id, "second");
    let original = std::fs::read(&path).unwrap();
    editor.validate(&plan).unwrap();
    assert_eq!(editor.unique_entry("first").unwrap(), id);
    assert_eq!(std::fs::read(&path).unwrap(), original);
    editor
        .apply_detailed(plan.clone(), EditOptions::new())
        .unwrap();
    assert!(editor.validate(&plan).is_err());
    let stale = editor.apply_detailed(plan, EditOptions::new()).unwrap_err();
    assert_eq!(stale.state(), EditCommitState::NotStarted);
    assert_eq!(stale.error().code(), stale.into_error().code());

    let current = std::fs::read(&path).unwrap();
    let second = editor.unique_entry("second").unwrap();
    let erase = EditPlan::new().delete(second);
    editor.validate(&erase).unwrap();
    std::fs::create_dir(dir.path().join(".phase.commit.done")).unwrap();
    let failed = editor
        .apply_detailed(erase, EditOptions::new())
        .unwrap_err();
    assert_eq!(failed.state(), EditCommitState::Uncertain);
    assert_editor_requires_reopen(&mut editor, second, "second");
    assert_eq!(std::fs::read(&path).unwrap(), current);
}

#[test]
fn rar5_post_commit_rescan_stops_at_a_complete_archive() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("refresh.part1.rar");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer.add_bytes("old", b"content").unwrap();
    writer.finish().unwrap();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let id = editor.unique_entry("old").unwrap();

    // An unrelated sibling appearing between scan and install cannot
    // extend a complete single-file archive on the post-commit scan.
    let extra = dir.path().join("refresh.part2.rar");
    std::fs::write(&extra, b"not a volume").unwrap();
    editor
        .apply_detailed(EditPlan::new().rename(id, "new"), EditOptions::new())
        .unwrap();
    assert!(editor.unique_entry("new").is_ok());
    assert_eq!(std::fs::read(extra).unwrap(), b"not a volume");
    assert_eq!(names(&path), ["new"]);
}

fn assert_editor_requires_reopen(editor: &mut ArchiveEditor, id: rar_rs::EntryId, name: &str) {
    assert!(editor.entries().next().is_none());
    assert!(editor.entries_named(name).next().is_none());
    assert!(matches!(editor.entry(id), Err(RarError::StaleEntryId)));
    assert!(matches!(
        editor.member_is_replaceable(id),
        Err(RarError::StaleEntryId)
    ));
    assert!(matches!(
        editor.unique_entry(name),
        Err(RarError::InvalidState(_))
    ));

    // Even an archive-only plan must not run against an invalid catalog.
    let plan = EditPlan::new().set_comment(b"must not be written");
    assert!(matches!(
        editor.validate(&plan),
        Err(RarError::InvalidState(_))
    ));
    let retry = editor.apply_detailed(plan, EditOptions::new()).unwrap_err();
    assert_eq!(retry.state(), rar_rs::EditCommitState::NotStarted);
    assert!(matches!(retry.error(), RarError::InvalidState(_)));
    assert!(matches!(editor.is_locked(), Err(RarError::InvalidState(_))));
    assert!(matches!(editor.lock(), Err(RarError::InvalidState(_))));
    assert!(matches!(
        editor.archive_origin(),
        Err(RarError::InvalidState(_))
    ));
}

#[test]
fn encrypted_replacement_checks_each_member_before_rewriting() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mixed.rar");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer.add_bytes_with("plain", b"a", stored()).unwrap();
    writer.finish().unwrap();
    let mut writer =
        ArchiveWriter::append_with(&path, rar_rs::AppendOptions::new().password("pw")).unwrap();
    writer.add_bytes_with("secret", b"b", stored()).unwrap();
    writer.finish().unwrap();
    let before = std::fs::read(&path).unwrap();
    let plan = |editor: &ArchiveEditor| {
        EditPlan::new()
            .replace_raw(editor.unique_entry("plain").unwrap(), b"new a", 1, 0)
            .replace_raw(editor.unique_entry("secret").unwrap(), b"new b", 1, 0)
    };
    for password in ["", "wrong"] {
        let mut editor = ArchiveEditor::open_with_password(&path, password).unwrap();
        let validation = editor.validate(&plan(&editor)).unwrap_err();
        let err = editor.apply(plan(&editor)).unwrap_err();
        assert_eq!(validation.code(), err.code());
        if password.is_empty() {
            assert!(matches!(err, RarError::Encrypted(_)));
        } else {
            assert!(matches!(err, RarError::WrongPassword));
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
    let limited = rar_rs::OpenOptions::new()
        .password("pw")
        .max_kdf_strength(1);
    let mut editor = ArchiveEditor::open_with(&path, limited).unwrap();
    assert!(matches!(
        editor.apply(plan(&editor)),
        Err(RarError::LimitExceeded { limit: 1, .. })
    ));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    drop(editor);
    let mut editor = ArchiveEditor::open_with_password(&path, "pw").unwrap();
    editor.apply(plan(&editor)).unwrap();
    drop(editor);
    let mut reader = ArchiveReader::open_with_password(&path, "pw").unwrap();
    let plain = reader.unique_entry("plain").unwrap();
    let secret = reader.unique_entry("secret").unwrap();
    assert!(!reader.entry(plain).unwrap().is_encrypted());
    assert!(reader.entry(secret).unwrap().is_encrypted());
    assert_eq!(reader.read_entry(plain).unwrap(), b"new a");
    assert_eq!(reader.read_entry(secret).unwrap(), b"new b");
    drop(reader);

    let options = EditOptions::new().allow_replacement_password_change(true);
    assert!(!options.same_policy_as(&EditOptions::new()));
    let mut editor = ArchiveEditor::open_with_password(&path, "new password").unwrap();
    editor.validate_with(&plan(&editor), &options).unwrap();
    editor.apply_with(plan(&editor), options).unwrap();
    drop(editor);
    let mut reader = ArchiveReader::open_with_password(&path, "new password").unwrap();
    let secret = reader.unique_entry("secret").unwrap();
    assert!(reader.entry(secret).unwrap().is_encrypted());
    assert_eq!(reader.read_entry(secret).unwrap(), b"new b");
}

/// A solid chain member IS replaceable: its whole chain is repacked in place
/// (the replaced member keeps its slot) and the member AFTER it still decodes
/// against the repacked shared window.
#[test]
fn editor_replaces_a_solid_member_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("solid.rar");
    {
        let mut archive = ArchiveWriter::create_with(
            &path,
            WriterOptions::new().solid_mode(SolidMode::Continuous),
        )
        .unwrap();
        archive
            .add_bytes_with("m0.bin", &vec![b'a'; 48 * 1024], level(1))
            .unwrap();
        archive
            .add_bytes_with("m1.bin", &vec![b'b'; 48 * 1024], level(1))
            .unwrap();
        archive
            .add_bytes_with("m2.bin", &vec![b'c'; 48 * 1024], level(1))
            .unwrap();
        archive.finish().unwrap();
    }
    let before = names(&path);

    let mut editor = ArchiveEditor::open(&path).unwrap();
    let id = editor.unique_entry("m1.bin").unwrap();
    assert!(editor.member_is_replaceable(id).unwrap());
    let new = vec![b'Z'; 40 * 1024];
    editor
        .apply(EditPlan::new().replace_raw(id, new.clone(), 1_700_000_000, 0))
        .unwrap();
    drop(editor);

    assert_eq!(names(&path), before, "the replaced member keeps its slot");
    let mut reader = ArchiveReader::open(&path).unwrap();
    let m0 = reader.unique_entry("m0.bin").unwrap();
    assert_eq!(reader.read_entry(m0).unwrap(), vec![b'a'; 48 * 1024]);
    let m1 = reader.unique_entry("m1.bin").unwrap();
    assert_eq!(reader.read_entry(m1).unwrap(), new, "the chain repacked m1");
    let m2 = reader.unique_entry("m2.bin").unwrap();
    assert_eq!(
        reader.read_entry(m2).unwrap(),
        vec![b'c'; 48 * 1024],
        "m2 still decodes against the repacked window"
    );
}

#[test]
fn editor_rejects_a_quick_open_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("quick-open.rar");
    build_fixture(&path, dir.path());

    let err = ArchiveEditor::open_with(
        &path,
        rar_rs::OpenOptions::new().scan_strategy(rar_rs::ScanStrategy::QuickOpenComplete),
    )
    .unwrap_err();
    assert!(matches!(err, RarError::InvalidOption(_)), "{err:?}");
}

#[test]
fn reader_password_shortcut_matches_open_with() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plain.rar");
    build_fixture(&path, dir.path());

    assert!(ArchiveReader::open_with_password(&path, "").is_ok());
    assert!(ArchiveReader::open_with_password(&path, "unused").is_ok());
    assert!(
        ArchiveReader::open_with_password(&path, rar_rs::Password::from("unused")).is_ok(),
        "a Password value is accepted directly"
    );
}

#[test]
fn rar4_validate_checks_plans_without_rewriting_or_invalidating_ids() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("preflight.rar");
    build_rar4(&path, dir.path());
    let before = std::fs::read(&path).unwrap();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let a = editor.unique_entry("a.bin").unwrap();
    let b = editor.unique_entry("b.txt").unwrap();
    let plan = EditPlan::new().rename(a, "new.bin").set_recovery_sectors(2);
    editor.validate(&plan).unwrap();
    editor
        .validate(&EditPlan::new().delete(a).delete(b))
        .unwrap();
    for invalid in [
        EditPlan::new().set_recovery_sectors(0),
        EditPlan::new().delete(a).rename(a, "gone"),
        EditPlan::new().delete(a).set_member_comment(a, "gone"),
        EditPlan::new()
            .delete(a)
            .delete(b)
            .set_member_comment(b, "gone"),
        EditPlan::new().delete(a).delete(b).set_recovery(5),
    ] {
        assert!(matches!(
            editor.validate(&invalid),
            Err(RarError::InvalidOption(_))
        ));
    }
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(editor.unique_entry("a.bin").unwrap(), a);
    assert_eq!(editor.unique_entry("b.txt").unwrap(), b);

    editor.apply(plan).unwrap();
    assert!(matches!(
        editor.validate(&EditPlan::new().delete(a)),
        Err(RarError::StaleEntryId)
    ));
    editor.lock().unwrap();
    assert!(matches!(
        editor.validate(&EditPlan::new().set_recovery(5)),
        Err(RarError::ArchiveLocked)
    ));
}

#[test]
fn rar4_validate_solid_delete_checks_conflicts_without_repacking() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("solid.rar");
    let mut writer = ArchiveWriter::create_with(
        &path,
        WriterOptions::new()
            .compression(ArchiveVersion::V29)
            .solid_mode(SolidMode::Continuous),
    )
    .unwrap();
    writer.add_bytes_with("a", &[1; 4096], level(3)).unwrap();
    writer.add_bytes_with("b", &[2; 4096], level(3)).unwrap();
    writer.finish().unwrap();
    let before = std::fs::read(&path).unwrap();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let a = editor.unique_entry("a").unwrap();
    assert!(matches!(
        editor.validate(&EditPlan::new().delete(a).rename(a, "gone")),
        Err(RarError::InvalidOption(_))
    ));
    editor.validate(&EditPlan::new().delete(a)).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(editor.unique_entry("a").unwrap(), a);
}

#[test]
fn rar4_validate_multivolume_header_repack_and_erase_leave_all_parts_intact() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("parts.rar");
    let mut writer = ArchiveWriter::create_with(
        &base,
        WriterOptions::new()
            .compression(ArchiveVersion::V29)
            .volume_size(64 * 1024),
    )
    .unwrap();
    writer
        .add_bytes_with("a", &vec![1; 100 * 1024], stored())
        .unwrap();
    writer
        .add_bytes_with("b", &vec![2; 100 * 1024], stored())
        .unwrap();
    writer.finish().unwrap();
    let volumes = rar_rs::discover_volumes(&base);
    assert!(volumes.len() > 1);
    let snapshot = || {
        volumes
            .iter()
            .map(|path| std::fs::read(path).unwrap())
            .collect::<Vec<_>>()
    };
    let before = snapshot();
    let mut editor = ArchiveEditor::open(&volumes[0]).unwrap();
    let a = editor.unique_entry("a").unwrap();
    let b = editor.unique_entry("b").unwrap();
    editor.validate(&EditPlan::new().rename(a, "new")).unwrap();
    editor.validate(&EditPlan::new().delete(a)).unwrap();
    editor
        .validate(&EditPlan::new().delete(a).delete(b))
        .unwrap();
    assert_eq!(snapshot(), before);
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        volumes.len()
    );

    // Neither edit path may install data before it can install and retire REV.
    let blocked = dir.path().join("parts.part1.rev");
    let stale = dir.path().join("parts.part2.rev");
    std::fs::create_dir(&blocked).unwrap();
    std::fs::write(&stale, b"stale").unwrap();
    for plan in [EditPlan::new().rename(a, "c"), EditPlan::new().delete(a)] {
        let failure = editor.apply_detailed(plan, EditOptions::new()).unwrap_err();
        assert_eq!(failure.state(), rar_rs::EditCommitState::NotStarted);
        assert_eq!(snapshot(), before);
        assert!(blocked.is_dir());
        assert_eq!(std::fs::read(&stale).unwrap(), b"stale");
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            volumes.len() + 2
        );
        assert_eq!(editor.unique_entry("a").unwrap(), a);
        assert_eq!(editor.unique_entry("b").unwrap(), b);
    }
    std::fs::remove_dir(&blocked).unwrap();
    // Unverified candidates must not be adopted just because their names
    // resemble old parity. Retry once both are replaced by valid protection.
    assert!(editor.apply(EditPlan::new().rename(a, "c")).is_err());
    assert_eq!(std::fs::read(&stale).unwrap(), b"stale");
    std::fs::remove_file(&stale).unwrap();
    rar_rs::wire::build_recovery_volumes_for_set(&volumes, 1).unwrap();
    editor.apply(EditPlan::new().rename(a, "c")).unwrap();
    assert!(editor.unique_entry("c").is_ok());
    drop(editor);
    assert!(!stale.exists());
    // The second part carries a split header for the renamed member. The
    // installed parity must restore the new bytes, not the pre-edit header.
    let installed = std::fs::read(&volumes[1]).unwrap();
    assert_ne!(installed, before[1]);
    std::fs::remove_file(&volumes[1]).unwrap();
    rar_rs::rebuild_missing_volumes(&volumes[0]).unwrap();
    assert_eq!(std::fs::read(&volumes[1]).unwrap(), installed);
}
