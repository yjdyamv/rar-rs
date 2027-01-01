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

use std::fs;
use std::io::{self, Read, SeekFrom, Write};
use std::path::Path;

use super::{
    DEFAULT_UNP_VER, LHD_COMMENT, LHD_PASSWORD, LHD_SOLID, LHD_SPLIT_AFTER, LHD_SPLIT_BEFORE,
    MAIN_HEAD_SIZE, METHOD_BEST, METHOD_STORE, MHD_ALWAYS_SET, MHD_COMMENT, MHD_PACK_COMMENT,
    MHD_SOLID, MHD_VOLUME,
};
use crate::codec::legacy::rar15::encoder::{EncodeOptions, Unpack15Encoder};
use crate::engine::{EntryMetadata, LegacySolidEncoder, STREAM_COMPRESS_THRESHOLD, WriteEngine};
use crate::error::{RarError, RarResult};
use crate::format::dispatch::io_adapters::{CountingWriter, SpillGuard};
use crate::model::DataChunk;

/// The RAR 1.4 encoder policy for a compression level, mirroring the
/// reference writer: old-distance tokens are always in play, lazy matching
/// only at level 5, and levels 1–4 bound the long-match distance.
fn rar13_encode_options(level: u8) -> EncodeOptions {
    match level {
        0 => EncodeOptions::new()
            .with_lazy_matching(false)
            .with_stmode_literal_runs(false)
            .with_max_long_match_distance(0),
        1 => EncodeOptions::new()
            .with_lazy_matching(false)
            .with_stmode_literal_runs(false)
            .with_max_long_match_distance(4 * 1024),
        2 => EncodeOptions::new()
            .with_lazy_matching(false)
            .with_stmode_literal_runs(false)
            .with_max_long_match_distance(8 * 1024),
        3 => EncodeOptions::new()
            .with_lazy_matching(false)
            .with_max_long_match_distance(16 * 1024),
        4 => EncodeOptions::new()
            .with_lazy_matching(false)
            .with_max_long_match_distance(24 * 1024),
        _ => EncodeOptions::new(),
    }
}

/// Encode one standalone member, falling back through the reference
/// writer's option candidates. Returns `None` when no candidate both
/// encodes and round-trips.
fn encode_standalone_member(data: &[u8], level: u8) -> RarResult<Option<Vec<u8>>> {
    let options = rar13_encode_options(level);
    let mut candidates = vec![options, options.with_max_long_match_distance(24 * 1024)];
    let conservative = options
        .with_lazy_matching(false)
        .with_stmode_literal_runs(false)
        .with_max_long_match_distance(8 * 1024);
    if !candidates.contains(&conservative) {
        candidates.push(conservative);
    }
    for candidate in candidates {
        let packed =
            crate::codec::legacy::rar15::encoder::unpack15_encode_with_options(data, candidate)?;
        let decoded = crate::codec::legacy::rar15::Rar15Decoder::new().decode_member(
            &packed,
            data.len() as u64,
            false,
        );
        if decoded.is_ok_and(|decoded| decoded == data) {
            return Ok(Some(packed));
        }
    }
    Ok(None)
}

/// Encode the archive-comment extension: `Unpack15`-compressed, encrypted
/// with the fixed comment key, prefixed by the packed and unpacked lengths.
pub(crate) fn build_archive_comment(comment: Option<&[u8]>) -> RarResult<Vec<u8>> {
    let Some(comment) = comment else {
        return Ok(Vec::new());
    };
    if comment.len() > u16::MAX as usize {
        return Err(RarError::invalid_option(
            "RAR 1.3/1.4 archive comment is longer than 65535 bytes",
        ));
    }
    let mut packed = crate::codec::legacy::rar15::encoder::unpack15_encode(comment)?;
    crate::crypto::Rar13Cipher::new_comment().encrypt_in_place(&mut packed);
    let packed_field_len = packed
        .len()
        .checked_add(2)
        .ok_or_else(|| RarError::invalid_option("RAR 1.3/1.4 comment size overflows"))?;
    if packed_field_len > u16::MAX as usize {
        return Err(RarError::invalid_option(
            "RAR 1.3/1.4 packed archive comment is longer than 65535 bytes",
        ));
    }
    let mut out = Vec::with_capacity(4 + packed.len());
    out.extend_from_slice(&(packed_field_len as u16).to_le_bytes());
    out.extend_from_slice(&(comment.len() as u16).to_le_bytes());
    out.extend_from_slice(&packed);
    Ok(out)
}

/// Build the 7-byte main header plus its comment extension. `volume` marks
/// every main header of a multi-volume set (only the first volume carries
/// the comment extension).
pub(crate) fn build_main_header(
    solid: bool,
    archive_comment: Option<&[u8]>,
    volume: bool,
) -> RarResult<Vec<u8>> {
    let comment_extra = build_archive_comment(archive_comment)?;
    let mut flags = MHD_ALWAYS_SET;
    if volume {
        flags |= MHD_VOLUME;
    }
    if archive_comment.is_some() {
        flags |= MHD_COMMENT | MHD_PACK_COMMENT;
    }
    if solid {
        flags |= MHD_SOLID;
    }
    let head_size = MAIN_HEAD_SIZE + comment_extra.len();
    if head_size > u16::MAX as usize {
        return Err(RarError::invalid_option(
            "RAR 1.3/1.4 main header is longer than 65535 bytes",
        ));
    }
    let mut out = Vec::with_capacity(head_size);
    out.extend_from_slice(crate::detect::RAR13_SIGNATURE);
    out.extend_from_slice(&(head_size as u16).to_le_bytes());
    out.push(flags);
    out.extend_from_slice(&comment_extra);
    Ok(out)
}

/// Build the member-comment header extension: a 16-bit length + the raw
/// comment bytes.
pub(crate) fn build_file_comment(comment: Option<&[u8]>) -> RarResult<Vec<u8>> {
    let Some(comment) = comment else {
        return Ok(Vec::new());
    };
    if comment.len() > u16::MAX as usize {
        return Err(RarError::invalid_option(
            "RAR 1.3/1.4 member comment is longer than 65535 bytes",
        ));
    }
    let mut out = Vec::with_capacity(2 + comment.len());
    out.extend_from_slice(&(comment.len() as u16).to_le_bytes());
    out.extend_from_slice(comment);
    Ok(out)
}

/// Everything a RAR 1.3/1.4 file header carries; bundled so the header
/// builder and the catalog writer do not repeat the same field clump.
struct MemberHeader<'a> {
    name: &'a str,
    packed_size: u64,
    unpacked_size: u64,
    file_crc: u16,
    file_time: u32,
    file_attr: u8,
    flags: u8,
    method: u8,
    extra: Vec<u8>,
}

/// Build a 21-byte-base file header plus its name and header extension.
fn build_file_header(header: &MemberHeader<'_>) -> RarResult<Vec<u8>> {
    super::policy::ensure_member_size(header.packed_size)?;
    let name_bytes = header.name.as_bytes();
    if name_bytes.len() > u8::MAX as usize {
        return Err(RarError::invalid_option(format!(
            "RAR 1.3/1.4 member names are limited to 255 bytes (got {})",
            name_bytes.len()
        )));
    }
    let head_size = super::FILE_HEAD_BASE_SIZE + name_bytes.len() + header.extra.len();
    if head_size > u16::MAX as usize {
        return Err(RarError::invalid_option(
            "RAR 1.3/1.4 file header is longer than 65535 bytes",
        ));
    }
    let mut out = Vec::with_capacity(head_size);
    out.extend_from_slice(&(header.packed_size as u32).to_le_bytes());
    out.extend_from_slice(&(header.unpacked_size as u32).to_le_bytes());
    out.extend_from_slice(&header.file_crc.to_le_bytes());
    out.extend_from_slice(&(head_size as u16).to_le_bytes());
    out.extend_from_slice(&header.file_time.to_le_bytes());
    out.push(header.file_attr);
    out.push(header.flags);
    out.push(DEFAULT_UNP_VER);
    out.push(name_bytes.len() as u8);
    out.push(header.method);
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(&header.extra);
    Ok(out)
}

/// Emit the deferred main header before the first member (or for an
/// empty archive at close). The archive comment must be known here; the
/// RAR4 writer-comment queue (`set_rar4_writer_comment`) feeds it.
pub(crate) fn emit_rar13_main_header(cx: &mut dyn WriteEngine) -> RarResult<()> {
    if !cx.write_ctx().output.rar13_header_pending {
        if cx.write_ctx().rar4.writer_comment.is_some() {
            return Err(RarError::invalid_option(
                "RAR 1.3/1.4 archive comments must be set before the first member",
            ));
        }
        return Ok(());
    }
    let comment = cx.write_ctx_mut().rar4.writer_comment.take();
    let volume_size = cx.write_ctx().output.volume_size;
    let header = build_main_header(
        cx.write_ctx().solid.mode,
        comment.as_deref(),
        volume_size.is_some(),
    )?;
    if volume_size.is_some_and(|limit| header.len() as u64 > limit) {
        return Err(RarError::invalid_option(
            "RAR 1.3/1.4 main header exceeds the first volume size",
        ));
    }
    {
        let stream = cx.stream_mut()?;
        stream.seek(SeekFrom::Start(0))?;
        stream.write_all(&header)?;
    }
    let ctx = cx.write_ctx_mut();
    ctx.output.rar13_header_pending = false;
    cx.add_bytes_written(header.len() as u64);
    Ok(())
}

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
    super::policy::ensure_member_size(data.len() as u64)?;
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
            extra: Vec::new(),
        };
        return write_rar13_member(cx, &member, &[]);
    }

    let file_crc = crate::format::dispatch::legacy_checksum::rolling_sum_u16(&data);
    let store_incompressible = !cx.write_ctx().solid.mode
        && crate::format::dispatch::write::whole_member_is_incompressible(&data, level);
    let (payload, method) = if level == 0 || data.is_empty() || store_incompressible {
        (data, METHOD_STORE)
    } else if cx.write_ctx().solid.mode {
        // One shared encoder per chain; a solid run never stores (the
        // reference writer keeps the compressed output even when it
        // grows slightly, so the decoder's window stays in sync).
        let encoder = cx
            .write_ctx_mut()
            .solid
            .legacy_encoder
            .get_or_insert_with(|| {
                LegacySolidEncoder::Rar15(Box::new(Unpack15Encoder::with_options(
                    rar13_encode_options(level),
                )))
            });
        let packed = match encoder {
            LegacySolidEncoder::Rar15(encoder) => encoder.encode_member(&data)?,
            LegacySolidEncoder::Rar20(_) => {
                return Err(RarError::invalid_state(
                    "RAR 1.3/1.4 solid chain uses the Unpack15 encoder",
                ));
            }
        };
        (packed, METHOD_BEST)
    } else {
        match encode_standalone_member(&data, level)? {
            Some(packed) if packed.len() < data.len() => (packed, METHOD_BEST),
            _ => (data, METHOD_STORE),
        }
    };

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
        extra,
    };
    write_rar13_member(cx, &member, &payload)?;
    cx.report_progress(unpacked, unpacked);
    Ok(())
}

/// Reader adapter computing RAR13's 16-bit rolling checksum over exactly the
/// bytes handed to the encoder, so the member header and compressed stream
/// come from the same source pass.
struct RollingChecksumReader<R> {
    inner: R,
    checksum: u16,
    read: u64,
}

impl<R: Read> RollingChecksumReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            checksum: 0,
            read: 0,
        }
    }

    fn finish(self, expected: u64) -> RarResult<u16> {
        if self.read != expected {
            return Err(RarError::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "file changed size while being archived: expected {expected} bytes, read {}",
                    self.read
                ),
            )));
        }
        Ok(self.checksum)
    }
}

impl<R: Read> Read for RollingChecksumReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        for &byte in &buf[..n] {
            self.checksum = self.checksum.wrapping_add(u16::from(byte)).rotate_left(1);
        }
        self.read += n as u64;
        Ok(n)
    }
}

/// Copy the source member into a fresh spill while computing its rolling
/// checksum in one pass. STORE members (level 0, or compression loss) emit
/// their payload from this immutable snapshot instead of rereading the
/// mutable source path.
fn snapshot_rar13_source_to_spill(
    cx: &mut dyn WriteEngine,
    path: &Path,
    file_size: u64,
) -> RarResult<(std::path::PathBuf, SpillGuard, u16)> {
    let (spill_path, spill_file) = crate::fs::atomic::create_temp(cx.path())?;
    let guard = SpillGuard(spill_path.clone());
    let mut reader = fs::File::open(path)?;
    let mut writer = spill_file;
    let mut buf = vec![0u8; 1 << 20];
    let mut checksum = 0u16;
    let mut read = 0u64;
    loop {
        cx.check_cancel()?;
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        for &byte in &buf[..n] {
            checksum = checksum.wrapping_add(u16::from(byte)).rotate_left(1);
        }
        writer.write_all(&buf[..n])?;
        read += n as u64;
    }
    drop(writer);
    if read != file_size {
        return Err(RarError::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!(
                "file changed size while being archived: expected {file_size} bytes, read {read}"
            ),
        )));
    }
    Ok((spill_path, guard, checksum))
}

/// Emit a large RAR 1.3/1.4 member without buffering it.
///
/// `Unpack15` is one adaptive stream over the whole member, so it is
/// encoded incrementally into a spill with a rolling window plus one chunk;
/// a member that does not pack is snapshotted into a spill while its checksum
/// is computed. The spill is what makes the emission possible at all: the
/// file header needs the packed size before the payload, and a split
/// fragment's header carries the packed checksum rolled so far, so neither
/// can be streamed blind. The whole-member checksum is computed on the same
/// source read that produces the payload (during compression, or while
/// snapshotting for STORE), then the payload is streamed in chunks —
/// encrypted on the fly under `-p`, since the RAR13 cipher is one stream over
/// the member and volume fragments continue it.
fn add_rar13_file_streaming(
    cx: &mut dyn WriteEngine,
    path: &Path,
    name: &str,
    mtime: u32,
    file_size: u64,
    level: u8,
) -> RarResult<()> {
    cx.check_cancel()?;
    super::policy::ensure_member_size(file_size)?;
    emit_rar13_main_header(cx)?;
    let file_time = crate::format::dispatch::dos_time::unix_to_dos_time(mtime);

    let mut flags = 0u8;
    let mut cipher = None;
    if cx.password().is_some() {
        flags |= LHD_PASSWORD;
        let password = cx
            .password()
            .ok_or_else(|| RarError::encrypted("encrypted member, no password provided"))?;
        cipher = Some(crate::crypto::Rar13Cipher::new(password.as_bytes()));
    }

    // Compress the member into a spill (bounded memory), or snapshot it into
    // one for STORE, with the whole-member checksum computed on the same
    // source read that produces the payload. A solid run never stores — the
    // reference writer keeps the compressed output even when it grows
    // slightly, so the decoder's window stays in sync — and only a member
    // that is emitted compressed may commit the carried encoder.
    let solid = cx.write_ctx().solid.mode;
    // The spill name is generated by `create_temp` below (it may re-roll on a
    // collision), and `SpillGuard` is built from the file actually created.
    // The probe reads a stream, so open one only when the cheap checks
    // leave the decision open.
    let store_only = level == 0
        || (!solid
            && crate::codec::primitives::incompressible::sample_is_incompressible_stream(
                &mut fs::File::open(path)?,
                file_size,
                level,
            )?);
    // The spill must outlive the branch: the payload is read back from it
    // after the match, so the guard (which deletes it) is held here.
    let (payload_path, packed_size, method, file_crc, spill_guard) = if store_only {
        let (snapshot, guard, checksum) = snapshot_rar13_source_to_spill(cx, path, file_size)?;
        (snapshot, file_size, METHOD_STORE, checksum, guard)
    } else {
        let mut source = RollingChecksumReader::new(fs::File::open(path)?);
        let (spill, spill_file) = crate::fs::atomic::create_temp(cx.path())?;
        let guard = SpillGuard(spill.clone());
        let mut spill_file = spill_file;
        let mut counter = CountingWriter::new(&mut spill_file);
        {
            let mut encoder = if solid {
                match cx.write_ctx().solid.legacy_encoder.as_ref() {
                    Some(LegacySolidEncoder::Rar15(encoder)) => encoder.clone_for_trial(),
                    _ => Unpack15Encoder::with_options(rar13_encode_options(level)),
                }
            } else {
                Unpack15Encoder::with_options(rar13_encode_options(level))
            };
            let progress = cx.progress_handle();
            let member_index = cx.progress_member();
            let cancel = cx.cancel_token();
            let mut report = |position: usize| -> bool {
                if cancel
                    .as_ref()
                    .is_some_and(crate::hooks::CancelToken::is_cancelled)
                {
                    return false;
                }
                if let Some(progress) = &progress {
                    progress.report(member_index, position as u64, file_size);
                }
                true
            };
            encoder.encode_member_streaming(&mut source, &mut counter, Some(&mut report))?;
            if solid {
                cx.write_ctx_mut().solid.legacy_encoder =
                    Some(LegacySolidEncoder::Rar15(Box::new(encoder)));
            }
        }
        let checksum = source.finish(file_size)?;
        let packed = counter.written();
        if solid || packed < file_size {
            (spill, packed, METHOD_BEST, checksum, guard)
        } else {
            // Compression is a net loss: snapshot the source while hashing
            // it so the STORE header and payload share one immutable copy.
            drop(guard);
            let (snapshot, guard, checksum) = snapshot_rar13_source_to_spill(cx, path, file_size)?;
            (snapshot, file_size, METHOD_STORE, checksum, guard)
        }
    };
    if solid && method == METHOD_BEST {
        flags |= LHD_SOLID;
    }
    let member = MemberHeader {
        name,
        packed_size,
        unpacked_size: file_size,
        file_crc,
        file_time,
        file_attr: 0x20,
        flags,
        method,
        extra: Vec::new(),
    };

    let mut reader = fs::File::open(&payload_path)?;
    let mut read = 0u64;
    let mut chunks = Vec::new();
    match cx.write_ctx().output.volume_size {
        None => {
            let header = build_file_header(&member)?;
            let mut first = true;
            let mut data_offset = 0u64;
            let mut buf = vec![0u8; 1 << 20];
            while read < packed_size {
                cx.check_cancel()?;
                let want = ((packed_size - read) as usize).min(buf.len());
                let n = reader.read(&mut buf[..want])?;
                if n == 0 {
                    return Err(RarError::Io(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        format!(
                            "packed payload ended early: expected {packed_size} bytes, read {read}"
                        ),
                    )));
                }
                if let Some(cipher) = cipher.as_mut() {
                    for byte in &mut buf[..n] {
                        *byte = cipher.encrypt_byte(*byte);
                    }
                }
                let (_, offset) =
                    write_rar13_bytes(cx, if first { &header } else { &[] }, &buf[..n])?;
                if first {
                    data_offset = offset;
                    first = false;
                }
                read += n as u64;
                cx.report_progress(read, packed_size);
            }
            chunks.push(DataChunk {
                volume_index: cx.current_volume_index(),
                data_offset,
                packed_size,
                crc32_val: None,
                is_final: true,
                extra_data: Vec::new(),
            });
        }
        Some(volume_size) => {
            // The mirrored copy of the split loop that used to live here is
            // gone: both sources (this reader and the buffered path in
            // `write_rar13_member`) go through the same driver.
            return write_rar13_split_member(
                cx,
                &member,
                packed_size,
                volume_size,
                |cx, started, len, buf| {
                    let mut filled = 0u64;
                    while filled < len {
                        cx.check_cancel()?;
                        let want = ((len - filled) as usize).min(1 << 20);
                        let old = buf.len();
                        buf.resize(old + want, 0);
                        reader.read_exact(&mut buf[old..]).map_err(|e| {
                            if e.kind() == std::io::ErrorKind::UnexpectedEof {
                                RarError::Io(std::io::Error::new(
                                    std::io::ErrorKind::UnexpectedEof,
                                    format!(
                                        "packed payload ended early: expected {packed_size} bytes, read {}",
                                        started + filled
                                    ),
                                ))
                            } else {
                                RarError::Io(e)
                            }
                        })?;
                        filled += want as u64;
                    }
                    // The RAR13 cipher is one stream over the member, so the
                    // fragments continue it: the stateful cipher lives in this
                    // closure across the driver's calls.
                    if let Some(cipher) = cipher.as_mut() {
                        for byte in buf.iter_mut() {
                            *byte = cipher.encrypt_byte(*byte);
                        }
                    }
                    cx.report_progress(started + len, file_size);
                    Ok(())
                },
            );
        }
    }
    drop(spill_guard);
    push_rar13_entry(cx, &member, chunks)
}

/// Emit one member: a single fragment when the archive is single-volume,
/// otherwise the volume split driver. Encrypted payloads are encrypted
/// whole before the split (the RAR13 cipher is one stream over the
/// member's packed data; volume fragments continue it).
fn write_rar13_member(
    cx: &mut dyn WriteEngine,
    member: &MemberHeader<'_>,
    payload: &[u8],
) -> RarResult<()> {
    let mut data = payload.to_vec();
    if member.flags & LHD_PASSWORD != 0 {
        let password = cx
            .password()
            .ok_or_else(|| RarError::encrypted("encrypted member, no password provided"))?;
        crate::crypto::Rar13Cipher::new(password.as_bytes()).encrypt_in_place(&mut data);
    }
    match cx.write_ctx().output.volume_size {
        Some(volume_size) => write_rar13_split_member(
            cx,
            member,
            data.len() as u64,
            volume_size,
            |_, start, len, buf| {
                buf.extend_from_slice(&data[start as usize..(start + len) as usize]);
                Ok(())
            },
        ),
        None => {
            let header = build_file_header(member)?;
            let (volume_index, data_offset) = write_rar13_bytes(cx, &header, &data)?;
            push_rar13_entry(
                cx,
                member,
                vec![DataChunk {
                    volume_index,
                    data_offset,
                    packed_size: data.len() as u64,
                    crc32_val: None,
                    is_final: true,
                    extra_data: Vec::new(),
                }],
            )
        }
    }
}

/// Split a member across a volume set. The first fragment repeats the
/// caller's header fields (comment extension included); continuation
/// fragments carry `LHD_SPLIT_BEFORE` and no comment. Intermediate fragments
/// store the cumulative packed checksum, the final fragment the whole-member
/// checksum.
///
/// `source` fills the fragment buffer with the member's on-disk (already
/// encrypted, for `-p`) bytes for `[start, start + len)`. The budget
/// arithmetic, the volume rolls, the per-fragment header and the collected
/// chunks live here once and serve both the buffered path
/// (`write_rar13_member`) and the streaming one (`add_rar13_file_streaming`) —
/// the same shape RAR5's `emit::write_split_member` and RAR4's
/// `emit::emit_rar4_split` use.
fn write_rar13_split_member(
    cx: &mut dyn WriteEngine,
    member: &MemberHeader<'_>,
    packed_size: u64,
    mut volume_size: u64,
    mut source: impl FnMut(&mut dyn WriteEngine, u64, u64, &mut Vec<u8>) -> RarResult<()>,
) -> RarResult<()> {
    let continuation = MemberHeader {
        name: member.name,
        packed_size: 0,
        unpacked_size: member.unpacked_size,
        file_crc: member.file_crc,
        file_time: member.file_time,
        file_attr: member.file_attr,
        flags: (member.flags | LHD_SPLIT_BEFORE) & !LHD_COMMENT,
        method: member.method,
        extra: Vec::new(),
    };
    let continuation_len = build_file_header(&continuation)?.len() as u64;
    let first_len = build_file_header(member)?.len() as u64;
    let total = packed_size;

    let mut chunks = Vec::new();
    let mut sent = 0u64;
    let mut running: u16 = 0;
    let mut split_before = false;
    // One buffer for every fragment (each fragment's header carries the
    // cumulative checksum, so it must be materialised before the header).
    let mut chunk: Vec<u8> = Vec::new();
    loop {
        cx.check_cancel()?;
        let header_len = if split_before {
            continuation_len
        } else {
            first_len
        };
        // Directories and empty files need only the header.
        let required = header_len + u64::from(total != 0);
        if volume_size.saturating_sub(cx.bytes_written()) < required {
            if split_before {
                cx.start_next_volume_rar13()?;
            } else {
                roll_between_members(cx)?;
            }
            volume_size = cx.write_ctx().output.volume_size.unwrap_or(volume_size);
            if volume_size.saturating_sub(cx.bytes_written()) < required {
                return Err(RarError::invalid_option(format!(
                    "volume size {volume_size} is too small for a RAR 1.3/1.4 member header and its continuation"
                )));
            }
        }
        let used = cx.bytes_written();
        let available = volume_size - used - header_len;
        let chunk_len = (total - sent).min(available);
        let split_after = sent + chunk_len < total;
        chunk.clear();
        chunk.reserve(chunk_len as usize);
        source(cx, sent, chunk_len, &mut chunk)?;
        if chunk.len() as u64 != chunk_len {
            return Err(RarError::invalid_state(format!(
                "RAR 1.3/1.4 split source produced {} of {chunk_len} bytes",
                chunk.len()
            )));
        }
        for &byte in &chunk {
            running = running.wrapping_add(u16::from(byte)).rotate_left(1);
        }
        let base = if split_before { &continuation } else { member };
        let fragment = MemberHeader {
            name: member.name,
            packed_size: chunk_len,
            unpacked_size: member.unpacked_size,
            file_crc: if split_after {
                running
            } else {
                member.file_crc
            },
            file_time: member.file_time,
            file_attr: member.file_attr,
            flags: base.flags | if split_after { LHD_SPLIT_AFTER } else { 0 },
            method: member.method,
            extra: base.extra.clone(),
        };
        let header = build_file_header(&fragment)?;
        let (volume_index, data_offset) = write_rar13_bytes(cx, &header, &chunk)?;
        chunks.push(DataChunk {
            volume_index,
            data_offset,
            packed_size: chunk_len,
            // Writer-only: if this becomes a non-final fragment on the
            // next add, its packed checksum must replace the file checksum.
            crc32_val: Some(u32::from(running)),
            is_final: !split_after,
            extra_data: fragment.extra,
        });
        if !split_after {
            break;
        }
        sent += chunk_len;
        split_before = true;
    }
    push_rar13_entry(cx, member, chunks)
}

/// RAR 1.4 has no end-of-volume block. UnRAR stops successfully at EOF
/// unless the last header says SPLIT_AFTER. When the next header won't
/// fit, link the volumes with an empty final fragment of the last member.
fn roll_between_members(cx: &mut dyn WriteEngine) -> RarResult<()> {
    let Some(previous) = cx.entries().last() else {
        return Err(RarError::invalid_option(
            "RAR 1.3/1.4 first volume leaves no room for the first member after the archive main header",
        ));
    };
    let chunk = previous
        .chunks
        .last()
        .ok_or_else(|| RarError::invalid_state("missing last RAR 1.4 fragment"))?;
    let packed_sum = chunk
        .crc32_val
        .ok_or_else(|| RarError::invalid_state("missing packed RAR 1.4 checksum"))?
        as u16;
    let header_len = super::FILE_HEAD_BASE_SIZE + previous.header.name.len();
    let start = chunk.data_offset - (header_len + chunk.extra_data.len()) as u64;
    // The continuation keeps the whole-member checksum and name but not
    // the comment. Patch the previous fragment's checksum and split flag.
    let mut header = vec![0; header_len];
    let stream = cx.stream_mut()?;
    stream.seek(SeekFrom::Start(start))?;
    stream.read_exact(&mut header)?;
    stream.seek(SeekFrom::Start(start + 8))?;
    stream.write_all(&packed_sum.to_le_bytes())?;
    stream.seek(SeekFrom::Start(start + 17))?;
    stream.write_all(&[header[17] | LHD_SPLIT_AFTER])?;
    cx.start_next_volume_rar13()?;
    header[..4].fill(0);
    header[10..12].copy_from_slice(&(header_len as u16).to_le_bytes());
    header[17] = (header[17] & !LHD_COMMENT) | LHD_SPLIT_BEFORE;
    write_rar13_bytes(cx, &header, &[])?;
    Ok(())
}

/// Append `header + payload` to the current volume and report the data
/// position within the set (0-based volume index and offset).
fn write_rar13_bytes(
    cx: &mut dyn WriteEngine,
    header: &[u8],
    payload: &[u8],
) -> RarResult<(usize, u64)> {
    let volume_index = cx.current_volume_index();
    let data_offset = {
        let stream = cx.stream_mut()?;
        stream.write_all(header)?;
        let offset = stream.stream_position()?;
        stream.write_all(payload)?;
        offset
    };
    cx.add_bytes_written((header.len() as u64).saturating_add(payload.len() as u64));
    Ok((volume_index, data_offset))
}

/// Catalog one emitted member (all of its volume fragments).
fn push_rar13_entry(
    cx: &mut dyn WriteEngine,
    member: &MemberHeader<'_>,
    chunks: Vec<DataChunk>,
) -> RarResult<()> {
    let data_offset = chunks.first().map_or(0, |chunk| chunk.data_offset);
    let packed_size = chunks.iter().map(|chunk| chunk.packed_size).sum();
    cx.push_entry(EntryMetadata {
        header: crate::model::FileHeader {
            name: member.name.to_string(),
            unpacked_size: member.unpacked_size,
            packed_size,
            crc32_val: Some(u32::from(member.file_crc)),
            comp_method: member.method,
            is_directory: member.name.ends_with('/'),
            data_offset,
            format_version: 3,
            unp_ver: 15,
            ..Default::default()
        },
        chunks,
        damaged: false,
        leading_chunk_missing: false,
    });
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
    super::policy::ensure_member_size(file_size)?;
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
