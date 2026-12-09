//! Reshaping an existing archive into a set of a requested volume size
//! (`-v` on an existing archive; WinRAR refuses this with "Cannot modify
//! volume", rar-rs rebuilds the set). Covers the set→set and single→set
//! cases for RAR5 and RAR4.

use crate::support::{RAR_CLI, pseudo_random_bytes};
use std::path::Path;

fn run(dir: &Path, args: &[&str], archive: &Path, extra: &Path) -> std::process::ExitStatus {
    std::process::Command::new(RAR_CLI)
        .args(args)
        .arg(archive)
        .arg(extra)
        .current_dir(dir)
        .status()
        .unwrap()
}

fn volume_lengths(first: &Path) -> Vec<u64> {
    rar_rs::discover_volumes(first)
        .iter()
        .map(|path| std::fs::metadata(path).unwrap().len())
        .collect()
}

fn test_ok(dir: &Path, archive: &Path) -> bool {
    std::process::Command::new(RAR_CLI)
        .args(["t", "-idq"])
        .arg(archive)
        .current_dir(dir)
        .status()
        .unwrap()
        .success()
}

/// Replacing the last member of a scheduled set (`-v100k -v200k`) rebuilds it
/// with the same per-volume sizes: official tools keep the short first volume
/// and the longer later ones.
#[test]
fn cli_rar5_recreate_keeps_the_volume_size_schedule() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data = pseudo_random_bytes(250_000, 7);
    std::fs::write(dir.path().join("m.bin"), &data).unwrap();

    let archive = dir.path().join("sched.rar");
    assert!(
        run(
            dir.path(),
            &["a", "-m0", "-v100k", "-v200k", "-idq"],
            &archive,
            &dir.path().join("m.bin")
        )
        .success()
    );
    let before = volume_lengths(&archive);
    assert_eq!(before.len(), 2, "{before:?}");

    assert!(
        run(
            dir.path(),
            &["a", "-m0", "-y", "-idq"],
            &archive,
            &dir.path().join("m.bin")
        )
        .success()
    );
    let after = volume_lengths(&archive);
    assert_eq!(after, before, "the schedule survives the rebuild");
    assert!(test_ok(dir.path(), &archive));
}

/// `a -v<new> <existing set>` keeps the set's original volume size: official
/// tools ignore `-v` when modifying an existing archive (6.23 and 7.23).
#[test]
fn cli_rar5_set_keeps_its_size_on_append() {
    let dir = tempfile::tempdir().expect("tempdir");
    let a = dir.path().join("a.bin");
    let b = dir.path().join("b.bin");
    std::fs::write(&a, pseudo_random_bytes(120_000, 1)).unwrap();
    std::fs::write(&b, pseudo_random_bytes(80_000, 2)).unwrap();

    let base = dir.path().join("set.rar");
    assert!(
        run(dir.path(), &["a", "-m0", "-v32k", "-idq"], &base, &a).success(),
        "create the set"
    );
    let first = dir.path().join("set.part1.rar");
    assert!(volume_lengths(&first).len() > 1, "created a set");

    assert!(
        run(dir.path(), &["a", "-m0", "-v64k", "-idq"], &first, &b).success(),
        "append the second member"
    );
    let lengths = volume_lengths(&first);
    assert!(lengths.len() > 1, "still a set: {lengths:?}");
    for length in &lengths[..lengths.len() - 1] {
        assert_eq!(*length, 32 * 1024, "the original size is kept");
    }
    assert!(test_ok(dir.path(), &first), "the set verifies");
}

/// `a -v<size> <existing single file>` stays single: official tools ignore
/// `-v` when modifying an existing archive.
#[test]
fn cli_rar5_single_file_stays_single_on_append() {
    let dir = tempfile::tempdir().expect("tempdir");
    let a = dir.path().join("a.bin");
    let b = dir.path().join("b.bin");
    std::fs::write(&a, pseudo_random_bytes(120_000, 3)).unwrap();
    std::fs::write(&b, pseudo_random_bytes(80_000, 4)).unwrap();

    let single = dir.path().join("single.rar");
    assert!(run(dir.path(), &["a", "-m0", "-idq"], &single, &a).success());
    assert!(single.exists());

    assert!(
        run(dir.path(), &["a", "-m0", "-v40k", "-idq"], &single, &b).success(),
        "append the second member"
    );
    assert!(single.exists(), "the single file stays single");
    assert!(test_ok(dir.path(), &single));
}

/// The same reshape for the RAR 1.5–4.x container, which defaults to the
/// modern `.partNN.rar` names.
#[test]
fn cli_rar4_single_file_stays_single_on_append() {
    let dir = tempfile::tempdir().expect("tempdir");
    let a = dir.path().join("a.bin");
    let b = dir.path().join("b.bin");
    std::fs::write(&a, pseudo_random_bytes(120_000, 5)).unwrap();
    std::fs::write(&b, pseudo_random_bytes(80_000, 6)).unwrap();

    let single = dir.path().join("one.rar");
    assert!(run(dir.path(), &["a", "-ma4", "-m0", "-idq"], &single, &a).success());

    assert!(
        run(
            dir.path(),
            &["a", "-ma4", "-m0", "-v40k", "-idq"],
            &single,
            &b
        )
        .success(),
        "append the second RAR4 member"
    );
    assert!(single.exists(), "the single RAR4 file stays single");
    assert!(test_ok(dir.path(), &single));
}

/// Listing a set that lost a middle part. WinRAR still calls it a volume set:
/// the header keeps `Details: …, volume` and a legacy totals row keeps the
/// `volume N` cell, with `N` the number of the file the user named. Measured
/// against 6.23, which reports `RAR 4` for the whole legacy family and
/// `volume 1` for the row (7.23 words the family `RAR 1.5` but keeps both
/// fields).
#[test]
fn cli_listing_keeps_the_volume_labels_of_a_set_with_a_hole() {
    let data = pseudo_random_bytes(60_000, 11);
    for (flags, details) in [
        (Vec::new(), "Details: RAR 5, volume 1"),
        (vec!["-ma4"], "Details: RAR 4, volume"),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        for name in ["a.bin", "b.bin", "c.bin"] {
            std::fs::write(dir.path().join(name), &data).unwrap();
        }
        let archive = dir.path().join("hole.rar");
        let mut args = vec!["a", "-m0", "-v40k", "-idq"];
        args.extend(flags.iter().copied());
        for name in ["a.bin", "b.bin", "c.bin"] {
            assert!(
                run(dir.path(), &args, &archive, &dir.path().join(name)).success(),
                "{flags:?}: create"
            );
        }
        std::fs::remove_file(dir.path().join("hole.part2.rar")).unwrap();

        let list = |volume: &str| {
            let out = std::process::Command::new(RAR_CLI)
                .arg("l")
                .arg(dir.path().join(volume))
                .current_dir(dir.path())
                .output()
                .unwrap();
            assert!(out.status.success(), "{flags:?}: l {volume}");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };

        let first = list("hole.part1.rar");
        assert!(first.contains(details), "{flags:?}: {first}");
        if flags.is_empty() {
            // RAR5 annotates the header only.
            assert!(!first.contains("volume 2"), "{flags:?}: {first}");
        } else {
            assert!(first.contains("volume 1"), "{flags:?}: {first}");
        }
        // Discovery stops at the hole, so the addressed file's number comes
        // from its name rather than from its position in the discovered list.
        let fourth = list("hole.part4.rar");
        assert!(fourth.contains("volume 4"), "{flags:?}: {fourth}");
    }
}
