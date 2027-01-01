//! The external reader must need the password for the actual output slots,
//! not just for a different member in the same archive.
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::support::{set_mtime, temp_dir, unrar_bin};

fn write(dir: &Path, args: &[&str]) {
    let out = Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
}

#[test]
fn unrar_needs_the_password_for_replacements_and_additions() {
    let Some(unrar) = unrar_bin() else { return };
    for (format, layout) in [
        ("-ma5", &["-s-"][..]),
        ("-ma7", &["-s"]),
        ("-ma4", &["-s"]),
        ("-ma4", &["-m0", "-v8k"]),
        ("-ma5", &["-m0", "-v8k"]),
    ] {
        let tmp = temp_dir();
        let dir = tmp.path();
        let keep = b"unchanged".repeat(2000);
        let changed = b"new payload ".repeat(1000);
        fs::write(dir.join("keep"), &keep).unwrap();
        fs::write(dir.join("old"), b"original payload".repeat(1000)).unwrap();
        set_mtime(&dir.join("old"), Duration::from_secs(1_600_000_000));
        write(
            dir,
            &[
                &["a", format, "-ds"][..],
                layout,
                &["set.rar", "keep", "old"],
            ]
            .concat(),
        );
        fs::write(dir.join("old"), &changed).unwrap();
        fs::write(dir.join("new"), b"addition").unwrap();
        write(dir, &["a", "-u", "-df", "-pabc", "set.rar", "old", "new"]);
        assert!(!dir.join("new").exists() && !dir.join("old").exists());
        let first = if layout.len() > 1 {
            "set.part1.rar"
        } else {
            "set.rar"
        };
        let reader = rar_rs::ArchiveReader::open(dir.join(first)).unwrap();
        assert!(
            !reader
                .entry(reader.unique_entry("keep").unwrap())
                .unwrap()
                .is_encrypted()
        );
        for (name, data) in [
            ("old", changed.as_slice()),
            ("new", b"addition"),
            ("keep", &keep),
        ] {
            let read = |password: &str| {
                Command::new(&unrar)
                    .args(["p", "-inul", password, first, name])
                    .current_dir(dir)
                    .output()
                    .unwrap()
            };
            let out = read("-pabc");
            assert!(
                out.status.success() && out.stdout == data,
                "{format} {layout:?} {name}: {:?}, {} bytes",
                out.status,
                out.stdout.len()
            );
            if name != "keep" {
                // Legacy UnRAR may print garbage before it sees the CRC mismatch.
                let denied = read("-p-");
                assert!(
                    !denied.status.success() && denied.stdout != data,
                    "{format} {layout:?} {name}"
                );
            }
        }
    }
}

#[test]
fn unrar_cannot_list_header_protected_move_or_update() {
    let Some(unrar) = unrar_bin() else { return };
    for command in [&["m"][..], &["mf"], &["u"], &["a", "-u"]] {
        let tmp = temp_dir();
        let dir = tmp.path();
        fs::write(dir.join("private.txt"), b"secret data").unwrap();
        write(
            dir,
            &[command, &["-hpabc", "-df", "set.rar", "private.txt"]].concat(),
        );
        assert!(!dir.join("private.txt").exists());
        let list = |password: &str| {
            Command::new(&unrar)
                .args(["lb", password, "set.rar"])
                .current_dir(dir)
                .output()
                .unwrap()
        };
        let denied = list("-p-");
        assert!(
            !denied.status.success() && denied.stdout.is_empty(),
            "{command:?}: {denied:?}"
        );
        let allowed = list("-pabc");
        assert!(allowed.status.success());
        assert_eq!(
            String::from_utf8_lossy(&allowed.stdout).trim(),
            "private.txt"
        );
    }
}
