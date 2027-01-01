use std::fs::OpenOptions as FsOpenOptions;
use std::io::{Seek, SeekFrom, Write};

use rar_rs::{
    ArchiveReader, ArchiveVersion, ArchiveWriter, CancelToken, CompressionLevel, EntryWriteOptions,
    ErrorCode, ExtractErrorPolicy, ExtractOptions, OpenOptions, RarError, ReadOptions,
    SalvageOptions, ScanStrategy, SolidMode, WriterOptions,
};

struct FailAfter {
    remaining: usize,
}

impl Write for FailAfter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            return Err(std::io::Error::other("injected writer failure"));
        }
        let written = buf.len().min(self.remaining);
        self.remaining -= written;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn quick_open_presence_is_an_archive_property() {
    let dir = tempfile::tempdir().expect("tempdir");
    let with_record = dir.path().join("with-qo.rar");
    let without_record = dir.path().join("without-qo.rar");

    let mut writer =
        ArchiveWriter::create_with(&with_record, WriterOptions::default().quick_open(true))
            .expect("create archive with quick-open");
    writer
        .add_bytes_with("payload.bin", &[7u8; 8192], EntryWriteOptions::new())
        .expect("add payload");
    writer.finish().expect("close archive");

    let mut writer = ArchiveWriter::create(&without_record).expect("create plain archive");
    writer
        .add_bytes_with("payload.bin", b"x", EntryWriteOptions::new())
        .expect("add payload");
    writer.finish().expect("close archive");

    let with = ArchiveReader::open(&with_record).expect("open -qo archive");
    assert!(with.has_quick_open());
    let without = ArchiveReader::open(&without_record).expect("open plain archive");
    assert!(!without.has_quick_open());

    let rar4_path = dir.path().join("legacy.rar");
    let mut writer = ArchiveWriter::create_with(
        &rar4_path,
        WriterOptions::new().compression(ArchiveVersion::V29),
    )
    .expect("create RAR4 archive");
    writer
        .add_bytes_with("payload.bin", b"x", EntryWriteOptions::new())
        .expect("add payload");
    writer.finish().expect("close archive");
    let rar4 = ArchiveReader::open(&rar4_path).expect("open RAR4 archive");
    assert!(!rar4.has_quick_open(), "RAR4 has no quick-open record");
}

fn create_duplicate_archive(path: &std::path::Path) {
    let opts = EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0u8).unwrap());
    let mut archive = ArchiveWriter::create_with(path, WriterOptions::default().quick_open(true))
        .expect("create archive");
    archive
        .add_bytes_with("same.bin", b"first payload", opts)
        .expect("add first duplicate");
    archive
        .add_bytes_with("same.bin", b"second payload", opts)
        .expect("add second duplicate");
    archive.finish().expect("close archive");
}

#[test]
fn duplicate_entries_are_addressable_by_id() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("duplicates.rar");
    create_duplicate_archive(&path);

    let mut legacy = ArchiveReader::open(&path).expect("legacy open");
    let first = legacy
        .entries_named("same.bin")
        .next()
        .expect("legacy first duplicate")
        .id();
    assert_eq!(
        legacy.read_entry(first).expect("legacy read"),
        b"first payload"
    );

    let mut reader = ArchiveReader::open(&path).expect("typed open");
    let ids: Vec<_> = reader
        .entries_named("same.bin")
        .map(|entry| entry.id())
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    assert_eq!(
        reader.entry(ids[0]).expect("first metadata").name(),
        "same.bin"
    );
    assert_eq!(
        reader.entry(ids[1]).expect("second metadata").name(),
        "same.bin"
    );

    assert_eq!(
        reader.read_entry(ids[0]).expect("read first"),
        b"first payload"
    );
    assert_eq!(
        reader.read_entry(ids[1]).expect("read second"),
        b"second payload"
    );

    let mut first_copy = Vec::new();
    let mut second_copy = Vec::new();
    reader
        .copy_entry_to(ids[0], &mut first_copy)
        .expect("copy first");
    reader
        .copy_entry_to_with(ids[1], &mut second_copy, rar_rs::ReadOptions::default())
        .expect("copy second");
    assert_eq!(first_copy, b"first payload");
    assert_eq!(second_copy, b"second payload");

    let output = dir.path().join("output");
    let first_path = reader
        .extract_entry(ids[0], &output)
        .expect("extract first");
    let second_path = reader
        .extract_entry_with(ids[1], &output, {
            rar_rs::ExtractOptions::new().existing_files(rar_rs::ExistingFilePolicy::Rename)
        })
        .expect("extract second");
    assert_ne!(first_path, second_path);
    assert_eq!(
        std::fs::read(first_path).expect("read first output"),
        b"first payload"
    );
    assert_eq!(
        std::fs::read(second_path).expect("read second output"),
        b"second payload"
    );
}

/// `-or` numbers collisions `name(N).ext`; the suffix must not nest across
/// successive collisions (`a(1)(2).txt` is wrong, `a(2).txt` is right).
#[test]
fn auto_rename_numbers_without_nesting_the_suffix() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("dups.rar");
    let opts = EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0u8).unwrap());
    {
        let mut archive = ArchiveWriter::create(&path).expect("create archive");
        for byte in *b"abc" {
            archive
                .add_bytes_with("same.bin", &[byte; 16], opts)
                .expect("add duplicate");
        }
        archive.finish().expect("close archive");
    }

    let output = dir.path().join("output");
    let mut reader = ArchiveReader::open(&path).expect("open");
    let report = reader
        .extract_all_with(&output, {
            rar_rs::ExtractOptions::new().existing_files(rar_rs::ExistingFilePolicy::Rename)
        })
        .expect("extract");
    let names: Vec<String> = report
        .written()
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        ["same.bin", "same(1).bin", "same(2).bin"],
        "collision suffixes must be numbered, not nested"
    );
    assert_eq!(
        std::fs::read(output.join("same(2).bin")).unwrap(),
        [b'c'; 16]
    );
}

fn assert_solid_reader_recovers_after_writer_failure(version: ArchiveVersion, file_name: &str) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join(file_name);
    let common = b"shared solid dictionary content with enough repetition\n".repeat(4_096);
    let payloads = [
        [common.as_slice(), b"first member\n"].concat(),
        [common.as_slice(), b"second member\n"].concat(),
        [common.as_slice(), b"third member\n"].concat(),
    ];

    let source_dir = dir.path().join("src");
    std::fs::create_dir(&source_dir).expect("create source directory");
    let mut archive = ArchiveWriter::create_with(
        &path,
        WriterOptions::default()
            .compression(version)
            .solid_mode(SolidMode::Continuous),
    )
    .expect("create solid archive");
    let opts = EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3u8).unwrap());
    for (name, payload) in ["a.txt", "b.txt", "c.txt"].into_iter().zip(&payloads) {
        let source = source_dir.join(name);
        std::fs::write(&source, payload).expect("write solid source");
        archive
            .add_path_with(&source, opts)
            .expect("add solid member");
    }
    archive.finish().expect("close solid archive");

    let mut reader =
        ArchiveReader::open(&path).unwrap_or_else(|err| panic!("open {file_name}: {err}"));
    let entries: Vec<_> = reader.entries().collect();
    assert_eq!(entries.len(), 3, "{file_name}");
    assert!(entries[1].metadata().comp_solid(), "{file_name}");
    assert_ne!(entries[1].metadata().method(), 0, "{file_name}");
    let ids: Vec<_> = entries.into_iter().map(|entry| entry.id()).collect();

    let mut failing = FailAfter { remaining: 64 };
    let error = reader
        .copy_entry_to(ids[1], &mut failing)
        .expect_err("injected writer must fail");
    assert!(
        error.to_string().contains("injected writer failure"),
        "{file_name}: {error}"
    );

    assert_eq!(
        reader
            .read_entry(ids[2])
            .expect("later solid member must restart and decode"),
        payloads[2],
        "{file_name}"
    );
}

#[test]
fn rar5_solid_reader_recovers_after_writer_failure() {
    assert_solid_reader_recovers_after_writer_failure(ArchiveVersion::V50, "solid-rar5.rar");
}

#[test]
fn rar4_solid_reader_recovers_after_writer_failure() {
    assert_solid_reader_recovers_after_writer_failure(ArchiveVersion::V29, "solid-rar4.rar");
}

#[test]
fn entry_ids_are_reader_scoped_and_unique_lookup_detects_duplicates() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("reader-options.rar");
    create_duplicate_archive(&path);

    let full_options = OpenOptions::new()
        .password("unused")
        .scan_strategy(ScanStrategy::Full);
    let full_reader = ArchiveReader::open_with(&path, full_options).expect("full password open");
    let foreign_id = full_reader.entries().next().expect("entry").id();

    let quick_options = OpenOptions::new()
        .scan_strategy(ScanStrategy::PreferQuickOpen)
        .password("unused");
    let quick_reader = ArchiveReader::open_with(&path, quick_options).expect("quick password open");

    assert!(matches!(
        quick_reader.entry(foreign_id),
        Err(RarError::StaleEntryId)
    ));
    assert!(matches!(
        quick_reader.unique_entry("same.bin"),
        Err(RarError::AmbiguousMember {
            name,
            matches: 2
        }) if name == "same.bin"
    ));

    let entry = {
        let query = String::from("same.bin");
        quick_reader.entries_named(&query).next().expect("entry")
    };
    assert_eq!(entry.name(), "same.bin");
}

#[test]
fn verification_resolves_only_unambiguous_earlier_payloads() {
    use rar_rs::{RedirectMember, RedirectType::*};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("references.rar");
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer.add_bytes("original", b"real").unwrap();
    writer.add_bytes("duplicate", b"first").unwrap();
    for (name, kind, target) in [
        ("copy", FileCopy, "original"),
        ("chain", Hardlink, "copy"),
        ("symlink", UnixSymlink, "outside"),
        ("missing", FileCopy, "absent"),
        ("forward", Hardlink, "later"),
        ("self", FileCopy, "self"),
        ("indirect", Hardlink, "missing"),
        ("not-data", FileCopy, "symlink"),
        ("ambiguous", Hardlink, "duplicate"),
    ] {
        writer
            .add_redirect(RedirectMember::new(name, kind, target))
            .unwrap();
    }
    writer.add_bytes("later", b"late").unwrap();
    writer.add_bytes("duplicate", b"second").unwrap();
    writer.finish().unwrap();
    let mut reader = ArchiveReader::open(&path).unwrap();
    let report = reader.verify().unwrap();
    let failed: Vec<_> = report
        .failures()
        .iter()
        .map(|failure| reader.entry(failure.entry_id()).unwrap().metadata().name())
        .collect();
    assert_eq!(
        failed,
        [
            "missing",
            "forward",
            "self",
            "indirect",
            "not-data",
            "ambiguous"
        ]
    );
    // The target needn't be in the query. Conversely, searching the whole
    // catalog for a target name isn't sufficient if it only occurs later.
    let valid = reader.unique_entry("chain").unwrap();
    let bad = reader.unique_entry("forward").unwrap();
    let selected = reader.verify_ids(&[bad, valid, bad]).unwrap();
    assert_eq!((selected.checked(), selected.failed()), (3, 2));
    assert!(selected.failures().iter().all(|f| f.entry_id() == bad));
}

#[test]
fn verification_enforces_the_total_unpacked_limit() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("verification-limit.rar");
    create_numbered_archive(&path);
    let mut reader = ArchiveReader::open(&path).unwrap();
    let first = reader.unique_entry("f0.bin").unwrap();
    let options = ReadOptions::new().max_total_unpacked_bytes(Some(700));

    let error = reader.verify_with(options.clone()).unwrap_err();
    assert!(
        matches!(error, RarError::LimitExceeded { limit: 700, context }
        if context == "total unpacked size 1100 exceeds limit while verifying f1.bin")
    );
    assert!(
        reader
            .verify_ids_with(&[first], options.clone())
            .unwrap()
            .is_ok()
    );
    let error = reader
        .verify_ids_with(&[first, first], options)
        .unwrap_err();
    assert!(
        matches!(error, RarError::LimitExceeded { limit: 700, context }
        if context == "total unpacked size 800 exceeds limit while verifying f0.bin")
    );
}

#[test]
fn member_limits_fail_reads_and_extraction_but_are_reported_by_verification() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("member-limit.rar");
    create_numbered_archive(&path);
    let mut reader = ArchiveReader::open(&path).unwrap();
    let id = reader.unique_entry("f2.bin").unwrap();
    let options = ReadOptions::new().max_unpacked_bytes(Some(700));
    let mut output = Vec::new();
    let report = reader.verify_with(options.clone()).unwrap();
    assert_eq!(report.passed(), 2);
    assert_eq!(report.failed(), 1);
    assert_eq!(report.failures()[0].entry_id(), id);
    let errors = [
        reader.read_entry_with(id, options.clone()).unwrap_err(),
        reader
            .copy_entry_to_with(id, &mut output, options)
            .unwrap_err(),
        reader
            .extract_entry_with(
                id,
                dir.path(),
                ExtractOptions::new().max_unpacked_bytes(Some(700)),
            )
            .unwrap_err(),
        report.into_failures().pop().unwrap().into_error(),
    ];
    for error in errors {
        assert!(
            matches!(error, RarError::LimitExceeded { limit: 700, context }
            if context == "f2.bin: unpacked size 900 exceeds limit")
        );
    }
    assert!(output.is_empty());
    assert!(!dir.path().join("f2.bin").exists());
}

#[test]
fn invalid_limits_are_rejected_before_id_lookup_or_output_creation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid-limits.rar");
    create_numbered_archive(&path);
    let stale = ArchiveReader::open(&path)
        .unwrap()
        .unique_entry("f0.bin")
        .unwrap();
    let mut reader = ArchiveReader::open(&path).unwrap();
    let options = ReadOptions::new().max_total_unpacked_bytes(Some(0));
    for error in [
        reader.read_entry_with(stale, options.clone()).unwrap_err(),
        reader.verify_ids_with(&[stale], options).unwrap_err(),
    ] {
        assert_eq!(error.code(), ErrorCode::InvalidOption);
    }
    let output = dir.path().join("out");
    let options = ExtractOptions::new().max_disk_write_bytes(Some(0));
    let error = reader
        .extract_ids_with(&[stale], &output, options)
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidOption);
    assert!(!output.exists());
}

#[test]
fn selected_extraction_preflights_the_total_while_serial_extraction_charges_as_it_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("extraction-limit.rar");
    create_numbered_archive(&path);
    let mut reader = ArchiveReader::open(&path).unwrap();
    let ids = [
        reader.unique_entry("f0.bin").unwrap(),
        reader.unique_entry("f1.bin").unwrap(),
    ];
    let options = ExtractOptions::new().max_total_unpacked_bytes(Some(700));
    let selected = dir.path().join("selected");
    let all = dir.path().join("all");
    for error in [
        reader
            .extract_ids_with(&ids, &selected, options.clone())
            .unwrap_err(),
        reader.extract_all_with(&all, options).unwrap_err(),
    ] {
        assert!(
            matches!(error, RarError::LimitExceeded { limit: 700, context }
            if context == "total unpacked size 1100 exceeds limit while extracting f1.bin")
        );
    }
    assert!(!selected.join("f0.bin").exists());
    assert!(all.join("f0.bin").is_file());
    assert!(!all.join("f1.bin").exists());
}

#[test]
fn legacy_test_checks_each_duplicate_entry_by_index() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("duplicate-corruption.rar");
    create_duplicate_archive(&path);

    let reader = ArchiveReader::open(&path).expect("open for offsets");
    let ids: Vec<_> = reader
        .entries_named("same.bin")
        .map(|entry| entry.id())
        .collect();
    let second_offset = reader.entry(ids[1]).expect("second entry").data_offset();
    drop(reader);

    let mut file = FsOpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .expect("open archive for corruption");
    file.seek(SeekFrom::Start(second_offset))
        .expect("seek second payload");
    file.write_all(&[0xff]).expect("corrupt second payload");
    file.flush().expect("flush corruption");

    let mut reader = ArchiveReader::open(&path).expect("reopen typed reader");
    let report_ids: Vec<_> = reader
        .entries_named("same.bin")
        .map(|entry| entry.id())
        .collect();
    let report = reader.verify().expect("verify archive");
    assert_eq!(report.checked(), 2);
    assert_eq!(report.passed(), 1);
    assert_eq!(report.failed(), 1);
    assert!(!report.is_ok());
    assert_eq!(report.failures()[0].entry_id(), report_ids[1]);
    assert_eq!(report.failures()[0].error().code(), ErrorCode::CrcMismatch);

    let mut archive = ArchiveReader::open(&path).expect("reopen corrupted archive");
    let report = archive.verify().expect("test archive");
    assert_eq!((report.passed() + report.failed(), report.failed()), (2, 1));
}

/// Extraction reports the writer's own outcome: the selected subset is
/// written, a `-o-` rerun reports every member as skipped, and the listed
/// members are checked against the total unpacked cap like a whole-archive
/// extraction.
#[test]
fn extraction_reports_written_and_skipped_members() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("extraction-report.rar");
    create_duplicate_archive(&path);

    let mut reader = ArchiveReader::open(&path).expect("open reader");
    let ids: Vec<_> = reader
        .entries_named("same.bin")
        .map(|entry| entry.id())
        .collect();
    let output = dir.path().join("out");

    let error = reader
        .extract_ids_with(&ids, &output, {
            rar_rs::ExtractOptions::new().max_total_unpacked_bytes(Some(20))
        })
        .expect_err("the selected members must respect the total cap");
    assert!(matches!(error, RarError::LimitExceeded { limit: 20, .. }));

    let report = reader
        .extract_ids_with(&ids[..1], &output, ExtractOptions::default())
        .expect("extract the selected member");
    assert_eq!(report.written_count(), 1);
    assert_eq!(report.skipped_count(), 0);
    assert_eq!(report.written(), [output.join("same.bin")]);
    assert_eq!(
        std::fs::read(output.join("same.bin")).expect("read output"),
        b"first payload"
    );

    let report = reader
        .extract_all_with(&output, {
            rar_rs::ExtractOptions::new().existing_files(rar_rs::ExistingFilePolicy::Skip)
        })
        .expect("re-extract with skip-existing");
    assert_eq!(report.written_count(), 0);
    assert_eq!(report.skipped_count(), 2);
    assert!(report.written().is_empty());
    assert_eq!(
        report.skipped(),
        [output.join("same.bin"), output.join("same.bin")],
        "skipped members carry their resolved destination in archive order"
    );
    assert_eq!(
        std::fs::read(output.join("same.bin")).expect("kept output"),
        b"first payload"
    );
}

/// Three named members, for the progress tests that need a catalog whose
/// per-member sizes differ from its total.
fn create_numbered_archive(path: &std::path::Path) {
    let opts = EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0u8).unwrap());
    let mut archive = ArchiveWriter::create(path).expect("create archive");
    for (index, size) in [400usize, 700, 900].into_iter().enumerate() {
        archive
            .add_bytes_with(&format!("f{index}.bin"), &vec![b'x'; size], opts)
            .expect("add member");
    }
    archive.finish().expect("close archive");
}

#[test]
fn copy_restores_open_time_cancel_when_the_writer_panics() {
    struct PanickingWriter;
    impl Write for PanickingWriter {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            panic!("injected writer panic");
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("copy-scope.rar");
    create_numbered_archive(&path);
    let token = CancelToken::new();
    let mut reader =
        ArchiveReader::open_with(&path, OpenOptions::new().with_cancel(&token)).unwrap();
    let id = reader.unique_entry("f0.bin").unwrap();
    token.cancel();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        reader.copy_entry_to_with(
            id,
            &mut PanickingWriter,
            ReadOptions::new().with_cancel(CancelToken::new()),
        )
    }));
    let panic = result.unwrap_err();
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"injected writer panic"));
    assert!(matches!(
        reader.extract_all(dir.path().join("out")),
        Err(RarError::Cancelled)
    ));
}

#[cfg(feature = "parallel")]
#[test]
fn verify_parallel_reports_encrypted_payload_failures_by_id() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("encrypted-payloads.rar");
    let mut writer = ArchiveWriter::create_with(
        &path,
        WriterOptions::new().password("pw").encrypt_headers(false),
    )
    .unwrap();
    let bytes = vec![0x55; 2 * 1024 * 1024];
    for name in ["a", "b", "c", "d"] {
        writer.add_bytes(name, &bytes).unwrap();
    }
    writer.finish().unwrap();
    let mut reader = ArchiveReader::open(&path).unwrap();
    let ids: Vec<_> = reader.entries().map(|entry| entry.id()).collect();
    for threads in [1usize, 2] {
        let options = ReadOptions::new().thread_count(rar_rs::ThreadCount::from(threads));
        let report = reader.verify_with(options.clone()).unwrap();
        assert_eq!((report.checked(), report.failed()), (4, 4));
        for (failure, &id) in report.failures().iter().zip(&ids) {
            assert_eq!(failure.entry_id(), id);
            assert_eq!(failure.error().code(), ErrorCode::Encrypted);
        }
        let selected = [ids[2], ids[1], ids[2], ids[0]];
        let report = reader.verify_ids_with(&selected, options).unwrap();
        assert_eq!(
            report
                .failures()
                .iter()
                .map(|failure| failure.entry_id())
                .collect::<Vec<_>>(),
            selected
        );
    }
}

#[test]
fn verify_scopes_cancel_and_progress_to_one_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("verify-scope.rar");
    create_numbered_archive(&path);
    let token = CancelToken::new();
    let mut reader =
        ArchiveReader::open_with(&path, OpenOptions::new().with_cancel(&token)).unwrap();
    let seen = ProgressLog::default();
    let recorder = seen.clone();
    let options = ReadOptions::new()
        .with_cancel(CancelToken::new())
        .with_progress(move |done, total| {
            recorder.lock().unwrap().push((done, total));
        });
    token.cancel();
    let report = reader.verify_with(options).unwrap();
    assert_eq!(report.passed(), 3);
    assert!(matches!(
        reader.extract_all(dir.path().join("out")),
        Err(RarError::Cancelled)
    ));
    token.reset();
    assert_eq!(reader.verify().unwrap().passed(), 3);
    assert_eq!(*seen.lock().unwrap(), [(400, 400), (700, 700), (900, 900)]);
}

#[test]
fn cancelled_extraction_does_not_arm_the_next_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("extract-scope.rar");
    create_numbered_archive(&path);
    let mut reader = ArchiveReader::open(&path).unwrap();
    let ids = [reader.unique_entry("f1.bin").unwrap()];
    let out = dir.path().join("out");
    let token = CancelToken::new();
    token.cancel();
    let options = ExtractOptions::new().with_cancel(token);
    assert!(matches!(
        reader.extract_ids_with(&ids, &out, options),
        Err(RarError::Cancelled)
    ));
    reader.extract_ids(&ids, &out).unwrap();
    assert_eq!(std::fs::read(out.join("f1.bin")).unwrap(), vec![b'x'; 700]);
}

/// Every `(committed, total)` a counting sink was handed.
type ProgressLog = std::sync::Arc<std::sync::Mutex<Vec<(u64, u64)>>>;

/// Options whose progress sink records every `(committed, total)` it is handed.
fn counting_options() -> (ExtractOptions, ProgressLog) {
    let seen: ProgressLog = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorder = seen.clone();
    let options = ExtractOptions::new().with_progress(move |committed, total| {
        recorder.lock().expect("recorder").push((committed, total));
    });
    (options, seen)
}

/// The sink is borrowed, not consumed: `ExtractOptions` is `Clone` and its
/// documentation promises that a clone reports to the same callback, so a
/// second run with the same (or a cloned) options value must still report.
/// Taking the closure out of the shared sink made every later run silent.
#[test]
fn extraction_progress_survives_reuse_of_the_same_options_value() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("progress-reuse.rar");
    create_numbered_archive(&path);

    let (options, seen) = counting_options();

    let mut reader = ArchiveReader::open(&path).expect("open reader");
    reader
        .extract_all_with(dir.path().join("first"), options.clone())
        .expect("first extraction");
    let after_first = seen.lock().expect("recorder").len();
    assert!(after_first > 0, "the first run must report progress");

    let mut reader = ArchiveReader::open(&path).expect("reopen reader");
    reader
        .extract_all_with(dir.path().join("second"), options.clone())
        .expect("second extraction");
    let after_second = seen.lock().expect("recorder").len();
    assert!(
        after_second > after_first,
        "reusing the options value must keep reporting: the run consumed the sink"
    );

    // Each run counts from its own zero rather than continuing the first
    // run's committed total, so a consumer sees a full 0..100% sweep twice.
    let seen = seen.lock().expect("recorder").clone();
    let (second_run, first_run) = seen.split_at(after_first);
    assert_eq!(first_run.last().copied(), Some((2000, 2000)));
    assert_eq!(second_run.last().copied(), Some((2000, 2000)));
}

/// A filtered run reports against the **selected** members, not the whole
/// catalog, and reports at all — the id-selected path used to install no
/// tracker, so a filtered extraction (every CLI `x`/`e` run with a selector)
/// was silently mute.
#[test]
fn id_selected_extraction_reports_progress_over_the_selected_members() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("progress-subset.rar");
    create_numbered_archive(&path);

    let mut reader = ArchiveReader::open(&path).expect("open reader");
    let id = reader.unique_entry("f1.bin").expect("middle member");
    let selected_size = reader.entry(id).expect("metadata").unpacked_size();

    let (options, seen) = counting_options();
    reader
        .extract_ids_with(&[id], dir.path().join("out"), options)
        .expect("extract the selected member");

    let seen = seen.lock().expect("recorder").clone();
    assert_eq!(
        seen,
        vec![(selected_size, selected_size)],
        "the reported total is the selected member, not the whole catalog"
    );
}

/// `Collect` means the same thing on both extraction paths: a failing member
/// is recorded and the run continues. The id-selected path used to propagate
/// the first error regardless of the policy, so `Collect` silently behaved
/// like `Abort` whenever a selector was in play.
#[test]
fn collect_policy_collects_failures_on_the_id_selected_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("collect-subset.rar");
    create_duplicate_archive(&path);

    let reader = ArchiveReader::open(&path).expect("open reader");
    let ids: Vec<_> = reader
        .entries_named("same.bin")
        .map(|entry| entry.id())
        .collect();
    let second_offset = reader.entry(ids[1]).expect("second entry").data_offset();
    drop(reader);

    let mut file = FsOpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .expect("open archive for corruption");
    file.seek(SeekFrom::Start(second_offset))
        .expect("seek second payload");
    file.write_all(&[0xff]).expect("corrupt second payload");
    file.flush().expect("flush corruption");

    let output = dir.path().join("out");

    // A quick-open archive rotates its catalog token the moment the catalog
    // is rebuilt (the aborted run below does exactly that), so every phase
    // collects its ids from its own reader and never reuses an earlier set.
    let mut reader = ArchiveReader::open(&path).expect("reopen reader");
    let ids: Vec<_> = reader
        .entries_named("same.bin")
        .map(|entry| entry.id())
        .collect();
    let error = reader
        .extract_ids_with(&ids, &output, ExtractOptions::default())
        .expect_err("Abort stops at the first failing member");
    assert_eq!(error.code(), ErrorCode::CrcMismatch);

    let mut reader = ArchiveReader::open(&path).expect("reopen reader");
    let ids: Vec<_> = reader
        .entries_named("same.bin")
        .map(|entry| entry.id())
        .collect();
    let report = reader
        .extract_ids_with(&ids, &output, {
            rar_rs::ExtractOptions::new().error_policy(ExtractErrorPolicy::Collect)
        })
        .expect("Collect finishes the run");
    assert_eq!(report.failed_count(), 1, "the bad member is recorded");
    assert_eq!(report.failures()[0].name(), "same.bin");
    assert_eq!(report.failures()[0].error().code(), ErrorCode::CrcMismatch);
    assert_eq!(
        report.failures()[0].index(),
        1,
        "the failure carries the member's archive-order catalog index"
    );
    assert_eq!(report.written_count(), 1, "the intact member still landed");
}

#[test]
fn extract_names_selects_members_and_reports_missing_names() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("names.rar");
    let level = CompressionLevel::try_from(0u8).unwrap();
    let mut writer = ArchiveWriter::create(&path).expect("create");
    writer
        .add_bytes_with(
            "a.txt",
            b"a",
            EntryWriteOptions::new().compression_level(level),
        )
        .expect("add a");
    writer
        .add_bytes_with(
            "b.txt",
            b"b",
            EntryWriteOptions::new().compression_level(level),
        )
        .expect("add b");
    writer.finish().expect("close");

    let mut reader = ArchiveReader::open(&path).expect("open");
    let out = dir.path().join("out");
    let report = reader
        .extract_names(["b.txt"], &out)
        .expect("extract one named member");
    assert_eq!(report.written_count(), 1);
    assert_eq!(std::fs::read(out.join("b.txt")).expect("read b"), b"b");
    assert!(!out.join("a.txt").exists());

    let error = reader
        .extract_names(["missing.txt"], dir.path().join("out2"))
        .expect_err("missing name");
    assert!(
        matches!(error, RarError::MemberNotFound { .. }),
        "{error:?}"
    );
}

#[test]
fn open_error_names_the_archive_path() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("nope.rar");
    let error = ArchiveReader::open(&missing).expect_err("missing archive");
    let text = error.to_string();
    assert!(text.contains("nope.rar"), "{text}");
    assert!(text.contains("open "), "{text}");
    assert_eq!(error.code(), ErrorCode::Io);
    assert!(error.io_error().is_some());
}

#[test]
fn salvage_with_honours_the_kdf_ceiling() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("salvage-kdf.rar");
    {
        let mut writer = ArchiveWriter::create_with(
            &path,
            WriterOptions::default()
                .password("pw")
                .encrypt_headers(true)
                .kdf_strength(20),
        )
        .expect("create");
        writer
            .add_bytes_with("a.txt", b"hello", EntryWriteOptions::default())
            .expect("add");
        writer.finish().expect("finish");
    }

    // The default ceiling opens the archive and lists the member.
    let reader = ArchiveReader::open_salvage_with(&path, SalvageOptions::new().password("pw"))
        .expect("full salvage");
    assert_eq!(reader.entries().count(), 1);
    let reader = ArchiveReader::open_salvage_with_password(&path, "pw").expect("password shortcut");
    assert_eq!(reader.entries().count(), 1);

    // A lower ceiling refuses before the header key is derived.
    let error = ArchiveReader::open_salvage_with(
        &path,
        SalvageOptions::new().password("pw").max_kdf_strength(18),
    )
    .expect_err("salvage must apply the ceiling");
    assert!(
        matches!(error, RarError::LimitExceeded { .. }),
        "expected a limit error, got {error:?}"
    );
}

mod volume_ownership {
    use super::*;
    use std::path::{Path, PathBuf};

    fn write_set(dir: &Path, version: ArchiveVersion, recovery: u32) -> Vec<PathBuf> {
        let mut writer = ArchiveWriter::create_with(
            dir.join("set.rar"),
            WriterOptions::new()
                .compression(version)
                .volume_size(30_000)
                .recovery_volume_count(recovery),
        )
        .unwrap();
        writer
            .add_bytes_with(
                "data",
                &[42; 75_000],
                EntryWriteOptions::new()
                    .compression_level(CompressionLevel::try_from(0u8).unwrap()),
            )
            .unwrap();
        let data = writer.finish().unwrap().into_volume_paths();
        assert!(data.len() > 1);
        data
    }

    #[test]
    fn recovery_candidates_share_one_snapshot() {
        for version in [ArchiveVersion::V29, ArchiveVersion::V50] {
            let dir = tempfile::tempdir().unwrap();
            let data = write_set(dir.path(), version, 2);
            let valid = dir.path().join("set.part1.rev");
            let damaged = dir.path().join("set.part2.rev");
            assert!(valid.exists() && damaged.exists());
            std::fs::write(&damaged, b"bad").unwrap();
            std::fs::write(dir.path().join("unrelated.part3.rev"), b"bad").unwrap();
            let reader = ArchiveReader::open(data.last().unwrap()).unwrap();
            let report = reader.volume_ownership_report();
            assert!(report.recovery_check_attempted());
            assert_eq!(report.confirmed_data_paths(), data);
            assert_eq!(
                report.confirmed_recovery_paths(),
                std::slice::from_ref(&valid)
            );
            assert_eq!(report.diagnostics().len(), 1, "{report:?}");
            assert!(
                report.diagnostics()[0]
                    .to_string()
                    .contains("set.part2.rev")
            );
            assert_eq!(report.unconfirmed_recovery_paths(), [damaged]);
            assert!(report.unconfirmed_data_paths().is_empty());
            assert_eq!(report.confirmed_paths(), reader.confirmed_volume_paths());
            std::fs::remove_file(&valid).unwrap();
            assert_eq!(report.confirmed_recovery_paths(), [valid]);
        }
    }

    #[test]
    fn recovery_candidates_with_valid_headers_but_stale_parity_are_not_owned() {
        for version in [ArchiveVersion::V29, ArchiveVersion::V50] {
            let dir = tempfile::tempdir().unwrap();
            let data = write_set(dir.path(), version, 1);
            let reader = ArchiveReader::open(&data[0]).unwrap();
            // Leave the headers, lengths, zero tails and .rev files intact.
            let mut file = FsOpenOptions::new().write(true).open(&data[1]).unwrap();
            file.seek(SeekFrom::Start(15_000)).unwrap();
            file.write_all(&[0]).unwrap();
            drop(file);
            let report = reader.volume_ownership_report();
            assert_eq!(report.confirmed_paths(), data);
            assert_eq!(
                report.unconfirmed_recovery_paths(),
                [dir.path().join("set.part1.rev")]
            );
            assert_eq!(reader.confirmed_volume_paths(), data);
        }
    }

    #[test]
    fn cancellation_keeps_data_but_never_promotes_unchecked_recovery() {
        for version in [ArchiveVersion::V29, ArchiveVersion::V50] {
            let dir = tempfile::tempdir().unwrap();
            let data = write_set(dir.path(), version, 1);
            let cancel = rar_rs::CancelToken::new();
            let reader =
                ArchiveReader::open_with(&data[0], OpenOptions::new().with_cancel(cancel.clone()))
                    .unwrap();
            cancel.cancel();
            let report = reader.volume_ownership_report();
            assert_eq!(report.confirmed_paths(), data);
            assert_eq!(
                report.unconfirmed_recovery_paths(),
                [dir.path().join("set.part1.rev")]
            );
            assert!(
                matches!(report.diagnostics(), [RarError::Cancelled]),
                "{report:?}"
            );
            assert_eq!(reader.confirmed_volume_paths(), data);
        }
    }

    #[test]
    fn unrelated_suffix_cannot_claim_a_readable_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let data = write_set(dir.path(), ArchiveVersion::V50, 0);
        let suffix = dir.path().join(format!("set.part{}.rar", data.len() + 1));
        let standalone = dir.path().join("standalone.rar");
        create_duplicate_archive(&standalone);
        std::fs::rename(standalone, &suffix).unwrap();
        let prefix = ArchiveReader::open(&data[0])
            .unwrap()
            .volume_ownership_report();
        assert_eq!(prefix.confirmed_paths(), data);
        assert_eq!(
            prefix.unconfirmed_data_paths(),
            std::slice::from_ref(&suffix)
        );
        assert!(prefix.recovery_check_attempted());
        assert!(prefix.diagnostics().is_empty());
        // An explicit suffix beyond the end block must never open or
        // confer deletion rights over the completed prefix.
        assert!(matches!(
            ArchiveReader::open(&suffix),
            Err(rar_rs::RarError::Format(_))
        ));
    }
}
