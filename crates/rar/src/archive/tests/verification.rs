//! Verification and source proof must see the very same physical payloads.
use crate::archive::RarArchive;
use crate::fs::evidence::HashSink;
use crate::{ArchiveReader, ReadOptions};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct CountReads(File, Arc<AtomicUsize>);

impl Read for CountReads {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buf)?;
        self.1.fetch_add(n, Ordering::Relaxed);
        Ok(n)
    }
}

impl Seek for CountReads {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.0.seek(from)
    }
}

impl Write for CountReads {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        panic!("verification must not write to the archive")
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn digest(data: &[u8]) -> Option<[u8; 32]> {
    let mut hash = HashSink::default();
    hash.write_all(data).unwrap();
    Some(hash.finish())
}

#[test]
fn staged_digests_share_one_read_including_duplicate_names_and_empty_slots() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("staged.rar");
    let mut writer = RarArchive::create_with_options(
        &path,
        crate::options::CreateOptions {
            blake2: true,
            password: Some("pw".into()),
            ..Default::default()
        },
    )
    .unwrap();
    // Cross both parallel thresholds. Mix pre-verified STORE slots with
    // payloads decoded by workers, plus an unrequested retained member.
    let size = 2 * 1024 * 1024 + 3;
    for i in 0..4u8 {
        writer.add_bytes("same", &vec![i; size], i % 2).unwrap();
    }
    writer.add_bytes("empty", b"", 0).unwrap();
    writer.close().unwrap();
    for threads in [1, 4] {
        let mut reader = ArchiveReader::open_with_password(&path, "pw").unwrap();
        let ids: Vec<_> = reader.entries().map(|e| e.id()).collect();
        let packed: u64 = reader.entries().map(|e| e.packed_size()).sum();
        let bytes = Arc::new(AtomicUsize::new(0));
        reader.archive.stream = Some(Box::new(CountReads(
            File::open(&path).unwrap(),
            bytes.clone(),
        )));
        let mut actual = HashMap::from([
            (ids[3], None),
            (ids[0], None),
            (ids[2], None),
            (ids[4], None),
        ]);
        let options = ReadOptions::new().thread_count(threads.into());
        let report = reader.verify_with_digests(options, &mut actual).unwrap();
        assert_eq!(report.passed(), 5);
        assert_eq!(bytes.load(Ordering::Relaxed) as u64, packed);
        assert_eq!(actual.len(), 4);
        for i in [0, 2, 3] {
            assert_eq!(actual[&ids[i]], digest(&vec![i as u8; size]));
        }
        assert_eq!(actual[&ids[4]], digest(&[]));
    }
}

#[test]
fn staged_digests_never_survive_failure_or_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("staged.rar");
    let mut writer = RarArchive::create_with_options(&path, Default::default()).unwrap();
    writer.add_bytes("bad", b"stored bytes", 0).unwrap();
    writer.add_bytes("good", b"check me too", 0).unwrap();
    writer.close().unwrap();
    let mut reader = ArchiveReader::open(&path).unwrap();
    let stale = reader.unique_entry("bad").unwrap();
    let mut actual = HashMap::from([(stale, None)]);
    assert!(
        reader
            .verify_with_digests(Default::default(), &mut actual)
            .unwrap()
            .is_ok()
    );
    assert_eq!(actual[&stale], digest(b"stored bytes"));
    drop(reader);
    let mut data = std::fs::read(&path).unwrap();
    let pos = data.windows(12).position(|b| b == b"stored bytes").unwrap();
    data[pos] ^= 1;
    std::fs::write(&path, data).unwrap();
    let mut reader = ArchiveReader::open(&path).unwrap();
    let bad = reader.unique_entry("bad").unwrap();
    let good = reader.unique_entry("good").unwrap();
    actual.insert(bad, Some([0; 32]));
    actual.insert(good, None);
    let report = reader
        .verify_with_digests(Default::default(), &mut actual)
        .unwrap();
    assert_eq!(report.failed(), 1);
    assert_eq!(report.failures()[0].entry_id(), bad);
    assert_eq!(actual[&bad], None);
    assert_eq!(actual[&stale], None);
    assert_eq!(actual[&good], digest(b"check me too"));
}
