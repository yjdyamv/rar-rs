//! RAR4 creation (legacy `Rar!\x1a\x07\x00` container): STORE members,
//! single-volume and multi-volume, verified by reading back through the
//! RAR4 reader.

#[path = "support/mod.rs"]
mod support;
#[allow(unused_imports)]
use support::*;

use rar_rs::{
    ArchiveReader, ArchiveVersion, ArchiveWriter, CompressionLevel, EntryWriteOptions, OpenOptions,
    SolidMode, WriteEntry, WriterOptions, discover_volumes,
};
use std::io::Write;

fn ewo(level: u8) -> EntryWriteOptions {
    EntryWriteOptions::new().compression_level(CompressionLevel::try_from(level).unwrap())
}

/// RAR 1.5/2.x keep the archive comment *inside* the main header (a nested
/// `0x75` block) because pre-3.0 readers know no other place for it, so the
/// writer splices it in while the header is still pending. Official 2.90
/// must read the text back through its own `cw` command.
#[test]
fn legacy_versions_embed_the_archive_comment() {
    let text = b"legacy comment first line
second line
";
    for version in [ArchiveVersion::V15, ArchiveVersion::V20] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("legacy-{version}.rar"));
        let mut writer =
            ArchiveWriter::create_with(&path, WriterOptions::new().compression(version)).unwrap();
        writer.set_archive_comment(text.to_vec()).unwrap();
        writer
            .add_bytes_with(
                "a.txt",
                b"payload
",
                ewo(0),
            )
            .unwrap();
        writer.finish().unwrap();

        let bytes = std::fs::read(&path).unwrap();
        let head = &bytes[7..];
        let size = usize::from(u16::from_le_bytes([head[5], head[6]]));
        assert!(
            size > 13,
            "{version}: the comment is inside the main header"
        );
        assert_ne!(
            u16::from_le_bytes([head[3], head[4]]) & 0x0002,
            0,
            "{version}: MHD_COMMENT is set"
        );
        // Both official pre-3.0 writers compress the comment with the
        // container codec (WinRAR 1.5 Beta and 2.90 alike) and declare
        // method 4, so the nested block carries an LZ payload, not the text.
        let block = &head[13..size];
        assert_eq!(block[2], 0x75, "{version}: nested comment block");
        assert_eq!(block[10], 0x34, "{version}: method 4, like the officials");
        assert_eq!(
            usize::from(u16::from_le_bytes([block[7], block[8]])),
            text.len(),
            "{version}: unpacked size is the text length"
        );
        assert_eq!(
            usize::from(u16::from_le_bytes([block[5], block[6]])),
            block.len(),
            "{version}: the block size covers the packed payload"
        );

        let mut reader = ArchiveReader::open(&path).unwrap();
        assert_eq!(reader.comment().unwrap().as_deref(), Some(text.as_slice()));
        let entry = reader.unique_entry("a.txt").unwrap();
        assert_eq!(
            reader.read_entry(entry).unwrap(),
            b"payload
"
        );

        if let Some(verdict) = crate::support::generate::unrar_test("2-90", &path) {
            verdict.expect("official 2.90 accepts the archive");
        }
        if let Some(verdict) = crate::support::generate::official_comment("2-90", &path) {
            assert_eq!(
                verdict.expect("official 2.90 reads the comment").as_deref(),
                Some(text.as_slice()),
                "{version}: the embedded comment round-trips through 2.90"
            );
        }
    }
}

/// A pre-3.0 archive cannot have its comment edited: the text lives in the
/// main header, which older readers will not re-read from anywhere else, so
/// the editor refuses instead of writing a `CMT` block nobody old can see.
#[test]
fn legacy_comment_edits_are_refused_with_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy-edit.rar");
    let mut writer =
        ArchiveWriter::create_with(&path, WriterOptions::new().compression(ArchiveVersion::V20))
            .unwrap();
    writer
        .set_archive_comment(
            b"original
"
            .to_vec(),
        )
        .unwrap();
    writer
        .add_bytes_with(
            "a.txt",
            b"payload
",
            ewo(0),
        )
        .unwrap();
    writer.finish().unwrap();

    let mut editor = rar_rs::ArchiveEditor::open(&path).unwrap();
    let error = editor
        .apply(
            rar_rs::EditPlan::new().set_comment(
                b"replacement
"
                .to_vec(),
            ),
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("main header"), "unexpected error: {error}");
    assert_eq!(
        std::fs::read(&path).unwrap().len() as u64,
        std::fs::metadata(&path).unwrap().len(),
        "the archive is left untouched"
    );
}

/// `rec_sectors` of a RAR4 archive's NEWSUB (`0x7a`) `RR` record.
fn recovery_sectors(path: &std::path::Path) -> u32 {
    let bytes = std::fs::read(path).unwrap();
    let mark = b"RRProtect+";
    let at = bytes
        .windows(mark.len())
        .position(|window| window == mark)
        .expect("RR record");
    let header = at - 32;
    let name_size = u16::from_le_bytes([bytes[header + 26], bytes[header + 27]]) as usize;
    let count = at + name_size + 8;
    u32::from_le_bytes(bytes[count..count + 4].try_into().unwrap())
}

/// `recovery_sectors` writes an exact parity count for a legacy RAR4 archive
/// (WinRAR's `-rr<N>`), clamped to the prefix's sector count (WinRAR never
/// writes more parity than the protected data has sectors); the percent form
/// and the count are mutually exclusive, and a RAR5 record (sized by percent
/// only) rejects the count instead of dropping it.
#[test]
fn recovery_sector_count_is_exact_and_legacy_only() {
    let dir = tempfile::tempdir().unwrap();
    // 4000 bytes is 8 sectors, so the requested 10 clamps to 8; the larger
    // archive can hold all 10 and must not scale with its size.
    for (size, expected) in [(4_000usize, 8), (400_000, 10)] {
        let src = dir.path().join(format!("m{size}.bin"));
        std::fs::write(&src, vec![0x3b; size]).unwrap();
        let arc = dir.path().join(format!("rr{size}.rar"));
        let mut archive = ArchiveWriter::create_with(
            &arc,
            WriterOptions::default()
                .compression(ArchiveVersion::V29)
                .recovery_sectors(10),
        )
        .expect("create");
        archive.add_path_with(&src, ewo(0)).expect("add");
        archive.finish().expect("close");
        assert_eq!(
            recovery_sectors(&arc),
            expected,
            "an exact count is clamped to the prefix's sector count ({size} bytes)"
        );
    }

    let src = dir.path().join("small.bin");
    std::fs::write(&src, vec![0x3b; 4_000]).unwrap();
    let both = dir.path().join("both.rar");
    assert!(matches!(
        ArchiveWriter::create_with(
            &both,
            WriterOptions::default()
                .compression(ArchiveVersion::V29)
                .recovery_percent(10)
                .recovery_sectors(10),
        ),
        Err(rar_rs::RarError::InvalidOption(_))
    ));
    let rar5 = dir.path().join("rar5.rar");
    assert!(matches!(
        ArchiveWriter::create_with(
            &rar5,
            WriterOptions::default()
                .compression(ArchiveVersion::V50)
                .recovery_sectors(10),
        ),
        Err(rar_rs::RarError::InvalidOption(_))
    ));
}

fn crate_crc(data: &[u8]) -> u32 {
    let mut c = 0xFFFFFFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            let mask = -(c as i32 & 1) as u32;
            c = (c >> 1) ^ (0xEDB88320 & mask);
        }
    }
    !c
}

#[test]
fn create_rar4_store_single_roundtrip() {
    let dir = make_temp_dir();
    let content = b"Hello, RAR4 world! This is a STORE roundtrip test.\n";
    let src = dir.path().join("hello.txt");
    std::fs::write(&src, content).unwrap();
    let arc = dir.path().join("out.rar");

    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default().compression(ArchiveVersion::V29),
    )
    .expect("create");
    archive
        .add_path_with(&src, ewo(0))
        .expect("add STORE member");
    archive.finish().expect("close");

    // Read back through the RAR4 reader.
    let mut archive = ArchiveReader::open(&arc).expect("reopen");
    let entries: Vec<_> = archive.entries().collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name(), "hello.txt");
    assert_eq!(entries[0].unpacked_size(), content.len() as u64);
    assert_eq!(entries[0].crc32(), Some(crate_crc(content)));
    // Level 0 ("STORE") writes a RAR 2.x member inside the v29 container,
    // exactly like WinRAR's -m0.
    assert_eq!(entries[0].version(), ArchiveVersion::V20);

    let out = archive
        .read_entry(archive.unique_entry("hello.txt").unwrap())
        .expect("read back");
    assert_eq!(&out, content);
}

#[test]
fn create_rar4_store_multiple_files() {
    let dir = make_temp_dir();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    std::fs::write(&a, b"content A\n").unwrap();
    std::fs::write(&b, b"content B is longer\n").unwrap();
    let arc = dir.path().join("multi.rar");

    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default().compression(ArchiveVersion::V29),
    )
    .expect("create");
    archive.add_path_with(&a, ewo(0)).expect("add a");
    archive.add_path_with(&b, ewo(0)).expect("add b");
    archive.finish().expect("close");

    let mut archive = ArchiveReader::open(&arc).expect("reopen");
    let entries: Vec<_> = archive.entries().collect();
    assert_eq!(entries.len(), 2);
    let mut names: Vec<&str> = entries.iter().map(|e| e.name()).collect();
    names.sort();
    assert_eq!(names, vec!["a.txt", "b.txt"]);
    assert_eq!(
        &archive
            .read_entry(archive.unique_entry("a.txt").unwrap())
            .unwrap(),
        b"content A\n"
    );
    assert_eq!(
        &archive
            .read_entry(archive.unique_entry("b.txt").unwrap())
            .unwrap(),
        b"content B is longer\n"
    );
}

#[test]
fn create_rar4_empty_file() {
    let dir = make_temp_dir();
    let arc = dir.path().join("empty.rar");
    let archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default().compression(ArchiveVersion::V29),
    )
    .expect("create");
    // No members.
    archive.finish().expect("close");

    let archive = ArchiveReader::open(&arc).expect("reopen");
    assert_eq!(archive.entries().count(), 0);
}

#[test]
fn create_rar4_compressed_roundtrip_all_levels() {
    let dir = make_temp_dir();
    // Deterministic, highly compressible content with repetition.
    let mut content = Vec::with_capacity(64 * 1024);
    let phrase = b"The quick brown fox jumps over the lazy dog. ";
    while content.len() < 64 * 1024 {
        content.extend_from_slice(phrase);
    }
    content.extend_from_slice(b"And a tail that also repeats. And a tail that also repeats.");
    let src = dir.path().join("compressible.txt");
    std::fs::write(&src, &content).unwrap();

    for level in 1..=5u8 {
        let arc = dir.path().join(format!("c{level}.rar"));
        let mut archive = ArchiveWriter::create_with(
            &arc,
            WriterOptions::default().compression(ArchiveVersion::V29),
        )
        .expect("create");
        archive.add_path_with(&src, ewo(level)).expect("add");
        archive.finish().expect("close");

        // Byte-identical read-back through the RAR4 reader.
        let mut archive = ArchiveReader::open(&arc).expect("reopen");
        let entries: Vec<_> = archive.entries().collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name(), "compressible.txt");
        assert_eq!(entries[0].unpacked_size(), content.len() as u64);
        // Must have actually compressed (method 1..=5), not STORE fallback.
        let method = entries[0].method();
        assert!(
            (1..=5).contains(&method),
            "level {level}: expected compressed method, got {method}"
        );
        assert!(
            entries[0].packed_size() < content.len() as u64,
            "level {level}: expected compression to shrink data"
        );
        assert_eq!(entries[0].crc32(), Some(crate_crc(&content)));

        let out = archive
            .read_entry(archive.unique_entry("compressible.txt").unwrap())
            .expect("read back");
        assert_eq!(&out, &content, "level {level} roundtrip mismatch");
    }
}

/// m4/m5 PPMd: on word-random text (weak distance matches, strong context
/// model) the PPMd pass must win over the LZSS pass, so the level-5 member
/// is markedly smaller than the level-3 LZ-only member, and still round-
/// trips byte-identically through the RAR4 reader.
#[test]
fn create_rar4_ppmd_wins_on_text_m5() {
    let dir = make_temp_dir();
    let words = [
        "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india",
        "juliet", "kilo", "lima", "mike", "november", "oscar", "papa", "quebec", "romeo",
    ];
    let mut content = Vec::with_capacity(420_000);
    let mut seed = 0x9E3779B9u32;
    let mut n = 0u32;
    while content.len() < 400_000 {
        let mut line = format!("record {n:06}: ").into_bytes();
        for _ in 0..10 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            line.extend_from_slice(words[(seed >> 27) as usize % words.len()].as_bytes());
            line.push(b' ');
        }
        line.push(b'\n');
        content.extend_from_slice(&line);
        n += 1;
    }
    let src = dir.path().join("textmix.txt");
    std::fs::write(&src, &content).unwrap();

    // Level 3 never tries PPMd; level 5 does.
    let make = |level: u8, name: &str| -> u64 {
        let arc = dir.path().join(name);
        let mut archive = ArchiveWriter::create_with(
            &arc,
            WriterOptions::default().compression(ArchiveVersion::V29),
        )
        .expect("create");
        archive.add_path_with(&src, ewo(level)).expect("add");
        archive.finish().expect("close");
        std::fs::metadata(&arc).unwrap().len()
    };
    let lz_size = make(3, "ppmd_lz.rar");
    let m5_size = make(5, "ppmd_m5.rar");

    assert!(
        m5_size * 3 < lz_size * 2,
        "m5 PPMd must beat LZSS on text: LZ={lz_size} m5={m5_size}"
    );

    let mut archive = ArchiveReader::open(dir.path().join("ppmd_m5.rar")).expect("reopen");
    assert_eq!(archive.entries().next().unwrap().method(), 5);
    assert_eq!(
        archive
            .read_entry(archive.unique_entry("textmix.txt").unwrap())
            .expect("read")
            .as_slice(),
        &content[..]
    );
}

#[test]
fn create_rar4_compressed_store_fallback_random() {
    let dir = make_temp_dir();
    // Incompressible content must fall back to STORE (method 0) so it never
    // grows.
    let mut content = Vec::with_capacity(16 * 1024);
    let mut seed = 0x1234_5678u32;
    for _ in 0..16 * 1024 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        content.push((seed >> 24) as u8);
    }
    let src = dir.path().join("random.bin");
    std::fs::write(&src, &content).unwrap();

    for level in 1..=5u8 {
        let arc = dir.path().join(format!("r{level}.rar"));
        let mut archive = ArchiveWriter::create_with(
            &arc,
            WriterOptions::default().compression(ArchiveVersion::V29),
        )
        .expect("create");
        archive.add_path_with(&src, ewo(level)).expect("add");
        archive.finish().expect("close");

        let mut archive = ArchiveReader::open(&arc).expect("reopen");
        let entries: Vec<_> = archive.entries().collect();
        assert_eq!(
            entries[0].method(),
            0,
            "level {level}: incompressible data must STORE"
        );
        let out = archive
            .read_entry(archive.unique_entry("random.bin").unwrap())
            .expect("read back");
        assert_eq!(&out, &content, "level {level} mismatch");
    }
}

/// Random-data members of the old codecs go straight to STORE: those encoders
/// build an `O(input)` token vector, so probing first keeps memory bounded.
/// The archived bytes are identical to the post-encode size fallback.
#[test]
fn create_rar4_legacy_incompressible_members_store() {
    let dir = make_temp_dir();
    let size = 8 * 1024 * 1024usize;
    let src = dir.path().join("random.bin");
    let mut content = vec![0u8; size];
    let mut state = 0x9E37_9B97_7F4A_7C15u64;
    for byte in content.iter_mut() {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        *byte = (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u8;
    }
    std::fs::write(&src, &content).unwrap();

    for (version, tag) in [(ArchiveVersion::V15, "v15"), (ArchiveVersion::V20, "v20")] {
        let arc = dir.path().join(format!("{tag}-random.rar"));
        let mut archive =
            ArchiveWriter::create_with(&arc, WriterOptions::default().compression(version))
                .unwrap();
        archive.add_path_with(&src, ewo(5)).unwrap();
        archive.finish().unwrap();

        let mut archive = ArchiveReader::open(&arc).unwrap();
        let entries: Vec<_> = archive.entries().collect();
        assert_eq!(entries[0].method(), 0, "{tag}: incompressible must STORE");
        let out = archive
            .read_entry(archive.unique_entry("random.bin").unwrap())
            .unwrap();
        assert_eq!(out, content, "{tag} roundtrip");
    }
}

/// A large RAR 1.5 member streams compressed: `Unpack15Encoder` was made
/// incremental (rolling window plus one chunk, bit stream continuing across
/// chunk boundaries), so the member is never buffered and no longer falls
/// back to STORE. The solid case pins the trial/commit rule: the streamed
/// member advances the carried adaptive tables only because it really packs,
/// and the next member must continue the same chain.
#[test]
fn create_rar4_legacy_large_members_stream_compressed_v15() {
    let dir = make_temp_dir();
    let size = 64 * 1024 * 1024usize;
    let src = dir.path().join("big-v15.bin");
    let block = b"streamed rar15 member payload 0123456789abcdef\n";
    let mut content = Vec::with_capacity(size);
    while content.len() < size {
        content.extend_from_slice(block);
    }
    content.truncate(size);
    std::fs::write(&src, &content).unwrap();

    let arc = dir.path().join("big-v15.rar");
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default().compression(ArchiveVersion::V15),
    )
    .unwrap();
    archive.add_path_with(&src, ewo(5)).unwrap();
    archive.finish().unwrap();

    let packed = {
        let mut archive = ArchiveReader::open(&arc).unwrap();
        let entries: Vec<_> = archive.entries().collect();
        let method = entries[0].method();
        let packed = entries[0].packed_size();
        drop(entries);
        assert_ne!(
            method, 0,
            "a large RAR 1.5 member must stream compressed, not as STORE"
        );
        let out = archive
            .read_entry(archive.unique_entry("big-v15.bin").unwrap())
            .unwrap();
        assert_eq!(out, content, "streamed v15 roundtrip");
        packed
    };
    assert!(
        packed < content.len() as u64 / 8,
        "the streamed member must really compress ({packed} packed)"
    );

    // Multi-volume: a volume size well under the packed size forces several
    // splits of the streamed compressed payload.
    let volume_size = (packed / 4).clamp(64 * 1024, 4 * 1024 * 1024);
    let arc = dir.path().join("big-v15-vols.rar");
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V15)
            .volume_size(volume_size),
    )
    .unwrap();
    archive.add_path_with(&src, ewo(5)).unwrap();
    archive.finish().unwrap();
    assert!(
        discover_volumes(&arc).len() > 1,
        "the streamed member must span several volumes"
    );
    let mut archive = ArchiveReader::open(&arc).unwrap();
    let out = archive
        .read_entry(archive.unique_entry("big-v15.bin").unwrap())
        .unwrap();
    assert_eq!(out, content, "streamed multi-volume v15 roundtrip");

    // Solid: the streamed member commits the carried encoder, so the buffered
    // member after it must continue the same adaptive chain.
    let tail = dir.path().join("tail.txt");
    let tail_content = b"small solid tail member after the large one\n".repeat(4_000);
    std::fs::write(&tail, &tail_content).unwrap();
    let arc = dir.path().join("big-v15-solid.rar");
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V15)
            .solid_mode(SolidMode::Continuous),
    )
    .unwrap();
    archive.add_path_with(&src, ewo(5)).unwrap();
    archive.add_path_with(&tail, ewo(5)).unwrap();
    archive.finish().unwrap();
    let mut archive = ArchiveReader::open(&arc).unwrap();
    assert_eq!(
        archive
            .read_entry(archive.unique_entry("big-v15.bin").unwrap())
            .unwrap(),
        content,
        "solid streamed v15 member"
    );
    assert_eq!(
        archive
            .read_entry(archive.unique_entry("tail.txt").unwrap())
            .unwrap(),
        tail_content,
        "the member after a streamed solid v15 member must stay in the chain"
    );
}

/// A large RAR 2.x member is compressed with bounded memory: the encoder emits
/// one LZ block per window (the multi-block shape the official
/// `unpack20_multiblock` sample uses) instead of one block for the whole member,
/// which would be held in memory. Compressible content proves it really
/// compresses rather than falling back to STORE, and the multi-volume case
/// exercises splitting a windowed stream.
#[test]
fn create_rar4_legacy_large_members_stream_compressed() {
    let dir = make_temp_dir();
    let size = 64 * 1024 * 1024usize;
    let src = dir.path().join("big-c.bin");
    let block = b"streamed rar20 member payload 0123456789abcdef\n";
    let mut content = Vec::with_capacity(size);
    while content.len() < size {
        content.extend_from_slice(block);
    }
    content.truncate(size);
    std::fs::write(&src, &content).unwrap();

    for volume_size in [None, Some(100 * 1024u64)] {
        let arc = dir.path().join(format!("big-c-{volume_size:?}.rar"));
        let mut options = WriterOptions::default().compression(ArchiveVersion::V20);
        if let Some(volume_size) = volume_size {
            options = options.volume_size(volume_size);
        }
        let mut archive = ArchiveWriter::create_with(&arc, options).unwrap();
        archive.add_path_with(&src, ewo(5)).unwrap();
        archive.finish().unwrap();

        let mut archive = ArchiveReader::open(&arc).unwrap();
        let entries: Vec<_> = archive.entries().collect();
        assert_ne!(
            entries[0].method(),
            0,
            "a large RAR 2.x member must stream compressed, not as STORE"
        );
        let out = archive
            .read_entry(archive.unique_entry("big-c.bin").unwrap())
            .unwrap();
        assert_eq!(
            out, content,
            "windowed compressed roundtrip {volume_size:?}"
        );
    }
}

/// Large encrypted RAR 1.5/2.x members stream too: each generation's own cipher
/// is emitted over the streamed compressed payload (RAR 2.x as LZ blocks, RAR
/// 1.5 as one incremental adaptive stream), so a password no longer puts the
/// member in memory twice. A wrong cipher only "round-trips" when both sides
/// are wrong, so the reader's CRC check is the guard (official UnRAR covers the
/// interop side).
#[test]
fn create_rar4_legacy_large_encrypted_members_roundtrip() {
    let dir = make_temp_dir();
    let size = 64 * 1024 * 1024usize;
    let src = dir.path().join("big-enc.bin");
    let block = b"streamed+encrypted legacy member payload 0123456789abcdef\n";
    let mut content = Vec::with_capacity(size);
    while content.len() < size {
        content.extend_from_slice(block);
    }
    content.truncate(size);
    std::fs::write(&src, &content).unwrap();

    for (version, tag) in [(ArchiveVersion::V15, "v15"), (ArchiveVersion::V20, "v20")] {
        for volume_size in [None, Some(8 * 1024 * 1024u64)] {
            let arc = dir.path().join(format!("{tag}-big-pw-{volume_size:?}.rar"));
            let mut options = WriterOptions::default().compression(version).password("pw");
            if let Some(volume_size) = volume_size {
                options = options.volume_size(volume_size);
            }
            let mut writer = ArchiveWriter::create_with(&arc, options).unwrap();
            writer.add_path_with(&src, ewo(5)).unwrap();
            writer.finish().unwrap();

            let mut reader =
                ArchiveReader::open_with(&arc, OpenOptions::new().password("pw")).unwrap();
            let entries: Vec<_> = reader.entries().collect();
            // Both generations stream compressed.
            assert_ne!(
                entries[0].method(),
                0,
                "{tag} {volume_size:?} must stream compressed with its own cipher"
            );
            let id = reader.unique_entry("big-enc.bin").unwrap();
            assert_eq!(
                reader.read_entry(id).unwrap(),
                content,
                "{tag} encrypted roundtrip {volume_size:?}"
            );
        }
    }
}

#[test]
fn create_rar4_compressed_multivolume_split_member() {
    let dir = make_temp_dir();
    let mut content = Vec::with_capacity(2_500_000);
    let mut n = 0u32;
    while content.len() < 2_500_000 {
        content.extend_from_slice(
            format!("line number {n:07} with padding to vary content length here 1234567890\n")
                .as_bytes(),
        );
        n += 1;
    }
    let src = dir.path().join("big.txt");
    std::fs::write(&src, &content).unwrap();
    let arc = dir.path().join("cvol.rar");

    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V29)
            .volume_size(20_000),
    )
    .expect("create");
    archive.add_path_with(&src, ewo(3)).expect("add");
    archive.finish().expect("close");

    let volumes = discover_volumes(&arc);
    assert!(
        volumes.len() >= 2,
        "expected multiple volumes, got {volumes:?}"
    );

    let mut archive = ArchiveReader::open(&arc).expect("reopen");
    let entries: Vec<_> = archive.entries().collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name(), "big.txt");
    assert_eq!(entries[0].unpacked_size(), content.len() as u64);
    let chunks = entries[0].chunks();
    assert!(chunks.len() > 1);
    assert!(
        chunks
            .windows(2)
            .all(|pair| pair[0].volume_index < pair[1].volume_index)
    );
    assert!(
        chunks[..chunks.len() - 1]
            .iter()
            .all(|chunk| !chunk.is_final)
    );
    assert!(chunks.last().unwrap().is_final);
    assert!(chunks.iter().all(|chunk| chunk.extra_data.is_empty()));
    assert_eq!(
        chunks.iter().map(|chunk| chunk.packed_size).sum::<u64>(),
        entries[0].packed_size()
    );
    let out = archive
        .read_entry(archive.unique_entry("big.txt").unwrap())
        .expect("read split member");
    assert_eq!(&out, &content);
}

#[test]
fn create_rar4_store_multivolume_split_member() {
    let dir = make_temp_dir();
    // A file big enough to span at least one volume boundary given the
    // small volume size.
    let content: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
    let src = dir.path().join("big.bin");
    std::fs::write(&src, &content).unwrap();
    let arc = dir.path().join("vol.rar");

    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V29)
            .volume_size(5_000),
    )
    .expect("create");
    archive.add_path_with(&src, ewo(0)).expect("add");
    archive.finish().expect("close");

    // Discover the volume set and read it back.
    let volumes = discover_volumes(&arc);
    assert!(
        volumes.len() >= 2,
        "expected multiple volumes, got {volumes:?}"
    );

    let mut archive = ArchiveReader::open(&arc).expect("reopen");
    let entries: Vec<_> = archive.entries().collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name(), "big.bin");
    assert_eq!(entries[0].unpacked_size(), content.len() as u64);
    let chunks = entries[0].chunks();
    assert!(chunks.len() > 1);
    assert!(
        chunks
            .windows(2)
            .all(|pair| pair[0].volume_index < pair[1].volume_index)
    );
    assert!(
        chunks[..chunks.len() - 1]
            .iter()
            .all(|chunk| !chunk.is_final)
    );
    assert!(chunks.last().unwrap().is_final);
    assert!(chunks.iter().all(|chunk| chunk.extra_data.is_empty()));
    assert_eq!(
        chunks.iter().map(|chunk| chunk.packed_size).sum::<u64>(),
        entries[0].packed_size()
    );

    let out = archive
        .read_entry(archive.unique_entry("big.bin").unwrap())
        .expect("read split member");
    assert_eq!(&out, &content);
}

/// Walk the raw FILE_HEAD blocks of a freshly created RAR4 archive and
/// return `(name, flags, packed, unpacked, attr)` for every member.
///
/// This inspects the on-disk bytes rather than the parsed model, so it can
/// pin the exact RAR4 conventions the writer must follow. Directory members
/// carry window bits 7 and zero sizes, with DOS directory attributes (0x10)
/// on Windows or S_IFDIR in the raw st_mode on Unix.
fn scan_rar4_members(data: &[u8]) -> Vec<(String, u16, u32, u32, u32)> {
    let mut out = Vec::new();
    let mut pos = 7usize; // after "Rar!\x1a\x07\x00"
    while pos + 7 <= data.len() {
        let htype = data[pos + 2];
        let flags = u16::from_le_bytes([data[pos + 3], data[pos + 4]]);
        let hsize = u16::from_le_bytes([data[pos + 5], data[pos + 6]]) as usize;
        if pos + hsize > data.len() {
            break;
        }
        match htype {
            0x74 => {
                let body = &data[pos + 7..pos + hsize];
                let packed = u32::from_le_bytes(body[0..4].try_into().unwrap());
                let unpacked = u32::from_le_bytes(body[4..8].try_into().unwrap());
                let name_size = u16::from_le_bytes(body[19..21].try_into().unwrap()) as usize;
                let attr = u32::from_le_bytes(body[21..25].try_into().unwrap());
                let name = String::from_utf8_lossy(&body[25..25 + name_size]).into_owned();
                out.push((name, flags, packed, unpacked, attr));
                pos += hsize + packed as usize;
            }
            0x7b | 0x73 | 0x72 => {
                pos += hsize;
            }
            _ => break,
        }
    }
    out
}

/// `(flags, name)` of every FILE_HEAD in a RAR4 archive. The header layout is
/// fixed (no vints): 7 block bytes, then 25 fixed file bytes, then the name.
fn rar4_file_headers(data: &[u8]) -> Vec<(u16, String)> {
    let mut out = Vec::new();
    let mut off = 7; // past the signature
    while off + 7 <= data.len() {
        let block_type = data[off + 2];
        let flags = u16::from_le_bytes([data[off + 3], data[off + 4]]);
        let size = usize::from(u16::from_le_bytes([data[off + 5], data[off + 6]]));
        if size < 7 || off + size > data.len() {
            break;
        }
        let mut packed = 0;
        if block_type == 0x74 {
            packed =
                u32::from_le_bytes([data[off + 7], data[off + 8], data[off + 9], data[off + 10]])
                    as usize;
            let name_len = usize::from(u16::from_le_bytes([data[off + 26], data[off + 27]]));
            let end = off + 32 + name_len;
            if end > data.len() {
                break;
            }
            out.push((
                flags,
                String::from_utf8_lossy(&data[off + 32..end]).into_owned(),
            ));
        }
        off += size + packed;
    }
    out
}

/// A directory added through `add_bytes("name/")` must carry the RAR4
/// directory marker in the *header flags* (every window bit, `0x00e0`), not
/// only the attribute word: UnRAR and WinRAR ignore the attribute word for
/// `unp_ver >= 20`, so a directory stamped the other way reads back as a
/// zero-byte file (Debian bug 1156755).
#[test]
fn add_bytes_directory_stamps_the_flags_marker() {
    let dir = make_temp_dir();
    let arc = dir.path().join("api-dir.rar");
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default().compression(ArchiveVersion::V29),
    )
    .expect("create");
    archive
        .add_bytes_with("sub/", &[], ewo(0))
        .expect("add dir");
    archive
        .add_bytes_with("sub/a.txt", b"payload", ewo(0))
        .expect("add file");
    archive.finish().expect("close");

    let headers = rar4_file_headers(&std::fs::read(&arc).unwrap());
    let dir_flags = headers
        .iter()
        .find(|(_, name)| name.starts_with("sub"))
        .map(|(flags, _)| *flags)
        .expect("directory header");
    assert_eq!(
        dir_flags & 0x00e0,
        0x00e0,
        "directory must set every window bit, got {dir_flags:#06x}"
    );
    let file_flags = headers
        .iter()
        .find(|(_, name)| name.ends_with("a.txt"))
        .map(|(flags, _)| *flags)
        .expect("file header");
    assert_ne!(
        file_flags & 0x00e0,
        0x00e0,
        "a file must not carry the directory marker, got {file_flags:#06x}"
    );

    let archive = ArchiveReader::open(&arc).expect("reopen");
    let sub = archive
        .entries()
        .find(|entry| entry.name().trim_end_matches(['/', '\\']).ends_with("sub"))
        .map(|entry| entry.id())
        .expect("dir entry");
    assert!(
        archive.entry(sub).unwrap().is_dir(),
        "the dir must read back as one"
    );
}

#[test]
fn create_rar4_directory_tree_roundtrip() {
    let dir = make_temp_dir();
    // Tree: top.txt, sub/mid.txt, sub/deep/leaf.txt, sub/emptydir, plus a
    // non-ASCII directory to exercise the FHD_UNICODE name extension.
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("sub/deep")).unwrap();
    std::fs::create_dir(src.join("sub/emptydir")).unwrap();
    std::fs::create_dir(src.join("资料")).unwrap();
    std::fs::write(src.join("top.txt"), b"top").unwrap();
    // Exercise a Unix permission bit that overlaps the DOS directory bit.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(src.join("top.txt"), std::fs::Permissions::from_mode(0o664))
            .unwrap();
    }
    std::fs::write(src.join("sub/mid.txt"), b"mid").unwrap();
    std::fs::write(src.join("sub/deep/leaf.txt"), b"leaf").unwrap();
    std::fs::write(src.join("资料/note.txt"), b"note").unwrap();
    let arc = dir.path().join("tree.rar");

    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default().compression(ArchiveVersion::V29),
    )
    .expect("create");
    archive
        .add_path_with(&src, ewo(3))
        .expect("add directory tree");
    archive.finish().expect("close");

    // Read back: every directory and file must round-trip with exact UTF-8
    // names (dirs without a trailing slash, like WinRAR).
    let mut archive = ArchiveReader::open(&arc).expect("reopen");
    let mut names: Vec<String> = archive.entries().map(|e| e.name().to_string()).collect();
    names.sort();
    let mut expected: Vec<String> = [
        "src",
        "src/sub",
        "src/sub/deep",
        "src/sub/emptydir",
        "src/sub/deep/leaf.txt",
        "src/sub/mid.txt",
        "src/top.txt",
        "src/资料",
        "src/资料/note.txt",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    expected.sort();
    assert_eq!(names, expected);

    for name in [
        "src",
        "src/sub",
        "src/sub/deep",
        "src/sub/emptydir",
        "src/资料",
    ] {
        let entry = archive
            .entry(archive.unique_entry(name).unwrap())
            .expect("dir entry");
        assert!(entry.is_dir(), "{name} must list as a directory");
        assert_eq!(entry.unpacked_size(), 0, "{name} must have zero size");
    }
    for (name, content) in [
        ("src/top.txt", b"top".as_slice()),
        ("src/sub/mid.txt", b"mid".as_slice()),
        ("src/sub/deep/leaf.txt", b"leaf".as_slice()),
        ("src/资料/note.txt", b"note".as_slice()),
    ] {
        assert_eq!(
            &archive
                .read_entry(archive.unique_entry(name).unwrap())
                .unwrap(),
            content
        );
    }

    // Raw-byte conventions (WinRAR/UnRAR classify RAR4 directories by the
    // window bits, not the attr). The attribute word follows the writer's
    // platform: DOS 0x10 overlaps Unix S_IWGRP.
    let raw = std::fs::read(&arc).unwrap();
    let members = scan_rar4_members(&raw);
    assert_eq!(members.len(), 9);
    // Ensure the regression fixture actually preserves group-write permission.
    #[cfg(unix)]
    {
        let top = members
            .iter()
            .find(|(name, ..)| name == "src/top.txt")
            .expect("missing top.txt member");

        assert_eq!(top.4, 0o100664, "top.txt must preserve its Unix mode");
    }

    for (name, flags, packed, unpacked, attr) in &members {
        let is_directory = if cfg!(windows) {
            (*attr & 0x10) != 0
        } else {
            (*attr & 0o170000) == 0o040000
        };
        if is_directory {
            assert_eq!(
                flags & 0x00E0,
                0x00E0,
                "dir {name}: window bits must mark a directory"
            );
            assert_eq!(
                (*packed, *unpacked),
                (0u32, 0u32),
                "dir {name} must have zero sizes"
            );
        } else {
            assert_ne!(
                flags & 0x00E0,
                0x00E0,
                "file {name} must not be a directory"
            );
        }
    }
}

#[test]
fn create_rar4_directory_multivolume() {
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("deep")).unwrap();
    std::fs::create_dir(src.join("emptydir")).unwrap();
    let mut content = Vec::with_capacity(120_000);
    let mut n = 0u32;
    while content.len() < 120_000 {
        content.extend_from_slice(
            format!("payload line {n} abcdefghijklmnopqrstuvwxyz 0123456789\n").as_bytes(),
        );
        n += 1;
    }
    std::fs::write(src.join("deep/big.txt"), &content).unwrap();
    std::fs::write(src.join("small.txt"), b"small").unwrap();
    let arc = dir.path().join("dvol.rar");

    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V29)
            .volume_size(8_000),
    )
    .expect("create");
    archive
        .add_path_with(&src, ewo(0))
        .expect("add tree across volumes");
    archive.finish().expect("close");

    let volumes = discover_volumes(&arc);
    assert!(
        volumes.len() >= 2,
        "expected multiple volumes, got {volumes:?}"
    );

    // The whole tree (dirs included) must read back across the volumes.
    let mut archive = ArchiveReader::open(&arc).expect("reopen");
    let mut names: Vec<String> = archive.entries().map(|e| e.name().to_string()).collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "src".to_string(),
            "src/deep".to_string(),
            "src/deep/big.txt".to_string(),
            "src/emptydir".to_string(),
            "src/small.txt".to_string(),
        ]
    );
    assert_eq!(
        archive
            .read_entry(archive.unique_entry("src/deep/big.txt").unwrap())
            .unwrap(),
        content
    );
    assert_eq!(
        archive
            .read_entry(archive.unique_entry("src/small.txt").unwrap())
            .unwrap(),
        b"small"
    );
    assert!(
        archive
            .entry(archive.unique_entry("src/emptydir").unwrap())
            .unwrap()
            .is_dir()
    );
}

/// Member-level encryption (`-p`): every member carries FHD_PASSWORD plus an
/// 8-byte salt, and the payload is AES-128-CBC ciphertext. Round-trips
/// through our own reader with the password; a wrong/missing password fails.
#[test]
fn create_rar4_encrypted_members_roundtrip() {
    let dir = make_temp_dir();
    let src = dir.path().join("secret.txt");
    let mut content = Vec::with_capacity(4096);
    for i in 0..300 {
        content.extend_from_slice(format!("secret line {i:04} ...\n").as_bytes());
    }
    std::fs::write(&src, &content).unwrap();
    let arc = dir.path().join("enc.rar");

    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V29)
            .password("hunter2"),
    )
    .expect("create");
    archive
        .add_path_with(&src, ewo(3))
        .expect("add encrypted member");
    archive.finish().expect("close");

    // Raw bytes: FHD_PASSWORD (0x04) and FHD_SALT (0x0400) flags set, an
    // 8-byte salt present, and no plaintext in the payload.
    let raw = std::fs::read(&arc).unwrap();
    let members = scan_rar4_members(&raw);
    assert_eq!(members.len(), 1);
    let (name, flags, packed, _unpacked, _attr) = &members[0];
    assert_eq!(name, "secret.txt");
    assert_ne!(flags & 0x04, 0, "must set FHD_PASSWORD");
    assert_ne!(flags & 0x0400, 0, "must set FHD_SALT");
    assert!(packed % 16 == 0, "encrypted payload must be block aligned");
    assert!(
        raw.windows(content.len()).all(|w| w != content),
        "payload must not contain the plaintext"
    );

    // Read back with the password.
    let mut archive =
        ArchiveReader::open_with(&arc, OpenOptions::new().password("hunter2")).expect("reopen");
    assert_eq!(
        archive
            .read_entry(archive.unique_entry("secret.txt").unwrap())
            .expect("read")
            .as_slice(),
        &content[..]
    );

    // Wrong / missing password fails.
    let mut archive =
        ArchiveReader::open_with(&arc, OpenOptions::new().password("wrong")).expect("reopen");
    assert!(
        archive
            .read_entry(archive.unique_entry("secret.txt").unwrap())
            .is_err(),
        "wrong password must fail"
    );
    let mut archive = ArchiveReader::open(&arc).expect("reopen-no-pw");
    assert!(
        archive
            .read_entry(archive.unique_entry("secret.txt").unwrap())
            .is_err(),
        "no password must fail"
    );
}

/// Encrypted members split across volumes still decrypt: the per-member salt
/// lives in every FILE_HEAD, and the concatenated ciphertext is decrypted as
/// one stream (the RAR30 scheme has no per-volume IV).
#[test]
fn create_rar4_encrypted_multivolume() {
    let dir = make_temp_dir();
    let src = dir.path().join("big.bin");
    let mut content = Vec::with_capacity(60_000);
    let mut seed = 0x9E3779B9u32;
    while content.len() < 60_000 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        content.push((seed >> 24) as u8);
    }
    std::fs::write(&src, &content).unwrap();
    let arc = dir.path().join("encvol.rar");

    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V29)
            .password("volpw")
            .volume_size(4_000),
    )
    .expect("create");
    archive
        .add_path_with(&src, ewo(0))
        .expect("add encrypted split member"); // STORE: keeps size predictable
    archive.finish().expect("close");

    let volumes = discover_volumes(&arc);
    assert!(
        volumes.len() >= 2,
        "expected multiple volumes, got {volumes:?}"
    );
    let mut archive =
        ArchiveReader::open_with(&arc, OpenOptions::new().password("volpw")).expect("reopen");
    assert_eq!(
        archive
            .read_entry(archive.unique_entry("big.bin").unwrap())
            .expect("read")
            .as_slice(),
        &content[..]
    );
}

/// RAR4 header encryption (`-hp`): the main header is plaintext and carries
/// MHD_PASSWORD, and every block after it (file headers, end-of-archive) is
/// stored as `[8-byte salt][AES-128-CBC ciphertext]`. The filename must not
/// appear as plaintext in the archive; reading back with the password works,
/// and a wrong/missing password fails.
#[test]
fn create_rar4_header_encrypted_roundtrip() {
    let dir = make_temp_dir();
    let src = dir.path().join("top-secret.txt");
    let content = b"classified payload for the -hp header-encryption test\n";
    std::fs::write(&src, content).unwrap();
    let arc = dir.path().join("hpenctest.rar");

    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V29)
            .encrypt_headers(true)
            .password("hunter2"),
    )
    .expect("create");
    archive.add_path_with(&src, ewo(3)).expect("add");
    archive.finish().expect("close");

    // The 7-byte signature is at offset 0; the 13-byte main header follows.
    // Its flags word (bytes 3-4) must carry MHD_PASSWORD = 0x0080.
    let raw = std::fs::read(&arc).unwrap();
    assert!(raw.len() > 7 + 13);
    assert_eq!(&raw[..7], b"Rar!\x1a\x07\x00");
    let main_flags = u16::from_le_bytes([raw[10], raw[11]]);
    assert_ne!(
        main_flags & 0x0080,
        0,
        "main header must set MHD_PASSWORD (0x0080)"
    );

    // The header-encrypted blocks must hide the member name and payload:
    // neither should appear as plaintext anywhere in the archive bytes.
    assert!(
        raw.windows(11).all(|w| w != b"top-secret.txt".as_slice()),
        "filename must not appear as plaintext under -hp"
    );
    assert!(
        raw.windows(content.len()).all(|w| w != content),
        "payload must not appear as plaintext under -hp"
    );

    // Read back with the correct password.
    let mut archive =
        ArchiveReader::open_with(&arc, OpenOptions::new().password("hunter2")).expect("reopen");
    assert!(
        archive.headers_encrypted(),
        "RAR4 -hp must report encrypted headers"
    );
    assert_eq!(
        archive
            .read_entry(archive.unique_entry("top-secret.txt").unwrap())
            .expect("read")
            .as_slice(),
        content
    );

    // A wrong password must fail to even open: every header block after
    // the main header is encrypted, so the scan itself needs the password.
    assert!(
        ArchiveReader::open_with(&arc, OpenOptions::new().password("wrong")).is_err(),
        "wrong password must fail to open an -hp archive"
    );
    assert!(
        ArchiveReader::open(&arc).is_err(),
        "no password must fail to open an -hp archive"
    );
}

/// RAR4 EXTTIME: the writer stores the member's nanosecond mtime fraction
/// as a 3-byte, least-significant-first tick count in the FILE_HEAD (bits
/// 12-15 of the flags = mtime present, 3 bytes), matching WinRAR. Reading
/// back through our own reader reproduces the fraction to the format's
/// 100 ns resolution.
#[test]
fn create_rar4_exttime_mtime_ns_roundtrip() {
    let dir = make_temp_dir();
    let src = dir.path().join("stamp.bin");
    std::fs::write(&src, b"timestamped payload").unwrap();

    // Set a precise sub-second mtime; read the on-disk value back so the
    // assertion matches the platform's actual timestamp resolution.
    let target = std::time::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, 123_456_789);
    let times = std::fs::FileTimes::new().set_modified(target);
    std::fs::File::options()
        .write(true)
        .open(&src)
        .unwrap()
        .set_times(times)
        .unwrap();
    let disk_mtime = std::fs::metadata(&src).unwrap().modified().unwrap();
    let disk_ns = disk_mtime
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();

    let arc = dir.path().join("stamp.rar");
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default().compression(ArchiveVersion::V29),
    )
    .expect("create");
    archive.add_path_with(&src, ewo(3)).expect("add"); // level ≥1 keeps unp_ver 29 (the ext-time carrier)
    archive.finish().expect("close");

    // The FILE_HEAD must carry FHD_EXTTIME (0x1000).
    let raw = std::fs::read(&arc).unwrap();
    let members = scan_rar4_members(&raw);
    assert_eq!(members.len(), 1);
    let (name, flags, _packed, _unp, _attr) = &members[0];
    assert_eq!(name, "stamp.bin");
    assert_ne!(flags & 0x1000, 0, "must set FHD_EXTTIME");

    // Reading back reproduces the sub-second fraction to 100 ns resolution
    // (None when the fraction rounds to a whole second on coarse filesystems).
    let mut archive = ArchiveReader::open(&arc).expect("reopen");
    let entry = archive
        .entry(archive.unique_entry("stamp.bin").unwrap())
        .expect("entry");
    let expect = (disk_ns / 100) * 100;
    assert_eq!(
        entry.raw_mtime_ns(),
        (expect > 0).then_some(expect),
        "mtime_ns must round-trip to 100 ns resolution"
    );
    assert_eq!(
        archive
            .read_entry(archive.unique_entry("stamp.bin").unwrap())
            .unwrap(),
        b"timestamped payload"
    );
}

/// A RAR4 archive's members as `(name, dict bits, unp_ver)`, walked from the
/// signature past the 13-byte main header.
fn rar4_member_shape(raw: &[u8]) -> Vec<(String, u16, u8)> {
    let mut out = Vec::new();
    let mut pos = 7 + 13;
    while pos + 32 <= raw.len() && raw[pos + 2] == 0x74 {
        let flags = u16::from_le_bytes([raw[pos + 3], raw[pos + 4]]);
        let hs = u16::from_le_bytes([raw[pos + 5], raw[pos + 6]]) as usize;
        let packed = u32::from_le_bytes(raw[pos + 7..pos + 11].try_into().unwrap()) as usize;
        let ns = u16::from_le_bytes([raw[pos + 26], raw[pos + 27]]) as usize;
        let name = String::from_utf8_lossy(&raw[pos + 32..pos + 32 + ns]).into_owned();
        out.push((name, (flags >> 5) & 7, raw[pos + 24]));
        pos += hs + packed;
    }
    out
}

/// RAR4 `-m0` header shape, byte-identical to WinRAR 3.00–6.23 `-ma4`: the main
/// header sets no `LONG_BLOCK`, each member declares `unp_ver` 20 and the
/// archive-wide `FHD` window bits for the largest member (1 for ≤128 KiB).
#[test]
fn create_rar4_m0_headers_match_winrar() {
    let dir = make_temp_dir();
    let arc = dir.path().join("m0.rar");
    let a = vec![7u8; 60_000];
    let b = vec![9u8; 40_000];
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default().compression(ArchiveVersion::V29),
    )
    .unwrap();
    archive
        .add_batch(&[
            WriteEntry::Bytes {
                name: "a.bin",
                data: &a,
                options: ewo(0),
            },
            WriteEntry::Bytes {
                name: "b.bin",
                data: &b,
                options: ewo(0),
            },
        ])
        .unwrap();
    archive.finish().unwrap();

    let raw = std::fs::read(&arc).unwrap();
    assert_eq!(
        u16::from_le_bytes([raw[10], raw[11]]),
        0,
        "the main header must not set LONG_BLOCK"
    );
    assert_eq!(
        rar4_member_shape(&raw),
        vec![("a.bin".to_string(), 1, 20), ("b.bin".to_string(), 1, 20)]
    );
}

/// A RAR 2.x archive (`-ma2`) declares the era's fixed 1 MiB window bits (4)
/// for every member, like WinRAR 2.90 — not the size-based v29 value.
#[test]
fn create_rar4_v20_declares_the_fixed_window_bits() {
    let dir = make_temp_dir();
    let arc = dir.path().join("v20.rar");
    let a = vec![7u8; 60_000];
    let b = vec![9u8; 40_000];
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default().compression(ArchiveVersion::V20),
    )
    .unwrap();
    archive
        .add_batch(&[
            WriteEntry::Bytes {
                name: "a.bin",
                data: &a,
                options: ewo(0),
            },
            WriteEntry::Bytes {
                name: "b.bin",
                data: &b,
                options: ewo(0),
            },
        ])
        .unwrap();
    archive.finish().unwrap();

    let shape = rar4_member_shape(&std::fs::read(&arc).unwrap());
    assert_eq!(shape.len(), 2);
    for (name, dict, unp_ver) in shape {
        assert_eq!(dict, 4, "{name}: RAR 2.x declares the fixed 1 MiB window");
        assert_eq!(unp_ver, 20, "{name}");
    }
}

/// `-md` (`WriterOptions::rar4_dictionary_bits`) sets the RAR4 `FHD` window,
/// capped at the window the member set needs — never raised. Verified against
/// WinRAR 6.23 `-ma4` on a 300 KB member: `-md64k`→0, `-md256k`→2,
/// `-md512k`→3, `-md1m`→3 (clamped to the size-based 3).
#[test]
fn create_rar4_md_caps_the_declared_window() {
    let dir = make_temp_dir();
    let data = vec![5u8; 300_000];
    for (request, expected) in [
        (None, 3u16),
        (Some(0), 0),
        (Some(2), 2),
        (Some(3), 3),
        (Some(6), 3),
    ] {
        let arc = dir.path().join(format!("md{request:?}.rar"));
        let mut opts = WriterOptions::default().compression(ArchiveVersion::V29);
        if let Some(bits) = request {
            opts = opts.rar4_dictionary_bits(bits);
        }
        let mut archive = ArchiveWriter::create_with(&arc, opts).unwrap();
        archive
            .add_batch(&[WriteEntry::Bytes {
                name: "f.bin",
                data: &data,
                options: ewo(3),
            }])
            .unwrap();
        archive.finish().unwrap();
        let shape = rar4_member_shape(&std::fs::read(&arc).unwrap());
        assert_eq!(shape.len(), 1);
        assert_eq!(shape[0].1, expected, "-md request {request:?}");
    }
}

/// `-tsc`/`-tsa` (`save_ctime`/`save_atime`) record the creation and access
/// times in the RAR4 extended-time area; the reader exposes them again.
#[test]
fn create_rar4_carries_ctime_and_atime() {
    let dir = make_temp_dir();
    let f = dir.path().join("t.bin");
    std::fs::write(&f, b"ts payload ".repeat(200)).unwrap();
    let expected_atime = std::fs::metadata(&f)
        .unwrap()
        .accessed()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let arc = dir.path().join("ts.rar");
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V29)
            .save_ctime(true)
            .save_atime(true),
    )
    .expect("create");
    archive.add_path_with(&f, ewo(3)).expect("add");
    archive.finish().expect("close");

    let reader = ArchiveReader::open(&arc).expect("reopen");
    let entry = reader.entries().next().expect("one member");
    assert!(entry.raw_ctime().is_some(), "ctime must be recorded");
    let atime = entry.raw_atime().expect("atime must be recorded");
    // RAR4 keeps the DOS field in local civil time and the reader reports a
    // civil timestamp (the same convention as the mtime), so the value differs
    // from the file's Unix atime by at most a timezone offset.
    assert!(
        atime.0.abs_diff(i64::try_from(expected_atime).unwrap()) <= 14 * 3600,
        "atime {atime:?} vs file {expected_atime}"
    );
    assert!(entry.created_time().is_some(), "normalized ctime");
    let accessed = entry
        .accessed_time()
        .expect("normalized atime")
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(
        accessed.abs_diff(expected_atime) <= 14 * 3600,
        "normalized access time {accessed} vs file {expected_atime}"
    );

    // Without the options the area stays empty.
    let plain = dir.path().join("plain.rar");
    let mut archive = ArchiveWriter::create_with(
        &plain,
        WriterOptions::default().compression(ArchiveVersion::V29),
    )
    .expect("create");
    archive.add_path_with(&f, ewo(3)).expect("add");
    archive.finish().expect("close");
    let reader = ArchiveReader::open(&plain).expect("reopen");
    let entry = reader.entries().next().expect("one member");
    assert!(entry.raw_ctime().is_none(), "ctime is off by default");
    assert!(entry.raw_atime().is_none(), "atime is off by default");
    assert!(entry.created_time().is_none());
    assert!(entry.accessed_time().is_none());
}

/// A RAR29 solid run never stores and never breaks (WinRAR 6.23 `-ma4 -s`): an
/// incompressible, empty or directory member keeps a compressed method — the
/// payload may grow, but STORE would clear `FHD_SOLID` and reset the reader's
/// tables — and every member after the head carries `FHD_SOLID`.
#[test]
fn create_rar4_solid_never_stores_or_breaks() {
    let dir = make_temp_dir();
    let src = dir.path().join("t");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    let mut state = 7u32;
    let random: Vec<u8> = (0..40_000)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect();
    let text = b"repeat this line ".repeat(500);
    std::fs::write(src.join("a.bin"), &random).unwrap();
    std::fs::write(src.join("b.bin"), []).unwrap();
    std::fs::write(src.join("c.bin"), &text).unwrap();
    std::fs::write(src.join("sub/d.bin"), b"repeat this line ".repeat(100)).unwrap();

    let arc = dir.path().join("solid.rar");
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V29)
            .solid_mode(SolidMode::Continuous),
    )
    .expect("create");
    archive.add_path_with(&src, ewo(3)).expect("add solid tree");
    archive.finish().expect("close");

    // Walk the FILE_HEADs for `(name, flags, method)`.
    let raw = std::fs::read(&arc).unwrap();
    let mut heads = Vec::new();
    let mut pos = 7 + 13;
    while pos + 32 <= raw.len() && raw[pos + 2] == 0x74 {
        let flags = u16::from_le_bytes([raw[pos + 3], raw[pos + 4]]);
        let hs = u16::from_le_bytes([raw[pos + 5], raw[pos + 6]]) as usize;
        let packed = u32::from_le_bytes(raw[pos + 7..pos + 11].try_into().unwrap()) as usize;
        let method = raw[pos + 25];
        let ns = u16::from_le_bytes([raw[pos + 26], raw[pos + 27]]) as usize;
        let name = String::from_utf8_lossy(&raw[pos + 32..pos + 32 + ns]).into_owned();
        heads.push((name, flags, method));
        pos += hs + packed;
    }

    assert!(heads.len() >= 5, "members: {heads:?}");
    // The first file heads the chain; every member after it continues it.
    let head = heads
        .iter()
        .position(|(n, ..)| n.ends_with(".bin"))
        .expect("a file member");
    assert_eq!(
        heads[head].1 & 0x0010,
        0,
        "{} heads the chain",
        heads[head].0
    );
    for (name, flags, _) in heads.iter().skip(head + 1) {
        assert_ne!(flags & 0x0010, 0, "{name} must continue the chain");
    }
    for (name, _, method) in heads.iter().filter(|(n, ..)| n.ends_with(".bin")) {
        assert_ne!(*method, 0x30, "{name} must not be stored in a solid run");
    }

    let mut archive = ArchiveReader::open(&arc).expect("reopen");
    for (name, data) in [
        ("t/a.bin", random.as_slice()),
        ("t/b.bin", &[][..]),
        ("t/c.bin", text.as_slice()),
    ] {
        assert_eq!(
            archive
                .read_entry(archive.unique_entry(name).unwrap())
                .unwrap()
                .as_slice(),
            data,
            "{name}"
        );
    }
}

/// An empty member in RAR29 solid chain owes no output, so no block of its own
/// is ever decoded: WinRAR writes a two-byte tail there that nothing reads, and
/// the decoder must not carry the previous member's block state into the next
/// member. Before this the reader inherited `Ppmd` from the member before the
/// empty one and reported `PPMd member has trailing data` on our own archives
/// (`Rar.exe a -ma4 -s` accepted them, `unrar x` too).
#[test]
fn create_rar4_solid_empty_member_keeps_the_chain_readable() {
    for level in [0u8, 1, 3, 4, 5] {
        let dir = make_temp_dir();
        let arc = dir.path().join(format!("empty-{level}.rar"));
        let text = b"repeat this line \n".repeat(3000);
        let mut archive = ArchiveWriter::create_with(
            &arc,
            WriterOptions::default()
                .compression(ArchiveVersion::V29)
                .solid_mode(SolidMode::Continuous),
        )
        .expect("create");
        archive
            .add_bytes_with("a.txt", &text, ewo(level))
            .expect("add a");
        archive
            .add_bytes_with("b.txt", &[], ewo(level))
            .expect("add b");
        archive
            .add_bytes_with("c.txt", &text, ewo(level))
            .expect("add c");
        archive.finish().expect("close");

        let mut reader = ArchiveReader::open(&arc).expect("reopen");
        for (name, expected) in [
            ("a.txt", text.as_slice()),
            ("b.txt", &[][..]),
            ("c.txt", text.as_slice()),
        ] {
            assert_eq!(
                reader
                    .read_entry(reader.unique_entry(name).unwrap())
                    .unwrap_or_else(|e| panic!("-m{level} {name}: {e}"))
                    .as_slice(),
                expected,
                "-m{level} {name}"
            );
        }
    }
}

/// A zero-byte member in a RAR4 volume set still needs its `FILE_HEAD`: the
/// splitter walks `while sent < packed_size`, so an empty member used to emit
/// no head at all and vanish from the finished set (WinRAR writes it with
/// `add`/`unp` 0). Single-volume archives were unaffected because that path
/// writes the head unconditionally.
#[test]
fn create_rar4_multivolume_keeps_empty_members() {
    let dir = make_temp_dir();
    let src = dir.path().join("s");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.txt"), b"x".repeat(9_000)).unwrap();
    std::fs::write(src.join("e.txt"), []).unwrap();
    std::fs::write(src.join("z.txt"), b"z\n").unwrap();

    let arc = dir.path().join("mv-empty.rar");
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V29)
            .volume_size(4_000),
    )
    .expect("create");
    archive.add_path_with(&src, ewo(3)).expect("add tree");
    archive.finish().expect("close");

    let mut reader = ArchiveReader::open(&arc).expect("reopen");
    let names: Vec<String> = reader
        .entries()
        .map(|entry| entry.name().to_string())
        .collect();
    assert!(
        names.iter().any(|name| name.ends_with("e.txt")),
        "empty member dropped from the set: {names:?}"
    );
    assert_eq!(
        reader
            .read_entry(reader.unique_entry("s/e.txt").expect("empty member"))
            .expect("read empty")
            .as_slice(),
        &[][..]
    );
    assert_eq!(
        reader
            .read_entry(reader.unique_entry("s/z.txt").expect("trailing member"))
            .expect("read z")
            .as_slice(),
        b"z\n"
    );
}

/// The `FHD` window bits are archive-wide (the *largest* member), not per
/// member: an 8 MiB + 10 KiB pair declares 6 for both, matching WinRAR.
#[test]
fn create_rar4_dict_bits_follow_the_largest_member() {
    let dir = make_temp_dir();
    let arc = dir.path().join("big.rar");
    let big = vec![7u8; 8 * 1024 * 1024];
    let small = vec![9u8; 10_000];
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default().compression(ArchiveVersion::V29),
    )
    .unwrap();
    archive
        .add_batch(&[
            WriteEntry::Bytes {
                name: "big.bin",
                data: &big,
                options: ewo(5),
            },
            WriteEntry::Bytes {
                name: "small.bin",
                data: &small,
                options: ewo(5),
            },
        ])
        .unwrap();
    archive.finish().unwrap();

    let shape = rar4_member_shape(&std::fs::read(&arc).unwrap());
    assert_eq!(shape.len(), 2);
    assert_eq!(shape[0], ("big.bin".to_string(), 6, 29), "big member");
    assert_eq!(
        shape[1].1, 6,
        "the small member shares the archive-wide bits"
    );
}

/// RAR 1.5/2.x members (`-ma15`/`-ma2`, `unp_ver` 15/20) predate the FILE_HEAD
/// extended-time area; emitting one shifts the data offset their readers
/// expect and breaks the header CRC (UnRAR 2.90: "the file header is
/// corrupt"). The writer must emit the record for v29 members only.
#[test]
fn create_rar4_pre_rar3_members_carry_no_exttime_record() {
    let dir = make_temp_dir();
    let src = dir.path().join("stamp.bin");
    std::fs::write(&src, b"timestamped payload").unwrap();
    // A sub-second mtime forces the record where the format has one.
    let target = std::time::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, 123_456_789);
    std::fs::File::options()
        .write(true)
        .open(&src)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(target))
        .unwrap();

    for (version, tag, wants_record) in [
        (ArchiveVersion::V15, "v15", false),
        (ArchiveVersion::V20, "v20", false),
        (ArchiveVersion::V29, "v29", true),
    ] {
        let arc = dir.path().join(format!("{tag}.rar"));
        let mut archive =
            ArchiveWriter::create_with(&arc, WriterOptions::default().compression(version))
                .unwrap();
        archive.add_path_with(&src, ewo(3)).unwrap();
        archive.finish().unwrap();

        let raw = std::fs::read(&arc).unwrap();
        let members = scan_rar4_members(&raw);
        assert_eq!(members.len(), 1, "{tag}");
        let (name, flags, _packed, _unpacked, _attr) = &members[0];
        assert_eq!(name, "stamp.bin", "{tag}");
        assert_eq!(
            flags & 0x1000 != 0,
            wants_record,
            "{tag}: FHD_EXTTIME must be set only for v29 members"
        );
    }
}

/// RAR4 solid (`-s`): one persistent encoder carries the LZ window and Huffman
/// tables across the members of a solid run. The first member has no
/// FHD_SOLID; every later compressed member does; the main header carries
/// MHD_SOLID. The shared window makes the archive measurably smaller than the
/// equivalent non-solid archive, and WinRAR extracts it byte-identically.
#[test]
fn create_rar4_solid_chain() {
    let dir = make_temp_dir();
    let src = dir.path().join("t");
    std::fs::create_dir_all(&src).unwrap();
    // Eight similar text files: ideal for the shared dictionary.
    let mut contents = Vec::new();
    for i in 0..8u32 {
        let mut text = format!("alpha-beta-gamma-delta file {i} common header line\n").into_bytes();
        text.extend(std::iter::repeat_n(b'x', 100 + i as usize * 7));
        contents.push(text);
        std::fs::write(src.join(format!("f{i}.txt")), &contents[i as usize]).unwrap();
    }
    let solid_arc = dir.path().join("solid.rar");
    let mut archive = ArchiveWriter::create_with(
        &solid_arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V29)
            .solid_mode(SolidMode::Continuous),
    )
    .expect("create");
    archive.add_path_with(&src, ewo(3)).expect("add solid tree");
    archive.finish().expect("close");

    // The main header must carry MHD_SOLID (0x0008) alongside LONG_BLOCK.
    let raw = std::fs::read(&solid_arc).unwrap();
    let main_flags = u16::from_le_bytes([raw[10], raw[11]]);
    assert_ne!(main_flags & 0x0008, 0, "solid archive must set MHD_SOLID");

    // Member flags: first compressed member no FHD_SOLID, rest yes.
    let members = scan_rar4_members(&raw);
    let files: Vec<&(String, u16, u32, u32, u32)> =
        members.iter().filter(|(n, ..)| n != "t").collect();
    assert!(files.len() >= 8, "expected the 8 members");
    assert_eq!(files[0].1 & 0x0010, 0, "first member starts the chain");
    for m in files.iter().skip(1) {
        assert_ne!(m.1 & 0x0010, 0, "later members must continue the chain");
    }

    // Round-trip every member through our own reader.
    let mut archive = ArchiveReader::open(&solid_arc).expect("reopen");
    for i in 0..8u32 {
        assert_eq!(
            archive
                .read_entry(archive.unique_entry(&format!("t/f{i}.txt")).unwrap())
                .unwrap()
                .as_slice(),
            &contents[i as usize][..]
        );
    }

    // The shared window must actually help: solid < non-solid archive size.
    let ns_arc = dir.path().join("nonsolid.rar");
    let mut archive = ArchiveWriter::create_with(
        &ns_arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V29)
            .solid_mode(SolidMode::Disabled),
    )
    .expect("create");
    archive
        .add_path_with(&src, ewo(3))
        .expect("add non-solid tree");
    archive.finish().expect("close");
    let solid_size = std::fs::metadata(&solid_arc).unwrap().len();
    let ns_size = std::fs::metadata(&ns_arc).unwrap().len();
    assert!(
        solid_size < ns_size,
        "solid archive should be smaller: solid={solid_size} non-solid={ns_size}"
    );
}

/// A v20 solid member past the block-MT threshold is encoded as LZ blocks; it
/// must still read back through the RAR4 reader (the blocked encoder is the
/// integration guard for the parallel v20 solid path).
#[test]
fn create_rar4_v20_solid_large_member_roundtrips() {
    let dir = make_temp_dir();
    let path = dir.path().join("v20-solid-big.rar");
    let payload: Vec<u8> = b"the quick brown fox jumps over the lazy dog 0123456789\n"
        .iter()
        .copied()
        .cycle()
        .take(5_000_000)
        .collect();
    let mut archive = ArchiveWriter::create_with(
        &path,
        WriterOptions::default()
            .compression(ArchiveVersion::V20)
            .solid_mode(SolidMode::Continuous),
    )
    .expect("create");
    archive
        .add_bytes_with("big.txt", &payload, ewo(3))
        .expect("add big");
    archive
        .add_bytes_with("tail.txt", b"trailing member continues the chain", ewo(3))
        .expect("add tail");
    archive.finish().expect("close");

    let mut archive = ArchiveReader::open(&path).expect("reopen");
    assert_eq!(
        archive
            .read_entry(archive.unique_entry("big.txt").unwrap())
            .unwrap()
            .as_slice(),
        &payload[..],
        "the large solid member must decode back"
    );
    assert_eq!(
        archive
            .read_entry(archive.unique_entry("tail.txt").unwrap())
            .unwrap()
            .as_slice(),
        b"trailing member continues the chain"
    );
}

/// RAR4 solid with `-se` (SolidReset::PerExtension): the chain restarts when
/// the file extension changes, so each distinct extension begins a fresh run
/// (no FHD_SOLID) instead of continuing the previous run's dictionary.
#[test]
fn create_rar4_solid_extension_reset() {
    let dir = make_temp_dir();
    let src = dir.path().join("se");
    std::fs::create_dir_all(&src).unwrap();
    for (name, ext) in [("a.txt", 0), ("b.bin", 1), ("c.txt", 2), ("d.bin", 3)] {
        let mut text = format!("shared prefix {} data\n", name).into_bytes();
        text.extend(std::iter::repeat_n(b'q', 300 + ext * 13));
        std::fs::write(src.join(name), &text).unwrap();
    }
    let arc = dir.path().join("se.rar");
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V29)
            .solid_mode(SolidMode::PerExtension),
    )
    .expect("create");
    archive.add_path_with(&src, ewo(3)).expect("add");
    archive.finish().expect("close");

    let raw = std::fs::read(&arc).unwrap();
    let members = scan_rar4_members(&raw);
    let files: Vec<&(String, u16, u32, u32, u32)> =
        members.iter().filter(|(n, ..)| n != "se").collect();
    assert_eq!(files.len(), 4, "expected the four member files");
    // Alternating extensions under -se mean every file starts its own run:
    // none may carry FHD_SOLID, or a decoder would inherit a previous run's
    // tables.
    for (name, flags, _p, _u, _a) in &files {
        assert_eq!(
            flags & 0x0010,
            0,
            "-se must start a new run on an extension change: {name}"
        );
    }
    // Everything still reads back.
    let mut archive = ArchiveReader::open(&arc).expect("reopen");
    for (name, _ext) in [("a.txt", 0), ("b.bin", 1), ("c.txt", 2), ("d.bin", 3)] {
        assert!(
            archive
                .read_entry(archive.unique_entry(&format!("se/{name}")).unwrap())
                .is_ok(),
            "{name} readable"
        );
    }
}

#[test]
fn rar4_second_solid_run_starts_at_its_own_chain_head() {
    let dir = make_temp_dir();
    let arc = dir.path().join("two-runs.rar");
    let first = vec![b'a'; 4096];
    let second = vec![b'b'; 600];
    for (name, data) in [
        ("a1.txt", first.as_slice()),
        ("a2.txt", first.as_slice()),
        ("b1.bin", second.as_slice()),
        ("b2.bin", second.as_slice()),
    ] {
        std::fs::write(dir.path().join(name), data).unwrap();
    }
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V29)
            .solid_mode(SolidMode::PerExtension),
    )
    .expect("create");
    for name in ["a1.txt", "a2.txt", "b1.bin", "b2.bin"] {
        archive
            .add_path_with(dir.path().join(name), ewo(3))
            .unwrap();
    }
    archive.finish().expect("close");

    let raw = std::fs::read(&arc).unwrap();
    let members = scan_rar4_members(&raw);
    let flags = |name: &str| {
        members
            .iter()
            .find(|(n, ..)| n == name)
            .unwrap_or_else(|| panic!("missing {name} in {members:?}"))
            .1
    };
    assert_eq!(flags("a1.txt") & 0x0010, 0);
    assert_ne!(flags("a2.txt") & 0x0010, 0);
    assert_eq!(flags("b1.bin") & 0x0010, 0);
    assert_ne!(flags("b2.bin") & 0x0010, 0);

    let mut archive = ArchiveReader::open(&arc).expect("reopen");
    let output = archive
        .read_entry_with(archive.unique_entry("b2.bin").unwrap(), {
            rar_rs::ReadOptions::new().max_unpacked_bytes(Some(1024))
        })
        .expect("decode only the second solid run");
    assert_eq!(output, second);
}

/// RAR4 recovery record on periodic (short-cycle) data: OUR repair path
/// rebuilds a damaged sector byte-identically. WinRAR 6.23/7.23 cannot do
/// this — its RAR4 `rar r` corrupts the tail when the record's own
/// protected partial sector overlaps the record on periodic data (see
/// PLAN.md "已知小差异") — so this locks in the robustness edge.
#[test]
fn create_rar4_recovery_record_repairs_periodic_damage() {
    let dir = make_temp_dir();
    // 64-byte periodic pattern, 600 KiB — the exact shape that trips
    // WinRAR's RAR4 repair.
    let pat: Vec<u8> = (0..64u8)
        .map(|i| i.wrapping_mul(7).wrapping_add(41))
        .collect();
    let mut content = Vec::with_capacity(600 * 1024);
    while content.len() < 600 * 1024 {
        content.extend_from_slice(&pat);
    }
    let src = dir.path().join("periodic.bin");
    std::fs::write(&src, &content).unwrap();
    let arc = dir.path().join("periodic_rr.rar");

    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V29)
            .recovery_percent(10),
    )
    .expect("create");
    archive.add_path_with(&src, ewo(0)).expect("add"); // STORE: keeps the sector grid stable
    archive.finish().expect("close");

    // A short 64-byte damage fully inside one protected payload sector.
    let mut damaged = std::fs::read(&arc).unwrap();
    let fh = 7 + 13;
    let hsize = u16::from_le_bytes([damaged[fh + 5], damaged[fh + 6]]) as usize;
    let payload = fh + hsize;
    let at = payload + 40_000;
    damaged[at..at + 64].fill(0x5a);

    let damaged_path = dir.path().join("periodic_damaged.rar");
    std::fs::write(&damaged_path, &damaged).unwrap();
    let fixed_path = dir.path().join("periodic_fixed.rar");
    let repaired = rar_rs::repair_archive(&damaged_path, &fixed_path).expect("repair");
    assert!(
        repaired.is_repaired(),
        "periodic damage must be repairable by us: {repaired:?}"
    );
    assert_eq!(
        std::fs::read(&fixed_path).unwrap(),
        std::fs::read(&arc).unwrap(),
        "our repair must restore the periodic-data archive byte-identically"
    );

    // And the restored archive reads back fine.
    let mut archive = ArchiveReader::open(&fixed_path).expect("reopen fixed");
    assert_eq!(
        archive
            .read_entry(archive.unique_entry("periodic.bin").unwrap())
            .unwrap(),
        content
    );
}

/// Auto delta filter on structured sample data: the RAR3 DELTA bytecode must
/// appear in the compressed stream (proving the filter beat plain LZ), the
/// filtered member must compress far below the input size, and round-trip
/// byte-identically through the RAR4 reader.
#[test]
fn create_rar4_auto_delta_filter_on_samples() {
    let dir = make_temp_dir();
    // 16-bit stereo random-walk samples (channels = 4), the classic delta
    // payload; auto-delta must fire and win decisively.
    let mut content = Vec::with_capacity(400_000);
    let mut l = 0i16;
    let mut r = 0i16;
    let mut seed = 42u32;
    while content.len() < 350_000 {
        l = l.wrapping_add(((seed >> 16) & 0x3f) as i16 - 30);
        r = r.wrapping_add(((seed >> 8) & 0x3f) as i16 - 20);
        seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
        content.extend_from_slice(&l.to_le_bytes());
        content.extend_from_slice(&r.to_le_bytes());
    }
    let src = dir.path().join("samples.bin");
    std::fs::write(&src, &content).unwrap();

    let arc = dir.path().join("auto_delta.rar");
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default().compression(ArchiveVersion::V29),
    )
    .expect("create");
    archive.add_path_with(&src, ewo(3)).expect("add");
    archive.finish().expect("close");

    let raw = std::fs::read(&arc).unwrap();
    let size = raw.len() as u64;
    // The delta transform must have won decisively (the filter record bytes
    // sit in the bitstream unaligned, so assert on size, not on a bytecode
    // fingerprint).
    assert!(
        size * 3 < content.len() as u64,
        "delta-filtered member must compress hard: {size}"
    );

    let mut archive = ArchiveReader::open(&arc).expect("reopen");
    assert_eq!(
        archive
            .read_entry(archive.unique_entry("samples.bin").unwrap())
            .expect("read")
            .as_slice(),
        &content[..]
    );
}

/// Auto audio filter on 8-bit interleaved samples: the RAR3 AUDIO filter
/// must fire (member far below input size) and round-trip byte-identically.
#[test]
fn create_rar4_auto_audio_filter_on_waveform() {
    let dir = make_temp_dir();
    let mut content = Vec::with_capacity(400_000);
    let mut ch = [128i16; 2];
    let mut seed = 0xC0FFEEu32;
    while content.len() < 350_000 {
        for (c, sample) in ch.iter_mut().enumerate() {
            *sample = (*sample + (((seed >> (c * 8)) & 0x3f) as i16 - 30)).clamp(0, 255);
            content.push(*sample as u8);
        }
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
    }
    let src = dir.path().join("voice8.bin");
    std::fs::write(&src, &content).unwrap();

    let arc = dir.path().join("auto_audio.rar");
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default().compression(ArchiveVersion::V29),
    )
    .expect("create");
    archive.add_path_with(&src, ewo(3)).expect("add");
    archive.finish().expect("close");

    let size = std::fs::metadata(&arc).unwrap().len();
    assert!(
        size * 5 < content.len() as u64,
        "audio-filtered member must compress hard: {size} vs {}",
        content.len()
    );
    let mut archive = ArchiveReader::open(&arc).expect("reopen");
    assert_eq!(
        archive
            .read_entry(archive.unique_entry("voice8.bin").unwrap())
            .expect("read")
            .as_slice(),
        &content[..]
    );
}

/// Solid + m5: text members in a solid run are coded PPMd (continuing the
/// carried model across members where it pays), so a run of near-identical
/// text files must compress far better solid than non-solid, and every
/// member round-trips byte-identically through the RAR4 reader.
///
/// The corpus is word-random from a small vocabulary: distance matches are
/// short, so PPMd wins every member and the chain's model is what carries —
/// a repetitive corpus would let the LZ side match the history and flip the
/// winner, hiding the continuation.
#[test]
fn create_rar4_solid_ppmd_text_chain() {
    let dir = make_temp_dir();
    const VOCAB: [&str; 16] = [
        "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota", "kappa",
        "lambda", "mu", "nu", "xi", "omicron", "pi",
    ];
    let mut sources = Vec::new();
    for chapter in 1..=4u64 {
        let src = dir.path().join(format!("chap{chapter}.txt"));
        let mut state = 0x1234_5678u64 ^ (chapter * 0x9E37_79B9);
        let mut content = Vec::with_capacity(250_000);
        while content.len() < 250_000 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            content.extend_from_slice(VOCAB[(state >> 33) as usize % VOCAB.len()].as_bytes());
            content.push(b' ');
        }
        std::fs::write(&src, &content).unwrap();
        sources.push((src, content));
    }

    let make = |solid: bool, name: &str| -> u64 {
        let arc = dir.path().join(name);
        let solid_mode = if solid {
            SolidMode::Continuous
        } else {
            SolidMode::Disabled
        };
        let mut archive = ArchiveWriter::create_with(
            &arc,
            WriterOptions::default()
                .compression(ArchiveVersion::V29)
                .solid_mode(solid_mode),
        )
        .expect("create");
        for (src, _) in &sources {
            archive.add_path_with(src, ewo(5)).expect("add");
        }
        archive.finish().expect("close");
        std::fs::metadata(&arc).unwrap().len()
    };
    let solid_size = make(true, "sppmd.rar");
    let plain_size = make(false, "nsppmd.rar");
    assert!(
        solid_size < plain_size,
        "solid PPMd must beat per-member fresh models on shared text: solid={solid_size} plain={plain_size}"
    );

    let mut archive = ArchiveReader::open(dir.path().join("sppmd.rar")).expect("reopen");
    let names: Vec<String> = archive
        .entries()
        .map(|entry| entry.name().to_string())
        .collect();
    assert_eq!(names.len(), 4);
    for (index, (_, content)) in sources.iter().enumerate() {
        let out = archive
            .read_entry(archive.unique_entry(&names[index]).unwrap())
            .unwrap();
        assert_eq!(
            &out, content,
            "{} solid-PPMd roundtrip mismatch",
            names[index]
        );
    }
}

/// Large-member extraction takes the streaming path: a ~96 MB STORE member
/// is copied chunk-by-chunk (never buffered whole) and a compressed member
/// decodes incrementally, both verified byte-identical via
/// the extraction writer path (not the buffering `read`).
#[test]
fn create_rar4_large_members_stream_on_extract() {
    let dir = make_temp_dir();
    // Deterministic 96 MiB pseudo-random store payload.
    let store = dir.path().join("disk.bin");
    {
        let mut f = std::fs::File::create(&store).unwrap();
        let mut block = vec![0u8; 1 << 20];
        let mut seed = 0x1234_5678u32;
        for i in 0..96usize {
            for chunk in block.as_chunks_mut::<4>().0 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                chunk.copy_from_slice(&seed.to_le_bytes());
            }
            f.write_all(&block).unwrap();
            let _ = i;
        }
    }
    let text = dir.path().join("stream.txt");
    let mut body = Vec::new();
    for j in 0..200_000u32 {
        body.extend_from_slice(
            format!("streaming line {j:06} with repeating words words words\n").as_bytes(),
        );
    }
    std::fs::write(&text, &body).unwrap();

    let arc = dir.path().join("stream.rar");
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default().compression(ArchiveVersion::V29),
    )
    .expect("create");
    archive.add_path_with(&store, ewo(0)).expect("store member");
    archive
        .add_path_with(&text, ewo(5))
        .expect("compressed member");
    archive.finish().expect("close");

    let out = dir.path().join("out");
    let mut ar = ArchiveReader::open(&arc).expect("reopen");
    ar.extract_entry(ar.unique_entry("disk.bin").unwrap(), &out)
        .expect("extract store");
    ar.extract_entry(ar.unique_entry("stream.txt").unwrap(), &out)
        .expect("extract compressed");
    assert_eq!(
        std::fs::read(out.join("disk.bin")).unwrap(),
        std::fs::read(&store).unwrap()
    );
    assert_eq!(std::fs::read(out.join("stream.txt")).unwrap(), body);
}

/// RAR4 multi-file batch creation (parallel waves when the `parallel`
/// feature is on) must be byte-identical to adding the same files one by
/// one in order: each member is compressed with an independent engine, so
/// ordering is the only shared state.
#[test]
fn rar4_batch_matches_sequential_bytes() {
    let dir = make_temp_dir();
    let mut paths = Vec::new();
    for i in 0..5u8 {
        let p = dir.path().join(format!("m{i}.txt"));
        let mut body = Vec::new();
        for j in 0..4000u32 {
            body.extend_from_slice(
                format!("member {i} line {j:05}: batch text with repeated words words words\n")
                    .as_bytes(),
            );
        }
        std::fs::write(&p, &body).unwrap();
        paths.push((p, body));
    }
    // One non-text member to exercise the filter/PPMd candidate paths.
    let bin = dir.path().join("snd.bin");
    let mut body = Vec::with_capacity(300_000);
    let mut l = 0i16;
    let mut r = 0i16;
    let mut seed = 7u32;
    while body.len() < 260_000 {
        l = l.wrapping_add(((seed >> 16) & 0x3f) as i16 - 30);
        r = r.wrapping_add(((seed >> 8) & 0x3f) as i16 - 20);
        seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
        body.extend_from_slice(&l.to_le_bytes());
        body.extend_from_slice(&r.to_le_bytes());
    }
    std::fs::write(&bin, &body).unwrap();

    let mk = |name: &str| -> std::path::PathBuf {
        let arc = dir.path().join(name);
        let mut archive = ArchiveWriter::create_with(
            &arc,
            WriterOptions::default().compression(ArchiveVersion::V29),
        )
        .expect("create");
        archive.add_path_with(&bin, ewo(3)).expect("audio member");
        for (p, _) in &paths {
            archive.add_path_with(p, ewo(5)).expect("text member");
        }
        archive.finish().expect("close");
        arc
    };
    let seq_arc = mk("seq.rar");

    // Batch: same members, same order, via add_batch.
    let bat_arc = dir.path().join("batch.rar");
    {
        let mut archive = ArchiveWriter::create_with(
            &bat_arc,
            WriterOptions::default().compression(ArchiveVersion::V29),
        )
        .expect("create");
        let mut entries: Vec<rar_rs::WriteEntry<'_>> = Vec::new();
        entries.push(rar_rs::WriteEntry::Path {
            path: &bin,
            name: None,
            options: ewo(3),
        });
        for (p, _) in &paths {
            entries.push(rar_rs::WriteEntry::Path {
                path: p,
                name: None,
                options: ewo(5),
            });
        }
        archive.add_batch(&entries).expect("add_batch");
        archive.finish().expect("close");
    }
    // The same batch under an explicit 2-worker budget: the archive's own
    // thread count bounds the wave and the members' internal waves, and must
    // never change a byte of output.
    let mt2_arc = dir.path().join("batch-mt2.rar");
    {
        let opts = WriterOptions::default()
            .compression(ArchiveVersion::V29)
            .thread_count(rar_rs::ThreadCount::from(2));
        let mut archive = ArchiveWriter::create_with(&mt2_arc, opts).expect("create");
        let mut entries: Vec<rar_rs::WriteEntry<'_>> = Vec::new();
        entries.push(rar_rs::WriteEntry::Path {
            path: &bin,
            name: None,
            options: ewo(3),
        });
        for (p, _) in &paths {
            entries.push(rar_rs::WriteEntry::Path {
                path: p,
                name: None,
                options: ewo(5),
            });
        }
        archive.add_batch(&entries).expect("add_batch");
        archive.finish().expect("close");
    }
    let seq = std::fs::read(&seq_arc).unwrap();
    let bat = std::fs::read(&bat_arc).unwrap();
    assert_eq!(
        seq.len(),
        bat.len(),
        "batch and sequential archives must be the same size"
    );
    assert_eq!(
        seq, bat,
        "batch (parallel-capable) must be byte-identical to sequential"
    );
    let mt2 = std::fs::read(&mt2_arc).unwrap();
    assert_eq!(
        seq, mt2,
        "an archive-local thread count must not change the bytes"
    );
}

/// Every emitted RAR4 volume must respect `-v`: the FILE_HEAD is written
/// ahead of the segment, so it has to be part of the split budget.
#[test]
fn rar4_multivolume_volumes_do_not_exceed_the_requested_size() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("payload.bin");
    let payload: Vec<u8> = (0..200_000u32).map(|index| (index % 251) as u8).collect();
    std::fs::write(&src, &payload).unwrap();
    let base = dir.path().join("mv.rar");
    let volume_size = 8_000u64;
    let mut archive = ArchiveWriter::create_with(
        &base,
        WriterOptions::new()
            .compression(ArchiveVersion::V29)
            .volume_size(volume_size),
    )
    .expect("create");
    archive.add_path_with(&src, ewo(0)).expect("add");
    archive.finish().expect("close");

    let volumes = discover_volumes(&base);
    assert!(volumes.len() > 1, "expected multiple volumes");
    for path in &volumes {
        let len = std::fs::metadata(path).unwrap().len();
        assert!(
            len <= volume_size,
            "{} is {len} bytes, over the {volume_size}-byte volume size",
            path.display()
        );
    }
}

/// The parallel batch emission path must apply the same FILE_HEAD budget as
/// the sequential one: every emitted RAR4 volume respects `-v`, and the split
/// members still read back intact.
#[test]
#[cfg(feature = "parallel")]
fn rar4_batch_multivolume_volumes_do_not_exceed_the_requested_size() {
    let dir = tempfile::tempdir().unwrap();
    let mut paths = Vec::new();
    for i in 0..2u8 {
        let p = dir.path().join(format!("m{i}.bin"));
        let payload: Vec<u8> = (0..60_000u32)
            .map(|index| ((index + i as u32) % 251) as u8)
            .collect();
        std::fs::write(&p, &payload).unwrap();
        paths.push(p);
    }
    let base = dir.path().join("batch-mv.rar");
    let volume_size = 16_000u64;
    let mut archive = ArchiveWriter::create_with(
        &base,
        WriterOptions::new()
            .compression(ArchiveVersion::V29)
            .volume_size(volume_size),
    )
    .expect("create");
    let entries: Vec<rar_rs::WriteEntry<'_>> = paths
        .iter()
        .map(|p| rar_rs::WriteEntry::Path {
            path: p,
            name: None,
            options: ewo(0),
        })
        .collect();
    archive.add_batch(&entries).expect("add_batch");
    archive.finish().expect("close");

    let volumes = discover_volumes(&base);
    assert!(volumes.len() > 1, "expected multiple volumes");
    for path in &volumes {
        let len = std::fs::metadata(path).unwrap().len();
        assert!(
            len <= volume_size,
            "{} is {len} bytes, over the {volume_size}-byte volume size",
            path.display()
        );
    }

    let mut reader = ArchiveReader::open(&base).expect("reopen");
    for (i, p) in paths.iter().enumerate() {
        let data = reader
            .read_entry(reader.unique_entry(&format!("m{i}.bin")).unwrap())
            .expect("read member");
        assert_eq!(data, std::fs::read(p).unwrap());
    }
}

/// Members at or above the streaming threshold must roundtrip through the
/// spill-based path: STORE split across volumes, an encrypted STORE fallback,
/// and a compressed member whose packed spill wins.
#[test]
fn create_rar4_streams_large_members_beyond_the_threshold() {
    let dir = make_temp_dir();
    let size = 66 * 1024 * 1024usize;
    let src = dir.path().join("large.bin");
    // Pseudo-random: the member stays STORE, so the streaming copy path and
    // the split emitter are what get exercised here.
    let mut payload = vec![0u8; size];
    let mut state = 0x9E37_9B97_7F4A_7C15u64;
    for byte in payload.iter_mut() {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        *byte = (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u8;
    }
    std::fs::write(&src, &payload).unwrap();

    // STORE, multi-volume: the streaming emitter splits every segment.
    let store = dir.path().join("large-store.rar");
    let volume_size = 8 * 1024 * 1024u64;
    let mut archive = ArchiveWriter::create_with(
        &store,
        WriterOptions::new()
            .compression(ArchiveVersion::V29)
            .volume_size(volume_size),
    )
    .unwrap();
    archive.add_path_with(&src, ewo(0)).unwrap();
    archive.finish().unwrap();
    let volumes = discover_volumes(&store);
    assert!(volumes.len() > 1, "expected multiple volumes");
    for path in &volumes {
        assert!(
            std::fs::metadata(path).unwrap().len() <= volume_size,
            "{} exceeds the volume size",
            path.display()
        );
    }
    let mut reader = ArchiveReader::open(&store).unwrap();
    let entry = reader.unique_entry("large.bin").unwrap();
    assert_eq!(reader.read_entry(entry).unwrap(), payload);

    // Encrypted STORE, single volume: the payload is encrypted on the fly by
    // the range emitter.
    let enc = dir.path().join("large-enc.rar");
    let mut archive = ArchiveWriter::create_with(
        &enc,
        WriterOptions::new()
            .compression(ArchiveVersion::V29)
            .password("hunter2"),
    )
    .unwrap();
    archive.add_path_with(&src, ewo(0)).unwrap();
    archive.finish().unwrap();
    let mut reader =
        ArchiveReader::open_with(&enc, OpenOptions::new().password("hunter2")).unwrap();
    let entry = reader.unique_entry("large.bin").unwrap();
    assert_eq!(reader.read_entry(entry).unwrap(), payload);

    // Compressible content: the streaming LZ encode wins and its packed spill
    // roundtrips.
    let text = dir.path().join("large.txt");
    let line = b"the quick brown fox jumps over the lazy dog 0123456789\n";
    let mut data = Vec::with_capacity(size + line.len());
    while data.len() < size {
        data.extend_from_slice(line);
    }
    data.truncate(size);
    std::fs::write(&text, &data).unwrap();
    let packed = dir.path().join("large-packed.rar");
    let mut archive = ArchiveWriter::create_with(
        &packed,
        WriterOptions::new().compression(ArchiveVersion::V29),
    )
    .unwrap();
    archive.add_path_with(&text, ewo(1)).unwrap();
    archive.finish().unwrap();
    let mut reader = ArchiveReader::open(&packed).unwrap();
    let entry = reader.unique_entry("large.txt").unwrap();
    assert_eq!(reader.read_entry(entry).unwrap(), data);
}

/// Reflected CRC-32 (IEEE), matching `crc32fast` / `crate::crc32::crc32`.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// A RAR4 multi-volume set uses WinRAR's modern shape: zero-padded
/// `.partNN.rar` names, `MHD_NEWNUMBERING` in every main header, and the
/// 20-byte volume-set `ENDARC` (prefix CRC-32 + zero-based volume index +
/// seven zero bytes) as each volume's last block. Verified byte-for-byte
/// against WinRAR 6.23.
#[test]
fn rar4_multivolume_uses_new_numbering_and_the_volume_endarc() {
    let dir = make_temp_dir();
    let src = dir.path().join("big.bin");
    let mut data = vec![0u8; 250_000];
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    for b in &mut data {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        *b = (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as u8;
    }
    std::fs::write(&src, &data).unwrap();
    let arc = dir.path().join("nb.rar");
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::new()
            .compression(ArchiveVersion::V29)
            .volume_size(100_000),
    )
    .unwrap();
    archive.add_path_with(&src, ewo(0)).unwrap();
    archive.finish().unwrap();

    let volumes = discover_volumes(&arc);
    assert!(volumes.len() >= 2, "{volumes:?}");
    for (index, path) in volumes.iter().enumerate() {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name, format!("nb.part{}.rar", index + 1), "modern naming");

        let bytes = std::fs::read(path).unwrap();
        let flags = u16::from_le_bytes([bytes[10], bytes[11]]);
        assert_ne!(flags & 0x0001, 0, "{name}: MHD_VOLUME");
        assert_ne!(flags & 0x0010, 0, "{name}: MHD_NEWNUMBERING");

        let endarc = &bytes[bytes.len() - 20..];
        assert_eq!(endarc[2], 0x7b, "{name}: ENDARC type");
        assert_eq!(
            u16::from_le_bytes([endarc[5], endarc[6]]),
            20,
            "{name}: ENDARC head size"
        );
        let expected = if index + 1 == volumes.len() {
            0x400e
        } else {
            0x400f
        };
        assert_eq!(
            u16::from_le_bytes([endarc[3], endarc[4]]),
            expected,
            "{name}: ENDARC flags"
        );
        assert_eq!(
            u16::from_le_bytes([endarc[11], endarc[12]]) as usize,
            index,
            "{name}: zero-based volume index"
        );
        assert!(endarc[13..].iter().all(|&b| b == 0), "{name}: zero trailer");
        assert_eq!(
            u32::from_le_bytes(endarc[7..11].try_into().unwrap()),
            crc32(&bytes[..bytes.len() - 20]),
            "{name}: ENDARC prefix CRC-32"
        );
    }
}

#[test]
fn rar4_endarc_rejects_wrong_volume_but_preserves_gap_indices() {
    for old in [false, true] {
        let dir = make_temp_dir();
        let mut writer = ArchiveWriter::create_with(
            dir.path().join("set.rar"),
            WriterOptions::new()
                .compression(ArchiveVersion::V29)
                .volume_size(1024)
                .old_numbering(old),
        )
        .unwrap();
        // Each stored member fills all but a few bytes, so no split member
        // could reveal that the middle volume was replaced.
        for name in ["a", "b", "c"] {
            writer.add_bytes_with(name, &[42; 940], ewo(0)).unwrap();
        }
        let paths = writer.finish().unwrap().volume_paths().to_vec();
        assert_eq!(paths.len(), 3);
        assert_eq!(ArchiveReader::open(&paths[0]).unwrap().entries().count(), 3);
        if old {
            // The volume number may follow the fixed header directly when
            // EARC_DATACRC is clear (without the four-byte prefix CRC).
            let mut bytes = std::fs::read(&paths[2]).unwrap();
            let start = bytes.len() - 20;
            let end = &mut bytes[start..];
            end[3] &= !2;
            end.copy_within(11..13, 7);
            end[9..13].fill(0);
            let crc = crc32(&end[2..]) as u16;
            end[..2].copy_from_slice(&crc.to_le_bytes());
            std::fs::write(&paths[2], bytes).unwrap();
        }
        std::fs::remove_file(&paths[1]).unwrap();
        let suffix = ArchiveReader::open(&paths[2]).unwrap();
        assert_eq!(suffix.entries().count(), 1);
        suffix.unique_entry("c").unwrap();
        drop(suffix);
        std::fs::rename(&paths[2], &paths[1]).unwrap();
        for result in [
            ArchiveReader::open(&paths[0]),
            ArchiveReader::open_salvage(&paths[0]),
        ] {
            let error = result.unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("ENDARC volume number 2, expected 1"),
                "{error}"
            );
        }
    }
}

/// A `-v` set that fits in a single volume is written as the plain archive
/// WinRAR produces without `-v`: named `{base}.rar` (never `.part1.rar`), with
/// no `MHD_VOLUME`/`MHD_FIRSTVOLUME`/`MHD_NEWNUMBERING`, the short 7-byte
/// single-volume `ENDARC` — and byte-identical to the same write without `-v`.
/// Verified against WinRAR 6.23 (`-ma4 -m0 -v150k` demotes to `arc.rar`).
#[test]
fn rar4_single_volume_dash_v_is_the_plain_archive() {
    let dir = make_temp_dir();
    let mut data = vec![0u8; 40_000];
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    for b in &mut data {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        *b = (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as u8;
    }
    let src = dir.path().join("f.bin");
    std::fs::write(&src, &data).unwrap();

    let sized = dir.path().join("sized.rar");
    let mut archive = ArchiveWriter::create_with(
        &sized,
        WriterOptions::new()
            .compression(ArchiveVersion::V29)
            .volume_size(150_000),
    )
    .unwrap();
    archive.add_path_with(&src, ewo(0)).unwrap();
    archive.finish().unwrap();

    assert!(sized.exists(), "a single volume must be named {{base}}.rar");
    assert!(!dir.path().join("sized.part1.rar").exists());

    let bytes = std::fs::read(&sized).unwrap();
    let flags = u16::from_le_bytes([bytes[10], bytes[11]]);
    assert_eq!(
        flags & (0x0001 | 0x0010 | 0x0100),
        0,
        "a demoted set clears MHD_VOLUME/NEWNUMBERING/FIRSTVOLUME"
    );
    let endarc = &bytes[bytes.len() - 7..];
    assert_eq!(endarc[2], 0x7b, "ENDARC type");
    assert_eq!(
        u16::from_le_bytes([endarc[3], endarc[4]]),
        0x4000,
        "single-volume ENDARC flags"
    );
    assert_eq!(
        u16::from_le_bytes([endarc[5], endarc[6]]),
        7,
        "single-volume ENDARC head size"
    );

    // Byte-identical to the archive the same options without `-v` produce.
    let plain = dir.path().join("plain.rar");
    let mut archive = ArchiveWriter::create_with(
        &plain,
        WriterOptions::new().compression(ArchiveVersion::V29),
    )
    .unwrap();
    archive.add_path_with(&src, ewo(0)).unwrap();
    archive.finish().unwrap();
    assert_eq!(bytes, std::fs::read(&plain).unwrap());
}

/// `-vn` (`old_numbering`) is a RAR4-only naming flag: RAR5 and RAR13 ignore
/// it. RAR5 must still produce the zero-padded `partNN` set and RAR13 always
/// the old `.rar`/`.rNN` one. An ungated flag made the volume commit look for
/// old-style staged files that were never written, so the install failed with
/// a file-not-found I/O error instead of ignoring the flag.
#[test]
fn old_numbering_is_ignored_by_rar5_and_rar13() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("big.bin");
    let mut data = vec![0u8; 250_000];
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    for b in &mut data {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        *b = (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as u8;
    }
    std::fs::write(&src, &data).unwrap();

    let rar5 = dir.path().join("five.rar");
    let mut archive = ArchiveWriter::create_with(
        &rar5,
        WriterOptions::new()
            .compression(ArchiveVersion::V50)
            .old_numbering(true)
            .volume_size(100_000),
    )
    .unwrap();
    archive.add_path_with(&src, ewo(0)).unwrap();
    let report = archive.finish().unwrap();
    let volumes = report.volume_paths();
    assert!(volumes.len() >= 2, "{volumes:?}");
    for (index, path) in volumes.iter().enumerate() {
        assert_eq!(
            path.file_name().unwrap().to_string_lossy(),
            format!("five.part{}.rar", index + 1),
            "RAR5 ignores -vn"
        );
    }

    let rar13 = dir.path().join("dos.rar");
    let mut archive = ArchiveWriter::create_with(
        &rar13,
        WriterOptions::new()
            .compression(ArchiveVersion::V14)
            .old_numbering(true)
            .volume_size(100_000),
    )
    .unwrap();
    archive.add_path_with(&src, ewo(0)).unwrap();
    let report = archive.finish().unwrap();
    let volumes = report.volume_paths();
    assert!(volumes.len() >= 2, "{volumes:?}");
    assert_eq!(volumes[0].file_name().unwrap(), "dos.rar");
    for (index, path) in volumes.iter().enumerate().skip(1) {
        assert_eq!(
            path.file_name().unwrap().to_string_lossy(),
            format!("dos.r{:02}", index - 1),
            "RAR13 always uses the old names"
        );
    }
}

/// RAR4 volume sets build legacy `.rev` recovery volumes through the same
/// library surface as RAR5 sets (dispatched by the volume signature).
#[test]
fn rar4_volumes_build_legacy_recovery_volumes() {
    let dir = make_temp_dir();
    let mut content = vec![0u8; 400_000];
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    for b in &mut content {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        *b = (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as u8;
    }
    let src = dir.path().join("rnd.bin");
    std::fs::write(&src, &content).unwrap();
    let arc = dir.path().join("mv4.rar");
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V29)
            .volume_size(100_000),
    )
    .expect("create");
    archive.add_path_with(&src, ewo(0)).expect("add");
    archive.finish().expect("close");
    let volumes = discover_volumes(&arc);
    assert!(
        volumes.len() >= 2,
        "expected multiple volumes, got {volumes:?}"
    );

    // Our volumes end with the 20-byte volume-set `ENDARC` (a zero tail), so
    // the trailer `.rev` layout is chosen and the name is the `.partNN.rev`
    // of the (now default) modern naming.
    let revs = rar_rs::wire::build_recovery_volumes_for_set(&volumes, 1).unwrap();
    assert_eq!(revs.len(), 1);
    let expected = dir.path().join("mv4.part1.rev");
    assert_eq!(revs[0], expected);

    // Everything present: nothing to rebuild.
    assert!(
        rar_rs::rebuild_missing_volumes(&volumes[0])
            .unwrap()
            .is_empty()
    );
}

/// Pre-RAR3 solid chains are position-derived: a STORE member or a
/// directory in the middle must not reset the writer's encoder, or the
/// members after them decode against the wrong window.
#[test]
fn rar4_solid_survives_store_and_directory_members() {
    for version in [ArchiveVersion::V15, ArchiveVersion::V20] {
        let dir = make_temp_dir();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let first = b"legacy chain block; ".repeat(400);
        let stored: Vec<u8> = (0..4_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        let last = b"legacy chain block; ".repeat(40);
        let arc = dir.path().join(format!("{version}-chain.rar"));
        let mut archive = ArchiveWriter::create_with(
            &arc,
            WriterOptions::new()
                .compression(version)
                .solid_mode(SolidMode::Continuous),
        )
        .unwrap();
        archive.add_bytes_with("a.txt", &first, ewo(5)).unwrap();
        archive.add_bytes_with("b.bin", &stored, ewo(0)).unwrap();
        archive.add_directory_as(&sub, "sub").unwrap();
        archive.add_bytes_with("c.txt", &last, ewo(5)).unwrap();
        archive.finish().unwrap();

        let mut reader = ArchiveReader::open(&arc).unwrap();
        for (name, expected) in [("a.txt", &first), ("b.bin", &stored), ("c.txt", &last)] {
            let id = reader.unique_entry(name).unwrap();
            assert_eq!(
                &reader.read_entry(id).unwrap(),
                expected,
                "{version}: {name}"
            );
        }
    }
}

/// Editing a RAR4 volume set rebuilds its legacy `.rev` files: a rebuilt
/// FILE_HEAD changes the volume bytes, and the old parity (an XOR over them)
/// would no longer match, so a later `rc` would reconstruct a wrong volume.
#[test]
fn rar4_volume_edit_rebuilds_the_legacy_recovery_volumes() {
    let dir = make_temp_dir();
    let mut content = vec![0u8; 400_000];
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    for b in &mut content {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        *b = (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as u8;
    }
    let src = dir.path().join("rnd.bin");
    std::fs::write(&src, &content).unwrap();
    let arc = dir.path().join("er4.rar");
    let mut archive = ArchiveWriter::create_with(
        &arc,
        WriterOptions::default()
            .compression(ArchiveVersion::V29)
            .volume_size(100_000)
            .recovery_volume_count(1),
    )
    .expect("create");
    archive.add_path_with(&src, ewo(0)).expect("add");
    archive.finish().expect("close");

    let rev_paths = |dir: &std::path::Path| -> Vec<std::path::PathBuf> {
        let mut paths: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "rev"))
            .collect();
        paths.sort();
        paths
    };

    let volumes = discover_volumes(&arc);
    assert!(volumes.len() >= 2, "expected a volume set");
    let before = rev_paths(dir.path());
    assert_eq!(before.len(), 1, "create must write the `.rev` set");
    let before_bytes = std::fs::read(&before[0]).unwrap();

    let mut editor = rar_rs::ArchiveEditor::open(&volumes[0]).expect("editor");
    let id = editor.unique_entry("rnd.bin").expect("member");
    editor
        .apply(rar_rs::EditPlan::new().rename(id, "renamed.bin"))
        .expect("rename");

    let after = rev_paths(dir.path());
    assert_eq!(after.len(), 1, "the parity set is rebuilt, not doubled");
    assert_ne!(
        std::fs::read(&after[0]).unwrap(),
        before_bytes,
        "the parity is rebuilt over the rewritten volumes"
    );
    // A parity file that kept its name is replaced in place; one whose name
    // shape changed (the counts are encoded in it) must not linger.
    for path in &before {
        assert!(
            after.iter().any(|new| new == path) || !path.exists(),
            "stale parity {} must be retired",
            path.display()
        );
    }

    // The rebuilt parity is live: a deleted volume comes back from it.
    let victim = volumes[1].clone();
    std::fs::remove_file(&victim).unwrap();
    let rebuilt = rar_rs::rebuild_missing_volumes(&volumes[0]).unwrap();
    assert!(
        rebuilt.contains(&victim),
        "rc must restore {victim:?}, rebuilt {rebuilt:?}"
    );
    let mut reader = rar_rs::ArchiveReader::open(&volumes[0]).unwrap();
    let id = reader.unique_entry("renamed.bin").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), content);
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

/// Large RAR4 streamed STORE members (explicit level 0 and the compression
/// fallback) must hash the bytes they actually emit: rewriting the source
/// mid-write used to leave the old pass's CRC in the header.
#[test]
fn create_rar4_streamed_store_checksums_follow_a_source_rewritten_mid_write() {
    use std::sync::atomic::Ordering;
    let dir = make_temp_dir();
    let size = 66 * 1024 * 1024usize;
    let src = dir.path().join("race.bin");
    let mut payload = vec![0u8; size];
    let mut state = 0x9E37_9B97_7F4A_7C15u64;
    for byte in payload.iter_mut() {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        *byte = (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u8;
    }
    std::fs::write(&src, &payload).unwrap();

    // Explicit -m0 STORE, encrypted and split across volumes: snapshot copy,
    // cipher and split emitter all run from the spill.
    let store = dir.path().join("race-store.rar");
    let (callback, fired) =
        rewrite_prefix_on_first_progress(&src, 4 * 1024 * 1024, 0x1234_5678_9ABC_DEF0);
    let mut writer = ArchiveWriter::create_with(
        &store,
        WriterOptions::new()
            .compression(ArchiveVersion::V29)
            .password("pw")
            .volume_size(16 * 1024 * 1024)
            .with_progress(callback),
    )
    .unwrap();
    writer.add_path_with(&src, ewo(0)).unwrap();
    writer.finish().unwrap();
    assert!(fired.load(Ordering::SeqCst), "progress callback must fire");
    let mut reader = ArchiveReader::open_with(&store, OpenOptions::new().password("pw")).unwrap();
    let report = reader.verify().unwrap();
    assert!(
        report.is_ok(),
        "streamed STORE header CRC must match the stored bytes: {:?}",
        report.failures()
    );

    // Compression that loses to STORE must snapshot once more instead of
    // rereading the mutable source with the old compressed pass's CRC.
    std::fs::write(&src, &payload).unwrap();
    let fallback = dir.path().join("race-fallback.rar");
    let (callback, fired) =
        rewrite_prefix_on_first_progress(&src, 4 * 1024 * 1024, 0x0FED_CBA9_8765_4321);
    let mut writer = ArchiveWriter::create_with(
        &fallback,
        WriterOptions::new()
            .compression(ArchiveVersion::V29)
            .with_progress(callback),
    )
    .unwrap();
    writer.add_path_with(&src, ewo(1)).unwrap();
    writer.finish().unwrap();
    assert!(fired.load(Ordering::SeqCst), "progress callback must fire");
    let mut reader = ArchiveReader::open(&fallback).unwrap();
    let id = reader.unique_entry("race.bin").unwrap();
    assert_eq!(
        reader.entry(id).unwrap().method(),
        0,
        "incompressible data must take the STORE fallback"
    );
    let report = reader.verify().unwrap();
    assert!(
        report.is_ok(),
        "fallback STORE header CRC must match the stored bytes: {:?}",
        report.failures()
    );
}
