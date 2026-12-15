//! RAR 1.5–4.x host ID and attribute word.
//!
//! A Unix-host member stores the raw `st_mode` in the low bits of the 32-bit
//! attribute field — file-type bits included, so `0o100755` is the word
//! official rar 6.23 on Linux writes for a `-rwxr-xr-x` file — and a
//! Windows-host member stores DOS attribute bits in the same field. The host
//! ID in byte 15 says which. `model::FileHeader::host_attributes` reads that
//! word through the ID, so a reader that looked for the mode in the high half
//! would extract every Unix-mode member as `chmod 000`, and a writer that
//! stamped one fixed style would produce archives whose attributes the other
//! platform's tools reinterpret.
//!
//! No archive is vendored: the writer builds every case, and the read-side
//! cases patch the header and recompute its 16-bit checksum, the same way
//! `hostile_headers.rs` drives the field parser.

use std::path::Path;

use rar_rs::{
    ArchiveReader, ArchiveVersion, ArchiveWriter, CompressionLevel, EntryWriteOptions,
    WriterOptions,
};

/// RAR4 file-header fields this suite touches (RAR 3.0+ layout, name at
/// offset 32).
const R4_HOST_OS: usize = 15;
const R4_ATTR: usize = 28;
const R4_NAME: usize = 32;

/// RAR4 host IDs this suite names.
const HOST_WINDOWS: u8 = 2;
const HOST_UNIX: u8 = 3;

fn create(path: &Path) -> ArchiveWriter {
    ArchiveWriter::create_with(path, WriterOptions::new().compression(ArchiveVersion::V29))
        .expect("create a RAR4 archive")
}

fn store() -> EntryWriteOptions {
    EntryWriteOptions::new().compression_level(CompressionLevel::STORE)
}

/// `(start, head_type, head_size)` for every block of a RAR4 archive.
fn blocks(bytes: &[u8]) -> Vec<(usize, u8, usize)> {
    let mut out = Vec::new();
    let mut p = 7; // `Rar!\x1a\x07\x00`
    while p + 7 <= bytes.len() {
        let size = u16::from_le_bytes([bytes[p + 5], bytes[p + 6]]) as usize;
        if size < 7 || p + size > bytes.len() {
            break;
        }
        let head_type = bytes[p + 2];
        out.push((p, head_type, size));
        let data = if head_type == 0x74 {
            u32::from_le_bytes([bytes[p + 7], bytes[p + 8], bytes[p + 9], bytes[p + 10]]) as usize
        } else {
            0
        };
        p += size + data;
    }
    out
}

/// Start offset of the RAR4 file header of the member named `name`.
fn file_header(bytes: &[u8], name: &str) -> usize {
    let at = bytes
        .windows(name.len())
        .position(|w| w == name.as_bytes())
        .unwrap_or_else(|| panic!("no member header named {name}"));
    at - R4_NAME
}

fn host_of(bytes: &[u8], start: usize) -> u8 {
    bytes[start + R4_HOST_OS]
}

fn attr_of(bytes: &[u8], start: usize) -> u32 {
    u32::from_le_bytes(
        bytes[start + R4_ATTR..start + R4_ATTR + 4]
            .try_into()
            .unwrap(),
    )
}

/// Rewrite the host ID and attribute word of the header at `start` and its
/// 16-bit head checksum (over `[2..head_size]`, the RAR4 convention).
fn patch_header(bytes: &mut [u8], start: usize, host_os: u8, attributes: u32) {
    let size = u16::from_le_bytes([bytes[start + 5], bytes[start + 6]]) as usize;
    bytes[start + R4_HOST_OS] = host_os;
    bytes[start + R4_ATTR..start + R4_ATTR + 4].copy_from_slice(&attributes.to_le_bytes());
    let crc = (crc32fast::hash(&bytes[start + 2..start + size]) & 0xffff) as u16;
    bytes[start..start + 2].copy_from_slice(&crc.to_le_bytes());
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

// ── Writer: the word follows the running platform ──────────────────────────

/// A Unix writer stamps `host_os = 3` and the raw `st_mode`, unshifted. The
/// word official rar 6.23 on Linux writes for the same file is byte-identical
/// (`ed 81 00 00` for `0o100755`), which is what the parity suite compares.
#[cfg(unix)]
#[test]
fn unix_writer_stamps_the_raw_mode() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("tool.sh");
    std::fs::write(&src, b"#!/bin/sh\necho hi\n").unwrap();
    std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o751)).unwrap();

    let path = dir.path().join("mode.rar");
    let mut writer = create(&path);
    writer.add_path_with(&src, store()).unwrap();
    writer.finish().unwrap();

    let bytes = std::fs::read(&path).unwrap();
    let head = file_header(&bytes, "tool.sh");
    assert_eq!(host_of(&bytes, head), HOST_UNIX, "host_os must name Unix");
    assert_eq!(
        attr_of(&bytes, head),
        0o100751,
        "the attribute word is the raw st_mode; shifting it into the high half \
         is what the reader no longer looks at"
    );
}

/// The directory counterpart: `st_mode` with `S_IFDIR`, not a DOS bit.
#[cfg(unix)]
#[test]
fn unix_writer_stamps_the_directory_mode() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("sub");
    std::fs::create_dir(&src).unwrap();
    std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o750)).unwrap();

    let path = dir.path().join("dirmode.rar");
    let mut writer = create(&path);
    writer.add_directory_as(&src, "sub").unwrap();
    writer.finish().unwrap();

    let bytes = std::fs::read(&path).unwrap();
    let head = file_header(&bytes, "sub");
    assert_eq!(host_of(&bytes, head), HOST_UNIX, "host_os must name Unix");
    assert_eq!(
        attr_of(&bytes, head),
        0o040750,
        "0o040750 == S_IFDIR | 0750"
    );
}

/// A Windows writer keeps the DOS shape: `host_os = 2` and attribute bits, so
/// a `UnRAR` restores them through `SetFileAttributesW` instead of `chmod`.
#[cfg(windows)]
#[test]
fn windows_writer_stamps_dos_bits() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("plain.bin");
    std::fs::write(&src, b"payload\n").unwrap();

    let path = dir.path().join("dos.rar");
    let mut writer = create(&path);
    writer.add_path_with(&src, store()).unwrap();
    writer.finish().unwrap();

    let bytes = std::fs::read(&path).unwrap();
    let head = file_header(&bytes, "plain.bin");
    assert_eq!(
        host_of(&bytes, head),
        HOST_WINDOWS,
        "host_os must name Windows"
    );
    assert_eq!(
        attr_of(&bytes, head),
        0x20,
        "a plain file carries FILE_ATTRIBUTE_ARCHIVE only, like WinRAR"
    );
}

// ── Reader: the word reaches the entry unshifted ───────────────────────────

/// The attribute word is visible on the entry as the header carries it, and
/// the host ID normalizes to the shared (0 = Windows, 1 = Unix) axis. This is
/// the input `host_attributes` sees; the extraction cases below pin what it
/// does with it.
#[test]
fn the_unix_attribute_word_passes_through_unshifted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("raw.rar");
    let mut writer = create(&path);
    writer
        .add_bytes_with("a.bin", b"payload\n", store())
        .unwrap();
    writer.finish().unwrap();

    let mut bytes = std::fs::read(&path).unwrap();
    let head = file_header(&bytes, "a.bin");
    patch_header(&mut bytes, head, HOST_UNIX, 0o100751);
    let patched = dir.path().join("patched.rar");
    std::fs::write(&patched, &bytes).unwrap();

    let archive = ArchiveReader::open(&patched).unwrap();
    let entry = archive.entries().next().unwrap();
    assert_eq!(entry.host_os_raw(), u64::from(HOST_UNIX));
    assert_eq!(entry.host_os(), 1, "the shared axis has one Unix code");
    assert_eq!(entry.attributes(), 0o100751);
    assert_eq!(entry.host_os_name(), "Unix");
    drop(archive);

    let mut archive = ArchiveReader::open(&patched).unwrap();
    let id = archive.unique_entry("a.bin").expect("one member");
    let data = archive.read_entry(id).unwrap();
    assert_eq!(data, b"payload\n", "the patched header still decodes");
}

// ── Extraction: the mode the header names is the mode restored ─────────────

/// Writer and reader agree on their own output: a 0600 file stays 0600.
#[cfg(unix)]
#[test]
fn a_unix_mode_survives_the_round_trip() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("secret.txt");
    std::fs::write(&src, b"shh\n").unwrap();
    std::fs::set_permissions(&src, std::fs::Permissions::from_mode(0o600)).unwrap();

    let path = dir.path().join("mode.rar");
    let mut writer = create(&path);
    writer.add_path_with(&src, store()).unwrap();
    writer.finish().unwrap();

    let out = dir.path().join("out");
    let mut archive = ArchiveReader::open(&path).unwrap();
    archive.extract_all(&out).unwrap();
    assert_eq!(
        mode_of(&out.join("secret.txt")),
        0o600,
        "the stored mode must come back instead of the 0644 default"
    );
}

/// The reader honors the word a *foreign* Unix-host writer stored, not just
/// its own: patch a member to `0o100751` and require 0751 on disk. A reader
/// that masked `attributes >> 16` would restore mode 0 here.
#[cfg(unix)]
#[test]
fn a_patched_unix_mode_is_restored() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("patched.rar");
    let mut writer = create(&path);
    writer
        .add_bytes_with("a.bin", b"payload\n", store())
        .unwrap();
    writer.finish().unwrap();

    let mut bytes = std::fs::read(&path).unwrap();
    let head = file_header(&bytes, "a.bin");
    patch_header(&mut bytes, head, HOST_UNIX, 0o100751);
    std::fs::write(&path, &bytes).unwrap();

    let out = dir.path().join("out");
    let mut archive = ArchiveReader::open(&path).unwrap();
    archive.extract_all(&out).unwrap();
    assert_eq!(
        mode_of(&out.join("a.bin")),
        0o751,
        "0o100751 is a regular file with rwxr-x--x"
    );
}

// ── Service blocks carry the same host ID ─────────────────────────────────

/// The archive comment is a `NEWSUB` `CMT` block shaped like a file header,
/// so its host ID is the same platform marker as a member's — official rar
/// 6.23 on Linux writes `3` there and WinRAR on Windows writes `2`. A single
/// fixed `2` would make a Unix archive claim Windows in one block and Unix in
/// the next.
#[test]
fn the_comment_block_follows_the_writer_host() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("comment.rar");
    let mut writer = create(&path);
    writer
        .set_archive_comment(b"hello comment\n".to_vec())
        .unwrap();
    writer
        .add_bytes_with("a.txt", b"payload\n", store())
        .unwrap();
    writer.finish().unwrap();

    let bytes = std::fs::read(&path).unwrap();
    let cmt = blocks(&bytes)
        .into_iter()
        .find(|&(_, head_type, _)| head_type == 0x7a)
        .map(|(start, ..)| start)
        .expect("a NEWSUB comment block");
    let member = file_header(&bytes, "a.txt");
    let expected = if cfg!(windows) {
        HOST_WINDOWS
    } else {
        HOST_UNIX
    };
    assert_eq!(
        host_of(&bytes, cmt),
        host_of(&bytes, member),
        "the comment block must name the same host as a member header"
    );
    assert_eq!(
        host_of(&bytes, cmt),
        expected,
        "the comment block must name the writer's host"
    );
}
