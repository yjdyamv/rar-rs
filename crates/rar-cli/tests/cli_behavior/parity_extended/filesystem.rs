//! Links, filesystem attributes and the Recycle Bin.

use crate::support::{RAR_CLI, make_temp_dir};

/// `-ol` stores symbolic links as redirect records (unix-only: creating
/// the source symlink needs symlink(2)).
#[test]
#[cfg(unix)]
fn cli_links_ol_stores_symlink_redirects() {
    let dir = make_temp_dir();
    let src = dir.path().join("lnk");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("target.txt"), b"target").unwrap();
    std::os::unix::fs::symlink("target.txt", src.join("lnk.txt")).unwrap();

    let archive = dir.path().join("ol.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ol", "-idq"])
        .arg(&archive)
        .arg("lnk")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let names: Vec<String> = rar.entries().map(|e| e.name().to_string()).collect();
    assert!(names.iter().any(|n| n == "lnk/target.txt"), "{names:?}");
    assert!(names.iter().any(|n| n == "lnk/lnk.txt"), "{names:?}");
    // The link member carries no data (redirect record), and extraction
    // recreates the symlink.
    let lnk_id = rar.unique_entry("lnk/lnk.txt").unwrap();
    let entry = rar.entry(lnk_id).unwrap();
    assert_eq!(entry.unpacked_size(), 0);
    let out = dir.path().join("out");
    rar.extract_all_with(&out, rar_rs::ExtractOptions::default())
        .unwrap();
    let link = std::fs::read_link(out.join("lnk/lnk.txt")).unwrap();
    assert_eq!(link, std::path::Path::new("target.txt"));
}

/// Redirect members (`-oh` hardlinks) keep the link's modification time,
/// like official `rar`; the previous writer stored `mtime = 0` (1970).
#[test]
fn cli_hardlink_redirects_keep_the_file_mtime() {
    let dir = make_temp_dir();
    let first = dir.path().join("h1.txt");
    std::fs::write(&first, b"hard link payload").unwrap();
    std::fs::hard_link(&first, dir.path().join("h2.txt")).unwrap();

    let archive = dir.path().join("links.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "--hardlinks", "-idq"])
        .arg(&archive)
        .arg("h1.txt")
        .arg("h2.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "create the hardlink archive");

    let expected = std::fs::metadata(&first)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let id = rar.unique_entry("h2.txt").unwrap();
    let entry = rar.entry(id).unwrap();
    assert_eq!(
        entry.raw_mtime(),
        expected.as_secs() as u32,
        "the redirect must carry the link's mtime"
    );
    assert_ne!(entry.raw_mtime(), 0, "mtime must not be the 1970 default");

    // `lt` renders the link kind and its target, like WinRAR.
    let tech = std::process::Command::new(RAR_CLI)
        .arg("lt")
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&tech.stdout);
    assert!(text.contains("Type: Hard link"), "{text}");
    assert!(text.contains("Target: h1.txt"), "{text}");
}

/// A directory symlink is stored as a redirect with `-ol` instead of being
/// walked (the previous behavior duplicated the target's contents).
#[cfg(windows)]
#[test]
fn cli_directory_symlinks_are_stored_as_redirects() {
    use std::os::windows::fs::symlink_dir;
    let dir = make_temp_dir();
    std::fs::create_dir(dir.path().join("real")).unwrap();
    std::fs::write(dir.path().join("real/inner.txt"), b"inner").unwrap();
    symlink_dir(dir.path().join("real"), dir.path().join("link")).unwrap();

    let archive = dir.path().join("links.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-ol", "-idq"])
        .arg(&archive)
        .arg("link")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let bare = std::process::Command::new(RAR_CLI)
        .args(["lb"])
        .arg(&archive)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&bare.stdout).trim(), "link");

    let tech = std::process::Command::new(RAR_CLI)
        .args(["lt"])
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&tech.stdout);
    assert!(text.contains("Type: Windows symbolic link"), "{text}");
    assert!(text.contains("Target:"), "{text}");
    assert!(text.contains("real"), "{text}");
    assert!(
        !text.contains("inner.txt"),
        "the target must not be walked:\n{text}"
    );
}

/// A Windows junction is stored as a redirect type 3 and the technical
/// listing uses the official `NTFS junction point` label, not a Windows
/// symlink.
#[cfg(windows)]
#[test]
fn cli_junctions_use_the_official_type_label() {
    let dir = make_temp_dir();
    std::fs::create_dir(dir.path().join("real")).unwrap();
    std::fs::write(dir.path().join("real/inner.txt"), b"inner").unwrap();
    let status = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(dir.path().join("link"))
        .arg(dir.path().join("real"))
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J failed");

    let archive = dir.path().join("junc.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-ol", "-idq"])
        .arg(&archive)
        .arg("link")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let tech = std::process::Command::new(RAR_CLI)
        .args(["lt"])
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&tech.stdout);
    assert!(text.contains("Type: NTFS junction point"), "{text}");
    assert!(text.contains("Target:"), "{text}");
    assert!(
        !text.contains("inner.txt"),
        "the target must not be walked:\n{text}"
    );
}

/// A stored junction (redirect type 3) must be recreated as a real NTFS
/// mount point, not as a directory *symlink*: creating a symlink needs
/// `SeCreateSymbolicLinkPrivilege`, which ordinary users do not hold, so the
/// old behavior failed to extract junctions for them. The extracted entry is
/// checked through `FindFirstFileW`'s reparse tag, which distinguishes the
/// two, and the link must still resolve to the archived target.
#[cfg(windows)]
#[test]
fn cli_extracts_a_junction_as_a_real_mount_point() {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{FindClose, FindFirstFileW, WIN32_FIND_DATAW};
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

    fn reparse_tag(path: &std::path::Path) -> u32 {
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        let handle = unsafe { FindFirstFileW(wide.as_ptr(), &mut data) };
        assert_ne!(handle, INVALID_HANDLE_VALUE, "FindFirstFileW failed");
        unsafe { FindClose(handle) };
        data.dwReserved0
    }

    let dir = make_temp_dir();
    std::fs::create_dir(dir.path().join("real")).unwrap();
    std::fs::write(dir.path().join("real/inner.txt"), b"inner").unwrap();
    let status = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(dir.path().join("link"))
        .arg(dir.path().join("real"))
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J failed");
    assert_eq!(
        reparse_tag(&dir.path().join("link")),
        IO_REPARSE_TAG_MOUNT_POINT,
        "the source fixture must be a junction"
    );

    let archive = dir.path().join("junc.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-ol", "-idq"])
        .arg(&archive)
        .arg("link")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "archiving the junction must succeed");

    let out = dir.path().join("out");
    let status = std::process::Command::new(RAR_CLI)
        // `-ola`: a junction's target is absolute, and the safe-path policy
        // refuses absolute targets unless unsafe links were asked for (the
        // same rule official UnRAR applies). The safety policy itself is
        // covered by the `-ola` extraction tests elsewhere.
        .args(["x", "-ola", "-idq"])
        .arg(&archive)
        .arg("--dest")
        .arg(&out)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "extraction must succeed");

    let extracted = out.join("link");
    assert_eq!(
        reparse_tag(&extracted),
        IO_REPARSE_TAG_MOUNT_POINT,
        "the extracted redirect must be a real NTFS mount point, not a symlink"
    );
    // The recreated junction must point at the archived target.
    assert_eq!(
        std::fs::read(extracted.join("inner.txt")).unwrap(),
        b"inner",
        "the extracted junction must resolve to the archived target"
    );
}

/// `-e[+]<attr>` filters adds by DOS attributes, `-ao` keeps only files with
/// the Archive bit and `-ac` clears it after a successful add.
#[cfg(windows)]
#[test]
fn attribute_switches_filter_and_clear() {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_ARCHIVE, SetFileAttributesW};

    fn set_attrs(path: &std::path::Path, attrs: u32) {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        assert_ne!(
            unsafe { SetFileAttributesW(wide.as_ptr(), attrs) },
            0,
            "SetFileAttributesW({path:?})"
        );
    }

    let dir = make_temp_dir();
    std::fs::write(dir.path().join("plain.txt"), b"plain").unwrap();
    std::fs::write(dir.path().join("hidden.txt"), b"hidden").unwrap();
    set_attrs(
        &dir.path().join("hidden.txt"),
        FILE_ATTRIBUTE_ARCHIVE | 0x2, // FILE_ATTRIBUTE_HIDDEN
    );
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };

    let out = run(&[
        "a",
        "-y",
        "-idq",
        "-e+h",
        "hidden.rar",
        "plain.txt",
        "hidden.txt",
    ]);
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(dir.path().join("hidden.rar")).unwrap();
    assert_eq!(rar.entries().count(), 1);
    assert_eq!(rar.entries().next().unwrap().name(), "hidden.txt");

    let out = run(&[
        "a",
        "-y",
        "-idq",
        "-eh",
        "plain.rar",
        "plain.txt",
        "hidden.txt",
    ]);
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(dir.path().join("plain.rar")).unwrap();
    assert_eq!(rar.entries().count(), 1);
    assert_eq!(rar.entries().next().unwrap().name(), "plain.txt");

    // `-e+<attr>` that matches nothing is WinRAR's "No files to add" (10).
    let out = run(&["a", "-y", "-idq", "-e+r", "none.rar", "plain.txt"]);
    assert_eq!(out.status.code(), Some(10), "{out:?}");

    // `-ao`: only Archive-flagged files; clear the bit first.
    set_attrs(&dir.path().join("plain.txt"), 0);
    let out = run(&["a", "-y", "-idq", "-ao", "ao.rar", "plain.txt"]);
    assert_eq!(out.status.code(), Some(10), "{out:?}");

    // `-ac`: clear the bit after a successful add.
    set_attrs(&dir.path().join("plain.txt"), FILE_ATTRIBUTE_ARCHIVE);
    let out = run(&["a", "-y", "-idq", "-ac", "ac.rar", "plain.txt"]);
    assert!(out.status.success(), "{out:?}");
    let attrs = std::fs::metadata(dir.path().join("plain.txt"))
        .unwrap()
        .file_attributes();
    assert_eq!(attrs & FILE_ATTRIBUTE_ARCHIVE, 0, "attributes={attrs:#x}");
}

/// `-ai` stores predefined attributes on add and skips attribute restore on
/// extraction.
#[cfg(windows)]
#[test]
fn ignore_attributes_on_add_and_extract() {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, SetFileAttributesW,
    };

    fn set_attrs(path: &std::path::Path, attrs: u32) {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        assert_ne!(unsafe { SetFileAttributesW(wide.as_ptr(), attrs) }, 0);
    }
    let run = |dir: &std::path::Path, args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap()
    };

    let dir = make_temp_dir();
    std::fs::write(dir.path().join("h.txt"), b"hidden").unwrap();
    set_attrs(
        &dir.path().join("h.txt"),
        FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_HIDDEN,
    );
    let out = run(dir.path(), &["a", "-y", "-idq", "-ai", "ai.rar", "h.txt"]);
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(dir.path().join("ai.rar")).unwrap();
    assert_eq!(
        rar.entries().next().unwrap().attributes(),
        u64::from(FILE_ATTRIBUTE_ARCHIVE)
    );

    std::fs::write(dir.path().join("r.txt"), b"readonly").unwrap();
    set_attrs(
        &dir.path().join("r.txt"),
        FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_READONLY,
    );
    let out = run(dir.path(), &["a", "-y", "-idq", "ro.rar", "r.txt"]);
    assert!(out.status.success(), "{out:?}");
    let out = run(dir.path(), &["x", "-y", "-idq", "ro.rar", "plain/"]);
    assert!(out.status.success(), "{out:?}");
    let attrs = std::fs::metadata(dir.path().join("plain").join("r.txt"))
        .unwrap()
        .file_attributes();
    assert_ne!(attrs & FILE_ATTRIBUTE_READONLY, 0, "restored: {attrs:#x}");

    let out = run(
        dir.path(),
        &["x", "-y", "-idq", "-ai", "ro.rar", "ignored/"],
    );
    assert!(out.status.success(), "{out:?}");
    let attrs = std::fs::metadata(dir.path().join("ignored").join("r.txt"))
        .unwrap()
        .file_attributes();
    assert_eq!(attrs & FILE_ATTRIBUTE_READONLY, 0, "-ai: {attrs:#x}");
}

/// `-oc` marks extracted files NTFS-compressed (best-effort: skipped on a
/// volume without compression support).
#[cfg(windows)]
#[test]
fn oc_compresses_extracted_files() {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_COMPRESSED: u32 = 0x800;
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), vec![b'a'; 8192]).unwrap();
    let out = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-y", "-idq", "c.rar", "a.txt"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    let out = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["x", "-y", "-idq", "-oc", "c.rar", "comp/"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let attrs = std::fs::metadata(dir.path().join("comp").join("a.txt"))
        .unwrap()
        .file_attributes();
    if attrs & FILE_ATTRIBUTE_COMPRESSED == 0 {
        eprintln!("skipping: this volume does not support NTFS compression");
        return;
    }
    assert_ne!(attrs & FILE_ATTRIBUTE_COMPRESSED, 0);
}

/// `-dr` implies deletion: the archived sources leave the directory (they are
/// moved to the Recycle Bin, which needs the Windows shell).
#[cfg(windows)]
#[test]
fn recycle_bin_switch_deletes_archived_sources() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("r.txt"), b"r").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-dr", "-idq", "r.rar", "r.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(
        !dir.path().join("r.txt").exists(),
        "source must be recycled"
    );
    assert!(dir.path().join("r.rar").exists());
}

/// The Recycle Bin is a Windows shell feature; other targets refuse `-dr`
/// before archiving anything, like WinRAR's own "Windows version only" note.
#[cfg(not(windows))]
#[test]
fn recycle_bin_switch_is_rejected_off_windows() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("r.txt"), b"r").unwrap();
    let out = std::process::Command::new(RAR_CLI)
        .args(["a", "-dr", "-idq", "r.rar", "r.txt"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("only available on Windows"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!dir.path().join("r.rar").exists());
    assert!(dir.path().join("r.txt").exists());
}

/// WinRAR never writes a member's bytes through a link: a junction standing
/// where the member's parent directory belongs is replaced by a real
/// directory and the file lands inside the destination. Before that rule we
/// refused the whole run with `security: entry ... resolves outside the
/// destination directory` (exit 2), and when the link pointed inside the
/// destination we wrote through it.
#[cfg(windows)]
#[test]
fn extracting_through_a_directory_junction_replaces_the_link() {
    let dir = make_temp_dir();
    let payload = b"payload\n";
    std::fs::create_dir_all(dir.path().join("src/sub")).unwrap();
    std::fs::write(dir.path().join("src/sub/c.txt"), payload).unwrap();
    let archive = dir.path().join("j.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("sub/c.txt")
        .current_dir(dir.path().join("src"))
        .status()
        .unwrap();
    assert!(status.success());

    let dest = dir.path().join("out");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let link = dest.join("sub");
    let status = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(&link)
        .arg(&outside)
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J");

    let out = std::process::Command::new(RAR_CLI)
        .args(["x", "-o+", "-idq"])
        .arg(&archive)
        .current_dir(&dest)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(std::fs::read(link.join("c.txt")).unwrap(), payload);
    assert!(
        std::fs::read_dir(&outside).unwrap().next().is_none(),
        "the link target must stay untouched"
    );
}
