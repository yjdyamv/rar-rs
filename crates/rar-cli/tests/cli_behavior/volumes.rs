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
