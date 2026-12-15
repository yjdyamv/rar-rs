//! Shared fixtures for the WinRAR interop suites: tool lookup, process
//! helpers, payload writers and the per-case runners.

use rar_rs::{
    ArchiveReader, ArchiveWriter, CompressionLevel, EntryWriteOptions, OpenOptions, WriterOptions,
};

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Emit the shared skip marker — or fail when `SA_REQUIRE_WINRAR` demands
/// the suite. Used both when no WinRAR directory exists at all, when the
/// expected console tool is missing from the configured directory, and when
/// the file is there but this host cannot execute it.
fn skip_winrar(reason: &str) -> Option<PathBuf> {
    assert!(
        std::env::var_os("SA_REQUIRE_WINRAR").is_none(),
        "WinRAR is required (SA_REQUIRE_WINRAR is set): {reason}"
    );
    eprintln!("SKIPPED ({reason})");
    None
}

/// Directory containing `Rar.exe` and `UnRAR.exe`, when WinRAR is
/// installed. `None` skips the tests; the skip prints a visible marker and
/// `SA_REQUIRE_WINRAR=1` turns a missing installation into a hard failure so
/// a CI job can demand the suite instead of silently skipping it.
pub(crate) fn winrar_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("SA_WINRAR_DIR") {
        return Some(PathBuf::from(dir));
    }
    #[cfg(windows)]
    {
        for dir in [
            "C:\\Program Files\\WinRAR",
            "C:\\Program Files (x86)\\WinRAR",
        ] {
            let dir = PathBuf::from(dir);
            if dir.join("UnRAR.exe").exists() {
                return Some(dir);
            }
        }
    }
    skip_winrar("WinRAR not found; set SA_WINRAR_DIR")
}

/// Resolve one console tool in [`winrar_dir`]: a missing executable is a
/// skip as well, so a stale `SA_WINRAR_DIR` cannot silently disable the
/// suite while `SA_REQUIRE_WINRAR` demands it.
///
/// `exists()` is not enough: a Windows build on a Linux host without wine, or
/// an arch mismatch, passes it and then fails at the first spawn, which reads
/// like a test failure instead of the configuration error it is. The probe
/// here turns that into the same skip marker.
fn winrar_tool(exe: &str) -> Option<PathBuf> {
    let dir = winrar_dir()?;
    let bin = dir.join(exe);
    if !bin.exists() {
        return skip_winrar(&format!("{} not found; set SA_WINRAR_DIR", bin.display()));
    }
    match Command::new(&bin).arg("-?").output() {
        Ok(_) => Some(bin),
        Err(e) => skip_winrar(&format!("{} cannot be executed here: {e}", bin.display())),
    }
}

pub(crate) fn rar_bin() -> Option<PathBuf> {
    winrar_tool(if cfg!(windows) { "Rar.exe" } else { "rar" })
}

/// The project's tool cache directory, honouring `SA_WINRAR_CACHE` the same
/// way the library-side generation suite does.
fn cache_root() -> PathBuf {
    match std::env::var_os("SA_WINRAR_CACHE") {
        Some(root) => PathBuf::from(root),
        None => Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("workspace root")
            .join(".cache")
            .join("winrar"),
    }
}

/// A cached console tool for `version`, after probing that this host can
/// actually execute it. Missing or unrunnable tools follow the skip policy
/// (`SA_REQUIRE_WINRAR=1` turns either into a failure).
pub(crate) fn cached_tool(version: &str, exe: &str) -> Option<PathBuf> {
    let bin = cache_root().join(version).join(exe);
    if !bin.exists() {
        return skip_winrar(&format!(
            "WinRAR {version} cache not found ({} missing)",
            bin.display()
        ));
    }
    match Command::new(&bin).arg("-?").output() {
        Ok(_) => Some(bin),
        Err(e) => skip_winrar(&format!("{} cannot be executed here: {e}", bin.display())),
    }
}

/// The WinRAR 6.23 console writer from the project's tool cache — the last
/// release whose `Rar.exe` can both create (`-ma4`) and REPAIR RAR4
/// archives. The default-install 7.23 reads RAR4 but neither writes it nor
/// repairs its recovery records, so RAR4 write/repair interop must drive
/// 6.23 explicitly. `None` skips those tests (e.g. on CI without the cache).
pub(crate) fn rar4_623_bin() -> Option<PathBuf> {
    cached_tool("6-23", if cfg!(windows) { "Rar.exe" } else { "rar" })
}

pub(crate) fn unrar_bin() -> Option<PathBuf> {
    winrar_tool(if cfg!(windows) { "UnRAR.exe" } else { "unrar" })
}

pub(crate) fn temp_dir() -> tempfile::TempDir {
    tempfile::tempdir().expect("tempdir")
}

/// Set a file's mtime to an exact instant so timestamp-ordering tests do not
/// depend on sleeping across a wall-clock second.
pub(crate) fn set_mtime(path: &Path, since_epoch: std::time::Duration) {
    let t = std::time::UNIX_EPOCH + since_epoch;
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(t))
        .unwrap();
}

/// Run a command, returning (status, stdout+stderr).
pub(crate) fn run(cmd: &mut Command) -> (bool, String) {
    let out = cmd.output().expect("run command");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

/// Run a command whose text must be compared, decoding console output that the
/// official tools emit as UTF-16LE.
///
/// `Rar.exe` writes redirected console text in the *OEM* code page (cp936 on a
/// Chinese Windows, cp1252 elsewhere), so `run`'s UTF-8 decode mangles every
/// non-ASCII character and any assertion on comment or member text becomes a
/// test of the host code page rather than of the archive. Callers pass
/// `-scuc` (Unicode text for comments) or `-scu` (Unicode text throughout);
/// the result then starts with a UTF-16LE BOM, which
/// [`decode_console_text`] honours. Our own binaries always write UTF-8, so a
/// stream without the BOM still decodes exactly as before.
pub(crate) fn run_text(cmd: &mut Command) -> (bool, String) {
    let out = cmd.output().expect("run command");
    let text = format!(
        "{}{}",
        decode_console_text(&out.stdout),
        decode_console_text(&out.stderr)
    );
    (out.status.success(), text)
}

/// Decode one console stream: a leading UTF-16LE BOM switches the rest of the
/// stream to UTF-16LE (an odd trailing byte is dropped); anything else is read
/// as UTF-8 with a lossy fallback, which is what our own CLIs emit.
pub(crate) fn decode_console_text(bytes: &[u8]) -> String {
    const UTF16LE_BOM: [u8; 2] = [0xFF, 0xFE];
    match bytes.strip_prefix(&UTF16LE_BOM[..]) {
        Some(text) => {
            let units: Vec<u16> = text
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect();
            String::from_utf16_lossy(&units)
        }
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// `UnRAR t <archive>` must report success (optionally with a password).
pub(crate) fn unrar_test(path: &Path, password: Option<&str>) -> (bool, String) {
    let mut cmd = Command::new(unrar_bin().expect("unrar"));
    cmd.arg("t").arg("-idq");
    if let Some(pw) = password {
        cmd.arg(format!("-p{pw}"));
    }
    cmd.arg(path);
    run(&mut cmd)
}

/// `UnRAR x <archive> <dest>/` must succeed; returns the output.
pub(crate) fn unrar_extract(path: &Path, dest: &Path, password: Option<&str>) -> (bool, String) {
    let mut cmd = Command::new(unrar_bin().expect("unrar"));
    cmd.arg("x").arg("-idq").arg("-o+").arg("-y");
    if let Some(pw) = password {
        cmd.arg(format!("-p{pw}"));
    }
    cmd.arg(path).arg(dest);
    run(&mut cmd)
}

/// Create a file of exactly `size` bytes holding a deterministic
/// compressible pattern (fast to generate, exercises the compressed path).
pub(crate) fn write_pattern_file(path: &Path, size: u64, seed: u8) {
    let mut f = std::fs::File::create(path).expect("create file");
    let mut chunk = Vec::with_capacity(1 << 20);
    let pat: Vec<u8> = (0..64u8)
        .map(|i| i.wrapping_mul(7).wrapping_add(seed))
        .collect();
    while (chunk.len() as u64) < (1 << 20) {
        chunk.extend_from_slice(&pat);
    }
    let mut left = size;
    while left > 0 {
        let n = left.min(chunk.len() as u64) as usize;
        f.write_all(&chunk[..n]).expect("write file");
        left -= n as u64;
    }
}

pub(crate) fn file_sha256(path: &Path) -> String {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    let mut f = std::fs::File::open(path).expect("open");
    let mut buf = vec![0u8; 1 << 20];
    loop {
        use std::io::Read;
        let n = f.read(&mut buf).expect("read");
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 of an in-memory byte slice.
pub(crate) fn file_sha256_bytes(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 72 MiB of compressible data — comfortably over the streaming
/// compression threshold (64 MiB) and over four 16 MiB volumes. Kept just
/// past both boundaries: the interop cases run WinRAR over this file
/// several times, so size directly bounds the test runtime.
pub(crate) const STREAM_SIZE: u64 = 72 * 1024 * 1024;

/// Correlated multi-channel samples (small per-sample deltas) of the kind
/// WinRAR's delta filter targets. We emit a delta filter for this data and
/// the real UnRAR must decode it byte-for-byte.
pub(crate) fn write_correlated_pcm(path: &Path, channels: usize, samples: usize) {
    let mut val = vec![0i32; channels];
    let mut state = 0xABCDEF01u64;
    let mut buf = Vec::with_capacity(channels * samples * 2);
    for _ in 0..samples {
        for v in &mut val {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            *v += ((state >> 33) as u32 % 8) as i32 - 4;
            buf.extend_from_slice(&(*v as i16).to_le_bytes());
        }
    }
    std::fs::write(path, &buf).unwrap();
}

/// Synthesize a minimal 16-bit PCM WAV so that real WinRAR applies its own
/// delta (audio) filter when archiving it.
pub(crate) fn write_wav(path: &Path, channels: u16, samples: u32) {
    let byte_rate = 44100u32 * channels as u32 * 2;
    let data_len = channels as u32 * samples * 2;
    let mut hdr = Vec::with_capacity(44);
    hdr.extend_from_slice(b"RIFF");
    hdr.extend_from_slice(&(36 + data_len).to_le_bytes());
    hdr.extend_from_slice(b"WAVE");
    hdr.extend_from_slice(b"fmt ");
    hdr.extend_from_slice(&16u32.to_le_bytes());
    hdr.extend_from_slice(&1u16.to_le_bytes()); // PCM
    hdr.extend_from_slice(&channels.to_le_bytes());
    hdr.extend_from_slice(&44100u32.to_le_bytes());
    hdr.extend_from_slice(&byte_rate.to_le_bytes());
    hdr.extend_from_slice(&(channels * 2).to_le_bytes());
    hdr.extend_from_slice(&16u16.to_le_bytes());
    hdr.extend_from_slice(b"data");
    hdr.extend_from_slice(&data_len.to_le_bytes());
    write_correlated_pcm(path, channels as usize, samples as usize);
    let mut full = hdr;
    let pcm = std::fs::read(path).unwrap();
    full.extend_from_slice(&pcm);
    std::fs::write(path, &full).unwrap();
}

pub(crate) fn opts_password(name: &str) -> Option<&'static str> {
    if name.starts_with("hp") || name.starts_with("enc") {
        Some("pw")
    } else {
        None
    }
}

// ── rar-rs reads, WinRAR creates ────────────────────────────────────────────

/// One `we_read_winrar_created_*` case: WinRAR creates an archive with
/// `switches`, then rar-rs must list it, read both members and stream
/// `a.bin` back byte-identically. Split per case so the harness can run
/// them in parallel — each one spends most of its time inside WinRAR.
pub(crate) fn winrar_created_case(switches: &[&str]) {
    let Some(rar_bin) = rar_bin() else {
        eprintln!("skipped: WinRAR not found");
        return;
    };
    let dir = temp_dir();
    let a = dir.path().join("a.bin");
    let b = dir.path().join("b.bin");
    write_pattern_file(&a, STREAM_SIZE, 11);
    write_pattern_file(&b, 2 * 1024 * 1024, 13);

    let name = "case.rar";
    let arc = dir.path().join(name);
    let mut cmd = Command::new(&rar_bin);
    cmd.arg("a");
    for sw in switches {
        cmd.arg(sw);
    }
    cmd.arg(&arc).arg(&a).arg(&b);
    cmd.current_dir(dir.path());
    let (ok, out) = run(&mut cmd);
    assert!(ok, "WinRAR failed to create {name}:\n{out}");

    // Read back with rar-rs (password when the switches set one).
    let password = switches.iter().any(|s| s.starts_with("-p")).then_some("pw");
    let first = rar_rs::discover_volumes(&arc)[0].clone();
    let mut rar = match password {
        Some(pw) => ArchiveReader::open_with(&first, OpenOptions::new().password(pw)).unwrap(),
        None => ArchiveReader::open(&first).unwrap(),
    };
    let names: Vec<String> = rar.entries().map(|e| e.name().to_string()).collect();
    let a_name = names
        .iter()
        .find(|n| n.ends_with("a.bin"))
        .unwrap_or_else(|| panic!("{name}: member a.bin missing from {names:?}"))
        .clone();
    let b_name = names
        .iter()
        .find(|n| n.ends_with("b.bin"))
        .unwrap_or_else(|| panic!("{name}: member b.bin missing from {names:?}"))
        .clone();
    let extracted_a = rar.read_entry(rar.unique_entry(&a_name).unwrap()).unwrap();
    let extracted_b = rar.read_entry(rar.unique_entry(&b_name).unwrap()).unwrap();
    assert_eq!(
        extracted_a.len(),
        STREAM_SIZE as usize,
        "{name}: a.bin size"
    );
    assert_eq!(
        extracted_b,
        std::fs::read(&b).unwrap(),
        "{name}: b.bin bytes"
    );
    // Verify a.bin content without loading it fully: compare a streamed
    // extraction hash.
    let out_dir = dir.path().join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    let mut rar = match password {
        Some(pw) => ArchiveReader::open_with(&first, OpenOptions::new().password(pw)).unwrap(),
        None => ArchiveReader::open(&first).unwrap(),
    };
    rar.extract_entry(rar.unique_entry(&a_name).unwrap(), &out_dir)
        .unwrap();
    assert_eq!(
        file_sha256(&out_dir.join(&a_name)),
        file_sha256(&a),
        "{name}: extracted a.bin differs"
    );
}

// ── >4 GiB single-file creation (P4 acceptance) ─────────────────────────────

/// Create a sparse file of `size` bytes (reads as zeros, allocates almost
/// nothing on disk).
pub(crate) fn create_sparse(path: &Path, size: u64) {
    let f = std::fs::File::create(path).expect("create sparse file");
    f.set_len(size).expect("extend sparse file");
}

/// 32 MiB of repeated text: compressible, uniform head (the incompressible
/// probe must not misfire), large enough to exercise dictionary selection.
pub(crate) fn write_rep_text(path: &Path, size: usize) {
    let block = b"The quick brown fox jumps over the lazy dog 0123456789.\r\n";
    let mut data = Vec::with_capacity(size);
    while data.len() < size {
        data.extend_from_slice(block);
    }
    data.truncate(size);
    std::fs::write(path, data).unwrap();
}

// ── -ts file times (WinRAR 7.23 aligned) ───────────────────────────────────

pub(crate) fn created_time(path: &Path) -> Option<std::time::SystemTime> {
    #[cfg(windows)]
    {
        std::fs::metadata(path).ok()?.created().ok()
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

/// One streamed-compression interop case: write `stream.bin` with `opts` at
/// `level`, then WinRAR must test and extract it byte-identically and our
/// own reader must round-trip it too. Split per case so the harness can run
/// the cases in parallel — each one spends most of its time inside WinRAR.
pub(crate) fn streamed_compressed_case(opts: WriterOptions, password: Option<&str>, level: u8) {
    let Some(unrar) = unrar_bin() else {
        eprintln!("skipped: WinRAR not found");
        return;
    };
    let _ = unrar;
    let dir = temp_dir();
    let src = dir.path().join("stream.bin");
    write_pattern_file(&src, STREAM_SIZE, 3);
    let name = "stream.rar";
    let arc = dir.path().join(name);
    {
        let mut rar = ArchiveWriter::create_with(&arc, opts).unwrap();
        rar.add_path_with(
            &src,
            EntryWriteOptions::new().compression_level(CompressionLevel::try_from(level).unwrap()),
        )
        .unwrap();
        rar.finish().unwrap();
    }
    // Multi-volume archives live in `name.partN.rar` files; the base path
    // itself never exists.
    let first = rar_rs::discover_volumes(&arc)[0].clone();
    let (ok, out) = unrar_test(&first, password);
    assert!(ok, "WinRAR rejected {name}:\n{out}");

    // WinRAR extraction must produce byte-identical data.
    let dest = dir.path().join("winrar-out");
    std::fs::create_dir_all(&dest).unwrap();
    let (ok, out) = unrar_extract(&first, &dest, password);
    assert!(ok, "WinRAR failed to extract {name}:\n{out}");
    assert_eq!(
        file_sha256(&dest.join("stream.bin")),
        file_sha256(&src),
        "WinRAR extracted different bytes for {name}"
    );

    // rar-rs must read its own streaming output back too.
    let mut rar = match password {
        Some(pw) => ArchiveReader::open_with(&first, OpenOptions::new().password(pw)).unwrap(),
        None => ArchiveReader::open(&first).unwrap(),
    };
    let out_path = dir.path().join("ours-out");
    std::fs::create_dir_all(&out_path).unwrap();
    rar.extract_entry(rar.unique_entry("stream.bin").unwrap(), &out_path)
        .unwrap();
    assert_eq!(
        file_sha256(&out_path.join("stream.bin")),
        file_sha256(&src),
        "rar-rs round-trip mismatch for {name}"
    );
}
