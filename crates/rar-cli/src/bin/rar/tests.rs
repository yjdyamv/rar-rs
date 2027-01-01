use crate::args::parse_size;
use crate::runtime::CliContext;
use crate::transaction::Target;

#[test]
fn size_parsing_checks_multiplication_overflow() {
    assert_eq!(parse_size("2k"), Ok(2 * 1024));
    assert!(parse_size("18446744073709551615g").is_err());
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
            assert_eq!(std::fs::read(staged)?, std::fs::read(&archive)?);
            std::fs::write(staged, b"replacement")?;
            Ok(vec![staged.to_owned()])
        })
        .unwrap();

    assert_eq!(std::fs::read(&archive).unwrap(), b"replacement");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn publication_refuses_a_partial_output_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("archive.rar");
    let mut ctx = CliContext::new(None);
    let result = Target::fresh(&archive).publish(&mut ctx, true, |staged, _| {
        let first = staged.with_file_name("archive.part1.rar");
        std::fs::write(&first, b"first")?;
        std::fs::write(staged.with_file_name("archive.part2.rar"), b"last")?;
        Ok(vec![first])
    });
    assert!(result.is_err());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn archive_transaction_never_overwrites_a_concurrent_writer() {
    for existing in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("archive.rar");
        let mut ctx = CliContext::new(None);
        let target = if existing {
            let mut writer = rar_rs::ArchiveWriter::create(&archive).unwrap();
            writer.add_bytes("file", b"original").unwrap();
            writer.finish().unwrap();
            Target::inspect(&archive, None, &mut ctx).unwrap().0
        } else {
            Target::fresh(&archive)
        };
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
