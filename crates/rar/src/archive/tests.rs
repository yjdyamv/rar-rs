mod verification;

use super::*;
use crate::error::{RarError, RarResult};
use crate::format::rar5::{BLOCK_TYPE_END_ARCHIVE, BLOCK_TYPE_SERVICE_HEADER};
use crate::format::rar5::{BLOCK_TYPE_FILE_HEADER, RAR5_SIGNATURE};
use crate::fs::safe_path::sanitize_archive_path;
use std::fs::File;
use std::io::Seek;
use std::path::{Path, PathBuf};

fn assert_invalid_option(result: RarResult<RarArchive>) {
    match result {
        Err(RarError::InvalidOption(_)) => {}
        Err(error) => panic!("expected InvalidOption, got {error}"),
        Ok(_) => panic!("expected invalid options to be rejected"),
    }
}

#[test]
fn create_options_reject_invalid_dictionary_values() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid.rar");

    assert_invalid_option(RarArchive::create_with_options(
        &path,
        crate::options::CreateOptions {
            dict_size_log: Some(16),
            ..Default::default()
        },
    ));
    assert_invalid_option(RarArchive::create_with_options(
        &path,
        crate::options::CreateOptions {
            dict_size_log: Some(1),
            dict_size_bytes: Some(1024 * 1024),
            ..Default::default()
        },
    ));
    for bytes in [1, crate::options::MAX_RAR7_DICTIONARY_BYTES + 1] {
        assert_invalid_option(RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                dict_size_bytes: Some(bytes),
                ..Default::default()
            },
        ));
    }
}

#[test]
fn create_options_reject_the_same_combinations_as_the_typed_builder() {
    // The plain struct used to silently drop or clamp these; it now shares
    // the typed builder's rule set (see `options::validate_combinations`).
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid-combo.rar");
    for options in [
        crate::options::CreateOptions {
            recovery_volumes: crate::options::RecoveryVolumesChoice::Count(1),
            ..Default::default()
        },
        crate::options::CreateOptions {
            encrypt_headers: true,
            ..Default::default()
        },
        crate::options::CreateOptions {
            volume_size: Some(0),
            ..Default::default()
        },
    ] {
        assert_invalid_option(RarArchive::create_with_options(&path, options));
    }
}

#[test]
fn archive_local_zero_threads_use_automatic_sizing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auto-threads.rar");
    let mut archive = RarArchive::create_with_options(
        &path,
        crate::options::CreateOptions {
            threads: Some(0),
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(archive.write_ctx().compression.threads, Some(0));
    #[cfg(feature = "parallel")]
    assert_eq!(
        archive.effective_threads(),
        crate::parallel::pool_threads(4)
    );
    archive.close().unwrap();
}

#[test]
fn write_only_setters_return_errors_in_read_mode() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.rar");
    let mut archive = RarArchive::create_with_options(&path, Default::default()).unwrap();
    archive.set_compression_threads(Some(2)).unwrap();
    archive.set_dictionary(Some(3), None).unwrap();
    archive.add_bytes("a.txt", b"a", 0).unwrap();
    archive.close().unwrap();

    let mut archive = RarArchive::open(&path).unwrap();
    assert!(matches!(
        archive.set_compression_threads(Some(2)),
        Err(RarError::InvalidState(_))
    ));
    assert!(matches!(
        archive.set_dictionary(Some(3), None),
        Err(RarError::InvalidState(_))
    ));
}

#[test]
fn setters_reject_invalid_values_without_mutating_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid-setter.rar");
    let mut archive = RarArchive::create_with_options(&path, Default::default()).unwrap();

    archive.set_compression_threads(Some(0)).unwrap();
    assert!(matches!(
        archive.set_dictionary(Some(16), None),
        Err(RarError::InvalidOption(_))
    ));
    assert_eq!(archive.write_ctx().compression.threads, Some(0));
    assert_eq!(archive.write_ctx().compression.dict_size_log, None);
}

#[test]
fn encrypted_store_roundtrip() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let path = tmp.path().with_extension("rar");
    let data = b"Hello, encrypted world!";
    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                password: Some("secret".into()),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("test.txt", data, 0).unwrap();
        ar.close().unwrap();
    }
    {
        let mut ar = RarArchive::open_with_password(&path, "secret").unwrap();
        assert_eq!(
            ar.read_with_options("test.txt", Default::default())
                .unwrap(),
            data
        );
    }
    std::fs::remove_file(&path).ok();
}

#[test]
fn encrypted_compressed_roundtrip() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let path = tmp.path().with_extension("rar");
    let data = b"Compress me! ".repeat(200);
    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                password: Some("pw".into()),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("test.txt", &data, 3).unwrap();
        ar.close().unwrap();
    }
    {
        let mut ar = RarArchive::open_with_password(&path, "pw").unwrap();
        assert_eq!(
            ar.read_with_options("test.txt", Default::default())
                .unwrap(),
            data
        );
    }
    std::fs::remove_file(&path).ok();
}

#[test]
fn encrypted_wrong_password_fails() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let path = tmp.path().with_extension("rar");
    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                password: Some("right".into()),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("test.txt", b"data", 0).unwrap();
        ar.close().unwrap();
    }
    {
        let mut ar = RarArchive::open_with_password(&path, "wrong").unwrap();
        assert!(
            ar.read_with_options("test.txt", Default::default())
                .is_err()
        );
    }
    std::fs::remove_file(&path).ok();
}

#[test]
fn encrypted_multiple_files() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let path = tmp.path().with_extension("rar");
    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                password: Some("multi".into()),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("a.txt", b"First", 0).unwrap();
        ar.add_bytes("b.txt", &b"Second ".repeat(50), 3).unwrap();
        ar.add_bytes("c.bin", &(0..=255u8).collect::<Vec<_>>(), 0)
            .unwrap();
        ar.close().unwrap();
    }
    {
        let mut ar = RarArchive::open_with_password(&path, "multi").unwrap();
        assert_eq!(
            ar.read_with_options("a.txt", Default::default()).unwrap(),
            b"First"
        );
        assert_eq!(
            ar.read_with_options("b.txt", Default::default()).unwrap(),
            b"Second ".repeat(50)
        );
        assert_eq!(
            ar.read_with_options("c.bin", Default::default()).unwrap(),
            (0..=255u8).collect::<Vec<_>>()
        );
    }
    std::fs::remove_file(&path).ok();
}

#[test]
fn solid_chain_lookup_is_linear_and_seeks_replay_the_right_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cursor.rar");
    let mut writer = RarArchive::create_with_options(
        &path,
        crate::options::CreateOptions {
            solid: crate::options::compression::SolidMode::Continuous,
            dict_size_log: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    const COUNT: usize = 96;
    let data = |i| format!("abcdef{i:03}").repeat(90).into_bytes();
    for i in 0..COUNT {
        writer.add_bytes(&format!("file-{i}"), &data(i), 1).unwrap();
    }
    writer.close().unwrap();
    let mut reader = crate::ArchiveReader::open(&path).unwrap();
    let ids: Vec<_> = reader.entries().map(|e| e.id()).collect();
    assert!(reader.entries().skip(1).all(|e| e.metadata().comp_solid()));
    assert!(reader.verify().unwrap().is_ok());
    let visits = reader.archive.read_ctx().solid_lookup_visits;
    assert_eq!(visits, 2 * COUNT - 1);
    for i in [11, 13, 13, 0, 83, 2, 3, 95] {
        assert_eq!(reader.read_entry(ids[i]).unwrap(), data(i));
    }
}

#[test]
fn solid_cursor_skips_directories_but_not_a_reset_in_a_forward_gap() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("reset.rar");
    let mut writer = RarArchive::create_with_options(
        &path,
        crate::options::CreateOptions {
            solid: crate::options::compression::SolidMode::PerExtension,
            dict_size_log: Some(1),
            ..Default::default()
        },
    )
    .unwrap();
    let data = |i| format!("reset-{i}-").repeat(1024).into_bytes();
    for (i, name) in ["one.a", "two.a", "one.b", "two.b"].iter().enumerate() {
        writer.add_bytes(name, &data(i), 1).unwrap();
    }
    writer.add_directory(dir.path(), "dir").unwrap();
    writer.close().unwrap();
    let mut reader = crate::ArchiveReader::open(&path).unwrap();
    // Our writer starts a fresh chain after a directory; other writers
    // may interleave a directory without resetting the compressed stream.
    let mut entries = reader.archive.entries.to_vec();
    entries[1..].rotate_right(1);
    reader
        .archive
        .entries
        .replace_entries_preserving_ids(entries);
    let ids: Vec<_> = reader.entries().map(|e| e.id()).collect();
    for (index, n, head) in [(0, 0, 0), (2, 1, 0), (4, 3, 3), (3, 2, 3), (2, 1, 0)] {
        assert_eq!(reader.read_entry(ids[index]).unwrap(), data(n));
        let cursor = reader.archive.read_ctx().solid_cursor.as_ref().unwrap();
        assert_eq!((cursor.first, cursor.through), (head, index));
    }
    reader.read_entry(ids[0]).unwrap();
    assert!(
        reader
            .read_entry_with(
                ids[2],
                crate::ReadOptions::new().max_dict_size(Some(128 << 10))
            )
            .is_err()
    );
    assert!(reader.archive.read_ctx().solid_cursor.is_none());
    assert_eq!(reader.read_entry(ids[2]).unwrap(), data(1));
}

#[test]
fn store_copy_is_bounded_and_cancellable_inside_a_single_fragment() {
    struct StopAfterFirst {
        cancel: crate::hooks::CancelToken,
        written: usize,
    }
    impl std::io::Write for StopAfterFirst {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.written += buf.len();
            self.cancel.cancel();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let data = vec![0x52; 2 * 1024 * 1024 + 7];
    for encrypted in [false, true] {
        let path = dir.path().join(format!("{encrypted}.rar"));
        let mut writer = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                password: encrypted.then(|| "pw".into()),
                blake2: true,
                ..Default::default()
            },
        )
        .unwrap();
        writer.add_bytes("payload", &data, 0).unwrap();
        writer.close().unwrap();
        let mut reader = RarArchive::open_with_password(&path, "pw").unwrap();
        let mut sink = StopAfterFirst {
            cancel: Default::default(),
            written: 0,
        };
        reader.cancel = Some(sink.cancel.clone());
        let result = reader.copy_entry_to_index(0, &mut sink, &Default::default());
        assert!(
            (1..=256 * 1024).contains(&sink.written),
            "{} bytes",
            sink.written
        );
        assert!(matches!(result, Err(RarError::Cancelled)), "{result:?}");
        reader.cancel = None;
        let mut output = Vec::new();
        reader
            .copy_entry_to_index(0, &mut output, &Default::default())
            .unwrap();
        assert_eq!(output, data);
    }
}

#[test]
fn store_salvage_emits_only_available_plaintext_then_reports_truncation() {
    use crate::format::rar5::read::decode::decode_file_to;
    use crate::options::{CreateOptions, DecodeSpec};
    let dir = tempfile::tempdir().unwrap();
    let plain: Vec<u8> = (0..300_029).map(|i| (i % 251) as u8).collect();
    for encrypted in [false, true] {
        let path = dir.path().join(format!("{encrypted}.rar"));
        let mut writer = RarArchive::create_with_options(
            &path,
            CreateOptions {
                password: encrypted.then(|| "pw".into()),
                ..Default::default()
            },
        )
        .unwrap();
        writer.add_bytes("payload", &plain, 0).unwrap();
        writer.close().unwrap();
        let mut reader = RarArchive::open_with_password(&path, "pw").unwrap();
        let start = reader.entries[0].chunks[0].data_offset as usize;
        let mut bytes = std::fs::read(&path).unwrap();
        let cut = 200_013;
        bytes.truncate(start + cut);
        reader.stream = Some(Box::new(std::io::Cursor::new(bytes)));
        let mut output = Vec::new();
        let spec = DecodeSpec {
            allow_truncated: true,
            ..Default::default()
        };
        let error = decode_file_to(&mut reader, 0, &mut output, &spec, None).unwrap_err();
        assert!(error.to_string().contains("truncated"), "{error}");
        let expected = if encrypted { cut - cut % 16 } else { cut };
        assert!(
            output == plain[..expected],
            "received {} bytes",
            output.len()
        );
    }
}

#[test]
fn split_blake2_checks_the_fragment_before_decryption() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("set.part1.rar");
    let data = b"fragment content".repeat(900);
    let mut writer = RarArchive::create_with_options(
        &first,
        crate::options::CreateOptions {
            volume_size: Some(4096),
            password: Some("pw".into()),
            blake2: true,
            ..Default::default()
        },
    )
    .unwrap();
    writer.add_bytes("payload", &data, 0).unwrap();
    writer.close().unwrap();
    let mut reader = RarArchive::open_with_password(&first, "pw").unwrap();
    let chunks = &reader.entries[0].chunks;
    assert!(chunks.len() >= 3);
    assert!(chunks.iter().all(|c| c.crc32_val.is_none()));
    let middle = &chunks[1];
    let path = reader.volume_paths[middle.volume_index].clone();
    let start = middle.data_offset as usize;
    let mut disk = std::fs::read(&path).unwrap();
    let digest =
        crate::format::rar5::blake2sp::hash(&disk[start..start + middle.packed_size as usize]);
    assert!(middle.extra_data.windows(32).any(|window| window == digest));
    assert_eq!(
        reader
            .read_with_options("payload", Default::default())
            .unwrap(),
        data
    );
    drop(reader);
    disk[start] ^= 1;
    std::fs::write(path, disk).unwrap();
    let mut reader = RarArchive::open_with_password(&first, "pw").unwrap();
    let err = reader
        .read_with_options("payload", Default::default())
        .unwrap_err();
    assert!(
        matches!(err, crate::error::RarError::HashMismatch { expected, .. } if expected == digest),
        "{err}"
    );
}

#[test]
fn quick_open_budget_matches_a_full_scan_without_visiting_cached_headers() {
    use crate::format::rar5::{BLOCK_FLAG_SKIP_IF_UNKNOWN, headers};
    use crate::options::{CreateOptions, QuickOpenPolicy, RecoveryRecordChoice};

    for quick_open in [QuickOpenPolicy::Always, QuickOpenPolicy::Automatic] {
        for encrypted in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().join("budget.part1.rar");
            let limit = 16 * 1024;
            let mut ar = RarArchive::create_with_options(
                &base,
                CreateOptions {
                    quick_open,
                    volume_size: Some(limit),
                    password: encrypted.then(|| "secret".into()),
                    encrypt_headers: encrypted,
                    recovery: RecoveryRecordChoice::Percent(3),
                    ..Default::default()
                },
            )
            .unwrap();
            let mut saw_cached_header = false;
            for i in 0..48 {
                let catalog = &ar.write_ctx().locator.quick_open_entries;
                let cached = catalog
                    .iter()
                    .map(|(_, h)| 16 + h.len() as u64)
                    .sum::<u64>();
                saw_cached_header |= cached != 0;
                let visits = catalog.visits();
                for pending in [None, Some(15), Some(127), Some(128), Some(16384)] {
                    let expected = if ar.quick_open_record_wanted() {
                        let cost =
                            pending.map_or(0, |n| headers::quick_open::entry_len_upper(3, n));
                        let len = ar.on_disk_header_len(cached + cost);
                        let header = headers::build_service_block(
                            "QO",
                            &[],
                            len,
                            BLOCK_FLAG_SKIP_IF_UNKNOWN,
                        );
                        ar.on_disk_header_len(header.len() as u64) + len
                    } else {
                        0
                    };
                    assert_eq!(ar.quick_open_volume_reserve(pending), expected);
                }
                assert_eq!(catalog.visits(), visits, "budget walked cached entries");
                let len = if i % 5 == 2 { 4501 } else { 13 };
                ar.add_bytes(&format!("{i}{}", "x".repeat(i * 3)), &vec![42; len], 0)
                    .unwrap();
            }
            assert!(saw_cached_header);
            ar.close().unwrap();
            let parts = discover_volumes(&base);
            assert!(parts.len() > 2);
            for part in parts {
                assert!(part.metadata().unwrap().len() <= limit);
            }
        }
    }
}

#[test]
fn quick_open_volumes_cache_each_volume_headers_in_that_volume() {
    // WinRAR's `-qo` + `-v` layout: every volume ends with its own QO record
    // whose entries measure their distance back to the *local* copy of the
    // file header, so the catalog never reaches across a volume boundary.
    // Each entry is checked to land exactly on that header.
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("qo.part1.rar");
    let data = b"quick open volume payload ".repeat(10_000); // ~260 KiB
    {
        let mut ar = RarArchive::create_with_options(
            &base,
            crate::options::CreateOptions {
                quick_open: crate::options::QuickOpenPolicy::Always,
                volume_size: Some(32 * 1024),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("big.bin", &data, 0).unwrap();
        ar.close().unwrap();
    }

    let volumes = discover_volumes(&base);
    assert!(volumes.len() > 3, "expected a multi-volume set");
    for volume in &volumes {
        let bytes = std::fs::read(volume).unwrap();
        assert!(
            bytes.len() as u64 <= 32 * 1024,
            "{} exceeds the volume size",
            volume.display()
        );
        let mut cursor = std::io::Cursor::new(&bytes);
        cursor
            .seek(std::io::SeekFrom::Start(RAR5_SIGNATURE.len() as u64))
            .unwrap();
        let main = crate::format::rar5::headers::read_block(&mut cursor, None)
            .unwrap()
            .expect("main header");
        let ah = crate::format::rar5::headers::ArchiveHeader::from_raw(&main.raw).unwrap();
        let qo_rel = crate::format::rar5::headers::locator_quick_open_offset(&ah.extra_data)
            .unwrap_or_else(|| panic!("{} has no quick-open locator", volume.display()));
        let qo_abs = RAR5_SIGNATURE.len() as u64 + qo_rel;
        cursor.seek(std::io::SeekFrom::Start(qo_abs)).unwrap();
        let qo = crate::format::rar5::headers::read_block(&mut cursor, None)
            .unwrap()
            .expect("QO record");
        assert_eq!(
            crate::format::rar5::headers::parse_service_block_name(&qo.raw.header_data)
                .unwrap()
                .as_deref(),
            Some("QO")
        );
        let payload = &bytes[qo.data_offset as usize..(qo.data_offset + qo.raw.data_size) as usize];
        let entries =
            crate::format::rar5::headers::quick_open::decode_payload(payload, 64).unwrap();
        assert!(
            !entries.is_empty(),
            "{} has an empty catalog",
            volume.display()
        );
        for (rel, header) in entries {
            let start = usize::try_from(qo_abs - rel).expect("entry points inside the volume");
            assert_eq!(
                &bytes[start..start + header.len()],
                header.as_slice(),
                "{}: catalog entry does not point at its file header",
                volume.display()
            );
            let mut probe = std::io::Cursor::new(&bytes[start..]);
            let looked_up = crate::format::rar5::headers::read_block(&mut probe, None)
                .unwrap()
                .expect("cached header block");
            assert_eq!(looked_up.block_type, BLOCK_TYPE_FILE_HEADER);
        }
    }

    // The set still reads back whole.
    let mut ar = RarArchive::open(&volumes[0]).unwrap();
    assert_eq!(
        ar.read_with_options("big.bin", Default::default()).unwrap(),
        data
    );
}

#[test]
fn quick_open_and_recovery_records_share_the_volume_tail() {
    // The QO record precedes the inline recovery record, so the parity payload
    // protects the catalog too. Reserving the recovery record over the prefix
    // *without* the catalog under-budgets by a byte or two and the volume
    // ends up past `volume_size`.
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("qorr.part1.rar");
    let data = b"quick open recovery payload ".repeat(7_000); // ~190 KiB
    {
        let mut ar = RarArchive::create_with_options(
            &base,
            crate::options::CreateOptions {
                quick_open: crate::options::QuickOpenPolicy::Always,
                volume_size: Some(32 * 1024),
                recovery: crate::options::RecoveryRecordChoice::Percent(5),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("big.bin", &data, 0).unwrap();
        ar.close().unwrap();
    }

    let volumes = discover_volumes(&base);
    assert!(volumes.len() > 3, "expected a multi-volume set");
    for volume in &volumes {
        let len = std::fs::metadata(volume).unwrap().len();
        assert!(
            len <= 32 * 1024,
            "{} is {len} bytes, past the volume size",
            volume.display()
        );
    }

    let mut ar = RarArchive::open(&volumes[0]).unwrap();
    assert_eq!(
        ar.read_with_options("big.bin", Default::default()).unwrap(),
        data
    );
}

#[test]
fn recovery_volume_count_follows_the_request() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("vol.part1.rar");
    let data = b"volume recovery payload ".repeat(4000); // ~100 KiB
    {
        // Ask for 10 .rev files over an archive that only splits into 3
        // volumes. WinRAR writes ten of them and so do we: the caller asked for
        // ten, and `.rev` volumes beyond the data-volume count are what a
        // request past the end of the set means. The count used to be capped at
        // the data-volume count here.
        let mut ar = RarArchive::create_with_options(
            &base,
            crate::options::CreateOptions {
                volume_size: Some(32768),
                recovery_volumes: crate::options::RecoveryVolumesChoice::Count(10),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("big.bin", &data, 0).unwrap();
        ar.close().unwrap();
    }
    let revs: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| {
            let p = e.unwrap().path();
            (p.extension().is_some_and(|e| e == "rev")).then_some(p)
        })
        .collect();
    let volumes: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| {
            let p = e.unwrap().path();
            (p.extension().is_some_and(|e| e == "rar")).then_some(p)
        })
        .collect();
    assert_eq!(volumes.len(), 3, "expected 3 data volumes");
    assert_eq!(
        revs.len(),
        10,
        "the requested recovery volume count must be written as asked"
    );
    std::fs::remove_dir_all(dir.path()).ok();
}

#[test]
fn recovery_volume_exact_count_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("vol.part1.rar");
    let data = b"volume recovery payload ".repeat(4000);
    {
        let mut ar = RarArchive::create_with_options(
            &base,
            crate::options::CreateOptions {
                volume_size: Some(32768),
                recovery_volumes: crate::options::RecoveryVolumesChoice::Count(2),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("big.bin", &data, 0).unwrap();
        ar.close().unwrap();
    }
    let revs: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| {
            let p = e.unwrap().path();
            (p.extension().is_some_and(|e| e == "rev")).then_some(p)
        })
        .collect();
    assert_eq!(revs.len(), 2, "expected exactly 2 .rev files");
    std::fs::remove_dir_all(dir.path()).ok();
}

#[test]
fn inline_recovery_records_cover_every_volume_of_a_set() {
    // `-rr` with `-v` (WinRAR's shape): every data volume carries its own
    // inline record, sized from that volume's own prefix, and `.rev` recovery
    // volumes coexist with them.
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("pv.part1.rar");
    let data = b"per-volume recovery payload ".repeat(4000); // ~120 KiB
    {
        let mut ar = RarArchive::create_with_options(
            &base,
            crate::options::CreateOptions {
                volume_size: Some(32768),
                recovery: crate::options::RecoveryRecordChoice::Percent(5),
                recovery_volumes: crate::options::RecoveryVolumesChoice::Percent(20),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("big.bin", &data, 0).unwrap();
        ar.close().unwrap();
    }
    let entries: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    let mut volumes: Vec<_> = entries
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "rar"))
        .cloned()
        .collect();
    volumes.sort();
    assert!(volumes.len() >= 2, "expected a multi-volume set");
    for volume in &volumes {
        let bytes = std::fs::read(volume).unwrap();
        assert!(
            bytes.windows(4).any(|window| window == b"RR\x02\x07"),
            "{} carries no inline recovery record",
            volume.display()
        );
        assert!(
            bytes.len() <= 32768,
            "{} exceeds the requested volume size",
            volume.display()
        );
    }
    assert!(
        entries
            .iter()
            .any(|p| p.extension().is_some_and(|e| e == "rev")),
        "a `.rev` recovery volume must coexist with the per-volume records"
    );
    // The protected set still reads back whole.
    let mut archive = crate::ArchiveReader::open(&volumes[0]).unwrap();
    let id = archive.unique_entry("big.bin").unwrap();
    assert_eq!(archive.read_entry(id).unwrap(), data);
    std::fs::remove_dir_all(dir.path()).ok();
}

#[test]
fn recovery_volumes_roundtrip_and_repair() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("vol.part1.rar");
    let data = b"volume recovery payload ".repeat(4000); // ~100 KiB
    {
        let mut ar = RarArchive::create_with_options(
            &base,
            crate::options::CreateOptions {
                volume_size: Some(32768),
                recovery_volumes: crate::options::RecoveryVolumesChoice::Percent(20),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("big.bin", &data, 0).unwrap();
        ar.close().unwrap();
    }
    // Volumes + at least one .rev file must exist.
    let dir_entries: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    let mut volume_paths: Vec<_> = dir_entries
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "rar"))
        .cloned()
        .collect();
    volume_paths.sort();
    let mut volumes: Vec<Vec<u8>> = volume_paths
        .iter()
        .map(|p| std::fs::read(p).unwrap())
        .collect();
    let revs: Vec<_> = dir_entries
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "rev"))
        .collect();
    assert!(
        volumes.len() >= 3,
        "expected split volumes, got {}",
        volumes.len()
    );
    assert_eq!(revs.len(), 1, "expected one .rev file");

    // The .rev must carry the REV5 signature, the volume table and a
    // payload whose CRC32 matches the header field.
    let rev = std::fs::read(revs[0]).unwrap();
    assert!(rev.starts_with(b"Rar!\x1aRev"));
    let header_size = u32::from_le_bytes(rev[12..16].try_into().unwrap()) as usize;
    let body = &rev[16..16 + header_size];
    let data_count = u16::from_le_bytes(body[1..3].try_into().unwrap()) as usize;
    assert_eq!(data_count, volumes.len());
    let payload = &rev[16 + header_size..];
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(payload);
    let payload_crc = u32::from_le_bytes(body[7..11].try_into().unwrap());
    assert_eq!(hasher.finalize(), payload_crc, ".rev payload CRC mismatch");
    for (i, vol) in volumes.iter().enumerate() {
        let mut h = crc32fast::Hasher::new();
        h.update(vol);
        let table_crc =
            u32::from_le_bytes(body[11 + i * 12 + 8..11 + i * 12 + 12].try_into().unwrap());
        assert_eq!(
            h.finalize(),
            table_crc,
            ".rev volume table CRC mismatch for volume {i}"
        );
    }

    // Reconstruct a missing middle volume from the .rev parity and the
    // remaining volumes (WinRAR `rc` equivalent).
    let missing = volumes.len() / 2;
    let expected = volumes[missing].clone();
    volumes.remove(missing);

    let maxlen = volumes.iter().map(|v| v.len()).max().unwrap_or(0);
    let maxlen = if maxlen % 2 == 0 { maxlen } else { maxlen + 1 };
    let mut padded: Vec<Vec<u8>> = volumes
        .iter()
        .map(|v| {
            let mut x = v.clone();
            x.resize(maxlen, 0);
            x
        })
        .collect();
    padded.insert(missing, payload.to_vec());

    let gf = crate::recovery::inline::rar5::shared_gf16();
    let matrix = crate::recovery::inline::rar5::make_encoder_matrix(padded.len(), 1).unwrap();
    let mut rebuilt = vec![0u8; maxlen];
    let denom = matrix[0][missing];
    for off in (0..maxlen).step_by(2) {
        let mut symbol = 0u16;
        for (i, shard) in padded.iter().enumerate() {
            let v = u16::from_le_bytes([shard[off], shard[off + 1]]);
            if i == missing {
                // The parity shard participates with coefficient 1.
                symbol ^= v;
            } else {
                symbol ^= gf.mul(matrix[0][i], v);
            }
        }
        let v = gf.div(symbol, denom).unwrap();
        rebuilt[off..off + 2].copy_from_slice(&v.to_le_bytes());
    }
    rebuilt.truncate(expected.len());
    assert_eq!(rebuilt, expected, "reconstructed volume must match");
    std::fs::remove_dir_all(dir.path()).ok();
}

#[test]
fn zero_percent_recovery_writes_no_record_in_either_format() {
    use crate::options::CreateOptions;
    use crate::version::ArchiveVersion;

    // WinRAR's `-rr0%` prints "Adjusting rr0% value to 0" and stores no
    // record. Both records have a floor (one RAR5 shard / two RAR4
    // sectors), so 0 has to mean "absent" — not "the smallest record the
    // format can express", which is what storing the 0 verbatim produced.
    for version in [ArchiveVersion::V50, ArchiveVersion::V29] {
        let dir = tempfile::tempdir().unwrap();
        let data = b"zero percent recovery record ".repeat(4000);
        let build = |name: &str, percent: Option<u8>| {
            let path = dir.path().join(name);
            let mut archive = RarArchive::create_with_options(
                &path,
                CreateOptions {
                    compression: version,
                    recovery: percent.map_or(
                        crate::options::RecoveryRecordChoice::None,
                        crate::options::RecoveryRecordChoice::Percent,
                    ),
                    ..Default::default()
                },
            )
            .unwrap();
            archive.add_bytes("a.bin", &data, 0).unwrap();
            archive.close().unwrap();
            std::fs::read(&path).unwrap()
        };

        let _plain = build("plain.rar", None);
        let _zero = build("zero.rar", Some(0));
        let _five = build("five.rar", Some(5));
        // Check the archive structure, not the raw byte image: a 0% record is
        // "absent", and scanning for the ASCII "RR" marker flaked when a
        // compressed byte pair (or a member-mtime byte) happened to be
        // 0x52 0x52 -- on loaded CI runners that fired with no RR block at
        // all. `recovery_record()` reports the parsed record for both formats.
        let mut zero_reader = crate::ArchiveReader::open(dir.path().join("zero.rar")).unwrap();
        assert!(
            zero_reader.recovery_record().unwrap().is_none(),
            "{version}: a 0% record must store nothing at all"
        );
        let mut five_reader = crate::ArchiveReader::open(dir.path().join("five.rar")).unwrap();
        assert!(
            five_reader.recovery_record().unwrap().is_some(),
            "{version}: a 5% record must be stored (guards the check above)"
        );
    }
}

#[test]
fn recovery_record_roundtrip_and_repair() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let path = tmp.path().with_extension("rar");
    let data = b"recovery test payload ".repeat(1000);
    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                recovery: crate::options::RecoveryRecordChoice::Percent(5),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("a.bin", &data, 0).unwrap();
        ar.close().unwrap();
    }
    let raw = std::fs::read(&path).unwrap();
    // The RR service header (name "RR") and the {RB} shard magic must
    // be present, and the main header must carry the recovery flag.
    assert!(raw.windows(2).any(|w| w == b"RR"));
    assert!(raw.windows(4).any(|w| w == b"{RB}"));
    // The plaintext must not be touched by the recovery record.
    let mut ar = RarArchive::open(&path).unwrap();
    assert_eq!(
        ar.read_with_options("a.bin", Default::default()).unwrap(),
        data
    );

    // Damage bytes inside ONE data shard (NR parity shards can repair
    // up to NR damaged shards; the archive here is ~21 KiB → D=21,
    // NR=1).
    let mut damaged = raw.clone();
    for pos in [100usize, 200, 300] {
        damaged[pos] ^= 0xFF;
    }
    let repaired = crate::recovery::inline::rar5::repair_inline_recovery_archive(&damaged).unwrap();
    assert_eq!(repaired, raw, "repair must restore the original bytes");
    std::fs::remove_file(&path).ok();
}

#[test]
fn recovery_record_relocates_damaged_shards_from_twin_file_blocks() {
    // Two members with identical content pack byte-identically, so a
    // damaged shard inside one member's data block can be relocated
    // from the twin block even when the damage spans more shards than
    // the recovery record can correct (NR=1, damage covers 2 shards).
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let path = tmp.path().with_extension("rar");
    let data = b"twin payload for relocated repair ".repeat(1000);
    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                recovery: crate::options::RecoveryRecordChoice::Percent(5),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("a.bin", &data, 0).unwrap();
        ar.add_bytes("b.bin", &data, 0).unwrap();
        ar.close().unwrap();
    }
    let raw = std::fs::read(&path).unwrap();
    let m = raw
        .windows(4)
        .position(|w| w == b"{RB}")
        .expect("recovery record present");
    let ds = u16::from_le_bytes([raw[m + 0x3a], raw[m + 0x3b]]) as usize;
    let gc = u64::from_le_bytes(raw[m + 0x2a..m + 0x32].try_into().unwrap()) as usize;
    assert!(ds >= 4, "expected a multi-shard archive, got {ds}");
    let b_name = raw
        .windows(5)
        .position(|w| w == b"b.bin")
        .expect("second member header");

    // Damage two complete shards that fall inside b.bin's data block
    // (their byte-identical copies survive in a.bin's block). The last
    // shard index is chosen so both damaged shards stay inside b.bin's
    // data area and never touch file headers.
    let last = (ds - 1).min(b_name + 5 + gc / 2);
    let s1 = last.saturating_sub(2) * gc;
    let s2 = (last.saturating_sub(1)) * gc;
    assert!(s1 >= b_name, "damaged shards must sit in b.bin data block");
    let mut damaged = raw.clone();
    for byte in damaged.iter_mut().take(s2 + gc).skip(s1) {
        *byte ^= 0xFF;
    }
    let repaired = crate::recovery::inline::rar5::repair_inline_recovery_archive(&damaged).unwrap();
    assert_eq!(
        repaired, raw,
        "relocated repair must restore the original bytes"
    );
    std::fs::remove_file(&path).ok();
}

#[test]
fn recovery_record_refuses_damage_without_twin_or_parity_capacity() {
    // Distinct member contents have no twin block; two damaged shards
    // exceed the single parity shard, so repair must refuse instead of
    // writing wrong bytes.
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let path = tmp.path().with_extension("rar");
    let a = b"alpha payload ".repeat(1000);
    let b = b"beta payload differs ".repeat(1000);
    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                recovery: crate::options::RecoveryRecordChoice::Percent(5),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("a.bin", &a, 0).unwrap();
        ar.add_bytes("b.bin", &b, 0).unwrap();
        ar.close().unwrap();
    }
    let raw = std::fs::read(&path).unwrap();
    let m = raw
        .windows(4)
        .position(|w| w == b"{RB}")
        .expect("recovery record present");
    let ds = u16::from_le_bytes([raw[m + 0x3a], raw[m + 0x3b]]) as usize;
    let gc = u64::from_le_bytes(raw[m + 0x2a..m + 0x32].try_into().unwrap()) as usize;
    let last = (ds - 1).min(10);
    let s1 = last.saturating_sub(2) * gc;
    let s2 = (last.saturating_sub(1)) * gc;
    let mut damaged = raw.clone();
    for byte in damaged.iter_mut().take(s2 + gc).skip(s1) {
        *byte ^= 0xFF;
    }
    assert!(
        crate::recovery::inline::rar5::repair_inline_recovery_archive(&damaged).is_err(),
        "repair must refuse damage beyond parity capacity without a twin"
    );
    std::fs::remove_file(&path).ok();
}

#[test]
fn recovery_record_with_password_and_headers() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let path = tmp.path().with_extension("rar");
    let data = b"encrypted + recovery ".repeat(500);
    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                password: Some("pw".into()),
                encrypt_headers: true,
                recovery: crate::options::RecoveryRecordChoice::Percent(10),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("secret.bin", &data, 0).unwrap();
        ar.close().unwrap();
    }
    let raw = std::fs::read(&path).unwrap();
    assert!(raw.windows(4).any(|w| w == b"{RB}"));
    let mut ar = RarArchive::open_with_password(&path, "pw").unwrap();
    assert_eq!(
        ar.read_with_options("secret.bin", Default::default())
            .unwrap(),
        data
    );
    std::fs::remove_file(&path).ok();
}

#[test]
fn header_encryption_roundtrip() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let path = tmp.path().with_extension("rar");
    let data = b"Hidden content!".repeat(100);
    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                password: Some("hdr-pw".into()),
                encrypt_headers: true,
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("secret/name.txt", &data, 3).unwrap();
        ar.close().unwrap();
    }
    // The raw archive must not contain the plaintext file name.
    let raw = std::fs::read(&path).unwrap();
    assert!(
        !raw.windows(b"secret/name.txt".len())
            .any(|w| w == b"secret/name.txt")
    );
    {
        let mut ar = RarArchive::open_with_password(&path, "hdr-pw").unwrap();
        assert_eq!(
            ar.read_with_options("secret/name.txt", Default::default())
                .unwrap(),
            data
        );
    }
    // Wrong password must be rejected by the header check value.
    let err = RarArchive::open_with_password(&path, "nope").err();
    assert!(err.is_some());
    assert!(
        matches!(err, Some(RarError::WrongPassword)),
        "unexpected error: {err:?}"
    );
    std::fs::remove_file(&path).ok();
}

#[test]
fn hp_archive_comment_is_encrypted_on_disk() {
    // `-hp` hides the archive comment too: WinRAR writes the "CMT" data area
    // as AES-256-CBC ciphertext whose salt/IV live in the block's own
    // encryption record. Writing it in the clear leaked the comment text
    // inside an archive whose purpose is hiding it, and the reader used to
    // hand the raw data area back (mojibake for official archives).
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hp-comment.rar");
    let comment = b"hidden comment payload";
    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                password: Some("hdr-pw".into()),
                encrypt_headers: true,
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("a.txt", b"data", 0).unwrap();
        ar.close().unwrap();
    }
    {
        let mut editor =
            crate::archive::facade::editor::ArchiveEditor::open_with_password(&path, "hdr-pw")
                .unwrap();
        editor
            .apply(crate::archive::facade::editor::EditPlan::new().set_comment(comment.to_vec()))
            .unwrap();
    }
    let raw = std::fs::read(&path).unwrap();
    assert!(
        !raw.windows(comment.len()).any(|w| w == comment),
        "the comment payload must be encrypted under -hp"
    );
    let mut ar = RarArchive::open_with_password(&path, "hdr-pw").unwrap();
    assert_eq!(ar.get_comment().unwrap(), Some(comment.to_vec()));
    assert_eq!(
        ar.read_with_options("a.txt", Default::default()).unwrap(),
        b"data"
    );
}

#[test]
fn header_encryption_requires_password() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let path = tmp.path().with_extension("rar");
    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                password: Some("pw".into()),
                encrypt_headers: true,
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("a.txt", b"data", 0).unwrap();
        ar.close().unwrap();
    }
    // Opening without a password must fail: headers are encrypted.
    assert!(RarArchive::open(&path).is_err());
    std::fs::remove_file(&path).ok();
}

#[test]
fn in_memory_sink_archive_is_well_formed() {
    // The stream seam: an archive written into a Cursor (no disk)
    // must be byte-valid — same envelope, quick-open and end blocks a
    // file archive would carry.
    use std::io::{Cursor, Read, Seek, SeekFrom};

    let opts = crate::options::CreateOptions {
        quick_open: crate::options::QuickOpenPolicy::Always,
        ..Default::default()
    };
    let mut ar = RarArchive::create_with_sink(
        PathBuf::from("mem.rar"),
        opts,
        Box::new(Cursor::new(Vec::new())),
    )
    .unwrap();
    ar.add_bytes("a.txt", b"hello", 3).unwrap();
    ar.add_bytes("b.bin", &vec![7u8; 1000], 0).unwrap();
    let mut sink = ar.finish_into_sink().unwrap();
    sink.seek(SeekFrom::Start(0)).unwrap();
    let mut bytes = Vec::new();
    sink.read_to_end(&mut bytes).unwrap();

    // Structural scan through the same seam the archive scanner uses.
    let mut cursor = Cursor::new(&bytes);
    cursor.set_position(8); // skip signature
    let mut types = Vec::new();
    while let Ok(Some(meta)) = crate::format::rar5::headers::read_block(&mut cursor, None) {
        types.push(meta.block_type);
        cursor.set_position(meta.data_end);
        if meta.block_type == BLOCK_TYPE_END_ARCHIVE {
            break;
        }
    }
    assert_eq!(
        types.first(),
        Some(&crate::format::rar5::BLOCK_TYPE_ARCHIVE_HEADER)
    );
    assert!(types.contains(&BLOCK_TYPE_FILE_HEADER), "{types:?}");
    assert!(types.contains(&BLOCK_TYPE_SERVICE_HEADER), "{types:?}");
    assert_eq!(types.last(), Some(&BLOCK_TYPE_END_ARCHIVE), "{types:?}");

    // Persisted, the in-memory archive must open and read back.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mem.rar");
    std::fs::write(&path, &bytes).unwrap();
    let mut rar = RarArchive::open(&path).unwrap();
    assert_eq!(
        rar.read_with_options("a.txt", Default::default()).unwrap(),
        b"hello"
    );
    assert_eq!(
        rar.read_with_options("b.bin", Default::default()).unwrap(),
        vec![7u8; 1000]
    );
}

#[test]
#[cfg_attr(not(windows), ignore = "requires Windows RAR -os and NTFS streams")]
fn official_ntfs_stream_fixtures_decode() {
    if !cfg!(windows) {
        eprintln!("SKIP: NTFS stream fixtures require Windows RAR -os");
        return;
    }
    // Generated by 7.30 with `-os`: one `data.txt` carrying a `:meta` stream,
    // plain and `-ppw`. Decoding the "STM" record must return the exact bytes
    // and verify the stored plaintext CRC32.
    let expected = vec![(
        ":meta".to_string(),
        crate::test_winrar::payload("data.txt:meta"),
    )];

    let Some(plain_arc) = crate::test_winrar::archive_with(
        "7-30",
        &["-ma5", "-m3", "-os"],
        &["data.txt"],
        &["data.txt:meta"],
    ) else {
        return;
    };
    let Some(enc_arc) = crate::test_winrar::archive_with(
        "7-30",
        &["-ma5", "-m3", "-os", "-ppw"],
        &["data.txt"],
        &["data.txt:meta"],
    ) else {
        return;
    };

    let spec = crate::options::DecodeSpec::default();
    let mut plain = RarArchive::open(plain_arc.path()).unwrap();
    let streams =
        crate::format::rar5::read::decode::read_member_streams(&mut plain, 0, &spec).unwrap();
    // `-os` asks the tool for an NTFS alternate data stream, which the
    // filesystem has to provide: on wine or a plain Linux mount 7.30 writes an
    // archive with no stream at all, so there is no fixture to assert on.
    if streams.is_empty() {
        crate::test_winrar::skip_fixture("7-30", "-os wrote no :meta stream");
        return;
    }
    assert_eq!(streams, expected);

    let mut enc = RarArchive::open_with_password(enc_arc.path(), "pw").unwrap();
    assert_eq!(
        crate::format::rar5::read::decode::read_member_streams(&mut enc, 0, &spec).unwrap(),
        expected
    );

    // Locked archives still list; the password is demanded at stream read.
    let mut locked = RarArchive::open(enc_arc.path()).unwrap();
    assert!(matches!(
        crate::format::rar5::read::decode::read_member_streams(&mut locked, 0, &spec),
        Err(RarError::Encrypted(_))
    ));
    let mut wrong = RarArchive::open_with_password(enc_arc.path(), "nope").unwrap();
    assert!(matches!(
        crate::format::rar5::read::decode::read_member_streams(&mut wrong, 0, &spec),
        Err(RarError::WrongPassword)
    ));
}

#[test]
fn multivolume_create_store_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mv.rar");

    // Generate test data (102400 bytes)
    let mut rng_data = vec![0u8; 102400];
    for (i, b) in rng_data.iter_mut().enumerate() {
        *b = (i.wrapping_mul(7) ^ (i >> 3)) as u8;
    }
    let small = b"Hello from multi-volume test\n";

    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                volume_size: Some(30000),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("big.bin", &rng_data, 0).unwrap();
        ar.add_bytes("small.txt", small, 0).unwrap();
        ar.close().unwrap();
    }

    // Verify volumes were created
    let vols = discover_volumes(&path);
    assert!(vols.len() > 1, "should create multiple volumes");

    // Read back
    {
        let mut ar = RarArchive::open(&vols[0]).unwrap();
        let entries = ar.entries.to_vec();
        assert_eq!(entries.len(), 2);

        assert_eq!(
            ar.read_with_options("big.bin", Default::default()).unwrap(),
            rng_data
        );
        assert_eq!(
            ar.read_with_options("small.txt", Default::default())
                .unwrap(),
            small.to_vec()
        );
    }
}

#[test]
fn multivolume_create_compressed_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mvc.rar");

    let data = b"Compressible data pattern!\n".repeat(3000);
    let small = b"Tiny file";

    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                volume_size: Some(30000),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("data.txt", &data, 3).unwrap();
        ar.add_bytes("small.txt", small, 3).unwrap();
        ar.close().unwrap();
    }

    let vols = discover_volumes(&path);
    assert!(!vols.is_empty());

    {
        let mut ar = RarArchive::open(&vols[0]).unwrap();
        assert_eq!(
            ar.read_with_options("data.txt", Default::default())
                .unwrap(),
            data
        );
        assert_eq!(
            ar.read_with_options("small.txt", Default::default())
                .unwrap(),
            small.to_vec()
        );
    }
}

#[test]
fn header_encrypted_multivolume_self_roundtrip() {
    // Read-side support for -hp volume sets (WinRAR repeats the
    // plaintext encryption header on every volume; every block after it
    // is IV + AES-CBC). Covers both STORE and compressed members.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mvhp.rar");

    let store_data = (0..120_000u32).map(|i| (i % 251) as u8).collect::<Vec<_>>();
    let comp_data = b"header encrypted volume payload ".repeat(4_000);

    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                volume_size: Some(30_000),
                password: Some("pw".into()),
                encrypt_headers: true,
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("store.bin", &store_data, 0).unwrap();
        ar.add_bytes("comp.bin", &comp_data, 3).unwrap();
        ar.close().unwrap();
    }

    let vols = discover_volumes(&path);
    assert!(vols.len() > 1, "precondition: multiple volumes");

    {
        let mut ar = RarArchive::open_with_password(&vols[0], "pw").unwrap();
        assert_eq!(
            ar.entries.iter().map(|e| e.name()).collect::<Vec<_>>(),
            ["store.bin", "comp.bin"]
        );
        assert_eq!(
            ar.read_with_options("store.bin", Default::default())
                .unwrap(),
            store_data
        );
        assert_eq!(
            ar.read_with_options("comp.bin", Default::default())
                .unwrap(),
            comp_data
        );
    }
    // Wrong password must be rejected.
    assert!(RarArchive::open_with_password(&vols[0], "nope").is_err());
}

#[test]
fn multivolume_discover_volumes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("disc.rar");

    let data = vec![0u8; 50000];
    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                volume_size: Some(20000),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("data.bin", &data, 0).unwrap();
        ar.close().unwrap();
    }

    // Discover from part1
    let vols = discover_volumes(dir.path().join("disc.part1.rar"));
    assert!(vols.len() > 1);

    // Discover from part2
    let vols2 = discover_volumes(dir.path().join("disc.part2.rar"));
    assert_eq!(vols2.len(), vols.len());
    assert_eq!(
        vols2[0].file_name().unwrap().to_str().unwrap(),
        "disc.part1.rar"
    );
}

#[test]
fn rar4_volume_path_legacy_naming() {
    // RAR4 multi-volume sets use the legacy `.rar`/`.rNN` naming: the first
    // volume is `x.rar`, then `x.r00`, `x.r01`, … with one extension letter
    // per hundred volumes.
    let parent = std::path::Path::new("set");
    // Expected paths are built with `Path::join` so the assertions hold on
    // every platform's separator (CI's cargo test runs on Linux; the RAR4
    // naming rule — not the separator — is what this test pins).
    let expect = |name: &str| parent.join(name).to_string_lossy().into_owned();
    assert_eq!(
        volume_path_rar4(parent, "vol", 1).to_string_lossy(),
        expect("vol.rar")
    );
    assert_eq!(
        volume_path_rar4(parent, "vol", 2).to_string_lossy(),
        expect("vol.r00")
    );
    assert_eq!(
        volume_path_rar4(parent, "vol", 3).to_string_lossy(),
        expect("vol.r01")
    );
    assert_eq!(
        volume_path_rar4(parent, "vol", 100).to_string_lossy(),
        expect("vol.r98")
    );
    assert_eq!(
        volume_path_rar4(parent, "vol", 101).to_string_lossy(),
        expect("vol.r99")
    );
    // Past 100 volumes the letter advances: r → s.
    assert_eq!(
        volume_path_rar4(parent, "vol", 102).to_string_lossy(),
        expect("vol.s00")
    );
}

#[test]
fn multivolume_open_from_any_part() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("anypart.rar");

    let data = vec![42u8; 80000];
    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                volume_size: Some(30000),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("data.bin", &data, 0).unwrap();
        ar.close().unwrap();
    }

    // Open from part2
    let part2 = dir.path().join("anypart.part2.rar");
    let mut ar = RarArchive::open(&part2).unwrap();
    assert_eq!(
        ar.read_with_options("data.bin", Default::default())
            .unwrap(),
        data
    );
}

#[test]
fn sanitize_archive_path_rejects_unsafe_names() {
    for bad in ["", "file.txt\0", ".", "./"] {
        assert!(
            sanitize_archive_path(bad, false).is_err(),
            "{bad:?} should be rejected"
        );
    }
    // `..` and leading separators are clamped, not refused: WinRAR extracts
    // these and clamping keeps them inside the destination.
    assert_eq!(sanitize_archive_path("../evil", false).unwrap(), "evil");
    assert_eq!(sanitize_archive_path("a/../../b", false).unwrap(), "b");
    assert_eq!(
        sanitize_archive_path("/etc/passwd", false).unwrap(),
        "etc/passwd"
    );
    assert_eq!(
        sanitize_archive_path("//server/share", false).unwrap(),
        "server/share"
    );
    // Drive/ADS names no longer reject: on Windows they are corrected the way
    // WinRAR does (`:` becomes `_`), and POSIX extracts them literally.
    #[cfg(windows)]
    for bad in ["C:/windows", "c:\\windows"] {
        assert!(
            sanitize_archive_path(bad, false)
                .unwrap()
                .to_ascii_lowercase()
                .starts_with("c_/"),
            "{bad:?} should be corrected"
        );
    }
}

#[test]
fn sanitize_archive_path_normalizes_safe_names() {
    assert_eq!(sanitize_archive_path("a/b.txt", false).unwrap(), "a/b.txt");
    assert_eq!(sanitize_archive_path("a\\b.txt", false).unwrap(), "a/b.txt");
    assert_eq!(
        sanitize_archive_path("./a//b/./c.txt", false).unwrap(),
        "a/b/c.txt"
    );
    assert_eq!(sanitize_archive_path("dir/", false).unwrap(), "dir");
}

/// Names of leftover staging files (`.<name>.tmp`) in `dir`.
fn temp_leftovers(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| crate::fs::atomic::is_staging_name(n))
        .collect()
}

/// An install failure discards the finalized bytes immediately. Even after
/// the destination becomes writable, neither close nor Drop may retry.
#[test]
fn failed_finalize_is_not_retried_by_a_second_close() {
    let dir = tempfile::tempdir().unwrap();
    // Allow QO and end records to be written, then block installation.
    let target = dir.path().join("t.rar");
    std::fs::create_dir(&target).unwrap();
    let mut archive = RarArchive::create_with_options(
        &target,
        crate::options::CreateOptions {
            quick_open: crate::options::QuickOpenPolicy::Always,
            ..Default::default()
        },
    )
    .unwrap();
    archive.add_bytes("a.txt", b"data", 0).unwrap();

    assert_eq!(temp_leftovers(dir.path()).len(), 1);
    assert!(archive.close().is_err());
    assert!(temp_leftovers(dir.path()).is_empty());
    std::fs::remove_dir(&target).unwrap();

    assert!(matches!(archive.close(), Err(RarError::InvalidState(_))));
    assert!(!target.exists());
    drop(archive);
    assert!(!target.exists());
    assert!(temp_leftovers(dir.path()).is_empty());
}

/// Locking must leave the archive readable: the patched main header is
/// staged and installed atomically, so the archive never carries a stale
/// header CRC.
#[test]
fn lock_installs_a_valid_main_header_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lock.rar");
    {
        let mut archive =
            RarArchive::create_with_options(&path, crate::options::CreateOptions::default())
                .unwrap();
        archive.add_bytes("a.txt", b"payload", 0).unwrap();
        archive.add_bytes("b.bin", &[7u8; 4096], 3).unwrap();
        archive.close().unwrap();
    }

    let mut archive = RarArchive::open(&path).unwrap();
    archive.lock().unwrap();
    assert!(
        archive.main_header_is_locked().unwrap(),
        "the installed main header must carry the LOCKED flag"
    );
    // No staging leftovers, and the locked archive still reads back.
    assert!(temp_leftovers(dir.path()).is_empty());
    let mut reader = RarArchive::open(&path).unwrap();
    assert!(
        reader.main_header_is_locked().unwrap(),
        "the on-disk main header must stay valid (CRC) and locked"
    );
    assert_eq!(
        reader
            .read_with_options("a.txt", Default::default())
            .unwrap(),
        b"payload"
    );
    assert_eq!(
        reader
            .read_with_options("b.bin", Default::default())
            .unwrap(),
        vec![7u8; 4096]
    );

    // Locking an already-locked archive is a no-op and leaves the bytes
    // untouched.
    let before = std::fs::read(&path).unwrap();
    reader.lock().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

/// A failed lock install must leave the original archive byte-identical and
/// remove the staged temporary: the patched bytes never touch the archive
/// path unless the whole prefix (including its tail) was staged and flushed.
#[test]
fn failed_lock_install_preserves_the_original() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lock-fail.rar");
    {
        let mut archive =
            RarArchive::create_with_options(&path, crate::options::CreateOptions::default())
                .unwrap();
        archive.add_bytes("a.txt", b"payload", 0).unwrap();
        archive.close().unwrap();
    }
    let before = std::fs::read(&path).unwrap();

    let error = super::stage_file(
        &path,
        |file| {
            use std::io::Write;
            file.write_all(b"replacement bytes").map_err(RarError::Io)
        },
        |_, _| {
            Err(RarError::Io(std::io::Error::other(
                "injected install failure",
            )))
        },
    )
    .unwrap_err();
    assert!(matches!(error, RarError::Io(_)), "got {error:?}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "a failed install must leave the original archive untouched"
    );
    assert!(
        temp_leftovers(dir.path()).is_empty(),
        "a failed install left its staged temporary behind"
    );
}

#[test]
fn create_is_not_visible_until_close_and_leaves_no_temp() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.rar");
    let mut ar =
        RarArchive::create_with_options(&path, crate::options::CreateOptions::default()).unwrap();
    ar.add_bytes("a.txt", b"data", 0).unwrap();
    // Creation is staged: nothing appears at the target path until close.
    assert!(!path.exists());
    ar.close().unwrap();
    assert!(path.exists());
    assert!(temp_leftovers(dir.path()).is_empty());
    let mut rar = RarArchive::open(&path).unwrap();
    assert_eq!(
        rar.read_with_options("a.txt", Default::default()).unwrap(),
        b"data"
    );
}

#[test]
fn dropped_write_is_finalized_and_committed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.rar");
    {
        let mut ar =
            RarArchive::create_with_options(&path, crate::options::CreateOptions::default())
                .unwrap();
        ar.add_bytes("a.txt", b"data", 0).unwrap();
    }
    assert!(path.exists());
    assert!(temp_leftovers(dir.path()).is_empty());
    let mut rar = RarArchive::open(&path).unwrap();
    assert_eq!(
        rar.read_with_options("a.txt", Default::default()).unwrap(),
        b"data"
    );
}

#[test]
fn failed_demotion_discards_staged_volume_immediately() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.rar");
    std::fs::write(&path, b"original").unwrap();
    let mut ar = RarArchive::create_with_options(
        &path,
        crate::options::CreateOptions {
            volume_size: Some(64 * 1024),
            ..Default::default()
        },
    )
    .unwrap();
    ar.add_bytes("one", b"data", 0).unwrap();
    ar.finish_writing().unwrap();
    ar.stream = None;
    let staged = temp_leftovers(dir.path());
    assert_eq!(staged.len(), 1);
    // Fail the header patch before the journaled installation starts.
    std::fs::write(dir.path().join(&staged[0]), b"").unwrap();
    assert!(ar.commit_pending().is_err());
    assert!(temp_leftovers(dir.path()).is_empty());
    drop(ar);
    assert!(temp_leftovers(dir.path()).is_empty());
    assert_eq!(std::fs::read(path).unwrap(), b"original");
}

#[test]
fn failed_volume_install_removes_only_owned_recovery_paths() {
    let dir = tempfile::tempdir().unwrap();
    let mut ar = RarArchive::create_with_options(
        dir.path().join("set.part1.rar"),
        crate::options::CreateOptions {
            volume_size: Some(32768),
            recovery_volumes: crate::options::RecoveryVolumesChoice::Count(2),
            ..Default::default()
        },
    )
    .unwrap();
    ar.add_bytes("data", &vec![1; 80000], 0).unwrap();
    let Some(PendingCommit::Volumes { tmp_base, .. }) = &ar.write_ctx().output.pending else {
        panic!("expected staged volumes");
    };
    let sibling = dir.path().join(format!("{tmp_base}-other.rev"));
    std::fs::write(&sibling, b"unrelated").unwrap();
    // Block the outer transaction, not the builder's temporary-base journal.
    let conflict = dir.path().join(".set.commit.j.tmp");
    std::fs::create_dir(&conflict).unwrap();
    assert!(ar.close().is_err());
    std::fs::remove_dir(conflict).unwrap();
    assert_eq!(std::fs::read(&sibling).unwrap(), b"unrelated");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    drop(ar);
    assert!(sibling.exists());
}

#[test]
fn staged_recovery_collision_does_not_replace_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut ar = RarArchive::create_with_options(
        dir.path().join("set.rar"),
        crate::options::CreateOptions {
            volume_size: Some(32768),
            recovery_volumes: crate::options::RecoveryVolumesChoice::Count(2),
            ..Default::default()
        },
    )
    .unwrap();
    ar.add_bytes("data", &vec![1; 80000], 0).unwrap();
    let (parent, tmp_base, _) = ar.staged_volume_set().unwrap();
    let collision = parent.join(format!("{tmp_base}.part2.rev"));
    std::fs::write(&collision, b"not ours").unwrap();
    let result = ar.close();
    assert_eq!(std::fs::read(collision).unwrap(), b"not ours");
    assert!(
        matches!(result, Err(RarError::Io(ref e)) if e.kind() == std::io::ErrorKind::AlreadyExists)
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn failed_volume_claim_preserves_the_existing_file() {
    use crate::version::ArchiveVersion::{V14, V29, V50};
    for (compression, old_numbering) in [(V14, false), (V29, true), (V29, false), (V50, false)] {
        let dir = tempfile::tempdir().unwrap();
        let mut ar = RarArchive::create_with_options(
            dir.path().join("set.rar"),
            crate::options::CreateOptions {
                compression,
                old_numbering,
                volume_size: Some(32768),
                ..Default::default()
            },
        )
        .unwrap();
        let (parent, tmp_base, _) = ar.staged_volume_set().unwrap();
        let collision = ar.rar4_staged_volume_path(&parent, &tmp_base, 2);
        std::fs::write(&collision, b"not ours").unwrap();
        let error = ar.add_bytes("data", &vec![1; 80000], 0).unwrap_err();
        assert!(
            matches!(error, RarError::Io(ref e) if e.kind() == std::io::ErrorKind::AlreadyExists),
            "{error}"
        );
        ar.abort();
        assert_eq!(std::fs::read(collision).unwrap(), b"not ours");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}

#[test]
fn abort_removes_old_numbered_rar4_volumes() {
    let dir = tempfile::tempdir().unwrap();
    let mut ar = RarArchive::create_with_options(
        dir.path().join("old.rar"),
        crate::options::CreateOptions {
            compression: crate::version::ArchiveVersion::V29,
            volume_size: Some(64 * 1024),
            old_numbering: true,
            ..Default::default()
        },
    )
    .unwrap();
    ar.add_bytes("data", &vec![1; 160 * 1024], 0).unwrap();
    assert!(ar.volume_paths.len() > 1);
    ar.abort();
    ar.abort();
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn failed_commit_leaves_no_archive_or_temp() {
    let dir = tempfile::tempdir().unwrap();
    // A directory at the target path: the final rename must fail.
    let target = dir.path().join("t.rar");
    std::fs::create_dir(&target).unwrap();
    {
        let mut ar =
            RarArchive::create_with_options(&target, crate::options::CreateOptions::default())
                .unwrap();
        ar.add_bytes("a.txt", b"data", 0).unwrap();
        assert!(ar.close().is_err());
    }
    // The target is untouched and the staged temp file was cleaned up.
    assert!(target.is_dir());
    assert!(temp_leftovers(dir.path()).is_empty());
}

#[test]
fn append_keeps_original_untouched_until_close() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.rar");
    let original = {
        let mut ar =
            RarArchive::create_with_options(&path, crate::options::CreateOptions::default())
                .unwrap();
        ar.add_bytes("a.txt", b"original", 0).unwrap();
        ar.close().unwrap();
        std::fs::read(&path).unwrap()
    };
    {
        let mut ar = RarArchive::open_append(&path).unwrap();
        // The append is staged: the original file stays byte-identical
        // while the append is in progress.
        assert_eq!(std::fs::read(&path).unwrap(), original);
        ar.add_bytes("b.txt", b"appended", 0).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), original);
        ar.close().unwrap();
    }
    assert_ne!(std::fs::read(&path).unwrap(), original);
    assert!(temp_leftovers(dir.path()).is_empty());
    let mut rar = RarArchive::open(&path).unwrap();
    assert_eq!(
        rar.read_with_options("a.txt", Default::default()).unwrap(),
        b"original"
    );
    assert_eq!(
        rar.read_with_options("b.txt", Default::default()).unwrap(),
        b"appended"
    );
}

#[test]
fn quick_open_only_archive_can_be_appended() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("quick-open.rar");
    {
        let mut archive = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                quick_open: crate::options::QuickOpenPolicy::Always,
                ..Default::default()
            },
        )
        .unwrap();
        archive.add_bytes("a.txt", b"original", 0).unwrap();
        archive.close().unwrap();
    }
    {
        let mut archive = RarArchive::open_append(&path).unwrap();
        let imported = &archive.write_ctx().locator.quick_open_entries;
        assert!(!imported.is_empty());
        assert_eq!(
            imported.reserved(),
            imported
                .iter()
                .map(|(_, h)| 16 + h.len() as u64)
                .sum::<u64>()
        );
        archive.add_bytes("b.txt", b"appended", 0).unwrap();
        archive.close().unwrap();
    }

    let mut archive = RarArchive::open(&path).unwrap();
    assert_eq!(
        archive
            .read_with_options("a.txt", Default::default())
            .unwrap(),
        b"original"
    );
    assert_eq!(
        archive
            .read_with_options("b.txt", Default::default())
            .unwrap(),
        b"appended"
    );
}

#[test]
fn multivolume_creation_stages_volumes_until_close() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mv.rar");
    let data = vec![42u8; 80000];
    let mut ar = RarArchive::create_with_options(
        &path,
        crate::options::CreateOptions {
            volume_size: Some(30000),
            ..Default::default()
        },
    )
    .unwrap();
    ar.add_bytes("data.bin", &data, 0).unwrap();
    // Volumes are staged under a temporary base: no final volume exists
    // until close.
    assert!(!dir.path().join("mv.part1.rar").exists());
    assert!(!temp_leftovers(dir.path()).is_empty());
    ar.close().unwrap();
    assert!(dir.path().join("mv.part1.rar").exists());
    assert!(dir.path().join("mv.part2.rar").exists());
    assert!(temp_leftovers(dir.path()).is_empty());
    let mut rar = RarArchive::open(&path).unwrap();
    assert_eq!(
        rar.read_with_options("data.bin", Default::default())
            .unwrap(),
        data
    );
}

/// A volume set whose *final* names fill a 255-byte component must still
/// build: the staged names are the ones that get truncated, and the install
/// puts the volume back on the user's own base.
#[test]
fn multivolume_creation_fits_a_long_base() {
    let dir = tempfile::tempdir().unwrap();
    // 240 + `.part16384.rar` (14) + `.part1.rar` (10) lands within 255 for
    // the widest part; the shortest base that used to fail was 233.
    let base = "n".repeat(240);
    let path = dir.path().join(format!("{base}.rar"));
    let data = vec![7u8; 80000];
    let mut ar = RarArchive::create_with_options(
        &path,
        crate::options::CreateOptions {
            volume_size: Some(30000),
            ..Default::default()
        },
    )
    .unwrap();
    ar.add_bytes("data.bin", &data, 0).unwrap();
    // The staged volume names are truncated to fit; the finals are not.
    assert!(!dir.path().join(format!("{base}.part1.rar")).exists());
    ar.close().unwrap();

    let first = dir.path().join(format!("{base}.part1.rar"));
    assert!(
        first.exists(),
        "the final volume keeps the full base: {:?}",
        all_files(dir.path())
    );
    assert!(
        !all_files(dir.path()).iter().any(|name| name.len() > 255),
        "a component exceeded 255 bytes"
    );
    let mut rar = RarArchive::open(&first).unwrap();
    assert_eq!(
        rar.read_with_options("data.bin", Default::default())
            .unwrap(),
        data
    );
}

fn all_files(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn abort_clears_recovery_state_and_disarms_later_close() {
    let dir = tempfile::tempdir().unwrap();

    // Inline recovery record on a single-volume archive.
    let inline_path = dir.path().join("abort-inline.rar");
    {
        let mut archive = RarArchive::create_with_options(
            &inline_path,
            crate::options::CreateOptions {
                recovery: crate::options::RecoveryRecordChoice::Percent(10),
                ..Default::default()
            },
        )
        .unwrap();
        archive.add_bytes("a.txt", b"x", 0).unwrap();
        archive.abort();
        // Abort disarms Drop; even an explicit close must be a no-op.
        assert!(archive.recovery_percent.is_none());
        assert!(archive.close().is_ok());
    }
    assert!(!inline_path.exists());

    // .rev recovery volumes on a multi-volume archive.
    let volumes_path = dir.path().join("abort-volumes.rar");
    {
        let mut archive = RarArchive::create_with_options(
            &volumes_path,
            crate::options::CreateOptions {
                volume_size: Some(32 * 1024),
                recovery_volumes: crate::options::RecoveryVolumesChoice::Count(1),
                ..Default::default()
            },
        )
        .unwrap();
        archive
            .add_bytes("payload.bin", &vec![7u8; 96 * 1024], 0)
            .unwrap();
        assert!(archive.recovery_volumes_count.is_some());
        archive.abort();
        assert!(archive.recovery_volumes_count.is_none());
        assert!(archive.recovery_volumes_percent.is_none());
        assert!(archive.recovery_percent.is_none());
        // Explicit close must not regenerate .rev files over a volume set
        // that was never committed.
        assert!(archive.close().is_ok());
    }
    assert!(
        all_files(dir.path()).is_empty(),
        "aborted transaction left files: {:?}",
        all_files(dir.path())
    );
}

#[test]
fn terminal_writers_neither_accept_members_nor_become_readers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("roles.rar");
    let mut writer = RarArchive::create_with_options(&path, Default::default()).unwrap();
    writer.add_bytes("member", b"kept", 0).unwrap();
    writer.close().unwrap();
    let before = std::fs::read(&path).unwrap();
    let mut reader = RarArchive::open(&path).unwrap();
    assert!(reader.is_reader());
    assert!(reader.add_bytes("invalid", b"", 0).is_err());
    let mut aborted = RarArchive::create_with_options(&path, Default::default()).unwrap();
    aborted.abort();
    for archive in [&mut writer, &mut aborted] {
        assert!(!archive.is_reader());
        assert!(archive.add_bytes("invalid", b"", 0).is_err());
        assert!(archive.add_batch(&[]).is_err());
        assert!(archive.set_compression_threads(Some(1)).is_err());
        assert!(archive.lock().is_err());
    }
    assert!(writer.close().is_err());
    aborted.close().unwrap();
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn abort_disarms_the_legacy_drop_auto_commit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("abort-drop.rar");
    {
        let mut archive = RarArchive::create_with_options(&path, Default::default()).unwrap();
        archive.add_bytes("a.txt", b"x", 0).unwrap();
        // Legacy Drop commits on its own; abort() must turn that off so an
        // aborted transaction never becomes visible at the final path.
        archive.abort();
    }
    assert!(!path.exists());
    assert!(all_files(dir.path()).is_empty());
}

/// The catalog entry of a multi-volume RAR4 member must carry the same
/// sub-second mtime as the single-volume paths (the split push sites used to
/// drop it).
#[test]
fn rar4_multivolume_entry_keeps_nanosecond_mtime() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mv-ns.rar");
    let mut archive = RarArchive::create_with_options(
        &path,
        crate::options::CreateOptions {
            compression: crate::version::ArchiveVersion::V29,
            volume_size: Some(64 * 1024),
            ..Default::default()
        },
    )
    .unwrap();
    archive
        .add_bytes("big.bin", &vec![7u8; 200 * 1024], 0)
        .unwrap();
    assert!(
        archive.entries[0].header.mtime_ns.is_some(),
        "multi-volume RAR4 entry lost its nanosecond mtime"
    );
    archive.abort();
}

/// A queued RAR4 archive comment must land before the first member even when
/// that member is a directory: the `CMT` block precedes the directory header
/// on disk (and the comment still reads back).
#[test]
fn rar4_writer_comment_precedes_a_directory_first_member() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("comment-dir.rar");
    let sub = dir.path().join("subdir");
    std::fs::create_dir(&sub).unwrap();
    {
        let mut archive = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                compression: crate::version::ArchiveVersion::V29,
                ..Default::default()
            },
        )
        .unwrap();
        archive.set_rar4_writer_comment(Some(b"queued comment".to_vec()));
        archive.add_path(&sub, 0).unwrap();
        archive.add_bytes("a.txt", b"data", 0).unwrap();
        archive.close().unwrap();
    }

    let mut archive = RarArchive::open(&path).unwrap();
    assert_eq!(
        archive.get_comment().unwrap().as_deref(),
        Some(b"queued comment".as_slice()),
        "the created archive must carry the queued comment"
    );
    drop(archive);

    let bytes = std::fs::read(&path).unwrap();
    let comment_at = bytes
        .windows(b"queued comment".len())
        .position(|window| window == b"queued comment")
        .expect("comment payload in the archive");
    let dir_at = bytes
        .windows(b"subdir".len())
        .position(|window| window == b"subdir")
        .expect("directory header in the archive");
    assert!(
        comment_at < dir_at,
        "comment at {comment_at} must precede the directory header at {dir_at}"
    );
}

#[test]
fn writer_filter_policy_controls_member_filters() {
    use crate::options::{FilterMode, FilterOptions};

    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("ramp.bin");
    // A random walk with small steps: the raw bytes look like noise (nothing
    // to match), the delta stream is a handful of small values. That is the
    // shape the delta filter exists for, and the shape the trial-free picker
    // has to recognise without a trial encode.
    let mut ramp = vec![0u8; 64 * 1024];
    let mut state = 0x1234_5678u32;
    let mut value = 0u8;
    for byte in ramp.iter_mut() {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        value = value.wrapping_add((state % 5) as u8);
        *byte = value;
    }
    std::fs::write(&src, &ramp).unwrap();

    let create = |name: &str, filters: FilterOptions| -> u64 {
        let path = dir.path().join(name);
        let mut archive = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                filters,
                ..Default::default()
            },
        )
        .unwrap();
        // Level 4 keeps the per-block filter decision: the fast rungs
        // (`-m1`..`-m3`) emit one whole-member E8E9 record instead (see
        // `filter_policy.rs`), which is deliberately not what this test is
        // about.
        archive.add_path(&src, 4).unwrap();
        archive.close().unwrap();

        let mut archive = RarArchive::open(&path).unwrap();
        assert_eq!(
            archive
                .read_with_options("ramp.bin", Default::default())
                .unwrap(),
            ramp,
            "{name} must round-trip"
        );
        archive.entries[0].packed_size()
    };

    let auto = create("auto.rar", FilterOptions::default());
    let disabled = create(
        "off.rar",
        FilterOptions {
            delta: FilterMode::Disabled,
            x86: FilterMode::Disabled,
            ..Default::default()
        },
    );
    let forced = create(
        "forced.rar",
        FilterOptions {
            delta: FilterMode::Forced,
            ..Default::default()
        },
    );
    assert!(
        disabled > auto,
        "auto delta must beat disabled filters ({auto} vs {disabled})"
    );
    assert!(
        forced <= auto,
        "forced delta must be at least as good as auto on ramp data ({auto} vs {forced})"
    );

    // `-mcd+ -mce+`: both transforms forced. A reader rejects overlapping
    // filter records, so both write paths must split the member into 64 KiB
    // blocks and pick one filter per block (WinRAR's layout) instead of
    // failing with `InvalidOption`.
    let both = create(
        "both.rar",
        FilterOptions {
            delta: FilterMode::Forced,
            x86: FilterMode::Forced,
            delta_channels: Some(2),
        },
    );
    assert!(both > 0, "combined forced filters must produce a member");

    // Out-of-range channel counts are rejected by the typed builder.
    let bad = crate::archive::ArchiveWriter::create_with(
        dir.path().join("bad.rar"),
        crate::archive::WriterOptions::new().filters(FilterOptions {
            delta_channels: Some(0),
            ..Default::default()
        }),
    );
    assert!(matches!(bad, Err(RarError::InvalidOption(_))));
}

#[test]
fn writer_solid_chain_applies_member_filters_and_stays_solid() {
    use crate::options::{FilterMode, FilterOptions};
    use crate::version::ArchiveVersion;

    let dir = tempfile::tempdir().unwrap();
    // x86-shaped: every call site encodes the same absolute target as a
    // relative displacement, which the E8/E8E9 transform turns into a
    // constant, so the forced filter must shrink the member.
    let mut x86 = Vec::new();
    let mut pos = 0usize;
    while pos < 96_000 {
        x86.push(0xE8);
        x86.extend_from_slice(&((0x60_0000i64 - pos as i64) as i32).to_le_bytes());
        x86.push(0x90);
        pos += 6;
    }
    let first = dir.path().join("first.exe");
    let second = dir.path().join("second.exe");
    std::fs::write(&first, &x86).unwrap();
    std::fs::write(&second, &x86).unwrap();

    let create = |name: &str, filters: FilterOptions| -> (u64, u64, bool) {
        let path = dir.path().join(name);
        let mut archive = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                compression: ArchiveVersion::V29,
                solid: crate::options::compression::SolidMode::Continuous,
                filters,
                ..Default::default()
            },
        )
        .unwrap();
        archive.add_path(&first, 3).unwrap();
        archive.add_path(&second, 3).unwrap();
        archive.close().unwrap();

        let mut archive = RarArchive::open(&path).unwrap();
        assert_eq!(
            archive
                .read_with_options("first.exe", Default::default())
                .unwrap(),
            x86,
            "{name}: first member must round-trip"
        );
        assert_eq!(
            archive
                .read_with_options("second.exe", Default::default())
                .unwrap(),
            x86,
            "{name}: second member must round-trip"
        );
        (
            archive.entries[0].packed_size(),
            archive.entries[1].packed_size(),
            archive.entries[1].comp_solid(),
        )
    };

    let forced = create(
        "forced.rar",
        FilterOptions {
            x86: FilterMode::Forced,
            delta: FilterMode::Disabled,
            ..Default::default()
        },
    );
    let off = create(
        "off.rar",
        FilterOptions {
            x86: FilterMode::Disabled,
            delta: FilterMode::Disabled,
            ..Default::default()
        },
    );
    assert!(
        forced.0 < off.0,
        "a solid member must still take the forced -mcx x86 filter ({} vs {} packed bytes)",
        forced.0,
        off.0
    );
    assert!(
        forced.2,
        "the member after a filtered one must stay in the solid chain"
    );
    assert!(
        forced.1 < forced.0,
        "the repeated member must match the transformed chain history ({} vs {} packed bytes)",
        forced.1,
        forced.0
    );
}

/// The header-encryption key is cached after its first derivation and must
/// equal a fresh derivation; the scan keeps its own per-volume key, and
/// clearing the encryption state drops the cache.
#[test]
fn header_encryption_key_is_cached_and_matches_a_fresh_derivation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hp-key.rar");
    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                encrypt_headers: true,
                password: Some("pw".into()),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("a.bin", b"a", 0).unwrap();
        ar.close().unwrap();
    }

    let mut ar = RarArchive::open_with_password(&path, "pw").unwrap();
    // The scan decrypts with its own per-volume key and leaves the archive
    // cache untouched.
    assert!(ar.archive_keys.is_none());

    let mut reader = File::open(&path).unwrap();
    crate::format::rar5::read::open::read_main_header(&mut ar, &mut reader).unwrap();

    let expected = ar
        .archive_encr
        .as_ref()
        .unwrap()
        .derive_keys("pw")
        .unwrap()
        .key;
    assert_eq!(ar.archive_header_key().unwrap(), expected);
    assert!(
        ar.archive_keys.is_some(),
        "the first request must cache the keys"
    );
    assert_eq!(ar.archive_header_key().unwrap(), expected);

    ar.clear_archive_encryption();
    assert!(ar.archive_keys.is_none());
    assert!(ar.archive_encr.is_none());
    assert!(!ar.header_encryption);
}

/// A new password must drop the cached header key: it belongs to the old
/// password and the next header operation has to derive from the new one.
#[test]
fn set_password_drops_the_cached_header_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hp-setpw.rar");
    {
        let mut ar = RarArchive::create_with_options(
            &path,
            crate::options::CreateOptions {
                encrypt_headers: true,
                password: Some("pw".into()),
                ..Default::default()
            },
        )
        .unwrap();
        ar.add_bytes("a.bin", b"a", 0).unwrap();
        ar.close().unwrap();
    }

    let mut ar = RarArchive::open_with_password(&path, "pw").unwrap();
    let mut reader = File::open(&path).unwrap();
    crate::format::rar5::read::open::read_main_header(&mut ar, &mut reader).unwrap();
    assert!(ar.archive_keys.is_some(), "precondition: a cached key");

    ar.set_password("other");
    assert!(
        ar.archive_keys.is_none(),
        "a new password must drop the cached key"
    );
}

/// `RarArchive` (and the role facades) are passed by value throughout the
/// open/write paths. The read state inlines the decoder's Huffman tables
/// (~19 KiB), so it must stay boxed: left inline, the unoptimized build's
/// many by-value copies consume ~600 KiB of stack, and the CLI's `rar a`
/// append chain then overflows the ~1 MiB main-thread stack
/// (`STATUS_STACK_OVERFLOW`). Boxed, the facade is ~1.7 KiB. See
/// `PITFALLS.md` ("工程与架构").
#[test]
fn archive_engine_stays_small_enough_for_the_main_thread_stack() {
    assert!(
        std::mem::size_of::<RarArchive>() <= 4096,
        "RarArchive is {} bytes; the read state must stay boxed (PITFALLS.md)",
        std::mem::size_of::<RarArchive>(),
    );
}

/// A multi-volume set with a missing middle volume must be rejected, not
/// scanned to a catalog that drops the spanning member (which made `t`/`x`
/// report success). RAR4 rejects it via the split merge; RAR5 now does too.
#[test]
fn a_missing_middle_volume_is_rejected() {
    for compression in [
        crate::version::ArchiveVersion::V50,
        crate::version::ArchiveVersion::V29,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("vol.rar");
        let data = vec![7u8; 400_000];
        {
            let mut archive = RarArchive::create_with_options(
                &base,
                crate::options::CreateOptions {
                    compression,
                    volume_size: Some(100 * 1024),
                    ..Default::default()
                },
            )
            .unwrap();
            archive.add_bytes("big.bin", &data, 0).unwrap();
            archive.close().unwrap();
        }
        let volumes = discover_volumes(&base);
        assert!(volumes.len() >= 3, "{compression}: expected a volume set");
        std::fs::remove_file(&volumes[1]).unwrap();

        let error = match RarArchive::open(&volumes[0]) {
            Ok(_) => panic!("{compression}: a missing middle volume must be rejected"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("missing"),
            "{compression}: {error}"
        );
    }
}

/// A continuation fragment with no start (the first volume was removed) must
/// be rejected, not silently dropped -- dropping it made `t`/`x` report
/// success on a set whose first volume is missing.
#[test]
fn a_missing_first_volume_is_rejected() {
    for compression in [
        crate::version::ArchiveVersion::V50,
        crate::version::ArchiveVersion::V29,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("vol.rar");
        let data = vec![7u8; 400_000];
        {
            let mut archive = RarArchive::create_with_options(
                &base,
                crate::options::CreateOptions {
                    compression,
                    volume_size: Some(100 * 1024),
                    ..Default::default()
                },
            )
            .unwrap();
            archive.add_bytes("big.bin", &data, 0).unwrap();
            archive.close().unwrap();
        }
        let volumes = discover_volumes(&base);
        assert!(volumes.len() >= 3, "{compression}: expected a volume set");
        std::fs::remove_file(&volumes[0]).unwrap();

        let error = match RarArchive::open(&volumes[1]) {
            Ok(_) => panic!("{compression}: a missing first volume must be rejected"),
            Err(error) => error,
        };
        if matches!(compression, crate::version::ArchiveVersion::V50) {
            assert!(
                error.to_string().contains("missing a volume"),
                "{compression}: {error}"
            );
        }
    }
}

/// A file holding only the signature (no main header) is a corrupt archive.
/// It used to scan to an empty catalog, so `t`/`l` reported success on a
/// broken file; both families now reject it.
#[test]
fn signature_only_archives_are_rejected() {
    let dir = tempfile::tempdir().unwrap();

    let rar5 = dir.path().join("sig5.rar");
    std::fs::write(&rar5, crate::detect::RAR5_SIGNATURE).unwrap();
    let error = match RarArchive::open(&rar5) {
        Err(error) => error,
        Ok(_) => panic!("a signature-only RAR5 stream must be rejected"),
    };
    assert!(
        error.to_string().contains("missing the main header"),
        "{error}"
    );

    let rar4 = dir.path().join("sig4.rar");
    std::fs::write(&rar4, crate::detect::RAR4_SIGNATURE).unwrap();
    let error = match RarArchive::open(&rar4) {
        Err(error) => error,
        Ok(_) => panic!("a signature-only RAR4 stream must be rejected"),
    };
    assert!(
        error.to_string().contains("missing its main header"),
        "{error}"
    );
}
