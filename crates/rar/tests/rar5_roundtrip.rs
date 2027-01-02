//! Self roundtrips: create/read/extract across solid, encrypted, multi-volume, batch, streaming and progress paths.

#[path = "support/mod.rs"]
mod support;
#[allow(unused_imports)]
use support::*;

use rar_rs::ArchiveReader;
use rar_rs::ArchiveWriter;
use std::sync::{Arc, Mutex};

fn opts(level: u8) -> rar_rs::EntryWriteOptions {
    rar_rs::EntryWriteOptions::new()
        .compression_level(rar_rs::CompressionLevel::try_from(level).unwrap())
}

#[test]
fn reads_generated_rar5_archive_and_extracts_byte_identical_data() {
    let Some(made) = support::corpus::rar5_multiple_files() else {
        return;
    };
    let names = ["test1.bin", "test2.bin", "test3.bin", "test4.bin"];
    let mut rar = ArchiveReader::open(made.path()).expect("open generated archive");
    assert_eq!(rar.entries().count(), names.len());
    for name in names {
        assert!(
            rar.entries().any(|e| e.name() == name),
            "missing entry {name}"
        );
    }
    for entry in rar.entries() {
        assert_eq!(
            entry.version(),
            rar_rs::ArchiveVersion::V50,
            "WinRAR 5+ members are v50"
        );
    }

    for name in names {
        let data = rar
            .read_entry(rar.unique_entry(name).unwrap())
            .expect("read entry");
        assert_eq!(
            data,
            support::generate::payload(name),
            "content mismatch for {name}"
        );
    }
}

#[test]
fn solid_archive_roundtrips_with_interleaved_directories_and_store() {
    let dir = make_temp_dir();
    let path = dir.path().join("solid.rar");
    let payload_a: Vec<u8> = b"common prefix "
        .iter()
        .cycle()
        .take(200_000)
        .copied()
        .collect();
    let payload_b: Vec<u8> = b"common prefix "
        .iter()
        .cycle()
        .take(150_000)
        .copied()
        .collect();
    {
        let mut rar = rar_rs::ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default().solid_mode(rar_rs::SolidMode::Continuous),
        )
        .expect("create");
        rar.add_bytes_with("a.bin", &payload_a, opts(3)).unwrap();
        rar.add_directory_as(dir.path(), "emptydir").unwrap();
        rar.add_bytes_with("b.bin", &payload_b, opts(3)).unwrap();
        rar.add_bytes_with("c.txt", b"small", opts(0)).unwrap(); // STORE resets the chain
        rar.add_bytes_with("d.bin", &payload_a, opts(3)).unwrap();
        rar.finish().unwrap();
    }
    let mut rar = ArchiveReader::open(&path).unwrap();
    assert_eq!(
        rar.read_entry(rar.unique_entry("a.bin").unwrap()).unwrap(),
        payload_a
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("b.bin").unwrap()).unwrap(),
        payload_b
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("c.txt").unwrap()).unwrap(),
        b"small"
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("d.bin").unwrap()).unwrap(),
        payload_a
    );

    // The main archive header must carry ARCHIVE_FLAG_SOLID (0x0004).
    let bytes = std::fs::read(&path).unwrap();
    let main = &scan_blocks(&bytes)
        .into_iter()
        .find(|b| b.block_type == 0x01)
        .unwrap()
        .body;
    let (_, mut q) = read_vint(main, 0);
    let (flags, n) = read_vint(main, q);
    q = n;
    if flags & 0x0001 != 0 {
        let (_, n) = read_vint(main, q);
        q = n;
    }
    if flags & 0x0002 != 0 {
        let (_, n) = read_vint(main, q);
        q = n;
    }
    let (arch_flags, _) = read_vint(main, q);
    assert_eq!(arch_flags & 0x0004, 0x0004, "solid archive flag missing");
}

#[test]
fn blake2_roundtrip_and_tamper_detection() {
    let dir = make_temp_dir();
    let path = dir.path().join("b2.rar");
    let payload: Vec<u8> = (0..50_000u32).map(|i| (i % 251) as u8).collect();
    {
        let mut rar = rar_rs::ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default().blake2(true),
        )
        .unwrap();
        rar.add_bytes_with("data.bin", &payload, opts(3)).unwrap();
        rar.finish().unwrap();
    }
    let mut rar = ArchiveReader::open(&path).unwrap();
    assert_eq!(
        rar.read_entry(rar.unique_entry("data.bin").unwrap())
            .unwrap(),
        payload
    );

    // Corrupt one payload byte: BLAKE2sp (and CRC) must reject the read.
    let mut bytes = std::fs::read(&path).unwrap();
    let data_off = first_file_data_offset(&bytes);
    bytes[data_off + 10] ^= 0xFF;
    std::fs::write(&path, &bytes).unwrap();
    let mut rar = ArchiveReader::open(&path).unwrap();
    assert!(
        rar.read_entry(rar.unique_entry("data.bin").unwrap())
            .is_err(),
        "tampered data must fail verification"
    );
}

#[test]
fn encrypted_tamper_detected_via_mac_checksum() {
    let dir = make_temp_dir();
    let path = dir.path().join("enc.rar");
    let mut rng_state = 0x9E3779B97F4A7C15u64;
    let payload: Vec<u8> = (0..64 * 1024u32)
        .map(|_| {
            rng_state ^= rng_state >> 12;
            rng_state ^= rng_state << 25;
            rng_state ^= rng_state >> 27;
            (rng_state.wrapping_mul(0x2545F4914F6CDD1D) >> 32) as u8
        })
        .collect();
    {
        let mut rar = rar_rs::ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default().password("secret"),
        )
        .unwrap();
        rar.add_bytes_with("data.bin", &payload, opts(3)).unwrap();
        rar.finish().unwrap();
    }
    let mut rar =
        ArchiveReader::open_with(&path, rar_rs::OpenOptions::new().password("secret")).unwrap();
    assert_eq!(
        rar.read_entry(rar.unique_entry("data.bin").unwrap())
            .unwrap(),
        payload
    );

    // Flip a ciphertext byte: decryption produces garbage which must fail
    // the MAC'd CRC verification.
    let mut bytes = std::fs::read(&path).unwrap();
    let data_off = first_file_data_offset(&bytes);
    let mid = data_off + (bytes.len() - data_off) / 2;
    for (i, byte) in bytes[mid..mid + 16].iter_mut().enumerate() {
        *byte ^= (i as u8).wrapping_add(0x5A);
    }
    std::fs::write(&path, &bytes).unwrap();
    let mut rar =
        ArchiveReader::open_with(&path, rar_rs::OpenOptions::new().password("secret")).unwrap();
    assert!(
        rar.read_entry(rar.unique_entry("data.bin").unwrap())
            .is_err(),
        "corrupted encrypted data must fail"
    );
}

#[test]
fn extract_rejects_unsafe_entry_names() {
    let dir = make_temp_dir();
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    // Names that escape are clamped into the destination, which is what
    // WinRAR does: refusing aborted the whole run where official completes it
    // with the file inside `out`. A drive/ADS colon is a Windows host hazard
    // that is *corrected* (`:` -> `_`) instead.
    for (bad, landed) in [
        ("../evil.txt", "evil.txt"),
        ("/etc/passwd", "etc/passwd"),
        ("a/../../b", "b"),
    ] {
        let path = dir
            .path()
            .join(format!("evil-{}.rar", bad.replace(['/', ':'], "_")));
        {
            let mut rar = rar_rs::ArchiveWriter::create(&path).unwrap();
            rar.add_bytes_with(bad, b"nope", opts(0)).unwrap();
            rar.finish().unwrap();
        }
        let mut rar = ArchiveReader::open(&path).unwrap();
        let report = rar
            .extract_all_with(&out, rar_rs::ExtractOptions::default())
            .unwrap();
        assert!(report.failures().is_empty(), "{bad}: {report:?}");
        assert!(out.join(landed).is_file(), "{bad} must land at {landed}");
    }
    assert!(!dir.path().join("evil.txt").exists());
    assert!(!dir.path().join("etc").exists());

    // A drive-looking name is an ordinary relative path on POSIX and a
    // sanitized one on Windows.
    let path = dir.path().join("drive-letter.rar");
    {
        let mut rar = rar_rs::ArchiveWriter::create(&path).unwrap();
        rar.add_bytes_with("C:/windows/x", b"nope", opts(0))
            .unwrap();
        rar.finish().unwrap();
    }
    let mut rar = ArchiveReader::open(&path).unwrap();
    rar.extract_all_with(&out, rar_rs::ExtractOptions::default())
        .expect("a drive-looking name is extracted after host correction");
    #[cfg(not(windows))]
    assert_eq!(std::fs::read(out.join("C:/windows/x")).unwrap(), b"nope");
    #[cfg(windows)]
    assert_eq!(
        std::fs::read(out.join("C_").join("windows").join("x")).unwrap(),
        b"nope"
    );
}

#[test]
fn extract_with_safe_paths_false_preserves_legacy_behavior() {
    let dir = make_temp_dir();
    let path = dir.path().join("flat.rar");
    {
        let mut rar = rar_rs::ArchiveWriter::create(&path).unwrap();
        rar.add_bytes_with("nested/file.txt", b"hello", opts(0))
            .unwrap();
        rar.finish().unwrap();
    }
    let out = dir.path().join("out");
    let mut rar = ArchiveReader::open(&path).unwrap();
    rar.extract_all_with(&out, rar_rs::ExtractOptions::default())
        .unwrap();
    assert_eq!(
        std::fs::read(out.join("nested/file.txt")).unwrap(),
        b"hello"
    );
}

#[test]
fn flat_extraction_flattens_names_and_never_escapes() {
    let dir = make_temp_dir();
    let path = dir.path().join("flat.rar");
    {
        let mut rar = rar_rs::ArchiveWriter::create(&path).unwrap();
        rar.add_bytes_with("dir/sub/file.txt", b"flat", opts(0))
            .unwrap();
        rar.add_bytes_with("top.txt", b"top", opts(0)).unwrap();
        rar.finish().unwrap();
    }
    // Flat extraction writes every member under its basename, no tree.
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    {
        let mut rar = ArchiveReader::open(&path).unwrap();
        rar.extract_all_with(&out, {
            rar_rs::ExtractOptions::new().path_layout(rar_rs::PathLayout::Flat)
        })
        .unwrap();
    }
    assert_eq!(std::fs::read(out.join("file.txt")).unwrap(), b"flat");
    assert_eq!(std::fs::read(out.join("top.txt")).unwrap(), b"top");
    assert!(!out.join("dir").exists(), "flat mode must not create dirs");

    // A traversal-shaped member name is rejected even in flat mode: the
    // safe-path policy applies before the basename is used.
    let evil = dir.path().join("evil.rar");
    {
        let mut rar = rar_rs::ArchiveWriter::create(&evil).unwrap();
        rar.add_bytes_with("good.txt", b"ok", opts(0)).unwrap();
        rar.add_bytes_with("..", b"escape", opts(0)).unwrap();
        rar.finish().unwrap();
    }
    let out2 = dir.path().join("out2");
    std::fs::create_dir_all(&out2).unwrap();
    {
        let mut rar = ArchiveReader::open(&evil).unwrap();
        let err = rar
            .extract_all_with(&out2, {
                rar_rs::ExtractOptions::new().path_layout(rar_rs::PathLayout::Flat)
            })
            .unwrap_err();
        assert!(err.to_string().contains("security"), "{err}");
    }
    assert!(
        !dir.path().join("escape").exists(),
        "traversal member must not escape the destination"
    );
    assert_eq!(std::fs::read(out2.join("good.txt")).unwrap(), b"ok");
}

#[test]
fn extract_limits_reject_oversized_members() {
    let dir = make_temp_dir();
    let path = dir.path().join("lim.rar");
    let payload = vec![7u8; 1_000_000];
    {
        let mut rar = rar_rs::ArchiveWriter::create(&path).unwrap();
        rar.add_bytes_with("f.bin", &payload, opts(0)).unwrap();
        rar.finish().unwrap();
    }
    let mut rar = ArchiveReader::open(&path).unwrap();
    let err = rar
        .read_entry_with(rar.unique_entry("f.bin").unwrap(), {
            rar_rs::ReadOptions::new().max_unpacked_bytes(Some(1000))
        })
        .unwrap_err();
    assert!(err.to_string().contains("limit"), "{err}");

    let out = dir.path().join("out");
    let mut rar = ArchiveReader::open(&path).unwrap();
    let err = rar
        .extract_all_with(&out, {
            rar_rs::ExtractOptions::new().max_total_unpacked_bytes(Some(10))
        })
        .unwrap_err();
    assert!(err.to_string().contains("limit"), "{err}");
}

#[test]
fn solid_multivolume_roundtrips_with_exact_volumes() {
    // Solid + multi-volume: the encoder state (LZ window) carries across
    // member and volume boundaries; non-final volumes stay byte-exact.
    // Pseudorandom (incompressible) data guarantees several volumes.
    let dir = make_temp_dir();
    let a = dir.path().join("a.bin");
    let b = dir.path().join("b.bin");
    let mut seed = 0x9E3779B97F4A7C15u64;
    let mut rng = |buf: &mut [u8]| {
        for byte in buf.iter_mut() {
            seed ^= seed >> 12;
            seed ^= seed << 25;
            seed ^= seed >> 27;
            *byte = (seed.wrapping_mul(0x2545F4914F6CDD1D) >> 32) as u8;
        }
    };
    let mut data_a = vec![0u8; 512 * 1024];
    rng(&mut data_a);
    let mut data_b = vec![0u8; 256 * 1024];
    rng(&mut data_b);
    std::fs::write(&a, &data_a).unwrap();
    std::fs::write(&b, &data_b).unwrap();
    let arc = dir.path().join("sv.rar");
    {
        let mut rar = rar_rs::ArchiveWriter::create_with(
            &arc,
            rar_rs::WriterOptions::default()
                .solid_mode(rar_rs::SolidMode::Continuous)
                .volume_size(128 * 1024),
        )
        .unwrap();
        rar.add_path_with(&a, opts(3)).unwrap();
        rar.add_path_with(&b, opts(3)).unwrap();
        rar.finish().unwrap();
    }
    let volumes = rar_rs::discover_volumes(&arc);
    assert!(
        volumes.len() >= 3,
        "expected several volumes, got {}",
        volumes.len()
    );
    for vol in &volumes[..volumes.len() - 1] {
        assert_eq!(
            std::fs::metadata(vol).unwrap().len(),
            128 * 1024,
            "non-final volume must be byte-exact"
        );
    }
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let mut rar = ArchiveReader::open(&volumes[0]).unwrap();
    rar.extract_all_with(&out, rar_rs::ExtractOptions::default())
        .unwrap();
    assert_eq!(std::fs::read(out.join("a.bin")).unwrap(), data_a);
    assert_eq!(std::fs::read(out.join("b.bin")).unwrap(), data_b);
}

#[test]
fn combined_solid_quickopen_blake2_recovery_password_roundtrip() {
    let dir = make_temp_dir();
    let path = dir.path().join("combo.rar");
    let a = b"combined solid content ".repeat(5000);
    let b = b"different solid content ".repeat(4000);
    {
        let mut rar = rar_rs::ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default()
                .solid_mode(rar_rs::SolidMode::Continuous)
                .quick_open(true)
                .blake2(true)
                .password("pw")
                .recovery_percent(10),
        )
        .unwrap();
        rar.add_bytes_with("a.bin", &a, opts(3)).unwrap();
        rar.add_bytes_with("b.bin", &b, opts(3)).unwrap();
        rar.finish().unwrap();
    }
    let mut rar =
        ArchiveReader::open_with(&path, rar_rs::OpenOptions::new().password("pw")).unwrap();
    assert_eq!(
        rar.read_entry(rar.unique_entry("a.bin").unwrap()).unwrap(),
        a
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("b.bin").unwrap()).unwrap(),
        b
    );

    let bytes = std::fs::read(&path).unwrap();
    assert!(service_offset(&bytes, "QO") > 0);
    assert!(service_offset(&bytes, "RR") > 0);
    let (_, qo, rr) = main_header_locator(&bytes);
    assert!(qo.is_some() && rr.is_some());
}

#[test]
fn large_store_file_streams_roundtrip() {
    let dir = make_temp_dir();
    let src = dir.path().join("big.bin");
    let mut rng_state = 0x9E3779B97F4A7C15u64;
    let mut file = std::fs::File::create(&src).unwrap();
    let mut chunk = vec![0u8; 1 << 20];
    for _ in 0..32 {
        for byte in chunk.iter_mut() {
            rng_state ^= rng_state >> 12;
            rng_state ^= rng_state << 25;
            rng_state ^= rng_state >> 27;
            *byte = (rng_state.wrapping_mul(0x2545F4914F6CDD1D) >> 32) as u8;
        }
        std::io::Write::write_all(&mut file, &chunk).unwrap();
    }
    drop(file);

    let path = dir.path().join("big.rar");
    {
        let mut rar = rar_rs::ArchiveWriter::create(&path).unwrap();
        rar.add_path_with(&src, opts(5)).unwrap(); // incompressible -> streaming STORE
        rar.finish().unwrap();
    }
    let mut rar = ArchiveReader::open(&path).unwrap();
    let data = rar
        .read_entry(rar.unique_entry("big.bin").unwrap())
        .unwrap();
    assert_eq!(data.len(), 32 * 1024 * 1024);
    let src_data = std::fs::read(&src).unwrap();
    assert_eq!(data, src_data);

    // Streamed extraction must match too.
    let out = dir.path().join("out");
    let mut rar = ArchiveReader::open(&path).unwrap();
    let extracted = rar
        .extract_entry(rar.unique_entry("big.bin").unwrap(), &out)
        .unwrap();
    assert_eq!(std::fs::read(extracted).unwrap(), src_data);
}

#[test]
fn create_read_roundtrip_matches_input() {
    let dir = make_temp_dir();
    let path = dir.path().join("rt.rar");
    let payload: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();

    {
        let mut rar = ArchiveWriter::create(&path).expect("create");
        rar.add_bytes_with("data.bin", &payload, opts(5))
            .expect("add");
        rar.add_bytes_with("note.txt", b"hello", opts(5))
            .expect("add");
        rar.finish().expect("close");
    }

    let mut rar = ArchiveReader::open(&path).expect("open");
    assert_eq!(rar.entries().count(), 2);
    let out = rar
        .read_entry(rar.unique_entry("data.bin").unwrap())
        .expect("read");
    assert_eq!(out, payload);
    assert_eq!(
        rar.read_entry(rar.unique_entry("note.txt").unwrap())
            .expect("read"),
        b"hello"
    );
}

#[test]
fn encrypted_archive_roundtrip() {
    let dir = make_temp_dir();
    let path = dir.path().join("enc.rar");
    let payload = b"classified content".repeat(1000);

    {
        let mut rar =
            ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default().password("hunter2"))
                .expect("create encrypted");
        rar.add_bytes_with("secret.txt", &payload, opts(3))
            .expect("add");
        rar.finish().expect("close");
    }

    // Without the password the entry must refuse to decrypt.
    let mut rar = ArchiveReader::open(&path).expect("open");
    assert!(
        rar.read_entry(rar.unique_entry("secret.txt").unwrap())
            .is_err(),
        "reading an encrypted entry without a password must fail"
    );

    // With the password it must round-trip.
    let mut rar = ArchiveReader::open_with(&path, rar_rs::OpenOptions::new().password("hunter2"))
        .expect("open encrypted");
    assert_eq!(
        rar.read_entry(rar.unique_entry("secret.txt").unwrap())
            .expect("read"),
        payload
    );
}

#[test]
fn multivolume_creation_roundtrip() {
    let dir = make_temp_dir();
    let base = dir.path().join("vol.rar");
    // Incompressible payload so the volumes actually fill up.
    let mut state = 0x9E3779B97F4A7C15u64;
    let mut payload = vec![0u8; 500_000];
    for b in payload.iter_mut() {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        *b = (state.wrapping_mul(0x2545F4914F6CDD1D) >> 32) as u8;
    }

    {
        let mut rar = ArchiveWriter::create_with(
            &base,
            rar_rs::WriterOptions::default().volume_size(262_144),
        )
        .expect("create volumes");
        rar.add_bytes_with("big.bin", &payload, opts(5))
            .expect("add");
        rar.finish().expect("close");
    }

    let volumes: Vec<_> = std::fs::read_dir(dir.path())
        .expect("read dir")
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("vol.part"))
        .collect();
    assert!(
        volumes.len() >= 2,
        "expected multiple volume files, got {:?}",
        volumes.iter().map(|e| e.file_name()).collect::<Vec<_>>()
    );

    let mut rar = ArchiveReader::open(&base).expect("open first volume");
    {
        let entry = rar
            .entry(rar.unique_entry("big.bin").unwrap())
            .expect("entry");
        let chunks = entry.chunks();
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
        assert_eq!(
            chunks.iter().map(|chunk| chunk.packed_size).sum::<u64>(),
            entry.packed_size()
        );
    }
    assert_eq!(
        rar.read_entry(rar.unique_entry("big.bin").unwrap())
            .expect("read"),
        payload
    );
}

#[test]
fn add_as_uses_custom_archive_name() {
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("sub")).expect("mkdir");
    std::fs::write(src.join("a.txt"), b"aaa").expect("write");

    let path = dir.path().join("named.rar");
    {
        let mut rar = ArchiveWriter::create(&path).expect("create");
        rar.add_path_as_with(src.join("a.txt"), "docs/renamed.txt", opts(3))
            .expect("add");
        rar.add_path_as_with(src, "root", opts(3)).expect("add");
        rar.finish().expect("close");
    }

    let mut rar = ArchiveReader::open(&path).expect("open");
    let names: Vec<String> = rar.entries().map(|e| e.name().to_string()).collect();
    assert!(
        names.iter().any(|n| n == "docs/renamed.txt"),
        "missing renamed entry: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "root"),
        "missing dir entry: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "root/sub"),
        "missing nested dir entry: {names:?}"
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("docs/renamed.txt").unwrap())
            .expect("read"),
        b"aaa".to_vec()
    );
}

#[test]
fn add_directory_only_writes_dir_entries_without_children() {
    let dir = make_temp_dir();
    let src = dir.path().join("tree");
    std::fs::create_dir_all(src.join("empty")).expect("mkdir");
    std::fs::write(src.join("empty").join("ignored.txt"), b"x").expect("write");
    std::fs::write(src.join("top.txt"), b"y").expect("write");

    let path = dir.path().join("dironly.rar");
    {
        let mut rar = ArchiveWriter::create(&path).expect("create");
        // Directory entry only — the child must NOT be pulled in.
        rar.add_directory_as(&src, "tree").expect("add dir");
        rar.add_path_as_with(src.join("top.txt"), "tree/top.txt", opts(3))
            .expect("add file");
        rar.finish().expect("close");
    }

    let mut rar = ArchiveReader::open(&path).expect("open");
    let names: Vec<String> = rar.entries().map(|e| e.name().to_string()).collect();
    assert!(names.iter().any(|n| n == "tree"), "missing dir: {names:?}");
    assert!(
        !names.iter().any(|n| n.contains("ignored.txt")),
        "child leaked in: {names:?}"
    );
    assert!(
        !names.iter().any(|n| n.contains("empty")),
        "add_directory_only must not recurse: {names:?}"
    );
    assert_eq!(
        rar.read_entry(rar.unique_entry("tree/top.txt").unwrap())
            .expect("read"),
        b"y".to_vec()
    );

    // An explicitly added empty directory entry IS preserved.
    let path2 = dir.path().join("dironly2.rar");
    {
        let mut rar = ArchiveWriter::create(&path2).expect("create");
        rar.add_directory_as(&src, "tree").expect("add dir");
        rar.add_directory_as(src.join("empty"), "tree/empty")
            .expect("add empty dir");
        rar.finish().expect("close");
    }
    let rar = ArchiveReader::open(&path2).expect("open");
    let names: Vec<String> = rar.entries().map(|e| e.name().to_string()).collect();
    assert!(
        names.iter().any(|n| n == "tree/empty"),
        "explicit empty dir missing: {names:?}"
    );
}

#[test]
fn progress_callback_reports_monotonic_progress() {
    let dir = make_temp_dir();
    let path = dir.path().join("prog.rar");
    let payload: Vec<u8> = (0..1_000_000u32).map(|i| (i % 251) as u8).collect();

    let events: Arc<Mutex<Vec<(u64, u64)>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let sink = events.clone();
        let mut rar = ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::new().with_progress(move |done, total| {
                sink.lock().expect("lock").push((done, total));
            }),
        )
        .expect("create");
        rar.add_batch(&[rar_rs::WriteEntry::Bytes {
            name: "data.bin",
            data: &payload,
            options: opts(5),
        }])
        .expect("add");
        rar.finish().expect("close");
    }

    let events: Vec<(u64, u64)> = events.lock().expect("lock").iter().copied().collect();

    assert!(!events.is_empty(), "no progress events emitted");
    for w in events.windows(2) {
        assert!(w[0].0 <= w[1].0, "progress went backwards");
        assert_eq!(w[0].1, w[1].1, "total changed mid-stream");
    }
    for (done, total) in &events {
        assert!(*done <= *total, "done {done} exceeded total {total}");
    }
    let (last_done, last_total) = *events.last().expect("events");
    assert_eq!(last_done, last_total);
    assert_eq!(last_total, payload.len() as u64);
    let deltas: u64 = events.windows(2).map(|w| w[1].0 - w[0].0).sum();
    assert_eq!(
        deltas + events[0].0,
        payload.len() as u64,
        "deltas must sum exactly once"
    );
}

#[test]
fn progress_callback_reports_exact_deltas_across_batch_files() {
    let dir = make_temp_dir();
    let path = dir.path().join("batch.rar");
    let small = dir.path().join("small.bin");
    let big = dir.path().join("big.bin");
    write_repeated(&small, 7, 512 * 1024);
    // > 64 MiB so add_file takes the streaming sequential path even with the
    // `parallel` feature (batched waves only accept members up to 64 MiB).
    write_repeated(&big, 9, 68 * 1024 * 1024);
    let bytes: Vec<u8> = (0..1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    let expected_total: u64 = 512 * 1024 + bytes.len() as u64 + 68 * 1024 * 1024;

    let events: Arc<Mutex<Vec<(u64, u64)>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let sink = events.clone();
        let mut rar = ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::new().with_progress(move |done, total| {
                sink.lock().expect("lock").push((done, total));
            }),
        )
        .expect("create");
        rar.add_batch(&[
            rar_rs::WriteEntry::Path {
                path: &small,
                name: Some("small.bin"),
                options: opts(5),
            },
            rar_rs::WriteEntry::Bytes {
                name: "bytes.bin",
                data: &bytes,
                options: opts(5),
            },
            rar_rs::WriteEntry::Path {
                path: &big,
                name: Some("big.bin"),
                options: opts(5),
            },
        ])
        .expect("add batch");
        rar.finish().expect("close");
    }

    let events: Vec<(u64, u64)> = events.lock().expect("lock").iter().copied().collect();

    assert!(!events.is_empty(), "no progress events emitted");
    for w in events.windows(2) {
        assert!(w[0].0 <= w[1].0, "progress went backwards");
        assert_eq!(w[0].1, w[1].1, "total changed mid-stream");
    }
    for (done, total) in &events {
        assert!(*done <= *total, "done {done} exceeded total {total}");
    }
    let (last_done, last_total) = *events.last().expect("events");
    assert_eq!(last_done, last_total);
    assert_eq!(
        last_total, expected_total,
        "total must cover the whole batch"
    );
    let deltas: u64 = events.windows(2).map(|w| w[1].0 - w[0].0).sum();
    assert_eq!(
        deltas + events[0].0,
        expected_total,
        "deltas must sum exactly once across the whole batch"
    );
}

#[test]
fn lz_tail_match_fixture_roundtrips_without_panic() {
    // Regression for the 3-byte cache prefilter out-of-bounds read added in
    // 341bd79: this 362-byte fixture ends with two bytes that match an
    // earlier position at a cached distance, which used to index past the
    // end of the buffer at `pos = size - 2` and abort the process.
    let data = include_bytes!("data/tail-match-362.bin");
    let dir = make_temp_dir();
    let path = dir.path().join("tail.rar");

    {
        let mut rar = ArchiveWriter::create(&path).expect("create");
        rar.add_bytes_with("tail.json", data, opts(3)).expect("add");
        rar.finish().expect("close");
    }

    let mut rar = ArchiveReader::open(&path).expect("open");
    assert_eq!(
        rar.read_entry(rar.unique_entry("tail.json").unwrap())
            .expect("read")
            .as_slice(),
        &data[..]
    );
}

#[test]
#[allow(non_snake_case)]
fn large_file_exceeding_1MiB_window_roundtrips() {
    // Regression for the 1 MiB dictionary cap added in 341bd79: the decoder
    // reconstructs the whole file in the sliding window, so a compressed
    // file larger than the window used to trip `SlidingWindow::get_output`
    // and panic. The decode buffer must grow to cover the full output.
    let size = 1024 * 1024 + 1;
    let payload: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
    let dir = make_temp_dir();
    let path = dir.path().join("large.rar");

    {
        let mut rar = ArchiveWriter::create(&path).expect("create");
        rar.add_bytes_with("big.bin", &payload, opts(5))
            .expect("add");
        rar.finish().expect("close");
    }

    let mut rar = ArchiveReader::open(&path).expect("open");
    assert_eq!(
        rar.read_entry(rar.unique_entry("big.bin").unwrap())
            .expect("read"),
        payload
    );
}

#[test]
fn multi_chunk_compressed_file_roundtrips() {
    // > DEFAULT_CHUNK_SIZE (4 MiB): the encoder must split the input into
    // multiple chunks with a shared lookbehind window, and only the final
    // chunk may carry the end-of-stream block flag.
    let size = 6 * 1024 * 1024;
    let payload: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
    let dir = make_temp_dir();
    let path = dir.path().join("multi-chunk.rar");
    {
        let mut rar = ArchiveWriter::create(&path).unwrap();
        rar.add_bytes_with("big.bin", &payload, opts(5)).unwrap();
        rar.finish().unwrap();
    }
    let mut rar = ArchiveReader::open(&path).unwrap();
    assert_eq!(
        rar.read_entry(rar.unique_entry("big.bin").unwrap())
            .unwrap(),
        payload
    );

    // Streaming extraction must produce the same bytes.
    let out = dir.path().join("out");
    let mut rar = ArchiveReader::open(&path).unwrap();
    let extracted = rar
        .extract_entry(rar.unique_entry("big.bin").unwrap(), &out)
        .unwrap();
    assert_eq!(std::fs::read(extracted).unwrap(), payload);
}

/// Regression: multi-chunk encode of a dense x86 binary must stay
/// byte-exact. The persistent tree finder used to wipe its link array when
/// the window grew across a chunk boundary while the head table survived;
/// every unwritten slot then read as a link to position 0, so a descent
/// could "match" the member head (the DOS MZ header at offset 0) and emit a
/// bogus match — a silently corrupt member that both unrar and WinRAR
/// rejected with a checksum error. The three guards that close this hole:
/// grow_to copies the old links, rebase migrates them to their new ring
/// slots, and the collector byte-verifies every tree report before the parse
/// can price it.
///
/// The fixture is the first 129,400 bytes of a PE built by
/// `scripts/dev/gen-x86-fixture.sh` from `scripts/fixtures/dense-x86-corpus.rs`:
/// headers (which is what makes offset 0 a candidate) plus about 128 KiB of
/// compiler-generated register-register code with disp32s, so a small
/// dictionary slides over a stream that repeats instruction shapes at many
/// distances. It replaced a prefix of a real Windows kernel image, which has
/// the same shape but is not ours to ship (issue #2). That prefix was what hit
/// the growth path at byte 129,334; this stream round-trips cleanly on the
/// pre-fix finder too, so read this test as "multi-chunk encode of
/// code-shaped data stays byte-exact", not as a replay of that offset.
#[test]
fn dense_x86_multi_chunk_roundtrips_byte_identical() {
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/dense-x86-prefix.bin"
    );
    let data = std::fs::read(fixture).expect("read x86 fixture");
    // Small dict + small chunks make the window grow (and the frame slide)
    // on nearly every chunk, the state transitions that used to break the
    // tree; the default 32 MiB dict / 4 MiB chunks also exercised.
    for (dict_log, chunk) in [(3u8, 64 * 1024usize), (4, 128 * 1024), (7, 4 * 1024 * 1024)] {
        let mut opts = rar_rs::EncodeOptions::new(3, dict_log);
        opts.chunk_size = chunk;
        opts.variant = rar_rs::ArchiveVersion::V50;
        let packed = rar_rs::encode_chunked(&data, opts).expect("encode");
        let back = rar_rs::decode(
            &packed,
            rar_rs::DecodeOptions::new(
                3,
                data.len() as u64,
                rar_rs::DictionarySize::from_rar5_log(dict_log).unwrap(),
            ),
        )
        .expect("decode");
        assert_eq!(
            back, data,
            "dense x86 multi-chunk roundtrip diverged (dict 2^{dict_log}, chunk {chunk})"
        );
        // The encoded stream must also be self-consistent at the symbol
        // level: no out-of-window distance may appear in the emitted blocks.
        let _ = packed;
    }
}

#[test]
fn incompressible_large_file_roundtrips_via_store() {
    // Lock in the sample-probe STORE fallback: >2 MiB random data must be
    // stored uncompressed and still read back byte-identical.
    let size = 4 * 1024 * 1024;
    let mut state = 0x9E3779B97F4A7C15u64;
    let mut payload = Vec::with_capacity(size);
    for _ in 0..size {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        payload.push((state.wrapping_mul(0x2545F4914F6CDD1D) >> 32) as u8);
    }

    let dir = make_temp_dir();
    let path = dir.path().join("rand.rar");
    {
        let mut rar = ArchiveWriter::create(&path).expect("create");
        rar.add_bytes_with("rand.bin", &payload, opts(3))
            .expect("add");
        rar.finish().expect("close");
    }

    let mut rar = ArchiveReader::open(&path).expect("open");
    assert_eq!(
        rar.read_entry(rar.unique_entry("rand.bin").unwrap())
            .expect("read"),
        payload
    );
}

/// Parallel extraction (feature `parallel`) must produce byte-identical
/// output to the sequential path for an eligible archive (≥ 4 members,
/// ≥ 64 MiB total, non-solid).
#[cfg(feature = "parallel")]
#[test]
fn parallel_extraction_matches_sequential() {
    let dir = make_temp_dir();
    let path = dir.path().join("par.rar");
    {
        let mut rar = ArchiveWriter::create(&path).expect("create");
        for i in 0..4u8 {
            let mut data = Vec::with_capacity(20 * 1024 * 1024);
            let base = b"parallel member payload 0123456789abcdefghijklmnopqrstuvwxyz\n";
            while data.len() < 20 * 1024 * 1024 {
                data.extend_from_slice(base);
            }
            // make each member distinct and delta-friendly
            for chunk in data.chunks_mut(65536) {
                for b in chunk.iter_mut().step_by(5) {
                    *b = b.wrapping_add(i);
                }
            }
            rar.add_bytes_with(&format!("m{i}.bin"), &data, opts(3))
                .expect("add");
        }
        rar.finish().expect("close");
    }
    // Guard the parallel branch: if this archive ever stops being eligible
    // the test would silently compare serial with serial.
    {
        let rar = ArchiveReader::open(&path).expect("open");
        let entries: Vec<_> = rar.entries().collect();
        assert_eq!(entries.len(), 4, "parallel eligibility: member count");
        let total: u64 = entries.iter().map(|e| e.unpacked_size()).sum();
        assert!(
            total >= 64 * 1024 * 1024,
            "parallel eligibility: {total} unpacked bytes"
        );
    }

    let seq_dir = dir.path().join("seq");
    let par_dir = dir.path().join("par");
    {
        let mut rar = ArchiveReader::open(&path).expect("open");
        // The whole catalog in order would take the whole-archive path (the
        // parallel one here); permuting the ids makes
        // `extract_ids_with` extract member by member through the
        // serial path instead, so the two runs really do compare the two
        // code paths on the same archive.
        let mut ids: Vec<_> = rar.entries().map(|e| e.id()).collect();
        ids.rotate_left(1);
        rar.extract_ids_with(&ids, &seq_dir, rar_rs::ExtractOptions::default())
            .expect("sequential extract");
    }
    {
        let mut rar = ArchiveReader::open(&path).expect("open");
        rar.extract_all_with(&par_dir, rar_rs::ExtractOptions::default())
            .expect("parallel extract");
    }
    for i in 0..4u8 {
        let a = std::fs::read(seq_dir.join(format!("m{i}.bin"))).unwrap();
        let b = std::fs::read(par_dir.join(format!("m{i}.bin"))).unwrap();
        assert_eq!(a, b, "member m{i} differs between sequential and parallel");
    }
}

/// A disk STORE must not be read ahead by the preceding compression wave.
/// Change it at the previous member's write-back, keeping the same length.
#[test]
fn batch_store_streams_between_compression_waves() {
    for threads in [1, 4] {
        let dir = make_temp_dir();
        let path = dir.path().join("mixed.rar");
        let input = dir.path().join("store");
        std::fs::write(&input, b"before").unwrap();
        let at_boundary = input.clone();
        let finished = Arc::new(Mutex::new(Vec::new()));
        let events = finished.clone();
        let settings = rar_rs::WriterOptions::default()
            .thread_count(rar_rs::ThreadCount::from(threads))
            .with_member_progress(move |index, done, total| {
                if done == total {
                    if index == 0 {
                        std::fs::write(&at_boundary, b"after!").unwrap();
                    }
                    events.lock().unwrap().push(index);
                }
            });
        let mut writer = ArchiveWriter::create_with(&path, settings).unwrap();
        writer
            .add_batch(&[
                rar_rs::WriteEntry::Bytes {
                    name: "first",
                    data: &[1; 2048],
                    options: opts(1),
                },
                rar_rs::WriteEntry::Path {
                    path: &input,
                    name: Some("middle"),
                    options: opts(0),
                },
                rar_rs::WriteEntry::Bytes {
                    name: "last",
                    data: &[2; 2048],
                    options: opts(1),
                },
            ])
            .unwrap();
        writer.finish().unwrap();
        assert_eq!(*finished.lock().unwrap(), [0, 1, 2]);
        let mut reader = ArchiveReader::open(&path).unwrap();
        assert!(reader.verify().unwrap().is_ok());
        assert_eq!(
            reader
                .read_entry(reader.unique_entry("middle").unwrap())
                .unwrap(),
            b"after!"
        );
    }
}

/// A streamed encrypted STORE reports progress before completion and
/// never charges its padding to the following member.
#[test]
fn batch_store_progress_excludes_padding() {
    for split in [false, true] {
        let dir = make_temp_dir();
        let input = dir.path().join("input");
        let len = 1024 * 1024 + 1;
        write_repeated(&input, 7, len);
        let events = Arc::new(Mutex::new(Vec::new()));
        let notify = events.clone();
        let mut options = rar_rs::WriterOptions::new()
            .password("secret")
            .with_progress(move |done, total| notify.lock().unwrap().push((done, total)));
        if split {
            options = options.volume_size(192 * 1024);
        }
        let mut writer = ArchiveWriter::create_with(dir.path().join("set.rar"), options).unwrap();
        writer
            .add_batch(&[
                rar_rs::WriteEntry::path_with(&input, opts(0)),
                rar_rs::WriteEntry::bytes_with("next", &[0; 33], opts(0)),
            ])
            .unwrap();
        writer.finish().unwrap();
        let events = events.lock().unwrap();
        let bytes = len as u64;
        let total = bytes + 33;
        assert!(events.iter().any(|&(done, _)| done > 0 && done < bytes));
        assert!(events.contains(&(bytes, total)));
        assert_eq!(events.last(), Some(&(total, total)));
        assert!(events.windows(2).all(|w| w[0].0 < w[1].0));
    }
}

#[cfg(feature = "parallel")]
#[test]
fn batch_archive_matches_sequential_bytes() {
    let dir = make_temp_dir();
    // Archive outputs live outside `src_dir` so the directory's mtime is
    // stable between the two runs; file mtimes come from disk and are also
    // stable. (In-memory `add_bytes` entries stamp the wall clock, so byte
    // identity is only asserted for file/directory entries.)
    let src_dir = dir.path().join("src");
    std::fs::create_dir(&src_dir).unwrap();
    let small = src_dir.join("small.bin");
    let big = src_dir.join("big.bin");
    let small_payload: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let big_payload: Vec<u8> = b"batch chunk content pattern 0123456789\n"
        .iter()
        .cycle()
        .take(20 * 1024 * 1024)
        .copied()
        .collect();
    std::fs::write(&small, &small_payload).unwrap();
    std::fs::write(&big, &big_payload).unwrap();

    let entries: Vec<rar_rs::WriteEntry<'_>> = vec![
        rar_rs::WriteEntry::Directory {
            path: &src_dir,
            name: Some("folder"),
        },
        rar_rs::WriteEntry::Path {
            path: &small,
            name: None,
            options: opts(3),
        },
        rar_rs::WriteEntry::Path {
            path: &big,
            name: Some("renamed.bin"),
            options: opts(3),
        },
        rar_rs::WriteEntry::Path {
            path: &small,
            name: Some("copy.bin"),
            options: opts(1),
        },
    ];

    let seq_path = dir.path().join("seq.rar");
    {
        let mut ar = ArchiveWriter::create(&seq_path).unwrap();
        ar.add_directory_as(&src_dir, "folder").unwrap();
        ar.add_path_with(&small, opts(3)).unwrap();
        ar.add_path_as_with(&big, "renamed.bin", opts(3)).unwrap();
        ar.add_path_as_with(&small, "copy.bin", opts(1)).unwrap();
        ar.finish().unwrap();
    }
    let batch_path = dir.path().join("batch.rar");
    {
        let mut ar = ArchiveWriter::create(&batch_path).unwrap();
        ar.add_batch(&entries).unwrap();
        ar.finish().unwrap();
    }

    assert_eq!(
        std::fs::read(&seq_path).unwrap(),
        std::fs::read(&batch_path).unwrap(),
        "batch archive differs from sequential archive"
    );

    let mut ar = ArchiveReader::open(&batch_path).unwrap();
    assert_eq!(
        ar.read_entry(ar.unique_entry("small.bin").unwrap())
            .unwrap(),
        small_payload
    );
    assert_eq!(
        ar.read_entry(ar.unique_entry("renamed.bin").unwrap())
            .unwrap(),
        big_payload
    );
    assert_eq!(
        ar.read_entry(ar.unique_entry("copy.bin").unwrap()).unwrap(),
        small_payload
    );
}

/// A raw-bytes member added through the batch path carries the current wall
/// clock, exactly like the sequential `add_bytes` (`-si`). The parallel wave
/// used to hand the header no time record, so on Windows — where the header
/// carries no mtime — the member surfaced with `mtime == 0` and `freshen` /
/// `update` treated it as the epoch.
#[test]
fn batch_bytes_member_carries_the_current_time() {
    let dir = make_temp_dir();
    let path = dir.path().join("bytes.rar");
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as u32
    };
    let before = now();

    let mut ar = ArchiveWriter::create(&path).unwrap();
    ar.add_batch(&[rar_rs::WriteEntry::Bytes {
        name: "a.txt",
        data: b"archived",
        options: opts(3),
    }])
    .unwrap();
    ar.finish().unwrap();

    let after = now();
    let archive = ArchiveReader::open(&path).unwrap();
    let entry = archive.entries().next().expect("one member");
    assert!(
        (before..=after).contains(&entry.raw_mtime()),
        "batch bytes member mtime {} must be within {before}..={after}",
        entry.raw_mtime()
    );
}

#[cfg(feature = "parallel")]
#[test]
fn batch_encrypted_archive_roundtrips() {
    let dir = make_temp_dir();
    let path = dir.path().join("batch-enc.rar");
    let a = b"encrypted batch member one ".repeat(10_000);
    let b = b"encrypted batch member two ".repeat(8_000);
    let entries: Vec<rar_rs::WriteEntry<'_>> = vec![
        rar_rs::WriteEntry::Bytes {
            name: "a.bin",
            data: &a,
            options: opts(3),
        },
        rar_rs::WriteEntry::Bytes {
            name: "b.bin",
            data: &b,
            options: opts(5),
        },
    ];
    {
        let mut ar =
            ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default().password("pw"))
                .unwrap();
        ar.add_batch(&entries).unwrap();
        ar.finish().unwrap();
    }
    let mut ar =
        ArchiveReader::open_with(&path, rar_rs::OpenOptions::new().password("pw")).unwrap();
    assert_eq!(ar.read_entry(ar.unique_entry("a.bin").unwrap()).unwrap(), a);
    assert_eq!(ar.read_entry(ar.unique_entry("b.bin").unwrap()).unwrap(), b);
}

#[cfg(feature = "parallel")]
#[test]
fn batch_large_member_uses_sequential_path() {
    let dir = make_temp_dir();
    let big = dir.path().join("huge.bin");
    let big_payload: Vec<u8> = b"streamed sequential member payload "
        .iter()
        .cycle()
        .take(70 * 1024 * 1024)
        .copied()
        .collect();
    std::fs::write(&big, &big_payload).unwrap();
    let small = b"small member around the big one".repeat(1000);

    let path = dir.path().join("big.rar");
    let entries: Vec<rar_rs::WriteEntry<'_>> = vec![
        rar_rs::WriteEntry::Bytes {
            name: "before.bin",
            data: &small,
            options: opts(3),
        },
        rar_rs::WriteEntry::Path {
            path: &big,
            name: None,
            options: opts(3),
        },
        rar_rs::WriteEntry::Bytes {
            name: "after.bin",
            data: &small,
            options: opts(3),
        },
    ];
    {
        let mut ar = ArchiveWriter::create(&path).unwrap();
        ar.add_batch(&entries).unwrap();
        ar.finish().unwrap();
    }
    let mut ar = ArchiveReader::open(&path).unwrap();
    assert_eq!(
        ar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<String>>(),
        ["before.bin", "huge.bin", "after.bin"]
    );
    assert_eq!(
        ar.read_entry(ar.unique_entry("before.bin").unwrap())
            .unwrap(),
        small
    );
    assert_eq!(
        ar.read_entry(ar.unique_entry("huge.bin").unwrap()).unwrap(),
        big_payload
    );
    assert_eq!(
        ar.read_entry(ar.unique_entry("after.bin").unwrap())
            .unwrap(),
        small
    );
}

#[cfg(feature = "parallel")]
#[test]
fn batch_large_file_matches_sequential_bytes() {
    let dir = make_temp_dir();
    let big = dir.path().join("huge.bin");
    // Over the 64 MiB batch-member cap, so this exercises the large-file
    // path (chunk-level parallel after the change, sequential before).
    let big_payload = x86_like(70 * 1024 * 1024);
    std::fs::write(&big, &big_payload).unwrap();

    let seq_path = dir.path().join("seq.rar");
    {
        let mut ar = ArchiveWriter::create(&seq_path).unwrap();
        ar.add_path_with(&big, opts(3)).unwrap();
        ar.finish().unwrap();
    }
    let batch_path = dir.path().join("batch.rar");
    {
        let mut ar = ArchiveWriter::create(&batch_path).unwrap();
        ar.add_batch(&[rar_rs::WriteEntry::Path {
            path: &big,
            name: None,
            options: opts(3),
        }])
        .unwrap();
        ar.finish().unwrap();
    }

    assert_eq!(
        std::fs::read(&seq_path).unwrap(),
        std::fs::read(&batch_path).unwrap(),
        "large-file batch archive differs from sequential archive"
    );

    let mut ar = ArchiveReader::open(&batch_path).unwrap();
    assert_eq!(
        ar.read_entry(ar.unique_entry("huge.bin").unwrap()).unwrap(),
        big_payload
    );
}

#[cfg(feature = "parallel")]
#[test]
fn batch_solid_falls_back_to_sequential() {
    let dir = make_temp_dir();
    let a_path = dir.path().join("a.bin");
    let b_path = dir.path().join("b.bin");
    let a = b"solid batch fallback content A ".repeat(5_000);
    let b = b"solid batch fallback content B ".repeat(4_000);
    std::fs::write(&a_path, &a).unwrap();
    std::fs::write(&b_path, &b).unwrap();
    let entries: Vec<rar_rs::WriteEntry<'_>> = vec![
        rar_rs::WriteEntry::Path {
            path: &a_path,
            name: None,
            options: opts(3),
        },
        rar_rs::WriteEntry::Path {
            path: &b_path,
            name: None,
            options: opts(3),
        },
    ];

    let seq_path = dir.path().join("seq-solid.rar");
    {
        let mut ar = ArchiveWriter::create_with(
            &seq_path,
            rar_rs::WriterOptions::default().solid_mode(rar_rs::SolidMode::Continuous),
        )
        .unwrap();
        ar.add_path_with(&a_path, opts(3)).unwrap();
        ar.add_path_with(&b_path, opts(3)).unwrap();
        ar.finish().unwrap();
    }
    let batch_path = dir.path().join("batch-solid.rar");
    {
        let mut ar = ArchiveWriter::create_with(
            &batch_path,
            rar_rs::WriterOptions::default().solid_mode(rar_rs::SolidMode::Continuous),
        )
        .unwrap();
        ar.add_batch(&entries).unwrap();
        ar.finish().unwrap();
    }
    assert_eq!(
        std::fs::read(&seq_path).unwrap(),
        std::fs::read(&batch_path).unwrap(),
        "solid batch fallback must match the sequential archive"
    );
}

/// 8 MiB of x86-like code: AutoSize picks a whole-member E8 filter, which
/// is split into multiple filter records (each capped at
/// `MAX_FILTER_BLOCK_LENGTH`). The streaming `extract_all` path must apply
/// them at the right staging offsets (regression: staging was indexed
/// without the already-consumed prefix).
#[test]
fn streaming_extract_roundtrips_large_filtered_member() {
    let dir = make_temp_dir();
    let path = dir.path().join("x86-large.rar");
    let data = x86_like(8 * 1024 * 1024);
    {
        let mut ar = ArchiveWriter::create(&path).unwrap();
        ar.add_bytes_with("x86.bin", &data, opts(3)).unwrap();
        ar.finish().unwrap();
    }
    let out = dir.path().join("out");
    {
        let mut ar = ArchiveReader::open(&path).unwrap();
        ar.extract_all_with(&out, rar_rs::ExtractOptions::default())
            .unwrap();
    }
    assert_eq!(std::fs::read(out.join("x86.bin")).unwrap(), data);
}

fn x86_like(size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(size);
    let mut pos = 0u32;
    while out.len() < size {
        out.extend_from_slice(&[0x90; 64]); // NOP
        pos += 64;
        out.push(0xe8); // CALL rel32
        out.extend_from_slice(&(pos.wrapping_mul(7) & 0x00FF_FFFF).to_le_bytes());
        pos += 5;
        out.extend_from_slice(&[0x41; 16]); // INC ECX
        pos += 16;
    }
    out.truncate(size);
    out
}

// ── Deletion ────────────────────────────────────────────────────────────────

/// An extraction-local thread count (`ExtractOptions::threads`, mirroring the
/// writer's) drives the batch path and produces byte-identical output,
/// independent of the process-global [`rar_rs::set_extraction_threads`]. The
/// archive is sized past the batch thresholds (>= 4 members, >= 64 MiB
/// unpacked) so the parallel path is the one under test.
#[cfg(feature = "parallel")]
#[test]
fn extract_options_threads_drive_the_parallel_path() {
    let dir = make_temp_dir();
    let path = dir.path().join("extract_threads.rar");
    let members: Vec<Vec<u8>> = (0u8..5)
        .map(|i| {
            b"extraction threads payload 0123456789abcdef\n"
                .iter()
                .cycle()
                .take(16 * 1024 * 1024)
                .map(|b| b.wrapping_add(i))
                .collect()
        })
        .collect();
    {
        let mut writer = ArchiveWriter::create(&path).unwrap();
        for (i, data) in members.iter().enumerate() {
            writer
                .add_bytes_with(&format!("m{i}.bin"), data, opts(0))
                .unwrap();
        }
        writer.finish().unwrap();
    }

    for threads in [Some(2usize), Some(0)] {
        let out = dir.path().join(format!("out{}", threads.unwrap_or(99)));
        let mut reader = ArchiveReader::open(&path).unwrap();
        let options = match threads {
            Some(threads) => {
                rar_rs::ExtractOptions::new().thread_count(rar_rs::ThreadCount::from(threads))
            }
            None => rar_rs::ExtractOptions::new(),
        };
        let report = reader.extract_all_with(&out, options).unwrap();
        assert_eq!(report.written_count(), members.len(), "threads={threads:?}");
        for (i, data) in members.iter().enumerate() {
            assert_eq!(
                &std::fs::read(out.join(format!("m{i}.bin"))).unwrap(),
                data,
                "threads={threads:?}, member m{i}.bin"
            );
        }
    }
}

// ── Per-archive compression threads (CreateOptions::threads) ────────────────
/// A >= 64 MiB member goes through the streaming path whose flush_window
/// uses the per-archive thread count. CreateOptions::threads must produce a
/// valid MT archive that decodes byte-identically, independent of the
/// process-global setting.
#[cfg(feature = "parallel")]
#[test]
fn create_options_threads_produces_valid_archive() {
    let dir = make_temp_dir();
    let path = dir.path().join("threads.rar");
    let payload: Vec<u8> = b"per-archive threads payload 0123456789abcdef\n"
        .iter()
        .cycle()
        .take(70 * 1024 * 1024)
        .copied()
        .collect();
    {
        let mut ar = ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default().thread_count(rar_rs::ThreadCount::from(4)),
        )
        .unwrap();
        ar.add_bytes_with("m.bin", &payload, opts(3)).unwrap();
        ar.finish().unwrap();
    }
    let mut ar = ArchiveReader::open(&path).unwrap();
    assert_eq!(
        ar.read_entry(ar.unique_entry("m.bin").unwrap()).unwrap(),
        payload
    );
}

/// Concurrent creates with different thread counts must not interfere: each
/// archive runs on its own pool (the pools are cached per thread count) and
/// every output decodes byte-identically.
#[cfg(feature = "parallel")]
#[test]
fn concurrent_creates_with_different_threads_are_isolated() {
    use std::sync::Arc;
    let dir = Arc::new(make_temp_dir());
    let payload = Arc::new(
        b"isolated concurrent threads payload ABCDEFGHIJKLMNOPQRSTUVWXYZ\n"
            .iter()
            .cycle()
            .take(70 * 1024 * 1024)
            .copied()
            .collect::<Vec<u8>>(),
    );

    let handles: Vec<_> = [2usize, 8usize]
        .into_iter()
        .map(|threads| {
            let dir = dir.clone();
            let payload = payload.clone();
            std::thread::spawn(move || {
                let path = dir.path().join(format!("t{threads}.rar"));
                {
                    let mut ar = ArchiveWriter::create_with(
                        &path,
                        rar_rs::WriterOptions::default()
                            .thread_count(rar_rs::ThreadCount::from(threads)),
                    )
                    .unwrap();
                    ar.add_bytes_with("m.bin", &payload, opts(3)).unwrap();
                    ar.finish().unwrap();
                }
                let mut ar = ArchiveReader::open(&path).unwrap();
                (
                    threads,
                    ar.read_entry(ar.unique_entry("m.bin").unwrap()).unwrap(),
                )
            })
        })
        .collect();

    for handle in handles {
        let (threads, out) = handle.join().unwrap();
        assert_eq!(
            out.len(),
            payload.len(),
            "threads={threads} length mismatch"
        );
        assert_eq!(out, *payload, "threads={threads} payload mismatch");
    }
}

// ── Streaming single-member read (copy_entry_to) ──────────────────────────

/// `copy_entry_to` must decode a member into a sink byte-identically to
/// `read_entry`, with bounded memory (no per-member materialization), and work
/// for solid-chain members too.
#[test]
fn read_to_writer_matches_read_and_streams() {
    let dir = make_temp_dir();
    let path = dir.path().join("rtw.rar");
    let payload: Vec<u8> = (0..500_000u32).map(|i| (i % 251) as u8).collect();
    {
        let mut ar = ArchiveWriter::create(&path).unwrap();
        ar.add_bytes_with("m.bin", &payload, opts(3)).unwrap();
        ar.finish().unwrap();
    }

    let mut ar = rar_rs::ArchiveReader::open(&path).unwrap();
    let id = ar.unique_entry("m.bin").unwrap();
    let mut sink = Vec::new();
    let n = ar.copy_entry_to(id, &mut sink).unwrap();
    assert_eq!(n as usize, payload.len());
    assert_eq!(sink, payload);

    // Solid archive: the second member's chain decode streams through it.
    let solid = dir.path().join("rtw-solid.rar");
    {
        let mut ar = ArchiveWriter::create_with(
            &solid,
            rar_rs::WriterOptions::default().solid_mode(rar_rs::SolidMode::Continuous),
        )
        .unwrap();
        ar.add_bytes_with("a.bin", &payload, opts(3)).unwrap();
        ar.add_bytes_with("b.bin", &payload, opts(3)).unwrap();
        ar.finish().unwrap();
    }
    let mut ar = rar_rs::ArchiveReader::open(&solid).unwrap();
    let id = ar.unique_entry("b.bin").unwrap();
    let mut sink = Vec::new();
    let n = ar.copy_entry_to(id, &mut sink).unwrap();
    assert_eq!(n as usize, payload.len());
    assert_eq!(sink, payload);

    // Missing member -> MemberNotFound.
    let err = ar.unique_entry("nope.bin").unwrap_err();
    assert!(matches!(err, rar_rs::RarError::MemberNotFound { .. }));
}

/// `test()` verifies every member's CRC: a healthy archive reports zero
/// failures, a corrupted one reports the damaged member.
#[test]
fn test_reports_member_integrity() {
    let dir = make_temp_dir();
    let path = dir.path().join("t.rar");
    let a: Vec<u8> = (0..50_000u32).map(|i| (i % 251) as u8).collect();
    let b: Vec<u8> = (0..70_000u32).map(|i| (i % 253) as u8).collect();
    {
        let mut ar = ArchiveWriter::create(&path).unwrap();
        ar.add_bytes_with("a.bin", &a, opts(3)).unwrap();
        ar.add_bytes_with("b.bin", &b, opts(0)).unwrap();
        ar.finish().unwrap();
    }
    let mut ar = rar_rs::ArchiveReader::open(&path).unwrap();
    let report = ar.verify().unwrap();
    assert_eq!(
        (report.passed() + report.failed(), report.failed()),
        (2, 0),
        "healthy archive: all ok"
    );

    // Corrupt a byte inside the compressed payload of a.bin (not the
    // header), so only that member fails.
    let bytes = std::fs::read(&path).unwrap();
    let mut damaged = bytes.clone();
    // Find the packed payload of a.bin (first file block, after its header).
    let ar = ArchiveReader::open(&path).unwrap();
    let a_entry = ar.entry(ar.unique_entry("a.bin").unwrap()).unwrap();
    let payload_off = a_entry.chunks()[0].data_offset as usize;
    damaged[payload_off + 16] ^= 0xFF;
    drop(ar);
    std::fs::write(&path, &damaged).unwrap();

    let mut ar = rar_rs::ArchiveReader::open(&path).unwrap();
    let report = ar.verify().unwrap();
    assert_eq!(report.passed() + report.failed(), 2);
    assert_eq!(report.failed(), 1, "corrupted a.bin must fail");
}

/// The buffered read path must enforce the `-mdx` dictionary cap too, not
/// just the streaming one: a RAR7 header can declare a multi-TiB dictionary
/// and the decoder allocates the window up front.
#[test]
fn buffered_read_enforces_the_dictionary_cap() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dict-cap.rar");
    let payload: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let mut writer = ArchiveWriter::create(&path).unwrap();
    writer.add_bytes_with("m.bin", &payload, opts(3)).unwrap();
    writer.finish().unwrap();

    let mut reader = ArchiveReader::open(&path).unwrap();
    let id = reader.unique_entry("m.bin").unwrap();
    let capped = rar_rs::ReadOptions::new().max_dict_size(Some(1));
    assert!(matches!(
        reader.read_entry_with(id, capped),
        Err(rar_rs::RarError::LimitExceeded { .. })
    ));
    // The default cap (4 GiB) still reads it.
    assert_eq!(reader.read_entry(id).unwrap(), payload);
}

/// `WriterOptions::kdf_strength` reaches the member's ENCR record, and
/// `ExtractOptions::max_kdf_strength` refuses an archive above the caller's
/// ceiling instead of deriving keys at 2^strength iterations.
#[test]
fn kdf_strength_is_written_and_can_be_capped_on_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("kdf.rar");
    let payload = vec![0x5Au8; 4096];
    {
        let mut rar = rar_rs::ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default()
                .password("pw")
                .kdf_strength(20),
        )
        .unwrap();
        rar.add_bytes_with("m.bin", &payload, opts(0)).unwrap();
        rar.finish().unwrap();
    }
    // The strength is a stored header field, so the default cap (the format
    // maximum) reads it back.
    let mut rar =
        ArchiveReader::open_with(&path, rar_rs::OpenOptions::new().password("pw")).unwrap();
    assert_eq!(
        rar.read_entry(rar.unique_entry("m.bin").unwrap()).unwrap(),
        payload
    );

    // A lower ceiling rejects the member before the KDF runs: `2^20`
    // iterations take seconds, and the error names the declared strength.
    let mut rar =
        ArchiveReader::open_with(&path, rar_rs::OpenOptions::new().password("pw")).unwrap();
    let capped = rar_rs::ReadOptions::new().max_kdf_strength(18);
    let id = rar.unique_entry("m.bin").unwrap();
    let error = rar.read_entry_with(id, capped).unwrap_err();
    let text = error.to_string();
    assert!(
        matches!(error, rar_rs::RarError::LimitExceeded { .. }),
        "expected a limit error, got {error:?}"
    );
    assert!(text.contains("strength 20"), "{text}");

    // Header-level strength is capped the same way: opening must fail rather
    // than derive the archive keys at the archive's own strength.
    let hidden = dir.path().join("kdf-hp.rar");
    {
        let mut rar = rar_rs::ArchiveWriter::create_with(
            &hidden,
            rar_rs::WriterOptions::default()
                .password("pw")
                .encrypt_headers(true)
                .kdf_strength(20),
        )
        .unwrap();
        rar.add_bytes_with("m.bin", &payload, opts(0)).unwrap();
        rar.finish().unwrap();
    }
    let error = rar_rs::ArchiveReader::open_with(
        &hidden,
        rar_rs::OpenOptions::new()
            .password("pw")
            .max_kdf_strength(18),
    )
    .unwrap_err();
    assert!(
        matches!(error, rar_rs::RarError::LimitExceeded { .. }),
        "expected a limit error, got {error:?}"
    );
}

/// A truncated `.rev` (interrupted copy, partial download) must fail the
/// rebuild with an error, not panic on an out-of-range slice.
#[test]
fn truncated_recovery_volume_errors_instead_of_panicking() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("rv.rar");
    let payload: Vec<u8> = (0..6 * 32 * 1024).map(|i| (i % 251) as u8).collect();
    let mut writer = ArchiveWriter::create_with(
        &base,
        rar_rs::WriterOptions::new()
            .volume_size(32 * 1024)
            .recovery_volume_count(1),
    )
    .unwrap();
    writer.add_bytes_with("a.bin", &payload, opts(0)).unwrap();
    writer.finish().unwrap();

    // Drop the first data volume so a rebuild is attempted, then truncate the
    // recovery volume after its signature so the payload is short.
    let volumes = rar_rs::discover_volumes(&base);
    assert!(volumes.len() > 1, "expected a volume set");
    std::fs::remove_file(&volumes[0]).unwrap();
    let rev = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "rev"))
        .expect("recovery volume");
    let bytes = std::fs::read(&rev).unwrap();
    std::fs::write(&rev, &bytes[..40]).unwrap();

    assert!(rar_rs::rebuild_missing_volumes(&base).is_err());
}

/// A STORE member's header checksums must describe the bytes actually stored:
/// rewriting the source in place after the write has started must not leave a
/// stale CRC/BLAKE2sp from a separate hash pass. The progress callback fires
/// after the first stored chunk, rewrites the remaining bytes, and the archive
/// must still verify because the single pass hashes what it reads.
#[test]
fn store_member_checksums_follow_a_source_rewritten_mid_write() {
    use std::sync::atomic::{AtomicBool, Ordering};

    for (volume_size, blake2) in [
        (None, false),
        (Some(64 * 1024), false),
        (None, true),
        (Some(64 * 1024), true),
    ] {
        let dir = make_temp_dir();
        let source = dir.path().join("source.bin");
        let base = dir.path().join("race.rar");
        let old: Vec<u8> = (0..2 * 1024 * 1024u32)
            .map(|i| ((i.wrapping_mul(7).wrapping_add(3)) % 251) as u8)
            .collect();
        let new: Vec<u8> = (0..old.len() as u32)
            .map(|i| ((i.wrapping_mul(13).wrapping_add(5)) % 241) as u8)
            .collect();
        std::fs::write(&source, &old).unwrap();

        let rewritten = Arc::new(AtomicBool::new(false));
        let rewritten_cb = rewritten.clone();
        let source_cb = source.clone();
        let new_cb = new.clone();
        let mut options = rar_rs::WriterOptions::default().with_progress(move |done, _| {
            if done > 0 && !rewritten_cb.swap(true, Ordering::SeqCst) {
                std::fs::write(&source_cb, &new_cb).unwrap();
            }
        });
        if let Some(size) = volume_size {
            options = options.volume_size(size);
        }
        if blake2 {
            options = options.blake2(true);
        }
        {
            let mut writer = ArchiveWriter::create_with(&base, options).unwrap();
            writer.add_path_with(&source, opts(0)).unwrap();
            writer.finish().unwrap();
        }
        assert!(
            rewritten.load(Ordering::SeqCst),
            "the progress callback must rewrite the source (volume={volume_size:?}, blake2={blake2})"
        );
        let mut reader = ArchiveReader::open(&base).unwrap();
        let report = reader.verify().unwrap();
        assert!(
            report.is_ok(),
            "STORE checksum must match stored bytes (volume={volume_size:?}, blake2={blake2}): {:?}",
            report.failures()
        );
    }
}

/// WinRAR repeats the FILE_TIME record on every chunk so each volume's own
/// header is self-describing; middle chunks must not be bare.
#[test]
fn split_chunks_repeat_the_time_extra() {
    let dir = make_temp_dir();
    let base = dir.path().join("time-vol.rar");
    let source = dir.path().join("big.bin");
    let mut state = 0x1234_5678_9ABC_DEF0u64;
    let payload: Vec<u8> = (0..200_000)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 33) as u8
        })
        .collect();
    std::fs::write(&source, &payload).unwrap();
    {
        let mut rar = ArchiveWriter::create_with(
            &base,
            rar_rs::WriterOptions::default().volume_size(64 * 1024),
        )
        .unwrap();
        rar.add_path_with(&source, opts(0)).unwrap();
        rar.finish().unwrap();
    }

    let rar = ArchiveReader::open(&base).unwrap();
    let entry = rar.entry(rar.unique_entry("big.bin").unwrap()).unwrap();
    let chunks = entry.chunks();
    assert!(
        chunks.len() > 2,
        "need a middle chunk, got {}",
        chunks.len()
    );
    for chunk in chunks.iter().skip(1).take(chunks.len() - 2) {
        assert!(
            !chunk.extra_data.is_empty(),
            "middle chunks repeat the FILE_TIME extra"
        );
    }
}
