//! Regression test for the multi-volume size budget: every volume file
//! must be at most the configured `volume_size`.
//!
//! The split loop used to size chunks with a mid-chunk header estimate
//! (which omits the final chunk's BLAKE2sp hash / OWNER extra records)
//! while the final chunk was written with the full extra area, so a chunk
//! that turned out to be final could overflow the volume.

use rar_rs::{ArchiveWriter, CompressionLevel, EntryWriteOptions, WriterOptions};

fn pseudo_random(n: usize, seed: u64) -> Vec<u8> {
    let mut state = seed
        .wrapping_mul(0x2545_F491_4F6C_DD1D)
        .wrapping_add(0x9E37_79B9);
    (0..n)
        .map(|_| {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as u8
        })
        .collect()
}

fn assert_volumes_within_budget(path: &std::path::Path, volume_size: u64, context: &str) {
    let volumes = rar_rs::discover_volumes(path);
    assert!(volumes.len() >= 2, "{context}: expected a split archive");
    for volume in &volumes {
        let actual = std::fs::metadata(volume).expect("volume metadata").len();
        assert!(
            actual <= volume_size,
            "{context}: {} is {actual} bytes (limit {volume_size})",
            volume.display()
        );
    }
}

/// STORE members around the boundary where the final chunk's BLAKE2sp
/// record used to push the second volume over 4096 bytes.
#[test]
fn blake2_multivolume_volumes_stay_within_budget() {
    let volume_size = 4096u64;
    for len in 8000usize..=8100 {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("budget.rar");
        let data = pseudo_random(len, 0xB1A2);
        {
            let mut rar = ArchiveWriter::create_with(
                &path,
                WriterOptions::default()
                    .volume_size(volume_size)
                    .blake2(true),
            )
            .expect("create archive");
            let opts = EntryWriteOptions::new()
                .compression_level(CompressionLevel::try_from(0u8).unwrap());
            rar.add_bytes_with("payload.bin", &data, opts)
                .expect("add member");
            rar.finish().expect("close archive");
        }
        assert_volumes_within_budget(&path, volume_size, &format!("blake2 len {len}"));
    }
}

/// A distance past 2 MiB needs a fourth vint byte. A pending QO entry
/// right at an AES block boundary then needs another 16 bytes on disk.
#[test]
fn encrypted_catalog_reserves_the_full_distance_to_a_split_header() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input");
    let size = 4 * 1024 * 1024;
    std::fs::File::create(&input)
        .unwrap()
        .set_len(size + 500)
        .unwrap();
    for rr in [false, true] {
        let path = dir
            .path()
            .join(if rr { "recovery.rar" } else { "normal.rar" });
        let mut options = WriterOptions::new()
            .volume_size(size)
            .blake2(true)
            .quick_open(true)
            .password("abc")
            .encrypt_headers(true);
        if rr {
            options = options.recovery_percent(3);
        }
        let mut writer = ArchiveWriter::create_with(&path, options).unwrap();
        writer
            .add_path_as_with(
                &input,
                "payload.bin",
                EntryWriteOptions::new().compression_level(CompressionLevel::STORE),
            )
            .unwrap();
        writer.finish().unwrap();
        assert_volumes_within_budget(&path, size, "wide encrypted QO offset");
    }
}

/// At a 3 KiB RR prefix, the actual encrypted QO can be slightly shorter
/// than its estimate, leaving three data shards rather than four. The
/// corresponding parity row is larger, not smaller.
#[test]
fn encrypted_catalog_and_recovery_fit_across_a_shard_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("set.rar");
    let input = dir.path().join("keep");
    let folder = dir.path().join("folder000");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(&input, [42; 12_800]).unwrap();
    let mut writer = ArchiveWriter::create_with(
        &path,
        WriterOptions::new()
            .volume_size(4096)
            .password("abc")
            .encrypt_headers(true)
            .quick_open(true)
            .recovery_percent(3),
    )
    .unwrap();
    let stored =
        EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0u8).unwrap());
    writer.add_path_as_with(input, "keep", stored).unwrap();
    writer.add_directory_as(folder, "folder000").unwrap();
    writer.finish().unwrap();
    assert_volumes_within_budget(&path, 4096, "encrypted QO + RR");
}

/// The same budget with member encryption: the final chunk also switches
/// from the flag-stripped encryption record to the full one.
#[test]
fn encrypted_blake2_multivolume_volumes_stay_within_budget() {
    let volume_size = 4096u64;
    for len in 8000usize..=8100 {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("budget-enc.rar");
        let data = pseudo_random(len, 0xE9C0);
        {
            let mut rar = ArchiveWriter::create_with(
                &path,
                WriterOptions::default()
                    .volume_size(volume_size)
                    .blake2(true)
                    .password("secret"),
            )
            .expect("create archive");
            let opts = EntryWriteOptions::new()
                .compression_level(CompressionLevel::try_from(0u8).unwrap());
            rar.add_bytes_with("payload.bin", &data, opts)
                .expect("add member");
            rar.finish().expect("close archive");
        }
        assert_volumes_within_budget(&path, volume_size, &format!("encrypted len {len}"));
    }
}
