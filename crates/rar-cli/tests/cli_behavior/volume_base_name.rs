//! Addressing a volume set by its base name: `v.rar` when the bytes are in
//! `v.part1.rar` … `v.partN.rar`.
//!
//! This is a deliberate widening, recorded in `PLAN.md` ("属放宽便利"):
//! official 7.23 opens the literal path and answers 10 `Cannot open v.rar`
//! even when the set is complete, and that is the name `rar a v.rar -v40k`
//! was given in the first place. The canonical `v.part1.rar` spelling keeps
//! behaving like official, and a set with a missing part still reports that
//! part (exit 6) rather than "no such file". The test pins both halves so
//! "aligning" them with official is a decision, not an accident.

use std::path::{Path, PathBuf};

use crate::support::{RAR_CLI, make_temp_dir};

fn payload() -> Vec<u8> {
    (0..200_000u32).map(|i| (i % 251) as u8).collect()
}

fn run(dir: &Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(RAR_CLI)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn parts(dir: &Path, base: &str) -> Vec<PathBuf> {
    let mut parts: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            name.starts_with(base) && name.ends_with(".rar")
        })
        .collect();
    parts.sort();
    parts
}

#[test]
fn base_name_addresses_the_set_like_the_first_part() {
    let dir = make_temp_dir();
    let data = payload();
    std::fs::write(dir.path().join("big.bin"), &data).unwrap();

    for (name, format) in [("b5.rar", &[][..]), ("b4.rar", &["-ma4"][..])] {
        let mut create = vec!["a", "-idq", "-m0", "-v40k"];
        create.extend_from_slice(format);
        create.extend_from_slice(&[name, "big.bin"]);
        let created = run(dir.path(), &create);
        assert!(created.status.success(), "{name}: create: {created:?}");

        let base = name.to_string();
        let first = format!("{}.part1.rar", name.trim_end_matches(".rar"));
        let volumes = parts(dir.path(), &name.replace(".rar", ".part"));
        assert!(volumes.len() >= 4, "{name}: {volumes:?}");

        // Complete set: the base name resolves to the whole set, and the
        // canonical first part keeps working exactly as official.
        for archive in [base.as_str(), first.as_str()] {
            let listed = run(dir.path(), &["l", "-idq", archive]);
            assert_eq!(
                listed.status.code(),
                Some(0),
                "{name}: l {archive}: {listed:?}"
            );
            let tested = run(dir.path(), &["t", "-idq", archive]);
            assert_eq!(
                tested.status.code(),
                Some(0),
                "{name}: t {archive}: {tested:?}"
            );
            let printed = run(dir.path(), &["p", "-idq", archive]);
            assert_eq!(
                printed.status.code(),
                Some(0),
                "{name}: p {archive}: {printed:?}"
            );
            assert_eq!(
                printed.stdout, data,
                "{name}: p {archive} must stream the member"
            );
        }

        // With a part gone, the base name reports the missing volume (the
        // same answer the first part gets), never "Cannot open <base>".
        std::fs::remove_file(&volumes[2]).unwrap();
        for archive in [base.as_str(), first.as_str()] {
            let tested = run(dir.path(), &["t", "-idq", archive]);
            assert_eq!(
                tested.status.code(),
                Some(6),
                "{name}: t {archive} on a gap set: {tested:?}"
            );
            let stderr = String::from_utf8_lossy(&tested.stderr);
            assert!(
                stderr.contains(&format!(
                    "Cannot find volume {}",
                    name.replace(".rar", ".part3.rar")
                )),
                "{name}: t {archive} must name the missing part: {stderr}"
            );
            assert!(
                !stderr.contains("Cannot open"),
                "{name}: t {archive} must not report the base name as unopenable: {stderr}"
            );
        }
    }
}

// ── Bare relative archive names ───────────────────────────────────────────



fn pseudo_random(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as u8
        })
        .collect()
}

/// Run `rar a <switches> <bare name> payload.bin` from inside `dir` (so the
/// archive name reaches the library without a directory component) and
/// return every file name that landed next to it.
fn create_with_bare_name(dir: &Path, name: &str, switches: &[&str]) -> Vec<String> {
    std::fs::write(dir.join("payload.bin"), pseudo_random(20 * 1024, 7)).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-idq"])
        .args(switches)
        .arg(name)
        .arg("payload.bin")
        .current_dir(dir)
        .status()
        .unwrap();
    assert!(
        status.success(),
        "{name}: bare relative create must succeed"
    );

    let mut files: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .collect();
    files.sort();
    files
}

#[test]
fn bare_relative_name_creates_a_rar5_volume_set() {
    let dir = tempfile::tempdir().unwrap();
    let files = create_with_bare_name(dir.path(), "set.rar", &["-m0", "-v1k"]);
    let volumes: Vec<&String> = files.iter().filter(|name| name.ends_with(".rar")).collect();
    assert!(volumes.len() >= 2, "expected multiple volumes: {files:?}");
    assert!(
        volumes.iter().all(|name| name.starts_with("set.part")),
        "{files:?}"
    );
    assert!(
        !files.contains(&"set.rar".to_string()),
        "an unpadded single file means the set was not committed: {files:?}"
    );

    let first = dir.path().join(volumes[0]);
    let reader = rar_rs::ArchiveReader::open(&first).unwrap();
    let names: Vec<String> = reader.entries().map(|e| e.name().to_string()).collect();
    assert!(names.iter().any(|n| n == "payload.bin"), "{names:?}");
}

#[test]
fn bare_relative_name_creates_rar4_and_rar13_volume_sets() {
    // RAR4 defaults to WinRAR's modern `.partNN.rar` naming; RAR13 keeps the
    // old `.rar`/`.rNN` scheme.
    for (switch, label, first, second) in [
        ("-ma4", "RAR4", "set.part1.rar", "set.part2.rar"),
        ("-ma14", "RAR13", "set.rar", "set.r00"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let files = create_with_bare_name(dir.path(), "set.rar", &[switch, "-m0", "-v8k"]);
        assert!(
            files.contains(&first.to_string()),
            "{label}: first volume missing: {files:?}"
        );
        assert!(
            files.contains(&second.to_string()),
            "{label}: expected a second volume: {files:?}"
        );

        let reader = rar_rs::ArchiveReader::open(dir.path().join(first)).unwrap();
        let names: Vec<String> = reader.entries().map(|e| e.name().to_string()).collect();
        assert!(
            names.iter().any(|n| n == "payload.bin"),
            "{label}: {names:?}"
        );
    }
}
