//! Alternate writing strategies on an existing catalog, checking each reopen.
use std::fs;
use std::path::Path;
use std::time::Duration;

use crate::support::{make_temp_dir, run_rar, set_mtime};
use rar_rs::ArchiveReader;

fn ok(dir: &Path, args: &[&str]) {
    let out = run_rar(args, dir);
    assert!(out.status.success(), "{args:?}: {out:?}");
}

fn revision(dir: &Path, data: &[u8], tick: u64) {
    let path = dir.join("data");
    fs::write(&path, data).unwrap();
    set_mtime(&path, Duration::from_secs(1_600_000_000 + tick * 10));
}

fn history(dir: &Path, format: &str) {
    for i in 1..=3 {
        revision(dir, &[i], u64::from(i) * 2);
        ok(dir, &["a", format, "-ver", "set.rar", "data"]);
    }
}

#[test]
fn ordinary_write_after_versioning_only_consumes_the_current_slot() {
    for format in ["-ma5", "-ma7"] {
        for cmd in ["u", "a", "f", "m", "mf"] {
            let tmp = make_temp_dir();
            let dir = tmp.path();
            history(dir, format);
            revision(dir, b"latest", 8);
            ok(dir, &[cmd, "-df", "-t", "set.rar", "data"]);
            assert!(!dir.join("data").exists());
            let mut reader = ArchiveReader::open(dir.join("set.rar")).unwrap();
            let versions: Vec<_> = reader
                .entries()
                .map(|e| (e.file_version(), e.id()))
                .collect();
            assert_eq!(versions.len(), 3);
            for ((version, id), (want, bytes)) in versions.into_iter().zip([
                (Some(1), &[1][..]),
                (Some(2), &[2][..]),
                (None, &b"latest"[..]),
            ]) {
                assert_eq!(version, want);
                assert_eq!(
                    reader.read_entry(id).unwrap(),
                    bytes,
                    "{format} {cmd} {version:?}"
                );
            }
        }
    }
}

#[test]
fn refresh_compares_to_current_even_with_explicit_rotation() {
    let tmp = make_temp_dir();
    let dir = tmp.path();
    history(dir, "-ma5");
    let before = fs::read(dir.join("set.rar")).unwrap();
    revision(dir, b"older", 3);
    for cmd in ["u", "f"] {
        let out = run_rar(&[cmd, "-ver", "-df", "set.rar", "data"], dir);
        assert_eq!(out.status.code(), Some(10), "{out:?}");
        assert_eq!(fs::read(dir.join("set.rar")).unwrap(), before);
        assert_eq!(fs::read(dir.join("data")).unwrap(), b"older");
    }
}

#[test]
fn a_version_cap_cannot_retire_a_second_live_slot() {
    for format in ["-ma4", "-ma5"] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        for name in ["first", "second"] {
            fs::create_dir(dir.join(name)).unwrap();
            fs::write(dir.join(name).join("data"), name).unwrap();
        }
        ok(
            dir,
            &["a", format, "-ep", "set.rar", "first/data", "second/data"],
        );
        let path = dir.join("set.rar");
        let before = fs::read(&path).unwrap();
        fs::write(dir.join("data"), b"incoming").unwrap();
        let out = run_rar(&["a", "-ver1", "-df", "set.rar", "data"], dir);
        assert!(!out.status.success(), "{format}: {out:?}");
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::read(dir.join("data")).unwrap(), b"incoming");
    }
}

#[test]
fn sync_without_rotation_still_keeps_the_selected_history() {
    for format in ["-ma4", "-ma5"] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        history(dir, format);
        revision(dir, b"latest", 8);
        ok(dir, &["a", "-as", "-df", "set.rar", "data"]);
        let mut reader = ArchiveReader::open(dir.join("set.rar")).unwrap();
        let ids: Vec<_> = reader.entries().map(|e| e.id()).collect();
        assert_eq!(ids.len(), 3, "{format}");
        for (id, bytes) in ids.into_iter().zip([&[1][..], &[2], b"latest"]) {
            assert_eq!(reader.read_entry(id).unwrap(), bytes, "{format}");
        }
    }
}

#[test]
fn versioned_sync_can_replace_the_entire_catalog_without_losing_services() {
    for format in ["-ma4", "-ma5", "-ma7"] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        fs::write(dir.join("note"), b"preserve me").unwrap();
        fs::write(dir.join("old"), b"old").unwrap();
        ok(dir, &["a", format, "-znote", "-hpabc", "set.rar", "old"]);
        for body in [b"first", b"later"] {
            fs::write(dir.join("new"), body).unwrap();
            ok(
                dir,
                &["a", "-as", "-ver1", "-hpabc", "-df", "set.rar", "new"],
            );
            assert!(!dir.join("new").exists());
        }
        let mut reader = ArchiveReader::open_with_password(dir.join("set.rar"), "abc").unwrap();
        assert_eq!(reader.comment().unwrap().unwrap(), b"preserve me");
        assert!(reader.headers_encrypted());
        let ids: Vec<_> = reader.entries().map(|e| e.id()).collect();
        assert_eq!(ids.len(), 2, "{format}");
        assert_eq!(reader.read_entry(ids[0]).unwrap(), b"first");
        assert_eq!(reader.read_entry(ids[1]).unwrap(), b"later");
    }
}

#[test]
fn test_command_reports_dangling_references_even_when_filtered() {
    use rar_rs::{ArchiveWriter, RedirectMember, RedirectType};
    let tmp = make_temp_dir();
    let dir = tmp.path();
    let mut writer = ArchiveWriter::create(dir.join("set.rar")).unwrap();
    writer.add_bytes("regular", b"ok").unwrap();
    writer
        .add_redirect(RedirectMember::new(
            "copy",
            RedirectType::FileCopy,
            "missing",
        ))
        .unwrap();
    writer.finish().unwrap();
    ok(dir, &["t", "set.rar", "regular"]);
    for args in [&["t", "set.rar"][..], &["t", "set.rar", "copy"]] {
        let out = run_rar(args, dir);
        assert!(!out.status.success(), "{args:?}: {out:?}");
    }
}

#[test]
fn references_follow_renames_but_block_target_only_deletion() {
    for option in ["-oi", "-oh"] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        let data = vec![7; 128 * 1024];
        fs::write(dir.join("a"), &data).unwrap();
        fs::hard_link(dir.join("a"), dir.join("b")).unwrap();
        ok(dir, &["a", option, "set.rar", "a", "b"]);
        ok(dir, &["rn", "set.rar", "a", "new"]);
        let path = dir.join("set.rar");
        let reader = ArchiveReader::open(&path).unwrap();
        let link = reader.entries().find(|e| e.name() == "b").unwrap();
        assert_eq!(link.redirect().unwrap().target, "new");
        drop(reader);
        let before = fs::read(&path).unwrap();
        fs::write(dir.join("extra"), b"keep").unwrap();
        for args in [
            &["d", "set.rar", "new"][..],
            &["a", "-as", "-o-", "-t", "-df", "set.rar", "b", "extra"],
        ] {
            let out = run_rar(args, dir);
            assert!(!out.status.success(), "{args:?}: {out:?}");
            assert_eq!(fs::read(&path).unwrap(), before);
            assert_eq!(fs::read(dir.join("extra")).unwrap(), b"keep");
        }
        ok(dir, &["x", "--dest", "out", "set.rar"]);
        assert!(fs::read(dir.join("out/b")).unwrap() == data);
        ok(dir, &["d", "set.rar", "new", "b"]);
        assert!(!path.exists());
    }
}

#[test]
fn flattening_must_not_publish_self_references_even_without_test_after() {
    for flag in ["-oi", "-oh"] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        fs::create_dir(dir.join("sub")).unwrap();
        fs::write(dir.join("a"), vec![3; 128 * 1024]).unwrap();
        fs::hard_link(dir.join("a"), dir.join("sub/a")).unwrap();
        let out = run_rar(&["a", "-ep", flag, "set.rar", "a", "sub/a"], dir);
        assert!(!out.status.success(), "{flag}: {out:?}");
        assert!(!dir.join("set.rar").exists());
    }
}

#[test]
fn mixed_copy_and_hardlink_sources_are_checked_in_dependency_order() {
    for flags in [
        vec!["a", "-oh", "-oi", "-df"],
        vec!["a", "-oh", "-oi", "-df", "-t"],
    ] {
        check_mixed_sources(flags);
    }
}

fn check_mixed_sources(mut args: Vec<&str>) {
    let tmp = make_temp_dir();
    let dir = tmp.path();
    let data = vec![8; 128 * 1024];
    fs::write(dir.join("a"), &data).unwrap();
    fs::write(dir.join("b"), &data).unwrap();
    fs::hard_link(dir.join("b"), dir.join("c")).unwrap();
    args.extend(["set.rar", "a", "b", "c"]);
    ok(dir, &args);
    ok(dir, &["x", "--dest", "out", "set.rar"]);
    for name in ["a", "b", "c"] {
        assert!(!dir.join(name).exists());
        assert!(fs::read(dir.join("out").join(name)).unwrap() == data);
    }
    fs::write(dir.join("out/c"), b"new").unwrap();
    assert_eq!(fs::read(dir.join("out/b")).unwrap(), b"new");
    assert!(fs::read(dir.join("out/a")).unwrap() == data);
}

#[test]
fn unequal_leading_limits_survive_append_and_replacement_with_survivors() {
    for format in ["-ma4", "-ma5"] {
        for (a, b) in [(10, 16), (16, 10)] {
            let tmp = make_temp_dir();
            let dir = tmp.path();
            revision(dir, &vec![1; 42_000], 0);
            ok(
                dir,
                &[
                    "a",
                    format,
                    "-m0",
                    &format!("-v{a}k"),
                    &format!("-v{b}k"),
                    "set.rar",
                    "data",
                ],
            );
            fs::write(dir.join("extra"), b"keep").unwrap();
            revision(dir, &vec![2; 77_000], 1);
            for name in ["extra", "data"] {
                ok(dir, &["a", "-m0", "set.rar", name]);
                let paths = rar_rs::discover_volumes(dir.join("set.rar"));
                let sizes: Vec<_> = paths.iter().map(|p| p.metadata().unwrap().len()).collect();
                assert!(sizes.len() >= 3);
                assert_eq!(sizes[0], a * 1024, "{format} {name}: {sizes:?}");
                assert!(
                    sizes[1..sizes.len() - 1].iter().all(|&n| n == b * 1024),
                    "{format} {name}: {sizes:?}"
                );
                assert!(sizes.last().unwrap() <= &(b * 1024));
            }
        }
    }
}

#[test]
fn inherited_recovery_rows_do_not_ratchet_across_resplits() {
    for format in ["-ma4", "-ma5", "-ma7"] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        fs::write(dir.join("keep"), b"keep").unwrap();
        revision(dir, &vec![0; 41000], 1);
        ok(
            dir,
            &[
                "a", format, "-m0", "-v16k", "-rv1", "set.rar", "keep", "data",
            ],
        );
        for (i, parts) in [4, 3, 4, 3, 4, 3].into_iter().enumerate() {
            let size = if parts == 4 { 58000 } else { 41000 };
            revision(dir, &vec![i as u8; size], i as u64 + 2);
            ok(dir, &["a", "-m0", "-t", "set.rar", "data"]);
            let reader = ArchiveReader::open(dir.join("set.part1.rar")).unwrap();
            let report = reader.volume_ownership_report();
            assert_eq!(report.confirmed_data_paths().len(), parts, "{format} {i}");
            assert_eq!(report.confirmed_recovery_paths().len(), 1, "{format} {i}");
            assert!(report.unconfirmed_recovery_paths().is_empty());
        }
    }
}

#[test]
fn path_replacements_follow_the_same_metadata_switches_as_new_members() {
    for (format, command) in [("-ma5", "u"), ("-ma7", "f")] {
        for flag in ["-tsm-", "-tsm-a", "-tsca", "-ts1", "-ai"] {
            let tmp = make_temp_dir();
            let dir = tmp.path();
            revision(dir, b"old", 1);
            fs::write(dir.join("neighbor"), b"keep".repeat(1000)).unwrap();
            ok(
                dir,
                &[
                    "a", format, "-s", "-ts", "-ow", "set.rar", "data", "neighbor",
                ],
            );
            revision(dir, b"replacement", 2);
            ok(dir, &["a", format, flag, "control.rar", "data"]);
            ok(dir, &[command, flag, "-t", "-df", "set.rar", "data"]);
            assert!(!dir.join("data").exists());
            let properties = |archive: &str, name: &str| {
                let reader = ArchiveReader::open(dir.join(archive)).unwrap();
                let entry = reader.entries().find(|e| e.name() == name).unwrap();
                (
                    entry.attributes(),
                    entry.modified_time(),
                    entry.created_time(),
                    entry.accessed_time().is_some(),
                    entry.owner().map(str::to_owned),
                )
            };
            let written = properties("set.rar", "data");
            assert_eq!(
                written,
                properties("control.rar", "data"),
                "{format} {command} {flag}"
            );
            if flag == "-tsm-a" {
                assert!(written.3, "access time was requested");
                assert_eq!(written.1, None, "atime alone does not imply an epoch mtime");
            }
            let neighbor = properties("set.rar", "neighbor");
            assert!(neighbor.1.is_some() && neighbor.2.is_some() && neighbor.3);
        }
    }
}

#[test]
fn access_times_precede_cleanup_hashes_and_member_reads() {
    use std::time::UNIX_EPOCH;
    let accessed = UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    for format in ["-ma4", "-ma5", "-ma7"] {
        for (cmd, new, solid) in [
            ("a", true, false),
            ("m", true, true),
            ("u", false, false),
            ("f", false, true),
        ] {
            let tmp = make_temp_dir();
            let dir = tmp.path();
            revision(dir, b"old", 1);
            fs::write(dir.join("keep"), b"keep").unwrap();
            let mut args = vec!["a", format];
            if solid {
                args.push("-s");
            }
            args.extend(["set.rar", "keep"]);
            if !new {
                args.push("data");
            }
            ok(dir, &args);
            revision(dir, b"new", 2);
            let data = dir.join("data");
            fs::File::options()
                .write(true)
                .open(&data)
                .unwrap()
                .set_times(fs::FileTimes::new().set_accessed(accessed))
                .unwrap();
            ok(dir, &[cmd, "-tsa", "-df", "set.rar", "data"]);
            assert!(!data.exists());
            let reader = ArchiveReader::open(dir.join("set.rar")).unwrap();
            let entry = reader.entries().find(|e| e.name() == "data").unwrap();
            assert_eq!(entry.accessed_time(), Some(accessed), "{format} {cmd}");
        }
    }
}

#[cfg(unix)]
#[test]
fn path_replacements_use_new_source_permissions_before_deleting_it() {
    use std::os::unix::fs::PermissionsExt;
    for (format, command) in [("-ma5", "f"), ("-ma7", "u")] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        let path = dir.join("data");
        revision(dir, b"old", 1);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        ok(dir, &["a", format, "set.rar", "data"]);
        revision(dir, b"executable", 2);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        ok(dir, &[command, "-ow", "-df", "set.rar", "data"]);
        assert!(!path.exists());
        let reader = ArchiveReader::open(dir.join("set.rar")).unwrap();
        let entry = reader.entries().next().unwrap();
        assert_eq!(entry.attributes() & 0o777, 0o755);
        assert!(entry.owner().is_some());
    }
}

#[cfg(windows)]
#[test]
fn path_refresh_replaces_old_ntfs_streams_with_the_source_streams() {
    let tmp = make_temp_dir();
    let dir = tmp.path();
    revision(dir, b"old", 1);
    fs::write(dir.join("data:old"), b"stale").unwrap();
    set_mtime(&dir.join("data"), Duration::from_secs(1_600_000_000));
    fs::write(dir.join("keep"), b"keep").unwrap();
    ok(dir, &["a", "-ma5", "-os", "set.rar", "data", "keep"]);
    fs::remove_file(dir.join("data:old")).unwrap();
    revision(dir, b"new", 2);
    fs::write(dir.join("data:current"), b"updated").unwrap();
    set_mtime(&dir.join("data"), Duration::from_secs(1_700_000_000));
    ok(dir, &["u", "-os", "set.rar", "data"]);
    ok(dir, &["x", "-os", "--dest", "out", "set.rar"]);
    assert_eq!(fs::read(dir.join("out/data")).unwrap(), b"new");
    assert_eq!(fs::read(dir.join("out/data:current")).unwrap(), b"updated");
    assert!(!dir.join("out/data:old").exists());
    assert_eq!(fs::read(dir.join("out/keep")).unwrap(), b"keep");
}

#[test]
fn header_password_is_a_read_credential_on_non_write_commands() {
    use crate::support::{RAR_CLI, UNRAR_CLI};
    for format in ["-ma4", "-ma5"] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        revision(dir, b"data", 1);
        fs::write(dir.join("keep"), b"other").unwrap();
        ok(dir, &["a", format, "-hpabc", "set.rar", "data", "keep"]);
        for bin in [RAR_CLI, UNRAR_CLI] {
            for (args, code) in [
                (&["t", "-hpabc"][..], 0),
                (&["-hpbad", "t", "-pabc"], 0),
                (&["-pbad", "t", "-hpabc"], 0),
                (&["t", "-hpbad", "-hpabc"], 0),
                (&["t", "-hpabc", "-p-"], 11),
                (&["t", "-pabc", "-hpbad"], 11),
                (&["t"], 12),
            ] {
                let out = std::process::Command::new(bin)
                    .current_dir(dir)
                    .args(args)
                    .arg("set.rar")
                    .output()
                    .unwrap();
                assert_eq!(
                    out.status.code(),
                    Some(code),
                    "{bin} {format} {args:?} {out:?}"
                );
            }
        }
        ok(dir, &["lb", "-hpabc", "set.rar"]);
        ok(dir, &["rn", "-hpabc", "set.rar", "data", "renamed"]);
        ok(dir, &["d", "-hpabc", "set.rar", "renamed"]);
        ok(dir, &["ch", "-hpabc", "-cu", "set.rar"]);
        ok(dir, &["k", "-hpabc", "set.rar"]);
        ok(dir, &["t", "-pabc", "set.rar"]);
        ok(dir, &["a", format, "plain.rar", "data"]);
        ok(dir, &["rn", "-hpabc", "plain.rar", "data", "renamed"]);
        ok(dir, &["t", "plain.rar"]);
    }
}

#[test]
fn encrypted_legacy_set_can_be_edited_by_its_missing_base_name() {
    let tmp = make_temp_dir();
    let dir = tmp.path();
    let bytes = (0..40_000).map(|n| n as u8).collect::<Vec<_>>();
    fs::write(dir.join("data"), &bytes).unwrap();
    fs::write(dir.join("gone"), b"delete").unwrap();
    ok(
        dir,
        &[
            "a", "-ma4", "-m0", "-v16k", "-hpabc", "set.rar", "data", "gone",
        ],
    );
    assert!(!dir.join("set.rar").exists());
    ok(dir, &["rn", "-hpabc", "set.rar", "data", "renamed"]);
    ok(dir, &["d", "-hpabc", "set.rar", "gone"]);
    ok(dir, &["t", "-hpabc", "set.rar"]);
    assert!(!dir.join("set.rar").exists());
    assert!(!run_rar(&["lb", "-p-", "set.rar"], dir).status.success());
    ok(dir, &["x", "-hpabc", "--dest", "out", "set.rar"]);
    assert_eq!(fs::read(dir.join("out/renamed")).unwrap(), bytes);
    assert!(!dir.join("out/gone").exists());
}

#[test]
fn short_tail_never_becomes_the_next_volume_limit() {
    for format in ["-ma5", "-ma7", "-ma4", "-ma2", "-ma15"] {
        for cmd in ["u", "a", "f"] {
            let tmp = make_temp_dir();
            let dir = tmp.path();
            revision(dir, &vec![1; 41_000], 0);
            ok(dir, &["a", format, "-m0", "-v16k", "set.rar", "data"]);
            for (i, size) in [80_000, 31_000, 80_000, 31_000, 80_000]
                .into_iter()
                .enumerate()
            {
                let data = vec![i as u8; size];
                revision(dir, &data, i as u64 + 1);
                ok(dir, &[cmd, "-m0", "set.rar", "data"]);
                let paths = rar_rs::discover_volumes(dir.join("set.rar"));
                let sizes: Vec<_> = paths.iter().map(|p| p.metadata().unwrap().len()).collect();
                assert_eq!(
                    paths.len(),
                    size.div_ceil(16384),
                    "{format} {cmd} {i}: {sizes:?}"
                );
                assert!(
                    sizes.iter().all(|&n| n <= 16384),
                    "{format} {cmd}: {sizes:?}"
                );
                let mut reader = ArchiveReader::open(&paths[0]).unwrap();
                let id = reader.unique_entry("data").unwrap();
                assert!(reader.read_entry(id).unwrap() == data);
            }
        }
    }
}
