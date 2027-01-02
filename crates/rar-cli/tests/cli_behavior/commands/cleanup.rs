//! Destructive cleanup requires the whole batch, not just a successful exit.
use crate::support::{RAR_CLI, UNRAR_CLI, make_temp_dir, run_rar};
use std::{fs, path::Path, process::Command};

fn ok(dir: &Path, args: &[&str]) {
    let out = run_rar(args, dir);
    assert!(out.status.success(), "{args:?}: {out:?}");
}

#[test]
fn partial_skipped_and_empty_extraction_never_authorize_da() {
    for binary in [RAR_CLI, UNRAR_CLI] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        fs::write(dir.join("a"), b"one").unwrap();
        fs::write(dir.join("b"), b"two").unwrap();
        ok(dir, &["a", "set.rar", "a", "b"]);
        let archive = dir.join("set.rar");
        let before = fs::read(&archive).unwrap();
        for (args, code) in [
            (vec!["-o-", "set.rar"], 10),
            (vec!["-f", "set.rar", "empty/"], 10),
            (vec!["set.rar", "a", "out/"], 0),
            (vec!["-o-", "set.rar", "out/"], 0),
            (vec!["-o+", "set.rar", "out/"], 0),
        ] {
            let out = Command::new(binary)
                .current_dir(dir)
                .args(["x", "-da"])
                .args(&args)
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(code), "{binary} {args:?}: {out:?}");
            if args[0] != "-o+" {
                assert_eq!(fs::read(&archive).unwrap(), before);
            }
        }
        assert!(!archive.exists());
        assert_eq!(fs::read(dir.join("out/a")).unwrap(), b"one");
        assert_eq!(fs::read(dir.join("out/b")).unwrap(), b"two");
    }
}

#[test]
fn directory_markers_and_empty_directories_are_part_of_the_cleanup_plan() {
    for format in ["-ma13", "-ma14", "-ma15", "-ma2", "-ma4", "-ma5", "-ma7"] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        fs::create_dir_all(dir.join("input/empty")).unwrap();
        fs::write(dir.join("input/file"), b"payload").unwrap();
        ok(dir, &["a", format, "-df", "set.rar", "input"]);
        assert!(!dir.join("input").exists(), "{format}");
        ok(dir, &["x", "-da", "set.rar", "input/file", "partial/"]);
        assert!(dir.join("set.rar").exists(), "{format}");
        assert_eq!(
            fs::read(dir.join("partial/input/file")).unwrap(),
            b"payload"
        );
        ok(dir, &["x", "-da", "set.rar", "out/"]);
        assert!(!dir.join("set.rar").exists(), "{format}");
        assert!(dir.join("out/input/empty").is_dir());
        assert_eq!(fs::read(dir.join("out/input/file")).unwrap(), b"payload");
    }
}

#[test]
fn colliding_destinations_do_not_count_as_two_preserved_outputs() {
    let tmp = make_temp_dir();
    let dir = tmp.path();
    for name in ["a", "b"] {
        fs::create_dir(dir.join(name)).unwrap();
        fs::write(dir.join(name).join("file"), name).unwrap();
    }
    ok(dir, &["a", "set.rar", "a/file", "b/file"]);
    let out = run_rar(&["e", "-da", "-o+", "set.rar", "out/"], dir);
    assert_eq!(out.status.code(), Some(14), "{out:?}");
    assert!(dir.join("set.rar").exists());
    ok(dir, &["t", "set.rar"]);
}

#[cfg(any(unix, windows))]
#[test]
fn reading_through_a_directory_link_is_not_permission_to_remove_children() {
    for args in [vec!["a", "-df", "-ep"], vec!["u", "-df"], vec!["a", "-df"]] {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        fs::create_dir(dir.join("input")).unwrap();
        fs::create_dir(dir.join("other")).unwrap();
        fs::write(dir.join("input/first"), b"first").unwrap();
        fs::write(dir.join("other/only"), b"only").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("../other", dir.join("input/link")).unwrap();
        #[cfg(windows)]
        assert!(
            Command::new("cmd")
                .current_dir(dir)
                .args(["/c", "mklink", "/J", "input\\link", "other"])
                .status()
                .unwrap()
                .success()
        );
        let mut cmd = args;
        cmd.extend(["set.rar", "input"]);
        let out = run_rar(&cmd, dir);
        assert_eq!(out.status.code(), Some(14), "{cmd:?}: {out:?}");
        assert_eq!(fs::read(dir.join("input/first")).unwrap(), b"first");
        assert_eq!(fs::read(dir.join("other/only")).unwrap(), b"only");
        assert!(!dir.join("set.rar").exists());
    }
}

#[cfg(unix)]
mod interleaved {
    use super::*;
    use std::process::Stdio;
    use std::time::{Duration, Instant, UNIX_EPOCH};

    // The logger opens all destinations before writing. Seeing the first
    // log proves publication/extraction has finished. Only opening the
    // second log for reading lets the child proceed to cleanup.
    fn during_log(dir: &Path, args: &[&str], change: impl FnOnce()) {
        assert!(
            Command::new("mkfifo")
                .arg("gate")
                .current_dir(dir)
                .status()
                .unwrap()
                .success()
        );
        let mut child = Command::new(RAR_CLI)
            .current_dir(dir)
            .args(args)
            .args(["-log=ready", "-log=gate"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !dir.join("ready").exists() {
            if child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                let _ = child.kill();
                panic!(
                    "{args:?} did not reach the log: {:?}",
                    child.wait_with_output()
                );
            }
            std::thread::yield_now();
        }
        // Always unblock the child even if a fixture assertion fails.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(change));
        let _gate = fs::File::options()
            .read(true)
            .write(true)
            .open(dir.join("gate"))
            .unwrap();
        let out = child.wait_with_output().unwrap();
        if let Err(err) = result {
            std::panic::resume_unwind(err);
        }
        assert_eq!(out.status.code(), Some(14), "{args:?}: {out:?}");
    }

    fn rewrite(path: &Path, replace: bool) -> Vec<u8> {
        let modified = path.metadata().unwrap().modified().unwrap();
        let mut bytes = fs::read(path).unwrap();
        let index = bytes.len() / 2;
        bytes[index] ^= 1;
        if replace {
            let other = path.with_extension("replacement");
            fs::write(&other, &bytes).unwrap();
            fs::rename(other, path).unwrap();
        } else {
            fs::write(path, &bytes).unwrap();
        }
        fs::File::open(path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        bytes
    }

    #[test]
    fn changed_source_cancels_the_whole_batch_even_with_restored_mtime() {
        for mode in ["a", "m", "mf", "u"] {
            let tmp = make_temp_dir();
            let dir = tmp.path();
            fs::write(dir.join("first"), b"preserve").unwrap();
            fs::write(dir.join("last"), b"first version").unwrap();
            let mut changed = Vec::new();
            during_log(dir, &[mode, "-df", "set.rar", "first", "last"], || {
                changed = rewrite(&dir.join("last"), false);
            });
            assert_eq!(fs::read(dir.join("first")).unwrap(), b"preserve");
            assert_eq!(fs::read(dir.join("last")).unwrap(), changed);
            ok(dir, &["t", "set.rar"]);
        }
    }

    #[test]
    fn changed_before_read_cannot_publish_even_with_restored_mtime() {
        for test_after in [false, true] {
            change_before_read(test_after);
        }
    }

    fn change_before_read(test_after: bool) {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = make_temp_dir();
        let dir = tmp.path();
        fs::write(dir.join("keep"), b"old archive").unwrap();
        fs::write(dir.join("data"), b"selected").unwrap();
        ok(dir, &["a", "set.rar", "keep"]);
        let before = fs::read(dir.join("set.rar")).unwrap();
        assert!(
            Command::new("mkfifo")
                .arg("comment")
                .current_dir(dir)
                .status()
                .unwrap()
                .success()
        );
        let mut child = Command::new(RAR_CLI)
            .current_dir(dir)
            .arg("a")
            .args(test_after.then_some("-t"))
            .args(["-df", "-zcomment", "set.rar", "data"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // `-z` waits after selection and before the writer reads the data.
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut pipe = loop {
            match fs::File::options()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(dir.join("comment"))
            {
                Ok(pipe) => break pipe,
                Err(e)
                    if e.raw_os_error() == Some(libc::ENXIO)
                        && Instant::now() < deadline
                        && child.try_wait().unwrap().is_none() =>
                {
                    std::thread::yield_now()
                }
                Err(e) => {
                    let _ = child.kill();
                    panic!("comment pipe: {e}: {:?}", child.wait_with_output());
                }
            }
        };
        let changed = rewrite(&dir.join("data"), false);
        pipe.write_all(b"comment").unwrap();
        drop(pipe);
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(14), "{out:?}");
        assert_eq!(fs::read(dir.join("set.rar")).unwrap(), before);
        assert_eq!(fs::read(dir.join("data")).unwrap(), changed);
    }

    #[test]
    fn atime_restoration_does_not_touch_a_replacement() {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        let source = dir.join("data");
        fs::write(&source, b"read me").unwrap();
        let time = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        during_log(dir, &["a", "-tsp", "-df", "set.rar", "data"], || {
            rewrite(&source, true);
            fs::File::open(&source)
                .unwrap()
                .set_times(fs::FileTimes::new().set_accessed(time))
                .unwrap();
        });
        assert_eq!(source.metadata().unwrap().accessed().unwrap(), time);
    }

    #[test]
    fn a_second_publisher_can_finish_but_invalidates_the_first_cleanup() {
        let tmp = make_temp_dir();
        let dir = tmp.path();
        fs::write(dir.join("data"), b"first").unwrap();
        fs::write(dir.join("new"), b"second").unwrap();
        during_log(dir, &["a", "-df", "set.rar", "data"], || {
            ok(dir, &["d", "set.rar", "data"]);
            ok(dir, &["a", "set.rar", "new"]);
        });
        assert_eq!(fs::read(dir.join("data")).unwrap(), b"first");
        ok(dir, &["x", "set.rar", "out/"]);
        assert_eq!(fs::read(dir.join("out/new")).unwrap(), b"second");
        assert!(!dir.join("out/data").exists());
    }

    const PARTS: &[&str] = &["-m0", "-v2k", "-rv1", "set.rar", "data"];

    #[test]
    fn df_rechecks_all_published_data_and_recovery_volumes() {
        for name in ["set.part1.rar", "set.part2.rar", "set.part1.rev"] {
            let tmp = make_temp_dir();
            let dir = tmp.path();
            fs::write(dir.join("data"), vec![7; 6000]).unwrap();
            let mut args = vec!["a", "-df"];
            args.extend(PARTS);
            during_log(dir, &args, || {
                rewrite(&dir.join(name), false);
            });
            assert_eq!(fs::read(dir.join("data")).unwrap(), vec![7; 6000]);
        }
    }

    #[test]
    fn da_never_starts_removing_a_set_after_one_failed_check() {
        for (name, replace) in [
            ("out/data", true),
            ("out/data", false),
            ("set.part1.rar", false),
            ("set.part2.rar", true),
            ("set.part1.rev", false),
        ] {
            let tmp = make_temp_dir();
            let dir = tmp.path();
            fs::write(dir.join("data"), vec![7; 6000]).unwrap();
            let mut args = vec!["a"];
            args.extend(PARTS);
            ok(dir, &args);
            let mut expected: Vec<_> = fs::read_dir(dir)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .starts_with("set.part")
                })
                .map(|p| (p.clone(), fs::read(p).unwrap()))
                .collect();
            assert!(expected.len() >= 4);
            expected.push((dir.join("out/data"), vec![7; 6000]));
            during_log(dir, &["x", "-da", "set.part1.rar", "out/"], || {
                let path = dir.join(name);
                expected.iter_mut().find(|(p, _)| *p == path).unwrap().1 = rewrite(&path, replace);
            });
            for (path, bytes) in expected {
                assert_eq!(fs::read(&path).unwrap(), bytes, "{}", path.display());
            }
        }
    }
}
