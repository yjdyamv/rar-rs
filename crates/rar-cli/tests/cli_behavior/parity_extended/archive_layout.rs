//! SFX creation, RAR5 header flags and quick-open records.

use super::sfx_ext;
use crate::support::{RAR_CLI, UNRAR_CLI, make_temp_dir, sfx_stub};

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
    super::write_fixture_file(&module, b"DUMMY-SFX-STUB-BYTES");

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

/// `a -sfx` prepends the default SFX module at create time.
#[test]
fn cli_create_sfx_prepends_module() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"s").unwrap();
    let module = super::copy_sfx_stub(dir.path());
    let exe = dir.path().join(format!("out.{}", sfx_ext()));
    let output = std::process::Command::new(RAR_CLI)
        .args(["a", "-sfx", "-idq"])
        .env("RAR_SFX_STUB", &module)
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
    let module = super::copy_sfx_stub(dir.path());

    let output = std::process::Command::new(RAR_CLI)
        .args(["a", "-sfx", "-v16k", "-idq"])
        .env("RAR_SFX_STUB", &module)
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
        .env("RAR_SFX_STUB", &module)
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
