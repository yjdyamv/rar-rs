//! `ch`/`cw` on a volume set with a missing part.
//!
//! WinRAR rewrites only the volume it is given (`ch -rr`, `ch -z`), so a set
//! stays editable even when a later part is gone. The other volumes must stay
//! byte-identical, and the split chain must survive: `t` still refuses the set
//! with "Cannot find volume" afterwards.

use std::path::{Path, PathBuf};

use crate::support::{RAR_CLI, make_temp_dir};

/// Payload for the fixture: cheap, deterministic, incompressible enough that
/// `-m0` still needs several volumes at `-v40k`.
fn payload() -> Vec<u8> {
    (0..200_000u32).map(|i| (i % 251) as u8).collect()
}

fn run(dir: &Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(RAR_CLI)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn parts(dir: &Path, base: &str) -> Vec<PathBuf> {
    let mut parts: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            name.starts_with(base) && name.ends_with(".rar")
        })
        .collect();
    parts.sort();
    parts
}

/// Build the fixture and delete the third part: the set keeps its first two
/// volumes and any volume after the gap.
fn gap_set(dir: &Path, name: &str, format: &[&str]) -> PathBuf {
    std::fs::write(dir.join("big.bin"), payload()).unwrap();
    let mut args = vec!["a", "-idq", "-m0", "-v40k"];
    args.extend_from_slice(format);
    args.extend_from_slice(&[name, "big.bin"]);
    let created = run(dir, &args);
    assert!(created.status.success(), "create {name}: {created:?}");
    let parts = parts(dir, &name.replace(".rar", ".part"));
    assert!(parts.len() >= 4, "expected several volumes, got {parts:?}");
    std::fs::remove_file(&parts[2]).unwrap();
    parts[0].clone()
}

fn snapshot_others(dir: &Path, base: &str, keep: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    parts(dir, base)
        .into_iter()
        .filter(|path| path != keep)
        .map(|path| {
            let bytes = std::fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect()
}

#[test]
fn cli_change_recovery_on_a_gap_volume_set_edits_only_that_volume() {
    let dir = make_temp_dir();
    for (name, format) in [("r5.rar", &[][..]), ("r4.rar", &["-ma4"][..])] {
        let first = gap_set(dir.path(), name, format);
        let base = name.replace(".rar", ".part");
        let before = snapshot_others(dir.path(), &base, &first);
        let first_before = std::fs::metadata(&first).unwrap().len();

        let changed = run(
            dir.path(),
            &["ch", "-idq", "-rr5%", first.to_str().unwrap()],
        );
        assert_eq!(
            changed.status.code(),
            Some(0),
            "{name}: ch -rr on a gap set: {changed:?}"
        );
        let first_after = std::fs::metadata(&first).unwrap().len();
        assert!(
            first_after > first_before,
            "{name}: the record must grow the volume ({first_before} -> {first_after})"
        );
        for (path, bytes) in before {
            assert_eq!(
                std::fs::read(&path).unwrap(),
                bytes,
                "{name}: {} must stay byte-identical",
                path.display()
            );
        }

        // The record is inside the opened volume, not a repair of the set: the
        // chain is still incomplete and `t` still names the missing part.
        let tested = run(dir.path(), &["t", "-idq", first.to_str().unwrap()]);
        assert_eq!(
            tested.status.code(),
            Some(6),
            "{name}: the set is still incomplete: {tested:?}"
        );
    }
}

#[test]
fn cli_change_comment_on_a_gap_volume_set_edits_only_that_volume() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("cmt.txt"), b"gap comment").unwrap();
    std::fs::write(dir.path().join("empty.txt"), b"").unwrap();
    for (name, format) in [("c5.rar", &[][..]), ("c4.rar", &["-ma4"][..])] {
        let first = gap_set(dir.path(), name, format);
        let base = name.replace(".rar", ".part");
        let before = snapshot_others(dir.path(), &base, &first);

        let changed = run(dir.path(), &["ch", "-zcmt.txt", first.to_str().unwrap()]);
        assert_eq!(
            changed.status.code(),
            Some(0),
            "{name}: ch -z on a gap set: {changed:?}"
        );
        for (path, bytes) in before {
            let now = std::fs::read(&path)
                .unwrap_or_else(|e| panic!("{name}: {} unreadable: {e}", path.display()));
            assert_eq!(
                now,
                bytes,
                "{name}: {} must stay byte-identical",
                path.display()
            );
        }

        // `cw` reads the comment without decoding a member, so it works on the
        // incomplete set too.
        let read = run(dir.path(), &["cw", first.to_str().unwrap()]);
        assert_eq!(read.status.code(), Some(0), "{name}: cw: {read:?}");
        assert_eq!(
            String::from_utf8_lossy(&read.stdout).trim(),
            "gap comment",
            "{name}: cw must print the new comment"
        );

        // An empty comment removes the block again.
        let removed = run(dir.path(), &["ch", "-zempty.txt", first.to_str().unwrap()]);
        assert_eq!(removed.status.code(), Some(0), "{name}: ch -z empty");
        let read = run(dir.path(), &["cw", first.to_str().unwrap()]);
        assert_eq!(read.status.code(), Some(0), "{name}: cw after removal");
        assert!(
            String::from_utf8_lossy(&read.stdout).contains("Comment is not present"),
            "{name}: the comment must be gone: {read:?}"
        );
        let listed = run(dir.path(), &["l", "-idq", first.to_str().unwrap()]);
        assert!(
            listed.status.success(),
            "{name}: the edited volume must still list: {listed:?}"
        );
    }
}

/// A header-encrypted member's ciphertext is one AES-CBC stream that the
/// volumes cut at arbitrary byte boundaries. The blocks the present volumes
/// carry still decrypt (official `p` streams exactly that prefix before it
/// reports the cut), so a missing volume must not cost the whole member.
#[test]
fn cli_print_streams_the_prefix_of_a_header_encrypted_member() {
    let dir = make_temp_dir();
    let expected = payload();
    std::fs::write(dir.path().join("big.bin"), &expected).unwrap();
    let created = run(
        dir.path(),
        &[
            "a",
            "-idq",
            "-m0",
            "-v40k",
            "-hpSecret",
            "hp.rar",
            "big.bin",
        ],
    );
    assert!(created.status.success(), "create: {created:?}");
    let volumes = parts(dir.path(), "hp.part");
    assert!(volumes.len() >= 4, "expected several volumes: {volumes:?}");
    std::fs::remove_file(&volumes[2]).unwrap();

    let printed = run(dir.path(), &["p", "-idq", "-pSecret", "hp.part1.rar"]);
    assert_eq!(
        printed.status.code(),
        Some(6),
        "missing volume still exits 6: {printed:?}"
    );
    assert!(
        !printed.stdout.is_empty(),
        "the decodable prefix must reach stdout"
    );
    assert!(
        printed.stdout.len() < expected.len(),
        "the member is cut, so the prefix is short: {}",
        printed.stdout.len()
    );
    assert_eq!(
        printed.stdout.len() % 16,
        0,
        "only whole AES blocks decrypt"
    );
    assert_eq!(
        &printed.stdout[..],
        &expected[..printed.stdout.len()],
        "the prefix must be the member's own bytes"
    );
    let stderr = String::from_utf8_lossy(&printed.stderr);
    assert!(
        stderr.contains("Cannot find volume hp.part3.rar"),
        "stderr must name the missing part: {stderr}"
    );
    assert!(
        stderr.contains("big.bin"),
        "stderr must name the member: {stderr}"
    );
}
