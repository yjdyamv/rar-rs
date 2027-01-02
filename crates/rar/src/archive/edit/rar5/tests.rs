use crate::archive::RarArchive;
use crate::error::RarError;
use crate::format::rar5::{
    BLOCK_FLAG_DATA_AREA, BLOCK_TYPE_ARCHIVE_HEADER, BLOCK_TYPE_END_ARCHIVE,
    BLOCK_TYPE_SERVICE_HEADER, RAR5_SIGNATURE,
};
use crate::vint;

/// A block as it sits on disk: CRC over `[size vint][body]`, then the
/// size vint and the body, then the data area.
fn block(body: &[u8], data: &[u8]) -> Vec<u8> {
    let mut header = vint::encode(body.len() as u64);
    header.extend_from_slice(body);
    let mut out = crc32fast::hash(&header).to_le_bytes().to_vec();
    out.extend_from_slice(&header);
    out.extend_from_slice(data);
    out
}

/// A minimal single-volume archive whose only service block is a "CMT"
/// comment declaring `declared` bytes of data while actually carrying
/// `payload`. A hand-made archive can make the two disagree and still
/// pass the header CRC, which is exactly what the size cap defends.
fn archive_with_comment(declared: u64, payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend(vint::encode(BLOCK_TYPE_SERVICE_HEADER));
    // Data area only: no extra records, so no extra-size field.
    body.extend(vint::encode(BLOCK_FLAG_DATA_AREA));
    body.extend(vint::encode(declared));
    // File flags plus the four fixed service-header fields, all zero.
    for _ in 0..5 {
        body.extend(vint::encode(0));
    }
    body.extend(vint::encode(3));
    body.extend_from_slice(b"CMT");

    // Main header: `[type][flags][archive flags]`, everything else absent.
    let mut out = RAR5_SIGNATURE.to_vec();
    out.extend(block(
        &[
            vint::encode(BLOCK_TYPE_ARCHIVE_HEADER),
            vint::encode(0),
            vint::encode(0),
        ]
        .concat(),
        &[],
    ));
    out.extend(block(&body, payload));
    out.extend(block(
        &[vint::encode(BLOCK_TYPE_END_ARCHIVE), vint::encode(0)].concat(),
        &[],
    ));
    out
}

#[test]
fn comment_is_read_from_the_service_block() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cmt.rar");
    std::fs::write(&path, archive_with_comment(2, b"hi")).unwrap();

    let mut archive = RarArchive::open(&path).unwrap();
    assert_eq!(archive.get_comment().unwrap().as_deref(), Some(&b"hi"[..]));
}

/// The ceiling is a caller option, not a constant: a two-byte comment is
/// fine by default, rejected when the caller lowers the cap, and accepted
/// again when the caller removes it for an archive it trusts.
#[test]
fn comment_size_cap_follows_the_read_limits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cmt-capped.rar");
    std::fs::write(&path, archive_with_comment(2, b"hi")).unwrap();

    let mut archive = RarArchive::open(&path).unwrap();
    archive.read_ctx_mut().read_limits.max_metadata_bytes = Some(1);
    assert!(
        matches!(
            archive.get_comment().unwrap_err(),
            RarError::LimitExceeded { .. }
        ),
        "a cap below the declared size must reject the block"
    );

    let mut archive = RarArchive::open(&path).unwrap();
    archive.read_ctx_mut().read_limits.max_metadata_bytes = None;
    assert_eq!(archive.get_comment().unwrap().as_deref(), Some(&b"hi"[..]));
}

/// The declared size comes from the archive, so a cap has to stop it
/// before it reaches an allocation: without one the reader would try to
/// allocate the declared size and abort instead of returning an error.
#[test]
fn oversized_comment_block_is_rejected_instead_of_allocated() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cmt-huge.rar");
    std::fs::write(&path, archive_with_comment(1u64 << 60, b"")).unwrap();

    let mut archive = RarArchive::open(&path).unwrap();
    let err = archive.get_comment().unwrap_err();
    assert!(
        matches!(err, RarError::LimitExceeded { .. }),
        "expected a limit error, got {err:?}"
    );
}

/// Splice a "CMT" comment service block into `bytes` right after the main
/// archive header (WinRAR's placement) and return the new bytes.
fn with_comment_block(bytes: &[u8], comment: &[u8]) -> Vec<u8> {
    use std::io::{Seek, SeekFrom};

    let mut body = Vec::new();
    body.extend(vint::encode(BLOCK_TYPE_SERVICE_HEADER));
    body.extend(vint::encode(BLOCK_FLAG_DATA_AREA));
    body.extend(vint::encode(comment.len() as u64));
    // File flags plus the fixed service-header fields, all zero.
    for _ in 0..5 {
        body.extend(vint::encode(0));
    }
    body.extend(vint::encode(3));
    body.extend_from_slice(b"CMT");

    let mut cursor = std::io::Cursor::new(bytes);
    cursor
        .seek(SeekFrom::Start(RAR5_SIGNATURE.len() as u64))
        .unwrap();
    let main = crate::format::rar5::headers::read_block(&mut cursor, None)
        .unwrap()
        .unwrap();
    assert_eq!(main.block_type, BLOCK_TYPE_ARCHIVE_HEADER);
    let insert_at = main.data_end as usize;
    let mut out = bytes.to_vec();
    out.splice(insert_at..insert_at, block(&body, comment));
    out
}

/// A multi-volume rewrite must carry the archive comment over: the re-split
/// path emits members only, so the comment used to be silently dropped.
#[test]
fn multivolume_delete_preserves_the_archive_comment() {
    use crate::archive::{ArchiveWriter, discover_volumes};
    use crate::{CompressionLevel, EntryWriteOptions, WriterOptions};

    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("mv-cmt.rar");
    {
        let stored = || EntryWriteOptions::new().compression_level(CompressionLevel::STORE);
        let mut writer =
            ArchiveWriter::create_with(&base, WriterOptions::new().volume_size(32 * 1024)).unwrap();
        writer
            .add_bytes_with("a.bin", &vec![7u8; 100 * 1024], stored())
            .unwrap();
        writer
            .add_bytes_with("b.bin", &vec![8u8; 16 * 1024], stored())
            .unwrap();
        writer.finish().unwrap();
    }
    let volumes = discover_volumes(&base);
    assert!(volumes.len() > 1, "precondition: multi-volume set");
    let bytes = std::fs::read(&volumes[0]).unwrap();
    std::fs::write(&volumes[0], with_comment_block(&bytes, b"kept comment")).unwrap();

    let mut editor = crate::archive::ArchiveEditor::open(&volumes[0]).unwrap();
    let id = editor.unique_entry("b.bin").unwrap();
    editor.delete_entries(&[id]).unwrap();
    drop(editor);

    let mut archive = RarArchive::open(&volumes[0]).unwrap();
    assert_eq!(
        archive.get_comment().unwrap().as_deref(),
        Some(b"kept comment".as_slice()),
        "the re-split rewrite must re-emit the comment"
    );
    assert_eq!(
        archive.test().unwrap().1,
        0,
        "the rewritten set must verify"
    );
}

/// Opening a lone middle volume (its siblings deleted, so discovery reports
/// one path) must refuse edits instead of rewriting a fragment.
#[test]
fn editing_a_lone_volume_of_a_set_is_refused() {
    use crate::archive::{ArchiveWriter, discover_volumes};
    use crate::{CompressionLevel, EntryWriteOptions, WriterOptions};

    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("lone.rar");
    {
        let mut writer =
            ArchiveWriter::create_with(&base, WriterOptions::new().volume_size(32 * 1024)).unwrap();
        writer
            .add_bytes_with(
                "a.bin",
                &vec![7u8; 100 * 1024],
                EntryWriteOptions::new().compression_level(CompressionLevel::STORE),
            )
            .unwrap();
        writer
            .add_bytes_with(
                "b.bin",
                &vec![9u8; 4 * 1024],
                EntryWriteOptions::new().compression_level(CompressionLevel::STORE),
            )
            .unwrap();
        writer.finish().unwrap();
    }
    let volumes = discover_volumes(&base);
    assert!(volumes.len() > 1, "precondition: multi-volume set");
    let lone = volumes.last().unwrap().clone();
    for earlier in &volumes[..volumes.len() - 1] {
        std::fs::remove_file(earlier).unwrap();
    }

    // A lone volume carries only continuation fragments (the members start in
    // the deleted volumes), so the scanner refuses the set instead of
    // presenting a catalog that would rewrite a fragment. The volume is left
    // alone either way.
    let err = match crate::archive::ArchiveEditor::open(&lone) {
        Ok(_) => panic!("a lone volume of a set must be refused"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("missing a volume"),
        "expected a missing-volume refusal, got {err:?}"
    );
    assert!(lone.exists(), "a refused edit must leave the volume alone");
}

/// One synthetic RAR5 file header block plus its (zero-filled) data area.
fn synthetic_file_block(name: &str, packed: u64, solid: bool, is_dir: bool) -> Vec<u8> {
    use crate::format::rar5::{FILE_FLAG_CRC32, OS_UNIX};

    let fh = crate::model::FileHeader {
        name: name.to_string(),
        unpacked_size: if is_dir { 0 } else { packed },
        packed_size: if is_dir { 0 } else { packed },
        crc32_val: Some(0),
        comp_method: if is_dir { 0 } else { 3 },
        comp_solid: solid,
        is_directory: is_dir,
        file_flags: FILE_FLAG_CRC32,
        host_os: OS_UNIX,
        ..Default::default()
    };
    let mut out = fh.to_bytes();
    out.resize(out.len() + fh.packed_size as usize, 0);
    out
}

/// The solid-chain walk must treat directories as transparent, like the
/// reader's `find_solid_chain_start` does: a non-solid directory between two
/// solid members is not a chain boundary, and using it as the chain head
/// would decode the rebuilt members against the wrong (tiny) window.
#[test]
fn chain_range_walks_across_a_non_solid_directory() {
    use crate::format::rar5::headers::{ArchiveHeader, EndOfArchiveHeader};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("chain-dir.rar");
    let mut bytes = RAR5_SIGNATURE.to_vec();
    bytes.extend(
        ArchiveHeader {
            flags: 0,
            extra_data: Vec::new(),
            volume_number: None,
            original_name: None,
            original_time: None,
        }
        .to_bytes(),
    );
    bytes.extend(synthetic_file_block("m0.bin", 16, false, false));
    bytes.extend(synthetic_file_block("mid/", 0, false, true));
    bytes.extend(synthetic_file_block("m1.bin", 16, true, false));
    bytes.extend(synthetic_file_block("m2.bin", 16, true, false));
    bytes.extend(EndOfArchiveHeader { flags: 0 }.to_bytes());
    std::fs::write(&path, &bytes).unwrap();

    let archive = RarArchive::open(&path).unwrap();
    assert_eq!(archive.entries.len(), 4, "catalog scan");
    assert_eq!(
        archive.chain_range_around(1, false),
        None,
        "deleting the directory itself must not repack the chain"
    );
    assert_eq!(
        archive.chain_range_around(2, false),
        Some((0, 3)),
        "the walk must cross the non-solid directory to the real chain head"
    );
}

/// Changing the comment of a multi-volume set is supported on RAR5 too: the
/// rewrite re-emits the CMT block and keeps the archive-level solid flag on
/// every volume's main header.
#[test]
fn multivolume_edit_does_not_adopt_unregistered_parts() {
    use crate::{ArchiveEditor, EditOptions, EditPlan, discover_volumes};
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("edit.rar");
    let mut writer = RarArchive::create_with_options(
        &base,
        crate::options::CreateOptions {
            volume_size: Some(32768),
            ..Default::default()
        },
    )
    .unwrap();
    writer.add_bytes("data", &vec![1; 80000], 0).unwrap();
    writer.close().unwrap();
    let mut editor = ArchiveEditor::open(&discover_volumes(&base)[0]).unwrap();
    let parent = dir.path().to_owned();
    let sibling = std::sync::Arc::new(std::sync::OnceLock::new());
    let planted = sibling.clone();
    let options = EditOptions::new().with_progress(move |_, _| {
        for entry in std::fs::read_dir(&parent).unwrap().flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.')
                && let Some(prefix) = name.strip_suffix(".part1.rar")
            {
                planted.get_or_init(|| {
                    let path = parent.join(format!("{prefix}.part99.rar"));
                    std::fs::write(&path, b"not ours").unwrap();
                    path
                });
            }
        }
    });
    editor
        .apply_with(EditPlan::new().set_comment(b"changed".to_vec()), options)
        .unwrap();
    assert_eq!(std::fs::read(sibling.get().unwrap()).unwrap(), b"not ours");
    assert!(!dir.path().join("edit.part99.rar").exists());
}

#[test]
fn discarded_solid_plaintext_still_verifies_before_commit() {
    use super::{Replacement, ResolvedEdit, edit_plan};
    use crate::archive::edit::EditMode;
    use crate::options::CreateOptions;

    for (multivolume, blake2) in [(false, false), (false, true), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("solid.rar");
        let mut writer = RarArchive::create_with_options(
            &base,
            CreateOptions {
                solid: crate::SolidMode::Continuous,
                dict_size_log: Some(0),
                volume_size: multivolume.then_some(4096),
                password: Some("pw".into()),
                blake2,
                ..Default::default()
            },
        )
        .unwrap();
        let data = b"shared dictionary".repeat(8192);
        writer.add_bytes("head", &data, 1).unwrap();
        writer.add_bytes("keep", &data, 1).unwrap();
        writer.add_bytes("tail", &[1; 8192], 0).unwrap();
        writer.close().unwrap();
        let paths = crate::discover_volumes(&base);
        assert_eq!(paths.len() > 1, multivolume);
        let snapshot = || {
            paths
                .iter()
                .map(|p| std::fs::read(p).unwrap())
                .collect::<Vec<_>>()
        };
        let original = snapshot();
        for replace in [false, true] {
            if multivolume && replace {
                // The planner rejects this combination before decoding.
                continue;
            }
            let mut archive = RarArchive::open_with_password(&paths[0], "pw").unwrap();
            let mut entries = archive.entries.to_vec();
            assert!(entries[1].header.comp_solid);
            // Leave the packed stream intact to isolate the MAC check on
            // decoded bytes. Both paths must abort before emitting a successor.
            if blake2 {
                entries[0].header.hash_value.as_mut().unwrap()[0] ^= 1;
            } else {
                *entries[0].header.crc32_val.as_mut().unwrap() ^= 1;
            }
            archive.entries.replace_entries_preserving_ids(entries);
            let mut plan = ResolvedEdit::default();
            if replace {
                plan.replacements.insert(
                    0,
                    Replacement::Bytes {
                        data: b"new".to_vec(),
                        mtime: 1,
                        mtime_ns: 0,
                    },
                );
            } else {
                plan.deletes.push(0);
            }
            let Err(error) = edit_plan(&mut archive, plan, EditMode::Apply) else {
                panic!("accepted corrupt Solid member: multi={multivolume} replace={replace}");
            };
            match error {
                RarError::HashMismatch { .. } if blake2 => (),
                RarError::Crc { .. } if !blake2 => (),
                other => panic!("multi={multivolume} replace={replace}: {other:?}"),
            }
            assert_eq!(snapshot(), original);
        }
    }
}

/// A producer may choose compression even when its output is larger. Build
/// such a member deliberately: normal creation would STORE it immediately.
#[test]
fn streamed_solid_fallback_rewinds_plaintext_and_resets_the_next_member() {
    use super::{ResolvedEdit, edit_plan};
    use crate::archive::edit::EditMode;
    use crate::codec::lzss_huff::{DEFAULT_CHUNK_SIZE, EncodeSpec, encode_chunked_raw_with_lead};
    use crate::format::rar5::headers::{ArchiveHeader, EndOfArchiveHeader};
    use crate::format::rar5::{ARCHIVE_FLAG_SOLID, COMP_METHOD_STORE, FILE_FLAG_CRC32};
    use std::io::Write;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fallback.rar");
    let mut file = std::fs::File::create(&path).unwrap();
    file.write_all(RAR5_SIGNATURE).unwrap();
    file.write_all(
        &ArchiveHeader {
            flags: ARCHIVE_FLAG_SOLID,
            extra_data: Vec::new(),
            volume_number: None,
            original_name: None,
            original_time: None,
        }
        .to_bytes(),
    )
    .unwrap();
    let mut seed = 7u64;
    let noise = (0..DEFAULT_CHUNK_SIZE + 17)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 32) as u8
        })
        .collect::<Vec<_>>();
    let tail = vec![1; 65536];
    for (name, bytes) in [("head", &tail), ("noise", &noise), ("tail", &tail)] {
        let packed = encode_chunked_raw_with_lead(
            bytes,
            EncodeSpec {
                method: 1,
                dict_size_log: 0,
                chunk_size: DEFAULT_CHUNK_SIZE,
                is_final: true,
                variant: crate::version::ArchiveVersion::V50,
                filter_records: &[],
            },
            None,
            None,
        )
        .unwrap();
        let hdr = crate::model::FileHeader {
            name: name.into(),
            unpacked_size: bytes.len() as u64,
            packed_size: packed.len() as u64,
            file_flags: FILE_FLAG_CRC32,
            crc32_val: Some(crc32fast::hash(bytes)),
            comp_method: 1,
            comp_solid: name != "head",
            ..Default::default()
        };
        file.write_all(&hdr.to_bytes()).unwrap();
        file.write_all(&packed).unwrap();
    }
    file.write_all(&EndOfArchiveHeader { flags: 0 }.to_bytes())
        .unwrap();
    drop(file);
    let mut archive = RarArchive::open(&path).unwrap();
    edit_plan(
        &mut archive,
        ResolvedEdit {
            deletes: vec![0],
            ..Default::default()
        },
        EditMode::Apply,
    )
    .unwrap();
    assert_eq!(archive.entries[0].header.comp_method, COMP_METHOD_STORE);
    assert!(!archive.entries[1].header.comp_solid);
    assert!(
        archive
            .read_with_options("noise", Default::default())
            .unwrap()
            == noise
    );
    assert_eq!(
        archive
            .read_with_options("tail", Default::default())
            .unwrap(),
        tail
    );
}

#[test]
fn file_replacement_verifies_and_preserves_encrypted_solid_prefix() {
    use super::{IncomingFile, Replacement, ResolvedEdit, edit_plan};
    use crate::archive::edit::EditMode;
    use crate::options::{CreateOptions, QuickOpenPolicy};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("solid.rar");
    let replacement = dir.path().join("new");
    std::fs::write(&replacement, b"new tail").unwrap();
    let mut writer = RarArchive::create_with_options(
        &path,
        CreateOptions {
            solid: crate::SolidMode::Continuous,
            dict_size_log: Some(0),
            password: Some("pw".into()),
            encrypt_headers: true,
            blake2: true,
            ..Default::default()
        },
    )
    .unwrap();
    let data = b"solid prefix".repeat(16384);
    for name in ["head", "keep", "tail"] {
        writer.add_bytes(name, &data, 1).unwrap();
    }
    writer.close().unwrap();
    let original = std::fs::read(&path).unwrap();
    let packed = |archive: &RarArchive, bytes: &[u8]| {
        archive
            .entries
            .iter()
            .take(2)
            .map(|entry| {
                let chunk = &entry.chunks[0];
                let offset = chunk.data_offset as usize;
                bytes[offset..offset + chunk.packed_size as usize].to_vec()
            })
            .collect::<Vec<_>>()
    };
    for corrupt in [true, false] {
        let mut archive = RarArchive::open_with_password(&path, "pw").unwrap();
        assert!(archive.entries[1].header.comp_solid && archive.entries[2].header.comp_solid);
        let before = packed(&archive, &original);
        if corrupt {
            let mut entries = archive.entries.to_vec();
            entries[1].header.hash_value.as_mut().unwrap()[0] ^= 1;
            archive.entries.replace_entries_preserving_ids(entries);
        }
        let mut plan = ResolvedEdit::default();
        plan.archive.quick_open = Some(QuickOpenPolicy::Always);
        plan.replacements.insert(
            2,
            Replacement::File(IncomingFile::capture(&replacement, 1).unwrap()),
        );
        let result = edit_plan(&mut archive, plan, EditMode::Apply);
        let bytes = std::fs::read(&path).unwrap();
        if corrupt {
            assert!(matches!(result, Err(RarError::HashMismatch { .. })));
            assert_eq!(bytes, original);
        } else {
            result.unwrap();
            assert_eq!(packed(&archive, &bytes), before);
            assert!(archive.entries[1].header.comp_solid);
            assert!(!archive.entries[2].header.comp_solid);
            assert_eq!(
                archive
                    .read_with_options("keep", Default::default())
                    .unwrap(),
                data
            );
            assert_eq!(
                archive
                    .read_with_options("tail", Default::default())
                    .unwrap(),
                b"new tail"
            );
        }
    }
}

#[test]
fn resplit_forwards_original_ciphertext_across_unrelated_boundaries() {
    use crate::archive::ArchiveEditor;
    use crate::options::{CreateOptions, QuickOpenPolicy};

    fn packed(first: &std::path::Path, plain: &[u8]) -> (Vec<u8>, u64) {
        let mut reader = RarArchive::open_with_password(first, "pw").unwrap();
        assert_eq!(
            reader
                .read_with_options("keep", Default::default())
                .unwrap(),
            plain
        );
        let keep = reader
            .entries
            .iter()
            .find(|e| e.header.name == "keep")
            .unwrap();
        assert!(keep.chunks.len() >= 3);
        let mut payload = Vec::new();
        for chunk in &keep.chunks {
            let volume = std::fs::read(&reader.volume_paths[chunk.volume_index]).unwrap();
            let start = chunk.data_offset as usize;
            let bytes = &volume[start..start + chunk.packed_size as usize];
            if !chunk.is_final {
                if let Some(crc) = chunk.crc32_val {
                    assert_eq!(crc, crc32fast::hash(bytes));
                } else {
                    let h = crate::format::rar5::blake2sp::hash(bytes);
                    assert!(chunk.extra_data.windows(h.len()).any(|w| w == h));
                }
            }
            payload.extend_from_slice(bytes);
        }
        (payload, keep.chunks[0].packed_size)
    }

    for blake2 in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("set.part1.rar");
        let mut writer = RarArchive::create_with_options(
            &first,
            CreateOptions {
                volume_size: Some(196_613),
                password: Some("pw".into()),
                encrypt_headers: true,
                quick_open: QuickOpenPolicy::Always,
                blake2,
                ..Default::default()
            },
        )
        .unwrap();
        let plain = vec![0x37; 650_013];
        writer.add_bytes("omit", &[0x92; 5447], 0).unwrap();
        writer.add_bytes("keep", &plain, 0).unwrap();
        writer.close().unwrap();
        let (before, old_boundary) = packed(&first, &plain);
        assert_eq!(before.len(), plain.len().next_multiple_of(16));
        assert_ne!(&before[..plain.len()], plain);
        let mut editor = ArchiveEditor::open_with_password(&first, "pw").unwrap();
        let id = editor.unique_entry("omit").unwrap();
        editor.delete_entries(&[id]).unwrap();
        drop(editor);
        let (after, new_boundary) = packed(&first, &plain);
        assert_ne!(old_boundary, new_boundary);
        assert!(before == after, "stored ciphertext or padding changed");
    }
}

#[test]
fn multivolume_comment_change_rewrites_the_set() {
    use crate::archive::{ArchiveEditor, ArchiveWriter, discover_volumes};
    use crate::{CompressionLevel, EditPlan, EntryWriteOptions, WriterOptions};

    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("mv-cmt-change.rar");
    {
        let stored = || EntryWriteOptions::new().compression_level(CompressionLevel::STORE);
        let mut writer = ArchiveWriter::create_with(
            &base,
            WriterOptions::new()
                .volume_size(32 * 1024)
                .solid_mode(crate::SolidMode::Continuous),
        )
        .unwrap();
        writer
            .add_bytes_with("a.bin", &vec![7u8; 100 * 1024], stored())
            .unwrap();
        writer
            .add_bytes_with("b.bin", &vec![8u8; 16 * 1024], stored())
            .unwrap();
        writer.finish().unwrap();
    }
    let volumes = discover_volumes(&base);
    assert!(volumes.len() > 1, "precondition: multi-volume set");
    for volume in &volumes {
        assert!(
            RarArchive::open(volume).unwrap().archive_solid,
            "every volume's main header must carry the solid flag"
        );
    }

    let mut editor = ArchiveEditor::open(&volumes[0]).unwrap();
    editor
        .apply(EditPlan::new().set_comment(b"new comment".to_vec()))
        .unwrap();
    drop(editor);

    let after = discover_volumes(&base);
    for volume in &after {
        assert!(
            RarArchive::open(volume).unwrap().archive_solid,
            "the comment rewrite must keep the solid flag"
        );
    }
    let mut archive = RarArchive::open(&after[0]).unwrap();
    assert_eq!(
        archive.get_comment().unwrap().as_deref(),
        Some(b"new comment".as_slice())
    );
    assert_eq!(
        archive.test().unwrap().1,
        0,
        "the rewritten set must verify"
    );
}

// Public progress callbacks are panic-isolated. Inject an unwind immediately
// outside that boundary, after the callback observes the first emitted entry.
thread_local! {
    static PANIC_AFTER_PROGRESS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn after_rewrite_progress() {
    if PANIC_AFTER_PROGRESS.replace(false) {
        panic!("rewrite progress");
    }
}

#[test]
fn single_volume_edit_retries_after_unwind() {
    check_edit_unwind(false);
}

#[test]
fn multivolume_edit_retries_after_unwind() {
    check_edit_unwind(true);
}

fn check_edit_unwind(multi: bool) {
    use crate::{
        ArchiveEditor, ArchiveReader, ArchiveWriter, CompressionLevel, EditOptions, EditPlan,
        EntryWriteOptions, WriterOptions, discover_volumes,
    };

    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("txn.rar");
    let mut options = WriterOptions::new();
    if multi {
        options = options.volume_size(32 * 1024).recovery_volume_count(1);
    }
    let mut writer = ArchiveWriter::create_with(&base, options).unwrap();
    let stored = EntryWriteOptions::new().compression_level(CompressionLevel::STORE);
    let payload = vec![7; 48 * 1024];
    writer
        .add_bytes_with("first.bin", &payload, stored)
        .unwrap();
    // The first member spans two parts, but retry needs later parts too.
    writer.add_bytes_with("keep.bin", &payload, stored).unwrap();
    writer.finish().unwrap();
    let path = if multi {
        let volumes = discover_volumes(&base);
        assert!(volumes.len() > 2);
        volumes[0].clone()
    } else {
        base
    };
    let snapshot = || {
        std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| {
                let file = entry.unwrap();
                (file.file_name(), std::fs::read(file.path()).unwrap())
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let before = snapshot();
    let mut editor = ArchiveEditor::open(&path).unwrap();
    let first = editor.unique_entry("first.bin").unwrap();
    let keep = editor.unique_entry("keep.bin").unwrap();
    let plan = if multi {
        EditPlan::new().rename(first, "renamed.bin")
    } else {
        EditPlan::new().replace_raw(first, b"changed", 1_700_000_000, 0)
    };
    let options = EditOptions::new().with_progress(|done, total| {
        if done > 0 && done < total {
            PANIC_AFTER_PROGRESS.set(true);
        }
    });
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        editor.apply_with(plan.clone().set_recovery(3), options)
    }))
    .unwrap_err();
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"rewrite progress"));
    assert!(snapshot() == before, "unwind left staged or altered files");
    assert_eq!(editor.path(), path);
    assert_eq!(
        editor.entries().map(|e| e.id()).collect::<Vec<_>>(),
        [first, keep]
    );

    editor.apply(plan).unwrap();
    let mut reader = ArchiveReader::open(&path).unwrap();
    let (name, expected) = if multi {
        ("renamed.bin", payload.as_slice())
    } else {
        ("first.bin", b"changed".as_slice())
    };
    let id = reader.unique_entry(name).unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), expected);
    let keep = reader.unique_entry("keep.bin").unwrap();
    assert_eq!(reader.read_entry(keep).unwrap(), payload);
}
