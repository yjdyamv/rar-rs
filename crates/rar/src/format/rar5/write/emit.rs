//! RAR5 member emission: block headers, volume splitting and the
//! encryption/hash extra-record assembly shared by the add and stream
//! paths.

use std::borrow::Cow;
use std::io::{Seek, SeekFrom};

use crate::crypto;
use crate::engine::EntryMetadata;
use crate::engine::MemberPlan;
use crate::engine::WriteEngine;
use crate::error::{RarError, RarResult};
use crate::format::rar5::{
    BLOCK_FLAG_DATA_CONTINUE_TO, BLOCK_FLAG_DATA_CONTINUES, FILE_FLAG_CRC32, FILE_FLAG_TIME_UNIX,
};
use crate::model::{DataChunk, FileHeader};

/// Whether member times are carried by a FILE_TIME extra record (WinRAR's
/// Windows form) rather than the 4-byte Unix mtime field. The in-place
/// replacement asks this so a rebuilt header keeps its mtime visible.
pub(crate) fn time_uses_windows_record() -> bool {
    crate::platform::file_time_is_windows()
}

/// Which half of a split chunk the per-chunk source closure is asked for.
/// The loop invokes it once in [SplitPhase::Crc] (before the block header is
/// emitted) and again in [SplitPhase::Write] (after it), so a phase-returning
/// `u64` is at once the chunk checksum or its on-disk `data_offset`.
/// A split BLAKE2sp member also needs the hash of the packed bytes of
/// each non-final fragment. Compute it during the CRC pass, or during
/// emission for deferred headers. The final hash is over the whole file.
pub(super) enum SplitPhase<'a> {
    Crc(Option<&'a mut [u8; 32]>),
    Write(Option<&'a mut [u8; 32]>),
    /// Deferred-header mode only: the chunk's final checksum, asked after
    /// [SplitPhase::Write] has streamed its bytes (the single-pass STORE path
    /// computes both the chunk CRC and, on the last chunk, the member hash
    /// while reading the source).
    DeferredCrc,
}

/// Bytes a volume must keep free once it holds `prefix_len` bytes: the
/// end-of-archive block, this volume's inline recovery record (0 without
/// `-rr`) and this volume's quick-open record (0 without `-qo`, single-volume
/// archives included).
///
/// A per-volume record protects the bytes written before it, so WinRAR keeps
/// it inside `volume_size` too — a volume carrying one holds slightly less
/// payload than a volume that does not.
///
/// `pending` is the member header the caller is about to emit — its plain
/// length and the packed data run it will hold in this volume: the quick-open
/// catalog reserves a pending entry when the volume earns a record,
/// even if the member's own run is too short to be cached.
pub(super) fn volume_tail_reserve(
    cx: &dyn WriteEngine,
    prefix_len: u64,
    pending: Option<(u64, u64)>,
) -> u64 {
    // The pending header joins the reservation whenever the volume earns its
    // record at all (the `record_wanted` gate inside the reserve), regardless of
    // this member's own run — WinRAR reserves it even when only the volume total
    // crossed the threshold.
    let pending_header = pending.map(|(len, _run)| len);
    let quick_open = cx.quick_open_volume_reserve(pending_header);
    // Header-encrypted sets keep the earlier geometry (their reserve has an
    // extra `-hp` term we have not measured); so does a caller with no volume
    // budget.
    let Some(volume_size) = cx
        .write_ctx()
        .output
        .volume_size
        .filter(|_| !cx.header_encryption())
    else {
        let recovery = cx.recovery_volume_reserve(prefix_len.saturating_add(quick_open));
        return cx.on_disk_header_len(8) + recovery + quick_open;
    };
    // WinRAR budgets a volume from one "term": the largest RR start prefix `u`
    // with `u + payload(u, pct) + 0x16 <= volume_size - 8`, then `term = u - 8`
    // (or `volume_size - 8` without `-rr`). Everything after the member data
    // therefore reserves `volume_size - term` bytes, plus this volume's
    // quick-open record and the fixed 8-byte slack WinRAR leaves after it.
    // Mirrors `Rar7.exe`'s `FUN_14007de58` / `FUN_140054100`; see PLAN.md.
    let term = cx.volume_term(volume_size);
    let quick_open = if quick_open > 0 { quick_open + 8 } else { 0 };
    quick_open + volume_size.saturating_sub(term)
}

/// Largest data budget that fits `remaining` volume bytes behind a
/// `hdr`-byte header once the tail reserve is accounted for.
///
/// `hdr + budget + reserve(prefix(budget))` grows with the budget, so the
/// feasible budgets form a prefix of `0..=remaining - hdr` and bisecting for
/// the largest one lands on the exact fill WinRAR uses (a plain
/// "shrink until it fits" walk would stop at the first feasible value and
/// leave the recovered bytes of a smaller reserve unused).
fn data_budget(
    cx: &dyn WriteEngine,
    used: u64,
    hdr: u64,
    remaining: u64,
    pending: Option<(u64, u64)>,
) -> u64 {
    // Plain headers use the volume-wide term, independent of the prefix.
    // In particular, a tiny streamed STORE needs no pair of binary searches.
    if !cx.header_encryption() && cx.write_ctx().output.volume_size.is_some() {
        let reserve = volume_tail_reserve(cx, used + hdr, pending);
        return remaining.saturating_sub(hdr + reserve);
    }
    let fits = |budget: u64| {
        hdr + budget + volume_tail_reserve(cx, used + hdr + budget, pending) <= remaining
    };
    let mut lo = 0u64;
    let mut hi = remaining.saturating_sub(hdr);
    if fits(hi) {
        return hi;
    }
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if fits(mid) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo
}

/// Write a file entry, splitting across volumes if needed.
pub(crate) fn write_file_entry(
    cx: &mut dyn WriteEngine,
    plan: &MemberPlan,
    packed_data: &[u8],
) -> RarResult<()> {
    let file_crc = plan.file_crc;
    let has_time_record = file_time_record(&plan.extra_data).is_some();
    let (mtime, file_flags) = super::add::meta::rar5_time_fields(
        cx,
        plan.mtime,
        FILE_FLAG_TIME_UNIX | FILE_FLAG_CRC32,
        has_time_record,
    );
    let fh_base = plan.file_header(packed_data.len() as u64, mtime, file_flags);

    if cx.write_ctx().output.volume_size.is_none() {
        // Single-volume
        let hdr_bytes = fh_base.to_bytes();
        // The record this volume may need depends on the run it holds, so
        // settle the automatic rule before anything is written.
        cx.mark_quick_open_data(packed_data.len() as u64);
        cx.record_quick_open_entry(&hdr_bytes, packed_data.len() as u64)?;
        cx.write_block_header(&hdr_bytes)?;
        let stream = cx.stream_mut()?;
        stream.write_all(packed_data)?;
        let data_offset = stream.stream_position()? - packed_data.len() as u64;
        let chunk = DataChunk {
            volume_index: 0,
            data_offset,
            packed_size: packed_data.len() as u64,
            crc32_val: fh_base.crc32_val,
            is_final: true,
            extra_data: plan.extra_data.clone(),
        };
        cx.push_entry(EntryMetadata {
            header: FileHeader {
                data_offset,
                ..fh_base
            },
            chunks: vec![chunk],
            damaged: false,
            leading_chunk_missing: false,
        });
        return Ok(());
    }

    // Multi-volume splitting
    let volume_size = cx.write_ctx().output.volume_size.unwrap();
    let total_packed = packed_data.len() as u64;

    // Check if it fits in current volume
    let hdr_bytes = fh_base.to_bytes();
    let hdr_on_disk = cx.on_disk_header_len(hdr_bytes.len() as u64);
    let used = cx.bytes_written();
    let remaining = volume_size.saturating_sub(used);
    // A member fits (or its first chunk is) at most what the volume has left,
    // so that is the data run this volume may end up holding: settle the
    // automatic quick-open rule on it before the reserve is computed, or the
    // record it earns would never be budgeted.
    let run = total_packed.min(remaining);
    cx.mark_quick_open_data(run);
    // The recovery record protects this member too, so the tail reserve is
    // sized from the prefix the member would leave behind. The member's own
    // entry counts against the reserve iff its *total* packed run is cached.
    let total_needed = hdr_on_disk
        + total_packed
        + volume_tail_reserve(
            cx,
            used + hdr_on_disk + total_packed,
            Some((hdr_bytes.len() as u64, total_packed)),
        );

    if total_needed <= remaining {
        // Fits entirely
        cx.record_quick_open_entry(&hdr_bytes, total_packed)?;
        cx.write_block_header(&hdr_bytes)?;
        let stream = cx.stream_mut()?;
        stream.write_all(packed_data)?;
        let data_offset = stream.stream_position()? - total_packed;
        cx.add_bytes_written(hdr_on_disk + total_packed);
        let chunk = DataChunk {
            volume_index: cx.current_volume_index(),
            data_offset,
            packed_size: total_packed,
            crc32_val: fh_base.crc32_val,
            is_final: true,
            extra_data: plan.extra_data.clone(),
        };
        cx.push_entry(EntryMetadata {
            header: FileHeader {
                data_offset,
                ..fh_base
            },
            chunks: vec![chunk],
            damaged: false,
            leading_chunk_missing: false,
        });
        return Ok(());
    }

    // Need to split across volumes.
    write_split_member(
        cx,
        total_packed,
        plan,
        volume_size,
        fh_base,
        false,
        |this, _plan, phase, offset, chunk_size, is_last| match phase {
            SplitPhase::Crc(hash) => {
                if is_last {
                    Ok(file_crc as u64)
                } else {
                    let chunk_packed =
                        &packed_data[offset as usize..(offset + chunk_size) as usize];
                    if let Some(hash) = hash {
                        *hash = crate::format::rar5::blake2sp::hash(chunk_packed);
                    }
                    Ok(crc32fast::hash(chunk_packed) as u64)
                }
            }
            SplitPhase::Write(_) => {
                let chunk_packed = &packed_data[offset as usize..(offset + chunk_size) as usize];
                let stream = this.stream_mut()?;
                stream.write_all(chunk_packed)?;
                let data_offset = stream.stream_position()? - chunk_size;
                Ok(data_offset)
            }
            SplitPhase::DeferredCrc => unreachable!("in-memory split has known CRCs"),
        },
    )
}

/// Drive the shared multi-volume split loop for a member whose packed
/// payload must cross volume boundaries. The budget arithmetic, per-chunk
/// header estimation, `chunk_extra` selection, volume transitions and the
/// collected chunk bookkeeping live here once. Only the source-specific
/// step is delegated: `phase` is invoked once with [SplitPhase::Crc] to
/// compute the chunk's checksum (a probe pass for streamed payloads, a
/// slice hash for in-memory data) before the block header is emitted, and
/// again with [SplitPhase::Write] to write the chunk's bytes after the
/// header and return its `data_offset` — preserving the on-disk
/// header-then-data ordering.
#[allow(clippy::too_many_arguments)]
pub(super) fn write_split_member(
    cx: &mut dyn WriteEngine,
    total_packed: u64,
    plan: &MemberPlan,
    volume_size: u64,
    fh_base: FileHeader,
    late_crc: bool,
    mut phase: impl FnMut(
        &mut dyn WriteEngine,
        &mut MemberPlan,
        SplitPhase<'_>,
        u64,
        u64,
        bool,
    ) -> RarResult<u64>,
) -> RarResult<()> {
    let mut plan = plan.clone();
    let fh_mtime = fh_base.mtime;
    let fh_file_flags = fh_base.file_flags;
    // BLAKE2sp replaces CRC32 even when split. A retained hash-only
    // member has no original CRC; writing zero would invent one.
    let include_crc = fh_base.crc32_val.is_some();
    let mut volume_size = volume_size;
    let mut offset = 0u64;
    let mut chunks = Vec::new();
    let mut is_first = true;
    // Set when the previous iteration rolled to a new volume without
    // emitting anything: a second empty start means the volume size
    // cannot fit a header, so rolling can never make progress.
    let mut rolled = false;

    // A zero-length member (an empty file written through the streaming
    // path, or a member whose payload exactly filled the previous
    // volume) has no data to split, but it still needs its file header
    // on disk. Emit it as a single empty chunk in the current volume,
    // rolling to a fresh one when the header plus the volume tail does not
    // fit.
    if total_packed == 0 {
        let hdr_bytes = fh_base.to_bytes();
        let hdr_size = cx.on_disk_header_len(hdr_bytes.len() as u64);
        let pending = Some((hdr_bytes.len() as u64, 0));
        let used = cx.bytes_written();
        let remaining = volume_size.saturating_sub(used);
        if remaining < hdr_size + volume_tail_reserve(cx, used + hdr_size, pending) {
            cx.start_next_volume()?;
            volume_size = cx.write_ctx().output.volume_size.unwrap_or(volume_size);
            let used = cx.bytes_written();
            let remaining = volume_size.saturating_sub(used);
            if remaining < hdr_size + volume_tail_reserve(cx, used + hdr_size, pending) {
                return Err(RarError::invalid_option(format!(
                    "volume size {volume_size} is too small for a member header ({hdr_size} bytes) plus the end block"
                )));
            }
        }
        if late_crc {
            // Same backfill as a data chunk: a placeholder header reserves the
            // exact on-disk slot, the source finalizes the empty-file hash, and
            // the final header overwrites the placeholder before the volume is
            // finished or cached in quick-open.
            let header_start = cx.stream_mut()?.stream_position()?;
            cx.write_block_header(&hdr_bytes)?;
            let _ = phase(cx, &mut plan, SplitPhase::DeferredCrc, 0, 0, true)?;
            let final_fh = plan.file_header(0, fh_mtime, fh_file_flags);
            let final_hdr = final_fh.to_bytes();
            if final_hdr.len() != hdr_bytes.len() {
                return Err(RarError::format(
                    "internal error: deferred member header changed length",
                ));
            }
            let end = cx.stream_mut()?.stream_position()?;
            cx.stream_mut()?.seek(SeekFrom::Start(header_start))?;
            cx.record_quick_open_entry(&final_hdr, 0)?;
            cx.write_block_header(&final_hdr)?;
            cx.stream_mut()?.seek(SeekFrom::Start(end))?;
            let data_offset = end;
            let volume_index = cx.current_volume_index();
            cx.add_bytes_written(hdr_size);
            let mut header = final_fh;
            header.data_offset = data_offset;
            cx.push_entry(EntryMetadata {
                header,
                chunks: vec![DataChunk {
                    volume_index,
                    data_offset,
                    packed_size: 0,
                    crc32_val: include_crc.then_some(plan.file_crc),
                    is_final: true,
                    extra_data: plan.extra_data.clone(),
                }],
                damaged: false,
                leading_chunk_missing: false,
            });
            return Ok(());
        }
        cx.record_quick_open_entry(&hdr_bytes, 0)?;
        cx.write_block_header(&hdr_bytes)?;
        let data_offset = cx.stream_mut()?.stream_position()?;
        let volume_index = cx.current_volume_index();
        cx.add_bytes_written(hdr_size);
        cx.push_entry(EntryMetadata {
            header: FileHeader {
                data_offset,
                ..fh_base
            },
            chunks: vec![DataChunk {
                volume_index,
                data_offset,
                packed_size: 0,
                crc32_val: include_crc.then_some(plan.file_crc),
                is_final: true,
                extra_data: plan.extra_data.clone(),
            }],
            damaged: false,
            leading_chunk_missing: false,
        });
        return Ok(());
    }

    // Encrypted members: every chunk header carries the encryption
    // extra record (WinRAR repeats it on every volume). Non-final chunks
    // verify the ciphertext fragment with an unkeyed CRC or BLAKE2sp,
    // so their record clears the hash-key MAC bit;
    // only the last chunk carries the MAC'd whole-member checksums.
    let encr_params = if cx.password().is_some() {
        crypto::parse_encryption_extra(&plan.extra_data)?
    } else {
        None
    };
    // WinRAR repeats the FILE_TIME record on every chunk so each
    // volume's own header is self-describing (middle volumes show the
    // member's nanoseconds); the other records stay on the first and
    // final chunks (the encryption record is per chunk by design).
    let file_time = file_time_record(&plan.extra_data);
    let has_time_record = file_time.is_some();
    let chunk_extra =
        |plan: &MemberPlan, is_last: bool, is_first: bool, hash: Option<[u8; 32]>| -> Vec<u8> {
            if is_last {
                return plan.extra_data.clone();
            }
            let mut extra = if let Some(ref p) = encr_params {
                let mut np = p.clone();
                np.flags &= !0x02;
                np.to_extra_bytes()
            } else {
                Vec::new()
            };
            if let Some(hash) = hash {
                extra.extend(crate::format::rar5::headers::hash_extra_record(hash));
            }
            if is_first {
                extra.extend(crate::format::rar5::headers::retain_extra_records(
                    &plan.extra_data,
                    &[
                        crate::format::rar5::EXTRA_FILE_ENCRYPTION,
                        crate::format::rar5::EXTRA_FILE_HASH,
                    ],
                ));
            } else if let Some(time) = &file_time {
                extra.extend_from_slice(time);
            }
            extra
        };

    while offset < total_packed {
        cx.check_cancel()?;
        let remaining_vol = volume_size.saturating_sub(cx.bytes_written());

        let mut block_flags: u64 = 0;
        if !is_first {
            block_flags |= BLOCK_FLAG_DATA_CONTINUES;
        }

        // The final chunk's extra area can be larger (OWNER records or
        // the full encryption record), so a chunk sized by the mid estimate
        // alone can turn out to be the last one and overflow the volume
        // by the extra-record delta. Budget against both.
        let (chunk_mtime, chunk_flags) = super::add::meta::rar5_time_fields(
            cx,
            plan.mtime,
            FILE_FLAG_TIME_UNIX | FILE_FLAG_CRC32,
            has_time_record,
        );
        let chunk_fh = FileHeader {
            name: plan.name.to_string(),
            unpacked_size: plan.unpacked_size,
            packed_size: remaining_vol.max(1),
            attributes: plan.attrs,
            mtime: chunk_mtime,
            crc32_val: include_crc.then_some(0),
            comp_method: plan.method,
            comp_solid: plan.solid,
            comp_dict_size: plan.dict_size_log,
            dict_size_bytes: plan.dict_size_bytes,
            host_os: crate::platform::host_os(),
            flags: block_flags | BLOCK_FLAG_DATA_CONTINUE_TO,
            file_flags: chunk_flags,
            extra_data: chunk_extra(&plan, false, is_first, plan.stored_hash),
            ..Default::default()
        };
        let hdr_size = cx.on_disk_header_len(chunk_fh.to_bytes().len() as u64);
        // The final header carries the full extra area; its other fields
        // are no longer than the estimate's (`packed_size` is at most
        // `remaining_vol`, the continue-to flag is cleared), so this
        // length bounds the header actually written for a final chunk.
        let last_hdr_plain = FileHeader {
            extra_data: plan.extra_data.clone(),
            ..chunk_fh
        }
        .to_bytes();
        let last_hdr_size = cx.on_disk_header_len(last_hdr_plain.len() as u64);

        // The recovery record protects this chunk, so both budgets are
        // settled against the tail reserve the chunk's own prefix implies.
        // That reserve also holds the quick-open record of this volume, whose
        // catalog lists every header written here — this chunk's included.
        let used = cx.bytes_written();
        let remaining_member = total_packed - offset;
        // The chunk this volume takes is at most what is left of it, which is
        // the run the automatic quick-open rule keys on.
        let run = remaining_member.min(remaining_vol);
        cx.mark_quick_open_data(run);
        let pending = Some((last_hdr_plain.len() as u64, total_packed));
        let bytes_for_data = data_budget(cx, used, hdr_size, remaining_vol, pending);
        let bytes_for_last = if last_hdr_size == hdr_size {
            bytes_for_data
        } else {
            data_budget(cx, used, last_hdr_size, remaining_vol, pending)
        };

        // Middle chunks keep the mid estimate's budget; a chunk that
        // would swallow the member tail only does so when it also fits
        // with the final header, otherwise it stops at `bytes_for_last`
        // (rolling the volume when that budget is zero) and leaves the
        // tail for the next volume.
        let chunk_size = if remaining_member <= bytes_for_last {
            remaining_member
        } else if remaining_member <= bytes_for_data {
            bytes_for_last
        } else {
            bytes_for_data
        };
        if chunk_size == 0 {
            if rolled {
                return Err(RarError::invalid_option(format!(
                    "volume size {volume_size} is too small for a member header ({hdr_size} bytes) plus the end block"
                )));
            }
            // Roll to a fresh volume without marking the member started:
            // no header was emitted yet, so the first chunk written on
            // the next volume is still the member's first and must not
            // carry `BLOCK_FLAG_DATA_CONTINUES`.
            cx.start_next_volume()?;
            volume_size = cx.write_ctx().output.volume_size.unwrap_or(volume_size);
            rolled = true;
            continue;
        }
        rolled = false;

        let is_last = offset + chunk_size >= total_packed;

        if is_last {
            block_flags &= !BLOCK_FLAG_DATA_CONTINUE_TO;
        } else {
            block_flags |= BLOCK_FLAG_DATA_CONTINUE_TO;
        }

        let (final_mtime, final_flags) = super::add::meta::rar5_time_fields(
            cx,
            plan.mtime,
            FILE_FLAG_TIME_UNIX | FILE_FLAG_CRC32,
            has_time_record,
        );
        let mut fragment_hash = if is_last { None } else { plan.stored_hash };
        let final_header = |plan: &MemberPlan, chunk_crc: u32, hash| FileHeader {
            name: plan.name.to_string(),
            unpacked_size: plan.unpacked_size,
            packed_size: chunk_size,
            attributes: plan.attrs,
            mtime: final_mtime,
            crc32_val: include_crc.then_some(chunk_crc),
            comp_method: plan.method,
            comp_solid: plan.solid,
            comp_dict_size: plan.dict_size_log,
            dict_size_bytes: plan.dict_size_bytes,
            host_os: crate::platform::host_os(),
            flags: block_flags,
            file_flags: final_flags,
            extra_data: chunk_extra(plan, is_last, is_first, hash),
            ..Default::default()
        };
        if late_crc {
            // Reserve the header slot first: its plaintext length is fixed
            // (CRC fields are fixed-width and the placeholder carries the same
            // hash-record shape), so the source can stream the chunk before its
            // checksum exists and this header is overwritten afterwards — with
            // the same length, re-encrypted under `-hp` when headers are sealed.
            let placeholder_hdr = final_header(&plan, 0, fragment_hash).to_bytes();
            let header_start = cx.stream_mut()?.stream_position()?;
            cx.write_block_header(&placeholder_hdr)?;
            let data_offset = phase(
                cx,
                &mut plan,
                SplitPhase::Write(fragment_hash.as_mut()),
                offset,
                chunk_size,
                is_last,
            )?;
            let chunk_crc = phase(
                cx,
                &mut plan,
                SplitPhase::DeferredCrc,
                offset,
                chunk_size,
                is_last,
            )? as u32;
            let header = final_header(&plan, chunk_crc, fragment_hash);
            let final_hdr = header.to_bytes();
            if final_hdr.len() != placeholder_hdr.len() {
                return Err(RarError::format(
                    "internal error: deferred member header changed length",
                ));
            }
            let final_hdr_disk = cx.on_disk_header_len(final_hdr.len() as u64);
            let end = cx.stream_mut()?.stream_position()?;
            cx.stream_mut()?.seek(SeekFrom::Start(header_start))?;
            cx.record_quick_open_entry(&final_hdr, chunk_size)?;
            cx.write_block_header(&final_hdr)?;
            cx.stream_mut()?.seek(SeekFrom::Start(end))?;
            cx.add_bytes_written(final_hdr_disk + chunk_size);
            chunks.push(DataChunk {
                volume_index: cx.current_volume_index(),
                data_offset,
                packed_size: chunk_size,
                crc32_val: header.crc32_val,
                is_final: is_last,
                extra_data: header.extra_data,
            });
        } else {
            let chunk_crc = phase(
                cx,
                &mut plan,
                SplitPhase::Crc(fragment_hash.as_mut()),
                offset,
                chunk_size,
                is_last,
            )? as u32;
            let header = final_header(&plan, chunk_crc, fragment_hash);
            let final_hdr = header.to_bytes();
            let final_hdr_disk = cx.on_disk_header_len(final_hdr.len() as u64);
            // Cache this volume's copy of the header only when the chunk it holds
            // here exceeds the threshold — a member whose *total* run is large but
            // whose slice in this volume is small is not cached here.
            cx.record_quick_open_entry(&final_hdr, chunk_size)?;
            cx.write_block_header(&final_hdr)?;
            let data_offset = phase(
                cx,
                &mut plan,
                SplitPhase::Write(None),
                offset,
                chunk_size,
                is_last,
            )?;
            cx.add_bytes_written(final_hdr_disk + chunk_size);

            chunks.push(DataChunk {
                volume_index: cx.current_volume_index(),
                data_offset,
                packed_size: chunk_size,
                crc32_val: header.crc32_val,
                is_final: is_last,
                extra_data: header.extra_data,
            });
        }

        offset += chunk_size;
        is_first = false;

        if !is_last {
            cx.start_next_volume()?;
            volume_size = cx.write_ctx().output.volume_size.unwrap_or(volume_size);
        }
    }

    // The header's `data_offset` mirrors the first chunk's on-disk
    // offset, like the single-volume and fits-entirely paths.
    let data_offset = chunks.first().map_or(0, |chunk| chunk.data_offset);
    let header = if late_crc {
        let mut header = plan.file_header(total_packed, fh_mtime, fh_file_flags);
        header.packed_size = total_packed;
        header.data_offset = data_offset;
        header
    } else {
        FileHeader {
            packed_size: total_packed,
            data_offset,
            ..fh_base
        }
    };
    cx.push_entry(EntryMetadata {
        header,
        chunks,
        damaged: false,
        leading_chunk_missing: false,
    });

    Ok(())
}

/// Build the header CRC, extra-area records (encryption + BLAKE2sp)
/// and stored hash value for a member, plus the per-member encryption
/// session reused for the payload (one KDF/salt per member). WinRAR's
/// member records carry only the password-check flag, so the stored
/// CRC/hash stay plaintext unless the caller asks for the MAC flag.
#[allow(clippy::type_complexity)]
pub(crate) fn payload_extra_and_crc(
    password: Option<&str>,
    kdf_strength: u8,
    plain_crc: u32,
    plain_blake: Option<[u8; 32]>,
) -> (
    u32,
    Vec<u8>,
    Option<[u8; 32]>,
    Option<crypto::MemberEncryption>,
) {
    let session =
        password.map(|password| crypto::MemberEncryption::generate(password, kdf_strength));
    let (header_crc, extra, stored_hash) =
        payload_extra_and_crc_for_session(session.as_ref(), plain_crc, plain_blake);
    (header_crc, extra, stored_hash, session)
}

/// The header CRC, extra records and stored hash for a member whose
/// encryption session is already fixed. The single-pass STORE writer builds
/// its placeholder header from the same session before the payload has been
/// hashed, then finalizes it with this function once the stream ends.
pub(crate) fn payload_extra_and_crc_for_session(
    session: Option<&crypto::MemberEncryption>,
    plain_crc: u32,
    plain_blake: Option<[u8; 32]>,
) -> (u32, Vec<u8>, Option<[u8; 32]>) {
    if let Some(session) = session {
        let mac = session.uses_hash_mac();
        let header_crc = if mac {
            session.mac_crc32(plain_crc)
        } else {
            plain_crc
        };
        let stored_hash = plain_blake.map(|h| if mac { session.mac_hash32(h) } else { h });
        let mut extra = session.extra_bytes();
        if let Some(h) = stored_hash {
            extra.extend(crate::format::rar5::headers::hash_extra_record(h));
        }
        (header_crc, extra, stored_hash)
    } else {
        let mut extra = Vec::new();
        if let Some(h) = plain_blake {
            extra.extend(crate::format::rar5::headers::hash_extra_record(h));
        }
        (plain_crc, extra, plain_blake)
    }
}

/// Encrypt a member payload with the session returned by
/// [`payload_extra_and_crc`]. Plain members keep their original storage,
/// whether a borrowed input slice or an owned compression result.
pub(crate) fn encrypt_payload_with<'a>(
    session: Option<&crypto::MemberEncryption>,
    plaintext: impl Into<Cow<'a, [u8]>>,
) -> Cow<'a, [u8]> {
    let plaintext = plaintext.into();
    match session {
        Some(session) => Cow::Owned(session.encrypt(&plaintext)),
        None => plaintext,
    }
}

/// The FILE_TIME (0x03) record from a RAR5 extra area, if present.
pub(super) fn file_time_record(extra: &[u8]) -> Option<Vec<u8>> {
    crate::format::rar5::headers::extra_records(extra)
        .find(|record| record.record_type == crate::format::rar5::EXTRA_FILE_TIME)
        .map(|record| record.raw.to_vec())
}
