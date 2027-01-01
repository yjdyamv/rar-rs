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
