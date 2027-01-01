//! Input selection and protection must survive command aliases, staging and
//! source cleanup. A successful `-t` alone does not prove either property.
use crate::support::{RAR_CLI, make_temp_dir, run_rar, set_mtime_ago};
use rar_rs::ArchiveReader;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const WRITES: &[&[&str]] = &[
    &["a"],
    &["m"],
    &["mf"],
    &["u"],
    &["f"],
    &["a", "-u"],
    &["a", "-f"],
];

fn stream(dir: &Path, args: &[&str]) -> Output {
    let mut child = Command::new(RAR_CLI)
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"stream data")
        .unwrap();
    child.wait_with_output().unwrap()
}

fn seed(dir: &Path, names: &[&str]) {
    for name in names {
        let path = dir.join(name);
        fs::write(&path, b"old").unwrap();
        set_mtime_ago(&path, 3600);
    }
    let output = run_rar(&[&["a", "set.rar"][..], names].concat(), dir);
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn stream_label_never_authorizes_disk_reads_or_deletion() {
    for &command in WRITES {
        for extra in [false, true] {
            let tmp = make_temp_dir();
            let dir = tmp.path();
            seed(dir, &["label"]);
            fs::write(dir.join("label"), b"local file").unwrap();
            fs::write(dir.join("other"), b"other").unwrap();
            let mut args = command.to_vec();
            args.extend(["-silabel", "-df", "set.rar"]);
            if extra {
                args.push("other");
            }
            let out = stream(dir, &args);
            assert!(out.status.success(), "{args:?}: {out:?}");
            assert_eq!(fs::read(dir.join("label")).unwrap(), b"local file");
            assert_eq!(fs::read(dir.join("other")).unwrap(), b"other");
            let mut reader = ArchiveReader::open(dir.join("set.rar")).unwrap();
            assert_eq!(reader.entries().len(), 1);
            let id = reader.unique_entry("label").unwrap();
            assert_eq!(reader.read_entry(id).unwrap(), b"stream data");
        }
    }
}

#[test]
fn stream_selection_uses_final_name_and_refuses_shared_stdin() {
    let tmp = make_temp_dir();
    let dir = tmp.path();
    seed(dir, &["label"]);
    let original = fs::read(dir.join("set.rar")).unwrap();
    for mode in ["-oi3", "-oi4"] {
        let out = run_rar(&["m", "-silabel", mode, "set.rar"], dir);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(fs::read(dir.join("set.rar")).unwrap(), original);
    }
    for args in [
        &["m", "-sid/LABEL", "-ep", "-cl", "-o-", "set.rar"][..],
        &["a", "-f", "-siother", "-df", "set.rar"],
        &["u", "-silabel", "-z", "set.rar"],
        &["a", "-silabel", "-x@", "set.rar"],
    ] {
        let out = run_rar(args, dir);
        assert!(!out.status.success(), "{args:?}: {out:?}");
        assert_eq!(fs::read(dir.join("set.rar")).unwrap(), original);
        assert_eq!(fs::read(dir.join("label")).unwrap(), b"old");
    }
}

#[test]
fn empty_include_pipe_does_not_select_the_working_directory() {
    for &command in WRITES.iter().chain([&["move"][..], &["create"]].iter()) {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        seed(dir, &["data"]);
        let original = fs::read(dir.join("set.rar")).unwrap();
        fs::write(dir.join("data"), b"new data").unwrap();
        let args = [command, &["-n@", "-df", "set.rar"]].concat();
        let out = run_rar(&args, dir);
        assert_eq!(out.status.code(), Some(7), "{args:?}: {out:?}");
        assert_eq!(fs::read(dir.join("data")).unwrap(), b"new data");
        assert_eq!(fs::read(dir.join("set.rar")).unwrap(), original);
    }
}

#[test]
fn filters_and_wipe_refusal_precede_any_write_or_cleanup() {
    for &command in WRITES {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        seed(dir, &["data"]);
        let original = fs::read(dir.join("set.rar")).unwrap();
        let content = vec![42; 6000];
        fs::write(dir.join("data"), &content).unwrap();
        for switch in ["-sl2", "-sm100000", "-ta20990101", "-dw"] {
            let args = [command, &[switch, "-df", "set.rar", "data"]].concat();
            let out = run_rar(&args, dir);
            if switch == "-dw" {
                assert!(!out.status.success(), "{args:?}: {out:?}");
            } else {
                assert_eq!(out.status.code(), Some(10), "{args:?}: {out:?}");
            }
            assert_eq!(fs::read(dir.join("data")).unwrap(), content);
            assert_eq!(fs::read(dir.join("set.rar")).unwrap(), original);
        }
    }
}

#[test]
fn excluded_file_does_not_consume_the_only_matching_slot() {
    let tmp = make_temp_dir();
    let dir = tmp.path();
    seed(dir, &["f"]);
    for (folder, data) in [("left", "excluded"), ("right", "ok")] {
        fs::create_dir(dir.join(folder)).unwrap();
        fs::write(dir.join(folder).join("f"), data).unwrap();
    }
    let out = run_rar(
        &[
            "a", "-f", "-df", "-ep1", "-sl3", "set.rar", "left/f", "right/f",
        ],
        dir,
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read(dir.join("left/f")).unwrap(), b"excluded");
    assert!(!dir.join("right/f").exists());
    let mut reader = ArchiveReader::open(dir.join("set.rar")).unwrap();
    let id = reader.unique_entry("f").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), b"ok");
}

#[test]
fn header_upgrade_rebuilds_all_or_refuses_without_publication() {
    for &command in WRITES {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        seed(dir, &["a", "b"]);
        let path = dir.join("set.rar");
        let original = fs::read(&path).unwrap();
        fs::write(dir.join("a"), b"new data").unwrap();
        let mut args = [command, &["-df", "-hpabc", "set.rar", "a"]].concat();
        let out = run_rar(&args, dir);
        assert!(!out.status.success(), "{args:?}: {out:?}");
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read(dir.join("a")).unwrap(), b"new data");
        fs::write(dir.join("b"), b"second").unwrap();
        args.push("b");
        let out = run_rar(&args, dir);
        assert!(out.status.success(), "{args:?}: {out:?}");
        assert!(!dir.join("a").exists() && !dir.join("b").exists());
        assert!(ArchiveReader::open(&path).is_err());
        let mut reader = ArchiveReader::open_with_password(&path, "abc").unwrap();
        assert!(reader.headers_encrypted());
        assert!(reader.entries().all(|e| e.is_encrypted()));
        let id = reader.unique_entry("a").unwrap();
        assert_eq!(reader.read_entry(id).unwrap(), b"new data");
    }
}

#[test]
fn a_plain_middle_volume_breaks_the_protected_prefix() {
    for format in ["-ma4", "-ma5"] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        fs::write(dir.join("input"), vec![42; 11_000]).unwrap();
        for (password, name) in [("-hpabc", "sealed.rar"), ("-pabc", "plain.rar")] {
            let out = run_rar(&["a", format, password, "-m0", "-v4k", name, "input"], dir);
            assert!(out.status.success(), "{out:?}");
        }
        let first = dir.join("sealed.part1.rar");
        let protected = || {
            let reader = ArchiveReader::open_with_password(&first, "abc").unwrap();
            // The existing 'any encrypted header' API is true for both sets.
            assert!(reader.headers_encrypted());
            rar_rs::internal::staging::protected_volumes(&reader)
        };
        assert_eq!(protected(), 3);
        fs::copy(dir.join("plain.part2.rar"), dir.join("sealed.part2.rar")).unwrap();
        assert_eq!(protected(), 1);
    }
}

#[test]
fn password_applies_to_the_selected_occurrence_not_the_whole_name() {
    for format in ["-ma4", "-ma5", "-ma7"] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        for folder in ["left", "right"] {
            fs::create_dir(dir.join(folder)).unwrap();
            let path = dir.join(folder).join("f");
            fs::write(&path, folder).unwrap();
            set_mtime_ago(&path, 3600);
        }
        let out = run_rar(&["a", format, "-ep1", "set.rar", "left/f", "right/f"], dir);
        assert!(out.status.success(), "{out:?}");
        set_mtime_ago(&dir.join("left/f"), 7200);
        fs::write(dir.join("right/f"), b"updated").unwrap();
        let out = run_rar(
            &["f", "-ep1", "-pabc", "-df", "set.rar", "left/f", "right/f"],
            dir,
        );
        assert!(out.status.success(), "{format}: {out:?}");
        assert!(dir.join("left/f").exists() && !dir.join("right/f").exists());
        let mut reader = ArchiveReader::open_with_password(dir.join("set.rar"), "abc").unwrap();
        let flags: Vec<_> = reader
            .entries_named("f")
            .map(|e| e.is_encrypted())
            .collect();
        assert_eq!(flags, [false, true]);
        let ids: Vec<_> = reader.entries().map(|e| e.id()).collect();
        assert_eq!(reader.read_entry(ids[0]).unwrap(), b"left");
        assert_eq!(reader.read_entry(ids[1]).unwrap(), b"updated");
    }
}
