//! The external reader checks the actual output slots, service records and
//! payloads. A successful local verification alone is not sufficient.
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
fn unrar_sees_the_requested_format_after_replacement_and_append() {
    let Some(unrar) = unrar_bin() else { return };
    for (format, password) in [("-ma5", "-hpabc"), ("-ma7", "-pabc")] {
        let tmp = temp_dir();
        let dir = tmp.path();
        fs::write(dir.join("keep"), b"unchanged".repeat(2000)).unwrap();
        fs::write(dir.join("old"), b"old contents".repeat(2000)).unwrap();
        set_mtime(&dir.join("old"), Duration::from_secs(1_600_000_000));
        write(
            dir,
            &["a", format, password, "-qo-", "set.rar", "old", "keep"],
        );
        let changed = b"compressible data".repeat(20_000);
        fs::write(dir.join("old"), &changed).unwrap();
        write(
            dir,
            &[
                "u", "-m0", password, "-qo+", "-rr5", "-htb", "set.rar", "old",
            ],
        );
        let run = |args: &[&str]| {
            let result = Command::new(&unrar)
                .current_dir(dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{format} {args:?}: {:?}",
                result.stderr
            );
            result.stdout
        };
        let listing = || String::from_utf8_lossy(&run(&["vt", "-pabc", "set.rar"])).into_owned();
        let vt = listing();
        assert!(vt.contains("Name: QO") && vt.contains("Name: RR"), "{vt}");
        // Both service blocks are STORE; their methods say nothing about old.
        let slot = vt
            .split("Name: ")
            .find(|block| block.lines().next() == Some("old"))
            .expect("old slot");
        assert!(slot.contains("BLAKE2:") && slot.contains("-m0 "), "{vt}");
        run(&["t", "-pabc", "set.rar"]);
        assert!(run(&["p", "-inul", "-pabc", "set.rar", "old"]) == changed);
        fs::write(dir.join("new"), b"appended").unwrap();
        write(dir, &["a", password, "-qo-", "-rr-", "set.rar", "new"]);
        let vt = listing();
        assert!(!vt.contains("Name: QO") && !vt.contains("Name: RR"), "{vt}");
        run(&["t", "-pabc", "set.rar"]);
    }
}

#[test]
fn unrar_decodes_filtered_members_larger_than_small_windows() {
    let Some(unrar) = unrar_bin() else { return };
    // A local round trip also succeeded when the filter record was too
    // large for UnRAR's window. Check bytes, not just the archive listing.
    let data = b"\xe8\x0a\0\0\0hello latest payload\n".repeat(45_000);
    for (md, level, filter, threads) in [
        ("-md128k", "-m1", "-mce+", "-mt1"),
        ("-md256k", "-m2", "-mcd+", "-mt4"),
    ] {
        let tmp = temp_dir();
        let dir = tmp.path();
        fs::write(dir.join("data"), &data).unwrap();
        write(dir, &["a", md, level, filter, threads, "set.rar", "data"]);
        let out = Command::new(&unrar)
            .current_dir(dir)
            .args(["p", "-inul", "set.rar", "data"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{md} {filter}: {:?}", out.status);
        assert!(out.stdout == data, "{md} {filter}: output mismatch");
    }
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
