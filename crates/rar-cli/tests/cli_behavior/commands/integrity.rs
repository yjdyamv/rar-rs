//! Verify what was actually published, not just the CLI's success code.
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::support::{RAR_CLI, UNRAR_CLI, make_temp_dir, run_rar, secure_module, set_mtime};
use rar_rs::ArchiveReader;

fn ok(dir: &Path, args: &[&str]) {
    let out = run_rar(args, dir);
    assert!(out.status.success(), "{args:?}: {out:?}");
}

fn payloads(path: &Path) -> Vec<Vec<u8>> {
    let mut reader = ArchiveReader::open(path).unwrap();
    let ids: Vec<_> = reader.entries().map(|entry| entry.id()).collect();
    ids.into_iter()
        .map(|id| reader.read_entry(id).unwrap())
        .collect()
}

#[test]
fn explicit_first_part_cannot_delete_a_different_spelling() {
    for cmd in ["d", "x"] {
        let temp = make_temp_dir();
        let dir = temp.path();
        for name in ["a", "b"] {
            fs::write(dir.join(name), name).unwrap();
            ok(dir, &["a", &format!("{name}.rar"), name]);
            fs::remove_file(dir.join(name)).unwrap();
        }
        fs::rename(dir.join("a.rar"), dir.join("set.part1.rar")).unwrap();
        fs::rename(dir.join("b.rar"), dir.join("set.part1.sfx")).unwrap();
        let original = fs::read(dir.join("set.part1.rar")).unwrap();
        assert!(!run_rar(&["d", "set.part01.rar", "*"], dir).status.success());
        if cmd == "x" {
            ok(dir, &[cmd, "-da", "set.part1.sfx"]);
            assert_eq!(fs::read(dir.join("b")).unwrap(), b"b");
        } else {
            ok(dir, &[cmd, "set.part1.sfx", "*"]);
        }
        assert_eq!(fs::read(dir.join("set.part1.rar")).unwrap(), original);
        assert!(!dir.join("set.part1.sfx").exists());
    }
}

#[test]
fn complete_set_never_extracts_or_deletes_the_next_neighbour() {
    for format in ["-ma13", "-ma14", "-ma15", "-ma2", "-ma4", "-ma5"] {
        let temp = make_temp_dir();
        let dir = temp.path();
        fs::write(dir.join("a"), [42; 1450]).unwrap();
        ok(dir, &["a", format, "-m0", "-v1k", "set.rar", "a"]);
        fs::write(dir.join("a"), [43; 70]).unwrap();
        ok(dir, &["a", "other.rar", "a"]);
        let other = fs::read(dir.join("other.rar")).unwrap();
        let (first, extra) = if dir.join("set.rar").exists() {
            ("set.rar", "set.r01")
        } else {
            ("set.part1.rar", "set.part3.rar")
        };
        fs::rename(dir.join("other.rar"), dir.join(extra)).unwrap();
        ok(dir, &["x", "-o+", "-da", first]);
        assert_eq!(fs::read(dir.join("a")).unwrap(), [42; 1450], "{format}");
        assert_eq!(fs::read(dir.join(extra)).unwrap(), other);
        assert!(!dir.join(first).exists());
    }
}

#[test]
fn duplicate_replacement_consumes_exactly_one_slot() {
    for format in ["-ma4", "-ma5"] {
        for command in ["a", "u", "f", "m", "mf"] {
            let temp = make_temp_dir();
            let dir = temp.path();
            for name in ["a", "b", "c"] {
                fs::create_dir(dir.join(name)).unwrap();
                let file = dir.join(name).join("f");
                fs::write(&file, name.repeat(4)).unwrap();
                if name != "c" {
                    set_mtime(&file, Duration::from_secs(1_000_000_000));
                }
            }
            ok(dir, &["a", format, "-ep1", "set.rar", "a/f", "b/f"]);
            ok(dir, &[command, "-ep1", "set.rar", "c/f"]);
            assert_eq!(
                payloads(&dir.join("set.rar")),
                [b"cccc", b"bbbb"],
                "{format} {command}"
            );
            assert_eq!(dir.join("c/f").exists(), !command.starts_with('m'));
        }
    }
}

#[test]
fn sync_keeps_skipped_names_even_without_any_new_data() {
    for add in [true, false] {
        let temp = make_temp_dir();
        let dir = temp.path();
        for name in ["a", "b", "c"] {
            fs::write(dir.join(name), name).unwrap();
        }
        ok(dir, &["a", "set.rar", "a", "c"]);
        fs::write(dir.join("a"), "changed").unwrap();
        let mut args = vec!["a", "-as", "-o-", "-df", "set.rar", "a"];
        if add {
            args.push("b");
        }
        ok(dir, &args);
        let mut expected = vec![b"a".to_vec()];
        if add {
            expected.push(b"b".to_vec());
        }
        assert_eq!(payloads(&dir.join("set.rar")), expected);
        assert_eq!(fs::read(dir.join("a")).unwrap(), b"changed");
        assert_eq!(dir.join("b").exists(), !add);
        if !add {
            let unchanged = fs::read(dir.join("set.rar")).unwrap();
            let noop = run_rar(&["a", "-as", "-o-", "set.rar", "a"], dir);
            assert_eq!(noop.status.code(), Some(10));
            assert_eq!(fs::read(dir.join("set.rar")).unwrap(), unchanged);
        }
    }
}

#[test]
fn sync_with_versions_keeps_history_but_removes_stale_names() {
    for format in ["-ma4", "-ma5"] {
        let temp = make_temp_dir();
        let dir = temp.path();
        fs::write(dir.join("a"), "old").unwrap();
        fs::write(dir.join("b"), "stale").unwrap();
        ok(dir, &["a", format, "set.rar", "a", "b"]);
        fs::write(dir.join("a"), "new").unwrap();
        ok(dir, &["a", "-as", "-ver", "set.rar", "a"]);
        assert_eq!(payloads(&dir.join("set.rar")), [b"old", b"new"]);
    }
}

fn module(dir: &Path) {
    let path = dir.join("module.sfx");
    fs::write(&path, [0x55; 600]).unwrap();
    secure_module(&path);
}

#[test]
fn replacement_preserves_sfx_prefix_comment_and_access() {
    for format in ["-ma15", "-ma2", "-ma4", "-ma5"] {
        for comment in [true, false] {
            let temp = make_temp_dir();
            let dir = temp.path();
            module(dir);
            fs::write(dir.join("a"), "old").unwrap();
            set_mtime(&dir.join("a"), Duration::from_secs(1_000_000_000));
            fs::write(dir.join("note"), "comment").unwrap();
            let mut args = vec!["a", format, "-sfxmodule.sfx", "set.rar", "a"];
            if comment {
                args.insert(2, "-znote");
            }
            ok(dir, &args);
            let name = if cfg!(windows) { "set.exe" } else { "set.sfx" };
            fs::write(dir.join("a"), "new").unwrap();
            ok(dir, &[if comment { "a" } else { "u" }, name, "a"]);
            let path = dir.join(name);
            assert!(fs::read(&path).unwrap().starts_with(&[0x55; 600]));
            assert_eq!(payloads(&path), [b"new"]);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o700);
            }
            let mut reader = ArchiveReader::open(path).unwrap();
            assert_eq!(
                reader.comment().unwrap(),
                comment.then(|| b"comment".to_vec())
            );
        }
    }
}

#[test]
fn solid_repack_and_volume_rename_preserve_sfx() {
    for format in ["-ma15", "-ma2", "-ma4", "-ma5"] {
        let temp = make_temp_dir();
        let dir = temp.path();
        module(dir);
        fs::write(dir.join("a"), [1; 5600]).unwrap();
        fs::write(dir.join("b"), [2; 5600]).unwrap();
        let ext = if cfg!(windows) { "exe" } else { "sfx" };
        let name = if format == "-ma5" {
            ok(
                dir,
                &[
                    "a",
                    format,
                    "-sfxmodule.sfx",
                    "-m0",
                    "-v4k",
                    "-rv1",
                    "set.rar",
                    "a",
                ],
            );
            let name = format!("set.part1.{ext}");
            ok(dir, &["rn", &name, "a", "new"]);
            let second = dir.join("set.part2.rar");
            let saved = fs::read(&second).unwrap();
            fs::remove_file(&second).unwrap();
            ok(dir, &["rc", "set.part1.rev"]);
            assert_eq!(fs::read(second).unwrap(), saved);
            name
        } else {
            ok(
                dir,
                &["a", format, "-sfxmodule.sfx", "-s", "set.rar", "a", "b"],
            );
            let name = format!("set.{ext}");
            fs::write(dir.join("a"), [3; 3600]).unwrap();
            ok(dir, &["a", &name, "a"]);
            name
        };
        assert!(fs::read(dir.join(&name)).unwrap().starts_with(&[0x55; 600]));
        ok(dir, &["t", &name]);
    }
}

#[test]
fn rev_protects_the_complete_sfx_and_recognises_its_first_volume() {
    for format in ["-ma4", "-ma5"] {
        let temp = make_temp_dir();
        let dir = temp.path();
        module(dir);
        fs::write(dir.join("a"), [7; 5600]).unwrap();
        ok(
            dir,
            &[
                "a",
                format,
                "-m0",
                "-sfxmodule.sfx",
                "-v4k",
                "-rv1",
                "-t",
                "set.rar",
                "a",
            ],
        );
        let first = dir.join(if cfg!(windows) {
            "set.part1.exe"
        } else {
            "set.part1.sfx"
        });
        if format == "-ma4" {
            let second = fs::read(dir.join("set.part2.rar")).unwrap();
            ok(dir, &["k", first.file_name().unwrap().to_str().unwrap()]);
            assert_eq!(fs::read(dir.join("set.part2.rar")).unwrap(), second);
        }
        let bytes = fs::read(&first).unwrap();
        assert_eq!(bytes.len(), 4096);
        assert!(bytes.starts_with(&[0x55; 600]));
        let repair = ["rc", "set.part1.rev"];
        ok(dir, &repair);
        assert!(!dir.join("set.part1.rar").exists());
        let second = dir.join("set.part2.rar");
        let expected = fs::read(&second).unwrap();
        fs::remove_file(&second).unwrap();
        ok(dir, &repair);
        assert_eq!(fs::read(&second).unwrap(), expected);
        fs::remove_file(&first).unwrap();
        ok(dir, &repair);
        assert_eq!(fs::read(dir.join("set.part1.rar")).unwrap(), bytes);
    }
}

#[test]
fn unsupported_legacy_sfx_layouts_leave_inputs_and_no_output() {
    for (version, option, size) in [
        ("-ma4", "-hpabc", "-v4k"),
        ("-ma4", "-vn", "-v4k"),
        ("-ma4", "-m0", "-v1k"),
        ("-ma2", "-m0", "-v4k"),
    ] {
        let temp = make_temp_dir();
        let dir = temp.path();
        module(dir);
        fs::write(dir.join("a"), [7; 5600]).unwrap();
        let out = run_rar(
            &[
                "a",
                version,
                option,
                "-sfxmodule.sfx",
                size,
                "-rv1",
                "-df",
                "set.rar",
                "a",
            ],
            dir,
        );
        assert!(!out.status.success(), "{version} {option}: {out:?}");
        assert_eq!(fs::read(dir.join("a")).unwrap(), [7; 5600]);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 2, "{version} {option}");
    }
}

#[test]
fn bare_sizes_are_bytes_except_for_volume_size() {
    let temp = make_temp_dir();
    let dir = temp.path();
    fs::write(dir.join("a"), [1]).unwrap();
    fs::write(dir.join("b"), [2; 3]).unwrap();
    ok(dir, &["a", "-sl2", "-df", "small.rar", "a", "b"]);
    assert!(!dir.join("a").exists());
    assert!(dir.join("b").exists());
    ok(dir, &["a", "-sm2", "big.rar", "b"]);
    for limit in ["--max-unpacked", "--max-total-unpacked"] {
        let result = run_rar(&["x", limit, "2", "-o+", "big.rar", "out/"], dir);
        assert_eq!(result.status.code(), Some(8), "{result:?}");
        assert!(!dir.join("out/b").exists());
    }
    fs::write(dir.join("b"), [42; 1500]).unwrap();
    ok(dir, &["a", "-m0", "-v1", "parts.rar", "b"]);
    assert_eq!(dir.join("parts.part1.rar").metadata().unwrap().len(), 1000);
}

#[test]
fn stdout_charges_total_before_each_member() {
    for first in [768, 1024, 1025] {
        let temp = make_temp_dir();
        let dir = temp.path();
        fs::write(dir.join("a"), vec![12; first]).unwrap();
        fs::write(dir.join("b"), b"").unwrap();
        fs::write(dir.join("c"), [23; 768]).unwrap();
        ok(dir, &["a", "set.rar", "a", "b", "c"]);
        for cli in [RAR_CLI, UNRAR_CLI] {
            for command in ["p", "x", "e"] {
                let mut cmd = Command::new(cli);
                cmd.current_dir(dir).arg(command);
                if command != "p" {
                    cmd.arg("-so");
                }
                let result = cmd
                    .args(["-idq", "--max-total-unpacked", "1k", "set.rar"])
                    .output()
                    .unwrap();
                assert_eq!(result.status.code(), Some(8), "{cli} {command}: {result:?}");
                assert_eq!(
                    result.stdout,
                    vec![12; if first > 1024 { 0 } else { first }]
                );
            }
        }
    }
}

#[test]
fn replacing_last_member_keeps_existing_single_output_and_private_mode() {
    let temp = make_temp_dir();
    let dir = temp.path();
    fs::write(dir.join("data"), b"old").unwrap();
    ok(dir, &["a", "set.rar", "data"]);
    let path = dir.join("set.rar");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    fs::write(dir.join("data"), [42; 6000]).unwrap();
    ok(dir, &["a", "-df", "-m0", "-v2k", "set.rar", "data"]);
    assert_eq!(payloads(&path), [vec![42; 6000]]);
    assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn pre_rar5_update_keeps_solid_and_accepts_a_minimal_header() {
    for format in ["-ma15", "-ma2", "-ma4"] {
        let temp = make_temp_dir();
        let dir = temp.path();
        for name in ["a", "b"] {
            fs::write(dir.join(name), b"compressible".repeat(500)).unwrap();
            set_mtime(&dir.join(name), Duration::from_secs(1_000_000_000));
        }
        ok(dir, &["a", format, "-m0", "short.rar", "a"]);
        ok(dir, &["rn", "short.rar", "a", "new"]);
        assert!(
            ArchiveReader::open(dir.join("short.rar"))
                .unwrap()
                .unique_entry("new")
                .is_ok()
        );
        ok(dir, &["a", format, "-s", "set.rar", "a", "b"]);
        for name in ["a", "b"] {
            fs::write(dir.join(name), b"updated".repeat(1200)).unwrap();
        }
        ok(dir, &["u", "set.rar", "a", "b"]);
        assert!(ArchiveReader::open(dir.join("set.rar")).unwrap().is_solid());
    }
}

#[test]
fn link_optimisation_respects_the_target_format_and_reference_order() {
    for format in ["-ma14", "-ma5"] {
        for switch in ["-oi", "-oh"] {
            let temp = make_temp_dir();
            let dir = temp.path();
            let data = vec![7; 69999];
            fs::write(dir.join("a"), &data).unwrap();
            fs::hard_link(dir.join("a"), dir.join("b")).unwrap();
            ok(dir, &["a", format, switch, "set.rar", "a", "b"]);
            ok(dir, &["t", "set.rar"]);
            let path = dir.join("set.rar");
            if format == "-ma14" {
                assert_eq!(payloads(&path), [data.as_slice(), data.as_slice()]);
                let before = fs::read(&path).unwrap();
                for args in [
                    &["a", "set.rar", "a"][..],
                    &["u", "set.rar", "a"],
                    &["f", "set.rar", "a"],
                    &["rn", "set.rar", "a", "new"],
                    &["k", "set.rar"],
                    &["d", "set.rar", "a"],
                ] {
                    let out = run_rar(args, dir);
                    assert_eq!(out.status.code(), Some(4), "{args:?}: {out:?}");
                    assert_eq!(fs::read(&path).unwrap(), before);
                }
            } else {
                ok(dir, &["a", "set.rar", "a"]);
                let reader = ArchiveReader::open(&path).unwrap();
                let entries: Vec<_> = reader.entries().collect();
                assert_eq!(entries[0].name(), "a");
                assert_eq!(entries[1].name(), "b");
                assert_eq!(entries[1].metadata().unpacked_size(), 69999);
                assert_eq!(entries[1].metadata().redirect().unwrap().target, "a");
                ok(dir, &["x", "set.rar", "out/"]);
                assert_eq!(fs::read(dir.join("out/b")).unwrap(), data);
            }
        }
    }
}
