use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use rar_rs::{
    ArchiveReader, ArchiveWriter, CompressionLevel, EntryWriteOptions, OpenOptions, SolidMode,
    WriterOptions,
};

use crate::support::{
    STREAM_SIZE, cached_tool, file_sha256, file_sha256_bytes, opts_password, run,
    streamed_compressed_case, temp_dir, unrar_bin, unrar_extract, unrar_test, write_pattern_file,
};

/// Single-volume compressed streaming (spill-file path).
#[test]
fn winrar_validates_streamed_compressed_single_volume() {
    streamed_compressed_case(WriterOptions::default(), None, 3);
}

/// Multi-volume compressed streaming (chunk splits mid-stream).
#[test]
fn winrar_validates_streamed_compressed_multivolume() {
    streamed_compressed_case(
        WriterOptions::default().volume_size(16 * 1024 * 1024),
        None,
        3,
    );
}

/// Encrypted streaming (single-volume, chained CBC).
#[test]
fn winrar_validates_streamed_encrypted() {
    streamed_compressed_case(
        WriterOptions::default().password("s3cret"),
        Some("s3cret"),
        3,
    );
}

/// Encrypted streaming multi-volume: per-chunk ciphertext CRCs and
/// per-chunk encryption records.
#[test]
fn winrar_validates_streamed_encrypted_multivolume() {
    streamed_compressed_case(
        WriterOptions::default()
            .password("s3cret")
            .volume_size(16 * 1024 * 1024),
        Some("s3cret"),
        3,
    );
}

/// Header-encrypted multi-volume + STORE (level 0): exercises the on-disk
/// header accounting in the streaming writer.
#[test]
fn winrar_validates_streamed_hp_store_multivolume() {
    streamed_compressed_case(
        WriterOptions::default()
            .password("s3cret")
            .encrypt_headers(true)
            .volume_size(16 * 1024 * 1024),
        Some("s3cret"),
        0,
    );
}

/// Header-encrypted multi-volume + compressed.
#[test]
fn winrar_validates_streamed_hp_compressed_multivolume() {
    streamed_compressed_case(
        WriterOptions::default()
            .password("s3cret")
            .encrypt_headers(true)
            .volume_size(16 * 1024 * 1024),
        Some("s3cret"),
        3,
    );
}

/// A non-final hash must cover this volume's packed bytes, including CBC
/// carry across an unaligned split. The last header authenticates the file.
#[test]
fn winrar_extracts_split_blake2_batch_members() {
    if unrar_bin().is_none() {
        eprintln!("skipped: WinRAR not found");
        return;
    }
    let dir = temp_dir();
    let src = dir.path().join("disk.bin");
    write_pattern_file(&src, 65537, 3);
    let bytes = vec![17; 19235];
    let store = EntryWriteOptions::new().compression_level(CompressionLevel::STORE);
    for (name, password, headers) in [
        ("plain", None, false),
        ("data", Some("secret"), false),
        ("headers", Some("secret"), true),
    ] {
        let mut options = WriterOptions::new()
            .blake2(true)
            .quick_open(true)
            .volume_size(8192);
        if let Some(pw) = password {
            options = options.password(pw).encrypt_headers(headers);
        }
        let path = dir.path().join(format!("{name}.rar"));
        let mut writer = ArchiveWriter::create_with(&path, options).unwrap();
        writer
            .add_batch(&[
                rar_rs::WriteEntry::bytes_with("memory.bin", &bytes, store),
                rar_rs::WriteEntry::path_with(&src, store),
            ])
            .unwrap();
        let report = writer.finish().unwrap();
        assert!(report.count() > 10);
        assert!(
            report
                .volume_paths()
                .iter()
                .all(|p| p.metadata().unwrap().len() <= 8192)
        );
        let dest = dir.path().join(name);
        std::fs::create_dir(&dest).unwrap();
        let (ok, out) = unrar_extract(report.primary_path(), &dest, password);
        assert!(ok, "WinRAR rejected {name}:\n{out}");
        assert_eq!(std::fs::read(dest.join("memory.bin")).unwrap(), bytes);
        assert_eq!(file_sha256(&dest.join("disk.bin")), file_sha256(&src));
    }
}

#[test]
fn winrar_validates_streamed_solid_archive() {
    let Some(unrar) = unrar_bin() else {
        eprintln!("skipped: WinRAR not found");
        return;
    };
    let _ = unrar;
    let dir = temp_dir();
    // Solid chain with a > threshold member: encoder state must carry
    // across chunks and across members.
    let a = dir.path().join("a.bin");
    let b = dir.path().join("b.bin");
    write_pattern_file(&a, STREAM_SIZE, 5);
    write_pattern_file(&b, STREAM_SIZE, 7);
    let arc = dir.path().join("solid.rar");
    {
        let mut rar = ArchiveWriter::create_with(
            &arc,
            WriterOptions::default()
                .solid_mode(SolidMode::Continuous)
                .blake2(true)
                .quick_open(true),
        )
        .unwrap();
        rar.add_path_with(
            &a,
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3u8).unwrap()),
        )
        .unwrap();
        rar.add_path_with(
            &b,
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(3u8).unwrap()),
        )
        .unwrap();
        rar.finish().unwrap();
    }
    let (ok, out) = unrar_test(&arc, None);
    assert!(ok, "WinRAR rejected the solid streaming archive:\n{out}");
    let dest = dir.path().join("out");
    std::fs::create_dir_all(&dest).unwrap();
    let (ok, out) = unrar_extract(&arc, &dest, None);
    assert!(
        ok,
        "WinRAR failed to extract the solid streaming archive:\n{out}"
    );
    assert_eq!(file_sha256(&dest.join("a.bin")), file_sha256(&a));
    assert_eq!(file_sha256(&dest.join("b.bin")), file_sha256(&b));
}

/// Volumes must be byte-exact (`volume_size`, except the last), matching
/// WinRAR's own behavior, for both plain and header-encrypted streaming
/// members.
#[test]
fn streamed_volumes_are_byte_exact() {
    let dir = temp_dir();
    let src = dir.path().join("big.bin");
    write_pattern_file(&src, STREAM_SIZE, 9);
    let vol_size = 16 * 1024 * 1024;

    for (name, opts) in [
        ("plain.rar", WriterOptions::default().volume_size(vol_size)),
        (
            "hp.rar",
            WriterOptions::default()
                .password("pw")
                .encrypt_headers(true)
                .volume_size(vol_size),
        ),
        (
            "enc.rar",
            WriterOptions::default()
                .password("pw")
                .volume_size(vol_size),
        ),
    ] {
        let arc = dir.path().join(name);
        {
            let mut rar = ArchiveWriter::create_with(&arc, opts).unwrap();
            // STORE: the compressible pattern would fit one volume; stored
            // raw it actually fills the volumes.
            rar.add_path_with(
                &src,
                EntryWriteOptions::new()
                    .compression_level(CompressionLevel::try_from(0u8).unwrap()),
            )
            .unwrap();
            rar.finish().unwrap();
        }
        let volumes = rar_rs::discover_volumes(&arc);
        assert!(volumes.len() > 2, "{name}: expected several volumes");
        for vol in &volumes[..volumes.len() - 1] {
            let len = std::fs::metadata(vol).unwrap().len();
            assert_eq!(
                len,
                vol_size,
                "{name}: non-final volume {} must be exactly {vol_size} bytes",
                vol.display()
            );
        }
        // Everything must still extract byte-identically (WinRAR-gated).
        if unrar_bin().is_some() {
            let password = opts_password(name);
            let (ok, out) = unrar_test(&volumes[0], password);
            assert!(ok, "WinRAR rejected {name}:\n{out}");
        }
    }
}

/// Run a command with bytes piped to stdin, returning (status, output).
fn run_with_stdin(cmd: &mut Command, input: &[u8], cwd: &Path) -> (bool, String) {
    let mut child = cmd
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn command");
    child
        .stdin
        .take()
        .expect("stdin pipe")
        .write_all(input)
        .expect("write stdin");
    let out = child.wait_with_output().expect("wait command");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

/// WinRAR 7.30 fixed checksum errors when creating encrypted multi-volume
/// archives from stdin (`-si`). Both directions: our `rar a -si -p... -v...`
/// is unpacked by official 7.30, and official 7.30's `-si` set is read by our
/// CLI/library — the latter writes `FHFL_UNPUNKNOWN` on non-final volume
/// headers, so it exercises the unknown-unpacked-size continuation merge.
#[test]
fn winrar_730_encrypted_multivolume_stdin_interop() {
    let exe = if cfg!(windows) { "Rar.exe" } else { "rar" };
    let unexe = if cfg!(windows) { "UnRAR.exe" } else { "unrar" };
    let Some(rar730) = cached_tool("7-30", exe) else {
        return;
    };
    let Some(unrar730) = cached_tool("7-30", unexe) else {
        return;
    };

    let dir = temp_dir();
    let pw = "si-pass";
    let data: Vec<u8> = (0..200_000u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 24) as u8)
        .collect();
    let want_sha = file_sha256_bytes(&data);

    // Ours -> official 7.30.
    let ours = dir.path().join("ours.rar");
    let (ok, out) = run_with_stdin(
        Command::new(env!("CARGO_BIN_EXE_rar"))
            .args(["a", "-m0", "-v16k", "-si", "-idq", &format!("-p{pw}")])
            .arg(&ours),
        &data,
        dir.path(),
    );
    assert!(ok, "our rar a -si failed:\n{out}");
    let volumes = rar_rs::discover_volumes(&ours);
    assert!(
        volumes.len() > 1,
        "expected multiple volumes, got {}",
        volumes.len()
    );
    let (ok, out) = run(Command::new(&unrar730)
        .args(["t", "-idq", &format!("-p{pw}")])
        .arg(&volumes[0]));
    assert!(ok, "7.30 UnRAR rejected our -si encrypted set:\n{out}");
    let extracted = dir.path().join("official-out");
    std::fs::create_dir_all(&extracted).unwrap();
    let (ok, out) = run(Command::new(&unrar730)
        .args(["x", "-idq", "-o+", "-y", &format!("-p{pw}")])
        .arg(&volumes[0])
        .arg(&extracted));
    assert!(ok, "7.30 UnRAR failed to extract our -si set:\n{out}");
    assert_eq!(file_sha256(&extracted.join("stdin")), want_sha);

    // Official 7.30 -> ours.
    let theirs = dir.path().join("theirs.rar");
    let (ok, out) = run_with_stdin(
        Command::new(&rar730)
            .args([
                "a",
                "-ma5",
                "-m0",
                "-v16k",
                "-si",
                "-idq",
                &format!("-p{pw}"),
            ])
            .arg(&theirs),
        &data,
        dir.path(),
    );
    assert!(ok, "7.30 Rar a -si failed:\n{out}");
    let volumes = rar_rs::discover_volumes(&theirs);
    assert!(
        volumes.len() > 1,
        "expected multiple volumes from 7.30, got {}",
        volumes.len()
    );
    let (ok, out) = run(Command::new(env!("CARGO_BIN_EXE_rar"))
        .args(["t", "-idq", &format!("-p{pw}")])
        .arg(&volumes[0]));
    assert!(ok, "our rar t rejected 7.30's -si encrypted set:\n{out}");
    let mut ar = ArchiveReader::open_with(&volumes[0], OpenOptions::new().password(pw)).unwrap();
    let id = ar.unique_entry("stdin").unwrap();
    assert_eq!(ar.read_entry(id).unwrap(), data);
}
