//! Regressions for four reported CLI bugs: `-ep`/`-ep1` basename loss,
//! local `-ta`/`-tb` dates, member-selector masks/directories and
//! case-folded `-x`/`-n` masks.
use crate::support::{RAR_CLI, UNRAR_CLI, cli_names, make_temp_dir, make_tree};

/// `-ep` / `-ep1` must keep every source whose stored basename collides:
/// RAR allows duplicate member names, and a name-keyed dedup silently
/// dropped the second file (exit 0, wrong member list).
#[test]
fn cli_ep_keeps_colliding_basenames() {
    let dir = make_temp_dir();
    for sub in ["a", "b"] {
        std::fs::create_dir_all(dir.path().join(sub)).unwrap();
    }
    std::fs::write(dir.path().join("a/f.txt"), b"first").unwrap();
    std::fs::write(dir.path().join("b/f.txt"), b"second").unwrap();

    for (switch, archive_name) in [("-ep", "ep.rar"), ("-ep1", "ep1.rar")] {
        let archive = dir.path().join(archive_name);
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", switch, "-idq"])
            .arg(&archive)
            .args(["a/f.txt", "b/f.txt"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{switch}");
        assert_eq!(cli_names(&archive), ["f.txt", "f.txt"], "{switch}");

        let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let ids: Vec<_> = rar
            .entries()
            .filter(|entry| entry.name() == "f.txt")
            .map(|entry| entry.id())
            .collect();
        let mut payloads: Vec<Vec<u8>> =
            ids.iter().map(|id| rar.read_entry(*id).unwrap()).collect();
        payloads.sort();
        assert_eq!(payloads, [b"first".to_vec(), b"second".to_vec()]);

        let out = std::process::Command::new(RAR_CLI)
            .arg("lb")
            .arg(&archive)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|line| line.trim() == "f.txt")
                .count(),
            2,
            "{switch}: lb must list both members"
        );
    }
}

/// `-ta`/`-tb` compare against *local* civil dates, like `-tk`. The anchor
/// archive pins the exact instant of a local midnight, so the assertions
/// hold in every timezone.
#[test]
fn cli_absolute_time_filters_use_local_dates() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("seed.txt"), b"seed").unwrap();
    let anchor = dir.path().join("anchor.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-tk2020-01-01", "-idq"])
        .arg(&anchor)
        .arg("seed.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    // The `-tk` archive mtime is the local civil time 2020-01-01 00:00:00.
    let local_midnight = std::fs::metadata(&anchor).unwrap().modified().unwrap();

    let file = dir.path().join("t.txt");
    std::fs::write(&file, b"body").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_times(
            std::fs::FileTimes::new()
                .set_modified(local_midnight + std::time::Duration::from_secs(3 * 3600)),
        )
        .unwrap();

    // 03:00 into the local day: `-ta` (after local midnight) includes it...
    let after = dir.path().join("after.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ta2020-01-01", "-idq"])
        .arg(&after)
        .arg("t.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "-ta must include 03:00 of its local day");
    assert_eq!(cli_names(&after), ["t.txt"]);

    // ...`-tb` (before local midnight) rejects it, with WinRAR's exit 10...
    let before = dir.path().join("before.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-tb2020-01-01", "-idq"])
        .arg(&before)
        .arg("t.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(10), "-tb must use the local midnight");
    assert!(!before.exists());

    // ...and the next local day's midnight does include it.
    let next = dir.path().join("next.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-tb2020-01-02", "-idq"])
        .arg(&next)
        .arg("t.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "-tb of the next day must include it");
    assert_eq!(cli_names(&next), ["t.txt"]);
}

/// `-ta19700101` must not fail when the local civil date precedes the Unix
/// epoch (east-of-UTC zones): the filter saturates to 0 and a current file
/// is included in every timezone.
#[test]
fn cli_epoch_time_filter_works_in_east_of_utc_zones() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"body").unwrap();

    let archive = dir.path().join("epoch.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ta19700101", "-idq"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(
        status.success(),
        "-ta19700101 must accept local dates before the Unix epoch"
    );
    assert_eq!(cli_names(&archive), ["f.txt"]);
}

/// Member selectors are masks and directory prefixes: a directory name
/// selects its subtree, a `*.txt` mask selects by name, and names fold
/// ASCII case on Windows.
#[test]
fn cli_member_selectors_match_masks_and_directories() {
    let dir = make_temp_dir();
    make_tree(dir.path());
    let archive = dir.path().join("sel.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .args(["f1.txt", "f2.tmp", "sub"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    // `rar x archive sub out\` extracts the whole `sub/` subtree.
    let out = dir.path().join("out-dir");
    std::fs::create_dir_all(&out).unwrap();
    let trailing = format!("{}{}", out.display(), std::path::MAIN_SEPARATOR);
    let status = std::process::Command::new(RAR_CLI)
        .args(["x", "-idq"])
        .arg(&archive)
        .arg("sub")
        .arg(&trailing)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "directory selector must extract");
    assert!(out.join("sub").is_dir());
    assert!(out.join("sub/f3.txt").exists());
    assert!(out.join("sub/f4.bin").exists());
    assert!(!out.join("f1.txt").exists(), "unselected member extracted");
    assert!(!out.join("f2.tmp").exists(), "unselected member extracted");

    // A wildcard selector matches by name (`*.txt` across directories).
    let out = dir.path().join("out-mask");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-idq", "--dest"])
        .arg(&out)
        .arg(&archive)
        .arg("*.txt")
        .status()
        .unwrap();
    assert!(status.success(), "mask selector must extract");
    assert!(out.join("f1.txt").exists());
    assert!(out.join("sub/f3.txt").exists());
    assert!(!out.join("f2.tmp").exists(), "mask mismatch extracted");
    assert!(!out.join("sub/f4.bin").exists(), "mask mismatch extracted");

    // `p` shares the same selector, so the mask prints the matching members.
    let out = std::process::Command::new(RAR_CLI)
        .arg("p")
        .arg(&archive)
        .arg("*.txt")
        .output()
        .unwrap();
    assert!(out.status.success(), "mask selector must print");
    assert_eq!(out.stdout, b"onethree");

    // Selector case folds on Windows, like the filesystem and WinRAR.
    #[cfg(windows)]
    {
        let out = dir.path().join("out-case");
        std::fs::create_dir_all(&out).unwrap();
        let status = std::process::Command::new(UNRAR_CLI)
            .args(["x", "-idq", "--dest"])
            .arg(&out)
            .arg(&archive)
            .arg("SUB")
            .status()
            .unwrap();
        assert!(status.success(), "case-folded directory selector");
        assert!(out.join("sub/f3.txt").exists());
        assert!(out.join("sub/f4.bin").exists());
        let status = std::process::Command::new(UNRAR_CLI)
            .args(["x", "-idq", "--dest"])
            .arg(&out)
            .arg(&archive)
            .arg("F1.TXT")
            .status()
            .unwrap();
        assert!(status.success(), "case-folded mask selector");
        assert!(out.join("f1.txt").exists());
    }
}

/// `-x` / `-n` masks (and `-x@` list files) fold ASCII case on Windows,
/// like WinRAR and the `-ms` store-type masks.
#[cfg(windows)]
#[test]
fn cli_exclude_and_include_masks_fold_case() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("lower.txt"), b"lower").unwrap();
    std::fs::write(dir.path().join("keep.bin"), b"keep").unwrap();

    // -x<mask>: the uppercase mask excludes the lowercase file.
    let archive = dir.path().join("x.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-x*.TXT", "-idq"])
        .arg(&archive)
        .args(["lower.txt", "keep.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&archive), ["keep.bin"]);

    // -n<mask>: only the matching file is stored.
    let archive = dir.path().join("n.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-n*.TXT", "-idq"])
        .arg(&archive)
        .args(["lower.txt", "keep.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&archive), ["lower.txt"]);

    // -x@<listfile>: masks read from a file fold case too.
    std::fs::write(dir.path().join("masks.lst"), b"*.TXT\n").unwrap();
    let archive = dir.path().join("xat.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(format!("-x@{}", dir.path().join("masks.lst").display()))
        .arg(&archive)
        .args(["lower.txt", "keep.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(cli_names(&archive), ["keep.bin"]);
}

/// `-n`/`-x` filtering every selected member away is "No files to extract"
/// (exit 10), exactly like a command-line mask that matched nothing:
/// official `x -nd1` exits 10 on 7.23 (UnRAR and Rar agree), and so does a
/// mixed `x -nd1 '*.txt'` where the include mask filters the command-line
/// masks down to nothing. An explicit `-o-` keeps the empty result a
/// success (official `x -o- <nomatch>` exits 0).
#[test]
fn cli_include_mask_filtering_everything_exits_10() {
    let dir = make_temp_dir();
    std::fs::create_dir_all(dir.path().join("src/sub")).unwrap();
    std::fs::write(dir.path().join("src/f1.txt"), b"f1").unwrap();
    std::fs::write(dir.path().join("src/sub/f2.txt"), b"f2").unwrap();
    let archive = dir.path().join("base.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-idq"])
        .arg(&archive)
        .arg("src")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    // -n matching nothing at all: exit 10.
    let out = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-idq", "-nnomatch"])
        .arg(&archive)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(10));

    // A command-line mask whose matches the -n mask filters away: exit 10.
    let out = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-idq", "-nd1"])
        .arg(&archive)
        .arg("*.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(10));

    // An explicit -o- keeps the empty result a success (official exits 0).
    let out = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-idq", "-o-", "-nnomatch"])
        .arg(&archive)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));

    // -n matching something still extracts, and the flat `e` command takes
    // the same exit path.
    for cmd in ["x", "e"] {
        let dest = dir.path().join(format!("out-{cmd}"));
        std::fs::create_dir_all(&dest).unwrap();
        let out = std::process::Command::new(UNRAR_CLI)
            .args([cmd, "-idq"])
            .arg(&archive)
            .args(["--dest"])
            .arg(&dest)
            .args(["-n*.txt"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{cmd}");
        // `x` keeps the stored paths; `e` flattens them into the destination.
        let extracted = if cmd == "x" {
            dest.join("src/f1.txt")
        } else {
            dest.join("f1.txt")
        };
        assert!(extracted.exists(), "{cmd}");
    }
}

/// `-ap<path>` on extraction removes the prefix from member names (official
/// 7.23: `x -apsrc` stores `src\f1.txt` as `f1.txt`; a member that does not
/// carry the prefix keeps its full name, and one named exactly the prefix
/// contributes nothing). With the switch present official matches no
/// command-line mask at all — `x -apsrc <anything>` exits 10, including the
/// Rar.txt `DOCS\ENG\*.*` example — while the `-n`/`-x` switch masks keep
/// matching the unstripped names (`x -apsrc -nd1/*` exits 10, `-n*.log`
/// extracts the logs under their stripped paths).
#[test]
fn cli_archive_path_strips_member_prefix_on_extract() {
    let dir = make_temp_dir();
    std::fs::create_dir_all(dir.path().join("src/sub")).unwrap();
    std::fs::write(dir.path().join("src/f1.txt"), b"f1").unwrap();
    std::fs::write(dir.path().join("src/sub/f2.txt"), b"f2").unwrap();
    std::fs::write(dir.path().join("src/g.log"), b"log").unwrap();
    let archive = dir.path().join("base.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-idq"])
        .arg(&archive)
        .arg("src")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    // -ap<prefix>: the prefix is stripped from every member that carries it.
    let dest = dir.path().join("out-strip");
    let out = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-idq"])
        .arg(&archive)
        .args(["-apsrc", "--dest"])
        .arg(&dest)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(dest.join("f1.txt").exists());
    assert!(dest.join("sub/f2.txt").exists());
    assert!(dest.join("g.log").exists());
    assert!(
        !dest.join("src").exists(),
        "no src directory is left behind"
    );

    // A prefix no member carries: everything keeps its full name.
    let dest = dir.path().join("out-keep");
    let out = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-idq"])
        .arg(&archive)
        .args(["-apnosuch", "--dest"])
        .arg(&dest)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(dest.join("src/f1.txt").exists());

    // With -ap present no command-line mask matches: exit 10.
    let out = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-idq", "-apsrc"])
        .arg(&archive)
        .arg("*.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(10));

    // The -n/-x switch masks still match the unstripped names.
    let out = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-idq", "-apsrc", "-nd1/*"])
        .arg(&archive)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(10));

    let dest = dir.path().join("out-nlog");
    let out = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-idq", "-apsrc", "-n*.log"])
        .arg(&archive)
        .args(["--dest"])
        .arg(&dest)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(dest.join("g.log").exists());
    assert!(!dest.join("f1.txt").exists());
}

/// `-o+` onto a destination name occupied by a directory: official Rar and
/// UnRAR print "Cannot create <name>", keep extracting the remaining
/// members, and end the run with the create-error code 9 (measured against
/// 7.23; the directory and its contents stay untouched). Aborting the run at
/// the collision used to lose every member behind it.
#[test]
fn cli_overwrite_onto_directory_continues_and_exits_9() {
    let dir = make_temp_dir();
    std::fs::create_dir_all(dir.path().join("src/d1")).unwrap();
    std::fs::write(dir.path().join("src/f1.txt"), b"f1").unwrap();
    std::fs::write(dir.path().join("src/f2.txt"), b"f2").unwrap();
    std::fs::write(dir.path().join("src/d1/g1.txt"), b"g1").unwrap();
    let archive = dir.path().join("base.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-idq"])
        .arg(&archive)
        .arg("src")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    // The collision: a directory occupies the `src/f1.txt` name.
    let dest = dir.path().join("collision");
    let collision = dest.join("src/f1.txt");
    std::fs::create_dir_all(&collision).unwrap();
    std::fs::write(collision.join("inner.txt"), b"inner").unwrap();

    let out = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-idq", "-o+"])
        .arg(&archive)
        .args(["--dest"])
        .arg(&dest)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(9), "official create-error code");
    assert_eq!(
        std::fs::read(collision.join("inner.txt")).unwrap(),
        b"inner",
        "the occupying directory stays untouched"
    );
    assert_eq!(std::fs::read(dest.join("src/f2.txt")).unwrap(), b"f2");
    assert_eq!(std::fs::read(dest.join("src/d1/g1.txt")).unwrap(), b"g1");
}

/// A member whose name carries characters the host filesystem rejects
/// (`* ? " < > |` on Windows): official Rar/UnRAR attempt the literal name,
/// print "Cannot create <name>", correct every invalid character to `_`
/// ("Renaming *.txt to _.txt"), extract under the corrected name, keep going
/// with the rest, and end the run with the create-error code 9 ("Total
/// errors: 3"; measured against 7.23). The run used to die with an I/O
/// error and nothing extracted.
#[cfg(windows)]
#[test]
fn cli_host_invalid_member_names_are_corrected_and_exit_9() {
    let dir = make_temp_dir();
    let archive = dir.path().join("lit.rar");
    {
        let mut writer = rar_rs::ArchiveWriter::create(&archive).unwrap();
        writer
            .add_bytes_with("*.txt", b"star", rar_rs::EntryWriteOptions::new())
            .unwrap();
        writer
            .add_bytes_with("f?.rar", b"fq", rar_rs::EntryWriteOptions::new())
            .unwrap();
        writer
            .add_bytes_with("plain.txt", b"plain", rar_rs::EntryWriteOptions::new())
            .unwrap();
        writer.finish().unwrap();
    }

    let dest = dir.path().join("out");
    let run = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-idq"])
        .arg(&archive)
        .args(["--dest"])
        .arg(&dest)
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(9), "official create-error code");
    // Every invalid character became `_`; the clean member is untouched.
    assert_eq!(std::fs::read(dest.join("_.txt")).unwrap(), b"star");
    assert_eq!(std::fs::read(dest.join("f_.rar")).unwrap(), b"fq");
    assert_eq!(std::fs::read(dest.join("plain.txt")).unwrap(), b"plain");
    assert!(!dest.join("*.txt").exists());
}

/// A corrupt file header is damage to *report*, not a member to drop.
///
/// Official WinRAR keeps a member whose header CRC32 failed as long as the
/// header body still parses: `l`/`lt`/`t`/`x` list, verify and extract it,
/// print `Corrupt header is found` plus `<name> - the file header is corrupt`
/// on stderr and exit 3. Our scan used to abort before the listing (list) or
/// silently drop the member (test/extract), so a damaged archive gave three
/// different answers.
#[test]
fn cli_damaged_header_is_listed_and_reported() {
    let dir = make_temp_dir();
    for (name, payload) in [
        ("f1.txt", &b"first\n"[..]),
        ("f2.txt", &b"second\n"[..]),
        ("f3.txt", &b"third\n"[..]),
    ] {
        std::fs::write(dir.path().join(name), payload).unwrap();
    }
    let archive = dir.path().join("d.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-idq"])
        .arg(&archive)
        .args(["f1.txt", "f2.txt", "f3.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    // A clean archive stays a success: the report is about damage only.
    let out = run_rar(dir.path(), &["lt"]).arg(&archive).output().unwrap();
    assert_eq!(out.status.code(), Some(0));

    corrupt_file_header_crc(&archive, 1);

    let out = run_rar(dir.path(), &["lt"]).arg(&archive).output().unwrap();
    assert_eq!(out.status.code(), Some(3), "official exits 3");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stdout.contains("f1.txt") && stdout.contains("f3.txt"),
        "{stdout}"
    );
    // The damaged member keeps the metadata its header still carried.
    assert!(stdout.contains("Name: f2.txt"), "{stdout}");
    assert!(stderr.contains("Corrupt header is found"), "{stderr}");
    assert!(
        stderr.contains("f2.txt - the file header is corrupt"),
        "{stderr}"
    );
    // The last notice carries no newline: official glues the next message on.
    assert!(
        stderr.ends_with("f2.txt - the file header is corrupt"),
        "{stderr:?}"
    );

    // `t` verifies the member (its data is intact) but still reports.
    let out = run_rar(dir.path(), &["t"]).arg(&archive).output().unwrap();
    assert_eq!(out.status.code(), Some(3));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("All OK"), "{stdout}");
    assert!(stdout.contains("Total errors: 2"), "{stdout}");

    // Extraction keeps working and still exits 3.
    let dest = dir.path().join("out");
    std::fs::create_dir_all(&dest).unwrap();
    let out = run_rar(&dest, &["x"]).arg(&archive).output().unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(std::fs::read(dest.join("f2.txt")).unwrap(), b"second\n");

    // A rewrite must refuse, leaving the archive untouched.
    let before = std::fs::read(&archive).unwrap();
    let out = run_rar(dir.path(), &["u"])
        .arg(&archive)
        .arg("f1.txt")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("Corrupt archive - use 'Repair' command"),
        "{stderr}"
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("Program aborted"));
    assert_eq!(
        std::fs::read(&archive).unwrap(),
        before,
        "archive rewritten"
    );
}

/// The same damage in a RAR4 container: legacy headers have no resync, so the
/// report is only the per-member line, without the `Corrupt header is found`
/// banner.
#[test]
fn cli_damaged_rar4_header_is_listed_and_reported() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f1.txt"), b"first\n").unwrap();
    std::fs::write(dir.path().join("f2.txt"), b"second\n").unwrap();
    let archive = dir.path().join("d4.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma4", "-m0", "-idq"])
        .arg(&archive)
        .args(["f1.txt", "f2.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    // The RAR4 member name sits in the header payload: flipping it breaks the
    // 16-bit HEAD_CRC while every size still parses.
    corrupt_rar4_header_name(&archive, "f2.txt");

    let out = run_rar(dir.path(), &["lt"]).arg(&archive).output().unwrap();
    assert_eq!(out.status.code(), Some(3));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stdout.contains("f1.txt"), "{stdout}");
    assert!(stdout.contains("Name: f"), "{stdout}");
    assert!(!stderr.contains("Corrupt header is found"), "{stderr}");
    assert!(stderr.contains("- the file header is corrupt"), "{stderr}");
}

fn run_rar(cwd: &std::path::Path, args: &[&str]) -> std::process::Command {
    let mut command = std::process::Command::new(RAR_CLI);
    command.args(args).current_dir(cwd);
    command
}

/// Flip the stored CRC32 of the `index`-th (0-based) RAR5 file header.
fn corrupt_file_header_crc(archive: &std::path::Path, index: usize) {
    use std::io::{Seek, Write};
    const BLOCK_TYPE_FILE: u64 = 2;
    let mut file = std::fs::File::options()
        .read(true)
        .write(true)
        .open(archive)
        .unwrap();
    // Walk the clean archive first: once a header CRC is broken the strict
    // block walk refuses to continue past it. The 8-byte signature is not a
    // block, so the walk starts after it.
    file.seek(std::io::SeekFrom::Start(8)).unwrap();
    let mut headers = Vec::new();
    while let Some(block) = rar_rs::wire::read_block(&mut file, None).unwrap() {
        if block.block_type == BLOCK_TYPE_FILE {
            headers.push((block.block_start, block.raw.header_crc));
        }
        file.seek(std::io::SeekFrom::Start(block.data_end)).unwrap();
    }
    let (start, crc) = headers[index];
    file.seek(std::io::SeekFrom::Start(start)).unwrap();
    file.write_all(&(crc ^ 0xFFFF_FFFF).to_le_bytes()).unwrap();
    file.flush().unwrap();
}

/// Flip one byte of the named member's stored name, breaking the RAR4 16-bit
/// header CRC without changing any size field.
fn corrupt_rar4_header_name(archive: &std::path::Path, name: &str) {
    let mut bytes = std::fs::read(archive).unwrap();
    let needle = name.as_bytes();
    let at = bytes
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("member name in the RAR4 header");
    bytes[at] = b'f';
    if name.as_bytes()[0] == b'f' {
        bytes[at + 1] = b'9';
    }
    std::fs::write(archive, bytes).unwrap();
}
