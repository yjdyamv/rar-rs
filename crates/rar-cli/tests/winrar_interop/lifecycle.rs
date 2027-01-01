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
