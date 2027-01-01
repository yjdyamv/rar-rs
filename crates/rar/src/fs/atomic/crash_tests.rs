//! Stop real writers and recovery processes without unwinding `StagedSet`.
//! This exercises process death, not loss of unsynced data on power failure.

use super::journal::backup_sibling_path;
use super::{StagedSet, commit_done_path, journal_path, recover_interrupted_commit};
use std::path::Path;
use std::process::{self, Command};
use std::{env, fs};

const BASE: &str = "set";
const REQUEST: &str = ".rar-rs-test-crash-stage";
thread_local! {
    static CRASH_AT: std::cell::OnceCell<String> = const { std::cell::OnceCell::new() };
}

pub(super) fn test_exe() -> std::io::Result<std::path::PathBuf> {
    env::current_exe()
}
const CRASH_EXIT: i32 = 86;
const OLD: [(&str, &str); 3] = [("one", "old-1"), ("two", "old-2"), ("three", "old-3")];
const NEW: [(&str, &str); 4] = [
    ("fresh", "added"),
    ("one", "new-1"),
    ("two", "new-2"),
    ("three", "new-3"),
];

pub(super) fn crash_at(stage: &str) {
    if CRASH_AT.with(|slot| slot.get().is_some_and(|value| value == stage)) {
        process::exit(CRASH_EXIT);
    }
}

#[test]
#[ignore = "subprocess entry point for the crash tests"]
fn crash_child() {
    let Ok(stage) = fs::read_to_string(REQUEST) else {
        return;
    };
    CRASH_AT.with(|slot| slot.set(stage.clone()).unwrap());
    let dir = env::current_dir().unwrap();
    let parent = dir.as_path();
    match stage.as_str() {
        "lock_created" | "lock_initialized" | "lock_published" | "lock_held" => {
            let _guard = super::acquire_archive_lock(parent, BASE).unwrap();
            crash_at("lock_held");
        }
        "restored" | "backup_removed" | "journal_removed" => {
            recover_interrupted_commit(parent, BASE).unwrap();
        }
        _ => {
            let mut set = StagedSet::new(parent, BASE).unwrap();
            for (name, bytes) in OLD {
                fs::write(parent.join(name), bytes).unwrap();
            }
            set.park(&parent.join("three"), parent.join("three.bad"));
            for (name, bytes) in NEW {
                let staged = parent.join(format!(".{name}.tmp"));
                fs::write(&staged, bytes).unwrap();
                set.track(staged, &parent.join(name));
            }
            set.commit().unwrap();
        }
    }
    panic!("did not reach the requested crash point");
}

fn interrupt(parent: &Path, stage: &str) {
    fs::write(parent.join(REQUEST), stage).unwrap();
    let output = Command::new(test_exe().unwrap())
        .args([
            "--exact",
            "--ignored",
            "fs::atomic::crash_tests::crash_child",
        ])
        .current_dir(parent)
        .output()
        .unwrap();
    fs::remove_file(parent.join(REQUEST)).unwrap();
    assert_eq!(
        output.status.code(),
        Some(CRASH_EXIT),
        "{stage}: {output:?}"
    );
}

fn recover_twice(parent: &Path, expected: &[(&str, &str)]) {
    for _ in 0..2 {
        recover_interrupted_commit(parent, BASE).unwrap();
        for &(name, bytes) in expected {
            assert_eq!(
                fs::read(parent.join(name)).unwrap(),
                bytes.as_bytes(),
                "{name}"
            );
        }
        // No stages, backups, journal or marker may survive either pass.
        assert_eq!(fs::read_dir(parent).unwrap().count(), expected.len());
    }
}

#[test]
fn interrupted_install_and_rollback_restore_the_old_set() {
    for stage in ["journaled", "parked", "installed", "before_marker"] {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        interrupt(parent, stage);
        assert!(journal_path(parent, BASE).is_file());
        assert!(!commit_done_path(parent, BASE).exists());
        if stage == "installed" {
            assert_eq!(fs::read(parent.join("fresh")).unwrap(), b"added");
            assert!(parent.join(".one.tmp").is_file());
        }
        if stage == "before_marker" {
            interrupt(parent, "restored");
            assert!(journal_path(parent, BASE).is_file());
            assert_eq!(fs::read(parent.join("one")).unwrap(), b"old-1");
            assert_eq!(fs::read(parent.join("two")).unwrap(), b"new-2");
        }
        recover_twice(parent, &OLD);
    }
}

#[test]
fn interrupted_committed_cleanup_keeps_the_new_set_and_explicit_park() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    let marker = commit_done_path(parent, BASE);
    let journal = journal_path(parent, BASE);
    interrupt(parent, "committed");
    assert!(marker.is_file() && journal.is_file());
    interrupt(parent, "backup_removed");
    assert!(marker.is_file() && journal.is_file());
    assert!(!backup_sibling_path(&parent.join("one"), "").exists());
    assert!(backup_sibling_path(&parent.join("two"), "").is_file());
    interrupt(parent, "journal_removed");
    assert!(marker.is_file() && !journal.exists());
    let mut expected = NEW.to_vec();
    expected.push(("three.bad", "old-3"));
    recover_twice(parent, &expected);
}

#[cfg(any(unix, windows))]
#[test]
fn interrupted_commit_lock_initialization_does_not_block_recovery() {
    #[cfg(unix)]
    let stages = [
        "lock_created",
        "lock_initialized",
        "lock_published",
        "lock_held",
    ];
    #[cfg(windows)]
    let stages = ["lock_held"];
    for stage in stages {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        let lock = super::lock::lock_path(parent, BASE);
        // Force recovery through acquisition even if publication never ran.
        let writing = super::journal::journal_writing_path(parent, BASE);
        fs::write(&writing, b"partial").unwrap();
        interrupt(parent, stage);
        if cfg!(unix) && matches!(stage, "lock_published" | "lock_held") {
            assert_eq!(fs::read(&lock).unwrap(), b"rar-rs commit lock v1\n");
        } else {
            assert!(!lock.try_exists().unwrap());
        }
        for _ in 0..2 {
            recover_interrupted_commit(parent, BASE).unwrap();
            assert!(!writing.try_exists().unwrap());
            let guard = super::acquire_archive_lock(parent, BASE).unwrap();
            std::thread::spawn(move || drop(guard)).join().unwrap();
            assert!(!lock.try_exists().unwrap());
        }
    }
}
