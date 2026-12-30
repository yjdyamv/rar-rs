use crate::support::{
    RAR_CLI, UNRAR_CLI, make_temp_dir, set_mtime, set_mtime_ago, sfx_stub, skip_on_coarse_mtimes,
};
// ── WinRAR CLI parity batch 2: -x@/-n@, -ta/-tb, -ag, -ep2/-ep3, -r0 ──────

#[test]
fn cli_mask_list_file_excludes_loaded_masks() {
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("keep.txt"), b"k").unwrap();
    std::fs::write(src.join("drop.tmp"), b"d").unwrap();
    std::fs::write(dir.path().join("masks.lst"), b"*.tmp\n").unwrap();

    let archive = dir.path().join("x.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(format!("-x@{}", dir.path().join("masks.lst").display()))
        .arg(&archive)
        .arg("src")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let names: Vec<String> = rar.entries().map(|e| e.name().to_string()).collect();
    assert!(names.iter().any(|n| n == "src/keep.txt"), "{names:?}");
    assert!(
        !names.iter().any(|n| n == "src/drop.tmp"),
        "mask list must exclude *.tmp: {names:?}"
    );
}

#[test]
fn cli_time_filter_after_only_adds_newer_files() {
    let dir = make_temp_dir();
    let old = dir.path().join("old.txt");
    let new = dir.path().join("new.txt");
    std::fs::write(&old, b"o").unwrap();
    std::fs::write(&new, b"n").unwrap();
    let past = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
    let times = std::fs::FileTimes::new().set_modified(past);
    std::fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_times(times)
        .unwrap();

    let archive = dir.path().join("ta.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ta20200101", "-idq"])
        .arg(&archive)
        .arg("old.txt")
        .arg("new.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let names: Vec<String> = rar.entries().map(|e| e.name().to_string()).collect();
    assert!(names.iter().any(|n| n == "new.txt"), "{names:?}");
    assert!(
        !names.iter().any(|n| n == "old.txt"),
        "-ta must drop older files: {names:?}"
    );
}

#[test]
fn cli_auto_name_inserts_date_stamp() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ag", "-idq"])
        .arg(dir.path().join("auto.rar"))
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    // The stamp (YYYYMMDDHHMMSS) is inserted before the extension.
    let created: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.starts_with("auto") && n.ends_with(".rar") && n.len() > "auto.rar".len()
        })
        .collect();
    assert_eq!(created.len(), 1, "one stamped archive expected");
    let name = created[0].file_name().to_string_lossy().into_owned();
    let stamp = &name["auto".len()..name.len() - ".rar".len()];
    assert_eq!(stamp.len(), 14, "stamp must be YYYYMMDDHHMMSS: {name}");
    assert!(stamp.chars().all(|c| c.is_ascii_digit()), "{name}");
}

#[test]
fn cli_full_paths_ep2_ep3() {
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("f.txt"), b"f").unwrap();

    let archive = dir.path().join("ep2.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ep2", "-idq"])
        .arg(&archive)
        .arg(src.join("f.txt"))
        .status()
        .unwrap();
    assert!(status.success());
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let names: Vec<String> = rar.entries().map(|e| e.name().to_string()).collect();
    assert_eq!(names.len(), 1, "{names:?}");
    let _stored = names[0].clone();
    #[cfg(windows)]
    assert!(
        !_stored.starts_with([
            'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M', 'N', 'O', 'P', 'Q',
            'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z'
        ]) || !_stored.contains(":/"),
        "-ep2 must drop the drive letter: {_stored}"
    );

    let archive3 = dir.path().join("ep3.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ep3", "-idq"])
        .arg(&archive3)
        .arg(src.join("f.txt"))
        .status()
        .unwrap();
    assert!(status.success());
    let rar = rar_rs::ArchiveReader::open(&archive3).unwrap();
    let _stored = rar.entries().next().unwrap().name().to_string();
    #[cfg(windows)]
    assert!(
        _stored.contains("_/") || _stored.contains("_/"),
        "-ep3 must keep the drive as X_: {_stored}"
    );
}

#[test]
fn cli_default_absolute_path_drops_the_drive() {
    // An absolute argument with the default switches must store the path
    // without its Windows drive (the official `rar a` does), not `C:/...`:
    // such a name could never be extracted safely.
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("f.txt"), b"f").unwrap();

    let archive = dir.path().join("abs.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg(src.join("f.txt"))
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let name = rar.entries().next().unwrap().name().to_string();
    assert!(!name.starts_with('/'), "no leading separator: {name}");
    assert!(name.ends_with("src/f.txt"), "keeps the path tail: {name}");
    #[cfg(windows)]
    {
        let starts_with_drive = name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && name.as_bytes().get(1) == Some(&b':');
        assert!(!starts_with_drive, "default must drop the drive: {name}");
        assert!(!name.contains(":/"), "no drive colon in {name}");
    }
}

#[test]
fn cli_r0_descends_wildcards_like_r() {
    // Official 7.23: `a -r0 r0src/*` stores `r0src\top.txt`, `r0src\sub` and
    // `r0src\sub\deep.txt` — for the `a` command `-r0` recurses exactly like
    // `-r` (measured: `-r0 *` and `-r0 d1/*` match at every depth).
    let dir = make_temp_dir();
    let src = dir.path().join("r0src");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("top.txt"), b"t").unwrap();
    std::fs::write(src.join("sub").join("deep.txt"), b"d").unwrap();

    let archive = dir.path().join("r0.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-r0", "-idq"])
        .arg(&archive)
        .arg("r0src/*")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let names: Vec<String> = rar.entries().map(|e| e.name().to_string()).collect();
    assert!(
        names.iter().any(|n| n == "r0src/top.txt"),
        "-r0 must match top-level files: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "r0src/sub/deep.txt"),
        "-r0 recurses like -r: {names:?}"
    );
}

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

// ── Audit batch 2026-09-13 (2): -w, -htc, -ad1/2, -sfx at create ─────────

/// `-w<p>` only names the directory RAR uses for temporary files (WinRAR
/// semantics); it must never change where the archive is written, and a
/// missing directory is ignored like WinRAR does.
#[test]
fn cli_work_dir_does_not_relocate_outputs() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"w").unwrap();
    std::fs::create_dir(dir.path().join("work")).unwrap();
    let archive = dir.path().join("w.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-wwork"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(
        archive.exists(),
        "archive must stay in the working directory"
    );
    assert!(!dir.path().join("work").join("w.rar").exists());

    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-wmissing-dir"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(
        status.success(),
        "a missing work directory is ignored, like WinRAR"
    );
}

/// `-htc` (the default CRC32 hash) is accepted on every command, like
/// WinRAR's parser.
#[test]
fn cli_htc_is_accepted_on_read_commands() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"h").unwrap();
    let archive = dir.path().join("h.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("f.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    for command in ["t", "l", "x"] {
        let mut probe = std::process::Command::new(RAR_CLI);
        probe.args([command, "-htc", "-idq"]).arg(&archive);
        if command == "x" {
            probe.arg("--dest").arg(dir.path().join("out"));
        }
        let status = probe.current_dir(dir.path()).status().unwrap();
        assert!(status.success(), "{command} -htc must be accepted");
    }
}

/// `-ad1` puts each archive into its own directory next to the archive;
/// `-ad2` extracts straight into the archive's directory. Both ignore the
/// destination parameter.
#[test]
fn cli_ad1_ad2_pick_the_archive_directory() {
    let dir = make_temp_dir();
    std::fs::create_dir(dir.path().join("sub")).unwrap();
    std::fs::write(dir.path().join("sub").join("g.txt"), b"g").unwrap();
    let archive = dir.path().join("sub").join("a.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("sub/g.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    for (mode, expected) in [
        (
            "-ad",
            dir.path().join("out").join("a").join("sub").join("g.txt"),
        ),
        (
            "-ad1",
            dir.path().join("sub").join("a").join("sub").join("g.txt"),
        ),
        ("-ad2", dir.path().join("sub").join("sub").join("g.txt")),
    ] {
        let out = dir.path().join("out");
        let _ = std::fs::remove_dir_all(&out);
        let status = std::process::Command::new(RAR_CLI)
            .args(["x", mode, "-idq", "--dest"])
            .arg(&out)
            .arg(&archive)
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{mode} extraction");
        assert!(expected.exists(), "{mode}: expected {}", expected.display());
        let _ = std::fs::remove_file(&expected);
    }
}

fn sfx_rar5_offset(buf: &[u8]) -> Option<usize> {
    let sig: [u8; 8] = [0x52, 0x61, 0x72, 0x21, 0x1a, 0x07, 0x01, 0x00];
    buf.windows(8).position(|w| w == sig)
}

fn sfx_read_vint(buf: &[u8], mut p: usize) -> (u64, usize) {
    let start = p;
    let mut value = 0u64;
    let mut shift = 0u32;
    loop {
        let byte = buf[p];
        p += 1;
        value |= u64::from(byte & 0x7f) << shift;
        shift += 7;
        if byte & 0x80 == 0 {
            break;
        }
    }
    (value, p - start)
}

/// Framed length (`[CRC32][size vint][body]`) of the first RAR5 block of
/// `want_type` in `buf`.
fn sfx_first_block_frame(buf: &[u8], want_type: u64) -> Option<usize> {
    let mut off = sfx_rar5_offset(buf)? + 8;
    while off + 5 <= buf.len() {
        let (hsize, sl) = sfx_read_vint(buf, off + 4);
        let body_start = off + 4 + sl;
        let body_end = body_start + hsize as usize;
        let (btype, tl) = sfx_read_vint(buf, body_start);
        let (flags, fl) = sfx_read_vint(buf, body_start + tl);
        let mut p = body_start + tl + fl;
        if flags & 0x1 != 0 {
            p += sfx_read_vint(buf, p).1;
        }
        let dsize = if flags & 0x2 != 0 {
            sfx_read_vint(buf, p).0 as usize
        } else {
            0
        };
        if btype == want_type {
            return Some(4 + sl + hsize as usize);
        }
        if btype == 5 {
            break;
        }
        off = body_end + dsize;
    }
    None
}

/// `rar s` re-serializes the embedded archive like WinRAR: the 9 KB member's
/// framed header shrinks from 44 to 42 bytes (its `data_size`/`unpacked_size`
/// vints drop to their shortest width), so the embedded archive must not grow,
/// and the SFX still extracts byte-identically.
#[test]
fn cli_sfx_reserializes_embedded_archive() {
    let dir = make_temp_dir();
    let big: Vec<u8> = (0..9000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    std::fs::write(dir.path().join("big.bin"), &big).unwrap();
    std::fs::write(dir.path().join("small.txt"), b"tiny").unwrap();
    let module = dir.path().join("module.sfx");
    std::fs::write(&module, b"DUMMY-SFX-STUB-BYTES").unwrap();

    let archive = dir.path().join("base.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-idq"])
        .arg(&archive)
        .args(["big.bin", "small.txt"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let base_len = std::fs::metadata(&archive).unwrap().len();
    let base_hdr = std::fs::read(&archive).unwrap();
    // Our writer reserves a 3-byte field for a 9 KB member (> 7.5 KiB).
    let base_frame = sfx_first_block_frame(&base_hdr, 2).unwrap();

    let status = std::process::Command::new(RAR_CLI)
        .args(["s", "--sfx-module"])
        .arg(&module)
        .arg("base.rar")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let sfx_path = dir.path().join(format!("base.{}", sfx_ext()));
    let exe = std::fs::read(&sfx_path).unwrap();
    assert_eq!(
        sfx_first_block_frame(&exe, 2),
        Some(base_frame - 2),
        "`s` must re-emit both size vints at their shortest width"
    );
    let embedded = &exe[sfx_rar5_offset(&exe).unwrap()..];
    assert!(
        embedded.len() < base_len as usize,
        "re-serialized archive must not grow ({} vs {base_len})",
        embedded.len()
    );

    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["x", "-idq", "-y"])
        .arg(&sfx_path)
        .args(["--dest"])
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(std::fs::read(out.join("big.bin")).unwrap(), big);
    assert_eq!(std::fs::read(out.join("small.txt")).unwrap(), b"tiny");
}

/// Data-area length of the RAR5 quick-open (`QO`) service block, if present.
fn sfx_qo_data_size(buf: &[u8]) -> Option<usize> {
    let mut off = sfx_rar5_offset(buf)? + 8;
    while off + 5 <= buf.len() {
        let (hsize, sl) = sfx_read_vint(buf, off + 4);
        let body_start = off + 4 + sl;
        let body_end = body_start + hsize as usize;
        let (btype, tl) = sfx_read_vint(buf, body_start);
        let (flags, fl) = sfx_read_vint(buf, body_start + tl);
        let mut p = body_start + tl + fl;
        if flags & 0x1 != 0 {
            p += sfx_read_vint(buf, p).1;
        }
        let (dsize, dsl) = if flags & 0x2 != 0 {
            sfx_read_vint(buf, p)
        } else {
            (0, 0)
        };
        p += dsl;
        if btype == 3 {
            // data_size is read; skip file_flags, unpacked, attrs, comp, host.
            let mut q = p;
            for _ in 0..5 {
                q += sfx_read_vint(buf, q).1;
            }
            let (nl, nll) = sfx_read_vint(buf, q);
            q += nll;
            if buf.get(q..q + nl as usize) == Some(&b"QO"[..]) {
                return Some(dsize as usize);
            }
        }
        if btype == 5 {
            break;
        }
        off = body_end + dsize as usize;
    }
    None
}

/// The automatic quick-open rule caches only members whose packed run exceeds
/// 4096 bytes: a small member must add no `QO` entry, so an archive with one
/// 9 KB member has the same `QO` payload whether or not a 64-byte member joins
/// it. (Our writer used to cache every header.)
#[test]
fn cli_quick_open_skips_small_members() {
    let dir = make_temp_dir();
    let big: Vec<u8> = (0..9000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    std::fs::write(dir.path().join("big.bin"), &big).unwrap();
    std::fs::write(dir.path().join("tiny.bin"), [7u8; 64]).unwrap();

    let one = dir.path().join("one.rar");
    let two = dir.path().join("two.rar");
    for (arc, files) in [
        (&one, &["big.bin"][..]),
        (&two, &["big.bin", "tiny.bin"][..]),
    ] {
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", "-m0", "-idq"])
            .arg(arc)
            .args(files)
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success());
    }
    let qo_one = sfx_qo_data_size(&std::fs::read(&one).unwrap());
    let qo_two = sfx_qo_data_size(&std::fs::read(&two).unwrap());
    assert!(qo_one.is_some(), "a 9 KB member must earn a QO record");
    assert_eq!(qo_one, qo_two, "a 64-byte member must not add a QO entry");
}

/// `ARCHIVE_FLAG_*` from a RAR5 archive's main header.
fn rar5_main_archive_flags(buf: &[u8]) -> u64 {
    let mut p = sfx_rar5_offset(buf).unwrap() + 8 + 4;
    let (_size, sl) = sfx_read_vint(buf, p);
    p += sl;
    let (_ty, n) = sfx_read_vint(buf, p);
    p += n;
    let (flags, n) = sfx_read_vint(buf, p);
    p += n;
    if flags & 0x1 != 0 {
        p += sfx_read_vint(buf, p).1;
    }
    sfx_read_vint(buf, p).0
}

/// A `-v` set that fits in a single volume is written as the plain archive
/// WinRAR would produce without `-v`: named `{base}.rar` with no
/// `ARCHIVE_FLAG_VOLUME`; a real set keeps `.partN.rar` and the volume flag.
#[test]
fn cli_single_volume_dash_v_is_a_plain_archive() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.bin"), vec![9u8; 4096]).unwrap();
    let small = dir.path().join("small.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-v1g", "-idq"])
        .arg(&small)
        .arg("f.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(small.exists(), "single volume must be named {{base}}.rar");
    assert!(!dir.path().join("small.part1.rar").exists());
    assert_eq!(
        rar5_main_archive_flags(&std::fs::read(&small).unwrap()) & 0x1,
        0,
        "a single volume must not set ARCHIVE_FLAG_VOLUME"
    );

    std::fs::write(dir.path().join("big.bin"), vec![3u8; 40 * 1024]).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-v16k", "-idq"])
        .arg("big.rar")
        .arg("big.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let first = dir.path().join("big.part1.rar");
    assert!(first.exists(), "a multi-volume set keeps .partN.rar");
    assert_eq!(
        rar5_main_archive_flags(&std::fs::read(&first).unwrap()) & 0x1,
        1,
        "a volume set sets ARCHIVE_FLAG_VOLUME"
    );
}

/// Stored members cannot form a solid chain, so `-m0 -s` must not set
/// ARCHIVE_FLAG_SOLID (WinRAR stores them plainly); `-m5 -s` must.
#[test]
fn cli_solid_flag_only_for_compressed_members() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.bin"), vec![5u8; 2000]).unwrap();
    let solid_bit = |name: &str, sw: &[&str]| -> u64 {
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", "-idq"])
            .args(sw)
            .arg(name)
            .arg("f.bin")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{sw:?}");
        rar5_main_archive_flags(&std::fs::read(dir.path().join(name)).unwrap()) & 0x4
    };
    assert_eq!(
        solid_bit("stored.rar", &["-m0", "-s"]),
        0,
        "-m0 -s must not set ARCHIVE_FLAG_SOLID"
    );
    assert_eq!(
        solid_bit("solid.rar", &["-m5", "-s"]),
        0x4,
        "-m5 -s must set ARCHIVE_FLAG_SOLID"
    );
}

/// SFX archives take the platform's executable extension (`.exe` on Windows,
/// `.sfx` elsewhere), matching official `rar s` / `a -sfx`.
fn sfx_ext() -> &'static str {
    if cfg!(windows) { "exe" } else { "sfx" }
}

/// `a -sfx` prepends the default SFX module at create time (skipped when
/// no module is installed).
#[test]
fn cli_create_sfx_prepends_module() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"s").unwrap();
    let exe = dir.path().join(format!("out.{}", sfx_ext()));
    let output = std::process::Command::new(RAR_CLI)
        .args(["a", "-sfx", "-idq"])
        .env("RAR_SFX_STUB", sfx_stub())
        .arg(&exe)
        .arg("f.txt")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "a -sfx failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The default module is our own console stub.
    let stub = std::fs::read(sfx_stub()).unwrap();
    let head = std::fs::read(&exe).unwrap();
    assert!(
        head.starts_with(&stub),
        "SFX output must start with our stub"
    );

    // Our own extractor reads the SFX archive.
    let status = std::process::Command::new(UNRAR_CLI)
        .args(["t", "-idq"])
        .arg(&exe)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "unrar t on the created SFX");
}

/// The bundled stub, run without an appended archive, must explain itself
/// rather than scan its own PE image and report a header CRC mismatch.
#[test]
fn bare_sfx_stub_prints_usage_instead_of_crc_error() {
    let out = std::process::Command::new(sfx_stub())
        .output()
        .expect("run the rar-sfx stub");
    assert!(out.status.success(), "bare stub must exit 0");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("SFX module itself"),
        "bare stub must explain what it is: {stdout:?}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("CRC mismatch"),
        "bare stub must not report a header CRC error: {stderr:?}"
    );
}

/// `a -sfx -v<size>` keeps WinRAR's naming: the SFX volume takes the platform's
/// executable extension (`{base}.part1.exe`/`{base}.exe` on Windows,
/// `{base}.part1.sfx`/`{base}.sfx` elsewhere).
#[test]
fn cli_create_sfx_names_first_volume_exe() {
    let dir = make_temp_dir();
    let mut state = 0x9E37_79B9u32;
    let payload: Vec<u8> = (0..48 * 1024)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        })
        .collect();
    std::fs::write(dir.path().join("payload.bin"), &payload).unwrap();

    let output = std::process::Command::new(RAR_CLI)
        .args(["a", "-sfx", "-v16k", "-idq"])
        .env("RAR_SFX_STUB", sfx_stub())
        .arg("set.rar")
        .arg("payload.bin")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "a -sfx -v failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let part1 = format!("set.part1.{}", sfx_ext());
    assert!(
        dir.path().join(&part1).exists(),
        "an SFX set's first volume must be named {part1}"
    );
    assert!(!dir.path().join("set.part1.rar").exists());

    let status = std::process::Command::new(UNRAR_CLI)
        .args(["t", "-idq"])
        .arg(&part1)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "unrar t on the SFX set");
    let mut reader = rar_rs::ArchiveReader::open(dir.path().join(&part1)).unwrap();
    let id = reader.unique_entry("payload.bin").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), payload);

    // A single-volume SFX archive is `{base}.<ext>` (no `.part1`).
    let output = std::process::Command::new(RAR_CLI)
        .args(["a", "-sfx", "-idq"])
        .env("RAR_SFX_STUB", sfx_stub())
        .arg("solo.rar")
        .arg("payload.bin")
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "a -sfx failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(dir.path().join(format!("solo.{}", sfx_ext())).exists());
    assert!(!dir.path().join("solo.rar").exists());
}

/// Overwrite policy: with no `-y`/`-o±` (no interactive prompt) extraction
/// skips existing files, `-y`/`-o+` overwrite and `-o-` skips, matching
/// WinRAR's non-interactive outcomes.
#[test]
fn cli_extract_overwrite_defaults_to_skip() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"new").unwrap();
    let archive = dir.path().join("ow.rar");
    assert!(
        std::process::Command::new(RAR_CLI)
            .args(["a", "-idq"])
            .arg(&archive)
            .arg("f.txt")
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success()
    );
    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let out_file = out.join("f.txt");

    for (label, extra, expected, code) in [
        ("default", vec!["-idq"], "old", 10),
        ("-y", vec!["-y", "-idq"], "new", 0),
        ("-o+", vec!["-o+", "-idq"], "new", 0),
        // `-o-` skipping every member is "No files to extract" (10), like
        // official UnRAR 6.23/7.30.
        ("-o-", vec!["-o-", "-idq"], "old", 10),
    ] {
        std::fs::write(&out_file, b"old").unwrap();
        let mut command = std::process::Command::new(UNRAR_CLI);
        command.args(["x"]).args(&extra).arg(&archive);
        command.arg("--dest").arg(&out);
        // Detach stdin: this exercises the non-interactive overwrite default
        // (skip), so the child must not inherit a terminal and block on the
        // interactive prompt when the suite runs from a console.
        command.stdin(std::process::Stdio::null());
        let status = command.current_dir(dir.path()).status().unwrap();
        assert_eq!(
            status.code(),
            Some(code),
            "{label}: exit code parity with official UnRAR"
        );
        assert_eq!(
            std::fs::read(&out_file).unwrap(),
            expected.as_bytes(),
            "{label}"
        );
    }
}

/// `l` / `v` / `lt` render WinRAR's table shape: the `Archive:`/`Details:`
/// preamble, attribute column and per-member technical blocks.
#[test]
fn list_tables_follow_the_official_shape() {
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(dir.path().join("a.txt"), b"hello").unwrap();
    std::fs::write(src.join("c.txt"), b"nested").unwrap();

    let archive = dir.path().join("shape.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .arg("src")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let listing = std::process::Command::new(RAR_CLI)
        .arg("l")
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&listing.stdout);
    assert!(text.contains("Archive:"), "{text}");
    assert!(text.contains("Details: RAR 5"), "{text}");
    assert!(
        text.contains(" Attributes       Size     Date    Time   Name"),
        "{text}"
    );
    assert!(
        text.contains("----------- ----------  ---------- -----  ----"),
        "{text}"
    );
    // The attribute cell follows the host marker the writer stored: Unix
    // modes on Unix, DOS flags on Windows (like WinRAR on each platform).
    let (file_attrs, dir_attrs) = if cfg!(windows) {
        ("..A....", "...D...")
    } else {
        ("-rw-r--r--", "drwxr-xr-x")
    };
    assert!(text.contains(file_attrs), "{text}");
    assert!(text.contains(dir_attrs), "{text}");

    let verbose = std::process::Command::new(RAR_CLI)
        .arg("v")
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&verbose.stdout);
    assert!(text.contains("Checksum"), "{text}");

    let tech = std::process::Command::new(RAR_CLI)
        .arg("lt")
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&tech.stdout);
    let nested = if cfg!(windows) {
        "src\\c.txt"
    } else {
        "src/c.txt"
    };
    assert!(text.contains(&format!("        Name: {nested}")), "{text}");
    assert!(text.contains("        Type: File"), "{text}");
    assert!(text.contains(" Compression: RAR 5.0(v50) -m0"), "{text}");
    let host = if cfg!(windows) {
        "     Host OS: Windows"
    } else {
        "     Host OS: Unix"
    };
    assert!(text.contains(host), "{text}");

    // Unknown `-z...` values are accepted and ignored outside the comment
    // commands, like WinRAR.
    let ignored = std::process::Command::new(RAR_CLI)
        .args(["l", "-zz"])
        .arg(&archive)
        .output()
        .unwrap();
    assert!(ignored.status.success());
    assert!(
        String::from_utf8_lossy(&ignored.stdout).contains("Archive:"),
        "{}",
        String::from_utf8_lossy(&ignored.stdout)
    );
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

/// WinRAR's volume-set listing semantics: only the members with data in the
/// opened volume, fragment packed/ratio/CRC columns and a numbered
/// `Details:` suffix.
#[test]
fn cli_volume_set_listing_matches_winrar() {
    let dir = make_temp_dir();
    let mut state = 0x9e37_79b9u32;
    let big: Vec<u8> = (0..30_000)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 24) as u8
        })
        .collect();
    std::fs::write(dir.path().join("big.bin"), &big).unwrap();
    std::fs::write(dir.path().join("tail.txt"), b"tail member\r\n").unwrap();

    let archive = dir.path().join("mv.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "--volume-size=8k", "-idq"])
        .arg(&archive)
        .arg("big.bin")
        .arg("tail.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let volumes = rar_rs::discover_volumes(&archive);
    assert!(volumes.len() >= 2, "{} volumes", volumes.len());

    let run = |command: &str, target: &std::path::Path| {
        let out = std::process::Command::new(RAR_CLI)
            .arg(command)
            .arg(target)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let first = run("l", &archive);
    assert!(first.contains("Details: RAR 5, volume 1"), "{first}");
    assert!(first.contains("big.bin"), "{first}");
    assert!(
        !first.contains("tail.txt"),
        "volume 1 must not list members that start later:\n{first}"
    );

    let verbose = run("v", &archive);
    assert!(verbose.contains("-->"), "first fragment marker:\n{verbose}");

    let last = volumes.last().unwrap();
    let verbose = run("v", last);
    assert!(verbose.contains("tail.txt"), "{verbose}");
    assert!(verbose.contains("<--"), "last fragment marker:\n{verbose}");
    let listing = run("l", last);
    assert!(
        listing.contains(&format!("Details: RAR 5, volume {}", volumes.len())),
        "{listing}"
    );
}

/// Bare `-v` (no size) takes no value: on a create it is volume-size
/// autodetection (WinRAR yields a single archive on a fixed disk, ours must
/// too — it used to consume the archive path as a size), and on `l`/`v` it
/// lists every volume of the set. The all-volumes listing is the per-volume
/// scan concatenated, matching WinRAR.
#[test]
fn cli_bare_v_autodetects_and_lists_every_volume() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.bin"), vec![b'a'; 12_000]).unwrap();
    std::fs::write(dir.path().join("b.bin"), vec![b'b'; 12_000]).unwrap();

    // `-v` with no size must not eat the archive path as its value.
    let single = dir.path().join("single.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-v", "-idq"])
        .arg(&single)
        .arg("a.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "bare -v create failed");
    assert!(single.is_file());
    assert!(
        !dir.path().join("single.part1.rar").exists(),
        "autodetection on a fixed disk must not split"
    );

    // A real multi-volume set for the `-v` listing.
    let archive = dir.path().join("mv.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "--volume-size=8k", "-idq"])
        .arg(&archive)
        .args(["a.bin", "b.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let volumes = rar_rs::discover_volumes(&archive);
    assert!(volumes.len() >= 2, "{} volumes", volumes.len());

    let run = |args: &[&str]| {
        let out = std::process::Command::new(RAR_CLI)
            .args(args)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let all = run(&["lb", "-v", archive.to_str().unwrap()]);
    let mut per_volume = String::new();
    for volume in &volumes {
        per_volume.push_str(&run(&["lb", volume.to_str().unwrap()]));
    }
    assert_eq!(all, per_volume, "bare -v must list every volume in order");
}

/// WinRAR 7.30 accepts the `a` list modifier (`la`/`lba`/`va`/`vba`); we
/// rejected all four as unknown commands (exit 7). Service records are not
/// rendered yet, so an alias matches its plain form.
#[test]
fn cli_a_list_modifiers_are_accepted() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"body\n").unwrap();
    let archive = dir.path().join("a.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let run = |binary: &str, command: &str| {
        let out = std::process::Command::new(binary)
            .arg(command)
            .arg(&archive)
            .output()
            .unwrap();
        assert!(out.status.success(), "{binary} {command} failed: {out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    // Both binaries accept the aliases (official `rar` and `unrar` do). On a
    // stream-free archive the single-line `a` forms match their plain form;
    // the technical `a` forms add the trailing `Service: EOF` marker.
    for binary in [RAR_CLI, UNRAR_CLI] {
        assert_eq!(run(binary, "la"), run(binary, "l"));
        assert_eq!(run(binary, "lba"), run(binary, "lb"));
        assert_eq!(run(binary, "va"), run(binary, "v"));
        assert_eq!(run(binary, "vba"), run(binary, "vb"));
        assert!(run(binary, "lta").contains("Service: EOF"));
        assert!(!run(binary, "lt").contains("Service: EOF"));
        assert!(run(binary, "vta").contains("Service: EOF"));
        assert!(!run(binary, "vt").contains("Service: EOF"));
    }
}

/// `-limt<sec>` is RAR-only: official UnRAR rejects it as an unknown option
/// (exit 7) while `rar` accepts the switch.
#[test]
fn cli_limt_is_rar_only() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"body").unwrap();
    let archive = dir.path().join("a.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let rar = std::process::Command::new(RAR_CLI)
        .args(["l", "-limt60", "-idq"])
        .arg(&archive)
        .status()
        .unwrap();
    assert!(rar.success(), "rar must accept -limt");

    let unrar = std::process::Command::new(UNRAR_CLI)
        .args(["l", "-limt60", "-idq"])
        .arg(&archive)
        .status()
        .unwrap();
    assert_eq!(
        unrar.code(),
        Some(7),
        "unrar must reject -limt like the official binary"
    );
}

/// Solid archives carry the `, solid` suffix and mark chain continuations
/// with WinRAR's `Flags: solid` line.
#[test]
fn cli_solid_listing_shows_the_archive_and_member_flags() {
    let dir = make_temp_dir();
    std::fs::write(
        dir.path().join("a.txt"),
        b"solid first member payload ".repeat(40),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("b.txt"),
        b"solid second member payload ".repeat(40),
    )
    .unwrap();
    let archive = dir.path().join("solid.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-s", "-m5", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .arg("b.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let listing = std::process::Command::new(RAR_CLI)
        .arg("l")
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&listing.stdout);
    assert!(text.contains("Details: RAR 5, solid"), "{text}");

    let tech = std::process::Command::new(RAR_CLI)
        .arg("lt")
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&tech.stdout);
    assert!(text.contains("       Flags: solid "), "{text}");
}

/// Members without a stored timestamp render `????-??-?? ??:??` in the
/// tables and omit the `Modified:` line in `lt`, like WinRAR.
#[test]
fn cli_listing_marks_missing_timestamps() {
    let dir = make_temp_dir();
    let archive = dir.path().join("nomtime.rar");
    {
        let mut writer =
            rar_rs::ArchiveWriter::create_with(&archive, rar_rs::WriterOptions::new()).unwrap();
        writer
            .add_bytes_with("file.txt", b"payload", rar_rs::EntryWriteOptions::new())
            .unwrap();
        // A redirect created without a time (the pre-2026-09 CLI shape).
        writer
            .add_redirect(rar_rs::RedirectMember::new(
                "link.txt",
                rar_rs::RedirectType::UnixSymlink,
                "file.txt",
            ))
            .unwrap();
        writer.finish().unwrap();
    }

    let listing = std::process::Command::new(RAR_CLI)
        .arg("l")
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&listing.stdout);
    assert!(text.contains("????-??-?? ??:??"), "{text}");

    let tech = std::process::Command::new(RAR_CLI)
        .arg("lt")
        .arg(&archive)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&tech.stdout);
    let link_block = text
        .split("\n\n")
        .find(|block| block.contains("Name: link.txt"))
        .unwrap_or_default();
    assert!(
        !link_block.contains("Modified:"),
        "a member without time has no Modified line:\n{text}"
    );
    assert!(
        text.contains("Modified:"),
        "file.txt keeps its time:\n{text}"
    );
}

/// WinRAR accepts the reset modes both bare (`-se`) and as `-s=e`, and the
/// switch is tolerated on read commands.
#[test]
fn cli_solid_reset_alias_forms() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("x1.txt"), b"solid ".repeat(400)).unwrap();
    std::fs::write(dir.path().join("x2.bin"), b"binary ".repeat(400)).unwrap();

    let a = dir.path().join("alias-a.rar");
    let b = dir.path().join("alias-b.rar");
    for (archive, flag) in [(&a, "-s=e"), (&b, "-se")] {
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", flag, "-m5", "-idq"])
            .arg(archive)
            .arg("x1.txt")
            .arg("x2.bin")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{flag} must be accepted");
    }
    assert_eq!(
        std::fs::read(&a).unwrap(),
        std::fs::read(&b).unwrap(),
        "-s=e and -se must select the same reset mode"
    );

    let listing = std::process::Command::new(RAR_CLI)
        .args(["l", "-se"])
        .arg(&a)
        .output()
        .unwrap();
    assert!(listing.status.success(), "read commands accept -se");

    let rejected = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma4", "-s=v", "-m0", "-idq"])
        .arg(dir.path().join("reject.rar"))
        .arg("x1.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(
        !rejected.success(),
        "-ma4 -s=v must be rejected (unrepresentable reset)"
    );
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

/// Set a file's modification time to an absolute Unix second, so two runs
/// produce byte-identical headers.
fn set_absolute_mtime(path: &std::path::Path, secs: u64) {
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(time))
        .unwrap();
}

/// `rar m` creating an archive produces the same bytes as `rar a` (and so as
/// official WinRAR): quick-open is on and the main header's locator offset
/// fields use the input-total width, not the 5-byte default.
#[test]
fn cli_move_created_archive_matches_add() {
    let dir = make_temp_dir();
    let a_dir = dir.path().join("a");
    let m_dir = dir.path().join("m");
    std::fs::create_dir_all(&a_dir).unwrap();
    std::fs::create_dir_all(&m_dir).unwrap();
    let members: [(&str, &[u8]); 2] = [
        ("f.txt", b"hello world payload"),
        ("g.bin", b"GGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGGG"),
    ];
    for (name, body) in members {
        std::fs::write(a_dir.join(name), body).unwrap();
        std::fs::write(m_dir.join(name), body).unwrap();
        set_absolute_mtime(&a_dir.join(name), 1_600_000_000);
        set_absolute_mtime(&m_dir.join(name), 1_600_000_000);
    }

    let a_archive = a_dir.join("out.rar");
    assert!(
        std::process::Command::new(RAR_CLI)
            .args(["a", "-m0", "-idq"])
            .arg(&a_archive)
            .args(["f.txt", "g.bin"])
            .current_dir(&a_dir)
            .status()
            .unwrap()
            .success()
    );
    let m_archive = m_dir.join("out.rar");
    assert!(
        std::process::Command::new(RAR_CLI)
            .args(["m", "-m0", "-idq"])
            .arg(&m_archive)
            .args(["f.txt", "g.bin"])
            .current_dir(&m_dir)
            .status()
            .unwrap()
            .success()
    );

    assert_eq!(
        std::fs::read(&a_archive).unwrap(),
        std::fs::read(&m_archive).unwrap(),
        "`m` must create the same archive as `a`"
    );
}

/// `lb` prints a split member's name exactly once, on the first volume and on
/// each continuation volume — matching WinRAR 4.20/6.23/7.23 (both `Rar.exe`
/// and `UnRAR.exe`). The old PLAN note that `Rar.exe lb` skips a cross-volume
/// member did not hold for any of them.
#[test]
fn cli_bare_list_prints_split_member_on_every_volume() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("small.txt"), b"tiny").unwrap();
    std::fs::write(dir.path().join("big.bin"), vec![b'A'; 200_000]).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args([
            "a",
            "-m0",
            "-v64k",
            "-idq",
            "set.rar",
            "small.txt",
            "big.bin",
        ])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let list = |volume: &str| -> Vec<String> {
        let output = std::process::Command::new(RAR_CLI)
            .args(["lb", volume])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{volume}");
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect()
    };
    assert_eq!(
        list("set.part1.rar"),
        ["small.txt", "big.bin"],
        "the first volume lists every member, including the split one"
    );
    assert_eq!(
        list("set.part2.rar"),
        ["big.bin"],
        "a continuation volume lists the split member by name"
    );
}

/// Exit-code parity for the two ways a run can write nothing: an explicit
/// `-o-` and `-f`/`-u` narrowing the set down to nothing. Measured on 6.23
/// and 7.30: `Rar.exe x -o-`, `UnRAR.exe x -o-` and `x -f`/`x -u` all report
/// `No files to extract` (exit 10) once every selected member is skipped.
#[test]
fn cli_all_skipped_exit_codes_match_the_official_tools() {
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.txt"), b"new-a\n").unwrap();
    std::fs::write(src.join("b.txt"), b"new-b\n").unwrap();
    let archive = dir.path().join("code.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-ma5", "-m0", "-r", "-idq"])
        .arg(&archive)
        .arg("src")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "create the fixture archive");

    // `mode` is the timestamp shape copied into the destination before the
    // run: `older` leaves everything in place under -f/-u, `newer` makes the
    // destinations skip themselves.
    for (binary_index, binary) in [RAR_CLI, UNRAR_CLI].into_iter().enumerate() {
        for (mode, flags, expected) in [
            ("older", vec!["-o-", "-idq"], 10),
            ("older", vec!["-f", "-idq"], 0),
            ("older", vec!["-u", "-idq"], 0),
            ("newer", vec!["-o-", "-idq"], 10),
            ("newer", vec!["-f", "-idq"], 10),
            ("newer", vec!["-u", "-idq"], 10),
        ] {
            let out = dir.path().join(format!(
                "out-{binary_index}-{mode}-{}",
                flags[0].trim_start_matches('-')
            ));
            std::fs::create_dir_all(out.join("src")).unwrap();
            for name in ["a.txt", "b.txt"] {
                std::fs::write(out.join("src").join(name), b"local\n").unwrap();
            }
            // `older` predates the archive members (so `-f`/`-u` replace them
            // and something is written), `newer` postdates them (so every
            // destination skips itself and nothing is written).
            for name in ["a.txt", "b.txt"] {
                let path = out.join("src").join(name);
                if mode == "older" {
                    set_mtime_ago(&path, 86_400);
                } else {
                    let soon = std::time::SystemTime::now() + std::time::Duration::from_secs(600);
                    let since = soon
                        .duration_since(std::time::UNIX_EPOCH)
                        .expect("the host clock is after the epoch");
                    set_mtime(&path, since);
                }
            }
            let status = std::process::Command::new(binary)
                .arg("x")
                .args(&flags)
                .arg(&archive)
                .arg("--dest")
                .arg(&out)
                .current_dir(dir.path())
                .status()
                .unwrap();
            assert_eq!(
                status.code(),
                Some(expected),
                "{binary} {mode} {flags:?}: exit code parity with the official tools"
            );
        }
    }
}

/// WinRAR's inline command tokens and stdin mask lists: `rr<N>`, `s<module>`,
/// bare `-rv`, `-x@`, and a combined `-ts` spec must all be accepted rather
/// than rejected as unknown commands or values.
#[test]
fn inline_tokens_and_stdin_masks() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("keep.txt"), b"keep\n").unwrap();
    std::fs::write(dir.path().join("big.bin"), vec![3u8; 20_000]).unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };

    let status = run(&["a", "-y", "-idq", "p0.rar", "big.bin"]).status;
    assert!(status.success());
    // `rr5%`: strength embedded in the command token.
    let out = run(&["rr5%", "p0.rar"]);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Recovery record 5%"), "{stdout:?}");

    // `-x@`: masks come from stdin, one per line.
    let mut child = std::process::Command::new(RAR_CLI)
        .args(["a", "-y", "-idq", "-x@", "x.rar", "big.bin", "keep.txt"])
        .current_dir(dir.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child.stdin.take().unwrap().write_all(b"*.bin\n").unwrap();
    assert!(child.wait().unwrap().success());
    let listing = run(&["l", "x.rar"]);
    assert!(listing.status.success(), "{listing:?}");
    let listing = String::from_utf8_lossy(&listing.stdout);
    assert!(listing.contains("keep.txt"), "{listing:?}");
    assert!(!listing.contains("big.bin"), "{listing:?}");

    // `s<module>`: the module name is part of the command token.
    std::fs::write(dir.path().join("stub.sfx"), b"MZSTUB").unwrap();
    let out = run(&["sstub.sfx", "p0.rar"]);
    assert!(out.status.success(), "{out:?}");
    let sfx = dir
        .path()
        .join(format!("p0.{}", if cfg!(windows) { "exe" } else { "sfx" }));
    let bytes = std::fs::read(&sfx).unwrap();
    assert!(bytes.starts_with(b"MZSTUB"), "module not prepended");

    // Bare `-rv` asks for the 10% default while creating the volume set.
    let out = run(&["a", "-y", "-idq", "-m0", "-v8k", "-rv", "v.rar", "big.bin"]);
    assert!(out.status.success(), "{out:?}");
    let revs = std::fs::read_dir(dir.path())
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".rev")
        })
        .count();
    assert!(
        revs > 0,
        "bare -rv must create recovery volumes: {out:?} {:?}",
        std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<Vec<_>>()
    );

    // Combined `-ts` kinds: `m1c1p` parses instead of failing.
    let out = run(&["a", "-y", "-idq", "-tsm1c1p", "ts.rar", "keep.txt"]);
    assert!(out.status.success(), "{out:?}");
}

/// `-mes` skips encrypted members instead of failing. A mixed archive cannot
/// be produced through the CLI (the password is archive-wide), so this checks
/// the two observable ends: all-encrypted is "No files to extract" (10), and
/// an unencrypted archive is untouched.
#[test]
fn mes_skips_encrypted_members_on_extract_and_test() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("e.txt"), b"encrypted").unwrap();
    std::fs::write(dir.path().join("p.txt"), b"plain").unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&["a", "-y", "-idq", "-psecret", "enc.rar", "e.txt"]);
    assert!(out.status.success(), "{out:?}");
    let out = run(&["a", "-y", "-idq", "plain.rar", "p.txt"]);
    assert!(out.status.success(), "{out:?}");

    let out = run(&["x", "-mes", "-y", "enc.rar", "out/"]);
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("No files to extract"),
        "{out:?}"
    );
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("encrypted"),
        "{out:?}"
    );

    let out = run(&["t", "-mes", "-y", "enc.rar"]);
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("No files to extract"),
        "{out:?}"
    );

    // Without `-mes` the missing password stays fatal (exit 12).
    let out = run(&["x", "-y", "enc.rar", "out2/"]);
    assert_eq!(out.status.code(), Some(12), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("encrypted"),
        "{out:?}"
    );

    let out = run(&["x", "-mes", "-y", "plain.rar", "out3/"]);
    assert!(out.status.success(), "{out:?}");
    assert!(dir.path().join("out3/p.txt").is_file());
}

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

/// `-si` feeds the archive itself through stdin; the ARCHIVE argument is only
/// a label for messages.
#[test]
fn stdin_archive_extracts_and_tests() {
    use std::process::Stdio;

    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"alpha").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"beta").unwrap();
    let out = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-y", "-idq", "s.rar", "a.txt", "b.txt"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let bytes = std::fs::read(dir.path().join("s.rar")).unwrap();

    use std::io::Write;
    let piped = |program: &str, args: &[&str]| {
        let mut child = std::process::Command::new(program)
            .current_dir(dir.path())
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(&bytes).unwrap();
        child.wait_with_output().unwrap()
    };

    let out = piped(RAR_CLI, &["x", "-si", "-y", "dummy.rar", "from-stdin/"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        std::fs::read(dir.path().join("from-stdin").join("a.txt")).unwrap(),
        b"alpha"
    );
    assert_eq!(
        std::fs::read(dir.path().join("from-stdin").join("b.txt")).unwrap(),
        b"beta"
    );

    let out = piped(RAR_CLI, &["t", "-si", "-y", "dummy.rar"]);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Testing archive dummy.rar"), "{stdout}");
    assert!(stdout.contains("All OK"), "{stdout}");

    let out = piped(UNRAR_CLI, &["x", "-si", "-y", "dummy.rar", "unrar-src/"]);
    assert!(out.status.success(), "{out:?}");
    assert!(dir.path().join("unrar-src").join("b.txt").is_file());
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

#[test]
fn find_string_matches_winrar_output_shape() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"alpha\nMATCH one\nbeta\n").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"nothing here\n").unwrap();
    let archive = dir.path().join("f.rar");
    let run = |args: &[&str], stdin: Option<&[u8]>| {
        use std::io::Write;
        let mut command = std::process::Command::new(RAR_CLI);
        command.args(args).current_dir(dir.path());
        command
            .stdin(if stdin.is_some() {
                std::process::Stdio::piped()
            } else {
                std::process::Stdio::null()
            })
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command.spawn().unwrap();
        if let Some(bytes) = stdin {
            child.stdin.as_mut().unwrap().write_all(bytes).unwrap();
        }
        let output = child.wait_with_output().unwrap();
        (
            output.status,
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    let (status, _, err) = run(&["a", "-idq", "-m0", "f.rar", "a.txt", "b.txt"], None);
    assert!(status.success(), "{err}");
    let _ = &archive;

    let (status, out, _) = run(&["i=match", "f.rar"], None);
    assert!(status.success());
    assert!(out.contains("Found  f.rar / a.txt"), "{out:?}");
    assert!(!out.contains("b.txt"), "{out:?}");
    // Text context starts at the matched line, indented by two spaces.
    assert!(out.contains("  MATCH one beta"), "{out:?}");
    assert!(out.ends_with("Done\n"), "{out:?}");

    let (_, out, _) = run(&["ic=match", "f.rar"], None);
    assert!(!out.contains("Found"), "ic is case sensitive: {out:?}");
    let (_, out, _) = run(&["ic=MATCH", "f.rar"], None);
    assert!(out.contains("Found  f.rar / a.txt"), "{out:?}");

    let (_, out, _) = run(&["ih=4d41544348", "f.rar"], None);
    assert!(out.contains("Found  f.rar / a.txt"), "{out:?}");
    assert!(
        out.contains("4d-41-54-43-48"),
        "hex bytes dash-joined: {out:?}"
    );

    // Trailing member masks restrict the search.
    let (_, out, _) = run(&["i=match", "f.rar", "b.txt"], None);
    assert!(!out.contains("Found"), "{out:?}");

    // A bare `i` uses an empty needle and marks every member.
    let (_, out, _) = run(&["i", "f.rar"], None);
    assert!(out.contains("Found  f.rar / a.txt"), "{out:?}");
    assert!(out.contains("Found  f.rar / b.txt"), "{out:?}");

    // `-idq` silences the report but keeps exit 0.
    let (status, out, _) = run(&["i=match", "-idq", "f.rar"], None);
    assert!(status.success());
    assert!(out.is_empty(), "{out:?}");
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
fn charset_switch_decodes_lists_encodes_messages_and_comments() {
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
    let run_in = |args: &[&str], stdin: &[u8]| {
        use std::io::Write;
        let mut child = std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.as_mut().unwrap().write_all(stdin).unwrap();
        drop(child.stdin.take());
        child.wait_with_output().unwrap()
    };

    assert!(run(&["a", "-idq", "-y", "s.rar", "a.txt"]).status.success());

    // `-scul` reads `@` (stdin) as UTF-16LE even without a BOM.
    let mut list = Vec::new();
    for unit in "a.txt\r\n".encode_utf16() {
        list.extend_from_slice(&unit.to_le_bytes());
    }
    let out = run_in(&["l", "-scul", "s.rar", "@"], &list);
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("a.txt"),
        "{out:?}"
    );

    // `c -scuc`: the comment file is UTF-16LE with a BOM, like WinRAR.
    let mut bom = vec![0xFF, 0xFE];
    for unit in "hi\n".encode_utf16() {
        bom.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::write(dir.path().join("c.txt"), &bom).unwrap();
    let out = run(&["c", "-scuc", "-zc.txt", "s.rar"]);
    assert!(out.status.success(), "{out:?}");

    // `cw -scuc`: UTF-16LE with a BOM in the written file.
    let out = run(&["cw", "-scuc", "s.rar", "outu.txt"]);
    assert!(out.status.success(), "{out:?}");
    let written = std::fs::read(dir.path().join("outu.txt")).unwrap();
    assert_eq!(&written[..2], &[0xFF, 0xFE], "{written:?}");
    let text = String::from_utf16_lossy(
        &written[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect::<Vec<_>>(),
    );
    assert_eq!(text, "hi\n");

    // `lb -scur`: redirected messages become UTF-16LE without a BOM. The
    // object is Windows-only, so other hosts keep the native encoding.
    let out = run(&["lb", "-scur", "s.rar"]);
    assert!(out.status.success(), "{out:?}");
    if cfg!(windows) {
        assert_eq!(&out.stdout[..4], b"a\0.\0", "{:?}", out.stdout);
    } else {
        assert_eq!(out.stdout, b"a.txt\n", "{:?}", out.stdout);
    }

    // A bad or missing charset is rejected with exit 7.
    assert_eq!(run(&["l", "-scx", "s.rar"]).status.code(), Some(7));
    assert_eq!(run(&["l", "-sc", "s.rar"]).status.code(), Some(7));
}

#[test]
fn priority_switch_applies_and_rejects_out_of_range_values() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    let out = run(&["a", "-idq", "-y", "-ri1:10", "p.rar", "a.txt"]);
    assert!(out.status.success(), "{out:?}");
    let out = run(&["a", "-idq", "-y", "-ri16", "p.rar", "a.txt"]);
    assert_eq!(out.status.code(), Some(7), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("priority"));
    let out = run(&["a", "-idq", "-y", "-ri1:2000", "p.rar", "a.txt"]);
    assert_eq!(out.status.code(), Some(7), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("sleep"));
}

#[test]
fn pause_volumes_prompts_only_on_a_console_between_volumes() {
    let dir = make_temp_dir();
    let big = dir.path().join("big.bin");
    let mut bytes = Vec::with_capacity(200_000);
    for index in 0..200_000u32 {
        bytes.push((index.wrapping_mul(31) >> 3) as u8);
    }
    std::fs::write(&big, &bytes).unwrap();
    let run = |name: &str, force: bool, answers: &[u8]| {
        use std::io::Write;
        let mut cmd = std::process::Command::new(RAR_CLI);
        cmd.args(["a", "-y", "-vp", "-m0", "-v60k", name, "big.bin"])
            .current_dir(dir.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if force {
            cmd.env("RAR_RS_FORCE_PROMPT", "1");
        } else {
            cmd.env_remove("RAR_RS_FORCE_PROMPT");
        }
        let mut child = cmd.spawn().unwrap();
        child.stdin.as_mut().unwrap().write_all(answers).unwrap();
        drop(child.stdin.take());
        child.wait_with_output().unwrap()
    };

    // Piped stdin is not a console: volumes are created without a pause.
    let out = run("quiet.rar", false, b"\n\n\n\n\n");
    assert!(out.status.success(), "{out:?}");
    let volumes = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("quiet.part")
        })
        .count();
    assert!(volumes > 1, "expected a volume set");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("Create next volume? "), "{stdout}");

    // With the console prompt forced on, one prompt per volume after the first.
    let out = run("loud.rar", true, b"\n\n\n\n\n");
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout
            .matches("Create next volume? [Y]es, [N]o, [A]ll")
            .count(),
        volumes - 1
    );
}

#[test]
fn pause_volumes_answers_cancel_all_and_eof_like_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("big.bin"), vec![9u8; 200_000]).unwrap();
    let run = |name: &str, answers: &[u8], close_stdin: bool| {
        use std::io::Write;
        let mut cmd = std::process::Command::new(RAR_CLI);
        cmd.args(["a", "-y", "-vp", "-m0", "-v60k", name, "big.bin"])
            .current_dir(dir.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .env("RAR_RS_FORCE_PROMPT", "1");
        let mut child = cmd.spawn().unwrap();
        if !close_stdin {
            child.stdin.as_mut().unwrap().write_all(answers).unwrap();
        }
        drop(child.stdin.take());
        child.wait_with_output().unwrap()
    };

    let out = run("cancel.rar", b"n\n", false);
    assert_eq!(out.status.code(), Some(255), "{out:?}");

    let out = run("all.rar", b"a\n", false);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout.matches("Create next volume? ").count(),
        1,
        "{stdout}"
    );

    let out = run("eof.rar", b"", true);
    assert_eq!(out.status.code(), Some(12), "{out:?}");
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
fn existing_directory_without_separator_is_the_destination() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    std::fs::create_dir(dir.path().join("dest")).unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    assert!(run(&["a", "-idq", "-y", "d.rar", "a.txt"]).status.success());
    let out = run(&["x", "-idq", "-y", "d.rar", "dest"]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        dir.path().join("dest/a.txt").exists(),
        "extracted into dest"
    );
    // A name that is not on disk stays a member mask, and a miss is exit 10.
    let out = run(&["x", "-idq", "-y", "d.rar", "gone"]);
    assert_eq!(out.status.code(), Some(10), "{out:?}");
}

#[test]
fn details_line_reports_recovery_and_encrypted_headers() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"aaaa").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"bbbb").unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    let details = |args: &[&str]| {
        let out = run(args);
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .find(|line| line.starts_with("Details:"))
            .unwrap_or_default()
            .to_string()
    };
    assert!(
        run(&[
            "a", "-idq", "-y", "-rr5%", "-m3", "-s", "s.rar", "a.txt", "b.txt"
        ])
        .status
        .success()
    );
    assert_eq!(
        details(&["lt", "s.rar"]),
        "Details: RAR 5, solid, recovery record"
    );
    assert!(
        run(&["a", "-idq", "-y", "-hpw", "-rr5%", "e.rar", "a.txt"])
            .status
            .success()
    );
    assert_eq!(
        details(&["lt", "-pw", "e.rar"]),
        "Details: RAR 5, recovery record, encrypted headers"
    );
}

#[test]
fn update_of_a_missing_archive_creates_it_but_freshen_does_not() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"aaaa").unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    let out = run(&["u", "-idq", "-y", "-m0", "u.rar", "a.txt"]);
    assert!(out.status.success(), "{out:?}");
    assert!(dir.path().join("u.rar").exists());
    let listing = run(&["lt", "u.rar"]);
    assert!(String::from_utf8_lossy(&listing.stdout).contains("-m0"));

    let out = run(&["f", "-idq", "-y", "f.rar", "a.txt"]);
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    assert!(!dir.path().join("f.rar").exists(), "freshen writes nothing");
}

#[test]
fn missing_archive_edit_commands_use_winrar_exit_codes() {
    let dir = make_temp_dir();
    let code = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
            .status
            .code()
    };
    assert_eq!(
        code(&["d", "-idq", "gone.rar", "x"]),
        Some(6),
        "d: Program aborted"
    );
    assert_eq!(code(&["rn", "-idq", "gone.rar", "a", "b"]), Some(10), "rn");
    assert_eq!(code(&["ch", "-idq", "gone.rar"]), Some(10), "ch");
    assert_eq!(code(&["c", "-idq", "gone.rar"]), Some(10), "c");
    assert_eq!(code(&["cw", "-idq", "gone.rar"]), Some(10), "cw");
    assert_eq!(code(&["k", "-idq", "gone.rar"]), Some(10), "k");
    assert_eq!(code(&["r", "-idq", "gone.rar"]), Some(10), "r");
    assert_eq!(code(&["rc", "-idq", "gone.rar"]), Some(10), "rc");
    assert_eq!(code(&["rv", "-idq", "gone.rar"]), Some(10), "rv");

    let out = std::process::Command::new(RAR_CLI)
        .args(["rn", "-idq", "gone.rar", "a", "b"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Cannot open gone.rar"), "{stderr}");
}

#[test]
fn missing_volume_is_reported_on_test_and_extract() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("big.bin"), vec![0x5au8; 200_000]).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-m0", "-v60k", "mv.rar", "big.bin"])
        .status()
        .unwrap();
    assert!(status.success(), "create: {status:?}");
    let parts: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("mv.part")
        })
        .collect();
    assert!(parts.len() > 1, "expected volumes, got {parts:?}");
    std::fs::remove_file(dir.path().join("mv.part2.rar")).unwrap();

    for command in ["t", "x"] {
        let output = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args([command, "-idq", "-y", "mv.part1.rar", "out/"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(6), "{command}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("Cannot find volume mv.part2.rar"),
            "{command}: {stderr}"
        );
    }

    let listed = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["l", "-idq", "mv.part1.rar"])
        .status()
        .unwrap();
    assert!(listed.success(), "l must still list: {listed:?}");
}

#[test]
fn missing_legacy_volume_names_the_member_and_exits_6() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("big.bin"), vec![0x33u8; 120_000]).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-ma4", "-m0", "-v40k", "lv.rar", "big.bin"])
        .status()
        .unwrap();
    assert!(status.success(), "create: {status:?}");
    std::fs::remove_file(dir.path().join("lv.part2.rar")).unwrap();

    for command in ["t", "x"] {
        let output = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args([command, "-idq", "-y", "lv.part1.rar", "out/"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(6), "{command}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("Cannot find volume lv.part2.rar"),
            "{command}: {stderr}"
        );
        assert!(
            stderr.contains("big.bin              - checksum error"),
            "{command}: {stderr}"
        );
    }
}

#[test]
fn closing_the_stdout_pipe_ends_p_with_success() {
    use std::io::Read;

    let dir = make_temp_dir();
    std::fs::write(dir.path().join("big.bin"), vec![0x7eu8; 200_000]).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-m0", "pipe.rar", "big.bin"])
        .status()
        .unwrap();
    assert!(status.success(), "create: {status:?}");

    let mut child = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["p", "-idq", "pipe.rar"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut first = [0u8; 10];
    stdout.read_exact(&mut first).unwrap();
    drop(stdout); // closing the pipe is what `| head` does

    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(
        output.stderr.is_empty(),
        "broken pipe must stay quiet: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn keep_broken_installs_the_readable_prefix_of_a_truncated_member() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"hello").unwrap();
    std::fs::write(dir.path().join("b.bin"), vec![0x42u8; 5000]).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-m0", "kb.rar", "a.txt", "b.bin"])
        .status()
        .unwrap();
    assert!(status.success(), "create: {status:?}");
    let path = dir.path().join("kb.rar");
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.truncate(bytes.len() - 200);
    std::fs::write(&path, &bytes).unwrap();

    let kept = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["x", "-idq", "-y", "-kb", "kb.rar", "kept/"])
        .status()
        .unwrap();
    assert_eq!(kept.code(), Some(3), "-kb run: {kept:?}");
    assert_eq!(
        std::fs::metadata(dir.path().join("kept/a.txt"))
            .unwrap()
            .len(),
        5
    );
    let partial = std::fs::metadata(dir.path().join("kept/b.bin"))
        .expect("the prefix must be kept")
        .len();
    assert!(partial > 0 && partial < 5000, "prefix length {partial}");

    let dropped = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["x", "-idq", "-y", "kb.rar", "dropped/"])
        .status()
        .unwrap();
    assert_eq!(dropped.code(), Some(3), "plain run: {dropped:?}");
    assert!(!dir.path().join("dropped/b.bin").exists());
}

#[test]
fn missing_rar5_volume_names_the_member_like_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("big.bin"), vec![0x5au8; 60_000]).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-m0", "-v20k", "mv.rar", "big.bin"])
        .status()
        .unwrap();
    assert!(status.success(), "create: {status:?}");
    std::fs::remove_file(dir.path().join("mv.part2.rar")).unwrap();

    let output = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["t", "-idq", "mv.part1.rar"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(6), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
    assert!(
        stderr.contains("Cannot find volume")
            && stderr.contains("mv.part2.rar")
            && stderr.contains("big.bin")
            && stderr.contains("- checksum error"),
        "unexpected diagnostics: {stderr:?}"
    );
}

#[test]
fn printing_a_complete_volume_set_succeeds() {
    let dir = make_temp_dir();
    let payload: Vec<u8> = (0..50_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(dir.path().join("big.bin"), &payload).unwrap();
    for (name, format) in [("r5.rar", &[][..]), ("r4.rar", &["-ma4"][..])] {
        let status = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(["a", "-idq", "-m0", "-v20k"])
            .args(format)
            .args([name, "big.bin"])
            .status()
            .unwrap();
        assert!(status.success(), "create {name}: {status:?}");
        // A complete set also has no file after its last part; that must not be
        // mistaken for the missing volume the `p` report is about.
        let printed = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(["p", "-idq", &name.replace(".rar", ".part1.rar")])
            .output()
            .unwrap();
        assert_eq!(printed.status.code(), Some(0), "{name}: {printed:?}");
        assert_eq!(printed.stdout, payload, "{name}: payload mismatch");
        assert!(
            printed.stderr.is_empty(),
            "{name}: unexpected diagnostics {:?}",
            String::from_utf8_lossy(&printed.stderr)
        );
    }
}

#[test]
fn printed_missing_volume_reports_once_and_exits_6() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("big.bin"), vec![0x33u8; 60_000]).unwrap();
    for name in ["s1.rar", "s2.rar"] {
        let status = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(["a", "-idq", "-m0", "-v20k", name, "big.bin"])
            .status()
            .unwrap();
        assert!(status.success(), "create {name}: {status:?}");
        std::fs::remove_file(
            dir.path()
                .join(name.replace("s1", "s1.part2").replace("s2", "s2.part2")),
        )
        .unwrap();
    }

    let masked = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["t", "-idq", "*.part1.rar"])
        .output()
        .unwrap();
    assert_eq!(masked.status.code(), Some(6), "{masked:?}");
    let stderr = String::from_utf8_lossy(&masked.stderr);
    assert_eq!(
        stderr.matches("\r\n\r\n").count(),
        0,
        "one blank line only: {stderr:?}"
    );
    assert_eq!(
        stderr.matches("Cannot find volume").count(),
        2,
        "{stderr:?}"
    );

    let printed = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["p", "-idq", "s1.part1.rar"])
        .output()
        .unwrap();
    assert_eq!(printed.status.code(), Some(6), "{printed:?}");
    // Official `p` streams what the present volumes still hold and then reports
    // the missing part: the salvaged catalog publishes the truncated member
    // with the chunks of volume 1, so its payload belongs on stdout.
    assert!(
        !printed.stdout.is_empty() && printed.stdout.len() < 60_000,
        "expected the readable prefix, got {} bytes",
        printed.stdout.len()
    );
    assert!(
        printed.stdout.iter().all(|&byte| byte == 0x33),
        "prefix must be the member's stored bytes"
    );
    let stderr = String::from_utf8_lossy(&printed.stderr).replace("\r\n", "\n");
    assert!(
        stderr.contains("Cannot find volume") && stderr.contains("s1.part2.rar"),
        "{stderr:?}"
    );
    assert!(
        stderr.contains("big.bin              - checksum error"),
        "{stderr:?}"
    );
}

#[test]
fn wrong_password_names_each_member_like_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("e1.bin"), vec![1u8; 300]).unwrap();
    std::fs::write(dir.path().join("e2.bin"), vec![2u8; 300]).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args([
            "a", "-idq", "-pSecret", "-m0", "enc.rar", "e1.bin", "e2.bin",
        ])
        .status()
        .unwrap();
    assert!(status.success(), "create: {status:?}");

    for command in ["t", "x", "e"] {
        let output = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args([command, "-idq", "-pbad", "enc.rar"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(11), "{command}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
        assert!(
            stderr.contains("Incorrect password for e1.bin")
                && stderr.contains("Incorrect password for e2.bin"),
            "{command}: {stderr:?}"
        );
        assert!(!stderr.contains("checksum error"), "{command}: {stderr:?}");
    }

    let masked = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["x", "-idq", "-pbad", "enc.rar", "e2.bin"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&masked.stderr);
    assert!(
        stderr.contains("Incorrect password for e2.bin"),
        "{stderr:?}"
    );
    assert!(!stderr.contains("e1.bin"), "{stderr:?}");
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
fn unmatched_masks_report_no_files_without_an_error() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let make = |name: &str| {
        std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(["a", "-idq", "-m0", name, "a.txt"])
            .output()
            .unwrap()
    };
    assert!(make("m.rar").status.success());

    for command in ["t", "x"] {
        let out = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args([command, "m.rar", "nomatch"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(10), "{command}: {out:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("No files to extract"),
            "{command}: {stdout}"
        );
        assert!(out.stderr.is_empty(), "{command}: {out:?}");
    }

    // `p` is a payload command: an unmatched selector stays silent.
    let out = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["p", "m.rar", "nomatch"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
}

#[test]
fn repeated_volume_sizes_size_the_first_volumes_individually() {
    let dir = make_temp_dir();
    let mut data = vec![0u8; 60_000];
    let mut seed = 0x1234_5678u32;
    for byte in &mut data {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        *byte = (seed >> 16) as u8;
    }
    std::fs::write(dir.path().join("big.bin"), &data).unwrap();
    let output = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-m0", "-v5k", "-v10k", "sched.rar", "big.bin"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let mut volumes: Vec<(u32, u64)> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy().to_string();
            let number: u32 = name
                .strip_prefix("sched.part")?
                .strip_suffix(".rar")?
                .parse()
                .ok()?;
            Some((number, entry.metadata().unwrap().len()))
        })
        .collect();
    volumes.sort_unstable();
    assert!(volumes.len() >= 3, "{volumes:?}");
    assert!(
        volumes[0].1 <= 5 * 1024,
        "first volume takes the first -v: {volumes:?}"
    );
    assert!(
        volumes[1].1 > 5 * 1024 && volumes[1].1 <= 10 * 1024,
        "later volumes take the last -v: {volumes:?}"
    );
    assert!(
        volumes[2..].iter().all(|(_, len)| *len <= 10 * 1024),
        "{volumes:?}"
    );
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

#[test]
fn rar4_recovery_volumes_match_winrar_and_stay_editable() {
    // WinRAR 6.23, -ma4 -m0 -v100k -rr5% over 250000 bytes with a 7-character
    // member name: it keeps 18 spare bytes in every non-final volume (data
    // 96749 each) and pads those volumes to 102400, which used to make a later
    // `c`/`rn` trip over the zero tail as if it were a block header. The
    // member mtime is pinned to a whole second below, so the per-volume data
    // sizes do not depend on the filesystem's timestamp granularity.
    let dir = make_temp_dir();
    let data: Vec<u8> = (0..250_000u32)
        .map(|i| (i.wrapping_mul(31) >> 3) as u8)
        .collect();
    std::fs::write(dir.path().join("big.bin"), &data).unwrap();
    // Pin the member mtime to a whole second without a sub-second part. On a
    // sub-second clock the writer embeds an FHD_EXTTIME record into every
    // volume header, making the unpadded last volume a few bytes longer than
    // on filesystems that store only whole seconds (GNU/Hurd reports zero
    // nanoseconds). A whole-second mtime drops that record everywhere, so the
    // asserted sizes hold on any filesystem.
    set_mtime(
        &dir.path().join("big.bin"),
        std::time::Duration::from_secs(1_735_689_600),
    );
    let status = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args([
            "a", "-ma4", "-m0", "-v100k", "-rr5%", "-idq", "set.rar", "big.bin",
        ])
        .status()
        .unwrap();
    assert!(status.success());

    let base = dir.path().join("set.rar");
    let volumes = rar_rs::discover_volumes(&base);
    assert_eq!(volumes.len(), 3, "{volumes:?}");
    let lengths: Vec<u64> = volumes
        .iter()
        .map(|v| std::fs::metadata(v).unwrap().len())
        .collect();
    assert_eq!(lengths, vec![102_400, 102_400, 60_441]);
    let data_sizes: Vec<u32> = volumes
        .iter()
        .map(|v| {
            let bytes = std::fs::read(v).unwrap();
            u32::from_le_bytes(bytes[27..31].try_into().unwrap())
        })
        .collect();
    assert_eq!(data_sizes, vec![96_749, 96_749, 56_502]);

    // The padded tail must not look like a block header to the editor.
    let mut child = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .arg("c")
        .arg(&volumes[0])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    use std::io::Write;
    child.stdin.as_mut().unwrap().write_all(b"kept\n").unwrap();
    assert!(child.wait().unwrap().success(), "c over a padded -rr set");
    let mut reader = rar_rs::ArchiveReader::open(&volumes[0]).unwrap();
    assert_eq!(
        reader.comment().unwrap().as_deref(),
        Some(b"kept\n".as_slice())
    );
}

#[test]
fn rar4_exact_recovery_sectors_clamp_and_zero_disables() {
    // WinRAR 6.23: `-rr1000` over a 1 KB member stores only the prefix's three
    // sectors, and `-rr0` / `-rr0%` write no record at all.
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("tiny.bin"), vec![b'A'; 1000]).unwrap();
    // Whole-second mtime (same reason as the sibling recovery-volume parity
    // test above): the member header then carries no FHD_EXTTIME record on
    // any filesystem, keeping the exact sizes filesystem-independent.
    set_mtime(
        &dir.path().join("tiny.bin"),
        std::time::Duration::from_secs(1_735_689_600),
    );
    let create = |flag: &str| {
        let _ = std::fs::remove_file(dir.path().join("r.rar"));
        let status = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(["a", "-ma4", "-m0", "-idq", flag, "r.rar", "tiny.bin"])
            .status()
            .unwrap();
        assert!(status.success(), "{flag}");
        std::fs::metadata(dir.path().join("r.rar")).unwrap().len()
    };
    assert_eq!(create("-rr3"), 2663);
    assert_eq!(create("-rr1000"), 2663);
    assert_eq!(create("-rr0"), 1067);
    assert_eq!(create("-rr0%"), 1067);
}

#[test]
fn rar4_update_keeps_the_container_version() {
    // Replacing a member used to rebuild the archive from the first entry's
    // `unp_ver`, and a `-m0` member reads back as `unp_ver 20` even inside a
    // RAR 3+ container. The recreated archive then got RAR 2.0 window bits
    // (0x80 instead of 0x20), lost its extended-time area and skipped the
    // ENDARC block. WinRAR 6.23 keeps the container at v29.
    let dir = make_temp_dir();
    let member = dir.path().join("z.bin");
    std::fs::write(&member, [0u8; 5000]).unwrap();
    let run = |args: &[&str]| {
        let out = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    };
    run(&["a", "-idq", "-ma4", "-m0", "u.rar", "z.bin"]);
    std::fs::write(&member, [1u8; 5010]).unwrap();
    run(&["a", "-idq", "-ma4", "-m0", "u.rar", "z.bin"]);

    let bytes = std::fs::read(dir.path().join("u.rar")).unwrap();
    // Signature(7) + MAIN_HEAD(13) then the FILE_HEAD.
    let file_head = 20;
    assert_eq!(&bytes[file_head + 2..file_head + 3], &[0x74]);
    let flags = u16::from_le_bytes([bytes[file_head + 3], bytes[file_head + 4]]);
    assert_eq!(flags, 0x9020, "window bits and extended time must survive");
    assert_eq!(bytes[file_head + 24], 20, "STORE members stay unp_ver 20");
    let tail = &bytes[bytes.len() - 7..];
    assert_eq!(tail[2], 0x7b, "ENDARC block must be written: {tail:02x?}");
}

#[test]
fn update_keeps_a_rar4_archive_in_rar4() {
    // `u` deletes the changed member and, when it was the last one, recreates
    // the archive from the CLI's default `-ma`. Without a detected container
    // version that turned RAR 1.5-4 archives into RAR5.
    let dir = make_temp_dir();
    skip_on_coarse_mtimes(dir.path());
    let member = dir.path().join("y.bin");
    std::fs::write(&member, [0u8; 5000]).unwrap();
    let run = |args: &[&str]| {
        let out = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    };
    run(&["a", "-idq", "-ma4", "u.rar", "y.bin"]);
    std::fs::write(&member, [1u8; 5010]).unwrap();
    run(&["u", "-idq", "u.rar", "y.bin"]);

    let bytes = std::fs::read(dir.path().join("u.rar")).unwrap();
    assert_eq!(bytes[9], 0x73, "main header must stay RAR4");
    let tail = &bytes[bytes.len() - 7..];
    assert_eq!(tail[2], 0x7b, "ENDARC block must be written");
}

#[test]
fn update_keeps_a_volume_sets_shape_when_it_rebuilds() {
    let dir = make_temp_dir();
    skip_on_coarse_mtimes(dir.path());
    let data = vec![0u8; 150_000];
    std::fs::write(dir.path().join("big.bin"), &data).unwrap();
    let create = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-ma4", "-m0", "-v100k", "set.rar", "big.bin"])
        .output()
        .unwrap();
    assert!(create.status.success(), "{create:?}");
    // Touch the member so the update replaces it rather than skipping it.
    {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join("big.bin"))
            .unwrap()
            .write_all(b"z")
            .unwrap();
    }
    let update = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["u", "-idq", "-ma4", "-m0", "set.rar", "big.bin"])
        .output()
        .unwrap();
    assert!(update.status.success(), "{update:?}");
    assert!(dir.path().join("set.part1.rar").exists());
    assert!(
        dir.path().join("set.part2.rar").exists(),
        "a rebuilt set keeps enough volumes for its data"
    );
}

#[test]
fn update_rebuild_keeps_the_recovery_record() {
    for format in ["-ma4", "-ma5"] {
        let dir = make_temp_dir();
        skip_on_coarse_mtimes(dir.path());
        std::fs::write(dir.path().join("r.bin"), vec![7u8; 150_000]).unwrap();
        let created = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args([
                "a", "-idq", "-m0", "-v100k", "-rr5%", format, "v.rar", "r.bin",
            ])
            .output()
            .unwrap();
        assert!(created.status.success(), "{created:?}");
        {
            use std::io::Write;
            std::fs::OpenOptions::new()
                .append(true)
                .open(dir.path().join("r.bin"))
                .unwrap()
                .write_all(b"x")
                .unwrap();
        }
        let updated = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(["u", "-idq", "-m0", format, "v.rar", "r.bin"])
            .output()
            .unwrap();
        assert!(updated.status.success(), "{updated:?}");
        let mut first = rar_rs::ArchiveReader::open(dir.path().join("v.part1.rar")).unwrap();
        assert!(
            first.recovery_record().unwrap().is_some(),
            "{format}: rebuild dropped the record"
        );
        drop(first);
        if format == "-ma4" {
            assert!(
                !dir.path().join("v.part3.rar").exists(),
                "legacy rebuild should keep the two-volume layout"
            );
        }
    }
}

#[test]
fn rebuild_regenerates_the_recovery_volumes() {
    let dir = make_temp_dir();
    skip_on_coarse_mtimes(dir.path());
    std::fs::write(dir.path().join("r.bin"), vec![9u8; 250_000]).unwrap();
    let created = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-m0", "-v100k", "-rv10%", "v.rar", "r.bin"])
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");
    let rev = dir.path().join("v.part1.rev");
    assert!(rev.exists(), "need a recovery volume to carry over");
    {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join("r.bin"))
            .unwrap()
            .write_all(b"x")
            .unwrap();
    }
    let rebuilt = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["u", "-idq", "-m0", "v.rar", "r.bin"])
        .output()
        .unwrap();
    assert!(rebuilt.status.success(), "{rebuilt:?}");
    assert!(
        rev.exists(),
        "a rebuild retires the old .rev, so it has to write a new one"
    );
    assert!(std::fs::metadata(&rev).unwrap().len() > 0);
}

#[test]
fn update_with_nothing_to_do_warns_and_exits_10() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"same").unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    let created = run(&["a", "-idq", "-m0", "u.rar", "f.txt"]);
    assert!(created.status.success(), "{created:?}");

    let out = run(&["u", "-y", "u.rar", "f.txt"]);
    assert_eq!(out.status.code(), Some(10));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Updating archive u.rar"), "{stdout:?}");
    assert!(stdout.contains("WARNING: No files"), "{stdout:?}");
    assert!(
        out.stderr.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );

    let quiet = run(&["u", "-idq", "-y", "u.rar", "f.txt"]);
    assert_eq!(quiet.status.code(), Some(10));
    assert!(
        quiet.stdout.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&quiet.stdout)
    );
    assert!(quiet.stderr.is_empty());
}

#[test]
fn update_rebuild_records_each_volume_name_with_ams() {
    let dir = make_temp_dir();
    skip_on_coarse_mtimes(dir.path());
    std::fs::write(dir.path().join("r.bin"), vec![7u8; 250_000]).unwrap();
    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    let created = run(&["a", "-idq", "-m0", "-v100k", "-ams", "v.rar", "r.bin"]);
    assert!(created.status.success(), "{created:?}");
    {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join("r.bin"))
            .unwrap()
            .write_all(b"x")
            .unwrap();
    }
    let updated = run(&["u", "-idq", "-m0", "-ams", "v.rar", "r.bin"]);
    assert!(updated.status.success(), "{updated:?}");
    let mut part1 = rar_rs::ArchiveReader::open(dir.path().join("v.part1.rar")).unwrap();
    let mut part2 = rar_rs::ArchiveReader::open(dir.path().join("v.part2.rar")).unwrap();
    assert_eq!(
        part1
            .archive_origin()
            .unwrap()
            .map(|metadata| metadata.name),
        Some("v.rar".to_string())
    );
    assert_eq!(
        part2
            .archive_origin()
            .unwrap()
            .map(|metadata| metadata.name),
        Some("v.part2.rar".to_string())
    );
}

#[test]
fn update_rebuild_keeps_encryption_and_the_archive_comment() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("r.bin"), vec![5u8; 250_000]).unwrap();
    std::fs::write(dir.path().join("c.txt"), b"kept comment\n").unwrap();
    let created = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args([
            "a", "-idq", "-m0", "-v100k", "-hppw", "-zc.txt", "v.rar", "r.bin",
        ])
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");
    {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join("r.bin"))
            .unwrap()
            .write_all(b"x")
            .unwrap();
    }
    let updated = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["u", "-idq", "-m0", "-ppw", "v.rar", "r.bin"])
        .output()
        .unwrap();
    assert!(updated.status.success(), "{updated:?}");
    let mut reader = rar_rs::ArchiveReader::open_with(
        dir.path().join("v.part1.rar"),
        rar_rs::OpenOptions::new().password("pw"),
    )
    .unwrap();
    assert!(reader.headers_encrypted(), "rebuild cleared -hp");
    assert_eq!(
        reader.comment().unwrap().as_deref(),
        Some(b"kept comment\n".as_slice())
    );
}

#[test]
fn truncated_service_record_reports_like_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("r.bin"), vec![7u8; 200_000]).unwrap();
    let created = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-m0", "q.rar", "r.bin"])
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");

    // Cut the file inside the quick-open record's name, after the member
    // data and the end block.
    let mut bytes = std::fs::read(dir.path().join("q.rar")).unwrap();
    let qo = bytes
        .windows(2)
        .rposition(|window| window == b"QO")
        .expect("quick-open record");
    bytes.truncate(qo + 6);
    std::fs::write(dir.path().join("q.rar"), &bytes).unwrap();

    let run = |args: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(args)
            .output()
            .unwrap()
    };
    let notice = "Truncated at the service block: quick open information";

    let listed = run(&["l", "q.rar"]);
    assert_eq!(listed.status.code(), Some(1), "{listed:?}");
    assert!(
        String::from_utf8_lossy(&listed.stderr).contains(notice),
        "{listed:?}"
    );
    assert!(String::from_utf8_lossy(&listed.stdout).contains("r.bin"));

    let tested = run(&["t", "-y", "q.rar"]);
    assert_eq!(tested.status.code(), Some(1), "{tested:?}");
    assert!(
        String::from_utf8_lossy(&tested.stderr).contains(notice),
        "{tested:?}"
    );
    assert!(String::from_utf8_lossy(&tested.stdout).contains("Total errors: 1"));

    let extracted = run(&["x", "-y", "q.rar", "out"]);
    assert_eq!(extracted.status.code(), Some(1), "{extracted:?}");
    assert!(
        String::from_utf8_lossy(&extracted.stderr).contains(notice),
        "{extracted:?}"
    );
    assert!(!dir.path().join("out").join("r.bin").exists());
}

#[test]
fn ch_rr_on_a_rar5_set_grows_only_the_volume_it_was_given() {
    let dir = crate::support::make_temp_dir();
    let data = dir.path().join("big.bin");
    std::fs::write(&data, vec![7u8; 250_000]).unwrap();
    let archive = dir.path().join("q.rar");
    assert!(
        std::process::Command::new(crate::support::RAR_CLI)
            .current_dir(dir.path())
            .args(["a", "-idq", "-ma5", "-m0", "-v100k", "q.rar", "big.bin"])
            .status()
            .unwrap()
            .success()
    );
    let part1 = dir.path().join("q.part1.rar");
    let part2 = dir.path().join("q.part2.rar");
    let part3 = dir.path().join("q.part3.rar");
    let before = (
        std::fs::metadata(&part1).unwrap().len(),
        std::fs::metadata(&part2).unwrap().len(),
        std::fs::metadata(&part3).unwrap().len(),
    );
    assert!(
        std::process::Command::new(crate::support::RAR_CLI)
            .current_dir(dir.path())
            .args(["ch", "-rr5%", "q.part1.rar"])
            .status()
            .unwrap()
            .success()
    );
    let after = (
        std::fs::metadata(&part1).unwrap().len(),
        std::fs::metadata(&part2).unwrap().len(),
        std::fs::metadata(&part3).unwrap().len(),
    );
    assert!(after.0 > before.0, "part1 grew: {before:?} -> {after:?}");
    assert_eq!(after.1, before.1);
    assert_eq!(after.2, before.2);
    let out = std::process::Command::new(crate::support::RAR_CLI)
        .current_dir(dir.path())
        .args(["lt", "q.part1.rar"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("Details: RAR 5, recovery record, volume 1"),
        "{text}"
    );
    assert!(!archive.exists());
}

#[test]
fn ch_rr_on_a_rar4_set_grows_only_the_volume_it_was_given() {
    let dir = crate::support::make_temp_dir();
    let data = dir.path().join("big.bin");
    std::fs::write(&data, vec![9u8; 250_000]).unwrap();
    assert!(
        std::process::Command::new(crate::support::RAR_CLI)
            .current_dir(dir.path())
            .args(["a", "-idq", "-ma4", "-m0", "-v100k", "q.rar", "big.bin"])
            .status()
            .unwrap()
            .success()
    );
    let part1 = dir.path().join("q.part1.rar");
    let part2 = dir.path().join("q.part2.rar");
    let part3 = dir.path().join("q.part3.rar");
    let before = (
        std::fs::metadata(&part1).unwrap().len(),
        std::fs::metadata(&part2).unwrap().len(),
        std::fs::metadata(&part3).unwrap().len(),
    );
    assert!(
        std::process::Command::new(crate::support::RAR_CLI)
            .current_dir(dir.path())
            .args(["ch", "-rr5%", "q.part1.rar"])
            .status()
            .unwrap()
            .success()
    );
    let after = (
        std::fs::metadata(&part1).unwrap().len(),
        std::fs::metadata(&part2).unwrap().len(),
        std::fs::metadata(&part3).unwrap().len(),
    );
    assert!(after.0 > before.0, "part1 grew: {before:?} -> {after:?}");
    assert_eq!((after.1, after.2), (before.1, before.2));
    let out = std::process::Command::new(crate::support::RAR_CLI)
        .current_dir(dir.path())
        .args(["lt", "q.part1.rar"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("recovery record"), "{text}");
}

#[test]
fn ch_rr_on_a_header_encrypted_set_keeps_encryption() {
    let dir = crate::support::make_temp_dir();
    std::fs::write(dir.path().join("d.bin"), vec![3u8; 150_000]).unwrap();
    assert!(
        std::process::Command::new(crate::support::RAR_CLI)
            .current_dir(dir.path())
            .args([
                "a", "-idq", "-ma5", "-m0", "-v100k", "-hpw", "q.rar", "d.bin"
            ])
            .status()
            .unwrap()
            .success()
    );
    let size = |name: &str| std::fs::metadata(dir.path().join(name)).unwrap().len();
    let first_before = size("q.part1.rar");
    let second_before = size("q.part2.rar");
    assert!(
        std::process::Command::new(crate::support::RAR_CLI)
            .current_dir(dir.path())
            .args(["ch", "-rr5%", "-pw", "q.part1.rar"])
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(size("q.part2.rar"), second_before);
    assert!(
        size("q.part1.rar") > first_before,
        "only the opened volume grows: {} -> {}",
        first_before,
        size("q.part1.rar")
    );
    let out = std::process::Command::new(crate::support::RAR_CLI)
        .current_dir(dir.path())
        .args(["lt", "-pw", "q.part1.rar"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("recovery record"), "{text}");
    assert!(text.contains("encrypted headers"), "{text}");
}

#[test]
fn ch_rr_on_an_sfx_set_keeps_the_stub_and_the_data() {
    let dir = crate::support::make_temp_dir();
    let data: Vec<u8> = (0..250_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(dir.path().join("d.bin"), &data).unwrap();
    assert!(
        std::process::Command::new(crate::support::RAR_CLI)
            .current_dir(dir.path())
            .args([
                "a", "-idq", "-ma5", "-m0", "-sfx", "-v100k", "q.rar", "d.bin"
            ])
            // The debug ELF is tens of MiB, so use the same small release
            // stub the other SFX tests do.
            .env("RAR_SFX_STUB", sfx_stub())
            .status()
            .unwrap()
            .success()
    );
    let stub = dir.path().join(format!("q.part1.{}", sfx_ext()));
    let before = std::fs::read(&stub).unwrap();
    let payload = rar_rs::sfx_offset_of(&before).expect("the SFX payload offset");
    assert!(
        std::process::Command::new(crate::support::RAR_CLI)
            .current_dir(dir.path())
            .args(["ch", "-rr5%"])
            .arg(&stub)
            .status()
            .unwrap()
            .success()
    );
    let after = std::fs::read(&stub).unwrap();
    assert!(after.len() > before.len());
    assert_eq!(&after[..payload], &before[..payload], "stub kept");
    let listing = std::process::Command::new(crate::support::RAR_CLI)
        .current_dir(dir.path())
        .args(["lt"])
        .arg(&stub)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&listing.stdout);
    assert!(text.contains("recovery record"), "{text}");
    let out = dir.path().join("out");
    assert!(
        std::process::Command::new(crate::support::RAR_CLI)
            .current_dir(dir.path())
            .args(["x", "-idq", "-y"])
            .arg(&stub)
            .arg("out/")
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(std::fs::read(out.join("d.bin")).unwrap(), data);
}

#[test]
fn quick_open_combines_with_header_encryption() {
    let dir = crate::support::make_temp_dir();
    std::fs::write(dir.path().join("a.bin"), vec![7u8; 200_000]).unwrap();
    std::fs::write(dir.path().join("b.bin"), b"small").unwrap();
    let out = std::process::Command::new(crate::support::RAR_CLI)
        .current_dir(dir.path())
        .args([
            "a", "-idq", "-ma5", "-m0", "-qo", "-hpw", "q.rar", "a.bin", "b.bin",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let list = std::process::Command::new(crate::support::RAR_CLI)
        .current_dir(dir.path())
        .args(["lb", "-pw", "q.rar"])
        .output()
        .unwrap();
    assert!(list.status.success(), "{list:?}");
    let names = String::from_utf8_lossy(&list.stdout);
    assert!(
        names.contains("a.bin") && names.contains("b.bin"),
        "{names}"
    );

    let extract = std::process::Command::new(crate::support::RAR_CLI)
        .current_dir(dir.path())
        .args(["x", "-idq", "-pw", "-y", "q.rar", "out/"])
        .output()
        .unwrap();
    assert!(extract.status.success(), "{extract:?}");
    assert_eq!(
        std::fs::read(dir.path().join("out").join("a.bin")).unwrap(),
        vec![7u8; 200_000]
    );
    // The record's header and data are under the archive key, so nothing of
    // the member list leaks into the clear.
    let bytes = std::fs::read(dir.path().join("q.rar")).unwrap();
    assert!(!bytes.windows(5).any(|w| w == b"a.bin"), "names leaked");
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

#[test]
fn listing_an_incomplete_rar4_set_lists_what_the_volumes_carry() {
    let dir = make_temp_dir();
    let payload: Vec<u8> = (0..300_000u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
        .collect();
    std::fs::write(dir.path().join("big.bin"), &payload).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-m0", "-ma4", "-v100k", "vol.rar", "big.bin"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let parts: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|entry| {
            entry
                .ok()
                .map(|e| e.file_name().to_string_lossy().into_owned())
        })
        .filter(|name| name.starts_with("vol.part"))
        .collect();
    assert!(parts.len() > 1, "{parts:?}");
    std::fs::remove_file(dir.path().join("vol.part2.rar")).unwrap();

    let output = std::process::Command::new(RAR_CLI)
        .args(["l", "vol.part1.rar"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    // Official 7.23 lists the member from its header and exits 0; we used to
    // print `ERROR: RAR format error: RAR4: split member …` and nothing else.
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
    let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
    assert!(stdout.contains("big.bin"), "{stdout:?}");
    assert!(!stderr.contains("split member"), "{stderr:?}");

    let tested = std::process::Command::new(RAR_CLI)
        .args(["t", "vol.part1.rar"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(tested.status.code(), Some(6), "{tested:?}");

    // `p` streams the bytes the present volumes carry and then reports the
    // missing part, like official: the truncated member used to die in the
    // STORE size check with exit 2 and not a single byte on stdout.
    let printed = std::process::Command::new(RAR_CLI)
        .args(["p", "vol.part1.rar"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(printed.status.code(), Some(6), "{printed:?}");
    assert!(
        printed.stdout.len() > 100_000,
        "printed {} bytes",
        printed.stdout.len()
    );
    let stderr = String::from_utf8_lossy(&printed.stderr).replace("\r\n", "\n");
    assert!(stderr.contains("Cannot find volume"), "{stderr:?}");
    assert!(stderr.contains("- checksum error"), "{stderr:?}");
}

/// Listing a volume set that lost an earlier part, using a volume after the
/// hole, scans the present suffix starting at the named file (official lists
/// that volume's own members, not the first volume's). Covers current RAR5,
/// RAR4 with both volume naming styles, and RAR 1.3/1.4.
#[test]
fn listing_a_volume_after_a_hole_lists_that_volumes_members() {
    struct Case {
        label: &'static str,
        flags: &'static [&'static str],
        first: &'static str,
        hole: &'static str,
        after: &'static str,
        tail: &'static str,
        details_first: &'static str,
        details_after: &'static str,
        details_tail: &'static str,
    }
    let cases = [
        Case {
            label: "rar5",
            flags: &[],
            first: "set.part1.rar",
            hole: "set.part2.rar",
            after: "set.part3.rar",
            tail: "set.part4.rar",
            details_first: "Details: RAR 5, volume 1",
            details_after: "Details: RAR 5, volume 3",
            details_tail: "Details: RAR 5, volume 4",
        },
        Case {
            label: "rar4",
            flags: &["-ma4"],
            first: "set.part1.rar",
            hole: "set.part2.rar",
            after: "set.part3.rar",
            tail: "set.part4.rar",
            details_first: "Details: RAR 4, volume",
            details_after: "Details: RAR 4, volume",
            details_tail: "Details: RAR 4, volume",
        },
        Case {
            label: "rar4-old",
            flags: &["-ma4", "-vn"],
            first: "set.rar",
            hole: "set.r00",
            after: "set.r01",
            tail: "set.r02",
            details_first: "Details: RAR 4, volume",
            details_after: "Details: RAR 4, volume",
            details_tail: "Details: RAR 4, volume",
        },
        Case {
            label: "rar13",
            flags: &["-ma13"],
            first: "set.rar",
            hole: "set.r00",
            after: "set.r01",
            tail: "set.r02",
            details_first: "Details: RAR 1.4, volume",
            details_after: "Details: RAR 1.4, volume",
            details_tail: "Details: RAR 1.4, volume",
        },
    ];
    for Case {
        label,
        flags,
        first,
        hole,
        after,
        tail,
        details_first,
        details_after,
        details_tail,
    } in cases
    {
        let dir = make_temp_dir();
        for name in ["f1.bin", "f2.bin", "f3.bin", "f4.bin", "f5.bin"] {
            let data: Vec<u8> = (0..15_000u32)
                .map(|i| (i.wrapping_mul(37).wrapping_add(name.len() as u32)) as u8)
                .collect();
            std::fs::write(dir.path().join(name), data).unwrap();
        }
        let archive = dir.path().join("set.rar");
        let mut command = std::process::Command::new(RAR_CLI);
        command.args(["a", "-idq", "-m0", "-v20k"]);
        command.args(flags);
        command
            .arg(&archive)
            .args(["f1.bin", "f2.bin", "f3.bin", "f4.bin", "f5.bin"]);
        assert!(
            command.current_dir(dir.path()).status().unwrap().success(),
            "{label}: create"
        );
        std::fs::remove_file(dir.path().join(hole)).unwrap();

        let run = |args: &[&str]| {
            std::process::Command::new(RAR_CLI)
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap()
        };
        let bare_names = |output: &std::process::Output| -> Vec<String> {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(|line| line.trim().replace('\\', "/"))
                .filter(|line| !line.is_empty())
                .collect()
        };

        // The first volume still shows the members that begin there; the one
        // continuing into the missing part carries the `-->` marker.
        let first_list = run(&["l", first]);
        assert_eq!(first_list.status.code(), Some(0), "{label}: {first_list:?}");
        let first_stdout = String::from_utf8_lossy(&first_list.stdout);
        assert!(
            first_stdout.contains(details_first),
            "{label}: {first_stdout}"
        );
        assert!(
            first_stdout.contains("f1.bin")
                && first_stdout.contains("f2.bin")
                && !first_stdout.contains("f3.bin"),
            "{label}: {first_stdout}"
        );
        let first_verbose = run(&["v", first]);
        assert_eq!(
            first_verbose.status.code(),
            Some(0),
            "{label}: {first_verbose:?}"
        );
        let first_verbose_stdout = String::from_utf8_lossy(&first_verbose.stdout);
        assert!(
            first_verbose_stdout
                .lines()
                .any(|line| line.contains("f2.bin") && line.contains("-->")),
            "{label}: {first_verbose_stdout}"
        );
        // Testing the first volume must still report the missing next part
        // and exit 6 (the salvage catalog is for listing/printing only).
        let first_test = run(&["t", first]);
        assert_eq!(first_test.status.code(), Some(6), "{label}: {first_test:?}");
        let first_test_stderr = String::from_utf8_lossy(&first_test.stderr);
        assert!(
            first_test_stderr.contains("Cannot find volume") && first_test_stderr.contains(hole),
            "{label}: {first_test_stderr}"
        );

        let bare = run(&["lb", after]);
        assert_eq!(bare.status.code(), Some(0), "{label}: {bare:?}");
        assert!(bare.stderr.is_empty(), "{label}: {bare:?}");
        assert_eq!(bare_names(&bare), ["f3.bin", "f4.bin", "f5.bin"], "{label}");

        let listed = run(&["l", after]);
        assert_eq!(listed.status.code(), Some(0), "{label}: {listed:?}");
        assert!(listed.stderr.is_empty(), "{label}: {listed:?}");
        let stdout = String::from_utf8_lossy(&listed.stdout);
        assert!(
            stdout.contains("f3.bin")
                && stdout.contains("f4.bin")
                && stdout.contains("f5.bin")
                && stdout.contains(details_after),
            "{label}: {stdout}"
        );
        assert!(
            !stdout.contains("f1.bin") && !stdout.contains("f2.bin"),
            "{label}: {stdout}"
        );
        if label == "rar13" {
            // RAR 1.3/1.4 labels the header as a volume but leaves the
            // totals row's volume cell empty, unlike RAR 1.5–4.x.
            assert!(!stdout.contains("volume 3"), "{label}: {stdout}");
        } else {
            assert!(stdout.contains("volume 3"), "{label}: {stdout}");
        }

        // Verbose listing: the leading orphan `<--`, the whole middle member
        // `100%`, and the trailing fragment `-->`.
        let verbose = run(&["v", after]);
        assert_eq!(verbose.status.code(), Some(0), "{label}: {verbose:?}");
        let verbose_stdout = String::from_utf8_lossy(&verbose.stdout);
        assert!(
            verbose_stdout
                .lines()
                .any(|line| line.contains("f3.bin") && line.contains("<--")),
            "{label}: {verbose_stdout}"
        );
        assert!(
            verbose_stdout
                .lines()
                .any(|line| line.contains("f4.bin") && line.contains("100%")),
            "{label}: {verbose_stdout}"
        );
        assert!(
            verbose_stdout
                .lines()
                .any(|line| line.contains("f5.bin") && line.contains("-->")),
            "{label}: {verbose_stdout}"
        );

        let tail_bare = run(&["lb", tail]);
        assert_eq!(tail_bare.status.code(), Some(0), "{label}: {tail_bare:?}");
        assert_eq!(bare_names(&tail_bare), ["f5.bin"], "{label}");

        let tail_list = run(&["l", tail]);
        assert_eq!(tail_list.status.code(), Some(0), "{label}: {tail_list:?}");
        let tail_stdout = String::from_utf8_lossy(&tail_list.stdout);
        assert!(
            tail_stdout.contains("f5.bin")
                && !tail_stdout.contains("f1.bin")
                && tail_stdout.contains(details_tail),
            "{label}: {tail_stdout}"
        );
        // RAR 1.3/1.4 has no host marker and always prints DOS flags; newer
        // containers print Unix modes when the writer stamped a Unix host.
        let file_attrs = if label == "rar13" || cfg!(windows) {
            "..A...."
        } else {
            "-rw-r--r--"
        };
        assert!(
            tail_stdout.lines().any(|line| line.contains(file_attrs)),
            "{label}: {tail_stdout}"
        );
        if label == "rar13" {
            assert!(!tail_stdout.contains("volume 4"), "{label}: {tail_stdout}");
        } else {
            assert!(tail_stdout.contains("volume 4"), "{label}: {tail_stdout}");
        }

        let tail_verbose = run(&["v", tail]);
        assert_eq!(
            tail_verbose.status.code(),
            Some(0),
            "{label}: {tail_verbose:?}"
        );
        let tail_verbose_stdout = String::from_utf8_lossy(&tail_verbose.stdout);
        assert!(
            tail_verbose_stdout
                .lines()
                .any(|line| line.contains("f5.bin") && line.contains("<--")),
            "{label}: {tail_verbose_stdout}"
        );
    }
}

/// Collecting sources moves a duplicate to its latest position, not just
/// dropping the repeat. The shared collector feeds `a`, `u`, and `f`; these
/// CLI checks lock the observable archive order for all three (`u` adds new
/// files, `f` rejects the in-place path on a RAR4 archive and appends).
#[test]
fn duplicate_explicit_and_directory_member_keeps_the_last_position() {
    let run = |dir: &std::path::Path, args: &[&str]| -> std::process::Output {
        std::process::Command::new(RAR_CLI)
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap()
    };
    let names = |output: &std::process::Output| -> Vec<String> {
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(|line| line.trim().replace('\\', "/"))
            .filter(|line| !line.is_empty())
            .collect()
    };

    // `a`
    let dir = make_temp_dir();
    std::fs::create_dir_all(dir.path().join("d")).unwrap();
    std::fs::write(dir.path().join("b.txt"), b"b").unwrap();
    std::fs::write(dir.path().join("d/f.txt"), b"f").unwrap();
    std::fs::write(dir.path().join("d/g.txt"), b"g").unwrap();
    let created = run(
        dir.path(),
        &[
            "a", "-idq", "-m0", "-ds", "dup.rar", "d/f.txt", "b.txt", "d",
        ],
    );
    assert!(created.status.success(), "{created:?}");
    let listed = run(dir.path(), &["lb", "dup.rar"]);
    assert_eq!(listed.status.code(), Some(0), "{listed:?}");
    assert_eq!(names(&listed), ["b.txt", "d/f.txt", "d/g.txt", "d"]);

    // `u` (fresh members appended to an existing archive)
    let dir = make_temp_dir();
    std::fs::create_dir_all(dir.path().join("d")).unwrap();
    std::fs::write(dir.path().join("old.txt"), b"old").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"b").unwrap();
    std::fs::write(dir.path().join("d/f.txt"), b"f").unwrap();
    std::fs::write(dir.path().join("d/g.txt"), b"g").unwrap();
    let created = run(dir.path(), &["a", "-idq", "-m0", "upd.rar", "old.txt"]);
    assert!(created.status.success(), "{created:?}");
    let updated = run(
        dir.path(),
        &[
            "u", "-idq", "-m0", "-ds", "upd.rar", "d/f.txt", "b.txt", "d",
        ],
    );
    assert!(updated.status.success(), "{updated:?}");
    let listed = run(dir.path(), &["lb", "upd.rar"]);
    assert_eq!(listed.status.code(), Some(0), "{listed:?}");
    assert_eq!(
        names(&listed),
        ["old.txt", "b.txt", "d/f.txt", "d/g.txt", "d"]
    );

    // `f` on a RAR4 archive: the replacement falls back to delete + append,
    // so the collected order is what ends up in the archive.
    let dir = make_temp_dir();
    std::fs::create_dir_all(dir.path().join("d")).unwrap();
    for name in ["b.txt", "d/f.txt", "d/g.txt"] {
        std::fs::write(dir.path().join(name), b"old").unwrap();
    }
    let created = run(
        dir.path(),
        &[
            "a", "-idq", "-ma4", "-m0", "-ds", "fres.rar", "b.txt", "d/f.txt", "d/g.txt",
        ],
    );
    assert!(created.status.success(), "{created:?}");
    let base = std::time::SystemTime::now();
    for (index, name) in ["b.txt", "d/f.txt", "d/g.txt"].into_iter().enumerate() {
        let path = dir.path().join(name);
        std::fs::write(&path, format!("new {index}")).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(base + std::time::Duration::from_secs(60 * (index as u64 + 2)))
            .unwrap();
    }
    let freshened = run(
        dir.path(),
        &[
            "f", "-idq", "-ma4", "-m0", "-ds", "fres.rar", "d/f.txt", "b.txt", "d",
        ],
    );
    assert!(freshened.status.success(), "{freshened:?}");
    let listed = run(dir.path(), &["lb", "fres.rar"]);
    assert_eq!(listed.status.code(), Some(0), "{listed:?}");
    assert_eq!(names(&listed), ["b.txt", "d/f.txt", "d/g.txt"]);
}

/// An archive cut inside a member still lists the members before the cut, but
/// official `l` warns and exits 1 instead of reporting success — the listing
/// is a prefix, not the archive. The notice goes to stderr, once for RAR4 and
/// twice for RAR5 (scan and final pass each report it), with no trailing
/// newline on the last copy.
#[test]
fn listing_a_truncated_archive_warns_instead_of_reporting_success() {
    for (label, extra) in [("rar5", None), ("rar4", Some("-ma4"))] {
        let dir = make_temp_dir();
        let data: Vec<u8> = (0..300_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        std::fs::write(dir.path().join("big.bin"), &data).unwrap();
        let archive = dir.path().join("t.rar");
        let mut command = std::process::Command::new(RAR_CLI);
        command.args(["a", "-idq", "-m0"]);
        if let Some(extra) = extra {
            command.arg(extra);
        }
        let status = command
            .arg(&archive)
            .arg("big.bin")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{label}: create");
        let full = std::fs::read(&archive).unwrap();
        std::fs::write(&archive, &full[..full.len() - 50_000]).unwrap();

        let out = std::process::Command::new(RAR_CLI)
            .arg("l")
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            out.status.code(),
            Some(1),
            "{label}: stdout={stdout} stderr={stderr}"
        );
        assert!(
            stdout.contains("big.bin"),
            "{label}: members before the cut still list: {stdout}"
        );
        assert!(
            stderr.contains("Unexpected end of archive"),
            "{label}: {stderr}"
        );
    }
}

/// A RAR 1.5/2.x archive has no ENDARC block at all, and a RAR 3.x/4.x
/// archive whose ENDARC was cut off ends exactly on a block boundary. Neither
/// is a truncated stream: official `l`/`t` stay silent and exit 0, so warning
/// here would flag every archive our own `-ma15`/`-ma2` writers produce.
#[test]
fn listing_an_archive_that_ends_on_a_block_boundary_is_not_truncated() {
    for label in ["ma15", "ma2", "ma4_no_endarc"] {
        let dir = make_temp_dir();
        std::fs::write(dir.path().join("a.txt"), b"alpha\n".repeat(200)).unwrap();
        let archive = dir.path().join("legacy.rar");
        let switch = if label == "ma4_no_endarc" {
            "-ma4"
        } else if label == "ma15" {
            "-ma15"
        } else {
            "-ma2"
        };
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", "-idq", "-m0", switch])
            .arg(&archive)
            .arg("a.txt")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{label}: create");
        if label == "ma4_no_endarc" {
            let full = std::fs::read(&archive).unwrap();
            assert_eq!(
                &full[full.len() - 7..],
                &[0xc4, 0x3d, 0x7b, 0x00, 0x40, 0x07, 0x00]
            );
            std::fs::write(&archive, &full[..full.len() - 7]).unwrap();
        } else {
            // Our writers omit ENDARC below RAR 3.0; the premise must hold.
            let full = std::fs::read(&archive).unwrap();
            assert_ne!(
                &full[full.len() - 7..],
                &[0xc4, 0x3d, 0x7b, 0x00, 0x40, 0x07, 0x00]
            );
        }

        for command in ["l", "t"] {
            let out = std::process::Command::new(RAR_CLI)
                .arg(command)
                .arg(&archive)
                .current_dir(dir.path())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(
                out.status.code(),
                Some(0),
                "{label}: {command} stdout={stdout} stderr={stderr}"
            );
            assert!(
                !stderr.contains("Unexpected end of archive"),
                "{label}: {command} must not warn: {stderr}"
            );
        }
    }
}

/// `d` on a truncated archive rewrites it into a valid file — here deleting
/// the only member erases the archive — but official still reports that the
/// input was cut and exits 1, and a script must not read that as success.
#[test]
fn deleting_from_a_truncated_archive_warns_and_repairs_it() {
    let dir = make_temp_dir();
    let data: Vec<u8> = (0..300_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    std::fs::write(dir.path().join("big.bin"), &data).unwrap();
    let archive = dir.path().join("t.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-m0"])
        .arg(&archive)
        .arg("big.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let full = std::fs::read(&archive).unwrap();
    std::fs::write(&archive, &full[..full.len() - 50_000]).unwrap();

    let out = std::process::Command::new(RAR_CLI)
        .args(["d", "-y"])
        .arg(&archive)
        .arg("big.bin")
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("Unexpected end of archive"), "{stderr}");
    assert!(
        !archive.exists(),
        "deleting the last member erases the archive"
    );
}

/// A solid member whose compressed data runs past the end of a single-volume
/// file leaves the member pending, exactly like a volume set that lost its
/// next part — but the file itself is truncated, so `l` must warn (official
/// answers 1 here, while a set that lost a part still lists and exits 0).
#[test]
fn listing_a_truncated_solid_archive_warns() {
    let dir = make_temp_dir();
    let data: Vec<u8> = (0..300_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    std::fs::write(dir.path().join("big.bin"), &data).unwrap();
    let archive = dir.path().join("t.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-s", "-m3"])
        .arg(&archive)
        .arg("big.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let full = std::fs::read(&archive).unwrap();
    // The solid stream is tiny, so cut a fraction rather than a byte count.
    std::fs::write(&archive, &full[..full.len() / 2]).unwrap();

    let out = std::process::Command::new(RAR_CLI)
        .arg("l")
        .arg(&archive)
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("Unexpected end of archive"), "{stderr}");
}

/// Flipping a bit inside the end-of-archive block's CRC turns the file into a
/// corrupt archive; both formats report it (exit 3) instead of listing it as
/// if nothing had happened.
#[test]
fn listing_reports_a_corrupt_end_block() {
    // Small members on purpose: a corrupt end block is caught by the
    // tolerant rescan, while a large stored payload makes the rescan land
    // in member data and report the archive as cut instead (`Unexpected end
    // of archive`, still a non-zero exit). Both are diagnostics; this test
    // pins the end-block one.
    for (label, format) in [("rar5", None), ("rar4", Some("-ma4"))] {
        let dir = make_temp_dir();
        std::fs::write(dir.path().join("a.txt"), b"alpha\n".repeat(200)).unwrap();
        std::fs::write(dir.path().join("b.txt"), b"beta\n".repeat(200)).unwrap();
        let archive = dir.path().join(format!("{label}.rar"));
        let mut cmd = std::process::Command::new(RAR_CLI);
        cmd.args(["a", "-idq", "-m3"]);
        if let Some(format) = format {
            cmd.arg(format);
        }
        let status = cmd
            .arg(&archive)
            .arg("a.txt")
            .arg("b.txt")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{label}");

        let mut blob = std::fs::read(&archive).unwrap();
        // Both end blocks are CRC + type + flags (+ size for RAR4) = 7 bytes,
        // so byte `len - 6` sits inside the stored checksum.
        let len = blob.len();
        blob[len - 6] ^= 0xFF;
        std::fs::write(&archive, &blob).unwrap();

        let out = std::process::Command::new(RAR_CLI)
            .arg("l")
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "{label}: {stderr}");
        if format.is_none() {
            assert!(
                stderr.contains("Corrupt header is found"),
                "{label}: {stderr}"
            );
        } else {
            assert!(
                stderr.is_empty(),
                "{label}: official is silent here: {stderr}"
            );
        }
    }
}

/// A RAR4 archive whose trailing partial block header (e.g. a cut ENDARC
/// header, 1..6 remaining bytes) cannot be parsed is a corrupt header:
/// official prints `Corrupt header is found`, still lists/extracts the
/// complete members and exits 3 (with one `t` error), not the
/// `Unexpected end of archive` warning of a mid-payload cut.
#[test]
fn rar4_partial_trailing_header_is_reported_as_corrupt_header() {
    let dir = make_temp_dir();
    let data: Vec<u8> = (0..100u32).map(|i| (i * 7 + 3) as u8).collect();
    std::fs::write(dir.path().join("big.bin"), &data).unwrap();
    let archive = dir.path().join("t.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-m0", "-ma4"])
        .arg(&archive)
        .arg("big.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let full = std::fs::read(&archive).unwrap();
    assert_eq!(&full[full.len() - 1..], &[0]);

    for cut in 1..=6usize {
        std::fs::write(&archive, &full[..full.len() - cut]).unwrap();
        let out = std::process::Command::new(RAR_CLI)
            .arg("l")
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "cut {cut}: {stderr}");
        assert!(
            stderr.contains("Corrupt header is found"),
            "cut {cut}: {stderr}"
        );
        assert!(
            !stderr.contains("Unexpected end of archive"),
            "cut {cut}: {stderr}"
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("big.bin"));
    }

    // The four-byte cut keeps the complete member testable and extractable.
    std::fs::write(&archive, &full[..full.len() - 4]).unwrap();
    let tested = std::process::Command::new(RAR_CLI)
        .arg("t")
        .arg(&archive)
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(tested.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&tested.stderr).contains("Corrupt header is found"));
    assert!(String::from_utf8_lossy(&tested.stdout).contains("Total errors: 1"));

    let dest = dir.path().join("out");
    std::fs::create_dir(&dest).unwrap();
    let extracted = std::process::Command::new(RAR_CLI)
        .args(["x", "-idq"])
        .arg(&archive)
        .current_dir(&dest)
        .output()
        .unwrap();
    assert_eq!(extracted.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&extracted.stderr).contains("Corrupt header is found"));
    assert_eq!(std::fs::read(dest.join("big.bin")).unwrap(), data);
}

/// RAR 1.3/1.4 has no tolerant catalog: a member whose declared payload runs
/// past the volume end is still listed (`l` exits 0 silently), and testing /
/// extracting it reports a plain per-member checksum error (exit 3, no
/// `Unexpected end of archive` line).
#[test]
fn rar13_member_data_past_volume_end_reports_checksum_error() {
    for (label, switch, payload) in [
        ("store", "-m0", {
            let mut data = Vec::with_capacity(20_000);
            let mut state = 0x1234_5678u32;
            for _ in 0..20_000 {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                data.push((state >> 24) as u8);
            }
            data
        }),
        (
            "compressed",
            "-m1",
            b"rar13 compressed payload line\n".repeat(1000),
        ),
    ] {
        let dir = make_temp_dir();
        std::fs::write(dir.path().join("big.bin"), &payload).unwrap();
        let archive = dir.path().join("t.rar");
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", "-idq", switch, "-ma13"])
            .arg(&archive)
            .arg("big.bin")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{label}: create");
        let full = std::fs::read(&archive).unwrap();
        let cut = 10usize.min(full.len() - 1);
        std::fs::write(&archive, &full[..full.len() - cut]).unwrap();

        let listed = std::process::Command::new(RAR_CLI)
            .arg("l")
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        let list_err = String::from_utf8_lossy(&listed.stderr);
        assert_eq!(listed.status.code(), Some(0), "{label}: {list_err}");
        assert!(list_err.is_empty(), "{label}: {list_err}");
        assert!(String::from_utf8_lossy(&listed.stdout).contains("big.bin"));

        let tested = std::process::Command::new(RAR_CLI)
            .arg("t")
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        let test_err = String::from_utf8_lossy(&tested.stderr);
        assert_eq!(tested.status.code(), Some(3), "{label}: {test_err}");
        assert!(test_err.contains("- checksum error"), "{label}: {test_err}");
        assert!(
            !test_err.contains("Unexpected end of archive"),
            "{label}: {test_err}"
        );
        assert!(
            String::from_utf8_lossy(&tested.stdout).contains("Total errors: 1"),
            "{label}"
        );

        let dest = dir.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let extracted = std::process::Command::new(RAR_CLI)
            .args(["x", "-idq"])
            .arg(&archive)
            .current_dir(&dest)
            .output()
            .unwrap();
        let extract_err = String::from_utf8_lossy(&extracted.stderr);
        assert_eq!(extracted.status.code(), Some(3), "{label}: {extract_err}");
        assert!(
            extract_err.contains("- checksum error"),
            "{label}: {extract_err}"
        );
        assert!(
            !extract_err.contains("Unexpected end of archive"),
            "{label}: {extract_err}"
        );
        assert!(!dest.join("big.bin").exists(), "{label}: broken file kept");

        if label == "store" {
            let printed = std::process::Command::new(RAR_CLI)
                .args(["p", "-inul"])
                .arg(&archive)
                .output()
                .unwrap();
            assert_eq!(printed.status.code(), Some(3));
            assert_eq!(printed.stdout.len(), payload.len() - cut);
        }
    }
}

/// Extraction reports a truncated archive too: RAR5 exits 1 when the file
/// ends after the member's payload (nothing failed, but the archive is cut),
/// RAR4 exits 3 because the stored payload the header declares is missing.
#[test]
fn extracting_a_truncated_archive_reports_it() {
    for (label, extra, cut, code) in [
        ("rar5", None, 4usize, 1),
        ("rar4", Some("-ma4"), 120_000usize, 3),
    ] {
        let dir = make_temp_dir();
        let data: Vec<u8> = (0..300_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        std::fs::write(dir.path().join("big.bin"), &data).unwrap();
        let archive = dir.path().join("t.rar");
        let mut command = std::process::Command::new(RAR_CLI);
        command.args(["a", "-idq", "-m0"]);
        if let Some(extra) = extra {
            command.arg(extra);
        }
        let status = command
            .arg(&archive)
            .arg("big.bin")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "{label}: create");
        let full = std::fs::read(&archive).unwrap();
        std::fs::write(&archive, &full[..full.len() - cut]).unwrap();
        let out_dir = dir.path().join("out");
        std::fs::create_dir(&out_dir).unwrap();

        let out = std::process::Command::new(RAR_CLI)
            .args(["x", "-o+", "-idq"])
            .arg(&archive)
            .current_dir(&out_dir)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{label}: {stderr}");
        assert!(
            stderr.contains("Unexpected end of archive"),
            "{label}: {stderr}"
        );
        if code == 3 {
            assert!(stderr.contains("- checksum error"), "{label}: {stderr}");
        }
    }
}

/// `p` streams the readable prefix of a cut member before reporting it, like
/// official UnRAR: the payload read stops at the end of the file, and the
/// bytes decoded up to that point still belong on stdout.
#[test]
fn printing_a_truncated_member_streams_the_readable_prefix() {
    let dir = make_temp_dir();
    let data: Vec<u8> = (0..300_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    std::fs::write(dir.path().join("big.bin"), &data).unwrap();
    let archive = dir.path().join("p.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq", "-m0"])
        .arg(&archive)
        .arg("big.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "create");
    let full = std::fs::read(&archive).unwrap();
    std::fs::write(&archive, &full[..full.len() - 50_000]).unwrap();

    let out = std::process::Command::new(RAR_CLI)
        .args(["p", "-idq"])
        .arg(&archive)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "{stderr}");
    assert!(
        out.stdout.len() >= 240_000,
        "the readable prefix must reach stdout, got {}",
        out.stdout.len()
    );
    assert!(stderr.contains("Unexpected end of archive"), "{stderr}");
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

/// Without a console and without `-y`/`-o+`, an existing destination is
/// skipped (and the run reports it as "nothing extracted", exit 10). It used
/// to be replaced silently, which no script asked for; official asks and dies
/// on the unanswerable read instead.
#[test]
fn extracting_without_a_console_skips_an_existing_file() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"from-archive\n").unwrap();
    let archive = dir.path().join("s.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    let dest = dir.path().join("out");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("a.txt"), b"existing\n").unwrap();
    let run = |extra: &[&str]| {
        std::process::Command::new(RAR_CLI)
            .arg("x")
            .args(extra)
            .arg(&archive)
            .current_dir(&dest)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    };
    let skipped = run(&[]);
    assert_eq!(skipped.status.code(), Some(10));
    assert_eq!(
        std::fs::read(dest.join("a.txt")).unwrap(),
        b"existing\n",
        "the file must stay untouched"
    );
    let replaced = run(&["-o+"]);
    assert_eq!(replaced.status.code(), Some(0));
    assert_eq!(
        std::fs::read(dest.join("a.txt")).unwrap(),
        b"from-archive\n"
    );
}

/// `-ap` is stored the way official stores it: separators collapsed to `\`,
/// leading/trailing ones dropped, and a drive colon mapped to `_` (Windows
/// cannot address `C:\win\a.txt` as a name, so it must not go into the
/// archive verbatim). `..` stays, as official keeps it; extraction clamps it.
#[test]
fn archive_path_prefix_is_normalized_like_official() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"alpha\n").unwrap();
    let stored = |prefix: &str| {
        let archive = dir.path().join("p.rar");
        let _ = std::fs::remove_file(&archive);
        let status = std::process::Command::new(RAR_CLI)
            .args(["a", "-idq", &format!("-ap{prefix}")])
            .arg(&archive)
            .arg("a.txt")
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success());
        let out = std::process::Command::new(RAR_CLI)
            .arg("lb")
            .arg(&archive)
            .current_dir(dir.path())
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    // Official writes `\` on Windows and `/` on the Unix ports, and so do we:
    // the prefix is joined with the platform separator by the writer.
    let sep = std::path::MAIN_SEPARATOR;
    assert_eq!(stored("out\\"), format!("out{sep}a.txt"));
    assert_eq!(stored("..\\esc\\"), format!("..{sep}esc{sep}a.txt"));
    assert_eq!(stored("sub\\..\\"), format!("sub{sep}..{sep}a.txt"));
    #[cfg(windows)]
    assert_eq!(stored("C:\\win\\"), "C_\\win\\a.txt");
}
