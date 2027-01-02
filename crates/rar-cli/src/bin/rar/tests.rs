use crate::args::parse_size;
use crate::runtime::CliContext;
use crate::transaction::Target;

#[test]
fn size_parsing_checks_multiplication_overflow() {
    assert_eq!(parse_size("2k"), Ok(2 * 1024));
    assert!(parse_size("18446744073709551615g").is_err());
}

#[test]
fn version_rotation_visits_each_slot_once_for_many_names() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("versions.rar");
    let mut writer = rar_rs::ArchiveWriter::create(&path).unwrap();
    let names: Vec<_> = (0..64).map(|i| format!("item{i}")).collect();
    for name in &names {
        writer.add_bytes(name, b"v2").unwrap();
        writer.add_bytes(&format!("{name};1"), b"v1").unwrap();
    }
    writer.finish().unwrap();
    let editor = rar_rs::ArchiveEditor::open(path).unwrap();
    for legacy in [false, true] {
        let mut visited = 0;
        let entries = editor.entries().inspect(|_| visited += 1);
        let plan = crate::edit::version_plan(entries, legacy, &names, "1").unwrap();
        assert_eq!(visited, names.len() * 2);
        assert_eq!(plan.len(), names.len() * if legacy { 2 } else { 1 });
    }
}

#[test]
fn failed_archive_transaction_preserves_original_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("archive.rar");
    let mut writer = rar_rs::ArchiveWriter::create(&archive).unwrap();
    writer.add_bytes("file", b"original").unwrap();
    writer.finish().unwrap();
    let before = std::fs::read(&archive).unwrap();
    let mut ctx = CliContext::new(None);
    let (target, _) = Target::inspect(&archive, None, &mut ctx).unwrap();
    let result = target.publish(&mut ctx, false, |staged, _| {
        std::fs::write(staged, b"damaged staged copy").unwrap();
        Err("injected append failure".into())
    });

    let error = result.err().expect("expected the injected failure");
    assert!(
        error.message().contains("injected append failure"),
        "{error:?}"
    );
    assert_eq!(std::fs::read(&archive).unwrap(), before);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn successful_archive_transaction_replaces_original_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("archive.rar");
    let mut ctx = CliContext::new(None);
    let mut writer = rar_rs::ArchiveWriter::create(&archive).unwrap();
    writer.add_bytes("file", b"original").unwrap();
    writer.finish().unwrap();
    let (target, _) = Target::inspect(&archive, None, &mut ctx).unwrap();
    target
        .publish(&mut ctx, true, |staged, _| {
            assert_eq!(staged.file_name(), archive.file_name());
            assert!(
                !staged.exists(),
                "must not clone the original before emission"
            );
            std::fs::write(staged, b"replacement")?;
            Ok(vec![staged.to_owned()])
        })
        .unwrap();

    assert_eq!(std::fs::read(&archive).unwrap(), b"replacement");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[cfg(any(unix, windows))]
#[test]
fn deferred_replacement_rejects_a_same_size_same_time_substitute() {
    use rar_rs::internal::staging::WriteFormat;
    use rar_rs::{ArchiveReader, ArchiveWriter, CompressionLevel, EditPlan, WriterOptions};
    use std::fs::{self, File};

    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("old.rar");
    let output = dir.path().join("new.rar");
    let input = dir.path().join("input");
    let mut writer = ArchiveWriter::create(&archive).unwrap();
    writer.add_bytes("item", b"before").unwrap();
    writer.finish().unwrap();
    let reader = ArchiveReader::open(&archive).unwrap();
    let id = reader.unique_entry("item").unwrap();
    fs::write(&input, b"planned").unwrap();
    let time = input.metadata().unwrap().modified().unwrap();
    let mut format = WriteFormat::resolve(WriterOptions::new(), Default::default()).unwrap();
    format
        .replace_file(id, CompressionLevel::try_from(0).unwrap(), &input)
        .unwrap();
    fs::rename(&input, dir.path().join("original")).unwrap();
    fs::write(&input, b"changed").unwrap();
    File::options()
        .write(true)
        .open(&input)
        .unwrap()
        .set_modified(time)
        .unwrap();
    let error = format
        .begin(&output, None, Some(reader), EditPlan::new(), None)
        .unwrap_err();
    assert!(
        error.to_string().contains("replacement file changed"),
        "{error}"
    );
    assert!(!output.exists());
    assert_eq!(fs::read(&input).unwrap(), b"changed");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn deferred_replacement_checks_each_input_at_emission_and_aborts_the_output() {
    use rar_rs::internal::staging::WriteFormat;
    use rar_rs::{ArchiveReader, ArchiveWriter, CompressionLevel, EditPlan, WriterOptions};
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("old.rar");
    let output = dir.path().join("new.rar");
    let mut writer = ArchiveWriter::create(&archive).unwrap();
    for name in ["first", "last"] {
        writer.add_bytes(name, b"before").unwrap();
        fs::write(dir.path().join(name), b"after").unwrap();
    }
    writer.finish().unwrap();
    let before = fs::read(&archive).unwrap();
    let reader = ArchiveReader::open(&archive).unwrap();
    let last = dir.path().join("last");
    let opts = WriterOptions::new().with_progress(move |done, _| {
        if done > 0 {
            fs::write(&last, b"different size").unwrap();
        }
    });
    let mut format = WriteFormat::resolve(opts, Default::default()).unwrap();
    for entry in reader.entries() {
        format
            .replace_file(
                entry.id(),
                CompressionLevel::try_from(0).unwrap(),
                &dir.path().join(entry.name()),
            )
            .unwrap();
    }
    let error = format
        .begin(&output, None, Some(reader), EditPlan::new(), None)
        .unwrap_err();
    assert!(
        error.to_string().contains("replacement file changed"),
        "{error}"
    );
    assert_eq!(fs::read(&archive).unwrap(), before);
    assert!(!output.exists());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn publication_refuses_a_partial_output_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("archive.rar");
    let mut ctx = CliContext::new(None);
    let (target, _) = Target::inspect(&archive, None, &mut ctx).unwrap();
    let result = target.publish(&mut ctx, true, |staged, _| {
        let first = staged.with_file_name("archive.part1.rar");
        std::fs::write(&first, b"first")?;
        std::fs::write(staged.with_file_name("archive.part2.rar"), b"last")?;
        Ok(vec![first])
    });
    assert!(result.is_err());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn fresh_publication_refuses_a_concurrent_disjoint_volume_layout() {
    for (ours, theirs) in [
        ("archive.rar", "archive.part1.rar"),
        ("archive.part1.rar", "archive.rar"),
        ("archive.part1.rar", "archive.part01.rar"),
        ("archive.part001.rar", "archive.r00"),
        ("archive.rar", "archive.part01.sfx"),
        ("archive.rar", "archive.part1.rev"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut ctx = CliContext::new(None);
        let (target, reader) = Target::inspect(&dir.join("archive.rar"), None, &mut ctx).unwrap();
        assert!(reader.is_none());
        let result = target.publish(&mut ctx, true, |staged, _| {
            let output = staged.with_file_name(ours);
            std::fs::write(&output, b"our set")?;
            std::fs::write(dir.join(theirs), b"winning publication")?;
            Ok(vec![output])
        });
        assert!(result.is_err(), "{ours} / {theirs}");
        assert_eq!(
            std::fs::read(dir.join(theirs)).unwrap(),
            b"winning publication"
        );
        assert_eq!(std::fs::read_dir(dir).unwrap().count(), 1);
    }
}

#[test]
fn archive_transaction_never_overwrites_a_concurrent_writer() {
    for existing in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("archive.rar");
        let mut ctx = CliContext::new(None);
        if existing {
            let mut writer = rar_rs::ArchiveWriter::create(&archive).unwrap();
            writer.add_bytes("file", b"original").unwrap();
            writer.finish().unwrap();
        }
        let (target, reader) = Target::inspect(&archive, None, &mut ctx).unwrap();
        assert_eq!(reader.is_some(), existing);
        let result = target.publish(&mut ctx, true, |staged, _| {
            std::fs::write(staged, b"our rewrite")?;
            std::fs::write(&archive, b"other writer")?;
            Ok(vec![staged.to_owned()])
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&archive).unwrap(), b"other writer");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}

#[cfg(any(unix, windows))]
#[test]
fn log_refuses_a_hardlink_to_an_installed_output() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("archive.rar");
    let alias = dir.path().join("alias");
    std::fs::write(&archive, b"archive").unwrap();
    std::fs::hard_link(&archive, &alias).unwrap();
    let spec = crate::log::LogSpec {
        archives: true,
        files: false,
        append: false,
        unicode: false,
        path: alias,
    };
    let outputs = std::slice::from_ref(&archive);
    assert!(crate::log::write_protected_logs(&[spec], outputs, &[], outputs).is_err());
    assert_eq!(std::fs::read(archive).unwrap(), b"archive");
}
