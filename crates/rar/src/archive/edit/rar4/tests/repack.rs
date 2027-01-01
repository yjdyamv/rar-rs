use crate::archive::edit::rar4::layout::scan_layout;

use crate::archive::RarArchive;
use crate::format::rar4::MHD_SOLID;
use crate::recovery::legacy_rr::scan_protect;

use std::fs;
use std::io::{self, Cursor, Read, Seek, Write};

use crate::archive::edit::outcome::EditCommitState;

fn build_solid(path: &std::path::Path, payloads: &[(&str, &[u8])]) {
    let mut a = crate::archive::RarArchive::create_with_options(
        path,
        crate::options::CreateOptions {
            compression: crate::version::ArchiveVersion::V29,
            solid: crate::options::compression::SolidMode::Continuous,
            ..Default::default()
        },
    )
    .unwrap();
    for (name, data) in payloads {
        a.add_bytes(name, data, 3).unwrap();
    }
    a.close().unwrap();
}

fn make_text(n: usize) -> Vec<u8> {
    // NOTE: pure repeated lines only — sectioned content around ~460 KB
    // triggers a pre-existing solid-codec bug (see the ignored
    // regression test at the end of this module).
    let line = b"the quick brown fox jumps over the lazy dog 0123456789\n";
    let mut out = Vec::with_capacity(line.len() * n);
    for _ in 0..n {
        out.extend_from_slice(line);
    }
    out
}

/// Stored members declare `unp_ver 20` while the chain is `29`: that is not
/// a mixed generation, and deleting one still repacks the chain.
#[test]
fn delete_stored_member_of_solid_chain_repacks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("solid-stored.rar");
    let p1 = make_text(40_000);
    let p2 = vec![0x5a; 20_000];
    let p3 = make_text(10_000);
    {
        let mut a = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                compression: crate::version::ArchiveVersion::V29,
                solid: crate::options::compression::SolidMode::Continuous,
                ..Default::default()
            },
        )
        .unwrap();
        a.add_bytes("a.txt", &p1, 3).unwrap();
        a.add_bytes("b.bin", &p2, 0).unwrap();
        a.add_bytes("c.txt", &p3, 3).unwrap();
        a.close().unwrap();
    }
    {
        let a = RarArchive::open(&path).unwrap();
        assert!(
            a.entries
                .iter()
                .any(|entry| entry.header.unp_ver == 20 && entry.header.comp_method == 0)
        );
        assert!(a.entries.iter().any(|entry| entry.header.unp_ver == 29));
    }
    let mut editor = crate::archive::facade::editor::ArchiveEditor::open(&path).unwrap();
    let b = editor.unique_entry("b.bin").unwrap();
    editor
        .apply(crate::archive::facade::editor::EditPlan::new().delete(b))
        .unwrap();
    drop(editor);

    let mut a = RarArchive::open(&path).unwrap();
    assert_eq!(
        a.entries.iter().map(|e| e.name()).collect::<Vec<_>>(),
        ["a.txt", "c.txt"]
    );
    assert_eq!(
        a.read_with_options("a.txt", Default::default()).unwrap(),
        p1
    );
    assert_eq!(
        a.read_with_options("c.txt", Default::default()).unwrap(),
        p3
    );
}

#[test]
fn delete_middle_of_solid_chain_repacks_and_keeps_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("solid.rar");
    let p1 = make_text(60_000);
    let p2 = make_text(50_000);
    let p3 = make_text(40_000);
    build_solid(&path, &[("a.txt", &p1), ("b.txt", &p2), ("c.txt", &p3)]);
    // Sanity: the archive really is a solid chain.
    assert!(
        scan_layout(&fs::read(&path).unwrap(), 0, None)
            .unwrap()
            .main_flags
            & MHD_SOLID
            != 0
    );

    let mut editor = crate::archive::facade::editor::ArchiveEditor::open(&path).unwrap();
    let b = editor.unique_entry("b.txt").unwrap();
    let report = editor
        .apply(crate::archive::facade::editor::EditPlan::new().delete(b))
        .unwrap();
    assert_eq!((report.deleted(), report.renamed()), (1, 0));

    drop(editor);
    let mut a = RarArchive::open(&path).unwrap();
    assert_eq!(
        a.entries.iter().map(|e| e.name()).collect::<Vec<_>>(),
        ["a.txt", "c.txt"]
    );
    assert_eq!(
        a.read_with_options("a.txt", Default::default()).unwrap(),
        p1
    );
    assert_eq!(
        a.read_with_options("c.txt", Default::default()).unwrap(),
        p3
    );
}

#[test]
fn delete_first_and_last_of_solid_chain() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("solid2.rar");
    let p1 = make_text(50_000);
    let p2 = make_text(45_000);
    let p3 = make_text(40_000);
    build_solid(&path, &[("a.txt", &p1), ("b.txt", &p2), ("c.txt", &p3)]);
    let mut editor = crate::archive::facade::editor::ArchiveEditor::open(&path).unwrap();
    let a = editor.unique_entry("a.txt").unwrap();
    let c = editor.unique_entry("c.txt").unwrap();
    assert_eq!(editor.delete_entries(&[a, c]).unwrap(), 2);
    drop(editor);
    let mut ar = RarArchive::open(&path).unwrap();
    assert_eq!(
        ar.entries.iter().map(|e| e.name()).collect::<Vec<_>>(),
        ["b.txt"]
    );
    assert_eq!(
        ar.read_with_options("b.txt", Default::default()).unwrap(),
        p2
    );
}

#[test]
fn member_comment_set_and_cleared() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cf.rar");
    let payload = b"payload for the commented member".to_vec();
    {
        let mut a = crate::archive::RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                compression: crate::version::ArchiveVersion::V29,
                solid: crate::options::compression::SolidMode::Disabled,
                ..Default::default()
            },
        )
        .unwrap();
        a.add_bytes("a.txt", &payload, 3).unwrap();
        a.close().unwrap();
    }

    // Set a per-file comment (like `rar cf`).
    {
        let mut editor = crate::archive::facade::editor::ArchiveEditor::open(&path).unwrap();
        let a = editor.unique_entry("a.txt").unwrap();
        editor
            .apply(
                crate::archive::facade::editor::EditPlan::new()
                    .set_member_comment(a, b"release notes".to_vec()),
            )
            .unwrap();
    }
    {
        let mut archive = RarArchive::open(&path).unwrap();
        assert_eq!(
            archive.entries[0].comment().unwrap(),
            b"release notes".as_slice()
        );
        assert_eq!(
            archive
                .read_with_options("a.txt", Default::default())
                .unwrap(),
            payload
        );
    }

    // Empty bytes clear the comment again.
    {
        let mut editor = crate::archive::facade::editor::ArchiveEditor::open(&path).unwrap();
        let a = editor.unique_entry("a.txt").unwrap();
        editor
            .apply(
                crate::archive::facade::editor::EditPlan::new().set_member_comment(a, Vec::new()),
            )
            .unwrap();
    }
    let mut archive = RarArchive::open(&path).unwrap();
    assert!(archive.entries[0].comment().is_none());
    assert_eq!(
        archive
            .read_with_options("a.txt", Default::default())
            .unwrap(),
        payload
    );
}

#[test]
fn solid_repack_preserves_member_comment() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cf_solid.rar");
    let p1 = make_text(50_000);
    let p2 = make_text(40_000);
    build_solid(&path, &[("a.txt", &p1), ("b.txt", &p2)]);

    // Give a.txt a comment.
    {
        let mut editor = crate::archive::facade::editor::ArchiveEditor::open(&path).unwrap();
        let a = editor.unique_entry("a.txt").unwrap();
        editor
            .apply(
                crate::archive::facade::editor::EditPlan::new()
                    .set_member_comment(a, b"keep me".to_vec()),
            )
            .unwrap();
    }
    // Deleting b.txt repacks the whole solid chain; a.txt keeps its comment.
    {
        let mut editor = crate::archive::facade::editor::ArchiveEditor::open(&path).unwrap();
        let b = editor.unique_entry("b.txt").unwrap();
        editor
            .apply(crate::archive::facade::editor::EditPlan::new().delete(b))
            .unwrap();
    }
    let mut archive = RarArchive::open(&path).unwrap();
    assert_eq!(
        archive.entries.iter().map(|e| e.name()).collect::<Vec<_>>(),
        ["a.txt"]
    );
    assert_eq!(archive.entries[0].comment().unwrap(), b"keep me".as_slice());
    assert_eq!(
        archive
            .read_with_options("a.txt", Default::default())
            .unwrap(),
        p1
    );
}

#[test]
fn solid_repack_keeps_directory_member() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("soliddir.rar");
    let p1 = make_text(50_000);
    let p2 = make_text(40_000);
    build_solid(&path, &[("docs/", &[]), ("a.txt", &p1), ("b.txt", &p2)]);

    // The directory member is present and recognized as a directory.
    {
        let a = crate::archive::RarArchive::open(&path).unwrap();
        let dir_entry = a
            .entries
            .iter()
            .find(|e| e.name() == "docs/")
            .expect("directory member present");
        assert!(dir_entry.is_dir());
    }

    // Delete b.txt; the solid chain (including the directory) is repacked.
    let mut editor = crate::archive::facade::editor::ArchiveEditor::open(&path).unwrap();
    let b = editor.unique_entry("b.txt").unwrap();
    editor
        .apply(crate::archive::facade::editor::EditPlan::new().delete(b))
        .unwrap();
    drop(editor);

    let mut ar = crate::archive::RarArchive::open(&path).unwrap();
    let names: Vec<&str> = ar.entries.iter().map(|e| e.name()).collect();
    assert_eq!(names, ["docs/", "a.txt"]);
    let dir_entry = ar
        .entries
        .iter()
        .find(|e| e.name() == "docs/")
        .expect("directory member survives repack");
    assert!(dir_entry.is_dir());
    assert_eq!(
        ar.read_with_options("a.txt", Default::default()).unwrap(),
        p1
    );
}

#[test]
fn solid_delete_with_rename_rr_and_comment_compose() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("solid3.rar");
    let p1 = make_text(120_000);
    let p2 = make_text(100_000);
    let p3 = make_text(80_000);
    build_solid(&path, &[("a.txt", &p1), ("b.txt", &p2), ("c.txt", &p3)]);
    {
        let mut e = crate::archive::facade::editor::ArchiveEditor::open(&path).unwrap();
        e.apply(crate::archive::facade::editor::EditPlan::new().set_recovery(10))
            .unwrap();
        let mut e = crate::archive::facade::editor::ArchiveEditor::open(&path).unwrap();
        let cmt = "solid chain 注释".as_bytes();
        e.apply(crate::archive::facade::editor::EditPlan::new().set_comment(cmt.to_vec()))
            .unwrap();
    }
    let mut editor = crate::archive::facade::editor::ArchiveEditor::open(&path).unwrap();
    let b = editor.unique_entry("b.txt").unwrap();
    let c = editor.unique_entry("c.txt").unwrap();
    let report = editor
        .apply(
            crate::archive::facade::editor::EditPlan::new()
                .delete(b)
                .rename(c, "renamed.txt"),
        )
        .unwrap();
    assert_eq!((report.deleted(), report.renamed()), (1, 1));

    drop(editor);
    let mut a = RarArchive::open(&path).unwrap();
    assert_eq!(
        a.entries.iter().map(|e| e.name()).collect::<Vec<_>>(),
        ["a.txt", "renamed.txt"]
    );
    assert_eq!(
        a.read_with_options("a.txt", Default::default()).unwrap(),
        p1
    );
    assert_eq!(
        a.read_with_options("renamed.txt", Default::default())
            .unwrap(),
        p3
    );
    // The comment and recovery record survived the repack.
    let mut a = RarArchive::open(&path).unwrap();
    assert_eq!(
        a.get_comment().unwrap(),
        Some("solid chain 注释".as_bytes().to_vec())
    );
    let bytes = std::fs::read(&path).unwrap();
    assert!(scan_protect(&bytes).unwrap().protect.is_some());
    // (The rebuilt record's repair capability is exercised by the
    // non-solid append/delete tests; this archive is too compressible
    // to leave a full protected sector for a damage test.)
}

#[test]
fn solid_repack_validates_then_applies_staged_recovery_sectors() {
    use crate::archive::edit::EditMode;
    use crate::archive::edit::rar4::{RecoveryChange, ResolvedEdit, edit_plan};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("solid-sectors.rar");
    build_solid(&path, &[("drop", b"first"), ("keep", &make_text(1000))]);
    let before = fs::read(&path).unwrap();
    let mut archive = RarArchive::open(&path).unwrap();
    let edit = || ResolvedEdit {
        deletes: vec![0],
        recovery: Some(RecoveryChange::Sectors(2)),
        ..Default::default()
    };

    let preview = edit_plan(&mut archive, edit(), EditMode::Validate).unwrap();
    assert_eq!(preview.deleted, 1);
    assert_eq!(archive.entries.len(), 2);
    assert_eq!(fs::read(&path).unwrap(), before);

    let applied = edit_plan(&mut archive, edit(), EditMode::Apply).unwrap();
    assert_eq!(applied.deleted, preview.deleted);
    assert_eq!(archive.entries.len(), 1);
    assert_eq!(archive.entries[0].name(), "keep");
    let scan = scan_protect(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(scan.protect.unwrap().rec_sectors, 2);
}

#[test]
fn solid_repack_recovery_overrides_or_inherits_an_existing_record() {
    use crate::archive::facade::editor::{ArchiveEditor, EditPlan};
    use crate::format::rar4::MHD_RECOVERY;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("solid-recovery.rar");
    // Six sectors over ~32 KiB imply 9% inherited strength. After deleting
    // half the stored data this gives four sectors, distinct from either override.
    for (plan, expected) in [
        (EditPlan::new(), Some(4)),
        (EditPlan::new().set_recovery_sectors(3), Some(3)),
        (EditPlan::new().set_recovery(25), Some(9)),
        (EditPlan::new().set_recovery(0), None),
    ] {
        let mut writer = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                compression: crate::version::ArchiveVersion::V29,
                solid: crate::options::compression::SolidMode::Continuous,
                recovery: crate::options::RecoveryRecordChoice::Sectors(6),
                ..Default::default()
            },
        )
        .unwrap();
        writer.add_bytes("drop", &[1; 16_384], 0).unwrap();
        writer.add_bytes("keep", &[2; 16_384], 0).unwrap();
        writer.close().unwrap();
        let mut editor = ArchiveEditor::open(&path).unwrap();
        let deleted = editor.unique_entry("drop").unwrap();
        editor.apply(plan.delete(deleted)).unwrap();

        let layout = scan_layout(&fs::read(&path).unwrap(), 0, None).unwrap();
        assert_ne!(layout.main_flags & MHD_SOLID, 0);
        assert_eq!(layout.main_flags & MHD_RECOVERY != 0, expected.is_some());
        assert_eq!(layout.protect.map(|record| record.rec_sectors), expected);
    }
}

#[test]
fn solid_delete_all_erases_the_archive() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("solid4.rar");
    let p1 = make_text(10_000);
    build_solid(&path, &[("a.txt", &p1)]);
    let mut editor = crate::archive::facade::editor::ArchiveEditor::open(&path).unwrap();
    let a = editor.unique_entry("a.txt").unwrap();
    assert_eq!(editor.delete_entries(&[a]).unwrap(), 1);
    assert!(!path.exists(), "deleting every member erases the archive");
}

/// Regression: RAR4 solid chains with sectioned text members around
/// ~460 KB used to break from the second member on. The solid encoder
/// rolled its level-table state back to the pre-member value even when
/// an LZ member won, while the decoder keeps the member-final tables;
/// the next member's keep/delta table header was then applied to the
/// wrong base. Locked by this test (members 1 and 2 must decode).
#[test]
fn solid_sectioned_content_decode_regression() {
    let line = b"the quick brown fox jumps over the lazy dog 0123456789\n";
    let mut data = Vec::new();
    for i in 0..8_000 {
        data.extend_from_slice(line);
        if i % 7 == 0 {
            data.extend_from_slice(b"\n===== section =====\n");
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sect.rar");
    {
        let mut a = crate::archive::RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                compression: crate::version::ArchiveVersion::V29,
                solid: crate::options::compression::SolidMode::Continuous,
                ..Default::default()
            },
        )
        .unwrap();
        a.add_bytes("a.txt", &data, 3).unwrap();
        a.add_bytes("b.txt", &data, 3).unwrap();
        a.close().unwrap();
    }
    let mut a = crate::archive::RarArchive::open(&path).unwrap();
    crate::format::rar4::read::rar4_decode_solid_through(
        &mut a,
        1,
        &crate::options::DecodeSpec::default(),
    )
    .expect("second solid member must decode");
}

/// The solid repack re-emits every kept member through `add_rar4_data`;
/// the original DOS attribute byte (read-only/hidden/system) must survive.
#[test]
fn solid_repack_preserves_member_attributes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("attr_solid.rar");
    let p1 = make_text(50_000);
    let p2 = make_text(40_000);
    {
        let mut a = crate::archive::RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                compression: crate::version::ArchiveVersion::V29,
                solid: crate::options::compression::SolidMode::Continuous,
                ..Default::default()
            },
        )
        .unwrap();
        a.add_rar4_data("a.txt".into(), p1.clone(), 3, 0, 0, None, Some(0x21))
            .unwrap();
        a.add_rar4_data("b.txt".into(), p2.clone(), 3, 0, 0, None, Some(0x02))
            .unwrap();
        a.close().unwrap();
    }
    // Sanity: the custom attribute bytes landed.
    {
        let a = crate::archive::RarArchive::open(&path).unwrap();
        assert_eq!(a.entries[0].header.attributes, 0x21);
        assert_eq!(a.entries[1].header.attributes, 0x02);
    }

    let mut editor = crate::archive::facade::editor::ArchiveEditor::open(&path).unwrap();
    let a = editor.unique_entry("a.txt").unwrap();
    editor
        .apply(crate::archive::facade::editor::EditPlan::new().delete(a))
        .unwrap();
    drop(editor);

    let mut archive = crate::archive::RarArchive::open(&path).unwrap();
    assert_eq!(archive.entries.len(), 1);
    assert_eq!(
        archive.entries[0].header.attributes, 0x02,
        "the surviving member's attribute byte must survive the repack"
    );
    assert_eq!(
        archive
            .read_with_options("b.txt", Default::default())
            .unwrap(),
        p2
    );
}

// Inject a failure after staging begins, when a repack reads the first payload.
struct OnFirstRead {
    action: Option<Box<dyn FnOnce()>>,
    data: Cursor<Vec<u8>>,
}

impl Read for OnFirstRead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(action) = self.action.take() {
            action();
        }
        self.data.read(buf)
    }
}

impl Seek for OnFirstRead {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.data.seek(pos)
    }
}

impl Write for OnFirstRead {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        unreachable!()
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn solid_repack_failed_install_cleans_staged_archive() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("solid.rar");
    build_solid(&path, &[("keep", &make_text(100)), ("drop", b"data")]);
    let mut archive = RarArchive::open(&path).unwrap();
    let before = fs::read(&path).unwrap();
    let dest = path.clone();
    archive.stream = Some(Box::new(OnFirstRead {
        action: Some(Box::new(move || {
            fs::rename(&dest, dest.with_extension("original")).unwrap();
            fs::create_dir(dest).unwrap();
        })),
        data: Cursor::new(before.clone()),
    }));
    assert!(matches!(
        delete_second(&mut archive),
        Err(crate::RarError::Io(_))
    ));
    assert_eq!(archive.edit_commit.state, EditCommitState::Uncertain);
    assert!(path.is_dir());
    assert_eq!(fs::read(path.with_extension("original")).unwrap(), before);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

fn delete_second(archive: &mut RarArchive) -> crate::RarResult<()> {
    super::super::edit_plan(
        archive,
        super::super::ResolvedEdit {
            deletes: vec![1],
            ..Default::default()
        },
        crate::archive::edit::EditMode::Apply,
    )
    .map(drop)
}

fn solid_store_paths(dir: &std::path::Path, volume_size: Option<u64>) -> Vec<std::path::PathBuf> {
    let base = dir.join("solid.rar");
    let mut writer = RarArchive::create_with_options(
        &base,
        crate::options::CreateOptions {
            compression: crate::version::ArchiveVersion::V29,
            solid: crate::options::compression::SolidMode::Continuous,
            volume_size,
            ..Default::default()
        },
    )
    .unwrap();
    writer.add_bytes("keep", &[42; 48_000], 0).unwrap();
    writer.add_bytes("drop", &make_text(100), 3).unwrap();
    writer.close().unwrap();
    let paths = crate::discover_volumes(&base);
    assert_eq!(paths.len() > 1, volume_size.is_some());
    paths
}

#[test]
fn multivolume_repack_unwind_removes_staging_directory() {
    let dir = tempfile::tempdir().unwrap();
    let paths = solid_store_paths(dir.path(), Some(32 * 1024));
    let mut archive = RarArchive::open(&paths[0]).unwrap();
    archive.stream = Some(Box::new(OnFirstRead {
        action: Some(Box::new(|| panic!("injected read panic"))),
        data: Cursor::new(Vec::new()),
    }));
    let panic =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| delete_second(&mut archive)))
            .expect_err("the source reader must be reached");
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"injected read panic"));
    assert_eq!(archive.edit_commit.state, EditCommitState::NotStarted);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), paths.len());
}

fn assert_corrupt_solid_repack_rejected(volume_size: Option<u64>) {
    let dir = tempfile::tempdir().unwrap();
    let paths = solid_store_paths(dir.path(), volume_size);
    // A damaged STORE payload still decodes to the expected length.
    let offset = RarArchive::open(&paths[0]).unwrap().entries[0].chunks[0].data_offset;
    let mut first = fs::read(&paths[0]).unwrap();
    first[offset as usize] ^= 1;
    fs::write(&paths[0], first).unwrap();
    let before: Vec<_> = paths.iter().map(|p| fs::read(p).unwrap()).collect();
    let mut archive = RarArchive::open(&paths[0]).unwrap();
    assert!(archive.archive_solid);
    let error = delete_second(&mut archive).unwrap_err();
    assert!(matches!(error, crate::RarError::Crc { .. }), "{error:?}");
    assert_eq!(archive.edit_commit.state, EditCommitState::NotStarted);
    for (path, bytes) in paths.iter().zip(before) {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), paths.len());
}

#[test]
fn solid_repack_rejects_corrupt_survivor() {
    assert_corrupt_solid_repack_rejected(None);
}

#[test]
fn multivolume_solid_repack_rejects_corrupt_survivor() {
    assert_corrupt_solid_repack_rejected(Some(32 * 1024));
}
