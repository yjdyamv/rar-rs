//! Cancellation token tests: options-installed tokens, writer/editor/reader
//! `ExtractOptions::with_cancel` must abort create/extract at the next
//! per-member or per-chunk check point with `RarError::Cancelled`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rar_rs::RarError;

fn temp_dir() -> tempfile::TempDir {
    tempfile::tempdir().expect("tempdir")
}

/// A member payload that compresses (repeating pattern), several MiB so
/// chunked/parallel paths engage.
fn payload() -> Vec<u8> {
    (0..4_000_000u32).map(|i| (i % 251) as u8).collect()
}

#[test]
fn create_aborts_immediately_when_flag_already_set() {
    let dir = temp_dir();
    let path = dir.path().join("cancel.rar");
    let flag = Arc::new(AtomicBool::new(true));

    let mut rar = rar_rs::ArchiveWriter::create_with(
        &path,
        rar_rs::WriterOptions::new().with_cancel(flag.clone()),
    )
    .expect("create");
    let res = rar.add_bytes_with(
        "a.bin",
        &payload(),
        rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3).unwrap()),
    );
    assert!(
        matches!(res, Err(RarError::Cancelled)),
        "expected Cancelled, got {res:?}"
    );
    // The staged file must be cleaned up on drop, not committed.
    drop(rar);
    assert!(!path.exists());
}

#[test]
fn extract_aborts_immediately_when_flag_already_set() {
    let dir = temp_dir();
    let path = dir.path().join("cancel.rar");
    {
        let mut rar = rar_rs::ArchiveWriter::create(&path).expect("create");
        rar.add_bytes_with(
            "a.bin",
            &payload(),
            rar_rs::EntryWriteOptions::new()
                .compression_level(rar_rs::CompressionLevel::try_from(3).unwrap()),
        )
        .expect("add");
        rar.finish().expect("close");
    }
    let flag = Arc::new(AtomicBool::new(true));
    let mut rar = rar_rs::ArchiveReader::open(&path).expect("open");
    let res = rar.extract_all_with(
        dir.path().join("out"),
        rar_rs::ExtractOptions::default().with_cancel(flag),
    );
    assert!(
        matches!(res, Err(RarError::Cancelled)),
        "expected Cancelled, got {res:?}"
    );
    assert!(!dir.path().join("out/a.bin").exists());
}

#[test]
fn batch_aborts_midway_when_flag_flips_during_first_member() {
    let dir = temp_dir();
    let path = dir.path().join("cancel.rar");
    let flag = Arc::new(AtomicBool::new(false));
    let flag_for_cb = flag.clone();
    let member: Vec<u8> = payload();

    let options = rar_rs::WriterOptions::new()
        .with_cancel(flag.clone())
        // Flip the flag on the first progress event (fired when the first
        // member's encoding starts): the next member's check point must abort.
        .with_progress(move |done, total| {
            if done > 0 && total > 0 {
                flag_for_cb.store(true, Ordering::Relaxed);
            }
        });
    let mut rar = rar_rs::ArchiveWriter::create_with(&path, options).expect("create");

    let opts = rar_rs::EntryWriteOptions::new()
        .compression_level(rar_rs::CompressionLevel::try_from(3).unwrap());
    let batch = [
        rar_rs::WriteEntry::Bytes {
            name: "a.bin",
            data: &member,
            options: opts,
        },
        rar_rs::WriteEntry::Bytes {
            name: "b.bin",
            data: &member,
            options: opts,
        },
        rar_rs::WriteEntry::Bytes {
            name: "c.bin",
            data: &member,
            options: opts,
        },
    ];
    let res = rar.add_batch(&batch);
    assert!(
        matches!(res, Err(RarError::Cancelled)),
        "expected Cancelled, got {res:?}"
    );
    drop(rar);
}

#[test]
fn unset_flag_allows_completion() {
    let dir = temp_dir();
    let path = dir.path().join("cancel.rar");
    let mut rar = rar_rs::ArchiveWriter::create_with(
        &path,
        rar_rs::WriterOptions::new().with_cancel(Arc::new(AtomicBool::new(false))),
    )
    .expect("create");
    rar.add_bytes_with(
        "a.bin",
        &payload(),
        rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3).unwrap()),
    )
    .expect("add");
    rar.finish().expect("close");

    let mut rar = rar_rs::ArchiveReader::open(&path).expect("open");
    rar.extract_all_with(
        dir.path().join("out"),
        rar_rs::ExtractOptions::default().with_cancel(Arc::new(AtomicBool::new(false))),
    )
    .expect("extract");
    assert_eq!(
        std::fs::read(dir.path().join("out/a.bin")).expect("read"),
        payload()
    );
}

/// A multi-volume edit checks the cancel flag per member and leaves every
/// original volume untouched when it aborts.
#[test]
fn multivolume_edit_aborts_when_flag_already_set() {
    let dir = temp_dir();
    let base = dir.path().join("mv-cancel.rar");
    let member = payload();
    {
        let mut rar = rar_rs::ArchiveWriter::create_with(
            &base,
            rar_rs::WriterOptions::new().volume_size(1_000_000),
        )
        .expect("create");
        let opts =
            rar_rs::EntryWriteOptions::new().compression_level(rar_rs::CompressionLevel::STORE);
        rar.add_bytes_with("a.bin", &member, opts).expect("add a");
        rar.add_bytes_with("b.bin", &member, opts).expect("add b");
        rar.finish().expect("close");
    }
    let volumes = rar_rs::discover_volumes(&base);
    assert!(volumes.len() > 1, "precondition: multi-volume set");
    let before: Vec<Vec<u8>> = volumes
        .iter()
        .map(|path| std::fs::read(path).expect("read volume"))
        .collect();

    let flag = Arc::new(AtomicBool::new(false));
    let mut editor = rar_rs::ArchiveEditor::open_with(
        &volumes[0],
        rar_rs::OpenOptions::new().with_cancel(flag.clone()),
    )
    .expect("open editor");
    flag.store(true, Ordering::Relaxed);
    let id = editor.unique_entry("a.bin").expect("entry");
    let res = editor.delete_entries(&[id]);
    assert!(
        matches!(res, Err(RarError::Cancelled)),
        "expected Cancelled, got {res:?}"
    );
    drop(editor);

    // Every original volume byte is still in place.
    let after = rar_rs::discover_volumes(&base);
    assert_eq!(after.len(), volumes.len(), "volume set changed");
    for (path, old) in after.iter().zip(before) {
        assert_eq!(std::fs::read(path).expect("read volume"), old);
    }
}

/// A failed multi-volume rewrite must restore the editor's in-memory file
/// state (path, volume list, staged commit) — otherwise a retry on the same
/// editor addresses the discarded temporary base, and a later `Drop` could
/// install the partial staged set over the original.
#[test]
fn multivolume_edit_recovers_state_after_an_abort() {
    let dir = temp_dir();
    let base = dir.path().join("mv-recover.rar");
    let member = payload();
    {
        let mut rar = rar_rs::ArchiveWriter::create_with(
            &base,
            rar_rs::WriterOptions::new().volume_size(1_000_000),
        )
        .expect("create");
        let opts =
            rar_rs::EntryWriteOptions::new().compression_level(rar_rs::CompressionLevel::STORE);
        rar.add_bytes_with("a.bin", &member, opts).expect("add a");
        rar.add_bytes_with("b.bin", &member, opts).expect("add b");
        rar.finish().expect("close");
    }
    let volumes = rar_rs::discover_volumes(&base);
    assert!(volumes.len() > 1, "precondition: multi-volume set");

    let flag = Arc::new(AtomicBool::new(false));
    let mut editor = rar_rs::ArchiveEditor::open_with(
        &volumes[0],
        rar_rs::OpenOptions::new().with_cancel(flag.clone()),
    )
    .expect("open editor");
    let id = editor.unique_entry("a.bin").expect("entry");
    flag.store(true, Ordering::Relaxed);
    assert!(
        matches!(editor.delete_entries(&[id]), Err(RarError::Cancelled)),
        "the armed flag must abort the rewrite"
    );

    // No staged files may survive the failed attempt.
    let leftovers: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| rar_rs::internal::testing::is_staging_name(name))
        .collect();
    assert!(leftovers.is_empty(), "staged leftovers: {leftovers:?}");

    // Retry on the same editor with the flag cleared: the failed attempt must
    // have restored the archive's path/volume state, so this succeeds.
    flag.store(false, Ordering::Relaxed);
    let deleted = editor.delete_entries(&[id]).expect("retry after abort");
    assert_eq!(deleted, 1);
    drop(editor);

    let volumes = rar_rs::discover_volumes(&base);
    let mut rar = rar_rs::ArchiveReader::open(&volumes[0]).expect("open after retry");
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<_>>(),
        ["b.bin"]
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("b.bin").unwrap()).unwrap(),
        member
    );
}

#[test]
fn create_with_options_reports_aggregate_progress() {
    let dir = temp_dir();
    let path = dir.path().join("opts-progress.rar");
    let data = payload();
    let last = Arc::new(std::sync::Mutex::new((0u64, 0u64)));
    let last_for_cb = last.clone();
    let options = rar_rs::WriterOptions::default().with_progress(move |done, total| {
        if let Ok(mut last) = last_for_cb.lock() {
            *last = (done, total);
        }
    });

    let mut rar = rar_rs::ArchiveWriter::create_with(&path, options).expect("create");
    rar.add_bytes_with(
        "a.bin",
        &data,
        rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3).unwrap()),
    )
    .expect("add");
    rar.finish().expect("finish");

    let (done, total) = *last.lock().unwrap();
    assert_eq!(total, data.len() as u64);
    assert_eq!(done, total, "the last event must complete the total");
}

#[test]
fn create_with_options_arms_cancel() {
    let dir = temp_dir();
    let path = dir.path().join("opts-cancel.rar");
    let options = rar_rs::WriterOptions::default().with_cancel(Arc::new(AtomicBool::new(true)));

    let mut rar = rar_rs::ArchiveWriter::create_with(&path, options).expect("create");
    let res = rar.add_bytes_with(
        "a.bin",
        &payload(),
        rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3).unwrap()),
    );
    assert!(
        matches!(res, Err(RarError::Cancelled)),
        "expected Cancelled, got {res:?}"
    );
    drop(rar);
    assert!(
        !path.exists(),
        "a cancelled create must not leave an archive"
    );
}

#[test]
fn append_with_options_arms_cancel() {
    let dir = temp_dir();
    let path = dir.path().join("opts-append-cancel.rar");
    {
        let mut rar = rar_rs::ArchiveWriter::create(&path).expect("create");
        rar.add_bytes_with("a.bin", b"kept", rar_rs::EntryWriteOptions::default())
            .expect("seed member");
        rar.finish().expect("finish");
    }

    let options = rar_rs::AppendOptions::default().with_cancel(Arc::new(AtomicBool::new(true)));
    let mut rar = rar_rs::ArchiveWriter::append_with(&path, options).expect("append");
    let res = rar.add_bytes_with(
        "b.bin",
        &payload(),
        rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3).unwrap()),
    );
    assert!(
        matches!(res, Err(RarError::Cancelled)),
        "expected Cancelled, got {res:?}"
    );
    drop(rar);

    let rar = rar_rs::ArchiveReader::open(&path).expect("reopen");
    assert_eq!(
        rar.entries()
            .map(|entry| entry.name().to_string())
            .collect::<Vec<_>>(),
        ["a.bin"]
    );
}

#[test]
fn create_with_options_reports_member_progress() {
    let dir = temp_dir();
    let path = dir.path().join("opts-member-progress.rar");
    let first = vec![0x31u8; 200_000];
    let second = vec![0x32u8; 120_000];
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_for_cb = seen.clone();
    let options =
        rar_rs::WriterOptions::default().with_member_progress(move |index, done, total| {
            if let Ok(mut seen) = seen_for_cb.lock() {
                seen.push((index, done, total));
            }
        });
    let opts = rar_rs::EntryWriteOptions::new()
        .compression_level(rar_rs::CompressionLevel::try_from(3).unwrap());

    let mut rar = rar_rs::ArchiveWriter::create_with(&path, options).expect("create");
    rar.add_batch(&[
        rar_rs::WriteEntry::Bytes {
            name: "a.bin",
            data: &first,
            options: opts,
        },
        rar_rs::WriteEntry::Bytes {
            name: "b.bin",
            data: &second,
            options: opts,
        },
    ])
    .expect("add batch");
    rar.finish().expect("finish");

    let seen = seen.lock().unwrap();
    let mut finals = std::collections::BTreeMap::new();
    for &(index, done, total) in seen.iter() {
        assert!(
            done <= total,
            "done {done} > total {total} for member {index}"
        );
        finals.insert(index, (done, total));
    }
    assert_eq!(
        finals.keys().copied().collect::<Vec<_>>(),
        vec![0, 1],
        "both members must report progress"
    );
    assert_eq!(finals[&0], (200_000, 200_000));
    assert_eq!(finals[&1], (120_000, 120_000));
}

#[test]
fn create_with_options_overrides_progress_total() {
    let dir = temp_dir();
    let path = dir.path().join("opts-progress-total.rar");
    let last = Arc::new(std::sync::Mutex::new((0u64, 0u64)));
    let last_for_cb = last.clone();
    let options = rar_rs::WriterOptions::default()
        .with_progress(move |done, total| {
            if let Ok(mut last) = last_for_cb.lock() {
                *last = (done, total);
            }
        })
        .with_progress_total(4_096);

    let mut rar = rar_rs::ArchiveWriter::create_with(&path, options).expect("create");
    rar.add_bytes_with(
        "a.bin",
        b"1234567890",
        rar_rs::EntryWriteOptions::new()
            .compression_level(rar_rs::CompressionLevel::try_from(3).unwrap()),
    )
    .expect("add");
    rar.finish().expect("finish");

    let (done, total) = *last.lock().unwrap();
    assert_eq!(total, 4_096, "the override must replace the computed total");
    assert_eq!(done, 10, "done still counts the bytes actually written");
}

#[test]
fn create_with_options_volume_prompt_cancels_the_set() {
    let dir = temp_dir();
    let path = dir.path().join("opts-volume-cancel.rar");
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let calls_for_cb = calls.clone();
    let options = rar_rs::WriterOptions::default()
        .volume_size(8 * 1024)
        .with_volume_start(move |number| {
            if let Ok(mut calls) = calls_for_cb.lock() {
                calls.push(number);
            }
            number < 3
        });

    let mut rar = rar_rs::ArchiveWriter::create_with(&path, options).expect("create");
    let res = rar
        .add_bytes_with(
            "big.bin",
            &vec![0x5Au8; 64 * 1024],
            rar_rs::EntryWriteOptions::new()
                .compression_level(rar_rs::CompressionLevel::try_from(0).unwrap()),
        )
        .and_then(|()| rar.finish());
    let error = res.expect_err("cancelling at volume 3 must abort the set");
    assert!(
        error.to_string().contains("volume creation cancelled"),
        "unexpected error: {error}"
    );
    assert_eq!(*calls.lock().unwrap(), vec![2, 3]);
}

#[test]
fn append_with_options_reports_progress_and_member_progress() {
    let dir = temp_dir();
    let path = dir.path().join("opts-append-progress.rar");
    {
        let mut rar = rar_rs::ArchiveWriter::create(&path).expect("create");
        rar.add_bytes_with("seed.bin", b"kept", rar_rs::EntryWriteOptions::default())
            .expect("seed member");
        rar.finish().expect("finish");
    }

    let last = Arc::new(std::sync::Mutex::new((0u64, 0u64)));
    let last_for_cb = last.clone();
    let members = Arc::new(std::sync::Mutex::new(Vec::new()));
    let members_for_cb = members.clone();
    let options = rar_rs::AppendOptions::default()
        .with_progress(move |done, total| {
            if let Ok(mut last) = last_for_cb.lock() {
                *last = (done, total);
            }
        })
        .with_member_progress(move |index, done, total| {
            if let Ok(mut members) = members_for_cb.lock() {
                members.push((index, done, total));
            }
        })
        .with_progress_total(7_777);

    let mut rar = rar_rs::ArchiveWriter::append_with(&path, options).expect("append");
    rar.add_batch(&[
        rar_rs::WriteEntry::Bytes {
            name: "a.bin",
            data: b"aaaa",
            options: rar_rs::EntryWriteOptions::default(),
        },
        rar_rs::WriteEntry::Bytes {
            name: "b.bin",
            data: b"bbbb",
            options: rar_rs::EntryWriteOptions::default(),
        },
    ])
    .expect("append batch");
    rar.finish().expect("finish");

    let (done, total) = *last.lock().unwrap();
    assert_eq!(total, 7_777);
    assert_eq!(done, 8);
    let members = members.lock().unwrap();
    assert_eq!(
        members.iter().map(|entry| entry.0).collect::<Vec<_>>(),
        vec![0, 1]
    );
}
