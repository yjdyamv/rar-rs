use crate::support::{RAR_CLI, UNRAR_CLI, make_temp_dir};
/// RAR4 multi-volume sets support the header-level edits official `rar`
/// supports: rename (and lock) rewrite each volume in place, while a delete
/// repacks the whole set at its original volume size (official `rar` refuses
/// with "Cannot modify volume"; the set cannot shrink without shifting every
/// later member and its parity grid).
#[test]
fn cli_rar4_multivolume_rename_and_lock() {
    let dir = make_temp_dir();
    let mut content = Vec::new();
    let mut seed = 7u32;
    while content.len() < 90_000 {
        seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
        content.push((seed >> 16) as u8);
    }
    std::fs::write(dir.path().join("a.bin"), &content).unwrap();
    std::fs::write(dir.path().join("b.bin"), vec![0x5Au8; 30_000]).unwrap();

    // Our RAR4 writer names the set `.partNN.rar` (WinRAR's default).
    let base = dir.path().join("mv.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma4", "-v20k", "-idq"])
        .arg(&base)
        .args(["a.bin", "b.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "create a RAR4 volume set");
    assert!(
        dir.path().join("mv.part2.rar").exists(),
        "expected a second volume"
    );
    // Edits address the set's first volume, like WinRAR.
    let first = dir.path().join("mv.part1.rar");

    // Rename: the set must stay readable under the new name.
    let status = std::process::Command::new(RAR_CLI)
        .args(["rn", "-idq"])
        .arg(&first)
        .args(["a.bin", "renamed.bin"])
        .status()
        .unwrap();
    assert!(status.success(), "rename in a RAR4 volume set");

    let mut reader = rar_rs::ArchiveReader::open(&first).unwrap();
    let names: Vec<String> = reader.entries().map(|e| e.name().to_string()).collect();
    assert!(names.iter().any(|n| n == "renamed.bin"), "{names:?}");
    let id = reader.unique_entry("renamed.bin").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), content);

    // Delete repacks the whole set: the survivor must stay readable.
    let delete = std::process::Command::new(RAR_CLI)
        .args(["d", "-idq"])
        .arg(&first)
        .arg("renamed.bin")
        .status()
        .unwrap();
    assert!(delete.success(), "delete in a RAR4 volume set");
    let mut reader = rar_rs::ArchiveReader::open(&first).unwrap();
    let names: Vec<String> = reader.entries().map(|e| e.name().to_string()).collect();
    assert_eq!(names, ["b.bin"]);
    let id = reader.unique_entry("b.bin").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), vec![0x5Au8; 30_000]);

    // Lock patches the first volume's main header; a later edit is refused.
    let status = std::process::Command::new(RAR_CLI)
        .args(["k", "-idq"])
        .arg(&first)
        .status()
        .unwrap();
    assert!(status.success(), "lock a RAR4 volume set");
    let rename_after_lock = std::process::Command::new(RAR_CLI)
        .args(["rn", "-idq"])
        .arg(&first)
        .args(["b.bin", "c.bin"])
        .output()
        .unwrap();
    assert!(
        !rename_after_lock.status.success(),
        "a locked RAR4 volume set must refuse edits"
    );
}

/// Archive comments are header-level too: official `rar c` puts the `CMT`
/// block after the first volume's main header (and no other volume changes);
/// set/replace/clear must keep the set valid.
#[test]
fn cli_rar4_multivolume_archive_comment_roundtrips() {
    let dir = make_temp_dir();
    for i in 1u8..=3 {
        std::fs::write(dir.path().join(format!("t{i}.txt")), vec![b'a' + i; 9000]).unwrap();
    }
    let base = dir.path().join("cmt.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma4", "-m0", "-v20k", "-idq"])
        .arg(&base)
        .args(["t1.txt", "t2.txt", "t3.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "create a RAR4 volume set");
    assert!(
        dir.path().join("cmt.part2.rar").exists(),
        "expected a second volume"
    );
    // Edits address the set's first volume, like WinRAR.
    let first = dir.path().join("cmt.part1.rar");

    let comment = dir.path().join("comment.txt");
    let set_comment = |body: &[u8]| {
        std::fs::write(&comment, body).unwrap();
        std::process::Command::new(RAR_CLI)
            .args(["c", "-idq"])
            .arg(format!("-z{}", comment.display()))
            .arg(&first)
            .status()
            .unwrap()
            .success()
    };
    let read_comment = || {
        let out = std::process::Command::new(RAR_CLI)
            .args(["cw", "-idq"])
            .arg(&first)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    assert!(set_comment(b"multi-volume comment\n"));
    assert_eq!(read_comment(), "multi-volume comment");
    assert!(set_comment(b"replaced\n"));
    assert_eq!(read_comment(), "replaced");

    // `cw <archive> <file>` writes the comment to the file.
    let written = dir.path().join("comment-out.txt");
    let status = std::process::Command::new(RAR_CLI)
        .args(["cw", "-idq"])
        .arg(&first)
        .arg(&written)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read(&written).unwrap(), b"replaced\n");

    assert!(set_comment(b""));
    assert_eq!(read_comment(), "");

    let reader = rar_rs::ArchiveReader::open(&first).unwrap();
    assert_eq!(reader.entries().count(), 3);
}

/// Header-encrypted RAR5 archives now support rename and archive-comment
/// edits: rewritten headers are re-encrypted through the encrypting writer.
/// Create-time `-z` and `-k` are supported too (the lock patch re-encrypts
/// the main header, so its flags vint may grow).
#[test]
fn cli_header_encrypted_rar5_edits_work() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"one").unwrap();
    std::fs::write(dir.path().join("g.txt"), b"two").unwrap();
    std::fs::write(dir.path().join("note.txt"), b"note").unwrap();
    let archive = dir.path().join("hp.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-hpsecret", "-idq"])
        .arg(&archive)
        .arg("f.txt")
        .arg("g.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    // Archive comment: written, re-encrypted and read back.
    let status = std::process::Command::new(RAR_CLI)
        .args(["c", "-psecret", "-idq", "-znote.txt"])
        .arg(&archive)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "comment edit on an -hp archive");
    let cw = std::process::Command::new(RAR_CLI)
        .args(["cw", "-psecret"])
        .arg(&archive)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(cw.status.success());
    assert_eq!(String::from_utf8_lossy(&cw.stdout).trim_end(), "note");

    // Rename: the re-serialized header is re-encrypted.
    let status = std::process::Command::new(RAR_CLI)
        .args(["rn", "-psecret", "-idq"])
        .arg(&archive)
        .arg("f.txt")
        .arg("zz.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "rename on an -hp archive");
    let list = std::process::Command::new(RAR_CLI)
        .args(["lb", "-psecret"])
        .arg(&archive)
        .current_dir(dir.path())
        .output()
        .unwrap();
    let names = String::from_utf8_lossy(&list.stdout);
    assert!(names.contains("zz.txt"), "renamed member: {names}");
    assert!(!names.contains("f.txt"), "old name must be gone: {names}");

    // The official tool reads the edited archive.
    let test = std::process::Command::new(UNRAR_CLI)
        .args(["t", "-psecret", "-idq"])
        .arg(&archive)
        .output()
        .unwrap();
    assert!(
        test.status.success(),
        "official unrar must read the edited -hp archive:\n{}",
        String::from_utf8_lossy(&test.stderr)
    );

    // Create-time `-z` is supported; `-k` locks after the create writes the
    // members.
    let with_comment = dir.path().join("nz.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-hpsecret", "-idq", "-znote.txt"])
        .arg(&with_comment)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "a -hp -z must now succeed");
    assert!(with_comment.exists());

    let locked = dir.path().join("nk.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-hpsecret", "-idq", "-k"])
        .arg(&locked)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "a -hp -k must now succeed");
    assert!(locked.exists());
    // The lock patch re-encrypts the main header, so the official tool sees
    // both flags and can still read the members.
    let test = std::process::Command::new(UNRAR_CLI)
        .args(["t", "-psecret", "-idq"])
        .arg(&locked)
        .output()
        .unwrap();
    assert!(
        test.status.success(),
        "official unrar must read a -hp -k archive:\n{}",
        String::from_utf8_lossy(&test.stderr)
    );
    // Locking is final: the archive is read-only afterwards.
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-psecret", "-idq"])
        .arg(&locked)
        .arg("g.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(!status.success(), "a locked archive must reject appends");

    // Delete still works on the encrypted archive.
    let status = std::process::Command::new(RAR_CLI)
        .args(["d", "-psecret", "-idq"])
        .arg(&archive)
        .arg("zz.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["t", "-psecret", "-idq"])
        .arg(&archive)
        .status()
        .unwrap();
    assert!(status.success());
}

/// Deleting from a header-encrypted multi-volume RAR5 set now works: the
/// re-split blocks (and the per-volume encryption header) are re-encrypted
/// and the set stays valid.
#[test]
fn cli_header_encrypted_multivolume_delete_works() {
    let dir = make_temp_dir();
    let big: Vec<u8> = (0..60_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
        .collect();
    std::fs::write(dir.path().join("big.bin"), &big).unwrap();
    std::fs::write(dir.path().join("a.txt"), b"member").unwrap();

    let archive = dir.path().join("hp-mv.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-v20k", "-hppw", "-idq"])
        .arg(&archive)
        .arg("big.bin")
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "create the encrypted volume set");

    let first = dir.path().join("hp-mv.part1.rar");
    let delete = std::process::Command::new(RAR_CLI)
        .args(["d", "-ppw", "-idq"])
        .arg(&first)
        .arg("a.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        delete.status.success(),
        "deleting from a header-encrypted volume set:\n{}",
        String::from_utf8_lossy(&delete.stderr)
    );

    // The deleted member is gone and the set still verifies.
    let list = std::process::Command::new(RAR_CLI)
        .args(["lb", "-ppw"])
        .arg(&first)
        .current_dir(dir.path())
        .output()
        .unwrap();
    let names = String::from_utf8_lossy(&list.stdout);
    assert!(names.contains("big.bin"), "kept member: {names}");
    assert!(!names.contains("a.txt"), "deleted member: {names}");

    let test = std::process::Command::new(UNRAR_CLI)
        .args(["t", "-ppw", "-idq"])
        .arg(&first)
        .output()
        .unwrap();
    assert!(
        test.status.success(),
        "the set must still verify:\n{}",
        String::from_utf8_lossy(&test.stderr)
    );
}

/// `d` treats every argument as a member mask, like `x`/`t`: a plain
/// directory name takes the whole subtree, `*`/`?` masks work, `\` is
/// accepted as a separator, and a name that matches nothing is skipped
/// instead of failing the whole command (WinRAR only reports "No files to
/// delete", exit 10, when nothing at all matched).
#[test]
fn cli_delete_expands_directories_and_masks() {
    let dir = make_temp_dir();
    let tree = dir.path().join("src");
    std::fs::create_dir_all(tree.join("d/sub")).unwrap();
    std::fs::write(tree.join("d/a.txt"), b"a").unwrap();
    std::fs::write(tree.join("d/sub/b.txt"), b"b").unwrap();
    std::fs::write(tree.join("keep.txt"), b"k").unwrap();
    std::fs::write(tree.join("drop.log"), b"l").unwrap();

    let run = |names: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(["d", "-idq", "src.rar"])
            .args(names)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    let create = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma4", "-m0", "-r", "-idq", "src.rar", "src"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(create.success(), "create the fixture archive");

    let names = || {
        let out = std::process::Command::new(RAR_CLI)
            .args(["lb"])
            .arg(dir.path().join("src.rar"))
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|line| line.replace('\\', "/"))
            .collect::<Vec<_>>()
    };
    let listed = names();
    assert_eq!(listed.len(), 7, "{listed:?}");
    for want in [
        "src/d/a.txt",
        "src/d/sub/b.txt",
        "src/drop.log",
        "src/keep.txt",
        "src/d/sub",
        "src/d",
        "src",
    ] {
        assert!(
            listed.iter().any(|n| n == want),
            "{want} missing: {listed:?}"
        );
    }

    // A mixed list of a present and a missing name deletes what it can and
    // still succeeds, like WinRAR.
    let mixed = run(&["src/d/a.txt", "src/nope.txt"]);
    assert!(
        mixed.status.success(),
        "mixed delete:\n{}",
        String::from_utf8_lossy(&mixed.stderr)
    );
    let after_mixed = names();
    assert!(
        !after_mixed.iter().any(|n| n.ends_with("a.txt")),
        "{after_mixed:?}"
    );
    assert_eq!(after_mixed.len(), 6, "{after_mixed:?}");

    // A backslash path and a mask both select descendants.
    let mask = run(&[r"src\d\*"]);
    assert!(
        mask.status.success(),
        "mask delete:\n{}",
        String::from_utf8_lossy(&mask.stderr)
    );
    let after_mask = names();
    assert!(
        !after_mask
            .iter()
            .any(|n| n.contains("sub") || n.ends_with("b.txt")),
        "{after_mask:?}"
    );

    // Nothing matched at all is the only failure.
    let missing = run(&["src/nope.txt"]);
    assert_eq!(missing.status.code(), Some(10), "missing member exit code");
}

/// `rn` takes names the same way `lb` prints them and never fails on a pair
/// that matches nothing: WinRAR prints "Done" and exits 0 for
/// `rn arc.rar gone.txt new.txt`, renames the pairs that do match, and
/// accepts both `\` and `/` on the old side.
#[test]
fn cli_rename_skips_unmatched_pairs_and_accepts_both_separators() {
    let dir = make_temp_dir();
    std::fs::create_dir_all(dir.path().join("src/d")).unwrap();
    std::fs::write(dir.path().join("src/a.txt"), b"one\n").unwrap();
    std::fs::write(dir.path().join("src/d/b.txt"), b"two\n").unwrap();
    let archive = dir.path().join("rn.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma5", "-m0", "-r", "-idq"])
        .arg(&archive)
        .arg("src")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "create the fixture archive");

    let names = || -> Vec<String> {
        let list = std::process::Command::new(RAR_CLI)
            .args(["lb"])
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        String::from_utf8_lossy(&list.stdout)
            .lines()
            .map(|line| line.trim().replace('\\', "/"))
            .filter(|line| !line.is_empty())
            .collect()
    };

    // A pair that matches nothing is a no-op, not a failure.
    let missing = std::process::Command::new(RAR_CLI)
        .args(["rn", "-idq"])
        .arg(&archive)
        .args(["src/nope.txt", "z.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(missing.success(), "unmatched rename must exit 0");
    assert!(names().contains(&"src/a.txt".to_string()));

    // The backslash spelling that our own `lb` prints works on the old side.
    let backslash = std::process::Command::new(RAR_CLI)
        .args(["rn", "-idq"])
        .arg(&archive)
        .args([r"src\a.txt", "q.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(backslash.success(), "backslash rename");
    let after = names();
    assert!(after.contains(&"q.txt".to_string()), "{after:?}");
    assert!(!after.contains(&"src/a.txt".to_string()), "{after:?}");

    // A slash-spelled directory renames the subtree, like WinRAR's `\` form.
    let dir_rename = std::process::Command::new(RAR_CLI)
        .args(["rn", "-idq"])
        .arg(&archive)
        .args(["src/d", "dst"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(dir_rename.success(), "directory rename");
    let after = names();
    assert!(after.contains(&"dst/b.txt".to_string()), "{after:?}");
    assert!(!after.iter().any(|n| n.starts_with("src/d")), "{after:?}");
}

// `ch`/`cw` on a volume set with a missing part.
//
// WinRAR rewrites only the volume it is given (`ch -rr`, `ch -z`), so a set
// stays editable even when a later part is gone. The other volumes must stay
// byte-identical, and the split chain must survive: `t` still refuses the set
// with "Cannot find volume" afterwards.

use std::path::{Path, PathBuf};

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

/// `rn` accepts an archive with no complete old/new pair (or an odd trailing
/// token) like WinRAR: the archive is still opened, a trailing unpaired name
/// is ignored, and valid pairs still apply.
#[test]
fn cli_rename_ignores_trailing_unpaired_names() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let archive = dir.path().join("rn.rar");
    assert!(
        run(
            dir.path(),
            &["a", "-idq", archive.to_str().unwrap(), "a.txt"]
        )
        .status
        .success()
    );

    for args in [
        vec!["rn", "-idq", archive.to_str().unwrap()],
        vec!["rn", "-idq", archive.to_str().unwrap(), "a.txt"],
    ] {
        let out = run(dir.path(), &args);
        assert!(out.status.success(), "{args:?}: {out:?}");
    }

    let out = run(
        dir.path(),
        &[
            "rn",
            "-idq",
            archive.to_str().unwrap(),
            "a.txt",
            "renamed.txt",
            "trailing",
        ],
    );
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let names: Vec<String> = rar
        .entries()
        .map(|entry| entry.name().to_string())
        .collect();
    assert_eq!(names, ["renamed.txt"]);
}

/// `ch -rr0` removes an existing recovery record and `-rr101` writes an
/// above-100% record, matching official RAR5 behavior for both spellings;
/// the record-removal path works for RAR4 too.
#[test]
fn cli_change_recovery_zero_removes_and_above_hundred_writes() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.bin"), vec![0x5au8; 5000]).unwrap();
    for format in ["-ma5", "-ma4"] {
        let archive = dir.path().join(format!("rec{}.rar", &format[3..]));
        assert!(
            run(
                dir.path(),
                &[
                    "a",
                    "-idq",
                    "-m0",
                    format,
                    "-rr5%",
                    archive.to_str().unwrap(),
                    "a.bin",
                ]
            )
            .status
            .success()
        );
        let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        assert!(
            rar.recovery_record().unwrap().is_some(),
            "{format}: fixture must carry a record"
        );

        let out = run(
            dir.path(),
            &["ch", "-idq", "-rr0", archive.to_str().unwrap()],
        );
        assert_eq!(out.status.code(), Some(0), "{format}: ch -rr0: {out:?}");
        let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        assert!(
            rar.recovery_record().unwrap().is_none(),
            "{format}: ch -rr0 must remove the record"
        );
        let tested = run(dir.path(), &["t", "-idq", archive.to_str().unwrap()]);
        assert!(
            tested.status.success(),
            "{format}: t after removal: {tested:?}"
        );

        let out = run(
            dir.path(),
            &["ch", "-idq", "-rr101", archive.to_str().unwrap()],
        );
        assert_eq!(out.status.code(), Some(0), "{format}: ch -rr101: {out:?}");
        let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        assert!(
            rar.recovery_record().unwrap().is_some(),
            "{format}: ch -rr101 must write a record"
        );
        let tested = run(dir.path(), &["t", "-idq", archive.to_str().unwrap()]);
        assert!(
            tested.status.success(),
            "{format}: t after -rr101: {tested:?}"
        );
    }
}

/// Non-RAR files are a no-op (exit 0, `ERROR: Bad archive`) for the edit
/// commands `ch`/`rn`/`k`/`rr`/`c`, while `d` reports exit 13 and leaves the
/// file alone.
#[test]
fn cli_non_archive_edit_commands_match_winrar() {
    let dir = make_temp_dir();
    let original = b"not an archive\n";
    for (index, args) in [
        vec!["ch", "-idq", "bad.rar"],
        vec!["rn", "-idq", "bad.rar", "a", "b"],
        vec!["k", "-idq", "bad.rar"],
        vec!["rr", "-idq", "bad.rar"],
        vec!["c", "-idq", "bad.rar"],
    ]
    .into_iter()
    .enumerate()
    {
        let name = format!("bad{index}.rar");
        let path = dir.path().join(&name);
        std::fs::write(&path, original).unwrap();
        let mut command: Vec<String> = args
            .iter()
            .map(|arg| {
                if *arg == "bad.rar" {
                    name.clone()
                } else {
                    (*arg).to_string()
                }
            })
            .collect();
        let out = std::process::Command::new(RAR_CLI)
            .args(&command)
            .current_dir(dir.path())
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{command:?}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("Bad archive"),
            "{command:?}: {out:?}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), original);
        command.clear();
    }

    let bad = dir.path().join("del-bad.rar");
    std::fs::write(&bad, original).unwrap();
    let out = run(dir.path(), &["d", "-idq", "del-bad.rar", "a"]);
    assert_eq!(out.status.code(), Some(13), "{out:?}");
    assert_eq!(std::fs::read(&bad).unwrap(), original);
}

/// `rr` accepts explicit `-rr0` (remove the record), strengths above 100,
/// conflicting spellings (percent wins) and malformed trailing tokens
/// (ignored, default 3%), all without failing like WinRAR.
#[test]
fn cli_rr_accepts_zero_high_strength_and_malformed_trailing() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"payload").unwrap();
    let archive = dir.path().join("rr.rar");
    assert!(
        run(
            dir.path(),
            &["a", "-idq", "-m0", archive.to_str().unwrap(), "a.txt"]
        )
        .status
        .success()
    );

    let record = |dir: &std::path::Path| {
        let mut rar = rar_rs::ArchiveReader::open(archive.clone()).unwrap();
        rar.recovery_record().unwrap().is_some()
    };
    let out = run(
        dir.path(),
        &["rr", "-idq", "-rr101", archive.to_str().unwrap()],
    );
    assert!(out.status.success(), "{out:?}");
    assert!(record(dir.path()), "above-100 strength must write a record");

    let out = run(
        dir.path(),
        &["rr", "-idq", "-rr0", archive.to_str().unwrap()],
    );
    assert!(out.status.success(), "{out:?}");
    assert!(!record(dir.path()), "-rr0 must remove the record");

    let out = run(
        dir.path(),
        &["rr", "-idq", archive.to_str().unwrap(), "abc"],
    );
    assert!(out.status.success(), "malformed trailing token: {out:?}");
    assert!(
        record(dir.path()),
        "malformed trailing token falls back to 3%"
    );

    let out = run(
        dir.path(),
        &["rr", "-idq", "-rr5%", "-rr7", archive.to_str().unwrap()],
    );
    assert!(
        out.status.success(),
        "conflicting switch spellings: {out:?}"
    );
}

/// Extensionless directory arguments resolve to `<dir>.rar` for edit
/// commands when that archive exists (and `ch` still treats a directory with
/// no such archive as an empty mask, per the existing policy).
#[test]
fn cli_edit_commands_resolve_extensionless_directory_to_rar() {
    let dir = make_temp_dir();
    std::fs::create_dir(dir.path().join("folder")).unwrap();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"b").unwrap();
    let archive = dir.path().join("folder.rar");
    assert!(
        run(
            dir.path(),
            &["a", "-idq", archive.to_str().unwrap(), "a.txt", "b.txt",]
        )
        .status
        .success()
    );
    let out = run(dir.path(), &["d", "-idq", "folder", "a.txt"]);
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let names: Vec<String> = rar
        .entries()
        .map(|entry| entry.name().to_string())
        .collect();
    assert_eq!(names, ["b.txt"]);

    let out = run(dir.path(), &["k", "-idq", "folder"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        run(dir.path(), &["k", "-idq", archive.to_str().unwrap()])
            .status
            .code(),
        Some(4)
    );
}
