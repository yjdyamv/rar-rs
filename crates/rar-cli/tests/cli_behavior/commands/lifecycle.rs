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
    let tmp = make_temp_dir();
    let dir = tmp.path();
    let data = vec![8; 128 * 1024];
    fs::write(dir.join("a"), &data).unwrap();
    fs::write(dir.join("b"), &data).unwrap();
    fs::hard_link(dir.join("b"), dir.join("c")).unwrap();
    ok(dir, &["a", "-oh", "-oi", "-df", "set.rar", "a", "b", "c"]);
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
