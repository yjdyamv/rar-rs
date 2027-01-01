//! `rc` accepts recovery volumes themselves, including a non-first parity row.
use std::{fs, path::Path, process::Command};

fn rar(dir: &Path, args: &[&str]) {
    let output = Command::new(env!("CARGO_BIN_EXE_rar"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
}

#[test]
fn rc_accepts_a_rev_for_both_legacy_layouts_and_rar5() {
    for (flags, rev, victim) in [
        (&["-ma4"][..], "set.part2.rev", "set.part2.rar"),
        (&["-ma4", "-vn"][..], "set2.rev", "set.r00"),
        (&[][..], "set.part2.rev", "set.part2.rar"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        fs::write(dir.join("in.bin"), vec![0x42; 85_000]).unwrap();
        let mut args = vec!["a", "-m0", "-v32k", "-rv2", "-idq"];
        args.extend_from_slice(flags);
        args.extend(["set.rar", "in.bin"]);
        rar(dir, &args);
        let victim = dir.join(victim);
        let original = fs::read(&victim).unwrap();
        fs::remove_file(&victim).unwrap();
        if flags.is_empty() {
            fs::remove_file(dir.join("set.part1.rev")).unwrap();
            rar(dir, &["rc", "set.part1.rar"]);
            assert_eq!(fs::read(&victim).unwrap(), original);
            let mut damaged = original.clone();
            damaged[500] ^= 1;
            fs::write(&victim, &damaged).unwrap();
            rar(dir, &["rc", rev]);
            assert_eq!(
                fs::read(victim.with_added_extension("bad")).unwrap(),
                damaged
            );
        } else {
            rar(dir, &["rc", rev]);
        }
        assert_eq!(fs::read(&victim).unwrap(), original, "{flags:?}");
    }
}

fn rar5_set() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("in.bin"), vec![0x42; 85_000]).unwrap();
    rar(
        dir.path(),
        &["a", "-m0", "-v32k", "-rv4", "-idq", "set.rar", "in.bin"],
    );
    dir
}

#[test]
fn rc_uses_sparse_valid_rows_after_header_and_payload_damage() {
    for entry in ["set.part1.rar", "set.part1.rev", "set.part3.rev"] {
        let dir = rar5_set();
        let dir = dir.path();
        let second = dir.join("set.part2.rar");
        let third = dir.join("set.part3.rar");
        let originals = [fs::read(&second).unwrap(), fs::read(&third).unwrap()];
        fs::remove_file(&second).unwrap();
        fs::remove_file(&third).unwrap();
        fs::write(dir.join("set.part1.rev"), []).unwrap();
        let middle = dir.join("set.part3.rev");
        let mut bytes = fs::read(&middle).unwrap();
        bytes.pop();
        fs::write(middle, bytes).unwrap();
        rar(dir, &["rc", entry]);
        assert_eq!(fs::read(second).unwrap(), originals[0]);
        assert_eq!(fs::read(third).unwrap(), originals[1]);
    }
}

#[test]
fn rc_preserves_existing_extension_case_and_inherits_the_first_for_missing_parts() {
    for entry in ["set.part1.RAR", "set.part2.rev"] {
        let dir = rar5_set();
        let dir = dir.path();
        fs::rename(dir.join("set.part1.rar"), dir.join("set.part1.RAR")).unwrap();
        let second = dir.join("set.part2.RaR");
        fs::rename(dir.join("set.part2.rar"), &second).unwrap();
        let third = dir.join("set.part3.rar");
        let original = fs::read(&second).unwrap();
        let missing = fs::read(&third).unwrap();
        fs::write(&second, b"damaged").unwrap();
        fs::remove_file(&third).unwrap();
        rar(dir, &["rc", entry]);
        assert_eq!(fs::read(&second).unwrap(), original);
        assert_eq!(
            fs::read(second.with_added_extension("bad")).unwrap(),
            b"damaged"
        );
        assert_eq!(fs::read(dir.join("set.part3.RAR")).unwrap(), missing);
        assert!(!fs::read_dir(dir).unwrap().any(|item| {
            item.unwrap()
                .path()
                .extension()
                .is_some_and(|ext| ext == "rar")
        }));
    }
}

#[test]
fn rc_rejects_ambiguous_case_variants_before_rebuilding() {
    let dir = rar5_set();
    let dir = dir.path();
    let duplicate = dir.join("set.part2.RAR");
    if duplicate.exists() {
        return; // Case-insensitive filesystem.
    }
    fs::write(&duplicate, b"other").unwrap();
    let third = dir.join("set.part3.rar");
    fs::remove_file(&third).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rar"))
        .current_dir(dir)
        .args(["rc", "set.part1.rev"])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(fs::read(duplicate).unwrap(), b"other");
    assert!(!third.exists());
}
