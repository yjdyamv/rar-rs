//! RAR5 member addition: file/bytes entry points, directory headers, the
//! `-ts`/`-ow` extra-record builders and the redirect writer.
//!
//! The format-neutral dispatchers live in
//! `crate::format::dispatch::write_ops`; emission lives in [`super::emit`].

mod filters;
pub(super) mod meta;

use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::path::Path;
use std::time::SystemTime;

use super::layout::{
    DICT_BASE_FLOOR, SAMPLE_PROBE_HEAD, dict_params_for, sample_is_incompressible,
    sample_is_incompressible_stream,
};
use crate::codec::lzss_huff;
use crate::engine::MemberPlan;
use crate::engine::WriteEngine;
use crate::engine::{EntryMetadata, STREAM_COMPRESS_THRESHOLD};
use crate::error::{RarError, RarResult};
use crate::format::dispatch::entry_view::{
    REDIR_FILE_COPY, REDIR_HARDLINK, REDIR_WINDOWS_JUNCTION,
};
use crate::format::dispatch::write::archive_name_from_path;
use crate::format::rar5::headers::{
    file_time_extra_record, file_time_extra_record_windows, redirect_extra_bytes,
};
use crate::format::rar5::{
    COMP_METHOD_STORE, FILE_FLAG_CRC32, FILE_FLAG_DIRECTORY, FILE_FLAG_TIME_UNIX, level_to_method,
};
use crate::model::FileHeader;

use filters::{solid_dict_params, try_auto_filters, try_solid_filters};
pub(crate) use meta::FileMetadata;
use meta::{mtime_record, rar5_time_fields, time_extra_for, unix_time_secs_u32};

/// RAR5 filesystem-file member writer (the neutral dispatcher lives in
/// `format::dispatch::write`).
/// Worker budget for preparing one member.
///
/// A build without the `parallel` feature has no pool, so it always asks for
/// the serial path.
fn member_threads(cx: &dyn WriteEngine) -> usize {
    #[cfg(feature = "parallel")]
    {
        cx.effective_threads()
    }
    #[cfg(not(feature = "parallel"))]
    {
        let _ = cx;
        1
    }
}

/// Whether the MT tier pays for one member: it needs more than one worker and
/// a member at or above the slice-size floor.
fn use_mt(threads: usize, len: usize) -> bool {
    threads > 1 && len >= crate::codec::mt_min_len()
}

/// The per-member values every write branch ends up needing, gathered in one
/// place.
///
/// Both entry points below build a [`MemberPlan`] from the same eight fields in
/// four branches each (STORE, filtered, unfiltered, and the net-loss fallback),
/// and those copies had already drifted. Building the plan from one value means
/// a new header field is added once and every branch gets it.
struct MemberFields<'a> {
    name: &'a str,
    unpacked_size: u64,
    plain_crc: u32,
    plain_blake: Option<[u8; 32]>,
    attrs: u64,
    mtime: u32,
    time_extra: Option<&'a [u8]>,
    owner_extra: Option<&'a [u8]>,
}

impl MemberFields<'_> {
    /// The plan, plus the session that encrypts the payload it describes.
    ///
    /// `dict_bytes` is passed straight through. The STORE branches inherited
    /// different values from their callers — the file path hands over what
    /// `dict_params_for` computed, the bytes path passes `None` — and unifying
    /// them would change the headers written, which is not what this refactor
    /// is for.
    fn plan(
        &self,
        cx: &dyn WriteEngine,
        method: u8,
        dsl: u8,
        dict_bytes: Option<u64>,
        solid: bool,
    ) -> (MemberPlan, Option<crate::crypto::MemberEncryption>) {
        let (file_crc, extra_data, stored_hash, encr) = super::emit::payload_extra_and_crc(
            cx.password(),
            cx.kdf_strength(),
            self.plain_crc,
            self.plain_blake,
        );
        let mut plan = MemberPlan {
            name: self.name.to_string(),
            unpacked_size: self.unpacked_size,
            file_crc,
            method,
            dict_size_log: dsl,
            dict_size_bytes: dict_bytes,
            extra_data,
            attrs: self.attrs,
            mtime: self.mtime,
            solid,
            stored_hash,
        };
        plan.push_extra(self.time_extra, self.owner_extra);
        (plan, encr)
    }

    /// The plan for a STORE member: no dictionary log, never solid.
    fn stored_plan(
        &self,
        cx: &dyn WriteEngine,
        dict_bytes: Option<u64>,
    ) -> (MemberPlan, Option<crate::crypto::MemberEncryption>) {
        self.plan(cx, COMP_METHOD_STORE, 0, dict_bytes, false)
    }

    /// Write an in-memory payload with `method`, encrypting it for the header.
    fn write_bytes(
        &self,
        cx: &mut dyn WriteEngine,
        payload: &[u8],
        method: u8,
        dsl: u8,
        dict_bytes: Option<u64>,
        solid: bool,
    ) -> RarResult<()> {
        let (plan, encr) = self.plan(&*cx, method, dsl, dict_bytes, solid);
        let packed = super::emit::encrypt_payload_with(encr.as_ref(), payload);
        super::emit::write_file_entry(cx, &plan, &packed)
    }

    /// Write an in-memory payload STORE (compression lost, or was never tried).
    fn write_bytes_stored(
        &self,
        cx: &mut dyn WriteEngine,
        payload: &[u8],
        dict_bytes: Option<u64>,
    ) -> RarResult<()> {
        let (mut plan, encr) = self.stored_plan(cx, dict_bytes);
        if encr.is_none() {
            // Plain STORE members declare no byte dictionary, matching the
            // streaming writer's header.
            plan.dict_size_bytes = None;
        }
        let packed = super::emit::encrypt_payload_with(encr.as_ref(), payload);
        super::emit::write_file_entry(cx, &plan, &packed)
    }
}

pub(crate) fn add_file_rar5(
    cx: &mut dyn WriteEngine,
    path: &Path,
    arcname: Option<&str>,
    level: u8,
) -> RarResult<()> {
    cx.check_cancel()?;
    let mut file = File::open(path)?;
    add_open_file(cx, &mut file, path, arcname, level)
}

/// One extra byte detects growth without reading past the admitted budget.
/// Only for members that fit an in-memory compression wave or a single block.
pub(super) fn read_bounded(file: &File, size: u64) -> RarResult<Vec<u8>> {
    let mut data = Vec::with_capacity(size as usize + 1);
    file.take(size + 1).read_to_end(&mut data)?;
    if data.len() as u64 != size {
        return Err(RarError::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!(
                "file changed size while being archived: expected {size} bytes, read {}",
                data.len()
            ),
        )));
    }
    Ok(data)
}

/// Probes, metadata, payload and any STORE fallback use the same handle.
pub(crate) fn add_open_file(
    cx: &mut dyn WriteEngine,
    source: &mut File,
    path: &Path,
    arcname: Option<&str>,
    level: u8,
) -> RarResult<()> {
    cx.check_cancel()?;
    let meta = source.metadata()?;
    if !meta.is_file() {
        return Err(RarError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a file: {}", path.display()),
        )));
    }
    let file_size = meta.len();
    let FileMetadata {
        attrs,
        mtime,
        time_extra,
        owner_extra,
    } = FileMetadata::capture(&cx.write_ctx().meta, &meta, path);

    let name = match arcname {
        Some(s) => s.to_string(),
        None => archive_name_from_path(path)?,
    };
    let name = name.replace('\\', "/");

    if file_size != 0 && cx.progress_handle().is_some() {
        cx.report_progress(0, file_size);
    }

    let method = level_to_method(level);
    // A solid chain never stores: WinRAR keeps the member's compressed stream
    // even when it grows (like the RAR4 writer), because a store resets the
    // chain and splits the run.
    let chain_compresses = cx.write_ctx().solid.mode && method != COMP_METHOD_STORE;
    let probe_incompressible = !chain_compresses
        && method != COMP_METHOD_STORE
        && file_size >= (SAMPLE_PROBE_HEAD as u64) * 4
        && sample_is_incompressible_stream(source, file_size, method)?;
    source.rewind()?;
    let (dsl, dict_bytes) = dict_params_for(
        file_size as usize,
        cx.write_ctx().compression.dict_size_log,
        cx.write_ctx().compression.dict_size_bytes,
        method,
        cx.write_ctx().compression.force_v70,
        DICT_BASE_FLOOR,
    );
    let store = method == COMP_METHOD_STORE || probe_incompressible;
    // A tiny STORE already fits in one bounded read. Emit it immediately
    // with its final header, avoiding a placeholder and two output seeks.
    // Never queue it with a wave, regardless of how many paths are pending.
    if store && file_size > 64 * 1024 {
        // STORE is written in one pass over the file: bounded memory
        // regardless of file size, and the header checksums always describe
        // the exact bytes stored even if the source is rewritten mid-write.
        // Encrypted STORE is encrypted on the fly with a chained CBC state.
        crate::format::dispatch::write::reset_solid_chain(cx);
        super::stream::write_store_file(
            cx,
            source,
            &super::stream::StoreMember {
                name: &name,
                unpacked_size: file_size,
                attrs,
                mtime,
                time_extra: time_extra.as_deref(),
                owner_extra: owner_extra.as_deref(),
                dict_bytes,
            },
        )?;
        super::stream::write_member_streams(cx, path)?;
        cx.report_progress(file_size, file_size);
        return Ok(());
    }

    // Compressed path: files at or above the streaming threshold are
    // compressed in bounded chunks to a temporary spill file and then
    // streamed into the archive (bounded memory for any file size);
    // smaller files are compressed in memory.
    if file_size >= STREAM_COMPRESS_THRESHOLD {
        // The streaming path also applies the `-se` extension reset;
        // run it before clamping so a fresh chain head keeps its own
        // dictionary (the later call inside is then a no-op).
        crate::format::dispatch::write::reset_solid_chain_on_extension_change(cx, &name);
        let (dsl, dict_bytes) = solid_dict_params(cx, dsl, dict_bytes);
        return super::stream::add_file_streaming(
            cx,
            source,
            path,
            &name,
            file_size,
            attrs,
            mtime,
            time_extra,
            owner_extra,
            method,
            dsl,
            dict_bytes,
        );
    }

    // Compressed path: read the member whole (bounded by the streaming
    // threshold), hash it, and try the automatic x86 (E8/E8E9) filter
    // first — WinRAR applies it to x86 code and it is worth several
    // percent on real binaries. A filtered member is written standalone
    // (non-solid): the decoder's window holds transformed bytes and the
    // filter positions are member-relative, so it cannot share the LZ
    // window with its neighbours.
    let whole = read_bounded(source, file_size)?;
    cx.check_cancel()?;
    let mut crc_hasher = crc32fast::Hasher::new();
    let mut blake_hasher = if cx.write_ctx().meta.blake2 {
        Some(crate::format::rar5::blake2sp::Hasher::new())
    } else {
        None
    };
    crc_hasher.update(&whole);
    if let Some(h) = blake_hasher.as_mut() {
        h.update(&whole);
    }
    let plain_crc = crc_hasher.finalize();
    let plain_blake = blake_hasher.map(|h| h.finalize());
    let fields = MemberFields {
        name: &name,
        unpacked_size: file_size,
        plain_crc,
        plain_blake,
        attrs,
        mtime,
        time_extra: time_extra.as_deref(),
        owner_extra: owner_extra.as_deref(),
    };

    if store {
        crate::format::dispatch::write::reset_solid_chain(cx);
        fields.write_bytes_stored(cx, &whole, dict_bytes)?;
        super::stream::write_member_streams(cx, path)?;
        cx.report_progress(file_size, file_size);
        return Ok(());
    }

    // WinRAR `-se`: reset the solid statistics when the extension changes.
    crate::format::dispatch::write::reset_solid_chain_on_extension_change(cx, &name);
    let (dsl, dict_bytes) = solid_dict_params(cx, dsl, dict_bytes);
    let chain_solid = cx.begin_solid_member();
    let threads = member_threads(cx);
    let use_mt = use_mt(threads, whole.len());

    // Try the automatic delta (multimedia) filter first, then the x86
    // (E8/E8E9) filter. Ordering matters: real x86 code is not
    // multi-channel-correlated, so the cheap delta scan returns `None`
    // immediately and we fall through to x86; for correlated audio/raw
    // data the delta filter wins outright, so we never pay for a useless
    // x86 scan. Each filter is only kept when it strictly beats plain
    // LZSS (the encoder compares against an unfiltered pack), so neither
    // can steal a member from the better transform or from plain LZSS.
    // The caller's `< file_size` guard only accepts a filter when it also
    // beats STORE.
    //
    // A filtered member cannot share the LZ window (see above), so a
    // solid archive never tries one: the first member would leave the
    // chain immediately and every later member would follow it, leaving
    // `-s` to buy nothing.
    let solid_mode = cx.write_ctx().solid.mode;
    let filtered = if solid_mode {
        try_solid_filters(
            cx,
            &whole,
            method,
            dsl,
            dict_bytes,
            if use_mt { threads } else { 1 },
        )?
    } else {
        try_auto_filters(cx, &whole, method, dsl, dict_bytes)?
    };
    if let Some(filtered) = filtered
        && (filtered.len() as u64) < file_size
    {
        if !solid_mode {
            crate::format::dispatch::write::reset_solid_chain(cx);
        }
        fields.write_bytes(cx, &filtered, method, dsl, dict_bytes, chain_solid)?;
        super::stream::write_member_streams(cx, path)?;
        cx.report_progress(file_size, file_size);
        return Ok(());
    }

    // Unfiltered path: compress in bounded chunks with a persistent
    // encoder state (solid archives share the LZ window; non-solid
    // members keep one window within the member, reset between
    // members). The persistent state also carries the long-range match
    // history across chunk boundaries (WinRAR's `-mcl` long range
    // search).
    // Mid-size members (>= `crate::codec::mt_min_len()`) get the same
    // windowed MT encode as
    // the streaming path, matching WinRAR's per-file parallelization;
    // the measured ratio divergence from the sequential chunk loop on
    // the corpus is within ±0.3% (the repeat-distance cache resets per
    // slice). Solid chains take it too: the window still carries over
    // through the shared tail and long-range table, so only the parse
    // tier differs from the sequential chain — the same documented MT
    // divergence, now visible inside a chain as well. Filter members
    // stay sequential (the transform runs over the whole buffer).
    //
    // One chunk (4 MiB), not three: a member *without* a filter took the
    // sequential path below this, so `-mt` silently did nothing for text
    // and other unfiltered members in the 4-12 MiB band — very common
    // sizes (measured: a 4.88 MiB source tree encoded identically at
    // `--threads 1` and `8`). Filtered members already parallelize at any
    // size through `encode_with_filters_mt`, which is why the band only
    // looked covered. The batch and streaming gates keep their own
    // thresholds: those run inside a pool wave (nested MT) or only ever
    // see >= 64 MiB members.
    let mut packed = Vec::new();
    if use_mt {
        let state = cx
            .write_ctx_mut()
            .solid
            .encoder_state
            .as_mut()
            .expect("encoder state seeded");
        packed = crate::codec::lzss_huff::encode_chunked_mt(
            &whole,
            method,
            dsl,
            crate::codec::DEFAULT_CHUNK_SIZE,
            state,
            threads,
            true,
            crate::version::ArchiveVersion::v50_or_v70(dict_bytes.is_some()),
        );
        cx.report_progress(file_size, file_size);
    } else {
        let mut bytes_read = 0u64;
        for chunk in whole.chunks(crate::codec::DEFAULT_CHUNK_SIZE) {
            cx.check_cancel()?;
            bytes_read += chunk.len() as u64;
            let state = cx.write_ctx_mut().solid.encoder_state.as_mut();
            let compressed = lzss_huff::encode_chunked(
                chunk,
                lzss_huff::EncodeOptions {
                    chunk_size: crate::codec::DEFAULT_CHUNK_SIZE,
                    state,
                    is_final: bytes_read >= whole.len() as u64,
                    variant: crate::version::ArchiveVersion::v50_or_v70(dict_bytes.is_some()),
                    // `add_path` already probed the file before reading
                    // it; re-probing here would sample-encode every
                    // member twice.
                    skip_incompressible_probe: true,
                    ..lzss_huff::EncodeOptions::new(method, dsl)
                },
            )?;
            packed.extend(compressed);
            cx.report_progress(bytes_read, file_size);
            if packed.len() as u64 >= file_size && !chain_compresses {
                break;
            }
        }
    }

    if packed.len() as u64 >= file_size && !chain_compresses {
        // Compression is a net loss: fall back to STORE from the buffer we
        // already read and hashed (no second read of the source path).
        crate::format::dispatch::write::reset_solid_chain(cx);
        fields.write_bytes_stored(cx, &whole, dict_bytes)?;
        super::stream::write_member_streams(cx, path)?;
        cx.report_progress(file_size, file_size);
        return Ok(());
    }

    fields.write_bytes(cx, &packed, method, dsl, dict_bytes, chain_solid)?;
    super::stream::write_member_streams(cx, path)?;
    // Non-solid members use an independent LZ window: drop the
    // encoder state so the next member starts fresh.
    if !cx.write_ctx().solid.mode {
        crate::format::dispatch::write::reset_solid_chain(cx);
    }

    cx.report_progress(file_size, file_size);

    Ok(())
}

/// Roll to a fresh volume until `added` further bytes fit; `added` is what the
/// operation will append to the volume (its header, plus any payload). The
/// end-of-archive block, this volume's inline recovery record and its
/// quick-open record are reserved on top, the recovery record sized from the
/// prefix it protects. `packed_run` is the member's packed data run, which
/// decides whether its header joins this volume's quick-open catalog at all
/// (the entry caches the header, never more than the header plus its payload).
/// No-op for single-volume archives, and a volume too small for one header
/// errors instead of rolling forever (matching the file-member splitter).
pub(super) fn ensure_rar5_volume_space(
    cx: &mut dyn WriteEngine,
    added: u64,
    packed_run: u64,
) -> RarResult<()> {
    let Some(mut volume_size) = cx.write_ctx().output.volume_size else {
        return Ok(());
    };
    let mut rolled = false;
    loop {
        let used = cx.bytes_written();
        let needed =
            super::emit::volume_tail_reserve(cx, used + added, Some((added, packed_run))) + added;
        if volume_size.saturating_sub(used) >= needed {
            return Ok(());
        }
        if rolled {
            return Err(RarError::invalid_option(format!(
                "volume size {volume_size} is too small for a RAR5 member header"
            )));
        }
        cx.start_next_volume()?;
        volume_size = cx.write_ctx().output.volume_size.unwrap_or(volume_size);
        rolled = true;
    }
}

/// The entry carries no data; `redir_type` is 1 (Unix symlink),
/// 2 (Windows symlink), 3 (Windows junction), 4 (hardlink) or
/// 5 (file copy) and `target` is the referenced member name.
/// Add a redirect member carrying the link's modification time
/// (WinRAR stores it like a regular member's, including the FILE_TIME
/// extra record) and the declared size (a hard-link member's target size;
/// 0 for symlinks/junctions, which WinRAR reports with size 0).
pub(crate) fn add_redirect_with_time(
    cx: &mut dyn WriteEngine,
    name: &str,
    redir_type: u64,
    target: &str,
    size: u64,
    mtime: u32,
    mtime_ns: Option<u32>,
) -> RarResult<()> {
    if cx.family().is_rar15_to40() {
        return Err(RarError::unsupported(
            "redirect members are not supported for RAR4 archives",
        ));
    }
    if cx.family().is_rar13() {
        return Err(RarError::unsupported(
            "redirect members are not supported for RAR 1.3/1.4 archives",
        ));
    }
    crate::format::dispatch::write::reset_solid_chain(cx);
    // A junction is a directory redirect; WinRAR flags it as one and drops the
    // (meaningless) CRC32, while a file symlink / hardlink keeps the CRC32.
    let is_directory = redir_type == REDIR_WINDOWS_JUNCTION;
    // `-tsm-` omits the link's time like a regular member. The record carries
    // the time only when the header cannot: always on Windows, and on Unix
    // only for a fractional second (`rar5_time_fields`).
    let precision_seconds = cx.write_ctx().meta.time_precision_seconds;
    let mtime_sub = mtime_ns.unwrap_or(0);
    let has_time_record = cx.write_ctx().meta.mtime
        && mtime != 0
        && (crate::platform::file_time_is_windows() || (!precision_seconds && mtime_sub != 0));
    let mut extra_data = if has_time_record {
        if crate::platform::file_time_is_windows() && !precision_seconds {
            file_time_extra_record_windows(Some((i64::from(mtime), mtime_sub)), None, None)
        } else {
            file_time_extra_record(Some((u64::from(mtime), mtime_sub)), None, None)
        }
    } else {
        Vec::new()
    };
    extra_data.extend_from_slice(&redirect_extra_bytes(redir_type, target));
    let (mtime, file_flags) = rar5_time_fields(
        cx,
        mtime,
        FILE_FLAG_TIME_UNIX
            | if is_directory {
                FILE_FLAG_DIRECTORY
            } else {
                FILE_FLAG_CRC32
            },
        has_time_record,
    );
    let fh = FileHeader {
        name: name.replace('\\', "/"),
        // Both references carry the logical length but no packed payload.
        unpacked_size: if matches!(redir_type, REDIR_HARDLINK | REDIR_FILE_COPY) {
            size
        } else {
            0
        },
        packed_size: 0,
        attributes: crate::platform::redirect_attributes(redir_type),
        crc32_val: (!is_directory).then_some(0),
        mtime,
        is_directory,
        host_os: crate::platform::host_os(),
        file_flags,
        extra_data,
        ..Default::default()
    };
    emit_header_only(cx, fh)
}

/// Directories and redirects have no packed data. Retained slots must
/// follow the same volume budgeting and QO rules as new ones.
pub(crate) fn emit_header_only(cx: &mut dyn WriteEngine, fh: FileHeader) -> RarResult<()> {
    let hdr_bytes = fh.to_bytes();
    let hdr_on_disk = cx.on_disk_header_len(hdr_bytes.len() as u64);
    ensure_rar5_volume_space(cx, hdr_on_disk, 0)?;
    cx.record_quick_open_entry(&hdr_bytes, 0)?;
    cx.write_block_header(&hdr_bytes)?;
    cx.add_bytes_written(hdr_on_disk);
    cx.push_entry(EntryMetadata {
        header: fh,
        chunks: Vec::new(),
        damaged: false,
        leading_chunk_missing: false,
    });
    Ok(())
}

/// Write one RAR5 directory header (FILE_HEAD with the directory flag).
/// Shared by the neutral `add_directory_only` / `add_directory`
/// dispatchers in `format::dispatch::write`.
pub(crate) fn write_rar5_dir_entry(
    cx: &mut dyn WriteEngine,
    name: &str,
    meta: &fs::Metadata,
    mtime: u32,
    mtime_ns: u32,
    path: &Path,
) -> RarResult<()> {
    let attrs = crate::platform::directory_attributes(meta, cx.write_ctx().meta.ignore_attributes);

    // WinRAR stores a directory's timestamp the same way it stores a file's:
    // in the FILE_TIME extra record (Windows keeps no mtime in the header
    // itself), and it still sets `FILE_FLAG_CRC32` with a zero CRC.
    let extra_data =
        time_extra_for(&cx.write_ctx().meta, meta, path, mtime, mtime_ns).unwrap_or_default();
    let has_time_record = !extra_data.is_empty();
    let (mtime, file_flags) = rar5_time_fields(
        cx,
        mtime,
        FILE_FLAG_TIME_UNIX | FILE_FLAG_DIRECTORY | FILE_FLAG_CRC32,
        has_time_record,
    );
    let mtime_ns = has_time_record.then_some(mtime_ns);
    // WinRAR stores a RAR5 directory name with no trailing separator — only
    // the FILE_FLAG_DIRECTORY bit marks it (RAR4 behaves the same way, with
    // the 0x10 attribute bit instead). Callers may pass the name either way,
    // so the separator is dropped here rather than at every call site.
    let name = name.trim_end_matches('/');
    let fh = FileHeader {
        name: name.to_string(),
        attributes: attrs,
        mtime,
        mtime_ns,
        crc32_val: Some(0),
        extra_data,
        host_os: crate::platform::host_os(),
        file_flags,
        is_directory: true,
        ..Default::default()
    };
    emit_header_only(cx, fh)
}

/// RAR5 raw-bytes member writer (the neutral `add_bytes` dispatcher
/// lives in `format::dispatch::write`).
pub(crate) fn add_bytes_rar5(
    cx: &mut dyn WriteEngine,
    arcname: &str,
    data: &[u8],
    compression_level: u8,
) -> RarResult<()> {
    let name = arcname.replace('\\', "/");
    let plain_crc = {
        let mut h = crc32fast::Hasher::new();
        h.update(data);
        h.finalize()
    };
    let plain_blake = if cx.write_ctx().meta.blake2 {
        Some(crate::format::rar5::blake2sp::hash(data))
    } else {
        None
    };
    let mtime = unix_time_secs_u32(SystemTime::now());
    let time_extra = mtime_record(cx, mtime);
    let fields = MemberFields {
        name: &name,
        unpacked_size: data.len() as u64,
        plain_crc,
        plain_blake,
        attrs: crate::platform::memory_attributes(),
        mtime,
        time_extra: time_extra.as_deref(),
        owner_extra: None,
    };

    let method = level_to_method(compression_level);
    cx.report_progress(0, data.len() as u64);
    if method == COMP_METHOD_STORE || sample_is_incompressible(data, method) {
        crate::format::dispatch::write::reset_solid_chain(cx);
        fields.write_bytes_stored(cx, data, None)?;
    } else {
        let (dsl, dict_bytes) = dict_params_for(
            data.len(),
            cx.write_ctx().compression.dict_size_log,
            cx.write_ctx().compression.dict_size_bytes,
            method,
            cx.write_ctx().compression.force_v70,
            DICT_BASE_FLOOR,
        );
        // WinRAR `-se`: reset the solid statistics when the extension changes.
        crate::format::dispatch::write::reset_solid_chain_on_extension_change(cx, &name);
        let (dsl, dict_bytes) = solid_dict_params(cx, dsl, dict_bytes);
        let chain_solid = cx.write_ctx().solid.mode && cx.write_ctx().solid.encoder_state.is_some();
        if cx.write_ctx().solid.mode {
            // Seeds the encoder state and starts this member's frame; the
            // returned "is the chain solid" flag is the one computed above, so
            // the value used for the header comes from the same rule.
            cx.begin_solid_member();
        }
        let member = cx.progress_member();
        let shared = cx.progress_handle();
        let mut cb = move |done: u64, total: u64| {
            if let Some(shared) = &shared {
                shared.report(member, done, total);
            }
        };
        let progress: Option<&mut dyn FnMut(u64, u64)> = Some(&mut cb);
        let packed = lzss_huff::encode_chunked(
            data,
            lzss_huff::EncodeOptions {
                chunk_size: crate::codec::DEFAULT_CHUNK_SIZE,
                state: cx.write_ctx_mut().solid.encoder_state.as_mut(),
                is_final: true,
                variant: crate::version::ArchiveVersion::v50_or_v70(dict_bytes.is_some()),
                progress,
                // Already probed above (`sample_is_incompressible`).
                skip_incompressible_probe: true,
                ..lzss_huff::EncodeOptions::new(method, dsl)
            },
        )?;
        if packed.len() >= data.len() {
            crate::format::dispatch::write::reset_solid_chain(cx);
            fields.write_bytes_stored(cx, data, None)?;
        } else {
            fields.write_bytes(cx, &packed, method, dsl, dict_bytes, chain_solid)?;
        }
    }

    cx.report_progress(data.len() as u64, data.len() as u64);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::unix_time_secs_u32;
    use std::time::{Duration, UNIX_EPOCH};

    /// The 4-byte time field saturates past 2106 instead of wrapping, so the
    /// header mtime and the FILE_TIME record cannot disagree on the value.
    #[test]
    fn unix_seconds_saturate_past_the_u32_field() {
        let max = u64::from(u32::MAX);
        assert_eq!(
            unix_time_secs_u32(UNIX_EPOCH + Duration::from_secs(max)),
            u32::MAX
        );
        assert_eq!(
            unix_time_secs_u32(UNIX_EPOCH + Duration::from_secs(max + 1)),
            u32::MAX
        );
    }
}
