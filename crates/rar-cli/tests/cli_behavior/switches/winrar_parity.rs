//! Additional WinRAR 7.30 CLI parity tests kept separate from the core
//! argument-order suite.

use crate::support::{RAR_CLI, UNRAR_CLI, make_temp_dir, run_rar};

/// Decode one RAR5 vint at `pos`, advancing past it.
fn take_vint(data: &[u8], pos: &mut usize) -> u64 {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = data[*pos];
        *pos += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return value;
        }
        shift += 7;
    }
}

/// Encode a RAR5 vint.
fn put_vint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return out;
        }
        out.push(byte | 0x80);
    }
}

/// Rewrite a small v50 STORE archive's file header into a v70 header that
/// declares WinRAR's 5 GiB dictionary (the size a `-md6g` request is capped
/// to), recomputing the header CRC. STORE decoding never allocates that
/// window, so the test stays small while exercising the real cap path.
fn promote_store_dictionary_to_5g(path: &std::path::Path) {
    let mut archive = std::fs::read(path).unwrap();
    let mut pos = 8; // signature
    loop {
        let block_start = pos;
        pos += 4; // header CRC32
        let body_size = take_vint(&archive, &mut pos) as usize;
        let body_start = pos;
        let body_end = body_start + body_size;
        let body = &archive[body_start..body_end];
        let mut p = 0;
        let block_type = take_vint(body, &mut p);
        let flags = take_vint(body, &mut p);
        let mut data_size = 0u64;
        if flags & 1 != 0 {
            let _extra_size = take_vint(body, &mut p);
        }
        if flags & 2 != 0 {
            data_size = take_vint(body, &mut p);
        }
        if block_type != 2 {
            pos = body_end + data_size as usize;
            continue;
        }
        let file_flags = take_vint(body, &mut p);
        let _unpacked = take_vint(body, &mut p);
        let _attrs = take_vint(body, &mut p);
        if file_flags & 2 != 0 {
            p += 4;
        }
        if file_flags & 4 != 0 {
            p += 4;
        }
        let comp_info_start = p;
        let _old_comp_info = take_vint(body, &mut p);
        // v70: version 1, STORE method, base 4 GiB (index 15) + 8/32 = 5 GiB.
        let new_comp_info = 1u64 | (15u64 << 10) | (8u64 << 15);
        let mut new_body = body[..comp_info_start].to_vec();
        new_body.extend(put_vint(new_comp_info));
        new_body.extend_from_slice(&body[p..]);
        let mut framed = put_vint(new_body.len() as u64);
        framed.extend_from_slice(&new_body);
        let crc = crc32fast::hash(&framed);
        let mut block = crc.to_le_bytes().to_vec();
        block.extend_from_slice(&framed);
        archive.splice(block_start..body_end, block);
        std::fs::write(path, archive).unwrap();
        return;
    }
}

/// A >4 GiB dictionary (from a WinRAR `-md6g` archive) is refused by default
/// like official 7.30, with the size and exact switches in the message; both
/// `-mdx5g` and `-md5g` raise the cap for `x` and `t` in `rar` and `unrar`.
#[cfg(target_pointer_width = "64")]
#[test]
fn over_4gib_dictionary_reports_exact_switch_and_md_also_raises_cap() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"hello v70\n").unwrap();
    let archive = dir.path().join("bigdict.rar");
    let status = std::process::Command::new(RAR_CLI)
        .args(["a", "-m0", "-idq"])
        .arg(&archive)
        .arg("a.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    promote_store_dictionary_to_5g(&archive);

    for binary in [RAR_CLI, UNRAR_CLI] {
        let out = std::process::Command::new(binary)
            .args(["x", "-o+", "--dest"])
            .arg(dir.path().join("out_default"))
            .arg(&archive)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{binary} must refuse >4 GiB");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            text.contains("dictionary size 5g")
                && text.contains("4 GiB extraction cap")
                && text.contains("use -mdx5g or -md5g to extract anyway"),
            "{binary}: {text}"
        );

        let out = std::process::Command::new(binary)
            .arg("t")
            .arg(&archive)
            .output()
            .unwrap();
        assert!(!out.status.success(), "{binary} t must refuse >4 GiB");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            text.contains("use -mdx5g or -md5g to extract anyway")
                && !text.contains("checksum error"),
            "{binary} t: {text}"
        );

        // Below 4 GiB WinRAR's tolerant parser accepts up to 1/32 above a
        // power of two; the exact boundary stays a hard rejection.
        let out = std::process::Command::new(binary)
            .args(["x", "-mdx528m", "-idq"])
            .arg(&archive)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(7), "{binary} -mdx528m");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("Unknown option: mdx528m"),
            "{binary} -mdx528m"
        );
        let out = std::process::Command::new(binary)
            .args(["x", "-mdx527m", "-idq"])
            .arg(&archive)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(8), "{binary} -mdx527m");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("-mdx5g or -md5g"),
            "{binary} -mdx527m"
        );

        for (switch, name) in [
            ("-mdx5g", "out_mdx"),
            ("-md5g", "out_md"),
            ("-mdx5.5g", "out_mdx_frac"),
            ("-md5.5g", "out_md_frac"),
        ] {
            for command in ["x", "e"] {
                let dest = dir.path().join(format!("{name}_{command}"));
                std::fs::create_dir_all(&dest).unwrap();
                let out = std::process::Command::new(binary)
                    .args([command, switch, "-o+", "-idq", "--dest"])
                    .arg(&dest)
                    .arg(&archive)
                    .output()
                    .unwrap();
                assert!(
                    out.status.success(),
                    "{binary} {command} {switch}: {}{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                assert_eq!(std::fs::read(dest.join("a.txt")).unwrap(), b"hello v70\n");
            }

            let out = std::process::Command::new(binary)
                .args(["t", switch, "-idq"])
                .arg(&archive)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{binary} t {switch}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );

            let out = std::process::Command::new(binary)
                .args(["p", switch, "-idq"])
                .arg(&archive)
                .arg("a.txt")
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{binary} p {switch}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(out.stdout, b"hello v70\n");
        }
    }
}

/// Malformed `-md`/`-mdx` values answer like WinRAR 7.30: `Unknown option`
/// and exit 7 on both binaries, not a generic parse failure.
#[test]
fn invalid_dictionary_cap_switches_match_winrar_unknown_option() {
    let dir = make_temp_dir();
    let archive = dir.path().join("unused.rar");
    let cases = [
        ("-mdx", "Unknown option: mdx"),
        ("-md", "Unknown option: md"),
        ("-mdxabc", "Unknown option: mdxabc"),
        ("-mdx-1", "Unknown option: mdx-1"),
        ("-mdx0g", "Unknown option: mdx0g"),
        ("-mdx528m", "Unknown option: mdx528m"),
        ("-mdabc", "Unknown option: mdabc"),
    ];
    for binary in [RAR_CLI, UNRAR_CLI] {
        for (switch, expected) in cases {
            let out = std::process::Command::new(binary)
                .args(["x", switch])
                .arg(&archive)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(7), "{binary} {switch}: {stderr}");
            assert!(stderr.contains(expected), "{binary} {switch}: {stderr}");
        }
    }
}

/// WinRAR's dictionary parsing on creation: binary units, fractional parts
/// dropped, powers of two (and its 1/32 tolerance) below 4 GiB, and
/// `-mdx` validated even on commands that ignore it.
#[test]
fn dictionary_switches_follow_winrar_fraction_and_range_rules() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("big.bin"), vec![0u8; 1024 * 1024]).unwrap();
    for (switch, want_log) in [("-md1.5", 3u8), ("-md2.5m", 4), ("-md128k", 0)] {
        let archive = dir
            .path()
            .join(format!("d{}.rar", switch.trim_start_matches('-')));
        let out = run_rar(
            &["a", switch, "-idq", archive.to_str().unwrap(), "big.bin"],
            dir.path(),
        );
        assert!(
            out.status.success(),
            "{switch}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let entry = rar.entry(rar.unique_entry("big.bin").unwrap()).unwrap();
        assert_eq!(entry.comp_dict_size(), want_log, "{switch}");
    }
    for (switch, expected) in [
        ("-md3m", "Unknown option: md3m"),
        ("-md5", "Unknown option: md5"),
        ("-md3g", "Unknown option: md3g"),
        ("-mdxabc", "Unknown option: mdxabc"),
        ("-mdx3g", "Unknown option: mdx3g"),
    ] {
        let archive = dir.path().join("bad.rar");
        let out = run_rar(
            &["a", switch, "-idq", archive.to_str().unwrap(), "big.bin"],
            dir.path(),
        );
        assert_eq!(out.status.code(), Some(7), "{switch}: {out:?}");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(text.contains(expected), "{switch}: {text}");
    }
    // Valid but ignored on create/listing, like WinRAR.
    for args in [
        vec!["a", "-mdx1.5g", "-idq", "ignored.rar", "big.bin"],
        vec!["l", "-mdx1.5g", "ignored.rar"],
        vec!["l", "-md4224m", "ignored.rar"],
    ] {
        let out = run_rar(&args, dir.path());
        assert!(out.status.success(), "{args:?}: {out:?}");
    }
    // Invalid `-md` on a listing command is rejected too.
    for switch in ["-mdxabc", "-mdx3g", "-mdabc", "-md3g", "-md5"] {
        let out = run_rar(&["l", switch, "ignored.rar"], dir.path());
        assert_eq!(out.status.code(), Some(7), "{switch}: {out:?}");
    }
}

/// `-s-` disables solid mode and the last `-s`/`-s-` wins, like WinRAR.
#[test]
fn s_minus_disables_solid_and_last_one_wins() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    for (flags, want_solid) in [
        (vec!["-s-"], false),
        (vec!["-s", "-s-"], false),
        (vec!["-s-", "-s"], true),
        (vec!["-s", "-s"], true),
    ] {
        let archive = dir.path().join(format!("s{}.rar", want_solid));
        let out = std::process::Command::new(RAR_CLI)
            .args(["a", "-idq"])
            .args(&flags)
            .arg(&archive)
            .arg("f.txt")
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{flags:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            rar_rs::ArchiveReader::open(&archive).unwrap().is_solid(),
            want_solid,
            "{flags:?}"
        );
    }
}

/// Bare `-o` is WinRAR's ask/default overwrite mode; it participates in
/// last-wins with `-o+`/`-o-` instead of being an unknown switch.
#[test]
fn bare_o_selects_the_default_overwrite_mode() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"new").unwrap();
    let archive = dir.path().join("o.rar");
    assert!(
        run_rar(
            &["a", "-idq", archive.to_str().unwrap(), "f.txt"],
            dir.path()
        )
        .status
        .success()
    );
    for (binary_index, binary) in [RAR_CLI, UNRAR_CLI].into_iter().enumerate() {
        for (case_index, (flags, stale)) in [
            (vec!["-o"], true),
            (vec!["-o+", "-o"], true),
            (vec!["-o", "-o+"], false),
        ]
        .into_iter()
        .enumerate()
        {
            let dest = dir.path().join(format!("out-{binary_index}-{case_index}"));
            std::fs::create_dir_all(&dest).unwrap();
            std::fs::write(dest.join("f.txt"), b"OLD").unwrap();
            let out = std::process::Command::new(binary)
                .args(["x"])
                .args(&flags)
                .arg(&archive)
                .arg(&dest)
                .output()
                .unwrap();
            assert!(
                out.status.code().is_some() && out.status.code() != Some(7),
                "{binary} {flags:?}: usage error: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let got = std::fs::read(dest.join("f.txt")).unwrap();
            assert_eq!(
                got,
                if stale { b"OLD" } else { b"new" },
                "{binary} {flags:?}"
            );
        }
    }
}

/// Contradictory/overlapping extraction switches follow WinRAR: empty `-n`
/// imposes no filter, `-f` wins over `-u` in either order, and `-or` vs
/// `-o+`/`-o-` is decided by the last switch.
#[test]
fn conflicting_extraction_switches_follow_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"new").unwrap();
    let archive = dir.path().join("c.rar");
    assert!(
        run_rar(
            &["a", "-idq", archive.to_str().unwrap(), "f.txt"],
            dir.path()
        )
        .status
        .success()
    );

    // Empty `-n` must not filter everything out.
    let all = dir.path().join("all");
    std::fs::create_dir_all(&all).unwrap();
    let out = run_rar(
        &[
            "x",
            "-n",
            "-idq",
            "--dest",
            all.to_str().unwrap(),
            archive.to_str().unwrap(),
        ],
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(std::fs::read(all.join("f.txt")).unwrap(), b"new");

    // Both timestamp switches strip down to freshen: a missing destination
    // stays missing in either order.
    for flags in [["-f", "-u"], ["-u", "-f"]] {
        let dest = dir.path().join(format!(
            "fu-{}-{}",
            flags[0].trim_start_matches('-'),
            flags[1].trim_start_matches('-')
        ));
        std::fs::create_dir_all(&dest).unwrap();
        let mut args = vec!["x", "-idq"];
        args.extend(flags);
        args.extend(["--dest", dest.to_str().unwrap(), archive.to_str().unwrap()]);
        let out = run_rar(&args, dir.path());
        assert_eq!(out.status.code(), Some(10), "{flags:?}: {out:?}");
        assert!(!dest.join("f.txt").exists(), "{flags:?}");
    }

    for (binary_index, binary) in [RAR_CLI, UNRAR_CLI].into_iter().enumerate() {
        for (case_index, (flags, stale, renamed)) in [
            (vec!["-or", "-o+"], false, false),
            (vec!["-o+", "-or"], true, true),
            (vec!["-or", "-o-"], true, false),
        ]
        .into_iter()
        .enumerate()
        {
            let dest = dir.path().join(format!("ov-{binary_index}-{case_index}"));
            std::fs::create_dir_all(&dest).unwrap();
            std::fs::write(dest.join("f.txt"), b"OLD").unwrap();
            let out = std::process::Command::new(binary)
                .args(["x", "-idq"])
                .args(&flags)
                .arg("--dest")
                .arg(&dest)
                .arg(&archive)
                .output()
                .unwrap();
            assert!(
                out.status.code().is_some() && out.status.code() != Some(7),
                "{binary} {flags:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                std::fs::read(dest.join("f.txt")).unwrap(),
                if stale { b"OLD" } else { b"new" },
                "{binary} {flags:?}"
            );
            assert_eq!(
                dest.join("f(1).txt").exists(),
                renamed,
                "{binary} {flags:?}"
            );
        }
    }
}

/// Extension-less archive arguments infer `.rar`/`.part1.rar` even when the
/// literal path exists as a directory, while an existing extension-less
/// regular file is still opened literally.
#[test]
fn extensionless_archive_arguments_infer_rar_names() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    std::fs::create_dir(dir.path().join("d")).unwrap();
    assert!(
        run_rar(&["a", "-idq", "d.rar", "f.txt"], dir.path())
            .status
            .success()
    );
    // `d` is a directory, but WinRAR resolves `d.rar` for the archive argument.
    let out = run_rar(&["l", "-idq", "d"], dir.path());
    assert!(out.status.success(), "{out:?}");

    // Existing extension-less regular file: open literally, not `<name>.rar`.
    std::fs::rename(dir.path().join("d.rar"), dir.path().join("raw")).unwrap();
    let out = run_rar(&["l", "-idq", "raw"], dir.path());
    assert!(out.status.success(), "{out:?}");

    // Missing extension-less name: error names the inferred `.rar` file.
    let out = run_rar(&["l", "missingname"], dir.path());
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("missingname.rar"), "{text}");
}

/// `rv` on a single-volume archive and `rc` without `.rev` files are exit-0
/// no-ops in WinRAR (the former with a stderr note).
#[test]
fn recovery_commands_without_a_volume_set_or_revs_are_noops() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    assert!(
        run_rar(&["a", "-idq", "a.rar", "f.txt"], dir.path())
            .status
            .success()
    );
    let out = run_rar(&["rv", "a.rar"], dir.path());
    assert!(out.status.success(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("a.rar is not volume"),
        "{out:?}"
    );
    let out = run_rar(&["rc", "a.rar"], dir.path());
    assert!(out.status.success(), "{out:?}");
}

/// Unwritable archive destination is WinRAR's create error (exit 9) with a
/// `Cannot create <path>` diagnostic, not a generic I/O failure.
#[test]
fn missing_output_directory_is_a_create_error() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    let out = run_rar(&["a", "-idq", "missingdir/out.rar", "f.txt"], dir.path());
    assert_eq!(out.status.code(), Some(9), "{out:?}");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("Cannot create missingdir/out.rar"), "{text}");
    // Freshen does not create an archive, but an unusable output path is
    // still the create error (exit 9), not "No files" (exit 10).
    let out = run_rar(&["f", "-idq", "missingdir/out.rar", "f.txt"], dir.path());
    assert_eq!(out.status.code(), Some(9), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("Cannot create missingdir/out.rar"),
        "{out:?}"
    );
}

/// WinRAR's `*.*` also matches extensionless names, and an implicit `*.*`
/// on `a`/`m` selects the top-level files (hidden included) without moving
/// or archiving directories.
#[test]
fn wildcard_star_dot_star_matches_extensionless_files_like_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"dot").unwrap();
    std::fs::write(dir.path().join("noext"), b"none").unwrap();
    std::fs::write(dir.path().join(".hidden"), b"hidden").unwrap();
    std::fs::create_dir(dir.path().join("dir")).unwrap();
    std::fs::write(dir.path().join("dir").join("in.txt"), b"in").unwrap();

    let all = dir.path().join("all.rar");
    let out = run_rar(&["a", "-idq", all.to_str().unwrap()], dir.path());
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&all).unwrap();
    let mut names: Vec<String> = rar
        .entries()
        .filter(|entry| !entry.is_dir())
        .map(|entry| entry.name().to_string())
        .collect();
    names.sort();
    assert_eq!(names, [".hidden", "f.txt", "noext"]);

    let mv_dir = dir.path().join("mv");
    std::fs::create_dir_all(mv_dir.join("dir")).unwrap();
    for name in ["f.txt", "noext", ".hidden"] {
        std::fs::write(mv_dir.join(name), b"x").unwrap();
    }
    std::fs::write(mv_dir.join("dir").join("in.txt"), b"in").unwrap();
    let moved = mv_dir.join("m.rar");
    let out = run_rar(&["m", "-idq", moved.to_str().unwrap()], &mv_dir);
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&moved).unwrap();
    let mut names: Vec<String> = rar
        .entries()
        .filter(|entry| !entry.is_dir())
        .map(|entry| entry.name().to_string())
        .collect();
    names.sort();
    assert_eq!(names, [".hidden", "f.txt", "noext"]);
    assert!(mv_dir.join("dir").join("in.txt").is_file());
    for name in ["f.txt", "noext", ".hidden"] {
        assert!(!mv_dir.join(name).exists(), "{name} should have moved");
    }
}

/// `u`/`f`/`m` without file arguments imply `*.*`; a mixed missing source
/// during `u`/`f` still applies the real changes but ends with exit 10.
#[test]
fn update_freshen_and_move_imply_all_and_report_missing_sources() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"old").unwrap();
    let archive = dir.path().join("u.rar");
    assert!(
        run_rar(
            &["a", "-idq", archive.to_str().unwrap(), "a.txt"],
            dir.path()
        )
        .status
        .success()
    );
    std::fs::write(dir.path().join("a.txt"), b"new").unwrap();
    std::fs::write(dir.path().join("b.txt"), b"added").unwrap();
    let out = run_rar(&["u", "-idq", archive.to_str().unwrap()], dir.path());
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let mut names: Vec<String> = rar
        .entries()
        .filter(|entry| !entry.is_dir())
        .map(|entry| entry.name().to_string())
        .collect();
    names.sort();
    assert_eq!(names, ["a.txt", "b.txt"]);

    // Freshen all existing: replaces a.txt, does not add b.txt.
    let freshen = dir.path().join("f.rar");
    std::fs::write(dir.path().join("a.txt"), b"old").unwrap();
    assert!(
        run_rar(
            &["a", "-idq", freshen.to_str().unwrap(), "a.txt"],
            dir.path()
        )
        .status
        .success()
    );
    std::fs::write(dir.path().join("a.txt"), b"newer").unwrap();
    let out = run_rar(&["f", "-idq", freshen.to_str().unwrap()], dir.path());
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&freshen).unwrap();
    let entries: Vec<String> = rar
        .entries()
        .filter(|entry| !entry.is_dir())
        .map(|entry| entry.name().to_string())
        .collect();
    assert_eq!(entries, ["a.txt"]);

    // Mixed missing source in update: add new file, warn, exit 10.
    std::fs::write(dir.path().join("c.txt"), b"c").unwrap();
    let out = run_rar(
        &["u", "-idq", archive.to_str().unwrap(), "nope.txt", "c.txt"],
        dir.path(),
    );
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("Cannot open nope.txt"));

    // Move with no arguments moves everything in the current directory.
    let move_dir = dir.path().join("move-all");
    std::fs::create_dir_all(&move_dir).unwrap();
    std::fs::write(move_dir.join("x.txt"), b"x").unwrap();
    std::fs::write(move_dir.join("y.txt"), b"y").unwrap();
    let moved = move_dir.join("m.rar");
    let out = run_rar(&["m", "-idq", moved.to_str().unwrap()], &move_dir);
    assert!(out.status.success(), "{out:?}");
    assert!(!move_dir.join("x.txt").exists());
    assert!(!move_dir.join("y.txt").exists());
    let rar = rar_rs::ArchiveReader::open(&moved).unwrap();
    assert_eq!(rar.entries().filter(|entry| !entry.is_dir()).count(), 2);
}

/// `rar m` with a missing source still moves the present files, warns
/// `Cannot open <name>`, and exits 10 like WinRAR; all-missing moves create
/// nothing and also exit 10.
#[test]
fn move_missing_sources_warn_after_moving_present_ones() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let archive = dir.path().join("m.rar");
    let out = run_rar(
        &["m", "-idq", archive.to_str().unwrap(), "nope.txt", "a.txt"],
        dir.path(),
    );
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("Cannot open nope.txt"));
    assert!(
        !dir.path().join("a.txt").exists(),
        "the present source moved"
    );
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    assert_eq!(rar.entries().filter(|entry| !entry.is_dir()).count(), 1);

    let only_missing = dir.path().join("none.rar");
    let out = run_rar(
        &["m", "-idq", only_missing.to_str().unwrap(), "nope.txt"],
        dir.path(),
    );
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    assert!(!only_missing.exists(), "no archive for all-missing move");
}

/// Explicit `-p-` on encrypted data is WinRAR's wrong-password error (exit 11
/// plus `Incorrect password for ...`), unlike an absent `-p` (exit 12).
#[test]
fn explicit_p_minus_on_encrypted_is_wrong_password() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"secret").unwrap();
    for args in [
        vec!["a", "-idq", "-psecret", "enc.rar", "f.txt"],
        vec!["a", "-idq", "-hpsecret", "-psecret", "hdr.rar", "f.txt"],
        vec!["a", "-idq", "plain.rar", "f.txt"],
    ] {
        let out = run_rar(&args, dir.path());
        assert!(out.status.success(), "{args:?}: {out:?}");
    }
    let enc = dir.path().join("enc.rar");
    let hdr = dir.path().join("hdr.rar");
    let plain = dir.path().join("plain.rar");
    for (binary_index, binary) in [RAR_CLI, UNRAR_CLI].into_iter().enumerate() {
        let checks: Vec<(Vec<String>, &str)> = vec![
            (
                vec![
                    "x".into(),
                    "-idq".into(),
                    "-p-".into(),
                    enc.display().to_string(),
                ],
                "f.txt",
            ),
            (
                vec![
                    "t".into(),
                    "-idq".into(),
                    "-p-".into(),
                    enc.display().to_string(),
                ],
                "f.txt",
            ),
            (
                vec![
                    "p".into(),
                    "-idq".into(),
                    "-p-".into(),
                    enc.display().to_string(),
                    "f.txt".into(),
                ],
                "f.txt",
            ),
            (
                vec![
                    "l".into(),
                    "-idq".into(),
                    "-p-".into(),
                    hdr.display().to_string(),
                ],
                "hdr.rar",
            ),
            (
                vec![
                    "x".into(),
                    "-idq".into(),
                    "-p-".into(),
                    hdr.display().to_string(),
                ],
                "hdr.rar",
            ),
            (
                vec![
                    "t".into(),
                    "-idq".into(),
                    "-p-".into(),
                    hdr.display().to_string(),
                ],
                "hdr.rar",
            ),
        ];
        for (case_index, (args, expected_name)) in checks.into_iter().enumerate() {
            let cwd = dir
                .path()
                .join(format!("pminus-{binary_index}-{case_index}"));
            std::fs::create_dir_all(&cwd).unwrap();
            let out = std::process::Command::new(binary)
                .args(&args)
                .current_dir(&cwd)
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(11), "{binary} {args:?}: {out:?}");
            let stderr = String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n");
            assert!(
                stderr.contains("Incorrect password for ") && stderr.contains(expected_name),
                "{binary} {args:?}: {stderr}"
            );
        }
        let cwd = dir.path().join(format!("pminus-plain-{binary_index}"));
        std::fs::create_dir_all(&cwd).unwrap();
        let out = std::process::Command::new(binary)
            .args(["x", "-idq", "-p-"])
            .arg(&plain)
            .current_dir(&cwd)
            .output()
            .unwrap();
        assert!(out.status.success(), "{binary} plain -p-: {out:?}");
        assert_eq!(std::fs::read(cwd.join("f.txt")).unwrap(), b"secret");
    }
}

/// `--` ends switch parsing so `-dash.txt` can be archived or selected as a
/// literal member name through the pre-clap switch filter.
#[test]
fn double_dash_allows_dash_prefixed_member_and_source() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("-dash.txt"), b"dash").unwrap();
    let archive = dir.path().join("d.rar");
    let out = run_rar(
        &["a", "-idq", archive.to_str().unwrap(), "--", "-dash.txt"],
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let entries: Vec<String> = rar
        .entries()
        .filter(|entry| !entry.is_dir())
        .map(|entry| entry.name().to_string())
        .collect();
    assert_eq!(entries, ["-dash.txt"]);
    std::fs::remove_file(dir.path().join("-dash.txt")).unwrap();
    let out = run_rar(
        &["x", "-idq", archive.to_str().unwrap(), "--", "-dash.txt"],
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        std::fs::read(dir.path().join("-dash.txt")).unwrap(),
        b"dash"
    );
}

/// Tiny positive `-v` requests are clamped to 1000 bytes (exact match for
/// RAR4/6.23; RAR5/7.30 reserves headers/tails from a 1000-byte budget, so its
/// `-v1b` volumes are slightly smaller, roughly 921-923 bytes). Our simple
/// 1000-byte cap still keeps a small archive single and splits a larger one.
#[test]
fn tiny_volume_size_is_clamped_to_the_minimum_like_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("small.bin"), vec![7u8; 200]).unwrap();
    let small = dir.path().join("tiny.rar");
    let out = run_rar(
        &[
            "a",
            "-idq",
            "-m0",
            "-v1b",
            small.to_str().unwrap(),
            "small.bin",
        ],
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    assert!(small.is_file());
    assert!(!dir.path().join("tiny.part1.rar").exists());

    std::fs::write(
        dir.path().join("large.bin"),
        (0..3000).map(|i| (i * 37 % 256) as u8).collect::<Vec<u8>>(),
    )
    .unwrap();
    let large = dir.path().join("large.rar");
    let out = run_rar(
        &[
            "a",
            "-idq",
            "-m0",
            "-v1b",
            large.to_str().unwrap(),
            "large.bin",
        ],
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    let volumes = rar_rs::discover_volumes(&large);
    assert!(
        volumes.len() > 1,
        "large member must still split: {volumes:?}"
    );
    let lengths: Vec<u64> = volumes
        .iter()
        .map(|path| std::fs::metadata(path).unwrap().len())
        .collect();
    assert_eq!(&lengths[..3], &[1000, 1000, 1000], "{lengths:?}");
    let rar = rar_rs::ArchiveReader::open(&large).unwrap();
    assert_eq!(rar.entries().next().unwrap().name(), "large.bin");
}

/// `-@-` disables listfile expansion like `-@`, a missing `@listfile` is the
/// open error (exit 6), and `-cl`/`-cu` follow last-one-wins on `a` and `ch`.
#[test]
fn listfile_switch_forms_and_case_switch_order_match_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("Ab.txt"), b"x").unwrap();
    std::fs::write(dir.path().join("names.lst"), b"Ab.txt\n").unwrap();

    // -@- behaves like -@: the @name is a literal source, which does not exist.
    let out = run_rar(
        &["a", "-idq", "-@-", "nolist.rar", "@names.lst"],
        dir.path(),
    );
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("@names.lst"), "{text}");

    // A missing listfile is WinRAR's open error (exit 6), not a generic 2.
    let out = run_rar(&["a", "-idq", "missinglist.rar", "@nope.lst"], dir.path());
    assert_eq!(out.status.code(), Some(6), "{out:?}");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("Cannot open nope.lst"), "{text}");

    for (archive_name, flags, expected) in [
        ("case-upper.rar", ["-cl", "-cu"], "AB.TXT"),
        ("case-lower.rar", ["-cu", "-cl"], "ab.txt"),
    ] {
        let archive = dir.path().join(archive_name);
        let mut args = vec!["a", "-idq"];
        args.extend(flags);
        args.extend([archive.to_str().unwrap(), "Ab.txt"]);
        let out = run_rar(&args, dir.path());
        assert!(out.status.success(), "{flags:?}: {out:?}");
        let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let names: Vec<String> = rar
            .entries()
            .filter(|entry| !entry.is_dir())
            .map(|entry| entry.name().to_string())
            .collect();
        assert_eq!(names, [expected], "{flags:?}");
    }

    let archive = dir.path().join("case-ch.rar");
    let out = run_rar(
        &[
            "a",
            "-idq",
            "-cl",
            "-cu",
            archive.to_str().unwrap(),
            "Ab.txt",
        ],
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    let out = run_rar(
        &["ch", "-idq", "-cl", "-cu", archive.to_str().unwrap()],
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    assert_eq!(rar.entries().next().unwrap().name(), "AB.TXT");
    let out = run_rar(
        &["ch", "-idq", "-cu", "-cl", archive.to_str().unwrap()],
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    assert_eq!(rar.entries().next().unwrap().name(), "ab.txt");
}

/// A missing `-z<file>` comment source is WinRAR's open error (exit 6), not a
/// generic fatal error, while a create that already wrote the archive still
/// leaves it in place.
#[test]
fn missing_comment_file_is_an_open_error() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();
    for args in [
        vec!["a", "-zmissing.txt", "-idq", "c.rar", "f.txt"],
        vec!["c", "-zmissing.txt", "c.rar"],
    ] {
        let out = run_rar(&args, dir.path());
        assert_eq!(out.status.code(), Some(6), "{args:?}: {out:?}");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(text.contains("Cannot open missing.txt"), "{args:?}: {text}");
    }
}

/// `--` before the archive keeps a source that begins with a known switch
/// letter literal (`-weird` must not become `-w eird`).
#[test]
fn double_dash_before_archive_keeps_switch_like_source_literal() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("-weird"), b"w").unwrap();
    let archive = dir.path().join("dash.rar");
    let out = run_rar(
        &["a", "-idq", "--", archive.to_str().unwrap(), "-weird"],
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    let rar = rar_rs::ArchiveReader::open(&archive).unwrap();
    let names: Vec<String> = rar
        .entries()
        .map(|entry| entry.name().to_string())
        .collect();
    assert_eq!(names, ["-weird"]);
}

/// `-o-` on `a`/`u`/`m` skips existing archive members (still adding new
/// ones), leaves skipped sources on disk, and exits 10 when nothing remains.
#[test]
fn overwrite_never_skips_existing_members_on_add_update_and_move() {
    let dir = make_temp_dir();
    for command in ["a", "u", "m"] {
        let case = dir.path().join(format!("overwrite-{command}"));
        std::fs::create_dir_all(&case).unwrap();
        std::fs::write(case.join("a.txt"), b"old").unwrap();
        let archive = case.join("arc.rar");
        assert!(
            run_rar(&["a", "-idq", archive.to_str().unwrap(), "a.txt"], &case)
                .status
                .success()
        );
        std::fs::write(case.join("a.txt"), b"new").unwrap();
        std::fs::write(case.join("c.txt"), b"c").unwrap();

        let out = run_rar(
            &[
                command,
                "-idq",
                "-o-",
                archive.to_str().unwrap(),
                "a.txt",
                "c.txt",
            ],
            &case,
        );
        assert!(out.status.success(), "{command} mixed: {out:?}");
        let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let mut names: Vec<String> = rar
            .entries()
            .map(|entry| entry.name().to_string())
            .collect();
        names.sort();
        assert_eq!(names, ["a.txt", "c.txt"], "{command}: names");
        let id = rar.unique_entry("a.txt").unwrap();
        let a = rar.read_entry(id).unwrap();
        assert_eq!(a, b"old", "{command}: existing member must stay old");
        assert!(
            case.join("a.txt").is_file(),
            "{command}: skipped source stays"
        );
        if command == "m" {
            assert!(!case.join("c.txt").exists(), "m: the added source is moved");
        } else {
            assert!(
                case.join("c.txt").is_file(),
                "{command}: added source stays on disk"
            );
        }

        // Only the already-archived member: nothing left to do, exit 10.
        let out = run_rar(
            &[command, "-idq", "-o-", archive.to_str().unwrap(), "a.txt"],
            &case,
        );
        assert_eq!(
            out.status.code(),
            Some(10),
            "{command} only existing: {out:?}"
        );
        let mut rar = rar_rs::ArchiveReader::open(&archive).unwrap();
        let id = rar.unique_entry("a.txt").unwrap();
        assert_eq!(
            rar.read_entry(id).unwrap(),
            b"old",
            "{command}: skipped source must still not replace the member"
        );
    }
}

/// Locking an already-locked archive is a CLI error (exit 4), even though
/// the library lock call itself is idempotent.
#[test]
fn locking_an_already_locked_archive_exits_4() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let archive = dir.path().join("locked.rar");
    assert!(
        run_rar(
            &["a", "-idq", archive.to_str().unwrap(), "a.txt"],
            dir.path()
        )
        .status
        .success()
    );
    let first = run_rar(&["k", "-idq", archive.to_str().unwrap()], dir.path());
    assert!(first.status.success(), "{first:?}");
    let second = run_rar(&["k", "-idq", archive.to_str().unwrap()], dir.path());
    assert_eq!(second.status.code(), Some(4), "{second:?}");
    let text = String::from_utf8_lossy(&second.stderr);
    assert!(text.contains("Locked archive"), "{text}");
}

/// WinRAR 7.30 treats a non-archive with a `.rar` suffix as `Bad archive`
/// (13), while other extensions / extensionless files are "not RAR archive"
/// (exit 10).
#[test]
fn non_rar_extension_is_not_rar_archive_exit_10() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("bad.rar"), b"not rar").unwrap();
    std::fs::write(dir.path().join("bad.txt"), b"not rar").unwrap();

    for command in ["t", "x", "p"] {
        let extra = if command == "p" {
            vec!["f"]
        } else {
            Vec::new()
        };
        let mut args = vec![command, "-idq", "bad.rar"];
        args.extend(extra);
        let out = run_rar(&args, dir.path());
        assert_eq!(out.status.code(), Some(13), "{args:?}: {out:?}");

        let mut args = vec![command, "-idq", "bad.txt"];
        if command == "p" {
            args.push("f");
        }
        let out = run_rar(&args, dir.path());
        assert_eq!(out.status.code(), Some(10), "{args:?}: {out:?}");
    }

    let verbose = run_rar(&["t", "bad.txt"], dir.path());
    assert_eq!(verbose.status.code(), Some(10), "{verbose:?}");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&verbose.stdout),
        String::from_utf8_lossy(&verbose.stderr)
    );
    assert!(text.contains("bad.txt is not RAR archive"), "{text}");
    assert!(text.contains("No files to extract"), "{text}");
}

/// Non-RAR inputs for the remaining commands: edit/create commands keep exit
/// 13 with `Bad archive <name>`, raw-byte recovery / SFX strip commands are
/// `Bad archive` no-ops (exit 0), `cw` is exit 13, and missing `cw` is exit 10.
#[test]
fn non_rar_other_command_exits_match_winrar_7_30() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("bad.rar"), b"not rar").unwrap();
    std::fs::write(dir.path().join("x.txt"), b"x").unwrap();

    let out = run_rar(&["a", "-idq", "bad.rar", "x.txt"], dir.path());
    assert_eq!(out.status.code(), Some(13), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("ERROR: Bad archive bad.rar"), "{out:?}");
    assert!(!stderr.contains(".tmp"), "staged path leaked: {out:?}");

    for args in [
        vec!["rc", "-idq", "bad.rar"],
        vec!["rv", "-idq", "bad.rar"],
        vec!["s-", "-idq", "bad.rar"],
        vec!["s", "-idq", "bad.rar"],
    ] {
        let out = run_rar(&args, dir.path());
        assert_eq!(out.status.code(), Some(0), "{args:?}: {out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("ERROR: Bad archive bad.rar"),
            "{args:?}: {out:?}"
        );
    }

    for args in [
        vec!["cw", "-idq", "bad.rar"],
        vec!["cf", "-idq", "bad.rar", "x.txt"],
    ] {
        let out = run_rar(&args, dir.path());
        assert_eq!(out.status.code(), Some(13), "{args:?}: {out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("ERROR: Bad archive bad.rar"),
            "{args:?}: {out:?}"
        );
    }

    let out = run_rar(&["cw", "-idq", "missing.rar"], dir.path());
    assert_eq!(out.status.code(), Some(10), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Cannot open missing.rar"), "{out:?}");
}

/// A no-op `u`/`f`/`ch` on a locked archive still reports exit 4, like
/// WinRAR, instead of silently succeeding because there were no changes.
#[test]
fn locked_archive_rejects_noop_update_freshen_and_change() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("a.txt"), b"a").unwrap();
    let archive = dir.path().join("locked.rar");
    assert!(
        run_rar(
            &["a", "-idq", archive.to_str().unwrap(), "a.txt"],
            dir.path()
        )
        .status
        .success()
    );
    assert!(
        run_rar(&["k", "-idq", archive.to_str().unwrap()], dir.path())
            .status
            .success()
    );
    for args in [
        vec!["u", "-idq", archive.to_str().unwrap(), "a.txt"],
        vec!["f", "-idq", archive.to_str().unwrap(), "a.txt"],
        vec!["ch", "-idq", archive.to_str().unwrap()],
    ] {
        let out = run_rar(&args, dir.path());
        assert_eq!(out.status.code(), Some(4), "{args:?}: {out:?}");
    }
}
