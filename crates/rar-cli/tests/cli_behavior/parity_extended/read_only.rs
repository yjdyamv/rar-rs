//! Edits to read-only archives.

use crate::support::{RAR_CLI, make_temp_dir};

// ── Read-only archives: official 7.23 never rewrites one ──────────────────

/// Build `arc.rar` holding `a.txt` and mark it read-only, the way a `rar k`
/// lock or a copied-from-CD archive looks.
fn read_only_archive(dir: &std::path::Path) -> std::path::PathBuf {
    std::fs::write(dir.join("a.txt"), vec![b'A'; 2000]).unwrap();
    std::fs::write(dir.join("cmt.txt"), b"note\n").unwrap();
    let archive = dir.join("arc.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-m0"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(status.success());
    let mut permissions = std::fs::metadata(&archive).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&archive, permissions).unwrap();
    archive
}

#[test]
fn deleting_from_a_read_only_archive_leaves_it_untouched() {
    let dir = make_temp_dir();
    let archive = read_only_archive(dir.path());
    let before = std::fs::read(&archive).unwrap();

    let output = std::process::Command::new(RAR_CLI)
        .args(["d", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();

    // Official refuses to open the archive (6) instead of deleting it, which
    // is what we did while the unlink ignored the read-only attribute.
    assert_eq!(output.status.code(), Some(6), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
    assert!(stderr.contains("is read-only"), "{stderr:?}");
    assert!(stderr.contains("Cannot open"), "{stderr:?}");
    assert_eq!(std::fs::read(&archive).unwrap(), before);
}

#[test]
fn writing_a_read_only_archive_reports_create_error_and_changes_nothing() {
    let dir = make_temp_dir();
    let archive = read_only_archive(dir.path());
    let before = std::fs::read(&archive).unwrap();

    let output = std::process::Command::new(RAR_CLI)
        .args(["a", "-y", "-idq"])
        .arg(&archive)
        .arg("cmt.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(9), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
    assert!(stderr.contains("Cannot create"), "{stderr:?}");
    assert_eq!(std::fs::read(&archive).unwrap(), before);
}

#[test]
fn comment_and_recovery_skip_a_read_only_archive_without_failing() {
    let dir = make_temp_dir();
    let archive = read_only_archive(dir.path());
    let before = std::fs::read(&archive).unwrap();

    for args in [
        vec!["c", "-y", "-idq", "-zcmt.txt"],
        vec!["rr", "-y", "-idq", "-rr1"],
    ] {
        let output = std::process::Command::new(RAR_CLI)
            .args(&args)
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        // Official prints `<name> is read-only` and exits 0 without writing.
        assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
        assert!(stderr.contains("is read-only"), "{args:?}: {stderr:?}");
        assert_eq!(std::fs::read(&archive).unwrap(), before);
    }
}
