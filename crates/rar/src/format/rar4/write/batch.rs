//! RAR4 parallel batch compression (feature `parallel`): independent non-solid
//! members are compressed on the pool, then emitted in archive order on the
//! writing thread.
//!
//! Byte-identical to the sequential path by construction: each member is
//! compressed against a fresh engine, exactly like `add_file_rar4`'s non-solid
//! members, and the header/entry/progress half is the same
//! [`super::member::emit_rar4_member`] the sequential path calls.

use std::fs::{self, File};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use super::encode::{best_rar29_member, encode_legacy_codec_member};
use super::member::Rar4PreparedMember;
use crate::engine::{BatchEntry, Engine};
use crate::error::{RarError, RarResult};
use crate::parallel::{PARALLEL_COMPRESS_MAX_MEMBER, PARALLEL_COMPRESS_WAVE_BUDGET};
use crate::version::LegacyCodec;
/// Compress one RAR4 file member (non-solid, independent engine state)
/// without touching the archive stream: read + CRC + the smallest of
/// LZ / PPMd (m4+) / auto-filter candidates / STORE. Runs on the pool;
/// emission happens later on the writing thread.
#[allow(clippy::too_many_arguments)] // one member's compression descriptor
pub(crate) fn prepare_rar4_file_member(
    path: &Path,
    name: &str,
    level: u8,
    codec: LegacyCodec,
    filters: crate::options::FilterOptions,
    max_distance: usize,
    save_ctime: bool,
    save_atime: bool,
    precision_seconds: bool,
    ignore_attributes: bool,
    // Archive-local worker bound for this member's codec (`0` = process
    // default).
    threads: usize,
) -> RarResult<Rar4PreparedMember> {
    let meta = fs::metadata(path)?;
    let file_size = meta.len();
    let mtime = meta
        .modified()
        .unwrap_or(SystemTime::now())
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as u32;
    let mtime_ns = if precision_seconds {
        0
    } else {
        meta.modified()
            .unwrap_or(SystemTime::now())
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos()
    };
    let attr = crate::platform::rar4_file_attributes(&meta, ignore_attributes);
    let (ctime, atime) = crate::format::rar4::write::member_extra_times(
        save_ctime,
        save_atime,
        precision_seconds,
        &meta,
        path,
    );
    let mut reader = File::open(path)?;
    let mut data = Vec::with_capacity(file_size as usize);
    std::io::Read::read_to_end(&mut reader, &mut data)?;
    let file_crc = crate::crc32::crc32(&data);

    let (packed, method) =
        if crate::format::shared::write_ops::whole_member_is_incompressible(&data, level) {
            (data, crate::format::rar4::RAR4_METHOD_STORE)
        } else if (1..=5).contains(&level) && codec != LegacyCodec::Rar29 {
            let packed = encode_legacy_codec_member(&data, level, codec, threads)?;
            if packed.len() < data.len() {
                (packed, crate::format::rar4::RAR4_METHOD_STORE + level)
            } else {
                (data, crate::format::rar4::RAR4_METHOD_STORE)
            }
        } else if (1..=5).contains(&level) {
            match best_rar29_member(&data, level, filters, max_distance, threads)? {
                Some(best) => best,
                None => (data, crate::format::rar4::RAR4_METHOD_STORE),
            }
        } else {
            (data, crate::format::rar4::RAR4_METHOD_STORE)
        };
    Ok(Rar4PreparedMember {
        name: name.to_string(),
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
        // A wave only ever holds independent non-solid file members, so
        // there is no solid run to continue, no queued comment and no
        // directory entry to describe.
        solid_continuation: false,
        comment: None,
        is_dir: false,
    })
}

/// Parallel RAR4 batch: waves of independent non-solid file members are
/// compressed on the pool and emitted in archive order (byte-identical
/// to the sequential path). Solid runs, directories and oversized
/// members fall back to the sequential path at their original position.
pub(crate) fn add_batch_parallel_rar4(
    cx: &mut dyn Engine,
    entries: &[BatchEntry<'_>],
) -> RarResult<()> {
    use rayon::prelude::*;
    crate::format::shared::write_ops::progress_set_batch_total(cx, entries)?;
    let mut i = 0usize;
    while i < entries.len() {
        cx.check_cancel()?;
        let mut wave: Vec<(usize, BatchEntry<'_>)> = Vec::new();
        let mut wave_bytes = 0u64;
        while i < entries.len() {
            let size = match entries[i] {
                BatchEntry::File { path, .. } => fs::metadata(path)
                    .ok()
                    .filter(|m| m.len() <= PARALLEL_COMPRESS_MAX_MEMBER)
                    .map(|m| m.len()),
                _ => None,
            };
            let Some(size) = size else { break };
            if wave_bytes + size > PARALLEL_COMPRESS_WAVE_BUDGET && !wave.is_empty() {
                break;
            }
            wave_bytes += size;
            wave.push((i, entries[i]));
            i += 1;
        }
        if !wave.is_empty() {
            let threads = cx.effective_threads();
            let pool = crate::parallel::compression_pool_for(threads);
            let unp_ver = cx.write_ctx().solid.rar4_unp_ver;
            let codec = LegacyCodec::from_unp_ver(unp_ver).ok_or_else(|| {
                RarError::unsupported(format!(
                    "RAR4 write dispatch: unp_ver {unp_ver} has no encoder"
                ))
            })?;
            let filters = cx.write_ctx().compression.filters;
            // The batch window is archive-wide (already capped by `-md`), so the
            // same bound applies to every member.
            let max_distance = 0x1_0000usize << cx.write_ctx().solid.rar4_dict_bits.unwrap_or(6);
            let save_ctime = cx.write_ctx().meta.ctime;
            let save_atime = cx.write_ctx().meta.atime;
            let precision_seconds = cx.write_ctx().meta.time_precision_seconds;
            let ignore_attributes = cx.write_ctx().meta.ignore_attributes;
            let prepared: Vec<RarResult<(usize, Rar4PreparedMember)>> = pool.install(|| {
                wave.par_iter()
                    .map(|&(idx, entry)| {
                        let BatchEntry::File { path, name, level } = entry else {
                            unreachable!("wave holds only file members")
                        };
                        let name = match name {
                            Some(name) => name.to_string(),
                            None => path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned(),
                        };
                        prepare_rar4_file_member(
                            path,
                            &name,
                            level,
                            codec,
                            filters,
                            max_distance,
                            save_ctime,
                            save_atime,
                            precision_seconds,
                            ignore_attributes,
                            threads,
                        )
                        .map(|p| (idx, p))
                    })
                    .collect()
            });
            cx.check_cancel()?;
            let mut ordered = Vec::with_capacity(prepared.len());
            for result in prepared {
                ordered.push(result?);
            }
            ordered.sort_by_key(|(idx, _)| *idx);
            for (idx, member) in ordered {
                cx.set_progress_member(idx);
                super::member::emit_rar4_member(cx, member)?;
            }
        }
        if i < entries.len() {
            cx.set_progress_member(i);
            crate::format::shared::write_ops::add_batch_entry_sequential(cx, &entries[i])?;
            i += 1;
        }
    }
    Ok(())
}
