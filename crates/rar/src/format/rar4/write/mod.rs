//! RAR4 header serialization and archive creation.
//!
//! This module writes the fixed-width RAR 3.x/4.x container format:
//! 7-byte signature, 13-byte main header, 32+N-byte file headers with
//! 16-bit CRC, and the 7-byte end-of-archive block.
//!
//! The member-addition orchestration is split by role: [`add`] holds the
//! member entry points and catalog bookkeeping, [`encode`] the codec and
//! cipher dispatch, [`emit`] the segment/volume emission, [`stream`] the
//! bounded-memory large-member path and `batch` the parallel batch (feature
//! `parallel`).

pub(crate) mod add;
#[cfg(feature = "parallel")]
pub(crate) mod batch;
mod cbc;
pub(crate) mod emit;
pub(crate) mod encode;
pub(crate) mod stream;

use crate::error::{RarError, RarResult};
use crate::format::dispatch::dos_time::epoch_to_local_civil;
use crate::format::dispatch::legacy_checksum::header_crc16;
pub(crate) use crate::format::rar4::comment::build_member_comment_block;
use crate::format::rar4::{
    COMM_HEAD, ENDARC_HEAD, FHD_UNICODE, FILE_HEAD, LONG_BLOCK, MAIN_HEAD, RAR4_METHOD_STORE,
};

/// Fixed main header size (CRC + type + flags + size + 2 reserved fields).
const MAIN_HEADER_SIZE: u16 = 13;

/// Base file header size (before name, salt, ext-time).
pub(crate) const FILE_HEADER_FIXED_SIZE: u16 = 32;

/// End-of-archive header size of a single-volume archive (the short form).
const ENDARC_HEADER_SIZE: u16 = 7;

/// End-of-archive header size of a multi-volume set. Every volume of a set
/// carries the 20-byte form (WinRAR 4.20+), whatever the naming family.
const ENDARC_VOLUME_HEADER_SIZE: u16 = 20;

/// HEAD_FLAGS base of a volume-set ENDARC_HEAD (WinRAR writes `0x400e`;
/// `EHFL_NEXTVOLUME` — bit 0 — is ORed in on every volume but the last).
const ENDARC_VOLUME_FLAGS: u16 = 0x400e;

// ── CRC16 helper ────────────────────────────────────────────────────────────

/// Patch the CRC16 at position `start` in `buf`, covering bytes `[start+2..]`.
fn patch_crc16(buf: &mut [u8], start: usize) {
    let crc = header_crc16(&buf[start + 2..]);
    buf[start..start + 2].copy_from_slice(&crc.to_le_bytes());
}

// ── Main header ─────────────────────────────────────────────────────────────

/// Build a 13-byte MAIN_HEAD block.
///
/// `flags` carries the MHD_* bits (e.g. `MHD_SOLID | MHD_PASSWORD | MHD_VOLUME`).
/// WinRAR does **not** set `LONG_BLOCK` on the main header (the block has no
/// data area and its `head_size` sits at a fixed offset) — verified byte-for-byte
/// against WinRAR 3.00–6.23 `-ma4`; we match that.
pub(crate) fn build_main_header(flags: u16) -> [u8; 13] {
    let mut buf = [0u8; 13];
    // CRC filled last.
    buf[2] = MAIN_HEAD;
    buf[3..5].copy_from_slice(&flags.to_le_bytes());
    buf[5..7].copy_from_slice(&MAIN_HEADER_SIZE.to_le_bytes());
    // reserved1 (2 bytes) + reserved2 (4 bytes) stay zero.
    patch_crc16(&mut buf, 0);
    buf
}

// ── File header ─────────────────────────────────────────────────────────────

/// Parameters for building a FILE_HEAD block.
pub(crate) struct FileHeaderParams<'a> {
    /// FHD_* flags (without LONG_BLOCK, without dict bits — those are added
    /// automatically).
    pub flags: u16,
    /// Compressed data size on disk (after encryption padding).
    pub packed_size: u32,
    /// Original uncompressed size.
    pub unpacked_size: u32,
    /// Host OS (0 = DOS, 2 = Windows, 3 = Unix).
    pub host_os: u8,
    /// CRC-32 of the uncompressed data.
    pub file_crc: u32,
    /// DOS-format modification time (10/6/6 packed fields).
    pub file_time: u32,
    /// Compression version (15, 20, 26, or 29).
    pub unp_ver: u8,
    /// Method byte (0x30 = store, 0x31–0x35 = m1–m5).
    pub method: u8,
    /// File name bytes (already encoded; use `encode_file_name` for Unicode).
    pub name: &'a [u8],
    /// On-disk file attributes, styled by [`Self::host_os`]: DOS bits on a
    /// Windows host (`0x20` archive for files, `0x10` directory) or the raw
    /// `st_mode` on any other host. Membership is not decided here — a
    /// directory is the all-ones [`Self::window_bits`] marker.
    pub attr: u32,
    /// Window-bits value (flags bits 5–7): 0..=6 encode a 64 KiB – 4 MiB
    /// dictionary for compressed members; 7 marks a directory member
    /// (see `DIRECTORY_WINDOW_BITS`).
    pub window_bits: u8,
    /// Optional 8-byte salt for encrypted members.
    pub salt: Option<[u8; 8]>,
    /// Optional extended time field (FHD_EXTTIME).
    pub ext_time: Option<&'a [u8]>,
}

/// Build a FILE_HEAD block. Returns the serialized header bytes (without the
/// data payload).
pub(crate) fn build_file_header(p: &FileHeaderParams<'_>) -> RarResult<Vec<u8>> {
    let name_len = p.name.len();
    let salt_len = if p.salt.is_some() { 8 } else { 0 };
    let ext_len = p.ext_time.map_or(0, |e| e.len());
    let head_size = FILE_HEADER_FIXED_SIZE as usize + name_len + salt_len + ext_len;

    let dict_flags = u16::from(p.window_bits) << 5;
    let flags = p.flags | dict_flags | LONG_BLOCK;

    let mut buf = Vec::with_capacity(head_size);
    // CRC placeholder (2 bytes)
    buf.extend_from_slice(&[0u8; 2]);
    // head_type
    buf.push(FILE_HEAD);
    // flags
    buf.extend_from_slice(&flags.to_le_bytes());
    // head_size
    buf.extend_from_slice(&(head_size as u16).to_le_bytes());
    // packed_size
    buf.extend_from_slice(&p.packed_size.to_le_bytes());
    // unpacked_size
    buf.extend_from_slice(&p.unpacked_size.to_le_bytes());
    // host_os
    buf.push(p.host_os);
    // file_crc
    buf.extend_from_slice(&p.file_crc.to_le_bytes());
    // file_time
    buf.extend_from_slice(&p.file_time.to_le_bytes());
    // unp_ver
    buf.push(p.unp_ver);
    // method
    buf.push(p.method);
    // name_size
    buf.extend_from_slice(&(name_len as u16).to_le_bytes());
    // For RAR 1.5 UnRAR also reads the DOS directory bit on Unix hosts.
    // It aliases group-write, so 0664 files would be decoded as directories.
    let attr = if p.unp_ver == 15 && p.host_os == 3 && p.window_bits != 7 {
        p.attr & !0x10
    } else {
        p.attr
    };
    buf.extend_from_slice(&attr.to_le_bytes());
    // name
    buf.extend_from_slice(p.name);
    // salt
    if let Some(salt) = &p.salt {
        buf.extend_from_slice(salt);
    }
    // ext_time
    if let Some(ext) = p.ext_time {
        buf.extend_from_slice(ext);
    }

    patch_crc16(&mut buf, 0);
    Ok(buf)
}

/// Build the legacy RAR 1.5–2.9 per-file comment block (`COMM_HEAD` 0x75):
/// the caller nests it after the extended-time area of a `FHD_COMMENT`
/// `FILE_HEAD`. RAR 3.x/4.x member comments do **not** use this block — they
/// are `CMT` sub-blocks (see
/// [`build_member_comment_block`]).
/// The comment is stored uncompressed (method `0x30`); the payload is the raw
/// text bytes (UTF-8). Layout:
/// `HEAD_CRC(2) HEAD_TYPE(1)=0x75 HEAD_FLAGS(2) HEAD_SIZE(2) UNP_SIZE(2)
///  UNP_VER(1) METHOD(1)=0x30 COMM_CRC(2) payload`.
pub(crate) fn build_file_comment_block(comment: &[u8]) -> Vec<u8> {
    // Layout verified against a genuine RAR2 archive comment (a 2.90 writer
    // run with `-z`, see `tests/support/corpus.rs::rar2_main_comment`):
    // HEAD_CRC(2) +
    // HEAD_TYPE(1) + HEAD_FLAGS(2) + HEAD_SIZE(2) + UNP_SIZE(2) + UNP_VER(1)
    // + METHOD(1) + COMM_CRC(2), then the payload. UnRAR rejected the previous
    // 12-byte variant (no UNP_SIZE) with "file header is corrupt".
    let head_size = 13 + comment.len();
    let mut buf = Vec::with_capacity(head_size);
    buf.extend_from_slice(&[0u8; 2]); // HEAD_CRC placeholder
    buf.push(COMM_HEAD);
    buf.extend_from_slice(&0u16.to_le_bytes()); // HEAD_FLAGS
    buf.extend_from_slice(&(head_size as u16).to_le_bytes()); // HEAD_SIZE
    buf.extend_from_slice(&(comment.len() as u16).to_le_bytes()); // UNP_SIZE
    buf.push(29); // UNP_VER (RAR4)
    buf.push(RAR4_METHOD_STORE); // METHOD (store)
    buf.extend_from_slice(&header_crc16(comment).to_le_bytes()); // COMM_CRC
    buf.extend_from_slice(comment);
    // HEAD_CRC covers the 11-byte subblock header body only; the comment
    // payload follows the covered region (verified against a genuine block:
    // its stored CRC matching `crc32(body[2:13])`, not `[2:head_size]`).
    let crc = header_crc16(&buf[2..13]);
    buf[..2].copy_from_slice(&crc.to_le_bytes());
    buf
}

// ── End-of-archive ──────────────────────────────────────────────────────────

/// Build the 7-byte ENDARC_HEAD block of a **single-volume** archive.
///
/// For header-encrypted archives (`-hp`), this marks the end of the
/// encrypted group. For plain archives, this block is optional but
/// WinRAR writes it anyway; its flags carry WinRAR's `0x4000` base and no
/// volume fields.
pub(crate) fn build_endarc_single() -> [u8; 7] {
    let mut buf = [0u8; 7];
    buf[2] = ENDARC_HEAD;
    buf[3..5].copy_from_slice(&0x4000u16.to_le_bytes());
    buf[5..7].copy_from_slice(&ENDARC_HEADER_SIZE.to_le_bytes());
    patch_crc16(&mut buf, 0);
    buf
}

/// Build the 20-byte ENDARC_HEAD block of a multi-volume set. Layout
/// (verified byte-for-byte against WinRAR 5.91/6.23):
/// `HEAD_CRC(2) HEAD_TYPE(1)=0x7b HEAD_FLAGS(2) HEAD_SIZE(2)=0x14
///  prefix_crc32(4) volume_index(2) 0(7)`.
///
/// `prefix_crc32` is the CRC-32 of the raw volume bytes written before this
/// block (the "protected prefix", the same range the inline recovery record
/// covers); `volume_index` is the zero-based volume number; `next_volume`
/// sets `EHFL_NEXTVOLUME` on every volume but the last. The seven trailing
/// zero bytes are what makes WinRAR's `use_trailer_format` pick the trailer
/// `.rev` layout.
pub(crate) fn build_endarc(next_volume: bool, prefix_crc32: u32, volume_index: u16) -> [u8; 20] {
    let mut buf = [0u8; 20];
    buf[2] = ENDARC_HEAD;
    let flags = ENDARC_VOLUME_FLAGS | u16::from(next_volume);
    buf[3..5].copy_from_slice(&flags.to_le_bytes());
    buf[5..7].copy_from_slice(&ENDARC_VOLUME_HEADER_SIZE.to_le_bytes());
    buf[7..11].copy_from_slice(&prefix_crc32.to_le_bytes());
    buf[11..13].copy_from_slice(&volume_index.to_le_bytes());
    // bytes 13..20 stay zero (the trailer the `.rev` layout keys on).
    patch_crc16(&mut buf, 0);
    buf
}

/// On-disk size of a volume-set ENDARC block, for volume-budget arithmetic:
/// the 20 plaintext bytes, or `[8-byte salt][align16(20)]` under `-hp`
/// header encryption. RAR 1.5/2.x volumes end with the payload, so the RAR
/// 2.x container (`unp_ver` < 29) reserves nothing. Every split/defer
/// decision must reserve this much.
pub(crate) fn endarc_volume_reserve(header_encryption: bool, unp_ver: u8) -> u64 {
    if unp_ver < 29 {
        return 0;
    }
    let plain = u64::from(ENDARC_VOLUME_HEADER_SIZE);
    if header_encryption {
        8 + plain.next_multiple_of(16)
    } else {
        plain
    }
}

/// Encrypt a RAR4 block header for a `-hp` header-encrypted archive.
///
/// Every block after the main header (file headers, end-of-archive) is
/// stored on disk as `[8-byte salt][AES-128-CBC ciphertext]`, where the
/// ciphertext is the full block header (7-byte prefix + body) zero-padded
/// to a 16-byte multiple. This mirrors the read side (`read_encrypted_block`
/// in `format/rar4/mod.rs`), which reads the 8-byte salt, derives the key, and
/// decrypts `align16(head_size)` bytes back into the header.
///
/// Returns the bytes to write and their on-disk length (`8 + align16`).
pub(crate) fn encrypt_block_header(header: &[u8], password: &str) -> RarResult<(Vec<u8>, u64)> {
    let align16 = (header.len() + 15) & !15;
    let mut plain = header.to_vec();
    plain.resize(align16, 0);
    let mut salt = [0u8; 8];
    rand::fill(&mut salt);
    let mut cipher = crate::crypto::Rar30Cipher::new(password.as_bytes(), Some(salt))
        .map_err(|e| RarError::format(format!("RAR4 header key setup: {e:?}")))?;
    cipher
        .encrypt_in_place(&mut plain)
        .map_err(|e| RarError::format(format!("RAR4 header encrypt: {e:?}")))?;
    let mut out = Vec::with_capacity(8 + plain.len());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&plain);
    let on_disk_len = 8u64 + align16 as u64;
    Ok((out, on_disk_len))
}

// ── Filename encoding ───────────────────────────────────────────────────────

/// Encode a filename for the RAR4 FILE_HEAD.
///
/// Returns `(encoded_name, flags)` where `flags` includes `FHD_UNICODE` if
/// the name was encoded using the RAR4 Unicode extension.
pub(crate) fn encode_file_name(name: &str) -> (Vec<u8>, u16) {
    // WinRAR stores the host's own separator (a Windows `-ma4` archive uses
    // `\`); the model and the CLI keep the portable `/`, so translate here.
    let name = if cfg!(windows) {
        name.replace('/', "\\")
    } else {
        name.to_string()
    };
    let name = name.as_str();
    // If the name is pure ASCII, store it as-is (no FHD_UNICODE).
    if name.is_ascii() {
        return (name.as_bytes().to_vec(), 0);
    }
    // RAR 3.0 "old name": the ANSI name + NUL, then a stream that rebuilds the
    // Unicode name. Its first byte is the high byte shared by the compact
    // one-byte codes (WinRAR uses 1 when no unit exceeds 0xFF); then 2-bit
    // modes packed MSB-first, four per flag byte, each followed by its data
    // bytes in order: 0 = one literal byte, 1 = HighByte<<8 | byte, 2 = two
    // bytes LE, 3 = copy a run from the ANSI name (Length byte = run - 2, read
    // at the same decoded position). Derived from WinRAR 6.23's output over a
    // name matrix (ASCII prefixes, GBK characters, mixed high bytes and a
    // surrogate pair).
    let ansi_name: Vec<u8> = match crate::format::legacy_names::encode_system_ansi(name) {
        Some(ansi) => ansi,
        None => name
            .chars()
            .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
            .collect(),
    };
    let units: Vec<u16> = name.encode_utf16().collect();
    let high = units
        .iter()
        .find(|unit| **unit > 0xFF)
        .map_or(1, |unit| (unit >> 8) as u8);

    let mut items: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut i = 0;
    while i < units.len() {
        // Two or more characters equal to the ANSI name's bytes at the same
        // positions are copied as one run (mode 3).
        let mut run = 0;
        while i + run < units.len()
            && ansi_name
                .get(i + run)
                .is_some_and(|&b| units[i + run] == u16::from(b))
        {
            run += 1;
        }
        if run >= 2 {
            let n = run.min(0x7F + 2);
            items.push((3, vec![(n - 2) as u8]));
            i += n;
            continue;
        }
        let unit = units[i];
        if unit <= 0xFF {
            items.push((0, vec![unit as u8]));
        } else if unit >> 8 == u16::from(high) {
            items.push((1, vec![(unit & 0xFF) as u8]));
        } else {
            items.push((2, vec![(unit & 0xFF) as u8, (unit >> 8) as u8]));
        }
        i += 1;
    }

    let mut ext = vec![high];
    for group in items.chunks(4) {
        let modes: Vec<u8> = group.iter().map(|(mode, _)| *mode).collect();
        ext.push(encode_flag_byte(&modes));
        for (_, data) in group {
            ext.extend_from_slice(data);
        }
    }

    let mut result = ansi_name;
    result.push(0);
    result.extend_from_slice(&ext);
    (result, FHD_UNICODE)
}

/// Pack up to four 2-bit mode codes into one flag byte (MSB first); unused
/// low slots are zero-padded.
fn encode_flag_byte(modes: &[u8]) -> u8 {
    debug_assert!(modes.len() <= 4 && modes.iter().all(|&m| m < 4));
    let mut flag = 0u8;
    for &m in modes {
        flag = (flag << 2) | m;
    }
    flag <<= 2 * (4 - modes.len());
    flag
}

// ── DOS time encoding ───────────────────────────────────────────────────────

/// Convert a Unix timestamp (seconds since epoch) to the RAR4/RAR13 DOS
/// time field. The conversion is shared with RAR 1.3/1.4; see
/// [`crate::format::dispatch::dos_time::unix_to_dos_time`].
pub(crate) use crate::format::dispatch::dos_time::unix_to_dos_time;

// ── Extended time field ─────────────────────────────────────────────────────

/// Build the FHD_EXTTIME field for a file header.
///
/// The ext-time field carries sub-second precision and the DOS fields'
/// odd-second flags. RAR4 lays it out as a 2-byte flags word — one nibble per
/// field, mtime/ctime/atime/arctime from the top — followed by the fields in
/// that order. Each present nibble is `PRESENT (0x8) | ADD_SECOND (0x4) | tick
/// byte count`; the 100-ns tick count is three little-endian bytes (WinRAR
/// always writes three when the field has a fractional second — verified on
/// 6.23), and ctime/atime carry a 4-byte DOS time of their own before theirs.
/// The mtime nibble is absent when the header's DOS field already carries it;
/// ctime/atime are always present, since their seconds live in the area.
/// Matches what WinRAR writes and what `decode_ext_time` decodes.
pub(crate) fn build_ext_time(
    mtime: u32,
    mtime_ns: Option<u32>,
    ctime: Option<(u32, u32)>,
    atime: Option<(u32, u32)>,
) -> Option<Vec<u8>> {
    let push_ticks = |ext: &mut Vec<u8>, nibble: u16, ticks: u32| {
        if nibble & 0x3 != 0 {
            ext.push((ticks & 0xFF) as u8);
            ext.push(((ticks >> 8) & 0xFF) as u8);
            ext.push((ticks >> 16) as u8);
        }
    };
    let count = |ticks: u32| if ticks == 0 { 0u16 } else { 3 };
    // DOS seconds have 2-second resolution; an odd local second is recovered
    // through ADD_SECOND.
    let mtime_ticks = mtime_ns.unwrap_or(0) / 100;
    let mtime_add = epoch_to_local_civil(mtime) % 2 == 1;
    let mtime_nibble: u16 = if mtime_ticks == 0 && !mtime_add {
        0
    } else {
        0x8 | if mtime_add { 0x4 } else { 0 } | count(mtime_ticks)
    };
    // `(nibble, ticks, DOS time)` for a self-describing ctime/atime.
    let field = |(secs, ns): (u32, u32)| -> (u16, u32, u32) {
        let add_second = epoch_to_local_civil(secs) % 2 == 1;
        let ticks = ns / 100;
        (
            0x8 | if add_second { 0x4 } else { 0 } | count(ticks),
            ticks,
            unix_to_dos_time(secs),
        )
    };
    let ctime = ctime.map(field);
    let atime = atime.map(field);

    let flags: u16 =
        (mtime_nibble << 12) | (ctime.map_or(0, |f| f.0) << 8) | (atime.map_or(0, |f| f.0) << 4);
    if flags == 0 {
        return None;
    }

    let mut ext = Vec::new();
    ext.extend_from_slice(&flags.to_le_bytes());
    push_ticks(&mut ext, mtime_nibble, mtime_ticks);
    for (nibble, ticks, dos) in [ctime, atime].into_iter().flatten() {
        ext.extend_from_slice(&dos.to_le_bytes());
        push_ticks(&mut ext, nibble, ticks);
    }
    Some(ext)
}

/// `FHD_EXTTIME` record for a member of a legacy container whose
/// **container** version is `container_unp_ver` (not the member's codec
/// version).
///
/// The extended-time area is a RAR 3.0+ header feature. WinRAR 4.20/6.23
/// write it for a `-ma4` store member even though that member's codec
/// `unp_ver` is 20 (the container is 29), so gating on the *member* version
/// suppressed the odd-second ADD_SECOND that the official tools emit. RAR
/// 1.5/2.x containers (`-ma2`/`-ma15`) must stay without it: pre-3.0 readers
/// (RAR/UnRAR 2.90) size a 2.x file header as `32 + name` and report "the
/// file header is corrupt" when the area is present (verified; 2.90 also
/// cannot restore the odd second anyway). Emitting only when the mtime
/// actually needs it (odd second or sub-second) is exactly the official
/// behaviour, so RAR 1.5/2.x archives keep 2.90 compatibility.
pub(crate) fn build_member_ext_time(
    container_unp_ver: u8,
    mtime: u32,
    mtime_ns: Option<u32>,
    ctime: Option<(u32, u32)>,
    atime: Option<(u32, u32)>,
) -> Option<Vec<u8>> {
    if container_unp_ver < 29 {
        return None;
    }
    build_ext_time(mtime, mtime_ns, ctime, atime)
}

/// `(ctime, atime)`, each `(unix seconds, nanoseconds)` and optional.
pub(crate) type MemberExtraTimes = (Option<(u32, u32)>, Option<(u32, u32)>);

/// The ctime/atime a RAR4 member carries when `-tsc`/`-tsa` are on, in the same
/// Unix-seconds convention the mtime is passed in (each DOS field converts on
/// the way out). Windows reads them through `GetFileTime` like the RAR5
/// writer; Unix through `MetadataExt`.
pub(crate) fn member_extra_times(
    save_ctime: bool,
    save_atime: bool,
    precision_seconds: bool,
    meta: &std::fs::Metadata,
    path: &std::path::Path,
) -> MemberExtraTimes {
    // `-ts1` drops the fractional second, like the mtime path.
    let zero_ns = |time: Option<(u32, u32)>| time.map(|(secs, _)| (secs, 0));
    let strip = |time: Option<(u32, u32)>| {
        if precision_seconds {
            zero_ns(time)
        } else {
            time
        }
    };
    (
        strip(
            save_ctime
                .then(|| platform_time(meta, path, false))
                .flatten(),
        ),
        strip(
            save_atime
                .then(|| platform_time(meta, path, true))
                .flatten(),
        ),
    )
}

#[cfg(unix)]
fn platform_time(
    meta: &std::fs::Metadata,
    _path: &std::path::Path,
    want_access: bool,
) -> Option<(u32, u32)> {
    use std::os::unix::fs::MetadataExt;
    let (secs, ns) = if want_access {
        (meta.atime(), meta.atime_nsec())
    } else {
        (meta.ctime(), meta.ctime_nsec())
    };
    Some(if secs < 0 {
        (0, 0)
    } else {
        (crate::civil_time::clamp_unix_secs_u32(secs), ns as u32)
    })
}

#[cfg(windows)]
fn platform_time(
    _meta: &std::fs::Metadata,
    path: &std::path::Path,
    want_access: bool,
) -> Option<(u32, u32)> {
    crate::fs::windows::file_time(path, want_access).map(|(secs, ns)| {
        if secs < 0 {
            (0, 0)
        } else {
            (crate::civil_time::clamp_unix_secs_u32(secs), ns)
        }
    })
}

#[cfg(not(any(unix, windows)))]
fn platform_time(
    _meta: &std::fs::Metadata,
    _path: &std::path::Path,
    _want_access: bool,
) -> Option<(u32, u32)> {
    None
}

/// The member `unp_ver` a RAR4 FILE_HEAD carries for `requested_level`: WinRAR
/// writes a RAR 2.x member (`20`) when the requested level is 0 and the
/// archive's own version (`29`) otherwise — even when a level ≥ 1 member ends
/// up STORE, and even inside a `v29` container. An **encrypted** member keeps
/// `29`: its `-p` layout (the RAR29 salt + block cipher) is the v29 one, so a
/// `20` header would make readers dispatch the wrong cipher. Verified against
/// WinRAR 6.23 `-ma4` (`-m0` writes 20, `-m1`..`-m5` and `-m0 -p` write 29).
pub(crate) fn member_unp_ver(archive_unp_ver: u8, requested_level: u8, encrypted: bool) -> u8 {
    if requested_level == 0 && !encrypted && archive_unp_ver >= 29 {
        20
    } else {
        archive_unp_ver
    }
}

/// WinRAR's `FHD` dictionary/window bits for a RAR4 archive whose largest
/// member (non-solid) or whole run (solid) spans `size` uncompressed bytes:
/// `clamp(ceil_log2(size) - 16, min, 6)`, `min` 1 (128 KiB) non-solid and 4
/// (1 MiB) solid. The bits are archive-wide, not per member — verified against
/// WinRAR 6.23 `-ma4`: non-solid 60000→1, 200000→2, 500000→3, 2M→5, 8M→6 and
/// an 8 MiB + 10 KiB pair gets 6 for both; solid 60000/200000/500000→4, 2M→5,
/// 8M→6. The declared window never falls below the member (or run) size, so it
/// can never be smaller than the window the encoder actually references.
pub(crate) fn dict_bits(size: u64, solid: bool) -> u8 {
    let ceil_log2 = if size == 0 {
        0
    } else {
        64 - (size - 1).leading_zeros()
    };
    let min = if solid { 4 } else { 1 };
    ceil_log2.saturating_sub(16).clamp(min, 6) as u8
}

/// The archive-wide `FHD` window bits a RAR4 archive declares, by member
/// version. The RAR 2.x family (`unp_ver` < 29) predates the size-driven rule
/// and always declares the era's 1 MiB dictionary — WinRAR 2.90 writes 4 for
/// every archive (store/compress/solid alike), and 1 MiB is also the RAR 2.x
/// dictionary ceiling, so the size-based rule would over-declare there. RAR
/// 3.0+ (`29`) uses [`dict_bits`].
pub(crate) fn archive_dict_bits(unp_ver: u8, size: u64, solid: bool) -> u8 {
    if unp_ver < 29 {
        4
    } else {
        dict_bits(size, solid)
    }
}

/// The window bits the writer declares and bounds the encoder to: the
/// archive-wide (or per-member fallback) value, capped by a caller `-md`
/// request (`cap`). WinRAR clamps a `-md` request down to the window the member
/// set actually needs, never up, so `min` reproduces it (verified on 6.23
/// `-ma4`: a 300 KB member with `-md1m` declares 512 KiB).
pub(crate) fn effective_window_bits(
    archive_dict_bits: Option<u8>,
    cap: Option<u8>,
    archive_unp_ver: u8,
    level: u8,
    solid_mode: bool,
    unpacked_size: u64,
) -> u8 {
    let base = archive_dict_bits.unwrap_or_else(|| {
        if archive_unp_ver < 29 {
            4
        } else if level == 0 {
            1
        } else if solid_mode {
            6
        } else {
            dict_bits(unpacked_size, false)
        }
    });
    match cap {
        Some(cap) => base.min(cap),
        None => base,
    }
}

/// Encode a dictionary size (in bytes) into the upper bits of the FILE_HEAD
/// flags word (bits 5–7). Test-only: production code passes the 3-bit
/// `window_bits` straight to [`build_file_header`], so this pins the
/// encoding against the shifted flags-mask representation.
#[cfg(test)]
fn dictionary_flags(size: usize) -> RarResult<u16> {
    let bits: u16 = match size {
        0x1_0000 => 0,  // 64 KiB
        0x2_0000 => 1,  // 128 KiB
        0x4_0000 => 2,  // 256 KiB
        0x8_0000 => 3,  // 512 KiB
        0x10_0000 => 4, // 1 MiB
        0x20_0000 => 5, // 2 MiB
        0x40_0000 => 6, // 4 MiB
        _ => {
            return Err(RarError::format(format!(
                "unsupported RAR4 dictionary size: {size} bytes"
            )));
        }
    };
    Ok(bits << 5)
}

/// The flags value for a RAR4 directory member (bits 5–7 all set), used by
/// the tests to check the `window_bits == 7` encoding.
#[cfg(test)]
const DIRECTORY_WINDOW_BITS: u16 = 0x00E0;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::dispatch::dos_time::local_civil_to_epoch;
    use crate::format::rar4::RAR4_METHOD_STORE;

    #[test]
    fn signature_is_correct_length() {
        assert_eq!(crate::detect::RAR4_SIGNATURE.len(), 7);
        assert_eq!(&crate::detect::RAR4_SIGNATURE[..5], b"Rar!\x1a");
    }

    #[test]
    fn main_header_crc16() {
        let hdr = build_main_header(0);
        assert_eq!(hdr.len(), 13);
        // Type byte at offset 2.
        assert_eq!(hdr[2], MAIN_HEAD);
        // Flags at offset 3-4: WinRAR never sets LONG_BLOCK on the main
        // header (it has no data area).
        let flags = u16::from_le_bytes([hdr[3], hdr[4]]);
        assert_eq!(flags & LONG_BLOCK, 0);
        // head_size at offset 5-6.
        let head_size = u16::from_le_bytes([hdr[5], hdr[6]]);
        assert_eq!(head_size, MAIN_HEADER_SIZE);
        // CRC should be non-zero (unless header body happens to CRC to 0).
        let crc = u16::from_le_bytes([hdr[0], hdr[1]]);
        let expected_crc = header_crc16(&hdr[2..]);
        assert_eq!(crc, expected_crc);
    }

    #[test]
    fn file_header_roundtrip_fields() {
        let name = b"test.txt";
        let params = FileHeaderParams {
            flags: 0,
            packed_size: 100,
            unpacked_size: 200,
            host_os: 0,
            file_crc: 0xDEADBEEF,
            file_time: 0x12345678,
            unp_ver: 29,
            method: RAR4_METHOD_STORE,
            name,
            attr: 0x20,
            salt: None,
            ext_time: None,
            window_bits: 6, // 4 MiB dictionary
        };
        let buf = build_file_header(&params).unwrap();
        // 32 fixed + 8 name + 0 salt + 0 ext = 40.
        assert_eq!(buf.len(), 40);
        // head_type
        assert_eq!(buf[2], FILE_HEAD);
        // packed_size at offset 7
        assert_eq!(u32::from_le_bytes(buf[7..11].try_into().unwrap()), 100);
        // unpacked_size at offset 11
        assert_eq!(u32::from_le_bytes(buf[11..15].try_into().unwrap()), 200);
        // unp_ver at offset 24
        assert_eq!(buf[24], 29);
        // method at offset 25
        assert_eq!(buf[25], RAR4_METHOD_STORE);
        // name_size at offset 26
        assert_eq!(u16::from_le_bytes(buf[26..28].try_into().unwrap()), 8);
        // name starts at offset 32
        assert_eq!(&buf[32..40], name);
    }

    #[test]
    fn endarc_single_block() {
        let buf = build_endarc_single();
        assert_eq!(buf.len(), 7);
        assert_eq!(buf[2], ENDARC_HEAD);
        let flags = u16::from_le_bytes([buf[3], buf[4]]);
        assert_eq!(flags, 0x4000);
        let head_size = u16::from_le_bytes([buf[5], buf[6]]);
        assert_eq!(head_size, ENDARC_HEADER_SIZE);
        // WinRAR's constant single-volume ENDARC: flags 0x4000, head_size 7.
        assert_eq!(buf, [0xc4, 0x3d, 0x7b, 0x00, 0x40, 0x07, 0x00]);
    }

    #[test]
    fn endarc_volume_block() {
        let next = build_endarc(true, 0xDEAD_BEEF, 3);
        assert_eq!(next.len(), 20);
        assert_eq!(next[2], ENDARC_HEAD);
        assert_eq!(u16::from_le_bytes([next[3], next[4]]), 0x400f);
        assert_eq!(
            u16::from_le_bytes([next[5], next[6]]),
            ENDARC_VOLUME_HEADER_SIZE
        );
        assert_eq!(
            u32::from_le_bytes(next[7..11].try_into().unwrap()),
            0xDEAD_BEEF
        );
        assert_eq!(u16::from_le_bytes([next[11], next[12]]), 3);
        assert!(next[13..].iter().all(|&byte| byte == 0), "trailing zeros");
        assert_eq!(
            u16::from_le_bytes([next[0], next[1]]),
            header_crc16(&next[2..]),
            "HEAD_CRC covers the 20-byte body"
        );

        // The final volume drops EHFL_NEXTVOLUME (0x400e).
        let last = build_endarc(false, 0, 0);
        assert_eq!(u16::from_le_bytes([last[3], last[4]]), 0x400e);
    }

    #[test]
    fn encode_ascii_name_no_unicode_flag() {
        let (encoded, flags) = encode_file_name("hello.txt");
        assert_eq!(&encoded, b"hello.txt");
        assert_eq!(flags & FHD_UNICODE, 0);
    }

    #[test]
    fn encode_unicode_name_sets_flag() {
        let name = "café.txt";
        let (encoded, flags) = encode_file_name(name);
        assert_ne!(flags & FHD_UNICODE, 0);
        // The NUL-terminated ANSI fallback is the system code page's encoding
        // of the name when it round-trips (CP1252 `caf\xE9.txt`, CP936
        // `caf\xA8\xA6.txt`, CP65001 the raw UTF-8 bytes) and the
        // `?`-substituted form otherwise. `CP_ACP` is locale-dependent, so pin
        // the contract instead of particular bytes.
        let expected = crate::format::legacy_names::encode_system_ansi(name).unwrap_or_else(|| {
            name.chars()
                .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
                .collect()
        });
        let fallback_end = encoded.iter().position(|&b| b == 0).unwrap();
        assert_eq!(&encoded[..fallback_end], expected.as_slice());
    }

    #[test]
    fn dos_time_roundtrip() {
        // 2024-01-15 12:30:44 UTC; the DOS field stores the *local* wall
        // clock with 2-second resolution.
        let secs = 19_737u32 * 86_400 + 45_044;
        let dos = unix_to_dos_time(secs);
        let local = epoch_to_local_civil(secs);
        let round = crate::format::rar4::dos_time_to_unix(dos);
        assert_eq!(round, local - local % 2, "fields round-trip to local time");
        let year = ((dos >> 25) & 0x7f) + 1980;
        assert_eq!(year, 2024, "year stays on the same local day");
    }

    #[test]
    fn dos_time_pre_1980_wraps_without_panicking() {
        // 1970-01-01 is before the DOS epoch; WinRAR's writers wrap the
        // 7-bit year field instead of failing.
        let dos = unix_to_dos_time(0);
        let year = ((dos >> 25) & 0x7f) + 1980;
        assert!((1980..=2107).contains(&year), "wrapped year {year}");
        let local = epoch_to_local_civil(0);
        assert_eq!((dos >> 11) & 0x1f, (local / 3600) % 24, "hour preserved");
    }

    #[test]
    fn ext_time_marks_odd_local_seconds() {
        let odd_epoch = local_civil_to_epoch(1_700_000_001); // odd second
        let ext = build_ext_time(odd_epoch, None, None, None).expect("odd second needs a record");
        assert_eq!(ext, vec![0x00, 0xC0], "PRESENT|ADD_SECOND, 0 tick bytes");

        let even_epoch = local_civil_to_epoch(1_700_000_002);
        assert!(build_ext_time(even_epoch, None, None, None).is_none());

        let ext =
            build_ext_time(even_epoch, Some(123_456_700), None, None).expect("ticks need a record");
        assert_eq!(
            u16::from_le_bytes([ext[0], ext[1]]) >> 12,
            0xB,
            "PRESENT + 3 tick bytes"
        );
    }

    /// ctime/atime are always present (their 4-byte DOS time lives in the area),
    /// while the mtime nibble is absent when the header field already carries
    /// it — the shape WinRAR 6.23 writes for `-ma4 -tsc`/`-tsa`.
    #[test]
    fn ext_time_records_ctime_and_atime() {
        let even = local_civil_to_epoch(1_700_000_002); // even second, no ns
        let odd = local_civil_to_epoch(1_700_000_001);
        let ctime = (local_civil_to_epoch(1_600_000_005), 123_456_700);
        let ext = build_ext_time(even, None, Some(ctime), None).expect("ctime needs a record");
        let flags = u16::from_le_bytes([ext[0], ext[1]]);
        assert_eq!(flags >> 12, 0x0, "mtime nibble absent");
        assert_eq!((flags >> 8) & 0xf, 0xF, "ctime PRESENT|ADD_SECOND|3 ticks");
        assert_eq!((flags >> 4) & 0xf, 0x0, "atime absent");
        assert_eq!(&ext[2..6], &unix_to_dos_time(ctime.0).to_le_bytes());

        let atime = (local_civil_to_epoch(1_600_000_006), 0); // even, whole
        let ext = build_ext_time(odd, None, None, Some(atime)).expect("atime needs a record");
        let flags = u16::from_le_bytes([ext[0], ext[1]]);
        assert_eq!(flags >> 12, 0xC, "mtime PRESENT|ADD_SECOND");
        assert_eq!((flags >> 4) & 0xf, 0x8, "atime PRESENT, whole second");
    }

    /// The extended-time area is a RAR 3.0+ (`v29`) *container* construct:
    /// RAR 1.5/2.x readers size a plain file header as `32 + name` (no
    /// record), so a record there shifts their data offset and the header CRC
    /// no longer covers what they expect (UnRAR 2.90 reported "the file
    /// header is corrupt"). The official tools write it for a `-ma4` store
    /// member despite its codec `unp_ver` of 20, so the gate reads the
    /// container version, not the member's.
    #[test]
    fn member_ext_time_needs_a_v29_container() {
        let odd = local_civil_to_epoch(1_700_000_001); // odd local second
        let even = local_civil_to_epoch(1_700_000_002);
        assert!(build_member_ext_time(29, odd, None, None, None).is_some());
        assert!(build_member_ext_time(29, even, Some(123_456_700), None, None).is_some());
        assert!(build_member_ext_time(29, even, None, None, None).is_none());
        // A ctime/atime alone still needs the record.
        assert!(build_member_ext_time(29, even, None, Some((odd, 0)), None).is_some());
        for unp_ver in [15, 20, 26] {
            assert!(
                build_member_ext_time(unp_ver, odd, Some(123_456_700), None, None).is_none(),
                "unp_ver {unp_ver} must not carry a record"
            );
        }
    }

    /// WinRAR's archive-wide `FHD` window bits (verified against 6.23 `-ma4`).
    #[test]
    fn dict_bits_follow_winrar() {
        for (size, solid, bits) in [
            (0u64, false, 1),
            (60_000, false, 1),
            (200_000, false, 2),
            (500_000, false, 3),
            (2_000_000, false, 5),
            (8_000_000, false, 6),
            (60_000, true, 4),
            (500_000, true, 4),
            (2_000_000, true, 5),
            (8_000_000, true, 6),
        ] {
            assert_eq!(dict_bits(size, solid), bits, "size={size} solid={solid}");
        }
    }

    /// A `-md` request (`cap`) only ever lowers the declared window, never
    /// raises it — WinRAR 6.23 `-ma4` clamps a 300 KB member's `-md1m` to 512
    /// KiB (bits 3).
    #[test]
    fn effective_window_bits_caps_only() {
        // Archive-wide value (batch), capped down and left alone when larger.
        assert_eq!(
            effective_window_bits(Some(3), Some(0), 29, 3, false, 300_000),
            0
        );
        assert_eq!(
            effective_window_bits(Some(3), Some(4), 29, 3, false, 300_000),
            3
        );
        assert_eq!(
            effective_window_bits(Some(3), None, 29, 3, false, 300_000),
            3
        );
        // Streaming fallback: the member-size default still caps a larger
        // request, and a smaller one lowers it.
        assert_eq!(
            effective_window_bits(None, Some(6), 29, 3, false, 300_000),
            3
        );
        assert_eq!(
            effective_window_bits(None, Some(0), 29, 3, false, 300_000),
            0
        );
    }

    /// The RAR 2.x family declares the era's fixed 1 MiB dictionary (WinRAR
    /// 2.90 writes 4 for every archive), independent of the member size; the
    /// size-based rule would over-declare past the RAR 2.x ceiling.
    #[test]
    fn archive_dict_bits_is_fixed_for_pre_rar3() {
        for size in [0u64, 60_000, 2_000_000, 8_000_000] {
            assert_eq!(archive_dict_bits(20, size, false), 4, "size={size}");
            assert_eq!(archive_dict_bits(15, size, false), 4, "size={size}");
        }
        assert_eq!(archive_dict_bits(29, 60_000, false), 1);
        assert_eq!(archive_dict_bits(29, 8_000_000, false), 6);
    }

    /// Level 0 writes a RAR 2.x member in a v29 container, unless encrypted
    /// (the `-p` layout is the v29 one) or the container itself is older.
    #[test]
    fn member_unp_ver_turns_level0_into_20_only_for_v29() {
        assert_eq!(member_unp_ver(29, 0, false), 20);
        assert_eq!(member_unp_ver(29, 0, true), 29);
        assert_eq!(member_unp_ver(29, 3, false), 29);
        assert_eq!(member_unp_ver(15, 0, false), 15);
        assert_eq!(member_unp_ver(20, 0, false), 20);
    }

    #[test]
    fn dictionary_flags_sizes() {
        // Window bits 0..=6 encode 64 KiB ..= 4 MiB dictionaries.
        for (size, bits) in [
            (0x1_0000usize, 0u16),
            (0x2_0000, 1),
            (0x4_0000, 2),
            (0x8_0000, 3),
            (0x10_0000, 4),
            (0x20_0000, 5),
            (0x40_0000, 6),
        ] {
            assert_eq!(dictionary_flags(size).unwrap(), bits << 5);
        }
        assert!(dictionary_flags(0x80_0000).is_err());
        // Bit 7 (all window bits set) marks a directory member.
        assert_eq!(DIRECTORY_WINDOW_BITS, 7 << 5);
        assert_eq!(
            build_file_header(&FileHeaderParams {
                flags: 0,
                packed_size: 0,
                unpacked_size: 0,
                host_os: 0,
                file_crc: 0,
                file_time: 0,
                unp_ver: 20,
                method: RAR4_METHOD_STORE,
                name: b"d",
                attr: 0x10,
                window_bits: 7,
                salt: None,
                ext_time: None,
            })
            .unwrap()[3..5],
            (LONG_BLOCK | DIRECTORY_WINDOW_BITS).to_le_bytes()
        );
    }
}
