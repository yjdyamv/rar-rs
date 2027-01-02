//! Writer intent must not depend on which member slots survive.
use std::fs;
use std::path::Path;

use crate::support::{make_temp_dir, run_rar, set_mtime_ago};
use rar_rs::{ArchiveReader, ArchiveVersion, RecoveryRecord};

fn write(dir: &Path, args: &[&str]) {
    let out = run_rar(args, dir);
    assert!(out.status.success(), "{args:?}: {out:?}");
}

#[test]
fn aliases_keep_volume_and_hash_options_on_create() {
    for command in [&["m"][..], &["mf"], &["u"], &["a", "-u"]] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        let data = vec![42; 6000];
        fs::write(dir.join("data"), &data).unwrap();
        write(
            dir,
            &[
                command,
                &["-ma5", "-m0", "-v2k", "-rv1", "-htb", "set.rar", "data"],
            ]
            .concat(),
        );
        let mut reader = ArchiveReader::open(dir.join("set.part1.rar")).unwrap();
        let report = reader.volume_ownership_report();
        assert_eq!(report.confirmed_data_paths().len(), 4);
        assert_eq!(report.confirmed_recovery_paths().len(), 1);
        let id = reader.unique_entry("data").unwrap();
        assert!(reader.entry(id).unwrap().blake2sp_hash().is_some());
        assert_eq!(reader.read_entry(id).unwrap(), data);
    }
}

#[test]
fn refresh_and_append_use_the_same_capped_dictionary_and_generation() {
    for (format, expected) in [("-ma5", ArchiveVersion::V50), ("-ma7", ArchiveVersion::V70)] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        let data = b"compressible data".repeat(30_000);
        fs::write(dir.join("old"), &data).unwrap();
        set_mtime_ago(&dir.join("old"), 3600);
        write(dir, &["a", format, "set.rar", "old"]);
        fs::write(dir.join("old"), &data).unwrap();
        fs::write(dir.join("new"), &data).unwrap();
        write(
            dir,
            &["u", "-m1", "-md128k", "-htb", "set.rar", "old", "new"],
        );
        let reader = ArchiveReader::open(dir.join("set.rar")).unwrap();
        for name in ["old", "new"] {
            let file = reader.entry(reader.unique_entry(name).unwrap()).unwrap();
            assert_eq!(file.method(), 1);
            assert!(file.blake2sp_hash().is_some());
            assert_eq!(file.version(), expected, "{format}: {name}");
            if expected == ArchiveVersion::V70 {
                assert_eq!(file.dict_size_bytes(), Some(128 * 1024));
            } else {
                assert_eq!(file.comp_dict_size(), 0);
            }
        }
    }
}

#[test]
fn rejected_options_preserve_both_the_original_and_the_source() {
    for version in ["-ma13", "-ma15", "-ma2", "-ma4"] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        let path = dir.join("set.rar");
        let source = dir.join("changed");
        fs::write(&source, b"original").unwrap();
        for option in ["-htb", "-qo+", "-md8m"] {
            // An explicit -ma4 accepts a larger window and clamps it.
            if version == "-ma4" && option == "-md8m" {
                continue;
            }
            let result = run_rar(&["a", version, option, "-df", "set.rar", "changed"], dir);
            assert!(!result.status.success(), "{version} {option}");
            assert!(!path.exists());
            assert_eq!(fs::read(&source).unwrap(), b"original");
        }
        if version == "-ma13" {
            continue;
        }
        write(dir, &["a", version, "-m0", "set.rar", "changed"]);
        let original = fs::read(&path).unwrap();
        for name in ["changed", "addition"] {
            fs::write(dir.join(name), b"new payload").unwrap();
            for option in ["-htb", "-qo+", "-md8m"] {
                let result = run_rar(&["a", option, "-df", "set.rar", name], dir);
                assert!(!result.status.success(), "{version} {name} {option}");
                assert_eq!(fs::read(&path).unwrap(), original);
                assert_eq!(fs::read(dir.join(name)).unwrap(), b"new payload");
            }
        }
    }
}

#[test]
fn retained_directories_and_encrypted_quick_open_fit_the_original_volume_limit() {
    let tmp = make_temp_dir();
    let dir = tmp.path();
    let names: Vec<_> = (0..60).map(|i| format!("folder{i:03}")).collect();
    let mut create = vec!["a", "-ma5", "-v2k", "-hpabc", "-qo+", "set.rar"];
    for name in &names {
        fs::create_dir(dir.join(name)).unwrap();
        create.push(name);
    }
    write(dir, &create);
    fs::write(dir.join("extra"), [42; 4000]).unwrap();
    write(
        dir,
        &["a", "-m0", "-hpabc", "-qo+", "-t", "set.rar", "extra"],
    );
    let parts = rar_rs::discover_volumes(dir.join("set.rar"));
    assert!(parts.len() > 2);
    for part in &parts {
        assert!(part.metadata().unwrap().len() <= 2048, "{}", part.display());
    }
    write(
        dir,
        &[
            "x",
            "-pabc",
            parts[0].file_name().unwrap().to_str().unwrap(),
            "out/",
        ],
    );
    for name in &names {
        assert!(dir.join("out").join(name).is_dir());
    }
    assert_eq!(fs::read(dir.join("out/extra")).unwrap(), [42; 4000]);
}

#[test]
fn quick_open_and_inline_recovery_follow_the_final_catalog() {
    for name in ["old", "new"] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        let path = dir.join("set.rar");
        fs::write(dir.join("keep"), b"kept").unwrap();
        fs::write(dir.join("old"), b"original").unwrap();
        write(dir, &["a", "-qo-", "set.rar", "keep", "old"]);
        for (qo, rr, size, wanted, percent) in [
            ("-qo+", "-rr5", 16, true, 5),
            ("-qo-", "-rr0", 5000, false, 0),
            ("-qo", "-rr7%", 4096, false, 7),
            ("-qo", "-rr-", 4097, true, 0),
        ] {
            fs::write(dir.join(name), vec![42; size]).unwrap();
            write(dir, &["a", "-m0", qo, rr, "set.rar", name]);
            let mut reader = ArchiveReader::open(&path).unwrap();
            assert_eq!(reader.has_quick_open(), wanted, "{name} {qo} {size}");
            assert_eq!(
                reader.recovery_record().unwrap(),
                (percent != 0).then_some(RecoveryRecord::Percent(percent))
            );
            assert_eq!(
                reader
                    .read_entry(reader.unique_entry("keep").unwrap())
                    .unwrap(),
                b"kept"
            );
        }
    }
}

#[test]
fn refresh_encodes_only_the_requested_slot_even_in_a_solid_chain() {
    for version in ["-ma5", "-ma7"] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        let path = dir.join("set.rar");
        for name in ["old", "keep"] {
            fs::write(dir.join(name), b"shared payload".repeat(16_000)).unwrap();
        }
        set_mtime_ago(&dir.join("old"), 3600);
        write(dir, &["a", version, "-s", "-ds", "set.rar", "old", "keep"]);
        fs::write(dir.join("old"), b"replacement".repeat(30_000)).unwrap();
        write(dir, &["u", "-m0", "-htb", "-df", "set.rar", "old"]);
        let mut reader = ArchiveReader::open(&path).unwrap();
        let old = reader.entry(reader.unique_entry("old").unwrap()).unwrap();
        assert_eq!(old.method(), 0);
        assert!(old.blake2sp_hash().is_some());
        let keep = reader.entry(reader.unique_entry("keep").unwrap()).unwrap();
        assert!(keep.blake2sp_hash().is_none());
        assert_eq!(
            reader.read_entry(keep.id()).unwrap(),
            b"shared payload".repeat(16_000)
        );
        assert!(!dir.join("old").exists());
    }
}

#[test]
fn repacking_store_volumes_preserves_generation_and_dictionary_cap() {
    for (version, expected) in [
        ("-ma15", ArchiveVersion::V15),
        ("-ma2", ArchiveVersion::V20),
        ("-ma4", ArchiveVersion::V29),
    ] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        fs::write(dir.join("keep"), vec![37; 90_000]).unwrap();
        write(dir, &["a", version, "-m0", "-v32k", "set.rar", "keep"]);
        fs::write(dir.join("new"), b"compressible data".repeat(18_000)).unwrap();
        let mut args = vec!["a", "-m3", "-rr5"];
        if version == "-ma4" {
            args.push("-md64k");
        }
        args.extend(["set.rar", "new"]);
        write(dir, &args);
        let reader = ArchiveReader::open(dir.join("set.part1.rar")).unwrap();
        let added = reader.entry(reader.unique_entry("new").unwrap()).unwrap();
        assert_eq!(added.version(), expected);
        if version == "-ma4" {
            assert_eq!(added.comp_dict_size(), 0);
        }
    }
}

#[test]
fn explicit_recovery_rows_override_inherited_counts_after_resplit() {
    for version in ["-ma4", "-ma5"] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        fs::write(dir.join("keep"), vec![37; 90_000]).unwrap();
        write(
            dir,
            &["a", version, "-m0", "-v32k", "-rv1", "set.rar", "keep"],
        );
        // Five legacy parity sectors cost more than a 5% modern record:
        // the same payload splits into four RAR4 parts but three RAR5 parts.
        let parts = if version == "-ma4" { 4 } else { 3 };
        for (option, rows) in [
            ("-rv2", 2),
            ("-rv25%", 1),
            ("-rv0", 0),
            ("-rv200%", parts * 2),
            ("-rv-", 0),
            ("-rv1001%", parts * 10),
            ("-rv0%", 0),
        ] {
            fs::write(dir.join("new"), b"new data").unwrap();
            write(dir, &["a", option, "-rr5", "set.rar", "new"]);
            let reader = ArchiveReader::open(dir.join("set.part1.rar")).unwrap();
            let report = reader.volume_ownership_report();
            assert_eq!(report.confirmed_data_paths().len(), parts);
            assert!(report.unconfirmed_recovery_paths().is_empty());
            assert_eq!(
                report.confirmed_recovery_paths().len(),
                rows,
                "{version} {option}"
            );
        }
    }
}

#[test]
fn next_write_by_base_keeps_every_member_after_a_set_shrinks_to_one_part() {
    for (version, extra) in [("-ma4", "-idq"), ("-ma5", "-idq"), ("-ma7", "-hpabc")] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        fs::write(dir.join("old"), vec![37; 90_000]).unwrap();
        fs::write(dir.join("keep"), b"keep").unwrap();
        write(
            dir,
            &[
                "a", version, extra, "-m0", "-v32k", "-rv1", "set.rar", "old", "keep",
            ],
        );
        fs::write(dir.join("old"), b"small").unwrap();
        write(dir, &["a", extra, "-t", "set.rar", "old"]);
        assert!(dir.join("set.part1.rar").exists());
        assert!(!dir.join("set.part1.rev").exists());
        fs::write(dir.join("new"), vec![3; 12_000]).unwrap();
        write(dir, &["a", extra, "-m0", "-t", "-df", "set.rar", "new"]);
        assert!(!dir.join("new").exists());
        let volumes = rar_rs::discover_volumes(dir.join("set.rar"));
        assert_eq!(volumes.len(), 1);
        assert_ne!(
            dir.join("set.rar").exists(),
            dir.join("set.part1.rar").exists()
        );
        let mut reader = ArchiveReader::open_with_password(&volumes[0], "abc").unwrap();
        for (name, expected) in [
            ("keep", b"keep".to_vec()),
            ("old", b"small".to_vec()),
            ("new", vec![3; 12_000]),
        ] {
            let id = reader.unique_entry(name).unwrap();
            assert!(
                reader.read_entry(id).unwrap() == expected,
                "{version}: {name}"
            );
        }
    }
}

#[test]
fn lone_numbered_neighbor_is_not_an_update_target_without_volume_headers() {
    let tmp = make_temp_dir();
    let dir = tmp.path();
    fs::write(dir.join("keep"), b"keep").unwrap();
    write(dir, &["a", "set.part1.rar", "keep"]);
    let part = dir.join("set.part1.rar");
    let before = fs::read(&part).unwrap();
    fs::write(dir.join("new"), b"new").unwrap();
    write(dir, &["a", "set.rar", "new"]);
    assert_eq!(fs::read(part).unwrap(), before);
    let reader = ArchiveReader::open(dir.join("set.rar")).unwrap();
    assert_eq!(reader.entries().len(), 1);
    reader.unique_entry("new").unwrap();
}

#[test]
fn legacy_parity_cannot_represent_a_short_nonfinal_part() {
    for (first, later) in [("-v2k", "-v4k"), ("-v4k", "-v2k")] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        let data = vec![37; 10240];
        fs::write(dir.join("data"), &data).unwrap();
        let args = ["-m0", first, later, "-rv1", "-df", "set.rar", "data"];
        let out = run_rar(&[&["a", "-ma4"][..], &args].concat(), dir);
        assert!(!out.status.success());
        assert_eq!(fs::read(dir.join("data")).unwrap(), data);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
        write(dir, &[&["a", "-ma5"][..], &args].concat());
        assert!(!dir.join("data").exists());
        let mut reader = ArchiveReader::open(dir.join("set.part1.rar")).unwrap();
        let id = reader.unique_entry("data").unwrap();
        assert_eq!(reader.read_entry(id).unwrap(), data);
    }
}

#[test]
fn no_legacy_parity_without_a_readable_end_block() {
    for args in [["-ma15", "-m0"], ["-ma2", "-m0"], ["-ma4", "-hpabc"]] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        let source = dir.join("data");
        fs::write(&source, vec![5; 9000]).unwrap();
        let out = run_rar(
            &[
                "a", args[0], args[1], "-v2k", "-rv1", "-df", "set.rar", "data",
            ],
            dir,
        );
        assert!(!out.status.success());
        assert!(source.is_file());
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    }
}
