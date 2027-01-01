//! Cross-validation against the official rar/unrar console tools (env-gated via SA_OFFICIAL_RAR / SA_OFFICIAL_UNRAR).

#[path = "support/mod.rs"]
mod support;
#[allow(unused_imports)]
use support::*;

use rar_rs::{ArchiveReader, CompressionLevel, EntryWriteOptions};
#[cfg(unix)]
use rar_rs::{RedirectMember, RedirectType};

/// The official-binary tests skip when `SA_OFFICIAL_RAR` / `SA_OFFICIAL_UNRAR`
/// are not configured. The skip prints a visible marker so a green run is not
/// mistaken for interop coverage; `SA_REQUIRE_OFFICIAL=1` turns it into a hard
/// failure so a CI job can demand the suite instead of silently skipping it.
fn skip_official() {
    skip_official_with("SA_OFFICIAL_RAR / SA_OFFICIAL_UNRAR unset");
}

/// [`skip_official`] with a specific reason, for skips the env-var check
/// cannot describe (e.g. a missing optional SFX module): the marker names
/// the missing piece and `SA_REQUIRE_OFFICIAL` still demands the test.
fn skip_official_with(reason: &str) {
    assert!(
        std::env::var_os("SA_REQUIRE_OFFICIAL").is_none(),
        "official rar/unrar interop binaries are required (SA_REQUIRE_OFFICIAL is set): {reason}"
    );
    eprintln!("SKIPPED ({reason})");
}

/// The binary named by `var`, when this host can actually execute it.
///
/// The variable says where a tool is, not that the host can run it: a Windows
/// build on a Linux box without wine, an arch mismatch, or a path pointing at a
/// directory all fail at spawn, and the `.expect` that sat on every call site
/// turned each of those into a panic that reads like a test failure instead of
/// the configuration error it is. One probe here makes the whole file skip with
/// one message; `SA_REQUIRE_OFFICIAL=1` still fails, because there the point of
/// the run is that the binaries work.
fn official_tool(var: &str) -> Option<std::path::PathBuf> {
    let path = std::path::PathBuf::from(std::env::var_os(var)?);
    match std::process::Command::new(&path).arg("-?").output() {
        Ok(_) => Some(path),
        Err(e) => {
            skip_official_with(&format!(
                "{} ({var}) cannot be executed here: {e}",
                path.display()
            ));
            None
        }
    }
}

/// RAR 7.x reads RAR4 but cannot produce or edit it. Only these operations
/// use the legacy writer; validation still goes through SA_OFFICIAL_UNRAR.
fn rar4_writer() -> Option<std::path::PathBuf> {
    if std::env::var_os("SA_OFFICIAL_RAR4").is_some() {
        official_tool("SA_OFFICIAL_RAR4")
    } else {
        // Preserve the single-writer setup for local callers using RAR 6.23.
        official_tool("SA_OFFICIAL_RAR")
    }
}

/// Official UNRAR (e.g. the rarlab Linux tarball's `unrar`) validates
/// archives produced by rar-rs with every new feature combination.
/// The official UnRAR console tools still decode RAR 1.5/2.x members (their
/// decoder table keeps unpack versions 15..36), so an env-gated `unrar t`
/// validates the legacy writers end-to-end. Gated on SA_OFFICIAL_UNRAR like
/// [`official_unrar_validates_our_feature_archives`].
#[test]
fn official_unrar_validates_old_format_writers() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    for version in [rar_rs::ArchiveVersion::V15, rar_rs::ArchiveVersion::V20] {
        let dir = make_temp_dir();
        let path = dir.path().join(format!("legacy-{version}.rar"));
        {
            let mut rar = rar_rs::ArchiveWriter::create_with(
                &path,
                rar_rs::WriterOptions::default().compression(version),
            )
            .unwrap_or_else(|e| panic!("create {version}: {e}"));
            let opts = rar_rs::EntryWriteOptions::new()
                .compression_level(rar_rs::CompressionLevel::try_from(5u8).unwrap());
            rar.add_bytes_with(
                "text.txt",
                &b"legacy writer unrar interop ".repeat(4000),
                opts,
            )
            .unwrap();
            let bin: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
            rar.add_bytes_with("bin.dat", &bin, opts).unwrap();
            rar.finish().unwrap();
        }
        let status = std::process::Command::new(&unrar)
            .arg("t")
            .arg("-idq")
            .arg(path.as_os_str())
            .status()
            .expect("spawn unrar");
        assert!(status.success(), "unrar t {version} failed");
    }
}

/// A solid RAR4 chain whose members carry `-mcx` x86 filters: the filtered
/// member's window holds the transformed bytes, so the member after it — and a
/// repeated filtered member matching that history — only decode if the
/// writer's window bookkeeping matches the official reader's. `unrar t`
/// decompresses every member and checks its CRC, which is exactly that gate.
#[test]
fn official_unrar_validates_solid_legacy_filter_chain() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let path = dir.path().join("solid-x86.rar");
    // x86-shaped: every call site encodes the same absolute target as a
    // relative displacement, which the E8/E8E9 transform makes constant.
    let mut x86 = Vec::new();
    let mut pos = 0usize;
    while pos < 96_000 {
        x86.push(0xE8);
        x86.extend_from_slice(&((0x60_0000i64 - pos as i64) as i32).to_le_bytes());
        x86.push(0x90);
        pos += 6;
    }
    {
        let mut rar = rar_rs::ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default()
                .compression(rar_rs::ArchiveVersion::V29)
                .solid_mode(rar_rs::SolidMode::Continuous)
                .filters({
                    rar_rs::FilterOptions {
                        x86: rar_rs::FilterMode::Forced,
                        ..Default::default()
                    }
                }),
        )
        .unwrap_or_else(|e| panic!("create solid RAR4 + -mcx: {e}"));
        let opts =
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3u8).unwrap());
        rar.add_bytes_with("first.exe", &x86, opts).unwrap();
        rar.add_bytes_with("second.exe", &x86, opts).unwrap();
        rar.finish().unwrap();
    }
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg("-idq")
        .arg(path.as_os_str())
        .status()
        .expect("spawn unrar");
    assert!(
        status.success(),
        "unrar t rejected the solid RAR4 + -mcx chain"
    );
}

/// A streamed (at or above 64 MiB) RAR 1.5 member is one incremental adaptive
/// stream whose bit stream continues across chunk boundaries, and `-p` XORs a
/// keystream over the streamed payload. Official UnRAR has to decode both.
#[test]
fn official_unrar_validates_streamed_legacy_large_members() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let src = dir.path().join("big15.bin");
    let block = b"streamed rar15 interop payload 0123456789abcdef\n";
    let mut content = Vec::with_capacity(64 * 1024 * 1024);
    while content.len() < 64 * 1024 * 1024 {
        content.extend_from_slice(block);
    }
    std::fs::write(&src, &content).unwrap();
    // Exercise V15's DOS directory bit alias even under a restrictive umask.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o664)).unwrap();
    }

    for (tag, password) in [("plain", None), ("encrypted", Some("streampw"))] {
        let path = dir.path().join(format!("big15-{tag}.rar"));
        let mut options = rar_rs::WriterOptions::default().compression(rar_rs::ArchiveVersion::V15);
        if let Some(password) = password {
            options = options.password(password);
        }
        let mut rar = rar_rs::ArchiveWriter::create_with(&path, options)
            .unwrap_or_else(|e| panic!("create {tag}: {e}"));
        let opts =
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(5u8).unwrap());
        rar.add_path_with(&src, opts).unwrap();
        rar.finish().unwrap();

        let mut command = std::process::Command::new(&unrar);
        command.arg("t").arg("-idq");
        if let Some(password) = password {
            command.arg(format!("-p{password}"));
        }
        let status = command.arg(path.as_os_str()).status().expect("spawn unrar");
        assert!(
            status.success(),
            "unrar t rejected the streamed v15 member ({tag})"
        );
    }
}

/// A streamed (at or above the threshold) RAR 1.3/1.4 member is compressed
/// into a spill and then split across volumes, with one cipher stream
/// continuing across the fragments and each fragment header carrying the
/// packed checksum rolled so far. Official UnRAR has to decode the set.
#[test]
fn official_unrar_validates_streamed_rar13_large_member() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let src = dir.path().join("big13.bin");
    let block = b"streamed rar13 interop payload 0123456789abcdef\n";
    let mut content = Vec::with_capacity(66 * 1024 * 1024);
    while content.len() < 66 * 1024 * 1024 {
        content.extend_from_slice(block);
    }
    std::fs::write(&src, &content).unwrap();
    let opts = EntryWriteOptions::new().compression_level(CompressionLevel::try_from(5u8).unwrap());

    // Learn the packed size so the volume size is guaranteed to split the
    // streamed payload.
    let probe = dir.path().join("probe13.rar");
    let mut writer = rar_rs::ArchiveWriter::create_with(
        &probe,
        rar_rs::WriterOptions::default().compression(rar_rs::ArchiveVersion::V14),
    )
    .unwrap();
    writer.add_path_with(&src, opts).unwrap();
    writer.finish().unwrap();
    let packed = {
        let archive = ArchiveReader::open(&probe).unwrap();
        let entries: Vec<_> = archive.entries().collect();
        assert_ne!(entries[0].method(), 0, "the large member must compress");
        entries[0].packed_size()
    };
    let volume_size = (packed / 3).clamp(64 * 1024, 4 * 1024 * 1024);

    let path = dir.path().join("big13-vols.rar");
    let mut writer = rar_rs::ArchiveWriter::create_with(
        &path,
        rar_rs::WriterOptions::default()
            .compression(rar_rs::ArchiveVersion::V14)
            .password("streampw")
            .volume_size(volume_size),
    )
    .unwrap();
    writer.add_path_with(&src, opts).unwrap();
    let report = writer.finish().unwrap();
    assert!(
        report.volume_paths().len() > 1,
        "expected a volume set, got {}",
        report.volume_paths().len()
    );

    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg("-idq")
        .arg("-pstreampw")
        .arg(path.as_os_str())
        .status()
        .expect("spawn unrar");
    assert!(status.success(), "unrar t rejected the streamed RAR13 set");

    let out = dir.path().join("out13");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(&unrar)
        .arg("x")
        .arg("-idq")
        .arg("-o+")
        .arg("-pstreampw")
        .arg(path.as_os_str())
        .arg(out.as_os_str())
        .status()
        .expect("spawn unrar");
    assert!(status.success(), "unrar x failed on the streamed RAR13 set");
    assert_eq!(
        std::fs::read(out.join("big13.bin")).unwrap(),
        content,
        "UnRAR must reassemble the streamed RAR13 member byte-identically"
    );
}

/// Header encryption puts an encrypted, 16-byte-padded copy of the file header
/// in front of every chunk, and a member past the 1 MiB size-field tier makes
/// that header three bytes wider: the volume budget has to count both. Official
/// UnRAR has to accept the set and reassemble the member.
#[test]
fn official_unrar_validates_header_encrypted_volumes_with_wide_headers() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let content: Vec<u8> = (0..1_500_000u32).map(|i| (i % 251) as u8).collect();
    let src = dir.path().join("wide.bin");
    std::fs::write(&src, &content).unwrap();

    let path = dir.path().join("hp-vols.rar");
    let mut writer = rar_rs::ArchiveWriter::create_with(
        &path,
        rar_rs::WriterOptions::default()
            .password("hppw")
            .encrypt_headers(true)
            .volume_size(256 * 1024),
    )
    .unwrap();
    writer
        .add_path_with(
            &src,
            EntryWriteOptions::new().compression_level(CompressionLevel::STORE),
        )
        .unwrap();
    let report = writer.finish().unwrap();
    assert!(
        report.volume_paths().len() > 3,
        "expected a volume set, got {}",
        report.volume_paths().len()
    );
    let first = report.volume_paths()[0].as_os_str().to_owned();

    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg("-idq")
        .arg("-phppw")
        .arg(&first)
        .status()
        .expect("spawn unrar");
    assert!(status.success(), "unrar t rejected the -hp volume set");

    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(&unrar)
        .arg("x")
        .arg("-idq")
        .arg("-o+")
        .arg("-phppw")
        .arg(&first)
        .arg(out.as_os_str())
        .status()
        .expect("spawn unrar");
    assert!(status.success(), "unrar x failed on the -hp volume set");
    assert_eq!(
        std::fs::read(out.join("wide.bin")).unwrap(),
        content,
        "UnRAR must reassemble the -hp volume set byte-identically"
    );
}

/// Every volume of a `-qo` set carries its own quick-open catalog, so
/// official UnRAR has to find the local copy of each file header and still
/// reassemble the member byte-identically.
#[test]
fn official_unrar_validates_quick_open_volumes() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let content: Vec<u8> = (0..900_000u32).map(|i| (i % 251) as u8).collect();
    let src = dir.path().join("qo.bin");
    std::fs::write(&src, &content).unwrap();

    let path = dir.path().join("qo-vols.rar");
    let mut writer = rar_rs::ArchiveWriter::create_with(
        &path,
        rar_rs::WriterOptions::default()
            .quick_open(true)
            .volume_size(64 * 1024),
    )
    .unwrap();
    writer
        .add_path_with(
            &src,
            EntryWriteOptions::new().compression_level(CompressionLevel::STORE),
        )
        .unwrap();
    let report = writer.finish().unwrap();
    assert!(
        report.volume_paths().len() > 3,
        "expected a volume set, got {}",
        report.volume_paths().len()
    );
    let first = report.volume_paths()[0].as_os_str().to_owned();

    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg("-idq")
        .arg(&first)
        .status()
        .expect("spawn unrar");
    assert!(status.success(), "unrar t rejected the -qo volume set");

    let out = dir.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(&unrar)
        .arg("x")
        .arg("-idq")
        .arg("-o+")
        .arg(&first)
        .arg(out.as_os_str())
        .status()
        .expect("spawn unrar");
    assert!(status.success(), "unrar x failed on the -qo volume set");
    assert_eq!(
        std::fs::read(out.join("qo.bin")).unwrap(),
        content,
        "UnRAR must reassemble the -qo volume set byte-identically"
    );
}

/// A solid RAR4 m5 archive whose members are all coded PPMd carries one model
/// across the chain: after the first member the encoder emits 0x87 continuing
/// headers instead of fresh 0xA7 models. Official UnRAR has to rebuild the
/// shared model and extract the members byte-identically.
#[test]
fn official_unrar_validates_solid_ppmd_chain() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    const VOCAB: [&str; 16] = [
        "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota", "kappa",
        "lambda", "mu", "nu", "xi", "omicron", "pi",
    ];
    // Word-random text: weak distance matches, strong context model, so every
    // member is coded PPMd and the chain really continues.
    let mut members = Vec::new();
    for chapter in 1..=4u64 {
        let mut state = 0x1234_5678u64 ^ (chapter * 0x9E37_79B9);
        let mut content = Vec::with_capacity(250_000);
        while content.len() < 250_000 {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            content.extend_from_slice(VOCAB[(state >> 33) as usize % VOCAB.len()].as_bytes());
            content.push(b' ');
        }
        members.push((format!("chap{chapter}.txt"), content));
    }

    let path = dir.path().join("solid-ppmd.rar");
    let mut rar = rar_rs::ArchiveWriter::create_with(
        &path,
        rar_rs::WriterOptions::default()
            .compression(rar_rs::ArchiveVersion::V29)
            .solid_mode(rar_rs::SolidMode::Continuous),
    )
    .unwrap_or_else(|e| panic!("create solid PPMd chain: {e}"));
    let opts = EntryWriteOptions::new().compression_level(CompressionLevel::try_from(5u8).unwrap());
    for (name, content) in &members {
        rar.add_bytes_with(name, content, opts).unwrap();
    }
    rar.finish().unwrap();

    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg("-idq")
        .arg(path.as_os_str())
        .status()
        .expect("spawn unrar");
    assert!(status.success(), "unrar t rejected the solid PPMd chain");

    let out = dir.path().join("out-ppmd");
    std::fs::create_dir_all(&out).unwrap();
    let status = std::process::Command::new(&unrar)
        .arg("x")
        .arg("-idq")
        .arg("-o+")
        .arg(path.as_os_str())
        .arg(out.as_os_str())
        .status()
        .expect("spawn unrar");
    assert!(status.success(), "unrar x failed on the solid PPMd chain");
    for (name, content) in &members {
        assert_eq!(
            &std::fs::read(out.join(name)).unwrap(),
            content,
            "UnRAR must rebuild the shared PPMd model for {name}"
        );
    }
}

#[test]
#[allow(clippy::type_complexity)]
fn official_unrar_validates_our_feature_archives() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let rar = official_tool("SA_OFFICIAL_RAR");
    let dir = make_temp_dir();
    let a = b"official interop solid content ".repeat(3000);
    let b = b"different solid member content ".repeat(2500);

    let cases: Vec<(
        String,
        rar_rs::WriterOptions,
        Option<&str>,
        Vec<(String, Vec<u8>)>,
    )> = vec![
        (
            "plain".into(),
            rar_rs::WriterOptions::default(),
            None,
            vec![("f1.bin".into(), a.clone()), ("f2.bin".into(), b.clone())],
        ),
        (
            "solid-qo-blake2".into(),
            rar_rs::WriterOptions::default()
                .solid_mode(rar_rs::SolidMode::Continuous)
                .quick_open(true)
                .blake2(true),
            None,
            vec![("f1.bin".into(), a.clone()), ("f2.bin".into(), b.clone())],
        ),
        (
            "encrypted".into(),
            rar_rs::WriterOptions::default().password("s3cret"),
            Some("s3cret"),
            vec![("f1.bin".into(), a.clone())],
        ),
        (
            "headers-recovery".into(),
            rar_rs::WriterOptions::default()
                .password("s3cret")
                .encrypt_headers(true)
                .recovery_percent(10),
            Some("s3cret"),
            vec![("f1.bin".into(), a.clone())],
        ),
    ];

    for (name, opts, password, entries) in cases {
        let path = dir.path().join(format!("{name}.rar"));
        {
            let mut rar = rar_rs::ArchiveWriter::create_with(&path, opts).unwrap();
            for (n, data) in &entries {
                rar.add_bytes_with(
                    n,
                    data,
                    EntryWriteOptions::new()
                        .compression_level(CompressionLevel::try_from(3).unwrap()),
                )
                .unwrap();
            }
            rar.finish().unwrap();
        }
        let password_flag = if let Some(pw) = password {
            vec![format!("-p{pw}")]
        } else {
            vec![]
        };
        let status = std::process::Command::new(&unrar)
            .arg("t")
            .args(&password_flag)
            .arg(&path)
            .status()
            .expect("run official unrar");
        assert!(status.success(), "official unrar rejected {name}: {status}");
    }

    // End-to-end recovery-record validation: official `rar r` must be able
    // to repair a corrupted archive using our inline recovery record.
    if let Some(rar) = &rar {
        let payload: Vec<u8> = (0..2 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
        let rr = dir.path().join("rr.rar");
        {
            let mut ar = rar_rs::ArchiveWriter::create_with(
                &rr,
                rar_rs::WriterOptions::default().recovery_percent(10),
            )
            .unwrap();
            ar.add_bytes_with(
                "payload.bin",
                &payload,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
            )
            .unwrap();
            ar.finish().unwrap();
        }
        let status = std::process::Command::new(&unrar)
            .arg("t")
            .arg(&rr)
            .status()
            .unwrap();
        assert!(
            status.success(),
            "official unrar rejected the recovery archive"
        );

        // Corrupt a small region inside the protected file data (well
        // within the 10% recovery capacity).
        let mut bytes = std::fs::read(&rr).unwrap();
        let data_off = first_file_data_offset(&bytes);
        for (i, byte) in bytes[data_off + 5..data_off + 13].iter_mut().enumerate() {
            *byte ^= (i as u8).wrapping_add(0xA5);
        }
        std::fs::write(&rr, &bytes).unwrap();

        let status = std::process::Command::new(rar)
            .args(["r", "-idq"])
            .arg(&rr)
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(
            status.success(),
            "official rar could not repair our recovery record"
        );

        // WinRAR writes the repaired archive as `fixed.<name>.rar`.
        let fixed = dir.path().join(format!(
            "fixed.{}",
            rr.file_name().unwrap().to_string_lossy()
        ));
        assert!(fixed.exists(), "official rar did not produce {fixed:?}");
        let status = std::process::Command::new(&unrar)
            .arg("t")
            .arg(&fixed)
            .status()
            .unwrap();
        assert!(
            status.success(),
            "repaired archive still fails official unrar test"
        );

        let mut ar = rar_rs::ArchiveReader::open(&fixed).unwrap();
        let payload_id = ar.unique_entry("payload.bin").unwrap();
        assert_eq!(ar.read_entry(payload_id).unwrap(), payload);

        // Recovery volumes: official `rar rc` must reconstruct a deleted
        // volume from our `.rev` files.
        let mut rng_state = 0x9E3779B97F4A7C15u64;
        let vol_payload: Vec<u8> = (0..2500 * 1024)
            .map(|_| {
                rng_state ^= rng_state >> 12;
                rng_state ^= rng_state << 25;
                rng_state ^= rng_state >> 27;
                (rng_state.wrapping_mul(0x2545F4914F6CDD1D) >> 32) as u8
            })
            .collect();
        let multi = dir.path().join("multi.part1.rar");
        {
            let mut ar = rar_rs::ArchiveWriter::create_with(
                &multi,
                rar_rs::WriterOptions::default()
                    .volume_size(1024 * 1000)
                    .recovery_volume_count(2),
            )
            .unwrap();
            ar.add_bytes_with(
                "big.bin",
                &vol_payload,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
            )
            .unwrap();
            ar.finish().unwrap();
        }
        let part2 = dir.path().join("multi.part2.rar");
        let part2_bytes = std::fs::read(&part2).unwrap();
        std::fs::remove_file(&part2).unwrap();
        let status = std::process::Command::new(rar)
            .args(["rc", "-idq"])
            .arg(&multi)
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success(), "official rar rc failed");
        assert!(
            part2.exists(),
            "official rar rc did not reconstruct multi.part2.rar"
        );
        assert_eq!(
            std::fs::read(&part2).unwrap(),
            part2_bytes,
            "reconstructed volume differs from the original"
        );
        let status = std::process::Command::new(&unrar)
            .arg("t")
            .arg(&multi)
            .status()
            .unwrap();
        assert!(
            status.success(),
            "reconstructed volume set fails unrar test"
        );
        let mut ar = rar_rs::ArchiveReader::open(&multi).unwrap();
        let big_id = ar.unique_entry("big.bin").unwrap();
        assert_eq!(ar.read_entry(big_id).unwrap(), vol_payload);
    }
}

/// RAR5 sizes its inline recovery record as a percent of the data shards and,
/// like WinRAR, does NOT cap it at the data-shard count: `-rr150` writes 300
/// recovery shards over 200 data shards, so the parity exceeds the data. Both
/// directions must interoperate.
#[test]
fn official_unrar_validates_above_hundred_percent_recovery() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let Some(rar) = official_tool("SA_OFFICIAL_RAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let payload: Vec<u8> = (0..2 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(dir.path().join("payload.bin"), &payload).unwrap();

    // Ours at 150%: official unrar validates it, and official `rar r` repairs a
    // corrupted copy using the over-100% record.
    let ours = dir.path().join("ours150.rar");
    {
        let mut ar = rar_rs::ArchiveWriter::create_with(
            &ours,
            rar_rs::WriterOptions::default().recovery_percent(150),
        )
        .unwrap();
        ar.add_bytes_with("payload.bin", &payload, EntryWriteOptions::new())
            .unwrap();
        ar.finish().unwrap();
    }
    assert!(
        std::process::Command::new(&unrar)
            .arg("t")
            .arg(&ours)
            .status()
            .unwrap()
            .success(),
        "official unrar rejected our 150% recovery archive"
    );
    let mut bytes = std::fs::read(&ours).unwrap();
    let data_off = first_file_data_offset(&bytes);
    for (i, byte) in bytes[data_off + 5..data_off + 13].iter_mut().enumerate() {
        *byte ^= (i as u8).wrapping_add(0xA5);
    }
    std::fs::write(&ours, &bytes).unwrap();
    assert!(
        std::process::Command::new(&rar)
            .args(["r", "-idq"])
            .arg(&ours)
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success(),
        "official rar could not repair our 150% recovery record"
    );
    let fixed = dir.path().join(format!(
        "fixed.{}",
        ours.file_name().unwrap().to_string_lossy()
    ));
    assert!(fixed.exists(), "official rar did not produce {fixed:?}");
    assert!(
        std::process::Command::new(&unrar)
            .arg("t")
            .arg(&fixed)
            .status()
            .unwrap()
            .success(),
        "repaired 150% archive still fails official unrar test"
    );

    // Official at 150%: we read it, and our repair restores a corrupted copy.
    let official = dir.path().join("official150.rar");
    assert!(
        std::process::Command::new(&rar)
            .args(["a", "-idq", "-m0", "-rr150"])
            .arg(&official)
            .arg("payload.bin")
            .current_dir(dir.path())
            .status()
            .unwrap()
            .success(),
        "official rar could not create a 150% recovery archive"
    );
    let mut reader = rar_rs::ArchiveReader::open(&official).unwrap();
    let id = reader.unique_entry("payload.bin").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), payload);
    let mut obytes = std::fs::read(&official).unwrap();
    let o_off = first_file_data_offset(&obytes);
    for (i, byte) in obytes[o_off + 5..o_off + 13].iter_mut().enumerate() {
        *byte ^= (i as u8).wrapping_add(0x5A);
    }
    std::fs::write(&official, &obytes).unwrap();
    let repaired = dir.path().join("repaired-official.rar");
    assert!(
        rar_rs::repair_archive(&official, &repaired)
            .unwrap()
            .is_repaired()
    );
    let mut reader = rar_rs::ArchiveReader::open(&repaired).unwrap();
    let id = reader.unique_entry("payload.bin").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), payload);
}

/// rar-rs reads archives created by the official RAR binary (solid,
/// BLAKE2sp, header encryption, recovery records).
#[test]
fn our_unrar_reads_official_archives() {
    let Some(rar) = official_tool("SA_OFFICIAL_RAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let a: Vec<u8> = b"official rar solid content "
        .iter()
        .cycle()
        .take(300_000)
        .copied()
        .collect();
    let b: Vec<u8> = b"second file content "
        .iter()
        .cycle()
        .take(200_000)
        .copied()
        .collect();
    std::fs::write(src.join("a.bin"), &a).unwrap();
    std::fs::write(src.join("b.bin"), &b).unwrap();

    // Solid + BLAKE2sp.
    let solid = dir.path().join("official-solid.rar");
    let status = std::process::Command::new(&rar)
        .args(["a", "-s", "-htb", "-idq"])
        .arg(&solid)
        .arg("src")
        .current_dir(dir.path())
        .status()
        .expect("run official rar");
    assert!(status.success(), "official rar solid creation failed");
    let mut ar = rar_rs::ArchiveReader::open(&solid).unwrap();
    let a_id = ar.unique_entry("src/a.bin").unwrap();
    assert_eq!(ar.read_entry(a_id).unwrap(), a);
    let b_id = ar.unique_entry("src/b.bin").unwrap();
    assert_eq!(ar.read_entry(b_id).unwrap(), b);

    // Header-encrypted + file-level encryption with BLAKE2sp.
    let enc = dir.path().join("official-enc.rar");
    let status = std::process::Command::new(&rar)
        .args(["a", "-ppw", "-hp", "-htb", "-idq"])
        .arg(&enc)
        .arg("src")
        .current_dir(dir.path())
        .status()
        .expect("run official rar");
    assert!(status.success(), "official rar encrypted creation failed");
    let mut ar =
        rar_rs::ArchiveReader::open_with(&enc, rar_rs::OpenOptions::new().password("pw")).unwrap();
    let a_id = ar.unique_entry("src/a.bin").unwrap();
    assert_eq!(ar.read_entry(a_id).unwrap(), a);
    let b_id = ar.unique_entry("src/b.bin").unwrap();
    assert_eq!(ar.read_entry(b_id).unwrap(), b);
}

/// Official UNRAR validates archives produced by `delete`, and rar-rs
/// reads archives modified by the official `rar d`.
#[test]
fn official_unrar_validates_deleted_archives() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let rar_bin = official_tool("SA_OFFICIAL_RAR");
    let dir = make_temp_dir();
    let a = compressible(11, 60_000);
    let b = compressible(12, 60_000);
    let c = compressible(13, 60_000);

    let cases: Vec<(String, rar_rs::WriterOptions, Option<&str>)> = vec![
        ("plain".into(), rar_rs::WriterOptions::default(), None),
        (
            "solid-qo".into(),
            rar_rs::WriterOptions::default()
                .solid_mode(rar_rs::SolidMode::Continuous)
                .quick_open(true),
            None,
        ),
        (
            "encrypted".into(),
            rar_rs::WriterOptions::default().password("s3cret"),
            Some("s3cret"),
        ),
        (
            "headers".into(),
            rar_rs::WriterOptions::default()
                .password("s3cret")
                .encrypt_headers(true),
            Some("s3cret"),
        ),
    ];
    for (name, opts, password) in cases {
        let path = dir.path().join(format!("del-{name}.rar"));
        {
            let mut rar = rar_rs::ArchiveWriter::create_with(&path, opts).unwrap();
            rar.add_bytes_with(
                "a.bin",
                &a,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
            )
            .unwrap();
            rar.add_bytes_with(
                "b.bin",
                &b,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
            )
            .unwrap();
            rar.add_bytes_with(
                "c.bin",
                &c,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
            )
            .unwrap();
            rar.finish().unwrap();
        }
        let password_flag = password
            .map(|pw| vec![format!("-p{pw}")])
            .unwrap_or_default();
        let mut rar = match password {
            Some(pw) => rar_rs::ArchiveEditor::open_with_password(&path, pw).unwrap(),
            None => rar_rs::ArchiveEditor::open(&path).unwrap(),
        };
        let b_name = rar.unique_entry("b.bin").unwrap();
        rar.delete_entries(&[b_name]).unwrap();
        let status = std::process::Command::new(&unrar)
            .arg("t")
            .args(&password_flag)
            .arg(&path)
            .status()
            .expect("run official unrar");
        assert!(status.success(), "official unrar rejected del-{name}");

        // Content still correct through our own reader.
        let mut rar = match password {
            Some(pw) => {
                rar_rs::ArchiveReader::open_with(&path, rar_rs::OpenOptions::new().password(pw))
                    .unwrap()
            }
            None => rar_rs::ArchiveReader::open(&path).unwrap(),
        };
        let a_id = rar.unique_entry("a.bin").unwrap();
        assert_eq!(rar.read_entry(a_id).unwrap(), a);
        let c_id = rar.unique_entry("c.bin").unwrap();
        assert_eq!(rar.read_entry(c_id).unwrap(), c);
    }

    // Multi-volume solid delete: the surviving chain is recompressed across
    // the volume set; the official tool must read the rewritten set.
    {
        let path = dir.path().join("del-mv-solid.rar");
        let payloads: Vec<Vec<u8>> = [0xA1u64, 0xB2, 0xC3]
            .iter()
            .map(|seed| {
                let mut state = *seed | 1;
                let mut block = vec![0u8; 4096];
                for byte in block.iter_mut() {
                    state ^= state >> 12;
                    state ^= state << 25;
                    state ^= state >> 27;
                    *byte = (state.wrapping_mul(0x2545F4914F6CDD1D) >> 32) as u8;
                }
                block.iter().copied().cycle().take(256 * 1024).collect()
            })
            .collect();
        {
            let mut rar = rar_rs::ArchiveWriter::create_with(
                &path,
                rar_rs::WriterOptions::default()
                    .solid_mode(rar_rs::SolidMode::Continuous)
                    .volume_size(8 * 1024),
            )
            .unwrap();
            let level =
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(1).unwrap());
            for (index, payload) in payloads.iter().enumerate() {
                rar.add_bytes_with(&format!("m{index}.bin"), payload, level)
                    .unwrap();
            }
            rar.finish().unwrap();
        }
        let before = rar_rs::discover_volumes(&path);
        assert!(before.len() >= 2, "precondition: multi-volume set");

        let mut editor = rar_rs::ArchiveEditor::open(&before[0]).unwrap();
        let middle = editor.unique_entry("m1.bin").unwrap();
        editor.delete_entries(&[middle]).unwrap();
        drop(editor);

        let volumes = rar_rs::discover_volumes(&path);
        let status = std::process::Command::new(&unrar)
            .arg("t")
            .arg(&volumes[0])
            .status()
            .expect("run official unrar");
        assert!(status.success(), "official unrar rejected del-mv-solid");

        let mut rar = rar_rs::ArchiveReader::open(&volumes[0]).unwrap();
        let first = rar.unique_entry("m0.bin").unwrap();
        assert_eq!(rar.read_entry(first).unwrap(), payloads[0]);
        let last = rar.unique_entry("m2.bin").unwrap();
        assert_eq!(rar.read_entry(last).unwrap(), payloads[2]);
    }

    // Reverse direction: the official `rar d` modifies a rar-rs archive,
    // and rar-rs reads the result.
    if let Some(rar_bin) = &rar_bin {
        let path = dir.path().join("del-by-official.rar");
        {
            let mut rar =
                rar_rs::ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default())
                    .unwrap();
            rar.add_bytes_with(
                "a.bin",
                &a,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
            )
            .unwrap();
            rar.add_bytes_with(
                "b.bin",
                &b,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
            )
            .unwrap();
            rar.add_bytes_with(
                "c.bin",
                &c,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
            )
            .unwrap();
            rar.finish().unwrap();
        }
        let status = std::process::Command::new(rar_bin)
            .args(["d", "-idq"])
            .arg(&path)
            .arg("b.bin")
            .status()
            .expect("run official rar d");
        assert!(status.success(), "official rar d failed");
        let mut rar = rar_rs::ArchiveReader::open(&path).unwrap();
        assert_eq!(
            rar.entries()
                .map(|e| e.name().to_string())
                .collect::<Vec<String>>(),
            ["a.bin", "c.bin"]
        );
        let a_id = rar.unique_entry("a.bin").unwrap();
        assert_eq!(rar.read_entry(a_id).unwrap(), a);
        let c_id = rar.unique_entry("c.bin").unwrap();
        assert_eq!(rar.read_entry(c_id).unwrap(), c);
    }
}

// ── Append / lock / recovery-record commands ────────────────────────────────

/// Official `rar` creates archives for the modification commands, and the
/// official tools validate every result.
#[test]
fn official_tools_validate_modified_archives() {
    let Some(rar_bin) = official_tool("SA_OFFICIAL_RAR") else {
        return skip_official();
    };
    let unrar = official_tool("SA_OFFICIAL_UNRAR").unwrap_or(rar_bin.clone());
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let a: Vec<u8> = b"append interop payload ".repeat(3_000);
    let b: Vec<u8> = b"second interop member ".repeat(2_500);
    std::fs::write(src.join("a.bin"), &a).unwrap();
    std::fs::write(src.join("b.bin"), &b).unwrap();

    // Our append on a rar-created archive (with a quick-open record).
    let path = dir.path().join("append.rar");
    let status = std::process::Command::new(&rar_bin)
        .args(["a", "-m3", "-qo", "-idq"])
        .arg(&path)
        .arg(src.join("a.bin"))
        .status()
        .unwrap();
    assert!(status.success());
    {
        let mut rar = rar_rs::ArchiveWriter::append(&path).unwrap();
        rar.add_path_with(
            src.join("b.bin"),
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
        )
        .unwrap();
        rar.finish().unwrap();
    }
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success(), "unrar rejected appended archive");
    let mut rar = rar_rs::ArchiveReader::open(&path).unwrap();
    let names: Vec<String> = rar.entries().map(|e| e.name().to_string()).collect();
    // The official rar stored the first member with its relative path.
    let a_name = names
        .iter()
        .find(|n| n.ends_with("src/a.bin"))
        .expect("first member")
        .to_string();
    assert!(names.contains(&"b.bin".to_string()), "{:?}", names);
    let a_id = rar.unique_entry(&a_name).unwrap();
    assert_eq!(rar.read_entry(a_id).unwrap(), a);
    let b_id = rar.unique_entry("b.bin").unwrap();
    assert_eq!(rar.read_entry(b_id).unwrap(), b);

    // Our delete on a rar-created multi-volume archive (the official CLI
    // refuses to modify multi-volume archives itself).
    let mv = dir.path().join("mv.rar");
    let payload: Vec<u8> = (0..120_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(src.join("big.bin"), &payload).unwrap();
    let small = src.join("small.bin");
    std::fs::write(&small, b"small member").unwrap();
    let status = std::process::Command::new(&rar_bin)
        .args(["a", "-m0", "-v100k", "-idq"])
        .arg(&mv)
        .arg(src.join("big.bin"))
        .arg(&small)
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let volumes = rar_rs::discover_volumes(&mv);
    assert!(volumes.len() > 1, "precondition: multi-volume set");

    // Delete the small member from the rar-created volumes (the official
    // CLI refuses to modify multi-volume archives itself).
    let mut rar = rar_rs::ArchiveEditor::open(&volumes[0]).unwrap();
    let delete_ids: Vec<_> = rar
        .entries()
        .filter(|e| !e.name().ends_with("big.bin"))
        .map(|e| e.id())
        .collect();
    assert!(!delete_ids.is_empty(), "small member not found");
    rar.delete_entries(&delete_ids).unwrap();
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&volumes[0])
        .status()
        .unwrap();
    assert!(status.success(), "unrar rejected rewritten volumes");
    let mut rar = rar_rs::ArchiveReader::open(&volumes[0]).unwrap();
    let big_name = rar
        .entries()
        .find(|e| e.name().ends_with("big.bin"))
        .unwrap()
        .name()
        .to_string();
    let big_id = rar.unique_entry(&big_name).unwrap();
    assert_eq!(rar.read_entry(big_id).unwrap(), payload);
}

// ── Rename ──────────────────────────────────────────────────────────────────

/// Official `rar rn` on rar-rs archives must stay readable, and rar-rs
/// must read archives renamed by the official tool.
#[test]
fn official_rename_cross_validation() {
    let Some(rar_bin) = official_tool("SA_OFFICIAL_RAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let a: Vec<u8> = b"rename interop payload ".repeat(2_000);
    let b: Vec<u8> = b"second member ".repeat(1_500);
    std::fs::write(src.join("a.bin"), &a).unwrap();
    std::fs::write(src.join("b.bin"), &b).unwrap();

    // Official rar renames our archive.
    let path = dir.path().join("rn.rar");
    {
        let mut rar =
            rar_rs::ArchiveWriter::create_with(&path, rar_rs::WriterOptions::default()).unwrap();
        rar.add_path_with(
            src.join("a.bin"),
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
        )
        .unwrap();
        rar.add_path_with(
            src.join("b.bin"),
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
        )
        .unwrap();
        rar.finish().unwrap();
    }
    let status = std::process::Command::new(&rar_bin)
        .args(["rn", "-idq"])
        .arg(&path)
        .arg("a.bin")
        .arg("z.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "official rar rn failed");
    let mut rar = rar_rs::ArchiveReader::open(&path).unwrap();
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<String>>(),
        ["z.bin", "b.bin"]
    );
    let z_id = rar.unique_entry("z.bin").unwrap();
    assert_eq!(rar.read_entry(z_id).unwrap(), a);

    // Our rename on an official archive.
    let path2 = dir.path().join("rn2.rar");
    let status = std::process::Command::new(&rar_bin)
        .args(["a", "-m3", "-idq"])
        .arg(&path2)
        .arg(src.join("a.bin"))
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let mut rar = rar_rs::ArchiveEditor::open(&path2).unwrap();
    let a_id = rar
        .entries()
        .find(|e| e.name().ends_with("a.bin"))
        .unwrap()
        .id();
    rar.rename_entries(&[(a_id, "w.bin".to_string())]).unwrap();
    let unrar = official_tool("SA_OFFICIAL_UNRAR").unwrap_or(rar_bin.clone());
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&path2)
        .status()
        .unwrap();
    assert!(status.success(), "unrar rejected our renamed archive");
    let mut rar = rar_rs::ArchiveReader::open(&path2).unwrap();
    assert_eq!(
        rar.entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<String>>(),
        ["w.bin"]
    );
    let w_id = rar.unique_entry("w.bin").unwrap();
    assert_eq!(rar.read_entry(w_id).unwrap(), a);
}

// ── Repair / rebuild volumes / comments ─────────────────────────────────────

/// Official `rar r` and `rar rc` produce/consume the same artifacts, and
/// our repair/rebuild reads official archives.
#[test]
fn official_repair_and_rebuild_cross_validation() {
    let Some(rar_bin) = official_tool("SA_OFFICIAL_RAR") else {
        return skip_official();
    };
    let unrar = official_tool("SA_OFFICIAL_UNRAR").unwrap_or(rar_bin.clone());
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let payload: Vec<u8> = (0..150_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(src.join("big.bin"), &payload).unwrap();

    // Our repair on a rar-created damaged RR archive.
    let path = dir.path().join("rep.rar");
    // Stored (incompressible) so the protected member data dominates the
    // archive and the damage below lands inside it, not in the parity.
    let status = std::process::Command::new(&rar_bin)
        .args(["a", "-m0", "-rr10", "-idq"])
        .arg(&path)
        .arg(src.join("big.bin"))
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let good = std::fs::read(&path).unwrap();
    let mut damaged = good.clone();
    for pos in [500usize, 520, 540] {
        damaged[pos] ^= 0xA5;
    }
    let repaired = rar_rs::repair_archive_bytes(&damaged).unwrap();
    assert_eq!(repaired, good, "byte-identical repair of rar archive");
    std::fs::write(dir.path().join("repaired.rar"), &repaired).unwrap();
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(dir.path().join("repaired.rar"))
        .status()
        .unwrap();
    assert!(status.success(), "unrar rejected our repaired archive");

    // Our rc on a rar-created volume set with .rev files.
    let mv = dir.path().join("mv.rar");
    let status = std::process::Command::new(&rar_bin)
        .args(["a", "-m0", "-v100k", "-rv2", "-idq"])
        .arg(&mv)
        .arg(src.join("big.bin"))
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let volumes = rar_rs::discover_volumes(&mv);
    assert!(volumes.len() > 1, "precondition: multi-volume set");
    std::fs::remove_file(&volumes[1]).unwrap();
    let rebuilt = rar_rs::rebuild_missing_volumes(&volumes[0]).unwrap();
    assert_eq!(rebuilt.len(), 1);
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&volumes[0])
        .status()
        .unwrap();
    assert!(status.success(), "unrar rejected the rebuilt volume set");
    let mut rar = rar_rs::ArchiveReader::open(&volumes[0]).unwrap();
    let big_name = rar
        .entries()
        .find(|e| e.name().ends_with("big.bin"))
        .unwrap()
        .name()
        .to_string();
    let big_id = rar.unique_entry(&big_name).unwrap();
    assert_eq!(rar.read_entry(big_id).unwrap(), payload);
}

// ── SFX ─────────────────────────────────────────────────────────────────────

/// Official SFX archives are readable, and the official tools validate our
/// SFX output (env-gated).
#[test]
fn official_sfx_cross_validation() {
    let Some(rar_bin) = official_tool("SA_OFFICIAL_RAR") else {
        return skip_official();
    };
    let unrar = official_tool("SA_OFFICIAL_UNRAR").unwrap_or(rar_bin.clone());
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let payload: Vec<u8> = (0..50_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(src.join("a.bin"), &payload).unwrap();

    // Our reader on an official SFX archive. Official `rar s` names the result
    // after the archive with the platform's executable spelling: `.exe` on
    // Windows, `.sfx` elsewhere.
    let sfx_name = if cfg!(windows) { "off.exe" } else { "off.sfx" };
    let sfx = dir.path().join(sfx_name);
    std::fs::write(src.join("c.bin"), b"second member").unwrap();
    let status = std::process::Command::new(&rar_bin)
        .args(["a", "-m3", "-idq"])
        .arg(dir.path().join("off.rar"))
        .arg(src.join("a.bin"))
        .arg(src.join("c.bin"))
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    // Official `rar s` needs an SFX module. Resolve it portably: an env
    // override (SA_OFFICIAL_SFX) or `default.sfx` next to the official rar
    // binary (the Linux rar tarball ships one).
    let sfx_module = std::env::var_os("SA_OFFICIAL_SFX")
        .map(std::path::PathBuf::from)
        .filter(|p| p.exists())
        .or_else(|| {
            std::path::Path::new(&rar_bin)
                .parent()
                .map(|dir| dir.join("default.sfx"))
                .filter(|p| p.exists())
        });
    let Some(sfx_module) = sfx_module else {
        // No official SFX module available: skip with a visible marker (and
        // fail under SA_REQUIRE_OFFICIAL) instead of silently passing.
        return skip_official_with(
            "official SFX module not found: set SA_OFFICIAL_SFX or place default.sfx next to the \
             official rar binary",
        );
    };
    let status = std::process::Command::new(&rar_bin)
        .arg("s")
        .arg(format!("-sfx{}", sfx_module.display()))
        .arg("-idq")
        .arg(dir.path().join("off.rar"))
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success(), "official rar s failed");
    assert!(sfx.exists());
    let mut rar = rar_rs::ArchiveReader::open(&sfx).unwrap();
    let a_id = rar
        .entries()
        .find(|e| e.name().ends_with("a.bin"))
        .unwrap()
        .id();
    assert_eq!(rar.read_entry(a_id).unwrap(), payload);
    // Our delete on the official SFX archive keeps the stub.
    let mut rar = rar_rs::ArchiveEditor::open(&sfx).unwrap();
    let a_id = rar
        .entries()
        .find(|e| e.name().ends_with("a.bin"))
        .unwrap()
        .id();
    rar.delete_entries(&[a_id]).unwrap();
    let data = std::fs::read(&sfx).unwrap();
    let stub_len = rar_rs::sfx_offset_of(&data).unwrap();
    assert!(stub_len > 0, "stub preserved");

    // Official unrar validates a stub-prefixed rar-rs archive.
    let ours = dir.path().join("ours.rar");
    {
        let mut ar =
            rar_rs::ArchiveWriter::create_with(&ours, rar_rs::WriterOptions::default()).unwrap();
        ar.add_bytes_with(
            "b.bin",
            &payload,
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
        )
        .unwrap();
        ar.finish().unwrap();
    }
    let plain = std::fs::read(&ours).unwrap();
    let ours_sfx = dir.path().join("ours.sfx");
    std::fs::write(&ours_sfx, with_stub(&plain, 8 * 1024)).unwrap();
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&ours_sfx)
        .status()
        .unwrap();
    assert!(status.success(), "unrar rejected our stub-prefixed archive");
}

// ── Redirection records (symlinks / hardlinks) ──────────────────────────────

/// Redirect entries created by rar-rs must be readable by the official
/// tools, and rar-created symlink archives must extract the same tree
/// (env-gated). Unix-only: creating the source symlink needs `symlink(2)`.
#[test]
#[cfg(unix)]
fn official_redirection_cross_validation() {
    let Some(rar_bin) = official_tool("SA_OFFICIAL_RAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("target.txt"), b"target content").unwrap();
    std::os::unix::fs::symlink("target.txt", src.join("lnk.txt")).unwrap();

    // rar -ol stores the link; our extract recreates it.
    let path = dir.path().join("links.rar");
    let status = std::process::Command::new(&rar_bin)
        .args(["a", "-m0", "-ol", "-idq"])
        .arg(&path)
        .arg("src/target.txt")
        .arg("src/lnk.txt")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let out = dir.path().join("out");
    {
        let mut rar = rar_rs::ArchiveReader::open(&path).unwrap();
        rar.extract_all_with(&out, rar_rs::ExtractOptions::default())
            .unwrap();
    }
    let link = std::fs::read_link(out.join("src/lnk.txt")).unwrap();
    assert_eq!(link, std::path::Path::new("target.txt"));

    // rar-rs redirect entries must be valid for the official unrar.
    let ours = dir.path().join("ours.rar");
    {
        let mut ar =
            rar_rs::ArchiveWriter::create_with(&ours, rar_rs::WriterOptions::default()).unwrap();
        ar.add_bytes_with(
            "target.txt",
            b"target content",
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
        )
        .unwrap();
        ar.add_redirect(RedirectMember::new(
            "lnk.txt",
            RedirectType::UnixSymlink,
            "target.txt",
        ))
        .unwrap();
        ar.finish().unwrap();
    }
    let unrar = official_tool("SA_OFFICIAL_UNRAR").unwrap_or(rar_bin.clone());
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&ours)
        .status()
        .unwrap();
    assert!(status.success(), "unrar rejected our redirect archive");
    let out2 = dir.path().join("out2");
    std::fs::create_dir_all(&out2).unwrap();
    let status = std::process::Command::new(&unrar)
        .args(["x", "-ol", "-o+"])
        .arg(&ours)
        .arg(&out2)
        .status()
        .unwrap();
    assert!(status.success(), "unrar failed to extract our redirects");
    let link = std::fs::read_link(out2.join("lnk.txt")).unwrap();
    assert_eq!(link, std::path::Path::new("target.txt"));
}

// ── CLI behavior tests moved to the `rar-cli` crate ─────────────────────
// (tests/cli_behavior.rs): everything that drives the built `rar`/`unrar`
// binaries via `CARGO_BIN_EXE_*` now lives next to them.

// ── Extra records: nanosecond time, owner/group, version ────────────────────

/// The official `rar` writes FILE_TIME and OWNER records that we parse;
/// our FILE_TIME output must be readable by the official unrar (env-gated).
#[test]
fn official_time_and_owner_cross_validation() {
    let Some(rar_bin) = official_tool("SA_OFFICIAL_RAR") else {
        return skip_official();
    };
    let unrar = official_tool("SA_OFFICIAL_UNRAR").unwrap_or(rar_bin.clone());
    let dir = make_temp_dir();
    let src = dir.path().join("ns.bin");
    std::fs::write(&src, b"ns").unwrap();
    let target = std::time::UNIX_EPOCH + std::time::Duration::new(1_700_000_000, 123_456_789);
    let times = std::fs::FileTimes::new().set_modified(target);
    std::fs::File::options()
        .write(true)
        .open(&src)
        .unwrap()
        .set_times(times)
        .unwrap();

    // Official archive with -ow (owner record) and sub-second mtime.
    let path = dir.path().join("off.rar");
    let status = std::process::Command::new(&rar_bin)
        .args(["a", "-m0", "-ow", "-idq"])
        .arg(&path)
        .arg("ns.bin")
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let rar = rar_rs::ArchiveReader::open(&path).unwrap();
    let entry = rar.entry(rar.unique_entry("ns.bin").unwrap()).unwrap();
    // The official rar stores the on-disk timestamp, which NTFS quantizes
    // to 100 ns; compare against the actual disk value, not the request.
    let disk_ns = std::fs::metadata(&src)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    assert_eq!(entry.raw_mtime_ns(), Some(disk_ns));
    // `-ow` (save owner/group) is a POSIX option: the Unix rar stores an
    // owner record (assert Some), while the Windows rar ignores it (assert
    // None so the platform mismatch is visible, not silently skipped).
    #[cfg(unix)]
    assert!(entry.owner().is_some(), "owner record must be parsed");
    #[cfg(not(unix))]
    assert_eq!(
        entry.owner(),
        None,
        "Windows rar ignores -ow; no owner record is expected"
    );

    // Our ns-mtime archive must be readable by the official unrar.
    let ours = dir.path().join("ours.rar");
    {
        let mut ar =
            rar_rs::ArchiveWriter::create_with(&ours, rar_rs::WriterOptions::default()).unwrap();
        ar.add_path_with(
            &src,
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
        )
        .unwrap();
        ar.finish().unwrap();
    }
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&ours)
        .status()
        .unwrap();
    assert!(status.success(), "unrar rejected our ns-mtime archive");
}

/// WinRAR 6.23 (the last RAR4-producing official release) must accept a
/// RAR4 archive edited by our stage-A header ops: an inline NEWSUB recovery
/// record added by `rar rr` semantics, a byte-level repair through that
/// record, and a locked archive. 6.23's UnRAR validates every case.
#[test]
fn official_unrar_validates_rar4_header_edits() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let path = dir.path().join("rar4-edit.rar");
    let a_path = dir.path().join("a.bin");
    let a_payload: Vec<u8> = (0..300_000u32)
        .map(|i| ((i.wrapping_mul(2_654_435_761)) >> 13) as u8)
        .collect();
    std::fs::write(&a_path, &a_payload).unwrap();
    let b_path = dir.path().join("b.txt");
    std::fs::write(&b_path, vec![b'x'; 80_000]).unwrap();
    {
        let mut archive = rar_rs::ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default().compression(rar_rs::ArchiveVersion::V29),
        )
        .unwrap();
        archive
            .add_path_with(
                &a_path,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
            )
            .unwrap();
        archive
            .add_path_as_with(
                &b_path,
                "b.txt",
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
            )
            .unwrap();
        archive.finish().unwrap();
    }

    // `rar rr 10%` semantics on the existing archive.
    {
        let mut editor = rar_rs::ArchiveEditor::open(&path).unwrap();
        editor
            .apply(rar_rs::EditPlan::new().set_recovery(10))
            .unwrap();
    }
    let with_rr = std::fs::read(&path).unwrap();
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success(), "unrar rejected the rr-added archive");

    // Damage a protected sector; our legacy repair rebuilds it, and 6.23's
    // UnRAR still validates the repaired bytes.
    let mut damaged = with_rr.clone();
    let damage_at = 150_000;
    damaged[damage_at..damage_at + 64].fill(0x9c);
    let damaged_path = dir.path().join("damaged.rar");
    std::fs::write(&damaged_path, &damaged).unwrap();
    let fixed_path = dir.path().join("fixed.rar");
    assert!(
        rar_rs::repair_archive(&damaged_path, &fixed_path)
            .unwrap()
            .is_repaired()
    );
    assert_eq!(std::fs::read(&fixed_path).unwrap(), with_rr);
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&fixed_path)
        .status()
        .unwrap();
    assert!(status.success(), "unrar rejected the repaired archive");

    // `rar k` semantics: locked archives still validate.
    {
        let mut editor = rar_rs::ArchiveEditor::open(&fixed_path).unwrap();
        editor.lock().unwrap();
    }
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&fixed_path)
        .status()
        .unwrap();
    assert!(status.success(), "unrar rejected the locked archive");
}

/// WinRAR 6.23 (the last RAR4-producing official release) must accept a
/// RAR4 archive whose members were renamed by our stage-A header surgery —
/// both an archive built by our own writer (ASCII -> Unicode and
/// Unicode -> ASCII) and an archive built by 6.23's Rar.exe itself.
#[test]
fn official_unrar_validates_rar4_renames() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let Some(rar_bin) = rar4_writer() else {
        return skip_official();
    };
    let dir = make_temp_dir();

    // Our writer -> our rename -> current UnRAR t.
    let ours = dir.path().join("rn4.rar");
    let f1 = dir.path().join("alpha.txt");
    let f2 = dir.path().join("beta.bin");
    let payload_1: Vec<u8> = b"first rename payload ".repeat(1_200);
    let payload_2: Vec<u8> = b"second rename payload ".repeat(900);
    std::fs::write(&f1, &payload_1).unwrap();
    std::fs::write(&f2, &payload_2).unwrap();
    {
        let mut archive = rar_rs::ArchiveWriter::create_with(
            &ours,
            rar_rs::WriterOptions::default().compression(rar_rs::ArchiveVersion::V29),
        )
        .unwrap();
        archive
            .add_path_with(
                &f1,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
            )
            .unwrap();
        archive
            .add_path_with(
                &f2,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
            )
            .unwrap();
        archive.finish().unwrap();
    }
    {
        let mut editor = rar_rs::ArchiveEditor::open(&ours).unwrap();
        let a = editor
            .entries()
            .find(|e| e.name().ends_with("alpha.txt"))
            .unwrap()
            .id();
        let b = editor
            .entries()
            .find(|e| e.name().ends_with("beta.bin"))
            .unwrap()
            .id();
        editor
            .apply(
                rar_rs::EditPlan::new()
                    .rename(a, "阿尔法.txt")
                    .rename(b, "gamma.bin"),
            )
            .unwrap();
    }
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&ours)
        .status()
        .unwrap();
    assert!(status.success(), "unrar rejected renamed rar-rs archive");
    let mut reader = rar_rs::ArchiveReader::open(&ours).unwrap();
    let alpha = reader.unique_entry("阿尔法.txt").unwrap();
    assert_eq!(reader.read_entry(alpha).unwrap(), payload_1);
    let gamma = reader.unique_entry("gamma.bin").unwrap();
    assert_eq!(reader.read_entry(gamma).unwrap(), payload_2);

    // 6.23-built RAR4 -> our rename -> 6.23 UnRAR t.
    let theirs = dir.path().join("official4.rar");
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("m1.bin"), &payload_1).unwrap();
    std::fs::write(src.join("m2.txt"), &payload_2).unwrap();
    let status = std::process::Command::new(&rar_bin)
        .args(["a", "-ma4", "-idq"])
        .arg(&theirs)
        .arg(src.join("m1.bin"))
        .arg(src.join("m2.txt"))
        .status()
        .unwrap();
    assert!(status.success(), "6.23 could not create the RAR4 fixture");
    {
        let mut editor = rar_rs::ArchiveEditor::open(&theirs).unwrap();
        let m1 = editor
            .entries()
            .find(|e| e.name().ends_with("m1.bin"))
            .unwrap()
            .id();
        editor
            .rename_entries(&[(m1, "第一.bin".to_string())])
            .unwrap();
    }
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&theirs)
        .status()
        .unwrap();
    assert!(
        status.success(),
        "unrar rejected 6.23 archive renamed by rar-rs"
    );
}

/// WinRAR 6.23 validates RAR4 archives whose members were added through
/// `add_bytes` (the path that used to fall into the RAR5 writer), with
/// Unicode and compressed members.
#[test]
fn official_unrar_validates_rar4_add_bytes() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let path = dir.path().join("bytes4.rar");
    let unicode_payload: Vec<u8> = b"unicode interop payload ".repeat(900);
    let ascii_payload: Vec<u8> = b"ascii interop payload ".repeat(700);
    {
        let mut archive = rar_rs::ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default().compression(rar_rs::ArchiveVersion::V29),
        )
        .unwrap();
        archive
            .add_bytes_with(
                "文-件名-ünï.bin",
                &unicode_payload,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
            )
            .unwrap();
        archive
            .add_bytes_with(
                "plain.bin",
                &ascii_payload,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
            )
            .unwrap();
        archive.finish().unwrap();
    }
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success(), "unrar rejected add_bytes RAR4 archive");
    let mut reader = rar_rs::ArchiveReader::open(&path).unwrap();
    let unicode = reader.unique_entry("文-件名-ünï.bin").unwrap();
    assert_eq!(reader.read_entry(unicode).unwrap(), unicode_payload);
    let plain = reader.unique_entry("plain.bin").unwrap();
    assert_eq!(reader.read_entry(plain).unwrap(), ascii_payload);
}

/// Comment cross-validation: WinRAR 6.23 reads a comment our editor set on
/// a RAR4 archive (`rar cw` reproduces the text), and we read the comment from
/// a 6.23-created archive.
///
/// RAR4 comments are codepage text — only RAR5 comments are UTF-8 — so the
/// official tool round-trips a non-ASCII comment byte-for-byte only where its
/// ANSI codepage *is* UTF-8. On Windows it transcodes through the local ANSI
/// codepage (the CI runners turn our UTF-8 into `?`), so the non-ASCII case is
/// unix-only and Windows cross-validates the same paths with an ASCII comment,
/// which every codepage agrees on.
#[test]
fn official_tools_validate_rar4_comments() {
    let Some(rar_bin) = rar4_writer() else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let path = dir.path().join("cmt4.rar");
    let file = dir.path().join("f.txt");
    std::fs::write(&file, b"payload").unwrap();
    {
        let mut archive = rar_rs::ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default().compression(rar_rs::ArchiveVersion::V29),
        )
        .unwrap();
        archive
            .add_path_with(
                &file,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
            )
            .unwrap();
        archive.finish().unwrap();
    }
    let comment: &[u8] = if cfg!(windows) {
        b"archive comment, ascii"
    } else {
        "归档注释 with ünï and 中文".as_bytes()
    };
    {
        let mut editor = rar_rs::ArchiveEditor::open(&path).unwrap();
        editor
            .apply(rar_rs::EditPlan::new().set_comment(comment.to_vec()))
            .unwrap();
    }
    // 6.23's `cw` must reproduce the exact comment we stored.
    let out = dir.path().join("extracted.txt");
    let status = std::process::Command::new(&rar_bin)
        .args(["cw", "-idq"])
        .arg(&path)
        .arg(&out)
        .status()
        .unwrap();
    assert!(status.success(), "6.23 cw failed on our commented archive");
    assert_eq!(std::fs::read(&out).unwrap(), comment, "6.23 cw mismatch");

    // 6.23 sets a comment; we read it back.
    let theirs = dir.path().join("official-comment.rar");
    let comment_file = dir.path().join("theirs.txt");
    let official_comment: &[u8] = if cfg!(windows) {
        b"official comment ascii"
    } else {
        b"official comment \xe4\xb8\xad\xe6\x96\x87"
    };
    std::fs::write(&comment_file, official_comment).unwrap();
    {
        let mut archive = rar_rs::ArchiveWriter::create_with(
            &theirs,
            rar_rs::WriterOptions::default().compression(rar_rs::ArchiveVersion::V29),
        )
        .unwrap();
        archive
            .add_path_with(
                &file,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
            )
            .unwrap();
        archive.finish().unwrap();
    }
    let status = std::process::Command::new(&rar_bin)
        .arg("c")
        .arg("-idq")
        .arg(format!("-z{}", comment_file.display()))
        .arg(&theirs)
        .status()
        .unwrap();
    assert!(status.success(), "6.23 could not set the comment");
    let mut archive = ArchiveReader::open(&theirs).unwrap();
    assert_eq!(archive.comment().unwrap(), Some(official_comment.to_vec()));
}

/// WinRAR 6.23 validates RAR4 archives after our stage-B member deletion
/// (both a rar-rs-built and a 6.23-built archive).
#[test]
fn official_unrar_validates_rar4_deletes() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let Some(rar_bin) = rar4_writer() else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let f1 = dir.path().join("keep.bin");
    let f2 = dir.path().join("drop.bin");
    let keep: Vec<u8> = b"kept payload ".repeat(900);
    let drop: Vec<u8> = b"dropped payload ".repeat(800);
    std::fs::write(&f1, &keep).unwrap();
    std::fs::write(&f2, &drop).unwrap();

    // rar-rs-built archive: delete one member, 6.23 validates.
    let ours = dir.path().join("del.rar");
    {
        let mut archive = rar_rs::ArchiveWriter::create_with(
            &ours,
            rar_rs::WriterOptions::default().compression(rar_rs::ArchiveVersion::V29),
        )
        .unwrap();
        archive
            .add_path_with(
                &f1,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
            )
            .unwrap();
        archive
            .add_path_with(
                &f2,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
            )
            .unwrap();
        archive.finish().unwrap();
    }
    {
        let mut editor = rar_rs::ArchiveEditor::open(&ours).unwrap();
        let drop_id = editor
            .entries()
            .find(|e| e.name().ends_with("drop.bin"))
            .unwrap()
            .id();
        editor.delete_entries(&[drop_id]).unwrap();
    }
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&ours)
        .status()
        .unwrap();
    assert!(status.success(), "unrar rejected deleted rar-rs archive");
    let mut reader = rar_rs::ArchiveReader::open(&ours).unwrap();
    let kept = reader
        .entries()
        .find(|e| e.name().ends_with("keep.bin"))
        .unwrap()
        .id();
    assert_eq!(reader.read_entry(kept).unwrap(), keep);

    // 6.23-built archive: delete one member through our editor, 6.23
    // validates the result.
    let theirs = dir.path().join("del623.rar");
    let status = std::process::Command::new(&rar_bin)
        .args(["a", "-ma4", "-idq"])
        .arg(&theirs)
        .arg(&f1)
        .arg(&f2)
        .status()
        .unwrap();
    assert!(status.success());
    {
        let mut editor = rar_rs::ArchiveEditor::open(&theirs).unwrap();
        let drop_id = editor
            .entries()
            .find(|e| e.name().ends_with("drop.bin"))
            .unwrap()
            .id();
        editor.delete_entries(&[drop_id]).unwrap();
    }
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&theirs)
        .status()
        .unwrap();
    assert!(
        status.success(),
        "unrar rejected 6.23 archive deleted by rar-rs"
    );
    let mut reader = rar_rs::ArchiveReader::open(&theirs).unwrap();
    let kept = reader
        .entries()
        .find(|e| e.name().ends_with("keep.bin"))
        .unwrap()
        .id();
    assert_eq!(reader.read_entry(kept).unwrap(), keep);
}

/// WinRAR 6.23 validates a RAR4 archive after our stage-B append, and
/// repairs through the rebuilt recovery record.
#[test]
fn official_unrar_validates_rar4_appends() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let path = dir.path().join("app4.rar");
    let first: Vec<u8> = vec![0x41; 60_000];
    let second: Vec<u8> = vec![0x42; 50_000];
    {
        let mut archive = rar_rs::ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default().compression(rar_rs::ArchiveVersion::V29),
        )
        .unwrap();
        archive
            .add_bytes_with(
                "first.bin",
                &first,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
            )
            .unwrap();
        archive.finish().unwrap();
    }
    {
        let mut editor = rar_rs::ArchiveEditor::open(&path).unwrap();
        editor
            .apply(rar_rs::EditPlan::new().set_recovery(10))
            .unwrap();
    }
    {
        let mut archive = rar_rs::ArchiveWriter::append(&path).unwrap();
        archive
            .add_bytes_with(
                "second.bin",
                &second,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(0).unwrap()),
            )
            .unwrap();
        archive.finish().unwrap();
    }
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success(), "unrar rejected appended RAR4 archive");
    let mut reader = rar_rs::ArchiveReader::open(&path).unwrap();
    let second_id = reader.unique_entry("second.bin").unwrap();
    assert_eq!(reader.read_entry(second_id).unwrap(), second);

    // The rebuilt record protects the appended member: damage it and repair
    // back byte-for-byte with our own legacy repair (6.23's Rar.exe repair
    // consumes the same record, verified manually).
    let bytes = std::fs::read(&path).unwrap();
    let mut damaged = bytes.clone();
    let at = bytes.len() - 20_000;
    damaged[at..at + 32].fill(0x90);
    let dmg = dir.path().join("dmg.rar");
    std::fs::write(&dmg, &damaged).unwrap();
    let fixed = dir.path().join("fixed.rar");
    assert!(rar_rs::repair_archive(&dmg, &fixed).unwrap().is_repaired());
    assert_eq!(std::fs::read(&fixed).unwrap(), bytes);
}

/// The official tool validates a header-encrypted archive locked by the
/// editor: `lock()` stages a full rewrite and re-encrypts the main header
/// with a fresh IV, so `LOCKED | ENCRYPTED_HEADERS` coexist and members stay
/// readable.
#[test]
fn official_unrar_validates_header_encrypted_lock() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let path = dir.path().join("hp-lock.rar");
    let payload: Vec<u8> = b"header-encrypted lock payload\n".repeat(2_000);
    {
        let mut writer = rar_rs::ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default()
                .password("pw")
                .encrypt_headers(true),
        )
        .unwrap();
        writer
            .add_bytes_with("a.txt", &payload, EntryWriteOptions::default())
            .unwrap();
        writer.finish().unwrap();
    }
    {
        let mut editor = rar_rs::ArchiveEditor::open_with_password(&path, "pw").unwrap();
        editor.lock().unwrap();
    }
    // Locking is final for our editor too.
    let mut editor = rar_rs::ArchiveEditor::open_with_password(&path, "pw").unwrap();
    let a = editor.unique_entry("a.txt").unwrap();
    assert!(matches!(
        editor.delete_entries(&[a]),
        Err(rar_rs::RarError::ArchiveLocked)
    ));
    let out = std::process::Command::new(&unrar)
        .args(["t", "-ppw", "-idq"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "unrar rejected a locked -hp archive:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut reader =
        ArchiveReader::open_with(&path, rar_rs::OpenOptions::default().password("pw")).unwrap();
    let a = reader.unique_entry("a.txt").unwrap();
    assert_eq!(reader.read_entry(a).unwrap(), payload);
}

/// WinRAR 6.23 validates a solid RAR4 archive after our stage-C repack
/// (member deletion re-encodes the whole chain).
#[test]
fn official_unrar_validates_rar4_solid_repack() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let path = dir.path().join("solid-repack.rar");
    let line = b"the quick brown fox jumps over the lazy dog 0123456789\n";
    let p1: Vec<u8> = line.repeat(40_000);
    let p2: Vec<u8> = line.repeat(35_000);
    let p3: Vec<u8> = line.repeat(30_000);
    {
        let mut archive = rar_rs::ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default()
                .compression(rar_rs::ArchiveVersion::V29)
                .solid_mode(rar_rs::SolidMode::Continuous),
        )
        .unwrap();
        archive
            .add_bytes_with(
                "a.txt",
                &p1,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
            )
            .unwrap();
        archive
            .add_bytes_with(
                "b.txt",
                &p2,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
            )
            .unwrap();
        archive
            .add_bytes_with(
                "c.txt",
                &p3,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
            )
            .unwrap();
        archive.finish().unwrap();
    }
    {
        let mut editor = rar_rs::ArchiveEditor::open(&path).unwrap();
        let b = editor.unique_entry("b.txt").unwrap();
        editor.delete_entries(&[b]).unwrap();
    }
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&path)
        .status()
        .unwrap();
    assert!(
        status.success(),
        "unrar rejected repacked solid RAR4 archive"
    );
    let mut reader = rar_rs::ArchiveReader::open(&path).unwrap();
    let a = reader.unique_entry("a.txt").unwrap();
    assert_eq!(reader.read_entry(a).unwrap(), p1);
    let c = reader.unique_entry("c.txt").unwrap();
    assert_eq!(reader.read_entry(c).unwrap(), p3);
}

/// WinRAR 6.23 validates a solid RAR4 archive after a deferred append
/// (members added to a solid chain are re-encoded into a fresh chain).
#[test]
fn official_unrar_validates_rar4_solid_append() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let path = dir.path().join("solid-app.rar");
    let line = b"the quick brown fox jumps over the lazy dog 0123456789\n";
    let p1: Vec<u8> = varied_bytes(30_000, line);
    let p2: Vec<u8> = varied_bytes(25_000, line);
    {
        let mut archive = rar_rs::ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default()
                .compression(rar_rs::ArchiveVersion::V29)
                .solid_mode(rar_rs::SolidMode::Continuous),
        )
        .unwrap();
        archive
            .add_bytes_with(
                "a.txt",
                &p1,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
            )
            .unwrap();
        archive.finish().unwrap();
    }
    {
        let mut archive = rar_rs::ArchiveWriter::append(&path).unwrap();
        archive
            .add_bytes_with(
                "b.txt",
                &p2,
                EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3).unwrap()),
            )
            .unwrap();
        archive.finish().unwrap();
    }
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success(), "unrar rejected solid RAR4 append");
    let mut reader = rar_rs::ArchiveReader::open(&path).unwrap();
    let a = reader.unique_entry("a.txt").unwrap();
    assert_eq!(reader.read_entry(a).unwrap(), p1);
    let b = reader.unique_entry("b.txt").unwrap();
    assert_eq!(reader.read_entry(b).unwrap(), p2);
}

/// `-hp` encrypts every block after the main header, directory entries
/// included; a plaintext directory header made UnRAR reject the archive with
/// "Checksum error in the encrypted file ... wrong password".
#[test]
fn official_unrar_validates_rar4_hp_directory_headers() {
    let dir = make_temp_dir();
    let path = dir.path().join("hp-dirs.rar");
    let payload = varied_bytes(
        40_000,
        b"directory header encryption 0123456789
",
    );
    {
        let mut archive = rar_rs::ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::default()
                .compression(rar_rs::ArchiveVersion::V29)
                .password("pw")
                .encrypt_headers(true),
        )
        .unwrap();
        archive
            .add_bytes_with("sub/", &[], EntryWriteOptions::default())
            .unwrap();
        archive
            .add_bytes_with("sub/a.txt", &payload, EntryWriteOptions::default())
            .unwrap();
        archive.finish().unwrap();
    }
    {
        let mut reader =
            rar_rs::ArchiveReader::open_with(&path, rar_rs::OpenOptions::default().password("pw"))
                .unwrap();
        let directory = reader.unique_entry("sub/").unwrap();
        assert!(reader.entry(directory).unwrap().metadata().is_dir());
        let file = reader.unique_entry("sub/a.txt").unwrap();
        assert_eq!(reader.read_entry(file).unwrap(), payload);
    }
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg("-ppw")
        .arg("-idq")
        .arg(&path)
        .status()
        .unwrap();
    assert!(
        status.success(),
        "unrar rejected an -hp archive with directory entries"
    );
}

fn varied_bytes(n: usize, line: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for i in 0..n {
        out.extend_from_slice(format!("{i:08}: ").as_bytes());
        out.extend_from_slice(line);
        out.extend_from_slice(b"--variant--\n");
    }
    out
}

/// Changing the recovery strength of a multi-volume RAR4 set repacks it:
/// WinRAR must accept the rewritten set and every volume must carry the new
/// record (official `rar` refuses volume sets with "Cannot modify volume").
#[test]
fn official_unrar_validates_rar4_multivolume_recovery_change() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let base = dir.path().join("mv-rr.rar");
    let noise = |len: usize, seed: u64| -> Vec<u8> {
        let mut state = seed | 1;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 24) as u8
            })
            .collect()
    };
    let p1 = noise(150_000, 0x77);
    {
        let mut writer = rar_rs::ArchiveWriter::create_with(
            &base,
            rar_rs::WriterOptions::default()
                .compression(rar_rs::ArchiveVersion::V29)
                .volume_size(64 * 1024)
                .recovery_percent(3),
        )
        .unwrap();
        writer
            .add_bytes_with("a.bin", &p1, EntryWriteOptions::default())
            .unwrap();
        writer
            .add_bytes_with("b.bin", &noise(120_000, 0x88), EntryWriteOptions::default())
            .unwrap();
        writer.finish().unwrap();
    }
    let volumes = rar_rs::discover_volumes(&base);
    assert!(volumes.len() > 1, "precondition: {volumes:?}");
    {
        let mut editor = rar_rs::ArchiveEditor::open(&volumes[0]).unwrap();
        editor
            .apply(rar_rs::EditPlan::new().set_recovery(20))
            .unwrap();
    }
    let after = rar_rs::discover_volumes(&base);
    assert!(
        after.len() > 1,
        "the set stopped being multi-volume: {after:?}"
    );
    let out = std::process::Command::new(&unrar)
        .args(["t", "-idq"])
        .arg(&after[0])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "unrar rejected the rewritten volume set:
{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut reader = ArchiveReader::open(&after[0]).unwrap();
    let id = reader.unique_entry("a.bin").unwrap();
    assert_eq!(reader.read_entry(id).unwrap(), p1);
}

/// Appending to a multi-volume RAR4 set repacks the whole set (official `rar`
/// refuses with "Cannot modify volume"); WinRAR must validate the grown set
/// and every member, old and new, must extract byte for byte.
#[test]
fn official_unrar_validates_rar4_multivolume_append() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let base = dir.path().join("mv-append.rar");
    let noise = |len: usize, seed: u64| -> Vec<u8> {
        let mut state = seed | 1;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 24) as u8
            })
            .collect()
    };
    let p1 = noise(150_000, 0x44);
    let p2 = noise(120_000, 0x55);
    let p3 = noise(90_000, 0x66);
    {
        let mut writer = rar_rs::ArchiveWriter::create_with(
            &base,
            rar_rs::WriterOptions::default()
                .compression(rar_rs::ArchiveVersion::V29)
                .volume_size(64 * 1024),
        )
        .unwrap();
        writer
            .add_bytes_with("a.bin", &p1, EntryWriteOptions::default())
            .unwrap();
        writer
            .add_bytes_with("b.bin", &p2, EntryWriteOptions::default())
            .unwrap();
        writer.finish().unwrap();
    }
    let volumes = rar_rs::discover_volumes(&base);
    assert!(volumes.len() > 1, "precondition: {volumes:?}");
    {
        let mut writer = rar_rs::ArchiveWriter::append(&volumes[0]).unwrap();
        writer
            .add_bytes_with("c.bin", &p3, EntryWriteOptions::default())
            .unwrap();
        writer.finish().unwrap();
    }
    let after = rar_rs::discover_volumes(&base);
    assert!(
        after.len() > 1,
        "the set stopped being multi-volume: {after:?}"
    );
    let out = std::process::Command::new(&unrar)
        .args(["t", "-idq"])
        .arg(&after[0])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "unrar rejected the grown volume set:
{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut reader = ArchiveReader::open(&after[0]).unwrap();
    assert_eq!(
        reader
            .entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<_>>(),
        ["a.bin", "b.bin", "c.bin"]
    );
    for (name, expected) in [("a.bin", &p1), ("b.bin", &p2), ("c.bin", &p3)] {
        let id = reader.unique_entry(name).unwrap();
        assert_eq!(&reader.read_entry(id).unwrap(), expected, "{name}");
    }
}

/// Deleting from a multi-volume RAR4 set repacks the whole set (deletes are
/// refused by official `rar` with "Cannot modify volume"); WinRAR must still
/// validate every volume of the rewritten set and every survivor must stay
/// byte-identical.
#[test]
fn official_unrar_validates_rar4_multivolume_delete() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let base = dir.path().join("mv.rar");
    let noise = |len: usize, seed: u64| -> Vec<u8> {
        let mut state = seed | 1;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 24) as u8
            })
            .collect()
    };
    let p1 = noise(150_000, 0x11);
    let p3 = noise(90_000, 0x33);
    {
        let mut writer = rar_rs::ArchiveWriter::create_with(
            &base,
            rar_rs::WriterOptions::default()
                .compression(rar_rs::ArchiveVersion::V29)
                .volume_size(64 * 1024),
        )
        .unwrap();
        writer
            .add_bytes_with("a.bin", &p1, EntryWriteOptions::default())
            .unwrap();
        writer
            .add_bytes_with("b.bin", &noise(120_000, 0x22), EntryWriteOptions::default())
            .unwrap();
        writer
            .add_bytes_with("c.bin", &p3, EntryWriteOptions::default())
            .unwrap();
        writer.finish().unwrap();
    }
    let volumes = rar_rs::discover_volumes(&base);
    assert!(volumes.len() > 1, "precondition: {volumes:?}");
    {
        let mut editor = rar_rs::ArchiveEditor::open(&volumes[0]).unwrap();
        let b = editor.unique_entry("b.bin").unwrap();
        assert_eq!(editor.delete_entries(&[b]).unwrap(), 1);
    }
    let after = rar_rs::discover_volumes(&base);
    assert!(!after.is_empty());
    let out = std::process::Command::new(&unrar)
        .args(["t", "-idq"])
        .arg(&after[0])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "unrar rejected the repacked volume set:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut reader = ArchiveReader::open(&after[0]).unwrap();
    assert_eq!(
        reader
            .entries()
            .map(|e| e.name().to_string())
            .collect::<Vec<_>>(),
        ["a.bin", "c.bin"]
    );
    let a = reader.unique_entry("a.bin").unwrap();
    assert_eq!(reader.read_entry(a).unwrap(), p1);
    let c = reader.unique_entry("c.bin").unwrap();
    assert_eq!(reader.read_entry(c).unwrap(), p3);
}

/// RAR5 multi-volume append: the set is repacked whole, and WinRAR must
/// still validate it and read every member. The comment comes from an
/// official `rar a -z` set, so the rewrite has to re-emit a comment our own
/// writer cannot create.
#[test]
fn official_unrar_validates_rar5_multivolume_append() {
    let Some(rar) = official_tool("SA_OFFICIAL_RAR") else {
        return skip_official();
    };
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let base = dir.path().join("r5mv.rar");
    let noise = |len: usize, seed: u64| -> Vec<u8> {
        let mut state = seed | 1;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 24) as u8
            })
            .collect()
    };
    let p1 = noise(120_000, 0x71);
    let p2 = noise(90_000, 0x72);
    let p3 = noise(70_000, 0x73);
    std::fs::write(dir.path().join("a.bin"), &p1).unwrap();
    std::fs::write(dir.path().join("b.bin"), &p2).unwrap();
    std::fs::write(dir.path().join("c.bin"), &p3).unwrap();
    std::fs::write(dir.path().join("comment.txt"), b"official set comment\n").unwrap();
    let status = std::process::Command::new(&rar)
        .args([
            "a",
            "-ma5",
            "-v32k",
            "-zcomment.txt",
            "-idq",
            "r5mv.rar",
            "a.bin",
            "b.bin",
        ])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(
        status.success(),
        "official rar could not create the fixture set"
    );

    let volumes = rar_rs::discover_volumes(&base);
    assert!(volumes.len() > 1, "precondition: {volumes:?}");
    {
        let mut writer = rar_rs::ArchiveWriter::append(&volumes[0]).unwrap();
        writer
            .add_bytes_with("c.bin", &p3, EntryWriteOptions::default())
            .unwrap();
        writer.finish().unwrap();
    }

    let after = rar_rs::discover_volumes(&base);
    assert!(
        after.len() > 1,
        "the set stopped being multi-volume: {after:?}"
    );
    let out = std::process::Command::new(&unrar)
        .args(["t", "-idq"])
        .arg(&after[0])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "unrar rejected the RAR5 volume set:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // WinRAR's `-z` stores the comment file verbatim *plus* a trailing NUL
    // (the CMT block declares 22 bytes for a 21-byte file); the reader trims
    // at the terminator, so the comment comes back as written and the append
    // rewrite must keep it.
    let mut reader = ArchiveReader::open(&after[0]).unwrap();
    assert_eq!(
        reader.comment().unwrap().as_deref(),
        Some(&b"official set comment\n"[..])
    );
    let names: Vec<String> = reader.entries().map(|e| e.name().to_string()).collect();
    assert_eq!(names, ["a.bin", "b.bin", "c.bin"]);
    for (name, expected) in [("a.bin", &p1), ("b.bin", &p2), ("c.bin", &p3)] {
        let id = reader.unique_entry(name).unwrap();
        assert_eq!(&reader.read_entry(id).unwrap(), expected, "{name}");
    }
}

/// Solid archives carry filter records inside the shared LZ window; official
/// UnRAR must decode them and return the same bytes.
#[test]
fn official_unrar_validates_rar5_solid_filters() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let path = dir.path().join("solid-filters.rar");
    let x86ish = |seed: u32| -> Vec<u8> {
        let mut data = Vec::with_capacity(301_000);
        let mut address = 0x0040_0000u32.wrapping_add(seed);
        while data.len() < 300_000 {
            data.push(0xE8);
            data.extend_from_slice(&address.to_le_bytes());
            address = address.wrapping_add(0x10);
            data.extend(std::iter::repeat_n(0x90, 11));
        }
        data.truncate(300_000);
        data
    };
    let payload: Vec<Vec<u8>> = (0..3).map(|i| x86ish(i * 0x1000)).collect();
    let mut writer = rar_rs::ArchiveWriter::create_with(
        &path,
        rar_rs::WriterOptions::new()
            .compression(rar_rs::ArchiveVersion::V50)
            .solid_mode(rar_rs::SolidMode::Continuous),
    )
    .unwrap();
    for (index, data) in payload.iter().enumerate() {
        let source = dir.path().join(format!("source{index}.bin"));
        std::fs::write(&source, data).unwrap();
        writer
            .add_path_with(
                &source,
                rar_rs::EntryWriteOptions::new()
                    .compression_level(rar_rs::CompressionLevel::NORMAL),
            )
            .unwrap();
    }
    writer.finish().unwrap();
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg("-idq")
        .arg(&path)
        .status()
        .expect("failed to run official unrar");
    assert!(
        status.success(),
        "official unrar rejected a solid archive with filter records"
    );
    let mut reader = rar_rs::ArchiveReader::open(&path).unwrap();
    assert!(reader.is_solid());
    for (index, data) in payload.iter().enumerate() {
        let entry = reader.unique_entry(&format!("source{index}.bin")).unwrap();
        assert_eq!(reader.read_entry(entry).unwrap(), *data);
    }
}

/// `E8`-dense executable-shaped bytes: the x86 filter's favourite diet, and the
/// payload the multi-window cases below use.
fn e8_dense(size: usize) -> Vec<u8> {
    let mut data = Vec::with_capacity(size + 16);
    let mut address = 0x0040_0000u32;
    while data.len() < size {
        data.push(0xE8);
        data.extend_from_slice(&address.to_le_bytes());
        address = address.wrapping_add(0x10);
        data.extend(std::iter::repeat_n(0x90, 11));
    }
    data.truncate(size);
    data
}

/// 3-byte RGB gradient: what a three-channel delta filter is for.
fn rgb_gradient(size: usize) -> Vec<u8> {
    let mut data = Vec::with_capacity(size + 3);
    let (mut r, mut g, mut b) = (0u8, 0u8, 0u8);
    while data.len() < size {
        data.extend_from_slice(&[r, g, b]);
        r = r.wrapping_add(1);
        g = g.wrapping_add(3);
        b = b.wrapping_add(7);
    }
    data.truncate(size);
    data
}

/// The streaming writer cuts a member into `threads * 8 MiB` windows, so 80 MiB
/// at four threads is two MT windows plus a sequential tail. The tail used to
/// query the long-range table with an anchor short by the bytes the MT path had
/// deferred, which corrupted the member only at this size (and only at some
/// thread counts). `unrar t` decompresses and checks the CRC of every member,
/// which is exactly that gate; our own reader then has to agree.
#[test]
fn official_unrar_validates_rar5_multi_window_large_member() {
    let Some(unrar) = official_tool("SA_OFFICIAL_UNRAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let payload = e8_dense(80 * 1024 * 1024);
    let source = dir.path().join("huge.bin");
    std::fs::write(&source, &payload).unwrap();
    let path = dir.path().join("multi-window.rar");
    {
        let threads = rar_rs::ThreadCount::from(4usize);
        let mut writer = rar_rs::ArchiveWriter::create_with(
            &path,
            rar_rs::WriterOptions::new().thread_count(threads),
        )
        .unwrap();
        writer
            .add_path_with(&source, rar_rs::EntryWriteOptions::new())
            .unwrap();
        writer.finish().unwrap();
    }
    let status = std::process::Command::new(&unrar)
        .arg("t")
        .arg("-idq")
        .arg(&path)
        .status()
        .expect("failed to run official unrar");
    assert!(
        status.success(),
        "official unrar rejected an 80 MiB RAR5 member spanning several streaming windows"
    );
    let mut reader = ArchiveReader::open(&path).unwrap();
    let entry = reader.unique_entry("huge.bin").unwrap();
    assert_eq!(
        reader.read_entry(entry).unwrap(),
        payload,
        "the multi-window archive must round-trip through our own reader"
    );
}

/// The other direction over the same shape: an official `-m3` archive of 80 MiB
/// of E8-dense bytes. This is the direction that catches decode-side filter
/// regressions — an over-eager operand guard only showed up on official streams
/// at this size, never on archives our own writer produced.
#[test]
fn our_unrar_reads_official_multi_window_large_member() {
    let Some(rar) = official_tool("SA_OFFICIAL_RAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let payload = e8_dense(80 * 1024 * 1024);
    std::fs::write(dir.path().join("huge.bin"), &payload).unwrap();
    let status = std::process::Command::new(&rar)
        .current_dir(dir.path())
        .args(["a", "-y", "-idq", "-m3"])
        .arg("official.rar")
        .arg("huge.bin")
        .status()
        .expect("failed to run official rar");
    assert!(
        status.success(),
        "official rar failed to create the 80 MiB reference archive"
    );
    let mut reader = ArchiveReader::open(dir.path().join("official.rar")).unwrap();
    let entry = reader.unique_entry("huge.bin").unwrap();
    assert_eq!(
        reader.read_entry(entry).unwrap(),
        payload,
        "our decoder must read an official 80 MiB multi-window member"
    );
}

/// RAR5 switches the rest of the suite and the generated corpus do not
/// exercise: forced/disabled long-range (`-mcl±`), exhaustive search (`-mcx`),
/// delta with an explicit channel count (`-mcd3+`), a 64 MiB dictionary, and a
/// non-ASCII member password (the corpus only covers a Unicode *header*
/// password). Each archive is small; the point is that our reader accepts what
/// the official writer produced.
#[test]
fn official_rar_flag_edges_round_trip() {
    let Some(rar) = official_tool("SA_OFFICIAL_RAR") else {
        return skip_official();
    };
    let dir = make_temp_dir();
    let text = b"flag edge payload ".repeat(20_000);
    let gradient = rgb_gradient(1_000_000);
    std::fs::write(dir.path().join("text.txt"), &text).unwrap();
    std::fs::write(dir.path().join("grad.bin"), &gradient).unwrap();

    let cases: [(&str, &[&str], &str, &[u8]); 5] = [
        ("mcl-off", &["-m3", "-mcl-"], "text.txt", text.as_slice()),
        ("mcl-forced", &["-m3", "-mcl+"], "text.txt", text.as_slice()),
        ("mcx", &["-m3", "-mcx"], "text.txt", text.as_slice()),
        ("mcd3", &["-m3", "-mcd3+"], "grad.bin", gradient.as_slice()),
        ("md64", &["-m3", "-md64m"], "text.txt", text.as_slice()),
    ];
    for (name, switches, member, want) in cases {
        let archive = format!("{name}.rar");
        let mut command = std::process::Command::new(&rar);
        command
            .current_dir(dir.path())
            .arg("a")
            .arg("-y")
            .arg("-idq");
        for switch in switches {
            command.arg(switch);
        }
        let status = command
            .arg(&archive)
            .arg(member)
            .status()
            .expect("failed to run official rar");
        assert!(
            status.success(),
            "official rar rejected {switches:?} for {name}"
        );
        let mut reader = ArchiveReader::open(dir.path().join(&archive))
            .unwrap_or_else(|e| panic!("open {name}: {e}"));
        let entry = reader.unique_entry(member).unwrap();
        assert_eq!(
            reader.read_entry(entry).unwrap(),
            want,
            "{name}: our reader must reproduce what official rar wrote"
        );
    }

    let password = "密码";
    let status = std::process::Command::new(&rar)
        .current_dir(dir.path())
        .args(["a", "-y", "-idq", "-m3"])
        .arg(format!("-p{password}"))
        .arg("unicode-pw.rar")
        .arg("text.txt")
        .status()
        .expect("failed to run official rar");
    assert!(
        status.success(),
        "official rar rejected the non-ASCII password"
    );
    let mut reader = ArchiveReader::open_with(
        dir.path().join("unicode-pw.rar"),
        rar_rs::OpenOptions::new().password(password),
    )
    .unwrap();
    let entry = reader.unique_entry("text.txt").unwrap();
    assert_eq!(
        reader.read_entry(entry).unwrap(),
        text,
        "a non-ASCII member password must derive the same key on both sides"
    );
}
