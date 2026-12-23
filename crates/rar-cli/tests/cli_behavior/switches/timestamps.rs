use crate::support::{RAR_CLI, UNRAR_CLI, created_time, make_temp_dir};
// ── -ts file time save/restore (WinRAR 7.23 aligned) ───────────────────────

/// `-ts` stores the creation/access times and `unrar x -ts` restores
/// them alongside the modification time (Windows can set all three;
/// Unix restores mtime + atime).
#[test]
fn cli_ts_saves_and_restores_file_times() {
    let dir = make_temp_dir();
    let file = dir.path().join("t.txt");
    std::fs::write(&file, b"ts payload").unwrap();
    let src_mtime = std::fs::metadata(&file).unwrap().modified().unwrap();
    let src_ctime = created_time(&file);

    // Default: only mtime is stored (no ctime/atime in the extra record).
    let archive = dir.path().join("def.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("t.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    {
        let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let e = rar.entry(rar.unique_entry("t.txt").unwrap()).unwrap();
        assert!(e.raw_ctime().is_none(), "default must not store ctime");
        assert!(e.raw_atime().is_none(), "default must not store atime");
    }

    // -ts: all three times stored with ns precision.
    let archive = dir.path().join("all.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ts", "-idq"])
        .arg(&archive)
        .arg("t.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    {
        let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let e = rar.entry(rar.unique_entry("t.txt").unwrap()).unwrap();
        assert!(e.raw_ctime().is_some(), "-ts must store ctime");
        if let Some(src_ctime) = src_ctime {
            let c = e.raw_ctime().unwrap();
            let restored = rar_rs::civil_time::system_time_from_unix(c.0, i64::from(c.1)).unwrap();
            let diff = restored
                .duration_since(src_ctime)
                .unwrap_or_else(|_| src_ctime.duration_since(restored).unwrap());
            assert!(
                diff < std::time::Duration::from_secs(2),
                "stored ctime {restored:?} far from source {src_ctime:?}"
            );
        }
    }

    // Extract with -ts: mtime and (Windows) creation time restored.
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-ts", "-y"])
        .arg(&archive)
        .args(["--dest"])
        .arg(&out)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let extracted = out.join("t.txt");
    let dst_mtime = std::fs::metadata(&extracted).unwrap().modified().unwrap();
    assert!(
        dst_mtime.duration_since(src_mtime).unwrap_or_default() < std::time::Duration::from_secs(2),
        "extracted mtime must match the source"
    );
    if let Some(src_ctime) = src_ctime {
        let dst_ctime = created_time(&extracted);
        if let Some(dst_ctime) = dst_ctime {
            let diff = dst_ctime
                .duration_since(src_ctime)
                .unwrap_or_else(|_| src_ctime.duration_since(dst_ctime).unwrap());
            assert!(
                diff < std::time::Duration::from_secs(2),
                "extracted ctime {dst_ctime:?} must match source {src_ctime:?}"
            );
        }
    }

    // -ts1: 1-second precision (ns fields zero).
    let archive = dir.path().join("sec.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ts1", "-idq"])
        .arg(&archive)
        .arg("t.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    {
        let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let e = rar.entry(rar.unique_entry("t.txt").unwrap()).unwrap();
        assert_eq!(
            e.raw_mtime_ns(),
            Some(0),
            "-ts1 must store second precision"
        );
    }

    // -ts-: no times stored at all.
    let archive = dir.path().join("none.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ts-", "-idq"])
        .arg(&archive)
        .arg("t.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    {
        let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let e = rar.entry(rar.unique_entry("t.txt").unwrap()).unwrap();
        assert!(e.raw_ctime().is_none() && e.raw_atime().is_none());
        assert!(
            e.raw_mtime_ns().is_none(),
            "-ts- must not write a time extra record"
        );
        assert_eq!(e.raw_mtime(), 0, "-ts- must omit the header time field");
        assert!(!e.has_mtime(), "no stored time at all");
    }
    let listing = std::process::Command::new(RAR_CLI)
        .arg("l")
        .arg(&archive)
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&listing.stdout).contains("????-??-?? ??:??"),
        "a member without time renders ???? like WinRAR"
    );

    // Invalid specs are rejected.
    let out = std::process::Command::new(RAR_CLI)
        .args(["a", "--ts=xyz"])
        .arg(dir.path().join("badts.rar"))
        .arg("t.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(!out.status.success(), "invalid -ts spec must be rejected");
}

/// `-tk[<date>]`: a bare `-tk` keeps the archive time on update; an
/// attached date sets it (same local wall clock, so offsets cancel out).
#[test]
fn cli_tk_keeps_or_sets_archive_time() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();

    let dated_a = dir.path().join("a.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-tk2020-01-01"])
        .arg(&dated_a)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let dated_b = dir.path().join("b.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-tk2021-01-01"])
        .arg(&dated_b)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let a = std::fs::metadata(&dated_a).unwrap().modified().unwrap();
    let b = std::fs::metadata(&dated_b).unwrap().modified().unwrap();
    assert_eq!(
        b.duration_since(a).unwrap().as_secs(),
        366 * 86_400,
        "-tk<date> must set the requested local date"
    );

    // Equivalent compact and separated forms agree.
    let dated_c = dir.path().join("c.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-tk20200102030405"])
        .arg(&dated_c)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let c = std::fs::metadata(&dated_c).unwrap().modified().unwrap();
    assert_eq!(
        c.duration_since(a).unwrap().as_secs(),
        86_400 + 3 * 3600 + 4 * 60 + 5
    );

    // Bare `-tk` keeps the time across an update.
    let kept = std::fs::metadata(&dated_a).unwrap().modified().unwrap();
    std::fs::write(dir.path().join("g.txt"), b"g").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["u", "-idq", "-tk"])
        .arg(&dated_a)
        .arg("g.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        std::fs::metadata(&dated_a).unwrap().modified().unwrap(),
        kept
    );
}

/// `-ag` appends a `YYYYMMDDHHMMSS` stamp to the archive name.
#[test]
fn cli_ag_generates_a_stamped_name() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"a").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ag", "-idq", "backup.rar", "f.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let stamped: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("backup") && name.ends_with(".rar"))
        .collect();
    assert_eq!(stamped.len(), 1, "{stamped:?}");
    let name = &stamped[0];
    let stamp = name
        .strip_prefix("backup")
        .and_then(|rest| rest.strip_suffix(".rar"))
        .unwrap_or_else(|| panic!("unexpected -ag name: {name}"));
    assert_eq!(stamp.len(), 14, "{name}");
    assert!(stamp.chars().all(|c| c.is_ascii_digit()), "{name}");
}

/// `rar x -ts` restores creation/access times like `unrar x -ts`: the `rar`
/// binary used to reject `-ts` on extraction while `unrar` accepted it.
#[test]
fn cli_rar_extract_ts_restores_creation_time() {
    let dir = make_temp_dir();
    let file = dir.path().join("t.txt");
    std::fs::write(&file, b"ts payload").unwrap();
    let src_ctime = created_time(&file);

    let archive = dir.path().join("rar-ts.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ts", "-idq"])
        .arg(&archive)
        .arg("t.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let out = dir.path().join("out");
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-tsc", "-tsa", "-y"])
        .arg(&archive)
        .arg("--dest")
        .arg(&out)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "rar x -tsc must be accepted");
    let extracted = out.join("t.txt");
    assert!(extracted.exists(), "extraction must write the member");
    if let Some(src_ctime) = src_ctime
        && let Some(dst_ctime) = created_time(&extracted)
    {
        let diff = dst_ctime
            .duration_since(src_ctime)
            .unwrap_or_else(|_| src_ctime.duration_since(dst_ctime).unwrap());
        assert!(
            diff < std::time::Duration::from_secs(2),
            "rar x -tsc must restore the creation time ({dst_ctime:?} vs {src_ctime:?})"
        );
    }
}

/// `-ts-` / `-tsm-` on extraction suppress the modification-time restore:
/// the extracted file keeps the current time instead of the stored one
/// (WinRAR restores mtime by default, `-ts-` turns that off). Previously the
/// flag was parsed but ignored -- mtime was always restored.
#[test]
fn cli_extract_ts_minus_suppresses_the_modification_time_restore() {
    let dir = make_temp_dir();
    let file = dir.path().join("t.txt");
    std::fs::write(&file, b"payload").unwrap();
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(old))
        .unwrap();

    let archive = dir.path().join("ts.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("t.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    // Default extraction restores the stored modification time.
    let plain = dir.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-o+", "-idq"])
        .arg(&archive)
        .arg(format!("{}{}", plain.display(), std::path::MAIN_SEPARATOR))
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        std::fs::metadata(plain.join("t.txt"))
            .unwrap()
            .modified()
            .unwrap(),
        old,
        "the default must restore the stored modification time"
    );

    // `-ts-` leaves the current time in place: there is nothing to restore.
    for (binary, sub) in [(RAR_CLI, "off"), (UNRAR_CLI, "off-unrar")] {
        let dest = dir.path().join(sub);
        std::fs::create_dir_all(&dest).unwrap();
        let status = std::process::Command::new(binary)
            .args(["x", "-o+", "-ts-", "-idq"])
            .arg(&archive)
            .arg(format!("{}{}", dest.display(), std::path::MAIN_SEPARATOR))
            .status()
            .unwrap();
        assert!(status.success(), "{binary} x -ts- must succeed");
        let got = std::fs::metadata(dest.join("t.txt"))
            .unwrap()
            .modified()
            .unwrap();
        assert_ne!(got, old, "{binary}: -ts- must not restore the stored mtime");
        assert!(
            got > old + std::time::Duration::from_secs(86_400),
            "{binary}: -ts- leaves the current time, got {got:?}"
        );
    }
}

/// `-tsp` snapshots the source access time before reading. A pre-1970 atime
/// used to be cast to `u64`, which made the `SystemTime + Duration` snapshot
/// panic; it must survive the archive pass unchanged.
#[cfg(unix)]
#[test]
fn cli_tsp_keeps_pre_epoch_access_time() {
    use std::time::{Duration, UNIX_EPOCH};

    let dir = make_temp_dir();
    let file = dir.path().join("old.txt");
    std::fs::write(&file, b"tsp payload").unwrap();
    let pre_epoch = UNIX_EPOCH - Duration::from_secs(315_619_200); // 1960-01-01
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_times(
            std::fs::FileTimes::new()
                .set_accessed(pre_epoch)
                .set_modified(pre_epoch),
        )
        .unwrap();

    let archive = dir.path().join("tsp.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-tsp", "-idq"])
        .arg(&archive)
        .arg("old.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(
        status.success(),
        "rar a -tsp must not panic on a pre-1970 atime"
    );

    let atime = std::fs::metadata(&file).unwrap().accessed().unwrap();
    let diff = atime
        .duration_since(pre_epoch)
        .unwrap_or_else(|_| pre_epoch.duration_since(atime).unwrap());
    assert!(
        diff <= Duration::from_secs(1),
        "-tsp must restore the pre-1970 atime, got {atime:?}"
    );
}

/// A Windows RAR5 archive stores times as FILETIME, which is signed relative
/// to 1970. A 1960 mtime must survive archive creation and extraction instead
/// of being clamped to the epoch.
#[cfg(windows)]
#[test]
fn cli_ts_preserves_pre_epoch_mtime() {
    use std::time::{Duration, UNIX_EPOCH};

    let dir = make_temp_dir();
    let file = dir.path().join("old.txt");
    std::fs::write(&file, b"ts payload").unwrap();
    let pre_epoch = UNIX_EPOCH - Duration::from_secs(315_619_200); // 1960-01-01
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_times(
            std::fs::FileTimes::new()
                .set_accessed(pre_epoch)
                .set_modified(pre_epoch),
        )
        .unwrap();

    let archive = dir.path().join("old.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ts", "-idq"])
        .arg(&archive)
        .arg("old.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    {
        let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let e = rar.entry(rar.unique_entry("old.txt").unwrap()).unwrap();
        let stored = e.modified_time().unwrap();
        assert_eq!(stored, pre_epoch, "archive must keep the pre-1970 mtime");
        assert_eq!(e.accessed_time(), Some(pre_epoch));
    }

    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-ts", "-y"])
        .arg(&archive)
        .arg("--dest")
        .arg(&out)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        std::fs::metadata(out.join("old.txt"))
            .unwrap()
            .modified()
            .unwrap(),
        pre_epoch,
        "extraction must restore the pre-1970 mtime"
    );
}
