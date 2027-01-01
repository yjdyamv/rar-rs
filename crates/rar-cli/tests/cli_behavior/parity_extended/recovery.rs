//! Recovery records and recovery volumes.

use super::sfx_ext;
use crate::support::{RAR_CLI, make_temp_dir, set_mtime};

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
            .env("RAR_SFX_STUB", super::copy_sfx_stub(dir.path()))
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
