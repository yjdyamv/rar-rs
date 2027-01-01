//! RAR 1.3/1.4 (`RE~^`) creation: single-volume STORE / m1-m5 compression,
//! solid chains, archive comments and `-p` member encryption, all read back
//! through our own reader (the `winrar_interop` suite compares against
//! official UnRAR).

use rar_rs::{
    ArchiveReader, ArchiveVersion, ArchiveWriter, CompressionLevel, EntryWriteOptions, OpenOptions,
    RarError, SolidMode, WriterOptions,
};

fn writer_options() -> WriterOptions {
    WriterOptions::new().compression(ArchiveVersion::V14)
}

fn level(n: u8) -> EntryWriteOptions {
    EntryWriteOptions::new().compression_level(CompressionLevel::try_from(n).unwrap())
}

fn repetitive(seed: &[u8], repeats: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(seed.len() * repeats);
    for _ in 0..repeats {
        out.extend_from_slice(seed);
    }
    out
}

/// Incompressible bytes so volume splitting is exercised deterministically.
fn pseudo_random(len: usize) -> Vec<u8> {
    let mut state = 0x1234_5678u32;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        })
        .collect()
}

#[test]
fn rar13_create_roundtrips_stored_and_compressed_members() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.rar");
    let stored = b"stored bytes, untouched\r\n".to_vec();
    let text = repetitive(b"the quick brown fox jumps over the lazy dog. ", 512);

    let mut writer = ArchiveWriter::create_with(&path, writer_options()).unwrap();
    writer
        .add_bytes_with("store.bin", &stored, level(0))
        .unwrap();
    for compression in 1..=5 {
        println!("compression level {compression}");
        writer
            .add_bytes_with(&format!("c{compression}.txt"), &text, level(compression))
            .unwrap();
    }
    writer.add_bytes_with("empty.bin", &[], level(5)).unwrap();
    writer.finish().unwrap();

    let mut reader = ArchiveReader::open(&path).unwrap();
    assert_eq!(reader.entries().count(), 7);
    for entry in reader.entries() {
        assert_eq!(entry.version(), ArchiveVersion::V14, "{}", entry.name());
    }
    let bytes = |reader: &mut ArchiveReader, name: &str| {
        let id = reader.unique_entry(name).unwrap();
        reader.read_entry(id).unwrap()
    };
    assert_eq!(bytes(&mut reader, "store.bin"), stored);
    assert_eq!(bytes(&mut reader, "empty.bin"), Vec::<u8>::new());
    for compression in 1..=5 {
        let name = format!("c{compression}.txt");
        assert_eq!(
            bytes(&mut reader, &name),
            text,
            "level {compression} roundtrip"
        );
    }
    let store = reader
        .entry(reader.unique_entry("store.bin").unwrap())
        .unwrap();
    assert_eq!(store.method(), 0, "level 0 must be stored");
}

#[test]
fn rar13_create_solid_chain_links_members() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("solid.rar");
    let first = repetitive(b"solid-chain seed block; ", 400);
    let second = repetitive(b"solid-chain seed block; ", 10);
    let third = b"unique tail data".to_vec();

    let mut writer =
        ArchiveWriter::create_with(&path, writer_options().solid_mode(SolidMode::Continuous))
            .unwrap();
    writer.add_bytes_with("a.txt", &first, level(5)).unwrap();
    writer.add_bytes_with("b.txt", &second, level(5)).unwrap();
    writer.add_bytes_with("c.txt", &third, level(5)).unwrap();
    writer.finish().unwrap();

    let mut reader = ArchiveReader::open(&path).unwrap();
    let bytes = |reader: &mut ArchiveReader, name: &str| {
        let id = reader.unique_entry(name).unwrap();
        reader.read_entry(id).unwrap()
    };
    assert_eq!(bytes(&mut reader, "a.txt"), first);
    assert_eq!(bytes(&mut reader, "b.txt"), second);
    assert_eq!(bytes(&mut reader, "c.txt"), third);
    let b_id = reader.unique_entry("b.txt").unwrap();
    assert!(reader.entry(b_id).unwrap().comp_solid());
}

#[test]
fn rar13_create_directory_and_payload_order_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tree.rar");
    let subdir = dir.path().join("SUB");
    std::fs::create_dir(&subdir).unwrap();

    let mut writer = ArchiveWriter::create_with(&path, writer_options()).unwrap();
    writer
        .add_bytes_with("SUB/INNER.TXT", b"inside\r\n", level(5))
        .unwrap();
    writer.add_directory_as(&subdir, "SUB").unwrap();
    writer.finish().unwrap();

    let mut reader = ArchiveReader::open(&path).unwrap();
    let names: Vec<String> = reader
        .entries()
        .map(|entry| entry.name().to_string())
        .collect();
    assert_eq!(names.join(","), "SUB/INNER.TXT,SUB/");
    let id = reader.unique_entry("SUB/INNER.TXT").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), b"inside\r\n");
    let dir_id = reader.unique_entry("SUB/").unwrap();
    assert!(reader.entry(dir_id).unwrap().is_dir());
}

#[test]
fn rar13_create_archive_comment_is_stored_before_members() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("comment.rar");
    let comment = b"archive comment\r\nsecond line\r\n".to_vec();

    let mut writer = ArchiveWriter::create_with(&path, writer_options()).unwrap();
    writer.set_archive_comment(comment.clone()).unwrap();
    writer
        .add_bytes_with("a.txt", b"payload", level(5))
        .unwrap();
    writer.finish().unwrap();

    let mut reader = ArchiveReader::open(&path).unwrap();
    assert_eq!(reader.comment().unwrap(), Some(comment));
    let id = reader.unique_entry("a.txt").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), b"payload");
}

#[test]
fn rar13_create_empty_archive_writes_a_main_header() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty.rar");
    let writer = ArchiveWriter::create_with(&path, writer_options()).unwrap();
    writer.finish().unwrap();

    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..4], b"RE~^");
    assert!(bytes.len() >= 7);
    let reader = ArchiveReader::open(&path).unwrap();
    assert_eq!(reader.entries().count(), 0);
}

#[test]
fn rar13_create_encrypted_members_require_the_password() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("secret.rar");
    let text = repetitive(b"encrypted payload; ", 200);

    let mut writer = ArchiveWriter::create_with(&path, writer_options().password("pw")).unwrap();
    writer
        .add_bytes_with("secret.txt", &text, level(5))
        .unwrap();
    writer
        .add_bytes_with("stored.txt", b"plaintext?", level(0))
        .unwrap();
    writer.finish().unwrap();

    let mut reader = ArchiveReader::open_with(&path, OpenOptions::new().password("pw")).unwrap();
    assert!(
        reader.entries().all(|entry| entry.is_encrypted()),
        "RAR13 LHD_PASSWORD members must report is_encrypted()"
    );
    let id = reader.unique_entry("secret.txt").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), text);
    let id = reader.unique_entry("stored.txt").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), b"plaintext?");

    let mut reader = ArchiveReader::open(&path).unwrap();
    let id = reader.unique_entry("secret.txt").unwrap();
    assert!(matches!(reader.read_entry(id), Err(RarError::Encrypted(_))));
}

#[test]
fn rar13_create_rejects_options_the_container_cannot_express() {
    let dir = tempfile::tempdir().unwrap();
    let cases: Vec<(&str, WriterOptions)> = vec![
        ("quick-open", writer_options().quick_open(true)),
        ("blake2", writer_options().blake2(true)),
        ("header encryption", writer_options().encrypt_headers(true)),
        ("recovery", writer_options().recovery_percent(5)),
        (
            "recovery volumes",
            writer_options().recovery_volume_count(1),
        ),
        ("owner", writer_options().save_owner(true)),
        ("streams", writer_options().save_streams(true)),
        (
            "dictionary",
            writer_options().dictionary_size(rar_rs::DictionarySize::DEFAULT),
        ),
    ];
    for (name, options) in cases {
        let path = dir.path().join(format!("{name}.rar"));
        let error = ArchiveWriter::create_with(&path, options).unwrap_err();
        assert!(
            matches!(error, RarError::InvalidOption(_)),
            "{name}: {error:?}"
        );
    }
}

/// Volume sets fill every volume to the exact `volume_size` (only the last
/// one is shorter) and split members carry one fragment header per volume.
#[test]
fn rar13_multivolume_store_fills_volumes_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mv.rar");
    let mut seed = Vec::new();
    for i in 0..40_000u32 {
        seed.push((i.wrapping_mul(2654435761) >> 24) as u8);
    }
    let tail = repetitive(b"tail member; ", 100);

    let mut writer =
        ArchiveWriter::create_with(&path, writer_options().volume_size(20_000)).unwrap();
    writer.add_bytes_with("big.bin", &seed, level(0)).unwrap();
    writer.add_bytes_with("tail.txt", &tail, level(5)).unwrap();
    let report = writer.finish().unwrap();

    let volumes = report.volume_paths();
    assert!(volumes.len() >= 3, "{} volumes", volumes.len());
    assert_eq!(volumes[0].file_name().unwrap(), "mv.rar");
    assert_eq!(volumes[1].file_name().unwrap(), "mv.r00");
    for (index, volume) in volumes.iter().enumerate() {
        let len = std::fs::metadata(volume).unwrap().len();
        if index + 1 == volumes.len() {
            assert!(len <= 20_000, "last volume {len} > 20000");
        } else {
            assert_eq!(len, 20_000, "volume {index} is not exact");
        }
    }

    let mut reader = ArchiveReader::open(&path).unwrap();
    let id = reader.unique_entry("big.bin").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), seed);
    let id = reader.unique_entry("tail.txt").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), tail);
}

/// A member at or above the streaming threshold streams compressed: the
/// `Unpack15` encoder is incremental now (rolling window plus one chunk, bit
/// stream continuing across chunks), so the member is neither buffered nor
/// stored.
#[test]
fn rar13_create_large_member_streams_compressed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.rar");
    let src = dir.path().join("big.txt");
    let block = b"streamed rar13 member payload 0123456789abcdef\n";
    let size = 66 * 1024 * 1024usize;
    let mut payload = Vec::with_capacity(size);
    while payload.len() < size {
        payload.extend_from_slice(block);
    }
    payload.truncate(size);
    std::fs::write(&src, &payload).unwrap();

    let mut writer = ArchiveWriter::create_with(&path, writer_options()).unwrap();
    writer.add_path_with(&src, level(5)).unwrap();
    writer.finish().unwrap();

    let mut reader = ArchiveReader::open(&path).unwrap();
    let id = reader.unique_entry("big.txt").unwrap();
    let entry = reader.entry(id).unwrap();
    assert_ne!(
        entry.method(),
        0,
        "a huge RAR13 member must stream compressed, not as STORE"
    );
    assert!(
        entry.packed_size() < size as u64 / 8,
        "the streamed member must really compress ({} packed)",
        entry.packed_size()
    );
    assert_eq!(reader.read_entry(id).unwrap(), payload);
}

/// Multi-volume streamed compression: a fragment is copied from the spill and
/// the RAR13 cipher continues across fragments (one stream per member), while
/// each fragment header carries the packed checksum rolled so far.
#[test]
fn rar13_multivolume_large_member_streams_compressed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mv.rar");
    let src = dir.path().join("big.txt");
    let block = b"streamed rar13 multivolume payload 0123456789abcdef\n";
    let size = 66 * 1024 * 1024usize;
    let mut payload = Vec::with_capacity(size);
    while payload.len() < size {
        payload.extend_from_slice(block);
    }
    payload.truncate(size);
    std::fs::write(&src, &payload).unwrap();

    // Learn the packed size first, so the volume size is guaranteed to split
    // the streamed payload into several fragments.
    let probe_path = dir.path().join("probe.rar");
    let mut probe = ArchiveWriter::create_with(&probe_path, writer_options()).unwrap();
    probe.add_path_with(&src, level(5)).unwrap();
    probe.finish().unwrap();
    let packed = {
        let reader = ArchiveReader::open(&probe_path).unwrap();
        let id = reader.unique_entry("big.txt").unwrap();
        reader.entry(id).unwrap().packed_size()
    };
    // End the encrypted spill exactly at the second EOF. The buffered
    // member must link back to the spill, not start an independent set.
    let overhead = 7 + 21 + "big.txt".len() as u64;
    let sizes = [overhead + packed / 3, overhead + packed - packed / 3, 1024];
    let mut writer =
        ArchiveWriter::create_with(&path, writer_options().password("pw").volume_sizes(sizes))
            .unwrap();
    writer.add_path_with(&src, level(5)).unwrap();
    writer.add_bytes("tail", b"after spill").unwrap();
    let report = writer.finish().unwrap();
    assert_eq!(report.volume_paths().len(), 3);
    for (volume, expected) in report.volume_paths()[..2].iter().zip(sizes) {
        assert_eq!(std::fs::metadata(volume).unwrap().len(), expected);
    }

    let mut reader = ArchiveReader::open_with(&path, OpenOptions::new().password("pw")).unwrap();
    let id = reader.unique_entry("big.txt").unwrap();
    let entry = reader.entry(id).unwrap();
    assert_ne!(entry.method(), 0, "the split member must stay compressed");
    assert_eq!(entry.packed_size(), packed, "packed size across volumes");
    assert_eq!(reader.read_entry(id).unwrap(), payload);
    let tail = reader.unique_entry("tail").unwrap();
    assert_eq!(reader.read_entry(tail).unwrap(), b"after spill");
}

/// Compressed solid chains keep their window across volume boundaries, and
/// the RAR13 cipher is one stream over each member's packed data.
#[test]
fn rar13_multivolume_solid_and_encrypted_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mv.rar");
    let first = pseudo_random(24_000);
    let second = pseudo_random(9_000);
    let third = pseudo_random(7_000);

    let mut writer = ArchiveWriter::create_with(
        &path,
        writer_options()
            .solid_mode(SolidMode::Continuous)
            .password("pw")
            .volume_size(6_000),
    )
    .unwrap();
    writer.add_bytes_with("a.txt", &first, level(5)).unwrap();
    writer.add_bytes_with("b.txt", &second, level(5)).unwrap();
    writer.add_bytes_with("c.txt", &third, level(5)).unwrap();
    let report = writer.finish().unwrap();
    assert!(report.volume_paths().len() >= 2);

    let mut reader = ArchiveReader::open_with(&path, OpenOptions::new().password("pw")).unwrap();
    assert_eq!(reader.entries().count(), 3);
    for (name, expected) in [("a.txt", &first), ("b.txt", &second), ("c.txt", &third)] {
        let id = reader.unique_entry(name).unwrap();
        assert_eq!(&reader.read_entry(id).unwrap(), expected, "{name}");
    }

    let error = ArchiveReader::open(&path)
        .and_then(|mut plain| {
            let id = plain.unique_entry("a.txt").unwrap();
            plain.read_entry(id)
        })
        .unwrap_err();
    assert!(matches!(error, RarError::Encrypted(_)), "{error:?}");
}

/// The archive comment lives in the first volume's main header; directories
/// and empty members move to the next volume when their header no longer
/// fits.
#[test]
fn rar13_multivolume_comment_directories_and_empty_members() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mv.rar");
    let comment = b"multi-volume comment".to_vec();
    let data = pseudo_random(18_000);

    let mut writer =
        ArchiveWriter::create_with(&path, writer_options().volume_size(4_000)).unwrap();
    writer.set_archive_comment(comment.clone()).unwrap();
    writer.add_bytes_with("first.txt", &data, level(5)).unwrap();
    writer.add_bytes_with("empty.bin", &[], level(5)).unwrap();
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    writer.add_directory_as(&sub, "sub").unwrap();
    let report = writer.finish().unwrap();
    assert!(report.volume_paths().len() >= 2);

    let mut reader = ArchiveReader::open(&path).unwrap();
    assert_eq!(reader.comment().unwrap(), Some(comment));
    let names: Vec<String> = reader
        .entries()
        .map(|entry| entry.name().to_string())
        .collect();
    assert_eq!(names, ["first.txt", "empty.bin", "sub/"]);
    let id = reader.unique_entry("first.txt").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), data);
    let id = reader.unique_entry("empty.bin").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), Vec::<u8>::new());
}

/// The legacy `.rNN` naming tops out at 901 volumes; larger sets are
/// rejected cleanly and leave no staged files behind.
#[test]
fn rar13_multivolume_rejects_sets_beyond_the_naming_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("huge.rar");
    let data = repetitive(b"many tiny volumes; ", 6_000);

    let mut writer = ArchiveWriter::create_with(&path, writer_options().volume_size(64)).unwrap();
    let error = writer
        .add_bytes_with("big.bin", &data, level(0))
        .expect_err("volume naming must be bounded");
    assert!(matches!(error, RarError::InvalidOption(_)), "{error:?}");
    assert!(!path.exists(), "a failed create must leave no archive");
    assert!(
        std::fs::read_dir(dir.path()).unwrap().next().is_none(),
        "staged volumes must be cleaned up"
    );
}

/// A volume smaller than one member header is rejected with a clear error.
#[test]
fn rar13_multivolume_rejects_volumes_below_the_header_size() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tiny.rar");
    let mut writer = ArchiveWriter::create_with(&path, writer_options().volume_size(30)).unwrap();
    let error = writer
        .add_bytes_with("member.bin", b"payload", level(0))
        .expect_err("volume size must fit a header");
    assert!(matches!(error, RarError::InvalidOption(_)), "{error:?}");
    assert!(!path.exists());
}

/// A first volume that would hold only the main header is rejected: official
/// tools start at `.rar` and would report "No files to extract".
#[test]
fn rar13_multivolume_rejects_a_memberless_first_volume() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mv.rar");
    let mut writer = ArchiveWriter::create_with(&path, writer_options().volume_size(130)).unwrap();
    writer.set_archive_comment(pseudo_random(100)).unwrap();
    let error = writer
        .add_bytes_with("member.bin", b"payload", level(0))
        .expect_err("the first member must fit in volume 1");
    assert!(matches!(error, RarError::InvalidOption(_)), "{error:?}");
    assert!(!path.exists(), "a failed create must leave no archive");
    assert!(
        std::fs::read_dir(dir.path()).unwrap().next().is_none(),
        "staged volumes must be cleaned up"
    );
}

/// Pre-RAR3 solid chains are position-derived: STORE members and directory
/// entries must not drop the shared encoder (the reader keeps its window
/// across them), so the members after them still decode.
#[test]
fn rar13_solid_survives_store_and_directory_members() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chain.rar");
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let first = repetitive(b"alpha block; ", 300);
    let stored = pseudo_random(4_000);
    let last = repetitive(b"alpha block; ", 40);

    let mut writer =
        ArchiveWriter::create_with(&path, writer_options().solid_mode(SolidMode::Continuous))
            .unwrap();
    writer.add_bytes_with("a.txt", &first, level(5)).unwrap();
    writer.add_bytes_with("b.bin", &stored, level(0)).unwrap();
    writer.add_directory_as(&sub, "sub").unwrap();
    writer.add_bytes_with("c.txt", &last, level(5)).unwrap();
    writer.finish().unwrap();

    let mut reader = ArchiveReader::open(&path).unwrap();
    for (name, expected) in [("a.txt", &first), ("b.bin", &stored), ("c.txt", &last)] {
        let id = reader.unique_entry(name).unwrap();
        assert_eq!(&reader.read_entry(id).unwrap(), expected, "{name}");
    }
}

#[test]
fn rar13_append_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("append.rar");
    let mut writer = ArchiveWriter::create_with(&path, writer_options()).unwrap();
    writer.add_bytes_with("a.txt", b"data", level(5)).unwrap();
    writer.finish().unwrap();

    let error = ArchiveWriter::append(&path).unwrap_err();
    assert!(matches!(error, RarError::Unsupported(_)), "{error:?}");
}

#[test]
fn rar5_rejects_a_queued_archive_comment() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rar5.rar");
    let mut writer = ArchiveWriter::create_with(&path, WriterOptions::new()).unwrap();
    let error = writer.set_archive_comment(b"nope".to_vec()).unwrap_err();
    assert!(matches!(error, RarError::Unsupported(_)), "{error:?}");
}

/// Rewrite the first `prefix_len` bytes of `source` in place on the first
/// positive progress event. Returns the callback and the fired flag.
fn rewrite_prefix_on_first_progress(
    source: &std::path::Path,
    prefix_len: usize,
    seed: u64,
) -> (
    impl Fn(u64, u64) + Send + Sync + 'static,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let source = source.to_path_buf();
    let fired = std::sync::Arc::new(AtomicBool::new(false));
    let fired_cb = fired.clone();
    let callback = move |done: u64, _total: u64| {
        if done > 0 && !fired_cb.swap(true, Ordering::SeqCst) {
            use std::io::{Seek, SeekFrom, Write};
            let mut state = seed;
            let mut replacement = Vec::with_capacity(prefix_len);
            for _ in 0..prefix_len {
                state ^= state >> 12;
                state ^= state << 25;
                state ^= state >> 27;
                replacement.push((state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u8);
            }
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .open(&source)
                .unwrap();
            file.seek(SeekFrom::Start(0)).unwrap();
            file.write_all(&replacement).unwrap();
            file.flush().unwrap();
        }
    };
    (callback, fired)
}

/// RAR13's large-member streaming path computes its rolling checksum on the
/// same source read that produces the payload (snapshot for STORE, encoder
/// reader for compressed members); a mid-write rewrite must not leave a stale
/// header checksum.
#[test]
fn rar13_streamed_store_checksum_follows_a_source_rewritten_mid_write() {
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let size = 66 * 1024 * 1024usize;
    let src = dir.path().join("race.bin");
    let mut payload = Vec::with_capacity(size);
    let mut state = 0x9E37_9B97_7F4A_7C15u64;
    for _ in 0..size {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        payload.push((state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u8);
    }
    std::fs::write(&src, &payload).unwrap();

    let store_path = dir.path().join("race-store.rar");
    let (callback, fired) =
        rewrite_prefix_on_first_progress(&src, 4 * 1024 * 1024, 0x1234_5678_9ABC_DEF0);
    let mut writer = ArchiveWriter::create_with(
        &store_path,
        writer_options().password("pw").with_progress(callback),
    )
    .unwrap();
    writer.add_path_with(&src, level(0)).unwrap();
    writer.finish().unwrap();
    assert!(fired.load(Ordering::SeqCst), "progress callback must fire");
    let mut reader =
        ArchiveReader::open_with(&store_path, OpenOptions::new().password("pw")).unwrap();
    let id = reader.unique_entry("race.bin").unwrap();
    assert_eq!(reader.entry(id).unwrap().method(), 0);
    let report = reader.verify().unwrap();
    assert!(
        report.is_ok(),
        "streamed STORE checksum must match the stored bytes: {:?}",
        report.failures()
    );
}

#[test]
fn rar13_streamed_compressed_checksum_follows_a_source_rewritten_mid_write() {
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let size = 66 * 1024 * 1024usize;
    let src = dir.path().join("race.txt");
    let block = b"streamed rar13 compressed member payload 0123456789abcdef\n";
    let mut payload = Vec::with_capacity(size);
    while payload.len() < size {
        payload.extend_from_slice(block);
    }
    payload.truncate(size);
    std::fs::write(&src, &payload).unwrap();

    let path = dir.path().join("race-compressed.rar");
    let (callback, fired) =
        rewrite_prefix_on_first_progress(&src, 4 * 1024 * 1024, 0x0FED_CBA9_8765_4321);
    let mut writer =
        ArchiveWriter::create_with(&path, writer_options().with_progress(callback)).unwrap();
    writer.add_path_with(&src, level(1)).unwrap();
    writer.finish().unwrap();
    assert!(fired.load(Ordering::SeqCst), "progress callback must fire");
    let mut reader = ArchiveReader::open(&path).unwrap();
    let id = reader.unique_entry("race.txt").unwrap();
    assert_ne!(
        reader.entry(id).unwrap().method(),
        0,
        "compressible streamed member must stay compressed"
    );
    let report = reader.verify().unwrap();
    assert!(
        report.is_ok(),
        "streamed compressed checksum must match the payload: {:?}",
        report.failures()
    );
}

#[test]
fn rar13_boundary_rolls_link_every_volume_and_append_leaves_set_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("boundary.rar");
    // 7-byte main header + 22-byte fragment header + 995 bytes per volume.
    let data = pseudo_random(2 * 995);
    let mut writer = ArchiveWriter::create_with(&path, writer_options().volume_size(1024)).unwrap();
    writer.add_bytes_with("a", &data, level(0)).unwrap();
    writer.add_bytes_with("empty", b"", level(0)).unwrap();
    let report = writer.finish().unwrap();
    let volumes = report.volume_paths();
    assert_eq!(volumes.len(), 3);
    let mut reader = ArchiveReader::open(&path).unwrap();
    assert_eq!(reader.confirmed_volume_paths(), volumes);
    let id = reader.unique_entry("a").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), data);
    let id = reader.unique_entry("empty").unwrap();
    assert!(reader.read_entry(id).unwrap().is_empty());
    drop(reader);
    let snapshot = || {
        volumes
            .iter()
            .map(|p| std::fs::read(p).unwrap())
            .collect::<Vec<_>>()
    };
    let before = snapshot();
    for volume in volumes {
        let err = ArchiveWriter::append(volume).unwrap_err();
        assert!(matches!(err, RarError::Unsupported(_)), "{err:?}");
        assert_eq!(snapshot(), before);
    }
    std::fs::remove_file(&volumes[2]).unwrap();
    assert!(matches!(
        ArchiveReader::open(&path),
        Err(RarError::MissingVolume { .. })
    ));
}

#[test]
fn rar13_repeated_rolls_use_the_latest_tail_and_repeat_the_last_volume_size() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rolls.rar");
    let mut writer = ArchiveWriter::create_with(
        &path,
        writer_options()
            .volume_sizes([1024, 512, 128])
            .password("pw"),
    )
    .unwrap();
    // A one-byte name costs 22 bytes. The first two volumes carry `a`;
    // each subsequent volume starts with a 22-byte empty continuation.
    let a = pseudo_random(1024 + 512 - 2 * (7 + 22));
    let b = pseudo_random(128 - 7 - 2 * 22);
    let members = [("a", a.as_slice()), ("b", b.as_slice()), ("c", b"tail")];
    for (name, data) in members {
        writer.add_bytes_with(name, data, level(0)).unwrap();
    }
    let report = writer.finish().unwrap();
    let volumes = report.volume_paths();
    assert_eq!(volumes.len(), 4);
    for (volume, size) in volumes.iter().zip([1024, 512, 128, 55]) {
        assert_eq!(std::fs::metadata(volume).unwrap().len(), size);
    }
    let mut reader = ArchiveReader::open_with(&path, OpenOptions::new().password("pw")).unwrap();
    assert_eq!(reader.confirmed_volume_paths(), volumes);
    for (name, data) in members {
        let id = reader.unique_entry(name).unwrap();
        assert_eq!(reader.read_entry(id).unwrap(), data);
    }
}

#[test]
fn rar13_roll_rejects_a_smaller_volume_without_room_for_both_headers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("small.rar");
    let mut writer =
        ArchiveWriter::create_with(&path, writer_options().volume_sizes([1024, 51])).unwrap();
    writer
        .add_bytes_with("a", &pseudo_random(995), level(0))
        .unwrap();
    // 7 + 22 + 22 fits, but a nonempty member needs one payload byte too.
    let err = writer.add_bytes("b", b"x").unwrap_err();
    assert!(matches!(err, RarError::InvalidOption(_)), "{err:?}");
    drop(writer);
    assert!(!path.exists());
    assert!(!path.with_extension("r00").exists());
}

#[test]
fn rar13_standalone_does_not_import_a_neighboring_archive() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("single.rar");
    for (extension, name) in [("rar", "first"), ("r00", "unrelated")] {
        let mut writer =
            ArchiveWriter::create_with(path.with_extension(extension), writer_options()).unwrap();
        writer.add_bytes(name, b"data").unwrap();
        writer.finish().unwrap();
    }
    let reader = ArchiveReader::open(&path).unwrap();
    assert!(!reader.is_volume_set());
    assert_eq!(reader.entries().count(), 1);
    reader.unique_entry("first").unwrap();
    drop(reader);
    // A marked volume set must not absorb a standalone archive either.
    let set = dir.path().join("set.rar");
    let mut writer = ArchiveWriter::create_with(&set, writer_options().volume_size(1024)).unwrap();
    writer
        .add_bytes_with("split", &pseudo_random(1500), level(0))
        .unwrap();
    writer.finish().unwrap();
    std::fs::copy(&path, set.with_extension("r01")).unwrap();
    let reader = ArchiveReader::open(&set).unwrap();
    assert_eq!(reader.confirmed_volume_paths().len(), 2);
    assert_eq!(reader.entries().count(), 1);
    reader.unique_entry("split").unwrap();
}

#[test]
fn rar13_rejects_directory_payload_and_oversized_empty_volume_header() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid.rar");
    let mut writer = ArchiveWriter::create_with(&path, writer_options()).unwrap();
    assert!(matches!(
        writer.add_bytes("dir/", b"not empty"),
        Err(RarError::InvalidOption(_))
    ));
    assert!(!path.exists());
    let src = dir.path().join("source");
    std::fs::write(&src, b"file data").unwrap();
    let mut writer = ArchiveWriter::create_with(&path, writer_options()).unwrap();
    assert!(matches!(
        writer.add_path_as(&src, "dir/"),
        Err(RarError::InvalidOption(_))
    ));
    assert!(!path.exists());
    let mut writer = ArchiveWriter::create_with(&path, writer_options().volume_size(8)).unwrap();
    writer.set_archive_comment(b"too long".to_vec()).unwrap();
    assert!(matches!(writer.finish(), Err(RarError::InvalidOption(_))));
    assert!(!path.exists());
}

#[test]
fn rar13_rejects_an_archive_comment_after_the_first_member() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("late.rar");
    let mut writer = ArchiveWriter::create_with(&path, writer_options()).unwrap();
    writer.add_bytes("a", b"data").unwrap();
    writer.set_archive_comment(b"late".to_vec()).unwrap();
    assert!(matches!(writer.finish(), Err(RarError::InvalidOption(_))));
    assert!(!path.exists());
}
