//! RAR4 member compression and encryption: the per-generation codec dispatch
//! (RAR 3.x/4.x LZSS + auto VM filters + PPMd, RAR 2.x, RAR 1.5), the level
//! ladders ported from the reference writers, the solid-chain encoder reuse
//! and the `-p` cipher dispatch.
//!
//! The level ladders and encoder option tuning follow the `rars` project
//! (Apache-2.0) `rar15_40/write.rs`; see NOTICE and THIRD_PARTY_LICENSES.md.

use crate::codec::legacy::rar29::encoder::Rar29FilterKind;
use crate::engine::WriteEngine;
use crate::error::{RarError, RarResult};
use crate::version::LegacyCodec;
/// Encode one RAR4 member payload, dispatching on the archive's legacy
/// member version (`rar4_unp_ver`). RAR29 (the default) keeps the full
/// engine set — LZSS with auto VM filters and a PPMd trial on m4/m5.
/// RAR 1.5/2.x members (`v15`/`v20`) mirror the `rars` legacy writers'
/// level ladders, and STORE wins unless a solid chain requires the
/// compressed stream or the codec shrinks the data. Solid archives reuse
/// the legacy encoder across members so its adaptive tables (and the
/// RAR 2.x window) carry over — historical WinRAR produced solid
/// RAR 1.5/2.x archives this way too.
///
/// The reader skips STORE members (their bytes never reach the
/// decoder), so the persistent encoder must not advance for a member
/// that falls back to STORE. The trial encode runs on a clone; only a
/// member that actually packs (and is therefore decoded) commits the
/// advanced state.
pub(super) fn encode_rar4_member(
    cx: &mut dyn WriteEngine,
    data: &[u8],
    level: u8,
    keep_compressed: bool,
) -> RarResult<(Vec<u8>, u8)> {
    let Some(codec) = LegacyCodec::from_unp_ver(cx.write_ctx().solid.rar4_unp_ver) else {
        return Err(RarError::unsupported(format!(
            "RAR4 write dispatch: unp_ver {} has no encoder",
            cx.write_ctx().solid.rar4_unp_ver
        )));
    };
    if codec == LegacyCodec::Rar29 {
        return encode_rar29_member(cx, data, level);
    }
    if !(1..=5).contains(&level) {
        return Ok((data.to_vec(), crate::format::rar4::RAR4_METHOD_STORE));
    }
    let method = crate::format::rar4::RAR4_METHOD_STORE + level;
    let packed = if cx.write_ctx().solid.mode {
        use crate::engine::LegacySolidEncoder;
        let mut trial = match cx.write_ctx().solid.legacy_encoder.as_ref() {
            Some(LegacySolidEncoder::Rar15(encoder)) => {
                LegacySolidEncoder::Rar15(Box::new(encoder.clone_for_trial()))
            }
            Some(LegacySolidEncoder::Rar20(encoder)) => LegacySolidEncoder::Rar20(encoder.clone()),
            None => build_legacy_solid_encoder(codec, level, cx.effective_threads())?,
        };
        let packed = match &mut trial {
            LegacySolidEncoder::Rar15(encoder) => encoder.encode_member(data)?,
            LegacySolidEncoder::Rar20(encoder) => encoder.encode_member(data)?,
        };
        if keep_compressed || packed.len() < data.len() {
            cx.write_ctx_mut().solid.legacy_encoder = Some(trial);
        }
        packed
    } else {
        encode_legacy_codec_member(data, level, codec, cx.effective_threads())?
    };
    if keep_compressed || packed.len() < data.len() {
        Ok((packed, method))
    } else {
        Ok((data.to_vec(), crate::format::rar4::RAR4_METHOD_STORE))
    }
}

/// Member-level encryption (WinRAR `-p`), dispatched on the member's
/// cipher generation. RAR29 members get the RAR30 AES-128-CBC cipher
/// with a fresh per-member 8-byte salt (flagged `FHD_SALT`); RAR 2.x
/// members use the RAR20 block cipher (16-byte padded, no salt); RAR
/// 1.5 members the RAR15 stream XOR (no padding, no salt). Returns the
/// salt for RAR29 (written into the file header) and `None` for the
/// saltless old codecs.
pub(super) fn rar4_member_encrypt(
    cx: &mut dyn WriteEngine,
    packed: &mut Vec<u8>,
) -> RarResult<Option<[u8; 8]>> {
    let Some(pw) = cx.password().filter(|pw| !pw.is_empty()) else {
        return Ok(None);
    };
    match LegacyCodec::from_unp_ver(cx.write_ctx().solid.rar4_unp_ver) {
        Some(LegacyCodec::Rar15) => {
            crate::crypto::Rar15Cipher::new(pw.as_bytes()).crypt_in_place(packed);
            Ok(None)
        }
        Some(LegacyCodec::Rar20) => {
            let pad = (16 - packed.len() % 16) % 16;
            packed.resize(packed.len() + pad, 0);
            crate::crypto::Rar20Cipher::new(pw.as_bytes())
                .encrypt_in_place(packed)
                .map_err(|e| RarError::format(format!("RAR4 member (RAR20) encrypt: {e}")))?;
            Ok(None)
        }
        Some(LegacyCodec::Rar29) => {
            let mut salt = [0u8; 8];
            rand::fill(&mut salt);
            let mut cipher = crate::crypto::Rar30Cipher::new(pw.as_bytes(), Some(salt))
                .map_err(|e| RarError::format(format!("RAR4 member key setup: {e:?}")))?;
            let pad = (16 - packed.len() % 16) % 16;
            packed.resize(packed.len() + pad, 0);
            cipher
                .encrypt_in_place(packed)
                .map_err(|e| RarError::format(format!("RAR4 member encrypt: {e:?}")))?;
            Ok(Some(salt))
        }
        None => Err(RarError::unsupported(format!(
            "RAR4 write encryption: unp_ver {} has no cipher",
            cx.write_ctx().solid.rar4_unp_ver
        ))),
    }
}

fn encode_rar29_member(
    cx: &mut dyn WriteEngine,
    data: &[u8],
    level: u8,
) -> RarResult<(Vec<u8>, u8)> {
    // Compress with the RAR29 LZSS encoder (m1–m5). If compressing does
    // not shrink the data, fall back to STORE. Non-solid members also try
    // the automatic VM filters and, on m4/m5, a PPMd pass; the smallest
    // candidate wins (see `best_rar29_member`).
    if !(1..=5).contains(&level) {
        return Ok((data.to_vec(), crate::format::rar4::RAR4_METHOD_STORE));
    }
    if !cx.write_ctx().solid.mode {
        let filters = cx.write_ctx().compression.filters;
        let max_distance = rar4_max_match_distance(cx, data.len(), level);
        return Ok(
            match best_rar29_member(data, level, filters, max_distance, cx.effective_threads())? {
                Some(best) => best,
                None => (data.to_vec(), crate::format::rar4::RAR4_METHOD_STORE),
            },
        );
    }
    // Solid: reuse the persistent encoder so its sliding window, Huffman
    // table and PPMd model state carry across the members of the run
    // (this is what makes a real -ms archive compress better than
    // independent members). The plain member and every `-mc` filter
    // candidate are measured against the chain as it stands, the smallest
    // LZ result then competes with the chain-continuing PPMd trial, and
    // only the winner advances the chain (see
    // `Unpack29Encoder::encode_solid_member_with_filter_candidates`). A
    // filtered member stays an ordinary chain link: the reader's window
    // holds the coded bytes, so the next member may keep matching them.
    use crate::codec::legacy::rar29::encoder::{Unpack29Encoder, options_for_level};
    let candidates: Vec<_> = rar29_filter_candidates(data, cx.write_ctx().compression.filters)
        .iter()
        .flat_map(|records| group_by_kind(records))
        .collect();
    let max_distance = rar4_max_match_distance(cx, data.len(), level);
    let threads = cx.effective_threads();
    let encoder = cx
        .write_ctx_mut()
        .solid
        .rar4_encoder
        .get_or_insert_with(|| {
            let mut options = options_for_level(level).with_threads(threads);
            options.max_match_distance = options.max_match_distance.min(max_distance);
            Unpack29Encoder::with_options(options)
        });
    let lz = if data.is_empty() {
        encoder.encode_member(data)?
    } else {
        encoder.encode_solid_member_with_filter_candidates(data, &candidates)?
    };
    // A RAR29 solid member is never stored: WinRAR writes the compressed
    // stream even when it grows (its `0x33` method), so the chain never breaks
    // and every later member keeps `FHD_SOLID`. A STORE member would clear
    // that flag and reset the reader's tables mid-chain.
    Ok((lz, crate::format::rar4::RAR4_METHOD_STORE + level))
}

/// RAR 2.x ladder: candidate counts 16/64/256/512/1024 + lazy matching +
/// lookahead 2 + optimal parse on m4/m5 + audio encoding on m2–m5
/// (mirrors rars' `Unpack20Encoder` write ladder exactly).
pub(super) fn legacy_rar20_options(
    level: u8,
) -> crate::codec::legacy::rar20::encoder::EncodeOptions {
    use crate::codec::legacy::rar20::encoder::EncodeOptions;
    let candidates = match level {
        1 => 16,
        2 => 64,
        3 => 256,
        4 => 512,
        _ => 1024,
    };
    EncodeOptions::new(candidates)
        .with_lazy_matching(true)
        .with_lazy_lookahead(2)
        .with_optimal_parse(level >= 4)
        .with_try_audio(level > 1)
}

/// RAR 1.5 ladder: old-distance tokens off on m1/m2, st-mode literal runs
/// off on m1/m2, max long-match distance 4/8/16/24 KiB / unbounded, lazy
/// matching off at every level (mirrors rars' `Unpack15Encoder` ladder).
pub(super) fn legacy_rar15_options(
    level: u8,
) -> crate::codec::legacy::rar15::encoder::EncodeOptions {
    use crate::codec::legacy::rar15::encoder::EncodeOptions;
    match level {
        1 => EncodeOptions::new()
            .with_old_distance_tokens(false)
            .with_lazy_matching(false)
            .with_stmode_literal_runs(false)
            .with_max_long_match_distance(4 * 1024),
        2 => EncodeOptions::new()
            .with_old_distance_tokens(false)
            .with_lazy_matching(false)
            .with_stmode_literal_runs(false)
            .with_max_long_match_distance(8 * 1024),
        3 => EncodeOptions::new()
            .with_lazy_matching(false)
            .with_max_long_match_distance(16 * 1024),
        4 => EncodeOptions::new()
            .with_lazy_matching(false)
            .with_max_long_match_distance(24 * 1024),
        _ => EncodeOptions::new().with_lazy_matching(false),
    }
}

/// Encode a RAR4 member with the RAR 1.5/2.x codec `codec` using a fresh
/// instance (non-solid semantics). Shared by the sequential member writer
/// (`encode_rar4_member`) and the parallel batch preparation
/// (`prepare_rar4_file_member`). STORE fallback stays with the callers'
/// size comparison.
pub(super) fn encode_legacy_codec_member(
    data: &[u8],
    level: u8,
    codec: LegacyCodec,
    threads: usize,
) -> RarResult<Vec<u8>> {
    match codec {
        LegacyCodec::Rar20 => Ok(
            crate::codec::legacy::rar20::encoder::unpack20_encode_auto_with_options(
                data,
                legacy_rar20_options(level).with_threads(threads),
            )?,
        ),
        LegacyCodec::Rar15 => Ok(
            crate::codec::legacy::rar15::encoder::Unpack15Encoder::with_options(
                legacy_rar15_options(level),
            )
            .encode_member(data)?,
        ),
        LegacyCodec::Rar29 => {
            unreachable!("encode_rar4_member dispatches the RAR29 encoder before this helper")
        }
    }
}

/// Build the persistent encoder for a solid RAR 1.5/2.x run; the same
/// instance is reused for every member of the run (rars' `solid_encoder`
/// reuse). The run's level defaults to the first member's ladder options,
/// matching the RAR29 solid encoder's get-or-create semantics.
fn build_legacy_solid_encoder(
    codec: LegacyCodec,
    level: u8,
    threads: usize,
) -> RarResult<crate::engine::LegacySolidEncoder> {
    use crate::engine::LegacySolidEncoder;
    match codec {
        LegacyCodec::Rar20 => Ok(LegacySolidEncoder::Rar20(
            crate::codec::legacy::rar20::encoder::Unpack20Encoder::with_options(
                legacy_rar20_options(level).with_threads(threads),
            ),
        )),
        LegacyCodec::Rar15 => Ok(LegacySolidEncoder::Rar15(Box::new(
            crate::codec::legacy::rar15::encoder::Unpack15Encoder::with_options(
                legacy_rar15_options(level),
            ),
        ))),
        LegacyCodec::Rar29 => {
            unreachable!("RAR29 solid runs use the write context's persistent encoder")
        }
    }
}

/// One member's filter plan: the records to announce, in order, each carrying
/// the filter that applies to it. Records of one member do not have to share a
/// filter — WinRAR's own x86 members mix E8E9 and E8 from region to region.
type FilterRecords = Vec<(Rar29FilterKind, std::ops::Range<usize>)>;

/// Rebase a member's records onto a slice of it, dropping what falls outside.
/// Used to rank candidates on a probe slice without coding the member.
fn clip_records(
    records: &[(Rar29FilterKind, std::ops::Range<usize>)],
    start: usize,
    len: usize,
) -> Option<FilterRecords> {
    let end = start + len;
    let mut out = FilterRecords::new();
    for (kind, range) in records {
        let lo = range.start.max(start);
        let hi = range.end.min(end);
        if hi <= lo {
            continue;
        }
        out.push((*kind, lo - start..hi - start));
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Pick the best of the detector's filter candidates with a cheap probe, or
/// none at all when plain already wins.
///
/// The trial used to encode the whole member once per candidate — four full
/// passes over a 13.9 MB member — where WinRAR codes it once. Encoding one
/// 256 KiB slice from the middle of the member at the cheapest level ranks
/// "no filter" and every candidate for about 1% of a full pass each, and the
/// member is then coded exactly once with the winner. Plain keeps ties, the
/// same rule the full-member comparison used.
///
/// Returning `None` is what stops `-m5` paying for a filter pass that PPMd
/// always beats: 10.7 s of its 28.9 s on the kernel image went to an encode
/// whose result was never emitted.
fn best_filter_candidate(data: &[u8], candidates: Vec<FilterRecords>) -> Option<FilterRecords> {
    use crate::codec::legacy::rar29::encoder::{Unpack29Encoder, options_for_level};
    if candidates.is_empty() {
        return None;
    }
    const PROBE: usize = 256 * 1024;
    let probe_start = data.len().saturating_sub(PROBE) / 2;
    let probe = &data[probe_start..(probe_start + PROBE).min(data.len())];
    let probe_options = options_for_level(1);
    let plain = Unpack29Encoder::with_options(probe_options)
        .encode_member(probe)
        .ok()?
        .len();
    let mut best: Option<(usize, FilterRecords)> = None;
    for candidate in candidates {
        let Some(records) = clip_records(&candidate, probe_start, probe.len()) else {
            continue;
        };
        let Ok(packed) = Unpack29Encoder::with_options(probe_options)
            .encode_member_with_filter_records(probe, &records)
        else {
            continue;
        };
        let size = packed.len();
        if best.as_ref().is_none_or(|(best_size, _)| size < *best_size) {
            best = Some((size, candidate));
        }
    }
    // Strictly better than plain, or the filter does not earn its pass. A tie
    // keeps plain, matching the full-member comparison the trial used.
    best.filter(|(size, _)| *size < plain)
        .map(|(_, candidate)| candidate)
}

/// The standard-filter candidates the `-mc` policy allows for one member.
///
/// Shared by the non-solid and solid paths so both search the same list in
/// the same order; a tie keeps the earlier candidate because every comparison
/// is a strict `<`. Auto mode keeps the scanner-gated search — text never
/// produces x86 clusters or structured deltas — while a forced mode runs on the
/// whole member and *excludes the others*, the way WinRAR's `-mc` letters do.
/// Before that exclusion `-mce+` still fell through to delta's auto branch and
/// silently produced a delta member.
///
/// Each returned plan is a flat record list, so one plan can mix filters.
fn rar29_filter_candidates(
    data: &[u8],
    policy: crate::options::FilterOptions,
) -> Vec<FilterRecords> {
    use crate::options::FilterMode;
    if data.is_empty() {
        return Vec::new();
    }
    if policy.x86 == FilterMode::Forced {
        return vec![vec![(Rar29FilterKind::E8E9, 0..data.len())]];
    }
    if policy.delta == FilterMode::Forced {
        let channels = policy.delta_channels.unwrap_or_else(|| {
            crate::codec::primitives::filters::auto_delta_filter_channels(data).unwrap_or(1)
        });
        return vec![vec![(
            Rar29FilterKind::Delta {
                channels: channels as usize,
            },
            0..data.len(),
        )]];
    }
    let mut candidates: Vec<FilterRecords> = Vec::new();
    if policy.x86 == FilterMode::Auto {
        // Both filters, ranked per member by the probe. The record list is flat
        // so a plan *could* mix them - WinRAR's own records do, region by
        // region - but on a 13.9 MB kernel image the mix loses to uniform E8:
        // choosing per 64 KiB region by E9 density gave 6,662,569 and choosing
        // by coding each region standalone gave 6,646,254, against 6,643,533
        // for one uniform E8 record over the member (and 6,665,714 for E8E9).
        // A standalone region has none of the member's history around it, which
        // makes both comparisons too noisy to beat the uniform choice.
        candidates.push(vec![(Rar29FilterKind::E8E9, 0..data.len())]);
        candidates.push(vec![(Rar29FilterKind::E8, 0..data.len())]);
    }
    if policy.delta == FilterMode::Auto
        && let Some(channels) = crate::codec::primitives::filters::auto_delta_filter_channels(data)
    {
        candidates.push(vec![(
            Rar29FilterKind::Delta {
                channels: channels as usize,
            },
            0..data.len(),
        )]);
    }
    if let Some(channels) = crate::codec::primitives::filters::auto_audio_filter_channels(data) {
        candidates.push(vec![(Rar29FilterKind::Audio { channels }, 0..data.len())]);
    }
    candidates
}

/// Gather a flat record list back into one group per filter, which is the shape
/// the solid-run encoder takes (it holds one program at a time).
fn group_by_kind(
    records: &[(Rar29FilterKind, std::ops::Range<usize>)],
) -> Vec<(Rar29FilterKind, Vec<std::ops::Range<usize>>)> {
    let mut out: Vec<(Rar29FilterKind, Vec<std::ops::Range<usize>>)> = Vec::new();
    for (kind, range) in records {
        match out.iter_mut().find(|(seen, _)| seen == kind) {
            Some((_, ranges)) => ranges.push(range.clone()),
            None => out.push((*kind, vec![range.clone()])),
        }
    }
    out
}

/// Non-solid RAR29 candidate selection: the smallest of LZ, the automatic VM
/// filters (E8/E8E9, delta, audio) and the PPMd trial on m4/m5. Returns
/// `None` when nothing shrinks the input, so an owning caller can fall back
/// to STORE without copying its buffer.
///
/// The solid-run path is separate: it reuses the persistent encoder,
/// searches the same filter list against the carried chain, and then pits
/// the best LZ result against the chain-continuing PPMd trial
/// (`Unpack29Encoder::encode_solid_member_with_filter_candidates`).
/// The RAR29 match distance (bytes) the declared RAR4 window permits:
/// `64 KiB << window_bits`, the same field the FILE_HEAD carries. The encoder
/// must never emit a distance past it, or the decoder's declared window cannot
/// reach it — relevant when a `-md` request is below the member's size-driven
/// default.
fn rar4_max_match_distance(cx: &dyn WriteEngine, unpacked: usize, level: u8) -> usize {
    let solid = &cx.write_ctx().solid;
    let window_bits = super::effective_window_bits(
        solid.rar4_dict_bits,
        solid.rar4_dict_bits_cap,
        solid.rar4_unp_ver,
        level,
        solid.mode,
        unpacked as u64,
    );
    0x1_0000usize << window_bits
}

pub(super) fn best_rar29_member(
    data: &[u8],
    level: u8,
    policy: crate::options::FilterOptions,
    max_distance: usize,
    threads: usize,
) -> RarResult<Option<(Vec<u8>, u8)>> {
    use crate::codec::legacy::rar29::encoder::{Unpack29Encoder, options_for_level};
    if !(1..=5).contains(&level) {
        return Ok(None);
    }
    let mut options = options_for_level(level).with_threads(threads);
    options.max_match_distance = options.max_match_distance.min(max_distance);
    let method = crate::format::rar4::RAR4_METHOD_STORE + level;
    // Measured against WinRAR 6.23 on a 13.9 MB kernel image: its `-m1` archive
    // is byte-for-byte the same size with and without `-mc-` (7,385,258), so it
    // applies no filter at the speed rungs and only turns them on at `-m3`
    // (5,926,395 auto against 6,381,616 with `-mc-`). The trial encodes are the
    // bulk of the work here — one full pass over the member per candidate — so
    // the fast rungs skip them, which is also why our `-m1` ratio was better
    // than WinRAR's: we were filtering where it does not.
    let candidates = if level <= 2 {
        Vec::new()
    } else {
        best_filter_candidate(data, rar29_filter_candidates(data, policy))
            .into_iter()
            .collect()
    };
    if crate::tuning::present("RAR_RS_MTTIME") {
        eprintln!("MTTIME rar29 candidates={}", candidates.len());
    }
    let with_ppmd = level >= 4 && !data.is_empty();
    // Plain, then the filters in order, then PPMd: a tie keeps the earlier
    // candidate. Each runs on its own throwaway encoder.
    //
    // They run one at a time. Each candidate's blocks already saturate the pool
    // through its own wave scope, and wrapping another scope around them cost
    // wall time rather than saving it (measured: 5.0 s nested against 3.5 s
    // sequential on a 13.9 MB kernel image, with the process using ~15 of 24
    // threads either way).
    let mut results: Vec<Option<Vec<u8>>> = (0..candidates.len() + 1 + usize::from(with_ppmd))
        .map(|_| None)
        .collect();
    let clock = crate::tuning::present("RAR_RS_MTTIME");
    let started = std::time::Instant::now();
    let plain = Unpack29Encoder::with_options(options).encode_member(data)?;
    if clock {
        eprintln!(
            "MTTIME rar29 candidate=plain {}ms size={}",
            started.elapsed().as_millis(),
            plain.len()
        );
    }
    results[0] = Some(plain);
    for (index, records) in candidates.iter().enumerate() {
        let started = std::time::Instant::now();
        if let Ok(packed) =
            Unpack29Encoder::with_options(options).encode_member_with_filter_records(data, records)
        {
            if clock {
                eprintln!(
                    "MTTIME rar29 candidate=filter{index} {}ms size={}",
                    started.elapsed().as_millis(),
                    packed.len()
                );
            }
            results[index + 1] = Some(packed);
        }
    }
    if with_ppmd {
        let started = std::time::Instant::now();
        if let Ok(packed) = Unpack29Encoder::with_options(options).encode_ppmd_member(data) {
            if clock {
                eprintln!(
                    "MTTIME rar29 candidate=ppmd {}ms size={}",
                    started.elapsed().as_millis(),
                    packed.len()
                );
            }
            results[candidates.len() + 1] = Some(packed);
        }
    }
    let mut best_len = usize::MAX;
    let mut best: Option<Vec<u8>> = None;
    for slot in results {
        if let Some(packed) = slot
            && packed.len() < best_len
        {
            best_len = packed.len();
            best = Some(packed);
        }
    }
    match best {
        Some(packed) if best_len < data.len() => Ok(Some((packed, method))),
        _ => Ok(None),
    }
}
