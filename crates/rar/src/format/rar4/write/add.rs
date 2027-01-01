//! RAR4 member entry points: the filesystem-file, in-memory and directory
//! writers, the queued archive comment, the solid-chain bookkeeping and the
//! catalog entry pushed for every emitted member.
//!
//! Reached from the format-neutral dispatchers in
//! `crate::format::dispatch::write_ops`; compression lives in [`super::encode`],
//! emission in [`super::emit`] and the large-member path in [`super::stream`].

use std::borrow::Cow;
use std::fs::{self, File};
use std::io;
use std::path::Path;

use super::emit::{Rar4SplitParams, emit_rar4_segment, emit_rar4_split};
use super::encode::{encode_rar4_member, rar4_member_encrypt};
use super::stream::add_rar4_file_streaming;
use crate::engine::{EntryMetadata, STREAM_COMPRESS_THRESHOLD, WriteEngine};
use crate::error::{RarError, RarResult};
use crate::format::dispatch::write::archive_name_from_path;
use crate::model::FileHeader;
use crate::version::LegacyCodec;
/// RAR4 solid-chain bookkeeping for one member: returns whether the
/// member continues the run and advances the run state. A stored member
/// ends the run (dropping the carried encoder state the trial may have
/// advanced); a non-empty compressed member marks the run as started.
///
/// RAR 1.5 (unp_ver 15) never flags `FHD_SOLID`: the reader derives
/// solid continuation from the archive-level `MHD_SOLID` and member
/// position instead. RAR 2.x (unp_ver 20/26) flags each continuation
/// exactly like RAR3+ — official UnRAR feeds `Arc.FileHead.Solid` to
/// `Unpack20` for those versions and resets its tables when the flag is
/// clear.
pub(super) fn track_rar4_solid_member(
    cx: &mut dyn WriteEngine,
    method: u8,
    unpacked_size: u64,
) -> bool {
    let codec = LegacyCodec::from_unp_ver(cx.write_ctx().solid.rar4_unp_ver);
    let rar29 = codec == Some(LegacyCodec::Rar29);
    let continuation = cx.write_ctx().solid.mode
        && cx.write_ctx().solid.rar4_run_has_member
        && matches!(codec, Some(LegacyCodec::Rar20 | LegacyCodec::Rar29))
        // RAR29 never stores a member (`encode_rar29_member`), so the method
        // is irrelevant there; only the older codecs fall back to STORE.
        && (rar29 || method != crate::format::rar4::RAR4_METHOD_STORE);
    // A stored member ends a RAR 2.x flagged run; RAR 1.5 chains are
    // position-derived and carry no flag (the writer keeps the encoder alive),
    // and RAR29 never stores. Only a member with data advances the run.
    let advances = method != crate::format::rar4::RAR4_METHOD_STORE || rar29;
    if advances && unpacked_size != 0 {
        cx.write_ctx_mut().solid.rar4_run_has_member = true;
    }
    continuation
}

/// RAR29 solid runs keep every compressed stream. RAR 1.5 only needs
/// the first one: UnRAR 7.30 treats every file after the first as a
/// continuation under MHD_SOLID, but STORE initializes no decoder state.
/// Directories do not count as files. Honor an explicit STORE request,
/// but refuse to start compression later in such an archive.
fn rar4_solid_requires_compression(cx: &dyn WriteEngine, level: u8) -> RarResult<bool> {
    let solid = &cx.write_ctx().solid;
    if !solid.mode || !(1..=5).contains(&level) {
        return Ok(false);
    }
    match LegacyCodec::from_unp_ver(solid.rar4_unp_ver) {
        Some(LegacyCodec::Rar29) => Ok(true),
        Some(LegacyCodec::Rar15) if solid.legacy_encoder.is_none() => {
            if cx.entries().iter().any(|entry| !entry.header.is_directory) {
                return Err(RarError::invalid_option(
                    "RAR 1.5 solid compression cannot start after a stored file",
                ));
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Push the catalog entry for one emitted RAR4 member. Shared by the
/// buffered, streaming and parallel emission paths so the header fields
/// (including the nanosecond mtime) stay in lockstep.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_rar4_entry(
    cx: &mut dyn WriteEngine,
    name: String,
    unpacked_size: u64,
    packed_size: u64,
    file_crc: u32,
    mtime: u32,
    mtime_ns: u32,
    method: u8,
    password: bool,
    salt: Option<[u8; 8]>,
    ext_time: Option<Vec<u8>>,
    comment: Option<Vec<u8>>,
    is_dir: bool,
    attr: crate::platform::Rar4Attributes,
    data_offset: u64,
    chunks: Vec<crate::model::DataChunk>,
    unp_ver: u8,
) {
    cx.push_entry(crate::engine::EntryMetadata {
        header: crate::model::FileHeader {
            name,
            unpacked_size,
            packed_size,
            crc32_val: Some(file_crc),
            mtime,
            mtime_ns: Some(mtime_ns),
            comp_method: method.wrapping_sub(crate::format::rar4::RAR4_METHOD_STORE),
            host_os: u64::from(attr.host_os),
            format_version: 4,
            unp_ver,
            data_offset,
            is_directory: is_dir,
            attributes: u64::from(attr.value),
            flags: if password {
                crate::format::rar4::FHD_PASSWORD as u64
            } else {
                0
            },
            salt,
            extra_data: ext_time.unwrap_or_default(),
            comment,
            ..Default::default()
        },
        chunks,
        damaged: false,
        leading_chunk_missing: false,
    });
}

/// RAR4 STORE path: write a member in the legacy container — STORE or
/// LZSS-compressed (m1–m5), optionally AES-encrypted with the member
/// password. A single-volume member is one FILE_HEAD + data; in a
/// multi-volume set the member data is split at volume boundaries,
/// writing `FHD_SPLIT_AFTER` on every non-final head and
/// `FHD_SPLIT_BEFORE` on every continuation head.
pub(crate) fn add_file_rar4(
    cx: &mut dyn WriteEngine,
    path: &Path,
    arcname: Option<&str>,
    level: u8,
) -> RarResult<()> {
    let meta = fs::metadata(path)?;
    let file_size = meta.len();
    // Preserve the host's metadata and its encoding in both header and model.
    let attr = crate::platform::rar4_file_attributes(&meta, cx.write_ctx().meta.ignore_attributes);
    let (mtime, full_mtime_ns) = crate::format::dispatch::write::mtime_secs_nanos(&meta);
    let name = match arcname {
        Some(s) => s.to_string(),
        None => archive_name_from_path(path)?,
    };
    let name = name.replace('\\', "/");

    if cx.progress_handle().is_some() {
        cx.report_progress(0, file_size);
    }

    // `-ts1` drops every fractional second of the member.
    let precision_seconds = cx.write_ctx().meta.time_precision_seconds;
    let mtime_ns = if precision_seconds { 0 } else { full_mtime_ns };
    let (ctime, atime) = crate::format::rar4::write::member_extra_times(
        cx.write_ctx().meta.ctime,
        cx.write_ctx().meta.atime,
        precision_seconds,
        &meta,
        path,
    );

    // Large members stream: the file is compressed (or copied) into a
    // spill file and then streamed into the archive, so the whole member
    // never enters memory. RAR29 streams with its LZ engine, RAR 2.x with
    // its windowed multi-block encoder, and RAR 1.5 (plus any member whose
    // streaming codec cannot compress here) as STORE — bounded memory, at
    // the cost of compression for the STORE cases. Each generation's own
    // cipher is emitted over the streamed payload, so a password no longer
    // forces the member into memory either. A deferred solid append still
    // buffers (close() repacks the archive).
    let streaming_codec = LegacyCodec::from_unp_ver(cx.write_ctx().solid.rar4_unp_ver);
    let password_encrypted = cx.password().is_some_and(|pw| !pw.is_empty());
    let solid_mode = cx.write_ctx().solid.mode;
    // A version whose cipher this pipeline does not implement keeps the
    // buffered path, where it reports the unsupported version.
    let streamable = !password_encrypted
        || matches!(
            streaming_codec,
            Some(LegacyCodec::Rar15 | LegacyCodec::Rar20 | LegacyCodec::Rar29)
        );
    if file_size >= STREAM_COMPRESS_THRESHOLD && !cx.write_ctx().rar4.solid_append && streamable {
        // A windowed member the sample probe calls incompressible would
        // emit literals for minutes only for the pipeline to fall back to
        // STORE, so probe first (the buffered path does the same through
        // `whole_member_is_incompressible`).
        let keep_compressed = rar4_solid_requires_compression(cx, level)?;
        let compressible =
            match streaming_codec {
                // RAR 3.x streams with its LZ engine (solid chains included).
                Some(LegacyCodec::Rar29) => true,
                // RAR 2.x streams as a sequence of LZ blocks. Its solid chains
                // have no streaming form yet, so those members stream STORE
                // instead (bounded memory, no ratio).
                Some(LegacyCodec::Rar20) if !solid_mode => {
                    !crate::codec::primitives::incompressible::sample_is_incompressible_stream(
                        &mut fs::File::open(path)?,
                        file_size,
                        level,
                    )?
                }
                // RAR 1.5's adaptive stream now encodes incrementally, so its
                // large members compress in bounded memory too, solid chain
                // included.
                Some(LegacyCodec::Rar15) => keep_compressed
                    || !crate::codec::primitives::incompressible::sample_is_incompressible_stream(
                        &mut fs::File::open(path)?,
                        file_size,
                        level,
                    )?,
                // Anything without a streaming encoder.
                _ => false,
            };
        let stream_level = if compressible { level } else { 0 };
        return add_rar4_file_streaming(
            cx,
            path,
            &name,
            file_size,
            mtime,
            mtime_ns,
            stream_level,
            keep_compressed,
            attr,
            ctime,
            atime,
        );
    }

    // Read the whole member, then (for level >= 1) LZSS-compress it.
    let mut reader = File::open(path)?;
    let mut data = Vec::with_capacity(file_size as usize);
    std::io::Read::read_to_end(&mut reader, &mut data)?;
    if data.len() as u64 != file_size {
        return Err(RarError::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!(
                "file changed size while being archived: expected {file_size} bytes, read {}",
                data.len()
            ),
        )));
    }
    add_rar4_data(
        cx,
        name,
        data,
        level,
        mtime,
        mtime_ns,
        None,
        Some(attr),
        ctime,
        atime,
    )
}

/// Splice the queued comment into the legacy main header.
///
/// The header is 13 bytes and the comment block follows it as part of the
/// same header (`head_size` covers both), so the only way to add one after
/// creation is to rewrite the header in place. That is legal exactly while
/// the header is still the last thing on the stream, which is what the
/// "queue the comment before the first member" contract guarantees.
fn embed_legacy_main_comment(cx: &mut dyn WriteEngine) -> RarResult<()> {
    use std::io::{Seek, SeekFrom};

    let Some(text) = cx.write_ctx_mut().rar4.writer_comment.take() else {
        return Ok(());
    };
    if text.is_empty() {
        return Ok(());
    }
    let Some((offset, mut header)) = cx.write_ctx().rar4.main_header else {
        return Err(RarError::invalid_option(
            "a legacy (unp_ver < 29) RAR4 archive comment must be queued before the first member",
        ));
    };
    const MAIN_HEAD: usize = crate::format::rar4::comment::MAIN_HEAD_SIZE;
    let block = crate::format::rar4::comment::build_legacy_comment_block(
        &text,
        cx.write_ctx().solid.rar4_unp_ver,
    )?;
    let head_size = u16::try_from(MAIN_HEAD + block.len()).map_err(|_| {
        RarError::invalid_option("comment too long for a legacy (unp_ver < 29) RAR4 archive")
    })?;
    let flags = u16::from_le_bytes([header[3], header[4]]) | crate::format::rar4::MHD_COMMENT;
    header[3..5].copy_from_slice(&flags.to_le_bytes());
    header[5..7].copy_from_slice(&head_size.to_le_bytes());
    // The header CRC of a comment-carrying main header still covers only the
    // fixed 13 bytes (the nested block carries its own CRC).
    let crc = crate::format::dispatch::legacy_checksum::header_crc16(&header[2..]);
    header[..2].copy_from_slice(&crc.to_le_bytes());

    let stream = cx.stream_mut()?;
    let end = stream.seek(SeekFrom::End(0))?;
    if end != offset + MAIN_HEAD as u64 {
        return Err(RarError::invalid_option(
            "a legacy (unp_ver < 29) RAR4 archive comment must be queued before the first member",
        ));
    }
    stream.seek(SeekFrom::Start(offset))?;
    stream.write_all(&header)?;
    stream.write_all(&block)?;
    cx.add_bytes_written(block.len() as u64);
    Ok(())
}

/// Emit a queued RAR4 archive comment. RAR 1.5/2.x keeps the comment inside
/// the main header (a nested `0x75` block), so it is spliced into the header
/// written at creation; RAR 3.0+ writes a NEWSUB `CMT` block at the current
/// position and clears the queue. Under `-hp` the header is header-encrypted
/// and the payload is its own AES stream (see
/// [`crate::format::rar4::comment::build_comment_block`]).
pub(crate) fn emit_pending_rar4_comment(cx: &mut dyn WriteEngine) -> RarResult<()> {
    if cx.write_ctx().solid.rar4_unp_ver < 29 {
        return embed_legacy_main_comment(cx);
    }
    let Some(text) = cx.write_ctx_mut().rar4.writer_comment.take() else {
        return Ok(());
    };
    if text.is_empty() {
        return Ok(());
    }
    let (payload, unicode) = crate::format::rar4::comment::encode_comment_text(&text);
    let header_encryption = cx.header_encryption();
    // The password is taken before the stream borrow: `cx.password()` and
    // `cx.stream_mut()` both borrow the whole engine.
    let password = header_encryption
        .then(|| cx.password().map(str::to_owned))
        .flatten();
    let (block, data) =
        crate::format::rar4::comment::build_comment_block(&payload, unicode, password.as_deref())?;
    let stream = cx.stream_mut()?;
    if header_encryption {
        let password = password
            .as_deref()
            .ok_or_else(|| RarError::encrypted("header encryption requires a password"))?;
        let (ciphertext, on_disk) =
            crate::format::rar4::write::encrypt_block_header(&block, password)?;
        stream.write_all(&ciphertext)?;
        stream.write_all(&data)?;
        cx.add_bytes_written(on_disk + data.len() as u64);
    } else {
        stream.write_all(&block)?;
        stream.write_all(&data)?;
        cx.add_bytes_written((block.len() + data.len()) as u64);
    }
    Ok(())
}

/// Queue the archive comment for a RAR4 create/repack writer (emitted
/// before the first member).
pub(crate) fn set_rar4_writer_comment(cx: &mut dyn WriteEngine, text: Option<Vec<u8>>) {
    cx.write_ctx_mut().rar4.writer_comment = text;
}

/// A RAR4 member whose payload bytes are final: everything its header needs,
/// plus the packed data, method and the bookkeeping the emission half adds.
///
/// The sequential path fills this after compressing in place; the parallel
/// batch fills it on a worker thread and emits members later in archive order.
/// Emission is [`emit_rar4_member`], shared by both, so the two paths cannot
/// drift into writing different headers for the same member.
pub(crate) struct Rar4PreparedMember {
    pub name: String,
    pub mtime: u32,
    pub mtime_ns: u32,
    pub ctime: Option<(u32, u32)>,
    pub atime: Option<(u32, u32)>,
    /// Original (unpacked) size; the header's low unpacked size.
    pub file_size: u64,
    pub file_crc: u32,
    /// Packed payload, already encrypted when `password_encrypted` holds.
    pub packed: Vec<u8>,
    /// On-disk method byte: `RAR4_METHOD_STORE` or `0x31..=0x35` for m1–m5.
    pub method: u8,
    /// Host OS and matching raw attributes.
    pub attr: crate::platform::Rar4Attributes,
    /// The requested compression level, needed to pick the member's
    /// `unp_ver` (0 writes a RAR 2.x member).
    pub level: u8,
    /// The member continues a solid run, so its header advertises `FHD_SOLID`.
    pub solid_continuation: bool,
    /// Archive comment queued with this member (emitted with the member that
    /// carries it).
    pub comment: Option<Vec<u8>>,
    /// The member is a directory entry.
    pub is_dir: bool,
}

/// Write one prepared RAR4 member: `unp_ver` (29 under `-p`, so a reader picks
/// the cipher), extended time record, member-level encryption, then the
/// FILE_HEAD + payload — one segment, or split across volumes — the catalog
/// entry and the progress report.
///
/// Encryption happens here rather than in the preparation because the packed
/// size the header declares covers the padded ciphertext.
pub(crate) fn emit_rar4_member(
    cx: &mut dyn WriteEngine,
    prepared: Rar4PreparedMember,
) -> RarResult<()> {
    let Rar4PreparedMember {
        name,
        mtime,
        mtime_ns,
        ctime,
        atime,
        file_size,
        file_crc,
        mut packed,
        method,
        attr,
        level,
        solid_continuation,
        comment,
        is_dir,
    } = prepared;
    let unpacked_size = file_size;
    let password_encrypted = cx.password().is_some_and(|pw| !pw.is_empty());
    let member_unp_ver = crate::format::rar4::write::member_unp_ver(
        cx.write_ctx().solid.rar4_unp_ver,
        level,
        password_encrypted,
    );
    let ext_time = crate::format::rar4::write::build_member_ext_time(
        cx.write_ctx().solid.rar4_unp_ver,
        mtime,
        Some(mtime_ns),
        ctime,
        atime,
    );

    // Member-level encryption (WinRAR `-p`), dispatched on the cipher
    // generation (see `rar4_member_encrypt`). The header carries the
    // RAR29 salt (`FHD_SALT`); the old codecs encrypt without one but
    // still flag `FHD_PASSWORD`. `packed_size` covers the padded
    // ciphertext; the header CRC stays the plaintext CRC and is checked
    // after decryption.
    let mut salt = None;
    if password_encrypted {
        salt = rar4_member_encrypt(cx, &mut packed)?;
    }
    let packed_size = packed.len() as u64;

    let dos_time = crate::format::rar4::write::unix_to_dos_time(mtime);
    let (encoded_name, name_flags) = crate::format::rar4::write::encode_file_name(&name);

    match cx.write_ctx().output.volume_size {
        None => {
            // ── Single-volume ──
            let (data_offset, _) = emit_rar4_segment(
                cx,
                &encoded_name,
                name_flags,
                file_crc,
                dos_time,
                method,
                packed_size as u32,
                unpacked_size as u32,
                &packed,
                password_encrypted,
                salt,
                ext_time.as_deref(),
                solid_continuation,
                attr,
                comment.clone(),
                false,
                false,
                member_unp_ver,
                level,
                is_dir,
            )?;
            push_rar4_entry(
                cx,
                name,
                unpacked_size,
                packed_size,
                file_crc,
                mtime,
                mtime_ns,
                method,
                password_encrypted,
                salt,
                ext_time,
                comment,
                is_dir,
                attr,
                data_offset,
                vec![crate::model::DataChunk {
                    volume_index: 0,
                    data_offset,
                    packed_size,
                    crc32_val: Some(file_crc),
                    is_final: true,
                    extra_data: Vec::new(),
                }],
                member_unp_ver,
            );
            cx.report_progress(file_size, file_size);
            Ok(())
        }
        Some(volume_size) => {
            // ── Multi-volume: split the packed member across volumes ──
            let chunks = {
                let params = Rar4SplitParams {
                    encoded_name: &encoded_name,
                    name_flags,
                    file_crc,
                    dos_time,
                    method,
                    unpacked_size,
                    password: password_encrypted,
                    salt,
                    ext_time: ext_time.as_deref(),
                    solid_continuation,
                    attr,
                    comment: comment.clone(),
                    unp_ver: member_unp_ver,
                    level,
                    directory: is_dir,
                };
                emit_rar4_split(cx, &params, volume_size, packed_size, |_, offset, len| {
                    Ok(Cow::Borrowed(
                        &packed[offset as usize..(offset + len) as usize],
                    ))
                })?
            };
            push_rar4_entry(
                cx,
                name,
                unpacked_size,
                packed_size,
                file_crc,
                mtime,
                mtime_ns,
                method,
                password_encrypted,
                salt,
                ext_time,
                comment,
                is_dir,
                attr,
                0,
                chunks,
                member_unp_ver,
            );
            cx.report_progress(file_size, file_size);
            Ok(())
        }
    }
}

/// Encode one RAR4 member from in-memory bytes: CRC, then the smallest
/// of LZ / PPMd (m4+) / auto-filter candidates / STORE, per-member
/// encryption, and the FILE_HEAD + payload emission (single-volume or
/// split across volumes). Shared by the file path (`add_file_rar4`,
/// which reads the member first) and the bytes path (`add_bytes`).
#[allow(clippy::too_many_arguments)] // one member's full descriptor
pub(crate) fn add_rar4_data(
    cx: &mut dyn WriteEngine,
    name: String,
    data: Vec<u8>,
    level: u8,
    mtime: u32,
    mtime_ns: u32,
    comment: Option<Vec<u8>>,
    attr: Option<crate::platform::Rar4Attributes>,
    ctime: Option<(u32, u32)>,
    atime: Option<(u32, u32)>,
) -> RarResult<()> {
    cx.check_cancel()?;
    crate::format::rar4::policy::ensure_member_size(data.len() as u64)?;
    let is_dir = name.ends_with('/');
    let attr = attr.unwrap_or_else(|| crate::platform::rar4_default_attributes(is_dir));
    // Deferred solid-append: the member cannot be streamed after an
    // existing solid chain; buffer it and let close() repack the whole
    // archive (surviving members + these additions).
    if cx.write_ctx().rar4.solid_append {
        cx.write_ctx_mut()
            .rar4
            .solid_append_entries
            .push(crate::engine::SolidAppendEntry {
                name,
                data,
                level,
                mtime,
                mtime_ns,
                attr,
                ctime,
                atime,
            });
        return Ok(());
    }
    // A queued archive comment is emitted right before the first member
    // (it must precede every member; the queue is consumed once).
    emit_pending_rar4_comment(cx)?;
    let file_size = data.len() as u64;
    let file_crc = crate::crc32::crc32(&data);

    // Compress with the RAR29 LZSS encoder (m1–m5).  If compressing does
    // not shrink the data, fall back to STORE.  On m4/m5 (non-solid,
    // non-empty members) a PPMd pass is tried too and the smallest of
    // LZ / PPMd / STORE wins; PPMd is where RAR4's text-level ratio
    // advantage over LZ comes from, matching the pre-6.x WinRARs that
    // could still produce PPMd blocks.  `method` is the on-disk byte
    // (0x30 = store, 0x31–0x35 = m1–m5); `packed` is what the write
    // pipeline emits; `file_size` is always the original size.
    if cx.write_ctx().solid.mode {
        crate::format::dispatch::write::reset_solid_chain_on_extension_change(cx, &name);
    }
    let keep_compressed = rar4_solid_requires_compression(cx, level)?;
    let (packed, method) = if !keep_compressed
        && crate::format::dispatch::write::whole_member_is_incompressible(&data, level)
    {
        // Random-data members would only build an O(input) token
        // vector, so skip the trial when STORE is permitted.
        (data, crate::format::rar4::RAR4_METHOD_STORE)
    } else {
        encode_rar4_member(cx, &data, level, keep_compressed)?
    };
    // Solid-chain bookkeeping: a member continues the run once the run has
    // emitted one. A RAR29 chain never stores, so it never breaks
    // mid-archive; the reader keeps its window/tables across members flagged
    // `FHD_SOLID`, so the flags and the encoder must stay in lockstep.
    let solid_continuation = track_rar4_solid_member(cx, method, file_size);

    emit_rar4_member(
        cx,
        Rar4PreparedMember {
            name,
            mtime,
            mtime_ns,
            ctime,
            atime,
            file_size,
            file_crc,
            packed,
            method,
            attr,
            level,
            solid_continuation,
            comment,
            is_dir,
        },
    )
}

/// Write one RAR4 directory FILE_HEAD member (WinRAR convention: zero
/// packed/unpacked sizes, CRC 0, host-styled attributes from
/// `crate::platform::rar4_dir_attributes` — the DOS directory bit on
/// Windows, the raw `st_mode` with `S_IFDIR` elsewhere — the all-ones
/// window-bits directory marker, `unp_ver 20` (`29` under `-p`, so a reader
/// selects the cipher), name without a trailing slash; directories carry no
/// data payload).
pub(crate) fn write_rar4_dir_entry(
    cx: &mut dyn WriteEngine,
    name: &str,
    meta: &fs::Metadata,
    mtime_secs: u32,
    mtime_ns: u32,
    path: &Path,
) -> RarResult<()> {
    use crate::format::rar4::write::{
        FileHeaderParams, build_file_header, build_member_ext_time, encode_file_name,
        unix_to_dos_time,
    };
    // A queued archive comment must precede the first member, whichever
    // kind it is; directories reached before any file flush it here.
    emit_pending_rar4_comment(cx)?;
    let (encoded_name, name_flags) = encode_file_name(name);
    let precision_seconds = cx.write_ctx().meta.time_precision_seconds;
    let (ctime, atime) = crate::format::rar4::write::member_extra_times(
        cx.write_ctx().meta.ctime,
        cx.write_ctx().meta.atime,
        precision_seconds,
        meta,
        path,
    );
    let mtime_ns = if precision_seconds { 0 } else { mtime_ns };
    let ext_time = build_member_ext_time(
        cx.write_ctx().solid.rar4_unp_ver,
        mtime_secs,
        Some(mtime_ns),
        ctime,
        atime,
    );
    let mut flags = name_flags;
    if ext_time.is_some() {
        flags |= crate::format::rar4::FHD_EXTTIME;
    }
    // A directory in a RAR29 solid run continues the chain: WinRAR flags it
    // `FHD_SOLID` too (it stores nothing, so the window is untouched, but the
    // reader must not reset its tables when it sees the entry).
    if track_rar4_solid_member(cx, crate::format::rar4::RAR4_METHOD_STORE, 0) {
        flags |= crate::format::rar4::FHD_SOLID;
    }
    // Preserve the directory's host metadata.
    let attr = crate::platform::rar4_dir_attributes(meta, cx.write_ctx().meta.ignore_attributes);
    // A `-p` member declares `unp_ver 29` (the RAR29 layout) even when it
    // stores nothing, so a reader selects the right cipher; a plain directory
    // stores as `unp_ver 20` like a stored file. WinRAR 6.23 stamps 29 on a
    // `-p` directory.
    let member_unp_ver = crate::format::rar4::write::member_unp_ver(
        cx.write_ctx().solid.rar4_unp_ver,
        0,
        cx.password().is_some_and(|pw| !pw.is_empty()),
    );
    let params = FileHeaderParams {
        flags,
        packed_size: 0,
        unpacked_size: 0,
        host_os: attr.host_os,
        file_crc: 0,
        file_time: unix_to_dos_time(mtime_secs),
        unp_ver: member_unp_ver,
        method: crate::format::rar4::RAR4_METHOD_STORE,
        name: &encoded_name,
        attr: attr.value,
        // All window bits set: the RAR4 directory marker that UnRAR and
        // WinRAR use to classify a member as a directory (files carry a
        // 0..=6 dictionary-size value instead).
        window_bits: 7,
        salt: None,
        ext_time: ext_time.as_deref(),
    };
    let hdr = build_file_header(&params)?;
    // `-hp` encrypts every block after the main header, directories
    // included: a plaintext directory header makes readers derive a wrong
    // archive key and reject the whole file ("wrong password" / checksum
    // error). The salt lives in the ciphertext block, so the on-disk size
    // is `8 + align16(head_size)` rather than `head_size`.
    let header_encryption = cx.header_encryption();
    let header_on_disk = if header_encryption {
        8 + (((hdr.len() + 15) & !15) as u64)
    } else {
        hdr.len() as u64
    };
    // Multi-volume: roll to a volume with room for this head plus the
    // volume-set end-of-archive block (same rule as file members). A volume
    // too small for even a fresh header must error instead of rolling
    // forever.
    if let Some(mut volume_size) = cx.write_ctx().output.volume_size {
        let endarc = crate::format::rar4::write::endarc_volume_reserve(
            header_encryption,
            cx.write_ctx().solid.rar4_unp_ver,
        );
        let mut rolled = false;
        loop {
            let used = cx.bytes_written();
            // The directory record is what the recovery record will protect.
            let prefix = used + header_on_disk;
            if volume_size.saturating_sub(used)
                > endarc + header_on_disk + cx.recovery_volume_reserve(prefix)
            {
                break;
            }
            if rolled {
                return Err(RarError::invalid_option(format!(
                    "volume size {volume_size} is too small for a RAR4 directory header"
                )));
            }
            super::emit::roll_volume(cx, false)?;
            volume_size = cx.write_ctx().output.volume_size.unwrap_or(volume_size);
            rolled = true;
        }
    }
    // Encrypt only after the final volume is chosen, so a roll does not
    // copy one salt into two volumes.
    let header_bytes = if header_encryption {
        let password = cx
            .password()
            .map(str::to_owned)
            .ok_or_else(|| RarError::encrypted("header encryption requires a password"))?;
        crate::format::rar4::write::encrypt_block_header(&hdr, &password)?.0
    } else {
        hdr.clone()
    };
    let stream = cx.stream_mut()?;
    let offset = stream.stream_position()?;
    stream.write_all(&header_bytes)?;
    cx.add_bytes_written(header_on_disk);
    super::emit::remember_tail(cx, offset, &hdr, &[]);
    let head_crc = u16::from_le_bytes([hdr[0], hdr[1]]);
    cx.push_entry(EntryMetadata {
        header: FileHeader {
            name: name.to_string(),
            unpacked_size: 0,
            packed_size: 0,
            attributes: u64::from(attr.value),
            mtime: mtime_secs,
            mtime_ns: ext_time.is_some().then_some(mtime_ns),
            crc32_val: Some(0),
            comp_method: 0,
            host_os: u64::from(attr.host_os),
            format_version: 4,
            unp_ver: member_unp_ver,
            legacy_head_crc: Some(head_crc),
            is_directory: true,
            extra_data: ext_time.unwrap_or_default(),
            ..Default::default()
        },
        chunks: Vec::new(),
        damaged: false,
        leading_chunk_missing: false,
    });
    Ok(())
}
