//! Reopen the same archive after every operation. In particular, do not use
//! the previous extraction directory: a skipped member could still be there.
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use rar_rs::{ArchiveReader, ArchiveVersion};

use crate::support::{rar_bin, rar4_623_bin, run, set_mtime, temp_dir, unrar_bin};

const OURS: &str = env!("CARGO_BIN_EXE_rar");
const ARCHIVE: &str = "set.rar";

fn execute(tool: &Path, dir: &Path, args: &[&str]) {
    let (ok, output) = run(Command::new(tool).current_dir(dir).args(args));
    assert!(ok, "{} {args:?}: {output}", tool.display());
}

fn check(
    unrar: &Path,
    dir: &Path,
    expected: &BTreeMap<&str, Vec<u8>>,
    version: ArchiveVersion,
    step: &[&str],
) {
    let mut archive = ArchiveReader::open(dir.join(ARCHIVE)).unwrap();
    assert_eq!(archive.container_version(), version, "{step:?}");
    assert_eq!(
        archive.entries().len(),
        expected.len(),
        "{version:?} {step:?}"
    );
    let out = temp_dir();
    let (ok, message) = run(Command::new(unrar)
        .current_dir(dir)
        .args(["x", "-idq", "-y", ARCHIVE])
        .arg(out.path()));
    assert!(ok, "{version:?} {step:?}: {message}");
    assert_eq!(fs::read_dir(out.path()).unwrap().count(), expected.len());
    for (&name, bytes) in expected {
        let id = archive.unique_entry(name).unwrap();
        let local = archive.read_entry(id).unwrap();
        let external = fs::read(out.path().join(name)).unwrap();
        assert!(
            local == *bytes && external == *bytes,
            "{version:?} {step:?}: {name}"
        );
    }
}

fn lifecycle(producer: &Path, switches: &[&str], version: ArchiveVersion, unrar: &Path) {
    let tmp = temp_dir();
    let dir = tmp.path();
    let mut expected = BTreeMap::from([
        ("keep", b"unchanged\n".repeat(900)),
        ("old", b"first revision\n".repeat(700)),
    ]);
    for (&name, bytes) in &expected {
        fs::write(dir.join(name), bytes).unwrap();
        set_mtime(&dir.join(name), Duration::from_secs(1_600_000_000));
    }
    let create = [&["a", "-idq"], switches, &[ARCHIVE, "keep", "old"]].concat();
    execute(producer, dir, &create);
    check(unrar, dir, &expected, version, &create);

    let ours = Path::new(OURS);
    fs::write(dir.join("added"), b"pending").unwrap();
    if version == ArchiveVersion::V14 {
        let path = dir.join(ARCHIVE);
        let before = fs::read(&path).unwrap();
        for args in [
            &["a", "-df", ARCHIVE, "added"][..],
            &["rn", ARCHIVE, "old", "new"],
            &["d", ARCHIVE, "keep"],
        ] {
            let out = Command::new(ours)
                .current_dir(dir)
                .args(args)
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(4), "{args:?}: {out:?}");
            assert!(fs::read(&path).unwrap() == before, "{args:?}");
        }
        assert_eq!(fs::read(dir.join("added")).unwrap(), b"pending");
        return;
    }
    let edit = |args: &[&str], files: &BTreeMap<&str, Vec<u8>>| {
        execute(ours, dir, args);
        check(unrar, dir, files, version, args);
    };
    expected.insert("added", b"pending".to_vec());
    edit(&["a", ARCHIVE, "added"], &expected);

    let changed = b"second revision\n".repeat(800);
    fs::write(dir.join("old"), &changed).unwrap();
    set_mtime(&dir.join("old"), Duration::from_secs(1_610_000_000));
    expected.insert("old", changed);
    edit(&["u", ARCHIVE, "old"], &expected);

    let renamed = expected.remove("old").unwrap();
    expected.insert("new", renamed);
    edit(&["rn", ARCHIVE, "old", "new"], &expected);

    expected.remove("added");
    edit(&["d", ARCHIVE, "added"], &expected);

    let latest = b"third revision\n".repeat(600);
    fs::write(dir.join("new"), &latest).unwrap();
    set_mtime(&dir.join("new"), Duration::from_secs(1_620_000_000));
    expected.insert("new", latest);
    edit(&["f", ARCHIVE, "new"], &expected);
}

#[test]
fn local_generations_survive_repeated_edits_or_reject_them_unchanged() {
    let Some(unrar) = unrar_bin() else { return };
    for (format, version) in [
        ("-ma14", ArchiveVersion::V14),
        ("-ma15", ArchiveVersion::V15),
        ("-ma2", ArchiveVersion::V20),
        ("-ma4", ArchiveVersion::V29),
        ("-ma5", ArchiveVersion::V50),
        ("-ma7", ArchiveVersion::V70),
    ] {
        lifecycle(Path::new(OURS), &[format], version, &unrar);
    }
}

/// A hash-only original has no member CRC to carry across the re-split.
/// UnRAR prefers the hash if both are present, so also check our own `-t`.
#[test]
fn appending_to_official_split_blake2_preserves_hash_only_members() {
    let (Some(rar), Some(unrar)) = (rar_bin(), unrar_bin()) else {
        return;
    };
    for credential in [None, Some("-pabc"), Some("-hpabc")] {
        let tmp = temp_dir();
        let dir = tmp.path();
        let data = b"keep this member".repeat(9100);
        fs::write(dir.join("keep"), &data).unwrap();
        fs::write(dir.join("new"), b"added").unwrap();
        let mut create = vec!["a", "-idq", "-m0", "-htb", "-v32k", "-qo+"];
        create.extend(credential);
        create.extend([ARCHIVE, "keep"]);
        execute(&rar, dir, &create);
        let mut append = vec!["a", "-m0", "-t", "-df"];
        append.extend(credential);
        append.extend([ARCHIVE, "new"]);
        execute(Path::new(OURS), dir, &append);
        assert!(!dir.join("new").exists());
        let out = temp_dir();
        let (ok, message) = run(Command::new(&unrar)
            .current_dir(dir)
            .args(["x", "-idq", "-y", "-pabc", "set.part1.rar"])
            .arg(out.path()));
        assert!(ok, "{credential:?}: {message}");
        assert!(fs::read(out.path().join("keep")).unwrap() == data);
        assert_eq!(fs::read(out.path().join("new")).unwrap(), b"added");
    }
}

#[test]
fn plain_update_of_official_version_chain_preserves_every_old_payload() {
    let (Some(rar), Some(unrar)) = (rar_bin(), unrar_bin()) else {
        return;
    };
    let tmp = temp_dir();
    let dir = tmp.path();
    let data = dir.join("data");
    for i in 1..=3 {
        fs::write(&data, [i]).unwrap();
        set_mtime(
            &data,
            Duration::from_secs(1_600_000_000 + 10 * u64::from(i)),
        );
        execute(&rar, dir, &["a", "-idq", "-ver2", ARCHIVE, "data"]);
    }
    fs::write(&data, b"latest").unwrap();
    set_mtime(&data, Duration::from_secs(1_610_000_000));
    execute(Path::new(OURS), dir, &["u", "-df", "-t", ARCHIVE, "data"]);
    assert!(!data.exists());
    for versions in [false, true] {
        let out = temp_dir();
        let mut cmd = Command::new(&unrar);
        cmd.current_dir(dir).args(["x", "-idq", "-y"]);
        if versions {
            cmd.arg("-ver");
        }
        let (ok, message) = run(cmd.arg(ARCHIVE).arg(out.path()));
        assert!(ok, "{message}");
        assert_eq!(fs::read(out.path().join("data")).unwrap(), b"latest");
        assert_eq!(
            fs::read_dir(out.path()).unwrap().count(),
            if versions { 3 } else { 1 }
        );
        if versions {
            for i in 1..=2 {
                assert_eq!(fs::read(out.path().join(format!("data;{i}"))).unwrap(), [i]);
            }
        }
    }
}

#[test]
#[cfg(any(unix, windows))]
fn renamed_encrypted_split_references_extract_to_empty_directories() {
    let (Some(rar), Some(unrar)) = (rar_bin(), unrar_bin()) else {
        return;
    };
    for producer in [Path::new(OURS), &rar] {
        for flag in ["-oi", "-oh"] {
            let tmp = temp_dir();
            let dir = tmp.path();
            let data = vec![42; 128 * 1024];
            fs::write(dir.join("a"), &data).unwrap();
            fs::hard_link(dir.join("a"), dir.join("b")).unwrap();
            execute(
                producer,
                dir,
                &[
                    "a", "-idq", "-hpabc", "-m0", "-v32k", flag, ARCHIVE, "a", "b",
                ],
            );
            let paths = rar_rs::discover_volumes(dir.join(ARCHIVE));
            assert!(paths.len() > 1);
            let reader = ArchiveReader::open_with_password(&paths[0], "abc").unwrap();
            let link = reader
                .entries()
                .find(|e| e.is_redirect())
                .expect("missing reference");
            let target = link.redirect().unwrap().target;
            let name = link.name().to_owned();
            drop(reader);
            let first = paths[0].file_name().unwrap().to_str().unwrap();
            execute(
                Path::new(OURS),
                dir,
                &["rn", "-pabc", first, &target, "renamed"],
            );
            // The official producer estimates the width before deduplication;
            // the rewrite uses the actual final count (part01 -> part1).
            let final_paths = rar_rs::discover_volumes(dir.join(ARCHIVE));
            let out = temp_dir();
            let (ok, message) = run(Command::new(&unrar)
                .current_dir(dir)
                .args(["x", "-idq", "-pabc", "-y"])
                .arg(&final_paths[0])
                .arg(out.path()));
            assert!(ok, "{flag}: {message}");
            let renamed = out.path().join("renamed");
            let linked = out.path().join(name);
            assert!(fs::read(&renamed).unwrap() == data);
            assert!(fs::read(&linked).unwrap() == data);
            fs::write(renamed, b"change").unwrap();
            assert_eq!(fs::read(linked).unwrap() == b"change", flag == "-oh");
        }
    }
}

#[cfg(unix)]
#[test]
fn official_extraction_restores_the_replacement_mode_not_the_old_one() {
    use std::os::unix::fs::PermissionsExt;
    let Some(unrar) = unrar_bin() else { return };
    for (format, cmd, mode) in [
        ("-ma4", "m", "-s"),
        ("-ma5", "u", "-s"),
        ("-ma7", "f", "-m0"),
    ] {
        let tmp = temp_dir();
        let dir = tmp.path();
        let path = dir.join("script");
        fs::write(&path, b"old".repeat(1024)).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        set_mtime(&path, Duration::from_secs(1_600_000_000));
        fs::write(dir.join("keep"), b"old".repeat(1000)).unwrap();
        execute(
            Path::new(OURS),
            dir,
            &["a", format, mode, "-hpabc", ARCHIVE, "script", "keep"],
        );
        let new_data = b"new".repeat(2000);
        fs::write(&path, &new_data).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        set_mtime(&path, Duration::from_secs(1_700_000_000));
        let accessed = std::time::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
        fs::File::open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_accessed(accessed))
            .unwrap();
        execute(
            Path::new(OURS),
            dir,
            &[cmd, "-hpabc", "-tsca", "-df", "-t", ARCHIVE, "script"],
        );
        assert!(!path.exists());
        execute(&unrar, dir, &["x", "-tsa", "-pabc", "-y", ARCHIVE, "out/"]);
        let script = dir.join("out/script");
        // Inspect before reading the extracted payload changes its atime.
        let meta = script.metadata().unwrap();
        assert_eq!(meta.accessed().unwrap(), accessed, "{format} {cmd}");
        assert_eq!(fs::read(&script).unwrap(), new_data);
        assert_eq!(meta.permissions().mode() & 0o777, 0o755);
        assert_eq!(
            meta.modified().unwrap(),
            std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
        );
        assert_eq!(fs::read(dir.join("out/keep")).unwrap(), b"old".repeat(1000));
    }
}

#[test]
fn retained_store_and_directory_do_not_fake_a_solid_window() {
    let Some(unrar) = unrar_bin() else { return };
    let ours = Path::new(OURS);
    for format in ["-ma15", "-ma2", "-ma4", "-ma5", "-ma7"] {
        let tmp = temp_dir();
        let dir = tmp.path();
        fs::create_dir(dir.join("folder")).unwrap();
        fs::write(dir.join("small"), b"x").unwrap();
        let payload = b"compressed data".repeat(1000);
        for file in ["first", "second"] {
            fs::write(dir.join(file), &payload).unwrap();
        }
        execute(ours, dir, &["a", format, "-m1", ARCHIVE, "small", "folder"]);
        execute(
            ours,
            dir,
            &["a", "-s", "-m1", "-t", ARCHIVE, "first", "second"],
        );
        let reader = ArchiveReader::open(dir.join(ARCHIVE)).unwrap();
        assert!(reader.is_solid(), "{format}");
        execute(&unrar, dir, &["x", "-y", ARCHIVE, "out/"]);
        assert!(dir.join("out/folder").is_dir(), "{format}");
        assert_eq!(fs::read(dir.join("out/small")).unwrap(), b"x");
        for file in ["first", "second"] {
            assert!(
                fs::read(dir.join("out").join(file)).unwrap() == payload,
                "{format} {file}"
            );
        }
    }
}

#[test]
fn replacing_the_first_rar15_solid_file_promotes_its_stored_successor() {
    let Some(unrar) = unrar_bin() else { return };
    let tmp = temp_dir();
    let dir = tmp.path();
    let ours = Path::new(OURS);
    let data = b"old compressed".repeat(300);
    fs::write(dir.join("a"), &data).unwrap();
    fs::write(dir.join("b"), b"x").unwrap();
    fs::write(dir.join("c"), &data).unwrap();
    execute(
        ours,
        dir,
        &["a", "-ma15", "-ds", "-s", "-m1", ARCHIVE, "a", "b", "c"],
    );
    let reader = ArchiveReader::open(dir.join(ARCHIVE)).unwrap();
    let middle = reader.entries().nth(1).unwrap();
    assert_eq!((middle.name(), middle.method()), ("b", 0));
    drop(reader);
    fs::write(dir.join("a"), b"new").unwrap();
    execute(ours, dir, &["a", "-m1", "-df", "-t", ARCHIVE, "a"]);
    execute(&unrar, dir, &["x", "-y", ARCHIVE, "out/"]);
    assert_eq!(fs::read(dir.join("out/a")).unwrap(), b"new");
    assert_eq!(fs::read(dir.join("out/b")).unwrap(), b"x");
    assert_eq!(fs::read(dir.join("out/c")).unwrap(), data);
}

#[test]
fn official_encrypted_solid_members_survive_windowed_repacking() {
    let (Some(rar), Some(unrar)) = (rar_bin(), unrar_bin()) else {
        return;
    };
    let ours = Path::new(OURS);
    for split in [false, true] {
        let tmp = temp_dir();
        let dir = tmp.path();
        // More than one encoder window plus an incompressible last window.
        // The first and third files share data with the large middle member.
        let pattern = b"long solid member".repeat(300000);
        let mut middle = pattern.clone();
        let mut seed = 107u64;
        middle.extend((0..600_017).map(|_| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 32) as u8
        }));
        fs::write(dir.join("a"), &pattern[..16384]).unwrap();
        fs::write(dir.join("b"), &middle).unwrap();
        fs::write(dir.join("c"), &pattern[..65536]).unwrap();
        let mut args = vec![
            "a", "-idq", "-s", "-ds", "-hpabc", "-m1", "-md1m", "-htb", "-qo+",
        ];
        if split {
            args.push("-v256k");
        }
        args.extend([ARCHIVE, "a", "b", "c"]);
        execute(&rar, dir, &args);
        let first = || rar_rs::discover_volumes(dir.join(ARCHIVE))[0].clone();
        let reader = ArchiveReader::open_with_password(first(), "abc").unwrap();
        assert!(reader.entries().nth(1).unwrap().comp_solid());
        drop(reader);
        let (ok, message) = run(Command::new(ours)
            .current_dir(dir)
            .args(["d", "-pabc"])
            .arg(first())
            .arg("a"));
        assert!(ok, "{message}");
        assert_eq!(rar_rs::discover_volumes(dir.join(ARCHIVE)).len() > 1, split);
        let (ok, message) = run(Command::new(&unrar)
            .current_dir(dir)
            .args(["x", "-pabc", "-y"])
            .arg(first())
            .arg("out/"));
        assert!(ok, "{message}");
        assert!(!dir.join("out/a").exists());
        assert!(fs::read(dir.join("out/b")).unwrap() == middle);
        assert!(fs::read(dir.join("out/c")).unwrap() == pattern[..65536]);
    }
}

#[test]
fn official_solid_archives_survive_repeated_edits() {
    let Some(unrar) = unrar_bin() else { return };
    if let Some(rar) = rar_bin() {
        lifecycle(&rar, &["-s"], ArchiveVersion::V50, &unrar);
    }
    if let Some(rar) = rar4_623_bin() {
        lifecycle(&rar, &["-ma4", "-s"], ArchiveVersion::V29, &unrar);
    }
}
