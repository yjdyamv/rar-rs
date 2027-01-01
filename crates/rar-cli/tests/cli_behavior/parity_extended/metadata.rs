//! Editing archive parameters and restoring saved names and timestamps.

use crate::support::{RAR_CLI, make_temp_dir, set_mtime};

/// `ch` with no switches copies the archive; `-tl` stamps it with the newest
/// member time, `-tk` keeps the old stamp, `-z`/`-rr` edit parameters.
#[test]
fn ch_copies_and_edits_archive_parameters() {
    use std::time::{Duration, UNIX_EPOCH};

    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"data").unwrap();
    let member_secs = 1_500_000_000u64;
    let member_time = UNIX_EPOCH + Duration::from_secs(member_secs);
    set_mtime(&dir.path().join("a.txt"), Duration::from_secs(member_secs));
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&["a", "-y", "-idq", "ch.rar", "a.txt"]);
    assert!(out.status.success(), "{out:?}");

    let archive = dir.path().join("ch.rar");
    let old = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    set_mtime(&archive, Duration::from_secs(1_600_000_000));
    let out = run(&["ch", "-tk", "ch.rar"]);
    assert!(out.status.success(), "{out:?}");
    let kept = std::fs::metadata(&archive).unwrap().modified().unwrap();
    assert_eq!(kept, old);

    let out = run(&["ch", "-tl", "ch.rar"]);
    assert!(out.status.success(), "{out:?}");
    let latest = std::fs::metadata(&archive).unwrap().modified().unwrap();
    assert_eq!(latest, member_time);

    let out = run(&["ch", "ch.rar"]);
    assert!(out.status.success(), "{out:?}");
    let copied = std::fs::metadata(&archive).unwrap().modified().unwrap();
    assert!(
        copied > latest,
        "plain ch refreshes the file time: {copied:?}"
    );

    std::fs::write(dir.path().join("c.txt"), b"edited comment\n").unwrap();
    let out = run(&["ch", "-idq", "-zc.txt", "ch.rar"]);
    assert!(out.status.success(), "{out:?}");
    let written = run(&["cw", "ch.rar"]);
    assert!(written.status.success(), "{written:?}");
    assert_eq!(written.stdout, b"edited comment\n", "{written:?}");

    let out = run(&["ch", "-idq", "-rr5%", "ch.rar"]);
    assert!(out.status.success(), "{out:?}");
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    assert!(
        rar.recovery_record().unwrap().is_some(),
        "ch -rr5% must add an inline record"
    );
}

#[test]
fn archive_metadata_saved_refreshed_and_restored() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"b").unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };

    // `-ams` stores the original name and creation time.
    let out = run(&["a", "-idq", "-y", "-ams", "meta.rar", "a.txt"]);
    assert!(out.status.success(), "{out:?}");
    let mut rar = rar_rs::ArchiveReader::open(dir.path().join("meta.rar")).unwrap();
    let metadata = rar.archive_origin().unwrap().expect("record saved");
    assert_eq!(metadata.name, "meta.rar");

    // `lt` prints both fields, the time with a ninth-digit nanosecond field.
    let out = run(&["lt", "meta.rar"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("Original name: meta.rar"), "{text}");
    let line = text
        .lines()
        .find(|line| line.starts_with("Original time:"))
        .expect("time line");
    assert!(
        line.split(',').count() == 2 && line.len() > "Original time: ".len() + 18,
        "{line}"
    );

    // An append without `-ams` drops the record, like WinRAR.
    let out = run(&["a", "-idq", "-y", "meta.rar", "b.txt"]);
    assert!(out.status.success(), "{out:?}");
    let mut rar = rar_rs::ArchiveReader::open(dir.path().join("meta.rar")).unwrap();
    assert!(rar.archive_origin().unwrap().is_none(), "dropped on append");
    let out = run(&["l", "meta.rar"]);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("Original name:"));

    // `-ams` on the append refreshes it.
    let out = run(&["a", "-idq", "-y", "-ams", "meta.rar", "a.txt"]);
    assert!(out.status.success(), "{out:?}");
    let mut rar = rar_rs::ArchiveReader::open(dir.path().join("meta.rar")).unwrap();
    assert_eq!(rar.archive_origin().unwrap().unwrap().name, "meta.rar");

    // `ch -amr` renames the archive back to the saved name and sets its time.
    std::fs::copy(dir.path().join("meta.rar"), dir.path().join("renamed.rar")).unwrap();
    let out = run(&["d", "-idq", "meta.rar", "a.txt"]);
    assert!(out.status.success(), "{out:?}");
    // The record still names meta.rar, so restoring renames renamed.rar.
    std::fs::remove_file(dir.path().join("meta.rar")).unwrap();
    let out = run(&["ch", "-amr", "renamed.rar"]);
    assert!(out.status.success(), "{out:?}");
    assert!(dir.path().join("meta.rar").exists(), "renamed back");
    assert!(!dir.path().join("renamed.rar").exists());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("renamed.rar is renamed to meta.rar"),
        "{text}"
    );

    // No record: `-amr` is a silent no-op with exit 0.
    let out = run(&["a", "-idq", "-y", "plain.rar", "a.txt"]);
    assert!(out.status.success());
    let out = run(&["ch", "-amr", "plain.rar"]);
    assert!(out.status.success(), "{out:?}");
    assert!(dir.path().join("plain.rar").exists());
}

#[test]
fn archive_metadata_follows_each_volume_of_a_set() {
    let dir = make_temp_dir();
    let data: Vec<u8> = (0..40_000u32).map(|i| (i * 37) as u8).collect();
    std::fs::write(dir.path().join("big.bin"), &data).unwrap();
    std::fs::write(dir.path().join("extra.txt"), b"extra").unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    let names = |part: &str| {
        let out = run(&["lt", part]);
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let out = run(&[
        "a", "-idq", "-y", "-ams", "-m0", "-v8k", "set.rar", "big.bin",
    ]);
    assert!(out.status.success(), "{out:?}");
    let mut volumes: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("set.part") && name.ends_with(".rar"))
        .collect();
    volumes.sort();
    assert!(volumes.len() >= 2, "{volumes:?}");
    for (index, volume) in volumes.iter().enumerate() {
        let expected = if index == 0 {
            "Original name: set.rar".to_string()
        } else {
            format!("Original name: {volume}")
        };
        let text = names(volume);
        assert!(text.contains(&expected), "{volume}: {text}");
    }

    // An append that rebuilds the set keeps every volume's own record.
    let out = run(&[
        "a",
        "-idq",
        "-y",
        "-ams",
        "-m0",
        "-v8k",
        "set.rar",
        "extra.txt",
    ]);
    assert!(out.status.success(), "{out:?}");
    let mut volumes: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("set.part") && name.ends_with(".rar"))
        .collect();
    volumes.sort();
    for (index, volume) in volumes.iter().enumerate() {
        let text = names(volume);
        let expected = if index == 0 {
            "Original name: set.rar".to_string()
        } else {
            format!("Original name: {volume}")
        };
        assert!(text.contains(&expected), "{volume}: {text}");
    }

    // Without `-ams` the append drops every volume's record.
    let out = run(&["a", "-idq", "-y", "-m0", "-v8k", "set.rar", "extra.txt"]);
    assert!(out.status.success(), "{out:?}");
    for volume in &volumes {
        assert!(
            !names(volume).contains("Original name:"),
            "{volume} kept it"
        );
    }
}

#[test]
fn ch_amr_asks_before_overwriting_the_saved_name() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    assert!(
        run(&["a", "-idq", "-y", "-ams", "saved.rar", "a.txt"])
            .status
            .success()
    );
    let copy = |to: &str| std::fs::copy(dir.path().join("saved.rar"), dir.path().join(to)).unwrap();
    let answer = |to: &str, reply: &str| {
        std::fs::write(dir.path().join("answer.txt"), reply).unwrap();
        let input = std::fs::File::open(dir.path().join("answer.txt")).unwrap();
        std::process::Command::new(RAR_CLI)
            .args(["ch", "-amr", to])
            .current_dir(dir.path())
            .stdin(input)
            .output()
            .unwrap()
    };

    copy("renamed.rar");
    let out = answer("renamed.rar", "n\n");
    assert!(out.status.success(), "{out:?}");
    assert!(dir.path().join("renamed.rar").exists(), "declined rename");
    assert!(dir.path().join("saved.rar").exists(), "target untouched");

    copy("renamed.rar");
    let out = answer("renamed.rar", "y\n");
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("is renamed to saved.rar"));
    assert!(!dir.path().join("renamed.rar").exists(), "renamed");

    // A closed stdin aborts the program like the official tools (exit 12).
    copy("renamed.rar");
    let out = std::process::Command::new(RAR_CLI)
        .args(["ch", "-amr", "renamed.rar"])
        .current_dir(dir.path())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(12), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("Program aborted"));
    assert!(dir.path().join("renamed.rar").exists(), "eof keeps it");
}

#[test]
fn ch_on_a_directory_is_an_empty_mask_not_an_error() {
    let dir = make_temp_dir();
    std::fs::create_dir(dir.path().join("folder")).unwrap();
    let quiet = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["ch", "-idq", "folder"])
        .output()
        .unwrap();
    assert_eq!(quiet.status.code(), Some(0), "{quiet:?}");
    assert!(
        quiet.stdout.is_empty() && quiet.stderr.is_empty(),
        "{quiet:?}"
    );

    let loud = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["ch", "folder"])
        .output()
        .unwrap();
    assert_eq!(loud.status.code(), Some(0), "{loud:?}");
    assert_eq!(String::from_utf8_lossy(&loud.stdout).trim(), "Done");
}

#[test]
fn ch_amr_respects_overwrite_modes_without_a_console() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.bin"), vec![7u8; 512]).unwrap();
    // `a -ams` stores the archive's own name in its metadata.
    std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-ams", "-m0", "saved.rar"])
        .arg(dir.path().join("a.bin"))
        .output()
        .unwrap();
    let base = std::fs::read(dir.path().join("saved.rar")).unwrap();

    let run = |mode: Option<&str>| {
        let work = make_temp_dir();
        std::fs::write(work.path().join("saved.rar"), &base).unwrap();
        std::fs::write(work.path().join("copy.rar"), &base).unwrap();
        let mut cmd = std::process::Command::new(RAR_CLI);
        cmd.current_dir(work.path()).args(["ch", "-amr", "-idq"]);
        if let Some(mode) = mode {
            cmd.arg(mode);
        }
        cmd.stdin(std::process::Stdio::piped());
        let mut child = cmd.arg("copy.rar").spawn().unwrap();
        use std::io::Write as _;
        // `-o+`/`-o-` never read stdin: the child can finish and close the
        // pipe before the answer line lands, so a BrokenPipe here is not a
        // failure — the exit code and file states below are the real check.
        // Without `-o` the overwrite question is asked and the line consumed.
        let mut stdin = child.stdin.take().expect("piped stdin");
        if let Err(e) = stdin.write_all(b"y\n") {
            assert!(
                e.kind() == std::io::ErrorKind::BrokenPipe,
                "writing the overwrite answer: {e}"
            );
        }
        drop(stdin);
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        (
            work.path().join("saved.rar").exists(),
            work.path().join("copy.rar").exists(),
        )
    };

    // `-y` answers the question up front, without reading stdin.
    let work = make_temp_dir();
    std::fs::write(work.path().join("saved.rar"), &base).unwrap();
    std::fs::write(work.path().join("copy.rar"), &base).unwrap();
    let out = std::process::Command::new(RAR_CLI)
        .current_dir(work.path())
        .args(["ch", "-amr", "-idq", "-y", "copy.rar"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(work.path().join("saved.rar").exists());
    assert!(!work.path().join("copy.rar").exists());
    // `-o+` skips the question; without it the piped answer line decides.
    assert_eq!(run(None), (true, false));
    assert_eq!(run(Some("-o+")), (true, false));
    // `-o-` leaves the source archive alone.
    assert_eq!(run(Some("-o-")), (true, true));
}

#[test]
fn ch_amr_on_a_volume_set_restores_time_without_renaming() {
    use std::time::{Duration, UNIX_EPOCH};

    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.bin"), vec![3u8; 4096]).unwrap();
    let ok = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-ams", "-m0", "-v1k", "set.rar", "a.bin"])
        .output()
        .unwrap();
    assert!(ok.status.success(), "{ok:?}");
    let part1 = dir.path().join("set.part1.rar");
    assert!(part1.exists(), "need more than one volume");

    set_mtime(&part1, Duration::from_secs(1_000_000_000));
    let out = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["ch", "-amr", "-idq", "-y", "set.part1.rar"])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(part1.exists(), "renaming part 1 would break the set");
    assert!(!dir.path().join("set.rar").exists(), "no base-name copy");
    let restored = std::fs::metadata(&part1).unwrap().modified().unwrap();
    assert!(
        restored > UNIX_EPOCH + Duration::from_secs(1_500_000_000),
        "time was not restored: {restored:?}"
    );
}
