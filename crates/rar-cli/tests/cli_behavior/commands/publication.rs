//! The five archive-writing verbs have one publication boundary. Exercise
//! failures after writing as well as failures while preparing a new archive.
use crate::support::{make_temp_dir, run_rar, set_mtime};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

fn snapshot(dir: &Path) -> BTreeMap<OsString, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            assert!(
                entry.file_type().unwrap().is_file(),
                "leftover stage: {entry:?}"
            );
            (entry.file_name(), fs::read(entry.path()).unwrap())
        })
        .collect()
}

fn ok(dir: &Path, args: &[&str]) {
    let out = run_rar(args, dir);
    assert!(out.status.success(), "{args:?}: {out:?}");
}

#[test]
fn recursive_input_skips_registered_stages_but_keeps_user_tmp_directories() {
    use rar_rs::internal::staging::PreparedVolumeSet;
    for mask in ["*", ".", "*/*"] {
        let temp = make_temp_dir();
        let dir = temp.path();
        let (target, _) =
            PreparedVolumeSet::prepare(&dir.join("set.rar"), |p| rar_rs::ArchiveReader::open(p))
                .unwrap();
        let stage = target.stage().unwrap();
        fs::write(stage.path(), b"unfinished").unwrap();
        let user = dir.join(".mine.tmp");
        fs::create_dir(&user).unwrap();
        fs::write(user.join("keep"), b"user data").unwrap();
        // A copied registration is not proof of this directory's identity.
        fs::copy(
            stage.path().with_file_name(".rar-rs.stage"),
            user.join(".rar-rs.stage"),
        )
        .unwrap();
        ok(dir, &["a", "-r", "new.rar", mask]);
        let names = run_rar(&["lb", "new.rar"], dir);
        let listing = String::from_utf8_lossy(&names.stdout);
        assert!(listing.contains("keep"), "{mask}: {listing}");
        assert!(!listing.contains(".set.tmp"), "{mask}: {listing}");
        assert_eq!(fs::read(stage.path()).unwrap(), b"unfinished");
    }
}

#[test]
fn failed_verification_keeps_every_old_byte_and_source() {
    for verb in ["a", "m", "mf", "u", "f"] {
        let temp = make_temp_dir();
        let dir = temp.path();
        let archive = dir.join("set.rar");
        let changed = dir.join("changed");
        fs::write(dir.join("keep"), b"preserve this stored payload").unwrap();
        fs::write(&changed, b"old").unwrap();
        set_mtime(&changed, Duration::from_secs(1_000_000_000));
        ok(dir, &["a", "-m0", "set.rar", "keep", "changed"]);
        // Leave the headers readable so only the requested final -t sees
        // the damaged payload of a member not selected for replacement.
        let mut bytes = fs::read(&archive).unwrap();
        let offset = bytes.windows(8).position(|w| w == b"preserve").unwrap();
        bytes[offset] ^= 1;
        fs::write(&archive, bytes).unwrap();
        fs::write(&changed, b"new").unwrap();
        let before = snapshot(dir);
        let out = run_rar(
            &[verb, "-t", "-df", "-log=done.log", "set.rar", "changed"],
            dir,
        );
        assert!(!out.status.success(), "{verb}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("test failed"),
            "{verb}: {out:?}"
        );
        assert_eq!(snapshot(dir), before, "{verb}");
    }
}

#[test]
fn retained_split_failures_preserve_ciphertext_and_sources() {
    for checksum in ["-htc", "-htb"] {
        let temp = make_temp_dir();
        let dir = temp.path();
        fs::write(dir.join("keep"), vec![0x57; 600_013]).unwrap();
        fs::write(dir.join("add"), b"do not delete").unwrap();
        ok(
            dir,
            &[
                "a", "-m0", "-pabc", checksum, "-v192k", "-qo+", "set.rar", "keep",
            ],
        );
        let reject = |flags: &[&str]| {
            let before = snapshot(dir);
            let mut args = vec!["a", "-df"];
            args.extend_from_slice(flags);
            args.extend(["set.rar", "add"]);
            let out = run_rar(&args, dir);
            assert!(!out.status.success(), "{checksum} {flags:?}: {out:?}");
            assert_eq!(snapshot(dir), before, "{checksum} {flags:?}");
        };
        reject(&["-pwrong"]);
        // Middle fragments carry a packed checksum; reject a mismatch
        // even without -t, before the new set can acquire fresh checksums.
        let middle = dir.join("set.part2.rar");
        let mut bytes = fs::read(&middle).unwrap();
        bytes[4096] ^= 1;
        fs::write(&middle, &bytes).unwrap();
        reject(&["-pabc"]);
        bytes[4096] ^= 1;
        fs::write(&middle, bytes).unwrap();
        // The last header authenticates the complete decoded member.
        // The staged -t must read that payload, not just check fragments.
        let last = dir.join("set.part4.rar");
        let mut bytes = fs::read(&last).unwrap();
        bytes[4096] ^= 1;
        fs::write(last, bytes).unwrap();
        reject(&["-pabc", "-t"]);
        fs::OpenOptions::new()
            .write(true)
            .open(&middle)
            .unwrap()
            .set_len(4096)
            .unwrap();
        reject(&["-pabc"]);
    }
}

#[test]
fn unavailable_comment_never_publishes_a_partial_result() {
    for existing in [false, true] {
        let temp = make_temp_dir();
        let dir = temp.path();
        fs::write(dir.join("file"), b"old").unwrap();
        if existing {
            ok(dir, &["a", "set.rar", "file"]);
        }
        fs::write(dir.join("file"), b"new").unwrap();
        let before = snapshot(dir);
        let out = run_rar(&["a", "-df", "-zabsent", "set.rar", "file"], dir);
        assert_eq!(out.status.code(), Some(6), "{out:?}");
        assert_eq!(snapshot(dir), before);
    }
}

#[test]
fn failed_lock_keeps_volume_and_recovery_sets_together() {
    for existing in [false, true] {
        let temp = make_temp_dir();
        let dir = temp.path();
        fs::write(dir.join("data"), [42; 6000]).unwrap();
        if existing {
            ok(dir, &["a", "-m0", "-v2k", "-rv1", "set.rar", "data"]);
        }
        fs::write(dir.join("data"), [21; 7000]).unwrap();
        let before = snapshot(dir);
        let out = run_rar(
            &["a", "-k", "-m0", "-v2k", "-rv1", "-df", "set.rar", "data"],
            dir,
        );
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("lock"),
            "{out:?}"
        );
        assert_eq!(snapshot(dir), before);
    }
}

#[test]
fn staged_metadata_uses_final_name_and_applies_time_last() {
    for verb in ["a", "u", "f"] {
        let temp = make_temp_dir();
        let dir = temp.path();
        let file = dir.join("file");
        let archive = dir.join("set.rar");
        let stamp = Duration::from_secs(1_000_000_000);
        fs::write(&file, b"old").unwrap();
        set_mtime(&file, stamp);
        ok(dir, &["a", "set.rar", "file"]);
        set_mtime(&archive, stamp);
        fs::write(&file, b"new bytes").unwrap();
        fs::write(dir.join("comment"), b"new comment").unwrap();
        ok(
            dir,
            &[
                verb,
                "-ams",
                "-tk",
                "-zcomment",
                "-t",
                "-df",
                "set.rar",
                "file",
            ],
        );
        assert!(!file.exists());
        assert_eq!(
            archive.metadata().unwrap().modified().unwrap(),
            UNIX_EPOCH + stamp
        );
        let mut reader = rar_rs::ArchiveReader::open(&archive).unwrap();
        assert_eq!(reader.archive_origin().unwrap().unwrap().name, "set.rar");
        assert_eq!(reader.comment().unwrap().unwrap(), b"new comment");
        let id = reader.unique_entry("file").unwrap();
        assert_eq!(reader.read_entry(id).unwrap(), b"new bytes");
    }
}

#[test]
fn comment_resplit_publishes_every_final_volume_before_deletion() {
    for (size, count) in [(3280, 3), (17200, 10)] {
        let temp = make_temp_dir();
        let dir = temp.path();
        let payload = vec![42; size];
        fs::write(dir.join("a"), &payload).unwrap();
        fs::write(dir.join("c"), [b'C'; 900]).unwrap();
        ok(
            dir,
            &[
                "a",
                "-m0",
                "-v2k",
                "-rv1",
                "-zc",
                "-ams",
                "-t",
                "-log=parts",
                "-df",
                "set.rar",
                "a",
            ],
        );
        let volumes = rar_rs::discover_volumes(dir.join("set.rar"));
        assert_eq!(volumes.len(), count);
        let logged = fs::read_to_string(dir.join("parts")).unwrap();
        assert_eq!(logged.lines().count(), count);
        for (path, name) in volumes.iter().zip(logged.lines()) {
            assert_eq!(path, &dir.join(name));
            let mut reader = rar_rs::ArchiveReader::open(path).unwrap();
            assert_eq!(reader.archive_origin().unwrap().unwrap().name, name);
        }
        assert!(!dir.join("a").exists());
        let mut reader = rar_rs::ArchiveReader::open(&volumes[0]).unwrap();
        assert_eq!(reader.confirmed_volume_paths().len(), count + 1);
        assert_eq!(reader.comment().unwrap().unwrap(), [b'C'; 900]);
        let id = reader.unique_entry("a").unwrap();
        assert_eq!(reader.read_entry(id).unwrap(), payload);
    }
}

#[test]
fn error_log_does_not_modify_inputs_or_create_a_failed_archive() {
    for existing in [false, true] {
        let temp = make_temp_dir();
        let dir = temp.path();
        fs::write(dir.join("data"), b"contents").unwrap();
        if existing {
            ok(dir, &["a", "set.rar", "data"]);
        }
        let before = snapshot(dir);
        for log in ["-ilogset.rar", "-ilogdata"] {
            for option in ["-zabsent", "-mdnonsense"] {
                let out = run_rar(&["a", "-df", option, log, "set.rar", "data"], dir);
                assert!(!out.status.success(), "{out:?}");
                assert_eq!(snapshot(dir), before, "{log} {option}");
            }
        }
    }
}

#[test]
fn log_does_not_overwrite_an_explicit_sfx_module_or_comment() {
    for (option, log) in [("-sfxstub.sfx", "-log=stub.sfx"), ("-znote", "-log=note")] {
        let temp = make_temp_dir();
        let dir = temp.path();
        fs::write(dir.join("src"), b"source").unwrap();
        fs::write(dir.join("stub.sfx"), b"module").unwrap();
        crate::support::secure_module(&dir.join("stub.sfx"));
        fs::write(dir.join("note"), b"comment").unwrap();
        let out = run_rar(&["a", "-df", option, log, "set.rar", "src"], dir);
        assert_eq!(out.status.code(), Some(9), "{out:?}");
        assert_eq!(fs::read(dir.join("stub.sfx")).unwrap(), b"module");
        assert_eq!(fs::read(dir.join("note")).unwrap(), b"comment");
        assert_eq!(fs::read(dir.join("src")).unwrap(), b"source");
    }
}

#[test]
fn log_alias_cannot_truncate_a_source_before_cleanup() {
    let temp = make_temp_dir();
    let dir = temp.path();
    fs::write(dir.join("data"), b"contents").unwrap();
    fs::hard_link(dir.join("data"), dir.join("alias")).unwrap();
    let out = run_rar(&["m", "-log=alias", "set.rar", "data"], dir);
    assert_eq!(out.status.code(), Some(9), "{out:?}");
    assert_eq!(fs::read(dir.join("data")).unwrap(), b"contents");
    assert!(dir.join("set.rar").is_file());
}

#[test]
fn log_failure_after_commit_preserves_sources_but_does_not_revert_output() {
    let temp = make_temp_dir();
    let dir = temp.path();
    fs::write(dir.join("data"), b"contents").unwrap();
    let result = run_rar(&["m", "-t", "-log=absent/log", "set.rar", "data"], dir);
    assert_eq!(result.status.code(), Some(9), "{result:?}");
    assert_eq!(fs::read(dir.join("data")).unwrap(), b"contents");
    let mut reader = rar_rs::ArchiveReader::open(dir.join("set.rar")).unwrap();
    let id = reader.unique_entry("data").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), b"contents");
}
