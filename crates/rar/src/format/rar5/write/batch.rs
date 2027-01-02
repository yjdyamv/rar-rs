//! Parallel batch preparation: compress a wave of independent members on
//! the Rayon pool, then serialize the results back in archive order.
//!
//! Split out of `write/mod.rs`; the sequential fallback shares the
//! progress/entry helpers here.

use std::borrow::Cow;
use std::fs;
use std::io;
use std::path::Path;
use std::time::SystemTime;

use super::add::meta::{FileMetadata, mtime_record, unix_time_secs_u32};
use super::layout::{DICT_BASE_FLOOR, dict_params_for, sample_is_incompressible};
use crate::codec::lzss_huff;
use crate::engine::BatchEntry;
use crate::engine::MemberPlan;
use crate::engine::WriteEngine;
use crate::engine::{BatchPrepareCtx, PreparedEntry};
use crate::error::RarError;
use crate::error::RarResult;
use crate::format::dispatch::write::archive_name_from_path;
use crate::format::rar5::{COMP_METHOD_STORE, level_to_method};
use crate::hooks::ProgressHandle;
use crate::parallel::BatchWorkerGuard;
use crate::parallel::{PARALLEL_COMPRESS_MAX_MEMBER, PARALLEL_COMPRESS_WAVE_BUDGET};

/// Counts how often a batch member took the per-member MT branch. Test seam:
/// the gate is a routing decision, so it needs a counter rather than a byte
/// comparison (MT bytes are deliberately not pinned).
#[cfg(test)]
pub(crate) static MEMBER_MT_USES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Smallest member a wave will slice across the pool, or `None` when it cannot
/// slice at all. A wave already runs one member per worker, so a member only
/// has spare workers for its own MT slices when the wave is smaller than the
/// pool; otherwise it keeps the three-chunk floor that kept member-level MT
/// from nesting inside a saturated pool.
fn member_mt_min_len(threads: usize, wave_len: usize) -> Option<usize> {
    (threads > 1).then_some(if wave_len < threads {
        crate::codec::DEFAULT_CHUNK_SIZE
    } else {
        3 * crate::codec::DEFAULT_CHUNK_SIZE
    })
}

/// Charge both the input and the largest retained output (STORE fallback,
/// including any encryption padding). The encoder's working set is separate.
/// A borrowed byte member can exceed the budget and then runs alone.
fn wave_cost(size: u64, encrypted: bool) -> u64 {
    let output = if encrypted {
        crate::crypto::zero_padded_len(size)
    } else {
        size
    };
    size.saturating_add(output)
}

/// A disk STORE has nothing to compress: flush any preceding wave and
/// send it to the single-pass writer, independent of the file size.
fn wave_input(entry: BatchEntry<'_>) -> RarResult<Option<u64>> {
    match entry {
        BatchEntry::Directory { .. } | BatchEntry::File { level: 0, .. } => Ok(None),
        BatchEntry::Bytes { data, .. } => Ok(Some(data.len() as u64)),
        BatchEntry::File { path, .. } => {
            let meta = fs::metadata(path)?;
            Ok(
                (meta.is_file() && meta.len() <= PARALLEL_COMPRESS_MAX_MEMBER)
                    .then_some(meta.len()),
            )
        }
    }
}

/// Take a contiguous prefix so neither serial boundaries nor the budget
/// can move a member ahead of an earlier one. An oversize item runs alone.
fn next_wave<'a>(
    entries: &[BatchEntry<'a>],
    start: usize,
    encrypted: bool,
    mut remaining: u64,
) -> RarResult<Vec<(usize, BatchEntry<'a>, u64)>> {
    let mut wave = Vec::new();
    for (i, &entry) in entries.iter().enumerate().skip(start) {
        let Some(size) = wave_input(entry)? else {
            break;
        };
        let cost = wave_cost(size, encrypted);
        if cost > remaining && !wave.is_empty() {
            break;
        }
        wave.push((i, entry, size));
        if cost >= remaining {
            break;
        }
        remaining -= cost;
    }
    Ok(wave)
}

/// RAR5 pooled batch writer.
///
/// The eligibility gate and the format dispatch live in
/// `dispatch::write::add_batch_parallel`; this writes one wave at a time once
/// that decided to. `add_batch_parallel_rar4` is its RAR4 sibling, so the two
/// pooled writers share the suffix and the plain name belongs to the gate.
pub(crate) fn add_batch_parallel_rar5(
    cx: &mut dyn WriteEngine,
    entries: &[BatchEntry<'_>],
) -> RarResult<()> {
    crate::format::dispatch::write::progress_set_batch_total(cx, entries)?;
    let progress = cx.progress_handle();
    let encrypted = cx.password().is_some();
    let mut i = 0usize;
    while i < entries.len() {
        cx.check_cancel()?;
        let wave = next_wave(entries, i, encrypted, PARALLEL_COMPRESS_WAVE_BUDGET)?;

        if wave.is_empty() {
            cx.set_progress_member(i);
            crate::format::dispatch::write::add_batch_entry_sequential(cx, &entries[i])?;
            i += 1;
        } else {
            // The whole wave compresses concurrently; the shared tracker
            // turns each member's per-chunk events (and its completion,
            // reported inside `prepare_batch_wave`) into a monotonic
            // global stream, so the bar moves while the CPU-heavy pass
            // runs instead of freezing until every member is done.
            let threads = cx.effective_threads();
            let prepared = prepare_batch_wave(cx, &wave, progress.as_ref(), threads)?;
            cx.check_cancel()?;
            i += wave.len();
            for (idx, entry) in prepared {
                cx.check_cancel()?;
                cx.set_progress_member(idx);
                write_prepared_entry(cx, entry)?;
            }
        }
    }
    Ok(())
}

fn prepare_batch_wave<'a>(
    cx: &dyn WriteEngine,
    wave: &[(usize, BatchEntry<'a>, u64)],
    progress: Option<&ProgressHandle>,
    threads: usize,
) -> RarResult<Vec<(usize, PreparedEntry<'a>)>> {
    use rayon::prelude::*;

    // A raw-bytes member (`-si` / the binding's `bytes` entries) has no
    // filesystem metadata, so its only time is "now". On Windows the header
    // carries no mtime and the FILE_TIME extra record is the sole carrier
    // (exactly as the sequential `add_bytes_rar5` builds it); on Unix the
    // record is `None` and the header's 4-byte mtime carries it. Computing it
    // once per wave keeps `WriteEngine` out of the parallel closure.
    let bytes_mtime = unix_time_secs_u32(SystemTime::now());
    let bytes_time_extra = mtime_record(cx, bytes_mtime);

    let ctx = BatchPrepareCtx {
        password: cx.password(),
        kdf_strength: cx.kdf_strength(),
        meta: &cx.write_ctx().meta,
        dict_size_log: cx.write_ctx().compression.dict_size_log,
        dict_size_bytes: cx.write_ctx().compression.dict_size_bytes,
        force_v70: cx.write_ctx().compression.force_v70,
        filters: cx.write_ctx().compression.filters,
        threads,
        wave_len: wave.len(),
        cancel: cx.cancel_token(),
    };
    let results: Vec<RarResult<(usize, PreparedEntry<'a>)>> =
        crate::parallel::compression_pool_for(threads).install(|| {
            wave.par_iter()
                .map(|&(idx, entry, size)| {
                    let _guard = BatchWorkerGuard::new();
                    let prepared = match entry {
                        BatchEntry::Bytes { name, data, level } => prepare_data_entry(
                            &ctx,
                            name,
                            Cow::Borrowed(data),
                            level,
                            0o100644,
                            bytes_mtime,
                            bytes_time_extra.clone(),
                            None,
                            false,
                            idx,
                            progress,
                        ),
                        BatchEntry::File { path, name, level } => {
                            prepare_file_entry(&ctx, path, name, level, size, idx, progress)
                        }
                        BatchEntry::Directory { .. } => {
                            unreachable!("directories never enter a compression wave")
                        }
                    };
                    prepared.map(|p| {
                        if let Some(progress) = progress {
                            progress.report(idx, size, size);
                        }
                        (idx, p)
                    })
                })
                .collect()
        });

    // Indexed parallel collection preserves the original order, including
    // which member's error the serial writer sees first.
    results.into_iter().collect()
}

/// Hash, filter/compress (or STORE) and encrypt one in-memory member
/// without touching the archive stream. `file_origin` selects the exact
/// sequential encoding used by `add_file_rar5` (fresh encoder window
/// per chunk) instead of `add_bytes_rar5` (one shared window pass).
/// `member` and `progress` route per-chunk deltas into the shared tracker
/// so the parallel wave reports live progress.
#[allow(clippy::too_many_arguments)]
fn prepare_data_entry<'a>(
    ctx: &BatchPrepareCtx<'_>,
    name: &str,
    input: Cow<'a, [u8]>,
    level: u8,
    attrs: u64,
    mtime: u32,
    time_extra: Option<Vec<u8>>,
    owner_extra: Option<Vec<u8>>,
    file_origin: bool,
    member: usize,
    progress: Option<&ProgressHandle>,
) -> RarResult<PreparedEntry<'a>> {
    let data = input.as_ref();
    let method = level_to_method(level);
    let stored = method == COMP_METHOD_STORE || sample_is_incompressible(data, method);
    // STORE members reach the write-back with their payload already in memory
    // and are emitted in one call, so without a report from the hashing pass
    // the display would jump from 0% to 100%. Hash in chunks and report each
    // one; the digest is identical to `crc32fast::hash(data)`.
    let plain_crc = if stored {
        if let Some(progress) = progress {
            let total = data.len() as u64;
            let mut hasher = crc32fast::Hasher::new();
            let mut done = 0u64;
            for chunk in data.chunks(256 * 1024) {
                hasher.update(chunk);
                done += chunk.len() as u64;
                progress.report(member, done, total);
            }
            hasher.finalize()
        } else {
            crc32fast::hash(data)
        }
    } else {
        crc32fast::hash(data)
    };
    let plain_blake = if ctx.meta.blake2 {
        Some(crate::format::rar5::blake2sp::hash(data))
    } else {
        None
    };

    if stored {
        // Count the member's bytes so a folder of incompressible files
        // moves the bar during the (CPU-heavy) hashing pass instead of
        // freezing at ~0% until the terminal event slams it to 100%.
        // The write-back safety net in `write_prepared_entry` treats
        // this as a no-op (delta is already accounted).
        if let Some(progress) = progress {
            progress.report(member, data.len() as u64, data.len() as u64);
        }
        return prepared_from_payload(
            ctx,
            name,
            data.len(),
            attrs,
            mtime,
            time_extra,
            owner_extra,
            plain_crc,
            plain_blake,
            COMP_METHOD_STORE,
            0,
            None,
            input,
        );
    }

    let (dsl, dict_bytes) = dict_params_for(
        data.len(),
        ctx.dict_size_log,
        ctx.dict_size_bytes,
        method,
        ctx.force_v70,
        DICT_BASE_FLOOR,
    );
    // One encoder state per member: the sequential path keeps the LZ
    // window (tail + long-range history) within a member and resets
    // between members, so the batch archive stays byte-identical to
    // it while remaining parallel across members.
    let mut state = crate::codec::lzss_huff::EncoderState::default();
    let total = data.len() as u64;
    let cancel_token = ctx.cancel.as_ref();
    let cancel_ref = cancel_token.map(crate::hooks::CancelToken::as_atomic);
    let packed = if file_origin {
        // Mirror add_file's member encoding exactly for byte-identity:
        // the automatic delta (multimedia) filter runs first, then the
        // x86 (E8/E8E9) filter; each is kept only when it strictly beats
        // plain LZSS (the encoder compares against an unfiltered pack).
        // A filtered member is written standalone (non-solid); otherwise
        // the member is compressed in bounded chunks with one shared
        // encoder state across chunks.
        let variant = crate::version::ArchiveVersion::v50_or_v70(dict_bytes.is_some());
        match super::filter_policy::encode_with_filter_policy(
            data,
            method,
            dsl,
            variant,
            ctx.filters,
            ctx.threads,
            cancel_ref,
        )? {
            Some(filtered) if filtered.len() < data.len() => filtered,
            _ => {
                // Mid-size members run the same windowed MT encode as
                // add_file and the streaming path (byte-identical to
                // add_file's MT branch — both slice the whole buffer
                // with one shared encoder state); smaller ones or
                // solid chains keep the sequential chunk loop with
                // per-64 KiB progress.
                //
                // The gate is the wave's shape, not the member alone (see
                // [`member_mt_min_len`]): a wave that fills the pool with
                // members has no workers left to hand a member's slices
                // to, while a smaller wave — the common single-file
                // `rar a` — slices from one chunk, which is what makes
                // `-mt` do something for the 4-12 MiB band there.
                let mt_min = member_mt_min_len(ctx.threads, ctx.wave_len);
                if mt_min.is_some_and(|min| data.len() >= min) {
                    #[cfg(test)]
                    MEMBER_MT_USES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let progress = progress.cloned();
                    let mut cb = move |done: u64, _total: u64| {
                        if let Some(progress) = &progress {
                            progress.report(member, done, total);
                        }
                    };
                    crate::codec::lzss_huff::encode_chunked_mt_with_progress(
                        data,
                        crate::codec::lzss_huff::EncodeSpec {
                            method,
                            dict_size_log: dsl,
                            chunk_size: crate::codec::DEFAULT_CHUNK_SIZE,
                            is_final: true,
                            variant: crate::version::ArchiveVersion::v50_or_v70(
                                dict_bytes.is_some(),
                            ),
                            filter_records: &[],
                        },
                        &mut state,
                        ctx.threads,
                        Some(&mut cb),
                        cancel_ref,
                    )?
                } else {
                    let mut packed = Vec::new();
                    // Fine-grained progress: the sequential path feeds the
                    // encoder a per-64 KiB callback (`encode_chunked` reports
                    // every 0x10000 input bytes); the batch path used to only
                    // report after each whole 4 MiB chunk, so the bar stepped
                    // 64× more coarsely. Route a per-64 KiB callback into the
                    // chunk encoder and offset its chunk-relative reports by
                    // the member bytes already processed, so the shared
                    // tracker sees a smooth member-relative stream.
                    let processed_cell = std::cell::Cell::new(0u64);
                    let cell_ref = &processed_cell;
                    let mut cb = move |done: u64, _chunk_total: u64| {
                        if let Some(progress) = progress {
                            progress.report(member, cell_ref.get() + done, total);
                        }
                    };
                    for chunk in data.chunks(crate::codec::DEFAULT_CHUNK_SIZE) {
                        if ctx
                            .cancel
                            .as_ref()
                            .is_some_and(crate::hooks::CancelToken::is_cancelled)
                        {
                            return Err(RarError::Cancelled);
                        }
                        // Same finality rule as add_file's streaming loop:
                        // the last chunk is final even when it fills the
                        // whole 4 MiB slice (an exact-multiple member must
                        // still mark its closing block).
                        let is_final = processed_cell.get() + chunk.len() as u64 >= total;
                        let compressed = lzss_huff::encode_chunked(
                            chunk,
                            lzss_huff::EncodeOptions {
                                chunk_size: crate::codec::DEFAULT_CHUNK_SIZE,
                                state: Some(&mut state),
                                is_final,
                                variant: crate::version::ArchiveVersion::v50_or_v70(
                                    dict_bytes.is_some(),
                                ),
                                progress: Some(&mut cb),
                                ..lzss_huff::EncodeOptions::new(method, dsl)
                            },
                        )?;
                        packed.extend(compressed);
                        processed_cell.set(processed_cell.get() + chunk.len() as u64);
                        if packed.len() >= data.len() {
                            break;
                        }
                    }
                    packed
                }
            }
        }
    } else {
        // add_bytes path: no filter attempt, one shared window. Same MT
        // gate as the file path, wave shape included.
        let mt_min = member_mt_min_len(ctx.threads, ctx.wave_len);
        if mt_min.is_some_and(|min| data.len() >= min) {
            #[cfg(test)]
            MEMBER_MT_USES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let progress = progress.cloned();
            let mut cb = move |done: u64, _total: u64| {
                if let Some(progress) = &progress {
                    progress.report(member, done, total);
                }
            };
            crate::codec::lzss_huff::encode_chunked_mt_with_progress(
                data,
                crate::codec::lzss_huff::EncodeSpec {
                    method,
                    dict_size_log: dsl,
                    chunk_size: crate::codec::DEFAULT_CHUNK_SIZE,
                    is_final: true,
                    variant: crate::version::ArchiveVersion::v50_or_v70(dict_bytes.is_some()),
                    filter_records: &[],
                },
                &mut state,
                ctx.threads,
                Some(&mut cb),
                cancel_ref,
            )?
        } else {
            lzss_huff::encode_chunked(
                data,
                lzss_huff::EncodeOptions {
                    chunk_size: crate::codec::DEFAULT_CHUNK_SIZE,
                    state: Some(&mut state),
                    is_final: true,
                    variant: crate::version::ArchiveVersion::v50_or_v70(dict_bytes.is_some()),
                    ..lzss_huff::EncodeOptions::new(method, dsl)
                },
            )?
        }
    };

    let data_len = data.len();
    let (method, dsl, dict_bytes, payload) = if packed.len() >= data_len {
        drop(packed);
        (COMP_METHOD_STORE, 0, None, input)
    } else {
        drop(input);
        (method, dsl, dict_bytes, Cow::Owned(packed))
    };
    prepared_from_payload(
        ctx,
        name,
        data_len,
        attrs,
        mtime,
        time_extra,
        owner_extra,
        plain_crc,
        plain_blake,
        method,
        dsl,
        dict_bytes,
        payload,
    )
}

fn prepare_file_entry(
    ctx: &BatchPrepareCtx<'_>,
    path: &Path,
    arcname: Option<&str>,
    level: u8,
    file_size: u64,
    member: usize,
    progress: Option<&ProgressHandle>,
) -> RarResult<PreparedEntry<'static>> {
    let file = fs::File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(RarError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a file: {}", path.display()),
        )));
    }
    if meta.len() != file_size {
        return Err(RarError::invalid_state(
            "file changed size before compression",
        ));
    }
    let FileMetadata {
        attrs,
        mtime,
        time_extra,
        owner_extra,
    } = FileMetadata::capture(ctx.meta, &meta, path);

    let name = match arcname {
        Some(s) => s.to_string(),
        None => archive_name_from_path(path)?,
    };
    let name = name.replace('\\', "/");
    let name = name.trim_start_matches('/').to_string();

    let data = super::add::read_bounded(&file, file_size)?;
    prepare_data_entry(
        ctx,
        &name,
        Cow::Owned(data),
        level,
        attrs,
        mtime,
        time_extra,
        owner_extra,
        true,
        member,
        progress,
    )
}

/// Turn a plaintext payload (raw data or compressed stream) into a
/// [`PreparedEntry`], deriving the header checksum/extra records and
/// applying encryption exactly like the sequential `add*` paths.
#[allow(clippy::too_many_arguments)] // the prepare fields come from the batch entry
fn prepared_from_payload<'a>(
    ctx: &BatchPrepareCtx<'_>,
    name: &str,
    data_len: usize,
    attrs: u64,
    mtime: u32,
    time_extra: Option<Vec<u8>>,
    owner_extra: Option<Vec<u8>>,
    plain_crc: u32,
    plain_blake: Option<[u8; 32]>,
    method: u8,
    dict_size_log: u8,
    dict_size_bytes: Option<u64>,
    payload: Cow<'a, [u8]>,
) -> RarResult<PreparedEntry<'a>> {
    let (header_crc, extra_data, stored_hash, encr) =
        super::emit::payload_extra_and_crc(ctx.password, ctx.kdf_strength, plain_crc, plain_blake);
    let mut plan = MemberPlan {
        name: name.to_string(),
        unpacked_size: data_len as u64,
        file_crc: header_crc,
        method,
        dict_size_log,
        dict_size_bytes,
        extra_data,
        attrs,
        mtime,
        solid: false,
        stored_hash,
    };
    plan.push_extra(time_extra.as_deref(), owner_extra.as_deref());
    let payload = super::emit::encrypt_payload_with(encr.as_ref(), payload);
    Ok(PreparedEntry { plan, payload })
}

fn write_prepared_entry(cx: &mut dyn WriteEngine, entry: PreparedEntry<'_>) -> RarResult<()> {
    // Safety net: every member's bytes must enter the shared tracker
    // exactly once. Compression already reported most of them (LZSS per
    // 64 KiB, STORE/filtered at completion); this accounts any remaining
    // delta when the payload is written back to the archive stream, so a
    // member can never leave the bar short of the full total. It is a
    // no-op when the member already reported its full size.
    let member = cx.progress_member();
    let unpacked_size = entry.plan.unpacked_size;
    if let Some(progress) = cx.progress_handle() {
        progress.report(member, unpacked_size, unpacked_size);
    }
    super::emit::write_file_entry(cx, &entry.plan, &entry.payload)?;
    // The payload is on the archive stream now; only here is the member's
    // display line allowed to close with `OK`.
    if let Some(progress) = cx.progress_handle() {
        progress.complete(member, unpacked_size);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{BatchEntry, member_mt_min_len, next_wave};

    #[test]
    fn wave_charges_both_payloads_and_stops_at_disk_store() {
        let data = BatchEntry::Bytes {
            name: "in",
            data: &[1; 9],
            level: 1,
        };
        let store = BatchEntry::File {
            path: std::path::Path::new("not-opened"),
            name: None,
            level: 0,
        };
        let entries = [data, data, data, store, data];
        // Two plaintext members fit exactly. AES padding costs seven extra
        // bytes each, and a borrowed member exceeding the limit runs alone.
        for (encrypted, budget, count) in [
            (false, 36, 2),
            (true, 36, 1),
            (true, 50, 2),
            (false, 1, 1),
            (false, 256, 3),
        ] {
            let wave = next_wave(&entries, 0, encrypted, budget).unwrap();
            assert_eq!(wave.len(), count);
            assert!(
                wave.iter()
                    .enumerate()
                    .all(|(i, &(idx, _, size))| i == idx && size == 9)
            );
        }
        assert!(next_wave(&entries, 3, false, 256).unwrap().is_empty());
        assert_eq!(next_wave(&entries, 4, false, 256).unwrap()[0].0, 4);
    }

    /// The member-level MT gate is a routing decision ("did `-mt` do
    /// anything?"), and it was wrong twice: `add.rs` sliced from one chunk
    /// while the batch path the CLI actually uses kept a three-chunk floor,
    /// so a 4.88 MiB member ignored `--threads 8` entirely (measured: a source
    /// tree encoded identically at `--threads 1` and `8`).
    #[test]
    fn member_mt_gate_follows_the_wave_shape() {
        let chunk = crate::codec::DEFAULT_CHUNK_SIZE;
        // A solo member has the rest of the pool for its slices.
        assert_eq!(member_mt_min_len(8, 1), Some(chunk));
        assert_eq!(member_mt_min_len(8, 7), Some(chunk));
        // A wave that fills the pool leaves no workers to slice with.
        assert_eq!(member_mt_min_len(8, 8), Some(3 * chunk));
        assert_eq!(member_mt_min_len(8, 64), Some(3 * chunk));
        // One thread cannot slice at all.
        assert_eq!(member_mt_min_len(1, 1), None);
    }
}
