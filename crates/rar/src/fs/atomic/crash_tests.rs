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

/// Cargo wraps the harness, not its children. CI passes the same runner for
/// re-exec (including any loader prefix); native tests need no runner.
pub(super) fn test_command() -> std::io::Result<Command> {
    let exe = env::current_exe()?;
    if let Ok(runner) = env::var("SA_TEST_RUNNER") {
        let mut args = runner.split_whitespace();
        if let Some(program) = args.next() {
            let mut command = Command::new(program);
            command.args(args).arg(exe);
            return Ok(command);
        }
    }
    Ok(Command::new(exe))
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
    let (nested, point) = match stage.strip_prefix("nested:") {
        Some(point) => (true, point),
        None => (false, stage.as_str()),
    };
    CRASH_AT.with(|slot| slot.set(point.to_owned()).unwrap());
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
            let workspace = nested.then(|| super::PrivateDirectory::create(parent, BASE).unwrap());
            for (name, bytes) in NEW {
                let staged = match &workspace {
                    Some(dir) => dir.path().join(name),
                    None => parent.join(format!(".{name}.tmp")),
                };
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
    let output = test_command()
        .unwrap()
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
fn nested_replay_cleans_only_the_identified_workspace() {
    for stage in ["journaled", "installed", "before_marker", "committed"] {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        interrupt(parent, &format!("nested:{stage}"));
        let workspace = parent.join(".set.tmp");
        assert!(super::is_private_stage(&workspace));
        let extra = workspace.join("unrelated");
        fs::write(&extra, b"keep").unwrap();
        assert!(recover_interrupted_commit(parent, BASE).is_err());
        assert_eq!(fs::read(&extra).unwrap(), b"keep");
        fs::remove_file(extra).unwrap();
        let saved = parent.join("aside");
        fs::rename(&workspace, &saved).unwrap();
        fs::create_dir(&workspace).unwrap();
        assert!(recover_interrupted_commit(parent, BASE).is_err());
        fs::remove_dir(&workspace).unwrap();
        fs::rename(&saved, &workspace).unwrap();
        if stage == "committed" {
            let mut expected = NEW.to_vec();
            expected.push(("three.bad", "old-3"));
            recover_twice(parent, &expected);
        } else {
            recover_twice(parent, &OLD);
        }
    }
}

#[test]
fn committed_workspace_is_removed_before_the_journal() {
    for stage in ["registration_removed", "journal_removed"] {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        interrupt(parent, &format!("nested:{stage}"));
        assert_eq!(
            parent.join(".set.tmp").exists(),
            stage == "registration_removed"
        );
        assert_eq!(
            journal_path(parent, BASE).exists(),
            stage == "registration_removed"
        );
        let mut expected = NEW.to_vec();
        expected.push(("three.bad", "old-3"));
        recover_twice(parent, &expected);
    }
}

#[test]
fn recovery_rejects_a_foreign_decision_or_a_same_file_rewrite() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path();
    interrupt(parent, "before_marker");
    let file = parent.join("two");
    let time = file.metadata().unwrap().modified().unwrap();
    let marker = commit_done_path(parent, BASE);
    fs::write(&marker, super::journal::decision("other transaction")).unwrap();
    assert!(recover_interrupted_commit(parent, BASE).is_err());
    fs::remove_file(marker).unwrap();
    fs::write(&file, b"other").unwrap();
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(time)
        .unwrap();
    assert!(recover_interrupted_commit(parent, BASE).is_err());
    assert_eq!(fs::read(&file).unwrap(), b"other");
    assert_eq!(fs::read(parent.join(".one.bak")).unwrap(), b"old-1");
    assert_eq!(fs::read(parent.join("fresh")).unwrap(), b"added");
    assert!(journal_path(parent, BASE).exists());
}

#[test]
fn replay_preflights_every_identity_before_mutating_either_set() {
    for (stage, leaf) in [
        ("installed", "fresh"),
        ("installed", ".two.tmp"),
        ("before_marker", "two"),
        ("before_marker", "three.bad"),
        ("committed", ".two.bak"),
        ("committed", "two"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        interrupt(parent, stage);
        let victim = parent.join(leaf);
        let saved = parent.join("saved");
        let time = victim.metadata().unwrap().modified().unwrap();
        fs::rename(&victim, &saved).unwrap();
        fs::copy(&saved, &victim).unwrap();
        fs::File::options()
            .write(true)
            .open(&victim)
            .unwrap()
            .set_modified(time)
            .unwrap();
        for _ in 0..2 {
            assert!(
                recover_interrupted_commit(parent, BASE).is_err(),
                "{stage}/{leaf}"
            );
            assert_eq!(fs::read(&victim).unwrap(), fs::read(&saved).unwrap());
            assert_eq!(fs::read(parent.join("fresh")).unwrap(), b"added");
            assert_eq!(fs::read(parent.join(".one.bak")).unwrap(), b"old-1");
            assert!(journal_path(parent, BASE).is_file());
        }
        fs::remove_file(victim.clone()).unwrap();
        fs::rename(saved, victim).unwrap();
        recover_interrupted_commit(parent, BASE).unwrap();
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
        super::write_commit_journal(parent, BASE, &[], &[], &[]).unwrap();
        fs::rename(journal_path(parent, BASE), &writing).unwrap();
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
