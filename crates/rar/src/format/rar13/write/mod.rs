//! RAR 1.3/1.4 container write.
//!
//! Header layout and member emission follow `rars`' `rar13.rs` write half
//! (Apache-2.0; see NOTICE).
//!
//! Members are compressed with the `Unpack15` encoder under the RAR 1.4
//! token policy (old-distance tokens always considered, lazy matching only
//! at level 5), verified by decoding before they are accepted, and stored
//! when compression does not shrink them. A solid chain keeps one encoder
//! across members; the reference writer never stores inside a solid chain,
//! and neither does this writer.
//!
//! Multi-volume sets split members at exact volume boundaries: every
//! volume starts with the signature and a main header (`MHD_VOLUME`), and
//! a member spanning volumes repeats its file header per fragment with
//! `LHD_SPLIT_BEFORE`/`LHD_SPLIT_AFTER`. Intermediate fragments carry the
//! cumulative packed checksum (matching the historical STORE convention),
//! the final fragment the whole-member checksum. An encrypted member is one
//! cipher stream: the whole payload is encrypted before the split, so volume
//! fragments continue the same stream (the reader decrypts after assembling).
//!
//! The emitted-member entry points take `cx: &mut dyn WriteEngine` (see
//! [`crate::engine`]), so this module never names the engine's type.

mod emit;
mod encode;
mod header;
mod stream;

use std::fs;
use std::path::Path;

use super::{LHD_COMMENT, LHD_PASSWORD, LHD_SOLID, METHOD_BEST, METHOD_STORE, policy};
use crate::engine::{STREAM_COMPRESS_THRESHOLD, WriteEngine};
use crate::error::{RarError, RarResult};
use emit::write_rar13_member;
use header::{MemberHeader, build_file_comment};
pub(crate) use header::{build_main_header, emit_rar13_main_header};
use stream::add_rar13_file_streaming;

/// Write one RAR 1.3/1.4 member (header + payload). `comment` becomes
/// the `LHD_COMMENT` header extension. RAR 1.3/1.4 has no timestamps
/// beyond the DOS `mtime`, so `mtime_ns` is ignored.
pub(crate) fn add_rar13_data(
    cx: &mut dyn WriteEngine,
    name: String,
    data: Vec<u8>,
    level: u8,
    mtime: u32,
    _mtime_ns: u32,
    comment: Option<Vec<u8>>,
) -> RarResult<()> {
    cx.check_cancel()?;
    policy::ensure_member_size(data.len() as u64)?;
    emit_rar13_main_header(cx)?;

    let unpacked = data.len() as u64;
    let is_directory = name.ends_with('/');
    let file_time = crate::format::dispatch::dos_time::unix_to_dos_time(mtime);
    if is_directory {
        if !data.is_empty() {
            return Err(RarError::invalid_option(
                "RAR 1.3/1.4 directories cannot contain data",
            ));
        }
        let member = MemberHeader {
            name: &name,
            packed_size: 0,
            unpacked_size: 0,
            file_crc: 0,
            file_time,
            file_attr: 0x10,
            flags: 0,
            method: METHOD_STORE,
            extra: &[],
        };
        return write_rar13_member(cx, &member, Vec::new());
    }

    let file_crc = crate::format::dispatch::legacy_checksum::rolling_sum_u16(&data);
    let (payload, method) = encode::encode_member(cx, data, level)?;

    let mut flags = 0u8;
    if cx.write_ctx().solid.mode && method == METHOD_BEST {
        flags |= LHD_SOLID;
    }
    if comment.is_some() {
        flags |= LHD_COMMENT;
    }
    if cx.password().is_some() {
        flags |= LHD_PASSWORD;
    }
    let extra = build_file_comment(comment.as_deref())?;
    let member = MemberHeader {
        name: &name,
        packed_size: payload.len() as u64,
        unpacked_size: unpacked,
        file_crc,
        file_time,
        file_attr: 0x20,
        flags,
        method,
        extra: &extra,
    };
    write_rar13_member(cx, &member, payload)?;
    cx.report_progress(unpacked, unpacked);
    Ok(())
}

/// RAR 1.3/1.4 filesystem-file member writer.
pub(crate) fn add_file_rar13(
    cx: &mut dyn WriteEngine,
    path: &Path,
    arcname: Option<&str>,
    level: u8,
) -> RarResult<()> {
    cx.check_cancel()?;
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        return Err(RarError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("not a file: {}", path.display()),
        )));
    }
    let file_size = meta.len();
    policy::ensure_member_size(file_size)?;
    let (mtime, _) = crate::format::dispatch::write::mtime_secs_nanos(&meta);
    let name = match arcname {
        Some(name) => name.to_string(),
        None => crate::format::dispatch::write::archive_name_from_path(path)?,
    };
    let name = name.replace('\\', "/");
    if name.ends_with('/') {
        return Err(RarError::invalid_option(
            "RAR 1.3/1.4 file names cannot end with a separator",
        ));
    }
    // A large member is streamed from a spill: compressed incrementally when
    // possible, or snapshotted now (with its checksum) for STORE.
    if file_size >= STREAM_COMPRESS_THRESHOLD {
        return add_rar13_file_streaming(cx, path, &name, mtime, file_size, level);
    }
    let data = fs::read(path)?;
    add_rar13_data(cx, name, data, level, mtime, 0, None)
}

/// Write a zero-byte directory entry (no recursion).
pub(crate) fn write_rar13_dir_entry(
    cx: &mut dyn WriteEngine,
    name: &str,
    mtime: u32,
    mtime_ns: u32,
) -> RarResult<()> {
    let mut name = name.trim_end_matches('/').to_string();
    name.push('/');
    add_rar13_data(cx, name, Vec::new(), 0, mtime, mtime_ns, None)
}
