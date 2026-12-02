//! Archive-name masks: a prefixed volume set is read once, and the listing
//! commands keep official 6.23/7.23's lenient exit codes.
//!
//! The volume case used to compare a `/`-built match list with the native
//! separator `discover_volumes` returns, so on Windows `sub/set.part*.rar`
//! reprocessed every volume (with `-or` that produced `f1(1).txt`, ...). The
//! listing cases come from the same feature: a mask matching nothing and a bad
//! archive in the mask are both exit 0 for `l`/`lb`/`lt`/`v`/`vb`/`vt`.

use std::path::Path;
use std::process::Command;

const RAR: &str = env!("CARGO_BIN_EXE_rar");
const UNRAR: &str = env!("CARGO_BIN_EXE_unrar");

fn run(binary: &str, dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(binary)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|error| panic!("spawn {binary} {args:?}: {error}"))
}

fn file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .collect();
    names.sort();
    names
}

fn create_archive(dir: &Path, name: &str) {
    std::fs::write(dir.join("f.txt"), b"payload").unwrap();
    let out = run(RAR, dir, &["a", "-idq", "-m0", name, "f.txt"]);
    assert!(
        out.status.success(),
        "create {name}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A volume set behind a directory prefix must go through its first volume
/// once, whether the prefix is spelled with `/` or `\`. `-or` makes a second
/// pass visible as renamed duplicates instead of a silent skip.
#[test]
fn prefixed_volume_mask_extracts_the_set_once() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let members: Vec<String> = (1..=6).map(|i| format!("f{i}.txt")).collect();
    for (index, member) in members.iter().enumerate() {
        // Stored (`-m0`) at half the 1 KiB volume size, so the six members
        // cannot share one volume and each volume still carries a complete
        // member header (the per-volume pass the bug used to trigger).
        std::fs::write(sub.join(member), vec![index as u8; 512]).unwrap();
    }
    let mut args = vec!["a", "-idq", "-m0", "-v1k", "set.rar"];
    args.extend(members.iter().map(String::as_str));
    let out = run(RAR, &sub, &args);
    assert!(
        out.status.success(),
        "create the set: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let volumes = rar_rs::discover_volumes(&sub.join("set.part1.rar"));
    assert!(
        volumes.len() > 1,
        "expected a multi-volume set: {volumes:?}"
    );

    for (mask, destination) in [
        ("sub/set.part*.rar", "out-forward"),
        (r"sub\set.part*.rar", "out-backslash"),
    ] {
        let dest = dir.path().join(destination);
        std::fs::create_dir(&dest).unwrap();
        let dest_arg = dest.to_string_lossy().into_owned();
        let out = run(
            RAR,
            dir.path(),
            &["x", "-y", "-or", "-idq", mask, "--dest", &dest_arg],
        );
        assert_eq!(
            out.status.code(),
            Some(0),
            "{mask}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            file_names(&dest),
            members,
            "{mask}: the set must be read once, not per volume"
        );
    }
}

/// Official listings treat a mask that matches no archive as an empty listing
/// (exit 0); only a literal missing archive is exit 10.
#[test]
fn listing_mask_matching_nothing_exits_zero() {
    let dir = tempfile::tempdir().unwrap();
    create_archive(dir.path(), "arc.rar");

    for binary in [RAR, UNRAR] {
        for command in ["l", "lb", "lt", "v", "vb", "vt"] {
            let out = run(binary, dir.path(), &[command, "zzz*.rar"]);
            assert_eq!(
                out.status.code(),
                Some(0),
                "{binary} {command} zzz*.rar: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
}

/// A bad archive inside the mask is reported but does not fail the listing,
/// and a literal bad archive is lenient too (`v`/`vt` used to exit 13).
#[test]
fn verbose_listings_continue_past_a_bad_archive() {
    let dir = tempfile::tempdir().unwrap();
    create_archive(dir.path(), "good.rar");
    std::fs::write(dir.path().join("bad.rar"), b"not a rar").unwrap();

    for binary in [RAR, UNRAR] {
        for command in ["v", "vt"] {
            for spec in ["*.rar", "bad.rar"] {
                let out = run(binary, dir.path(), &[command, spec]);
                assert_eq!(
                    out.status.code(),
                    Some(0),
                    "{binary} {command} {spec}: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                if spec == "*.rar" {
                    assert!(
                        String::from_utf8_lossy(&out.stdout).contains("f.txt"),
                        "{binary} {command}: the good archive must still be listed"
                    );
                }
            }
        }
    }
}
