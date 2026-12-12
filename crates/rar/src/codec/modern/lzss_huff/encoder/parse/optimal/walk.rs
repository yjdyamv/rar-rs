//! The shared walkers, short sources and the sequential optimal driver.

use super::*;

/// Frequency vectors for the four Huffman tables, counted the same way the
/// block writer counts them.
pub(crate) type TokenFrequencies = (Vec<u32>, Vec<u32>, Vec<u32>, Vec<u32>);

/// Symbols plus their frequency vectors, as produced by [`convert_tokens`].
pub(crate) type ConvertedTokens = (Vec<Symbol>, TokenFrequencies);

/// Whether the MT parsers consult the [`ShortHeads`] near 2-/3-byte sources.
/// `RAR_RS_WALK_SHORT=0` restores the row-index-only behaviour for A/B.
#[cfg(feature = "parallel")]
pub(crate) fn short_sources_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::tuning::var("RAR_RS_WALK_SHORT").map_or(true, |value| value != "0"))
}

/// Whether the walk may replace its longest match with a shorter but nearer
/// one. Off by default: measured on three corpora, keeping the longest is
/// smaller everywhere (kernel image 6,273,184 -> 6,129,621 B, Rust sources
/// 1,097,055 -> 1,078,670 B, markdown 250,825 -> 244,018 B), which is also
/// what the official chain rule does — it only ever *grows* the best match
/// (`len > best+1 || dist>>5 <= best_dist`). `RAR_RS_WALK_NEAR=1` restores the
/// old nearer-is-better pick for A/B.
#[cfg(feature = "parallel")]
pub(crate) fn walk_near_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::tuning::var("RAR_RS_WALK_NEAR").is_ok_and(|value| value != "0"))
}

/// Whether the walk uses the official's *acceptance gates* instead of simply
/// keeping the longest candidate (`RAR_RS_WALK_GATES`, **off by default:
/// measured worse**).
///
/// This is `FUN_140044794`'s rule, read off the disassembly: a candidate only
/// becomes the new best when it clears a distance-weighted gate —
/// `prev2` (a 3-byte match) needs `dist <= 0x2000` and `best < 2 || dist <
/// best_dist << 7`, `prev4` (4 bytes) needs `dist <= 0x40000` and `best < 3 ||
/// dist < best_dist << 6`, and the hash chain accepts a length `> 4` only when
/// `len > best + 1 || dist >> 5 <= best_dist`. The effect is that a *much*
/// nearer short match beats a longer far one.
///
/// That is exactly the shape the histograms show we are missing: the official
/// emits far more 2- and 3-byte matches and 4KB-inside distances, and fewer
/// 4-15 byte matches, than a longest-wins walk does.
///
/// Implemented faithfully, though, it is *worse* for us: `-m3` goes 6,217,902
/// (44.68%) to 6,252,827 (44.93%). Its gates are tuned around the official's
/// own candidate classes (`prev1`/`prev2`/`prev4` plus a five-byte chain) and
/// its adaptive prices; against a four-byte bucket plus two head tables the
/// distance preference just discards length we could have used.
#[cfg(feature = "parallel")]
pub(crate) fn walk_gates_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::tuning::var("RAR_RS_WALK_GATES").is_ok_and(|value| value != "0"))
}

/// Whether the walk chooses its candidate by estimated bit *saving* instead of
/// by length (`RAR_RS_WALK_PRICED`, **off by default: measured worse**).
///
/// The histograms say the ratio gap is short and near matches — on the kernel
/// image the official emits 60k more two-byte and 61k more three-byte matches
/// and 154k more inside 4 KB, against 140k fewer literals — and our walk only
/// reaches for a short match when nothing longer exists. So the idea was to let
/// them compete on what they save.
///
/// It does not work with a slot-cost proxy: `-m3` goes 6,217,902 (44.68%) to
/// 6,291,522 (45.21%). The slot index is not a code length, and a 2-byte match
/// that "saves" 8 bits by the proxy also costs the four bytes of match it
/// displaces. This is the same shape as the one-step-back experiment on the
/// non-DP walk branch: a greedy needs a real entropy model to price against,
/// and the priced DP — which has one — is the rung we keep for ratio.
#[cfg(feature = "parallel")]
pub(crate) fn walk_priced_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::tuning::var("RAR_RS_WALK_PRICED").is_ok_and(|value| value != "0"))
}

/// Rough bit cost of one match from its slots alone — the walk carries no
/// entropy model to price with. `8 * length` for the literals it replaces minus
/// this is the saving the match has to justify.
#[cfg(feature = "parallel")]
pub(crate) fn estimated_match_bits(
    length: u32,
    distance: u32,
    variant: ArchiveVersion,
    cached: bool,
) -> u32 {
    let length_slot = encode_length_slot(length);
    let length_bits = length_slot as u32 + slot_extra_bits(length_slot);
    let distance_bits = if cached {
        2
    } else {
        let (slot, _, extra) = encode_distance_slot(distance, variant);
        slot as u32 + extra as u32
    };
    length_bits + distance_bits
}

/// Nearest-previous-position heads that give the walk its 2- and 3-byte
/// candidates.
///
/// The row index is keyed by four bytes, so it can only report matches of
/// length >= 4: our MT walk emitted literally **one** short match on the
/// 13.9 MB kernel image, against ~275k in the official encoder's stream (and
/// ~155k in our own sequential one). Those cheap near matches matter because a
/// fresh match of raw length 2 still needs a distance <= 0x100 and one of raw
/// length 3 a distance <= 0x2000 (see [`length_bonus`]), i.e. they live inside
/// a tiny window and cost almost nothing to find.
///
/// Two direct-mapped tables — the nearest position with the same first byte
/// (`prev1`) and the same two bytes (`prev2`) — reproduce the official's two
/// short sources in O(1) per position, with tables that stay in L1/L2.
#[cfg(feature = "parallel")]
pub(crate) struct ShortHeads {
    pub(crate) head1: Vec<u32>,
    pub(crate) head2: Vec<u32>,
}

#[cfg(feature = "parallel")]
impl ShortHeads {
    pub(crate) const NO: u32 = u32::MAX;
    /// Farthest back the tables need seeding: a raw-length-3 match is only
    /// encodable within 0x2000 bytes, and raw-length-2 only within 0x100.
    pub(crate) const BACK: usize = 0x2000;

    pub(crate) fn new() -> Self {
        Self {
            head1: vec![Self::NO; 256],
            head2: vec![Self::NO; 1 << 16],
        }
    }

    #[inline]
    pub(crate) fn insert(&mut self, data: &[u8], pos: usize) {
        if pos + 2 <= data.len() {
            self.head1[data[pos] as usize] = pos as u32;
            self.head2[usize::from(data[pos]) | (usize::from(data[pos + 1]) << 8)] = pos as u32;
        }
    }

    /// The `prev1` 2-byte candidate, then the `prev2` 3-byte one. Longer
    /// matches are left to the row index, so the lengths are capped at 2 and 3
    /// (a candidate that reaches further is reported there).
    #[inline]
    pub(crate) fn candidates(&self, data: &[u8], pos: usize, out: &mut Vec<(u32, u32)>) {
        out.clear();
        if pos + 3 > data.len() {
            return;
        }
        let c = self.head1[data[pos] as usize];
        if c != Self::NO {
            let candidate = c as usize;
            let distance = pos.wrapping_sub(candidate);
            if candidate < pos && distance <= 0x100 && data[candidate + 1] == data[pos + 1] {
                out.push((2, distance as u32));
            }
        }
        let c = self.head2[usize::from(data[pos]) | (usize::from(data[pos + 1]) << 8)];
        if c != Self::NO {
            let candidate = c as usize;
            let distance = pos.wrapping_sub(candidate);
            if candidate < pos && distance <= 0x2000 && data[candidate + 2] == data[pos + 2] {
                out.push((3, distance as u32));
            }
        }
    }
}

/// The `-m1` tier's parse: a greedy walk with a one-step lazy lookahead over
/// the shared row index plus the [`ShortHeads`] near 2-/3-byte sources.
///
/// The priced DP costs 1.9x the wall time of this walk for about 1.5% of ratio
/// on a kernel image, which is the wrong trade on the fastest rung. Candidates
/// come from the same row index, so the walk sees what the DP sees; it commits
/// to the local choice instead of pricing every reachable position.
#[cfg(feature = "parallel")]
pub(crate) fn windowed_walk_parse<F>(
    combined: &[u8],
    span: std::ops::Range<usize>,
    dist_cache: &mut [u32; DIST_CACHE_SIZE],
    last_length: &mut u32,
    limits: super::super::MatchLimits,
    lazy_thresh: u32,
    mut emit: F,
) -> Vec<Symbol>
where
    F: FnMut(usize, &[u32; DIST_CACHE_SIZE], &mut Vec<(u32, u32)>),
{
    // Two states: the walk needs a live cache to rank candidates, and
    // `convert_tokens` derives its own as it emits. Running them separately
    // keeps the emitted cache transitions exactly the decoder's, instead of
    // applying every remembered distance twice.
    let mut decide = EncoderMatchState::new(*dist_cache, *last_length);
    let mut encode_state = EncoderMatchState::new(*dist_cache, *last_length);
    let mut tokens: Vec<(u32, u32)> = Vec::new();
    let mut runs: Vec<(u32, u32)> = Vec::new();
    let mut short: Vec<(u32, u32)> = Vec::new();
    // The match parked for one position (see the loop below): length, distance
    // and the position it starts at.
    let mut pending: Option<(u32, u32, usize)> = None;
    // The near 2-/3-byte sources, seeded from the lookbehind window so a slice
    // starts with the same history the sequential encoder would have.
    let short_enabled = short_sources_enabled();
    let mut heads = if short_enabled {
        Some(ShortHeads::new())
    } else {
        None
    };
    let mut inserted = span.start;
    if let Some(heads) = heads.as_mut() {
        let seed_from = span.start.saturating_sub(ShortHeads::BACK);
        for p in seed_from..span.start {
            heads.insert(combined, p);
        }
    }
    let mut pos = span.start;
    while pos < span.end {
        if let Some(heads) = heads.as_mut() {
            while inserted < pos {
                heads.insert(combined, inserted);
                inserted += 1;
            }
            heads.candidates(combined, pos, &mut short);
        } else {
            short.clear();
        }
        let best = walk_best(
            &mut emit,
            combined,
            &decide.reps,
            pos,
            limits.window.min(pos),
            limits.max_match.min(span.end - pos),
            limits.variant,
            &mut runs,
            &short,
        );
        // The official parks a match for one position instead of committing it:
        // `FUN_140044794` writes it into a pending slot and only emits it once the
        // *next* position fails to beat it. That deferral is worth 1.68 pp — the
        // sequential parser's ablation puts its interleaved form at 48.71% with
        // it disabled and 47.03% with it, on the kernel image at `-m3` — and the
        // walk had the same one-position lookahead but threw the match away.
        if let Some((held_len, held_dist, held_at)) = pending {
            // Replace the parked match when the new one is longer, or when it is
            // just as long and at least four times nearer. Measured against the
            // walk without parking (kernel image, `-md32m -mt24`): -18,007 /
            // -17,517 / -16,642 B at `-m1`/`-m3`/`-m5` (-0.13 pp) and neutral on
            // the source and markdown corpora. The stricter rule (two bytes
            // longer or four times the distance) gains 0.16 pp on the kernel but
            // gives back 5 KB on markdown, `FUN_1400478e0`'s "keeps growing" test
            // loses on both, and "strictly longer only" reproduces the old walk
            // byte for byte, which is how this port was checked.
            let displace = best.0 >= 2
                && (best.0 > held_len
                    || (best.0 >= held_len && (best.1 as u64) * 4 < held_dist as u64));
            if displace {
                // Give up the parked match for the single byte it was holding and
                // park this one in its place.
                tokens.push((0, u32::from(combined[held_at])));
                pending = Some((best.0, best.1, pos));
                pos += 1;
                continue;
            }
            // Commit the parked match; the bytes it covers are never searched.
            tokens.push((held_len, held_dist));
            decide.remember(held_len, held_dist);
            pending = None;
            pos = held_at + held_len as usize;
            continue;
        }
        if best.0 >= 2 {
            // Short matches are parked so the next position can displace them;
            // a long one is committed at once, because at that length the next
            // position almost never beats it and the probe is pure cost.
            if pend_rule() && best.0 < lazy_thresh && pos + 1 < span.end {
                pending = Some((best.0, best.1, pos));
                pos += 1;
                continue;
            }
            tokens.push(best);
            decide.remember(best.0, best.1);
            pos += best.0 as usize;
        } else {
            // A literal token, not a skipped byte: `convert_tokens` walks the
            // block by the tokens it is given, so an omitted literal would
            // desynchronise every distance after it.
            tokens.push((0, u32::from(combined[pos])));
            pos += 1;
        }
    }
    // A match still parked at the end covers the member's last bytes.
    if let Some((held_len, held_dist, _)) = pending {
        tokens.push((held_len, held_dist));
    }
    let (symbols, _) = convert_tokens(&tokens, combined, span, &mut encode_state, limits.variant);
    *dist_cache = encode_state.reps;
    *last_length = encode_state.last_length;
    symbols
}

/// Whether the walk parks a match for one position so the next one can displace
/// it (`RAR_RS_WALK_PEND=0` restores the old commit-immediately form for A/B).
#[cfg(feature = "parallel")]
pub(crate) fn pend_rule() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::tuning::var("RAR_RS_WALK_PEND").map_or(true, |value| value != "0"))
}

/// The walk's decision at one position: the candidate it would commit to.
///
/// `short` carries the near 2-/3-byte candidates the row index cannot report
/// (see [`ShortHeads`]); they compete with `runs` on equal terms.
#[cfg(feature = "parallel")]
#[allow(clippy::too_many_arguments)] // the two candidate sources plus their buffers
pub(crate) fn walk_best<F>(
    emit: &mut F,
    combined: &[u8],
    reps: &[u32; DIST_CACHE_SIZE],
    pos: usize,
    max_distance: usize,
    max_length: usize,
    variant: ArchiveVersion,
    runs: &mut Vec<(u32, u32)>,
    short: &[(u32, u32)],
) -> (u32, u32)
where
    F: FnMut(usize, &[u32; DIST_CACHE_SIZE], &mut Vec<(u32, u32)>),
{
    if max_distance == 0 || max_length < 2 {
        return (0, 0);
    }
    runs.clear();
    emit(pos, reps, runs);
    let encodable = |length: u32, distance: u32| {
        reps.contains(&distance) || (length as usize) >= len_bonus_tiers(distance) as usize + 2
    };
    let mut longest = (0u32, 0u32);
    for &(length, distance) in runs.iter() {
        let length = length.min(max_length as u32);
        if encodable(length, distance) && length > longest.0 {
            longest = (length, distance);
        }
    }
    // The row index reports only matches of length >= 4, so a short candidate
    // is a pure fallback: it is reached for only where those found nothing.
    // Letting it compete turned a 2-byte match at a tiny distance into the
    // "nearest nearly-as-long" pick over a real match, which measurably lost
    // ratio (46.11% against 45.75% on the kernel image).
    if longest.0 < 2 {
        for &(length, distance) in short.iter() {
            let length = length.min(max_length as u32);
            if encodable(length, distance) && length > longest.0 {
                longest = (length, distance);
            }
        }
    }
    if walk_gates_enabled() {
        // The official's acceptance gates, in its own order: the 2-byte
        // source, the 3-byte one, then the four-byte chain.
        let mut best = (0u32, usize::MAX);
        // Both picks must fit the span that is left, or the match runs past the
        // block and every distance after it desynchronises.
        if max_length >= 2
            && let Some(&(2, distance)) = short.iter().find(|&&(length, _)| length == 2)
        {
            let distance = distance as usize;
            if distance <= 0x100 {
                best = (2, distance);
            }
        }
        if max_length >= 3
            && let Some(&(3, distance)) = short.iter().find(|&&(length, _)| length == 3)
        {
            let distance = distance as usize;
            if distance <= 0x2000 && (best.0 < 2 || distance < best.1.saturating_mul(0x80)) {
                best = (3, distance);
            }
        }
        for &(length, distance) in runs.iter() {
            let length = length.min(max_length as u32);
            let distance = distance as usize;
            if !encodable(length, distance as u32) {
                continue;
            }
            let better = if length == 4 {
                best.0 < 3 || distance < best.1.saturating_mul(0x40)
            } else {
                length > 4 && (length > best.0 + 1 || (distance >> 5) <= best.1)
            };
            if better {
                best = (length, distance);
            }
        }
        if best.0 >= 2 {
            return (best.0, best.1 as u32);
        }
    }
    if longest.0 < 2 {
        return (0, 0);
    }
    if walk_priced_enabled() {
        let mut best = (0u32, 0u32);
        let mut best_saving = i64::MIN;
        for &(length, distance) in short.iter().chain(runs.iter()) {
            let length = length.min(max_length as u32);
            if length < 2 || !encodable(length, distance) {
                continue;
            }
            let cached = reps.contains(&distance);
            let cost = i64::from(estimated_match_bits(length, distance, variant, cached));
            let saving = 8 * i64::from(length) - cost;
            if saving > best_saving || (saving == best_saving && length > best.0) {
                best_saving = saving;
                best = (length, distance);
            }
        }
        if best.0 >= 2 {
            // The comparison already weighed the rep cache, so the post-hoc rep
            // pass below would only second-guess it.
            return best;
        }
    }
    // Prefer the nearest candidate that reaches nearly as far: a shorter
    // distance costs fewer bits, so a slightly shorter match can be cheaper.
    let mut pick = longest;
    if !runs.is_empty() && walk_near_enabled() {
        let mut pick_distance = u32::MAX;
        for &(length, distance) in runs.iter() {
            let length = length.min(max_length as u32);
            if encodable(length, distance)
                && (length * 4 >= longest.0 * 3 || length.saturating_add(3) >= longest.0)
                && distance < pick_distance
            {
                pick = (length, distance);
                pick_distance = distance;
            }
        }
    }
    // A remembered distance costs fewer bits than a fresh one, so a `repeat`
    // that reaches nearly as far is the better commit. The boundary rules come
    // from the official encoder: shorter by one, two or three bytes is only
    // worth it while the fresh distance is still cheap to encode.
    for &repeat in reps.iter() {
        if repeat == 0 || repeat as usize > max_distance {
            continue;
        }
        let length = match_length_at(combined, pos, repeat as usize, max_length) as u32;
        if length < 2 {
            continue;
        }
        let near = pick.0.saturating_sub(3) <= length || pick.0 * 3 <= length * 4;
        let boundary_ok = if length + 1 == pick.0 {
            pick.1 > 0xff
        } else if length + 2 == pick.0 {
            pick.1 > 0x7ff
        } else if length + 3 == pick.0 {
            pick.1 > 0x7fff
        } else {
            true
        };
        if near && boundary_ok {
            pick = (length, repeat);
            break;
        }
    }
    pick
}

/// Convert a token stream into symbols with a live cache walk, counting
/// symbol frequencies at the same time (the block writer counts them the
/// same way, so prices from these frequencies are exact). Returns the
/// symbols and the four frequency vectors. `state` is advanced, mirroring
/// the decoder's cache transitions.
pub(crate) fn convert_tokens(
    tokens: &[(u32, u32)],
    combined: &[u8],
    block: std::ops::Range<usize>,
    state: &mut EncoderMatchState,
    variant: ArchiveVersion,
) -> ConvertedTokens {
    let dc_count = if variant.uses_extra_dist() {
        HUFF_DCX
    } else {
        HUFF_DC
    };
    let mut nc_freq = vec![0u32; HUFF_NC];
    let mut dc_freq = vec![0u32; dc_count];
    let mut ldc_freq = vec![0u32; HUFF_LDC];
    let mut rc_freq = vec![0u32; HUFF_RC];
    let mut symbols = Vec::with_capacity(tokens.len());
    let mut pos = block.start;
    for &(length, distance) in tokens {
        if length == 0 {
            symbols.push(Symbol::Literal(distance as u8));
            nc_freq[distance as usize] += 1;
            pos += 1;
            continue;
        }
        if distance == state.reps[0] && length == state.last_length && state.last_length != 0 {
            symbols.push(Symbol::Repeat);
            nc_freq[SYM_REPEAT] += 1;
            pos += length as usize;
            continue;
        }
        if let Some(index) = state.reps.iter().position(|&d| d == distance && d != 0) {
            symbols.push(Symbol::CacheRef { index, length });
            nc_freq[SYM_CACHE_BASE + index] += 1;
            let len_slot = encode_length_slot(length);
            rc_freq[len_slot] += 1;
            state.remember(length, distance);
            pos += length as usize;
            continue;
        }
        let raw_length = length - length_bonus(distance);
        if raw_length < 2 {
            // Unreachable (the parser rejects unencodable fresh-distance
            // matches), but never emit an invalid match: fall back to
            // literals for the token's span.
            for _ in 0..length {
                let byte = combined[pos];
                symbols.push(Symbol::Literal(byte));
                nc_freq[byte as usize] += 1;
                pos += 1;
            }
            continue;
        }
        symbols.push(Symbol::Match {
            distance,
            length: raw_length,
        });
        let len_slot = encode_length_slot(raw_length);
        nc_freq[SYM_MATCH_BASE + len_slot] += 1;
        let (dist_slot, dist_extra, dbits) = encode_distance_slot(distance, variant);
        dc_freq[dist_slot] += 1;
        if dist_slot >= 4 && dbits >= 4 {
            ldc_freq[(dist_extra & 0xF) as usize] += 1;
        }
        state.remember(length, distance);
        pos += length as usize;
    }
    (symbols, (nc_freq, dc_freq, ldc_freq, rc_freq))
}

/// Build code lengths for the four tables from frequency vectors, matching
/// the block writer exactly.
///
/// Only the parallel parse prices from frequencies; the serial passes use it
/// indirectly, so keep it to that build to avoid dead code.
#[cfg(feature = "parallel")]
pub(crate) fn prices_from_frequencies(
    nc_freq: &[u32],
    dc_freq: &[u32],
    ldc_freq: &[u32],
    rc_freq: &[u32],
) -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut nc = nc_freq.to_vec();
    let mut dc = dc_freq.to_vec();
    let mut ldc = ldc_freq.to_vec();
    let mut rc = rc_freq.to_vec();
    ensure_nonzero(&mut nc);
    ensure_nonzero(&mut dc);
    ensure_nonzero(&mut ldc);
    ensure_nonzero(&mut rc);
    (
        build_code_lengths_from_freqs(&nc, MAX_CODE_LENGTH),
        build_code_lengths_from_freqs(&dc, MAX_CODE_LENGTH),
        build_code_lengths_from_freqs(&ldc, MAX_CODE_LENGTH),
        build_code_lengths_from_freqs(&rc, MAX_CODE_LENGTH),
    )
}

/// Find matches for `chunk` with the optimal parse (levels 2-5), searching
/// against `state.tail` as lookbehind. Advances `state` so a following
/// chunk/file continues the LZ window. The chunk is split into parse
/// blocks by byte distribution; each block is matched once and priced in a
/// single DP pass.
///
/// Returns symbols in the same form as [`find_matches_with_tail`] (the
/// caller cuts blocks and encodes).
///
/// `seed_tail` is `false` only when the caller proved the tail holds no
/// useful matches: the tree head is still cleared, the parse inserts the
/// chunk's own positions, and within-chunk plus long-range matches are
/// unaffected — only the wasted fresh-tree seeding of a random tail is
/// skipped. (The multi-threaded workers do not reach this function; they
/// run the low-step chain tier in `mt_slice_symbols_low_step`.)
pub(crate) fn find_matches_optimal(
    state: &mut EncoderState,
    chunk: &[u8],
    spec: super::super::SequentialSearch<'_>,
) -> Vec<Symbol> {
    let overall = Instant::now();
    let super::super::SequentialSearch {
        limits,
        chain_len,
        miss_threshold,
        long_range,
        lr_shared,
        lr_anchor,
        seed_tail,
        ..
    } = spec;
    let max_match = limits.max_match;
    let window = limits.window;
    let variant = limits.variant;
    let tail_len = state.tail.len();
    let mut combined = Vec::with_capacity(tail_len + chunk.len());
    combined.extend_from_slice(&state.tail);
    combined.extend_from_slice(chunk);

    // The tree finder serves the whole parse. Unlike the chain, one
    // descent per position stays logarithmic even when history makes the
    // hash chains deep (x86 code, generated source), which is where the
    // chain walk spent hundreds of milliseconds per block at high levels.
    // The finder persists across chunks of a member: its links are frame
    // offsets into `combined`, so as the frame slides (the tail drops its
    // oldest bytes) the links are rebased by the slide amount instead of
    // rebuilding the tree and re-seeding the tail — re-seeding cost
    // hundreds of milliseconds per chunk on dense data. Only a fresh
    // finder (multi-threaded workers parse one slice against a brand-new
    // tree) seeds its tail, with budget-limited descents (their matches
    // are already encoded; only their place in the tree matters).
    let tree_window = window.min(combined.len());
    let keep = window.min(near_window_max()).min(combined.len()); // BT4 is the only finder: the ADR 0011 P2 distance-class matcher was
    // measured and rejected (see the P2 sections of that ADR), so this is the
    // shape that shipped before it. The tree persists across the chunks of a
    // member: its links are frame offsets into `combined`, so as the frame
    // slides (the tail drops its oldest bytes) the links are rebased by the
    // slide amount instead of rebuilding the structure and re-seeding the
    // tail — re-seeding cost hundreds of milliseconds per chunk on dense data.
    // Only a fresh frame seeds its tail, with budget-limited descents (their
    // matches are already encoded; only their place in the tree matters).
    // The head table's bucket count is fixed when the finder is built (see
    // `TreeMatchFinder::head_bits_for`), while a member's frame ramps up to
    // `keep + chunk`: building it at the frame's current length would leave
    // the buckets narrow for the whole member, and widening them later means
    // rehashing, which throws the tree away mid-parse. So build it at the
    // window it will span — four times what is on the frame now, which is
    // already the whole window for a member larger than a chunk (a small
    // member is not going to grow past four times its own length, and a table
    // bigger than the data is just cache misses). Only the buckets a member
    // hashes ever fault in.
    let tree_sizing = window
        .min(near_window_max() + chunk.len())
        .min(combined.len() * 4)
        .max(4);
    let tree_finder = state
        .tree
        .get_or_insert_with(|| match_finder::TreeMatchFinder::new(tree_sizing));
    tree_finder.grow_to(tree_window);
    // `combined_len == 0` marks a fresh frame: the first chunk of a member
    // (the multi-threaded workers no longer reach here — they run the
    // low-step chain tier; the tree is sequential-only now). In that case
    // the head must be cleared — the tree may hold links from an earlier
    // frame — and the tail seeded. A continued frame instead rebases the
    // links by the slide amount, keeping the tail's positions valid without
    // re-seeding.
    if state.combined_len == 0 {
        tree_finder.clear_head();
        // The short tables only reach 8 KiB back, so seeding them costs a few
        // thousand stores and never needs the budget the tree seed uses.
        state.short.clear();
        state.search.clear();
        if tail_len > 0 {
            state.short.seed(&combined, tail_len);
        }
        if seed_tail && tail_len > 0 {
            // Flat fresh-frame seed: every tail position is inserted with a
            // budget-limited descent (`lr_shared` is always `None` here —
            // the strided far-tail thinning it used to gate on lived in the
            // MT worker path, which now runs the low-step chain tier, so
            // `mt`/`MT_*_SEED_*` below never fire and stay as the recorded
            // issue-12 shape). Dense buckets cost cache misses, but the
            // budget caps the descent; the nearest `MT_NEAR_TIGHT_FRONTIER`
            // bytes are what copies actually anchor on.
            let mt = lr_shared.is_some();
            let tight_start = tail_len.saturating_sub(MT_NEAR_TIGHT_FRONTIER);
            let mut seed: Vec<(u32, u32)> = Vec::new();
            let tail_end = tail_len.min(combined.len().saturating_sub(4));
            for pos in 0..tail_end {
                let far = mt && pos < tight_start;
                if far && pos % MT_FAR_SEED_STRIDE != 0 {
                    continue;
                }
                let budget = if far {
                    chain_len.min(MT_FAR_SEED_CHAIN)
                } else {
                    chain_len.min(4)
                };
                tree_finder.matches(match_finder::MatchQuery {
                    input: &combined,
                    pos,
                    len_limit: 4,
                    max_distance: tree_window,
                    cut: budget,
                    out: &mut seed,
                });
            }
        }
    } else if state.combined_len > keep {
        tree_finder.rebase(state.combined_len - keep);
        state.short.shift(state.combined_len - keep);
    }
    profile::add(profile::PARSE_PREP, overall);
    let finder_kind = &mut *tree_finder;
    let short_kind = &mut state.short;
    let search_kind = &mut state.search;

    let lr = if long_range {
        // The near finder (tree) covers distances up to tail + chunk;
        // long-range candidates only matter beyond that.
        let near_max = tail_len + chunk.len();
        match lr_shared {
            Some(table) => Some((table, near_max, lr_anchor)),
            None => {
                let own = state
                    .long_range
                    .get_or_insert_with(|| match_finder::LongRange::new(window));
                Some((&*own, near_max, own.total_pushed()))
            }
        }
    } else {
        None
    };

    let dist_cache = state.dist_cache;
    let last_length = state.last_length;
    let mut state_for_blocks = EncoderMatchState::new(dist_cache, last_length);
    let mut symbols: Vec<Symbol> = Vec::with_capacity(chunk.len());

    // One block-search spec for the whole chunk: the two `parse_one_block`
    // calls below (the tail block and the final one) differ only in range.
    let block_spec = super::super::BlockSearch {
        tail_len,
        chain_len,
        miss_threshold,
        limits: super::super::MatchLimits {
            max_match,
            window,
            variant,
        },
        lr,
    };

    // Split the chunk into parse blocks by byte distribution.
    let mut splitter = BlockSplitter::new();
    let mut block_start = tail_len;
    let mut sub_start = tail_len;
    let mut buffers = ParseBuffers::default();
    while sub_start < combined.len() {
        let sub_end = (sub_start + OPT_BLOCK_SIZE).min(combined.len());
        let sub = &combined[sub_start..sub_end];
        if !splitter.extends(sub) && splitter.total > 0 {
            // Close the open block at sub_start.
            let block_range = block_start..sub_start;
            let block_symbols = parse_one_block(
                &combined,
                block_range,
                finder_kind,
                short_kind,
                search_kind,
                &mut state_for_blocks,
                block_spec,
                &mut buffers,
            );
            symbols.extend(block_symbols);
            splitter = BlockSplitter::new();
            block_start = sub_start;
        }
        splitter.accept(sub);
        sub_start = sub_end;
    }
    if block_start < combined.len() {
        let block_range = block_start..combined.len();
        let block_symbols = parse_one_block(
            &combined,
            block_range,
            finder_kind,
            short_kind,
            search_kind,
            &mut state_for_blocks,
            block_spec,
            &mut buffers,
        );
        symbols.extend(block_symbols);
    }

    if long_range
        && lr_shared.is_none()
        && let Some(lr) = state.long_range.as_mut()
    {
        lr.push(chunk);
    }

    let keep = window.min(near_window_max()).min(combined.len());
    state.tail = combined[combined.len() - keep..].to_vec();
    state.dist_cache = state_for_blocks.reps;
    state.last_length = state_for_blocks.last_length;
    state.combined_len = combined.len();
    profile::add(profile::PARSE_TOTAL, overall);
    symbols
}

/// Parse one block with the optimal parse: collect the block's matches once,
/// price every path through them in one DP pass, then convert the winning
/// tokens to symbols with the live cache state (which is advanced, so
/// cross-block and cross-chunk cache reuse is exact).
///
/// `buffers` carries the block's `BlockMatches` and the DP's per-position
/// tables across blocks: both are sized by the block span, so re-using them
/// is what keeps a 13 MiB member from re-allocating and re-zeroing 2 MB per
/// 64 KiB block.
#[allow(clippy::too_many_arguments)] // the block's inputs, its buffer set and the shared parse state
pub(crate) fn parse_one_block(
    combined: &[u8],
    block: std::ops::Range<usize>,
    finder: &mut match_finder::TreeMatchFinder,
    short: &mut ShortFinder,
    search: &mut SearchState,
    state: &mut EncoderMatchState,
    spec: super::super::BlockSearch<'_>,
    buffers: &mut ParseBuffers,
) -> Vec<Symbol> {
    let limits = spec.limits;
    let max_match = limits.max_match;
    let window = limits.window;
    let variant = limits.variant;
    let ParseBuffers {
        matches,
        arrays,
        tables,
        chains,
    } = buffers;
    // The fused path never uses the block's candidate list: it searches one
    // position at a time and jumps over the bytes a match covers.
    if interleave_config() {
        let parse_started = Instant::now();
        let tokens = interleaved_tokens(
            finder,
            tables,
            chains,
            combined,
            &block,
            state,
            limits,
            spec.chain_len,
        );
        crate::codec::modern::lzss_huff::encoder::profile::add(
            crate::codec::modern::lzss_huff::encoder::profile::PARSE_DP,
            parse_started,
        );
        let convert_started = Instant::now();
        let (symbols, _) = convert_tokens(&tokens, combined, block, state, variant);
        crate::codec::modern::lzss_huff::encoder::profile::add(
            crate::codec::modern::lzss_huff::encoder::profile::PARSE_CONVERT,
            convert_started,
        );
        return symbols;
    }
    let collect_started = Instant::now();
    collect_block_matches(
        finder,
        short,
        search,
        combined,
        block.clone(),
        spec,
        matches,
    );
    crate::codec::modern::lzss_huff::encoder::profile::add(
        crate::codec::modern::lzss_huff::encoder::profile::PARSE_COLLECT,
        collect_started,
    );

    // Fast path: a block with no match candidates at all parses to pure
    // literals, deterministically — the pricing passes would price the
    // same literal at every position (all three tables rebuild to the
    // same byte histogram) and never relax a match. The collector's tree
    // is heuristic and can miss an exact byte-match at a cached repeat
    // distance (the pricing pass probes those itself), so confirm the two
    // repeat probes stay clean before taking the fast path; the check is
    // a couple of byte compares per position and the result is
    // byte-identical to running the full passes. This is the hot case on
    // incompressible data, where the per-position price bookkeeping (a
    // 1 MiB arrive_reps array plus four more arrays per pass) dominated
    // the parse.
    if !DISABLE_MATCHLESS_FAST_PATH.load(Ordering::Relaxed) {
        let longest = matches
            .runs
            .iter()
            .map(|&(l, _)| l as usize)
            .max()
            .unwrap_or(0);
        // Strict matchless: not a single candidate. Relaxed matchless: only
        // trivially-short candidates (<= RELAXED_MATCHLESS_MAX_LEN == the
        // collector's length floor) and no live repeat distance. In both the
        // pricing passes resolve to all-literals — accidental 4-byte
        // hash-collision matches on incompressible data can never beat four
        // literals, and a dead repeat cache means no beneficial cached-distance
        // match either — so skipping the DP is byte-identical (proven by
        // `DISABLE_MATCHLESS_FAST_PATH` + the matchless_fast_path_is_byte_identical
        // test). Random data has ~10^-4 4-byte collisions per position, so this
        // fires for essentially every block there and recovers the DP cost
        // otherwise spent over noise.
        let strict = matches.runs.is_empty();
        // A 2- or 3-byte candidate is a *priced* option now (the parse takes
        // it where `SlotPricer` finds it cheaper than the literals it covers),
        // so the relaxed gate must exclude blocks that hold one.
        let has_short = matches.runs.iter().any(|&(l, _)| l < 4);
        let relaxed = !strict
            && !has_short
            && longest <= RELAXED_MATCHLESS_MAX_LEN
            && state.reps.iter().all(|&r| r == 0);
        if strict || relaxed {
            let span = block.end - block.start;
            let mut all_literal = true;
            if strict {
                // With no live cached distance the repeat probes are no-ops at
                // every position, so the all-literal conclusion needs no
                // per-position check at all — the common case on incompressible
                // data (no match has ever been emitted, so the entry reps stay
                // zero from the member head). A live rep re-arms the
                // per-position probe loop, which the pricing pass would also run.
                let reps_live = state.reps.iter().any(|&r| r != 0);
                all_literal = !reps_live;
                if reps_live {
                    'probe: for index in 0..span {
                        let pos = block.start + index;
                        let max_distance = pos.min(window);
                        let max_length = (block.end - pos).min(max_match);
                        if max_distance == 0 || max_length < 4 {
                            continue;
                        }
                        // Literals leave the distance memory untouched, so the reps
                        // here are the block-entry reps at every position, exactly
                        // what the pricing pass would probe with.
                        for &repeat in state.reps.iter() {
                            if repeat == 0 || repeat > max_distance as u32 {
                                continue;
                            }
                            if match_length_at(combined, pos, repeat as usize, max_length) >= 4 {
                                all_literal = false;
                                break 'probe;
                            }
                        }
                    }
                }
            }
            if all_literal {
                #[cfg(test)]
                super::super::super::MATCHLESS_FAST_PATH_USES.fetch_add(1, Ordering::Relaxed);
                let mut symbols = Vec::with_capacity(span);
                for index in 0..span {
                    symbols.push(Symbol::Literal(combined[block.start + index]));
                }
                // Literals leave the repeat cache and last-length exactly as
                // the pricing passes would have.
                return symbols;
            }
        }
    }

    if lazy_config() {
        let parse_started = Instant::now();
        let tokens = lazy_tokens(combined, &block, matches, state, limits);
        crate::codec::modern::lzss_huff::encoder::profile::add(
            crate::codec::modern::lzss_huff::encoder::profile::PARSE_DP,
            parse_started,
        );
        let convert_started = Instant::now();
        let (symbols, _) = convert_tokens(&tokens, combined, block, state, variant);
        crate::codec::modern::lzss_huff::encoder::profile::add(
            crate::codec::modern::lzss_huff::encoder::profile::PARSE_CONVERT,
            convert_started,
        );
        return symbols;
    }

    let initial = *state;
    let parse_started = Instant::now();
    let tokens = optimal_parse_tokens(
        combined,
        block.clone(),
        limits,
        None,
        matches,
        initial,
        arrays,
    );
    crate::codec::modern::lzss_huff::encoder::profile::add(
        crate::codec::modern::lzss_huff::encoder::profile::PARSE_DP,
        parse_started,
    );
    let convert_started = Instant::now();
    let (symbols, _) = convert_tokens(&tokens, combined, block.clone(), state, variant);
    crate::codec::modern::lzss_huff::encoder::profile::add(
        crate::codec::modern::lzss_huff::encoder::profile::PARSE_CONVERT,
        convert_started,
    );
    symbols
}
/// Whether the block parser interleaves search and parse, skipping the bytes
/// a match covers (`RAR_RS_INTERLEAVE`).
pub(crate) fn interleave_config() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        crate::tuning::var("RAR_RS_INTERLEAVE")
            .map(|value| {
                let value = value.trim();
                !(value.is_empty() || value == "0")
            })
            .unwrap_or(false)
    })
}

/// The official's main loop, fused: search one position, decide with the
/// previous position's pending match, emit, and **advance by the token length**
/// so the bytes a match covers are never searched.
///
/// WinRAR does exactly this (`FUN_140044794`: `pos += best_length` after
/// `FUN_1400478e0` parks the match), which is where its per-file advantage comes
/// from: its per-position work is no cheaper than ours, it just visits about
/// half the positions. The cost is that skipped positions are never inserted
/// into the tree, so later matches lose those candidates — the ratio price this
/// knob measures.
#[allow(clippy::too_many_arguments)] // the finder, its tables and the block's limits
pub(crate) fn interleaved_tokens(
    finder: &mut match_finder::TreeMatchFinder,
    tables: &mut ShortTables,
    chains: &mut Option<Box<super::super::collect::Chains>>,
    combined: &[u8],
    block: &std::ops::Range<usize>,
    state: &EncoderMatchState,
    limits: super::super::MatchLimits,
    chain_len: usize,
) -> Vec<(u32, u32)> {
    let window = limits.window;
    let max_match = limits.max_match;
    let min_match = min_match_config();
    let mut reps = state.reps;
    let mut last_length = state.last_length;
    // The official's three recent-occurrence tables (`+0xb1e8` byte,
    // `+0xb1f0` ushort, `+0xb1f8` u32 in `FUN_14004115c`). Its precompute pass
    // fills them for *every* position, including the ones the main loop skips,
    // which is how it keeps short-match coverage while emitting long matches
    // greedily. Insertion is one store per table, so we can afford the same.
    let mut tokens: Vec<(u32, u32)> = Vec::with_capacity(block.end - block.start);
    let mut scratch: Vec<(u32, u32)> = Vec::with_capacity(16);
    // Ablation switches, hoisted: reading the environment per position costs
    // more than what it is supposed to measure.
    let use_rep = crate::tuning::var_os("RAR_RS_NOREP").is_none();
    let use_tables = crate::tuning::var_os("RAR_RS_NOTABLES").is_none();
    let use_tree = crate::tuning::var_os("RAR_RS_NOTREE").is_none();
    // Greedy: emit the match at once instead of parking it for one position to
    // see whether the next position extends it. The official's loop is greedy
    // (`FUN_140044794`: `pos += best_len`), and the per-token search count is
    // what separates its 3.4 M searches from our 5.8 M.
    let greedy = crate::tuning::var_os("RAR_RS_GREEDY").is_some();
    let lazy2 = crate::tuning::var_os("RAR_RS_LAZY2").is_some();
    // Pick by length (nearest wins ties) instead of by estimated price: the
    // official records a candidate only when it is longer than the best so far
    // and accepts a farther one only when it is longer (`dist >> 5`).
    let pick_longest = crate::tuning::var_os("RAR_RS_PICKLONG").is_some();
    // The official refuses short matches at long distances outright: its 2-, 3-
    // and 4-byte chains are only ever read inside 0x100 / 0x2000 / 0x40000 (see
    // the gates in `FUN_140044794`). Its 5-byte chain is what reaches the far
    // distances, so a match of five or more bytes needs no gate.
    let length_gate = crate::tuning::var_os("RAR_RS_LENGATE").is_some();
    // `RAR_RS_FUSED_CHAIN=<depth>`: take the long candidates from the
    // official's 5-byte hash chains instead of the BT4 tree. The chain walk is
    // bounded and exits as soon as the distance passes the best accepted one,
    // which is the whole difference between the tree's per-position descent and
    // the original's `FUN_1400468d4`.
    let fused_chain = crate::tuning::var("RAR_RS_FUSED_CHAIN")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    if fused_chain > 0 && chains.is_none() {
        *chains = Some(Box::new(super::super::collect::Chains::new()));
    }
    if let Some(chain) = chains.as_mut() {
        chain.prepare(combined.len(), window);
    }
    let fused_cut = crate::tuning::var("RAR_RS_FUSED_CUT")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(chain_len);
    // The official precomputes the short-match tables for the whole window
    // before searching; keeping the two `last` maps hot in L2 is the point of
    // doing the pass separately instead of on the way through the loop.
    if use_tables {
        tables.prepare(combined, block);
    }
    let mut pos = block.start;
    // The previous position's match, deferred one step: the official calls this
    // `+0x300dc` / `+0x300d0`.
    let mut pending: Option<(u32, u32)> = None;
    while pos < block.end {
        super::super::super::profile::count(super::super::super::profile::POS, 1);
        let max_distance = pos.min(window);
        let available = (block.end - pos).min(max_match);
        let mut best = (0u32, 0u32);
        let mut cands: Vec<(u32, u32)> = Vec::with_capacity(8);
        let offset = pos - block.start;
        if max_distance > 0 && available >= 2 && pos + 2 <= combined.len() {
            let len_limit = available.min(combined.len() - pos);
            // Short candidates first, with the official's distance bounds: a
            // 2-byte match only inside 0x100, 3 bytes inside 0x2000, each
            // demanding to be much closer than whatever is already held
            // (`dist < best_dist << 7` in the original).
            if use_tables && len_limit >= 2 {
                let distance = tables.prev2[offset] as usize;
                if distance != 0 && distance <= 0x100 && distance <= max_distance {
                    let length = match_length_at(combined, pos, distance, len_limit.min(4)) as u32;
                    if length >= 2 {
                        cands.push((length, distance as u32));
                    }
                }
            }
            if use_tables && len_limit >= 3 {
                let distance = tables.prev3[offset] as usize;
                if distance != 0
                    && distance <= 0x2000
                    && distance <= max_distance
                    && (best.0 < 2 || (distance as u64) < (best.1 as u64) << 7)
                {
                    let length = match_length_at(combined, pos, distance, len_limit.min(8)) as u32;
                    if length >= 3 {
                        cands.push((length, distance as u32));
                    }
                }
            }
            let mut chain_took = false;
            if let Some(chain) = chains.as_mut()
                && max_distance > 0
                && len_limit >= 4
            {
                // Link the positions the loop stepped over (a match's span) so
                // the history has no holes, then walk the 5-byte chain.
                super::super::super::profile::count(super::super::super::profile::SEARCH, 1);
                chain.link_through(combined, pos);
                chain.probe(
                    combined,
                    pos,
                    max_distance,
                    len_limit,
                    fused_chain,
                    &mut scratch,
                );
                for &(length, distance) in scratch.iter() {
                    if length >= 4 {
                        cands.push((length, distance));
                    }
                }
                chain_took = true;
            }
            if use_tree && !chain_took && len_limit >= 4 {
                // Prefetch the bucket we will descend in sixteen positions, as the
                // serial collector does: the fused loop keeps the short tables and
                // the emitted tokens in flight, which evicts the head table.
                if pos + 32 + 4 < combined.len() {
                    finder.prefetch_head_for(combined, pos + 32);
                }
                if pos + 16 + 4 < combined.len() {
                    finder.prefetch_node_for(combined, pos + 16);
                }
                scratch.clear();
                super::super::super::profile::count(super::super::super::profile::SEARCH, 1);
                let cut = if len_limit >= NICE_MATCH_LENGTH {
                    fused_cut
                } else {
                    fused_cut.min(4)
                };
                finder.matches(match_finder::MatchQuery {
                    input: combined,
                    pos,
                    len_limit,
                    max_distance,
                    cut,
                    out: &mut scratch,
                });
                for &(length, distance) in scratch.iter() {
                    if length_gate && (distance as usize) >= length_distance_gate(length) {
                        continue;
                    }
                    let encodable = reps.contains(&distance)
                        || length >= length_bonus(distance).saturating_add(2);
                    if encodable {
                        cands.push((length, distance));
                    }
                }
            }
            let mut pick = (1u32, 0u32);
            for &repeat in reps.iter() {
                let repeat_len = repeat as usize;
                if repeat_len == 0 || repeat_len > max_distance || repeat == best.1 {
                    continue;
                }
                let length = match_length_at(combined, pos, repeat_len, available) as u32;
                if length > pick.0 && length >= 2 {
                    pick = (length, repeat);
                }
            }
            if pick.0 > 1 {
                cands.push(pick);
            }
            // Pick by *price*, not by length: the official never takes the
            // longest candidate (`FUN_140047698`), it takes the one whose saved
            // bits beat the distance it costs.
            for &(length, distance) in cands.iter() {
                if pick_longest {
                    if length > best.0 || (length == best.0 && distance < best.1) {
                        best = (length, distance);
                    }
                    continue;
                }
                let score = (length as i64) * 8 - price_of(distance);
                let held = (best.0 as i64) * 8 - if best.0 == 0 { 0 } else { price_of(best.1) };
                if best.0 == 0 || score > held {
                    best = (length, distance);
                }
            }
        }
        // The official's rep rule (`FUN_140047698`): a distance from the cache
        // costs no distance slot, so it is taken whenever it is nearly as long
        // as the best match found (`len + 3 >= best_len`) or proportionally
        // longer (`len * 4 >= best_len * 3`). When it is one to three bytes
        // shorter, the byte it gives up is only worth it if the alternative's
        // distance is past the matching distance class (255/2047/32767).
        if best.0 >= 2 && best.0 < 12 && available >= 2 && use_rep && use_tree {
            // Only the first `best + 4` bytes can change the verdict below, so
            // the scan stops there: a rep match is often thousands of bytes long
            // and comparing all of it costs more than the whole decision.
            let len_limit = available.min(combined.len() - pos).min(best.0 as usize + 4);
            let mut rep_len = 0u32;
            let mut rep_dist = 0u32;
            for &distance in reps.iter().take(4) {
                let distance = distance as usize;
                if distance == 0 || distance > max_distance || distance > pos {
                    continue;
                }
                let length = match_length_at(combined, pos, distance, len_limit) as u32;
                if length <= 1 || !(length + 3 >= best.0 || best.0 * 3 <= length * 4) {
                    continue;
                }
                if (length + 1 == best.0 && best.1 <= 0xff)
                    || (length + 2 == best.0 && best.1 <= 0x7ff)
                    || (length + 3 == best.0 && best.1 <= 0x7fff)
                {
                    continue;
                }
                if length > rep_len {
                    rep_len = length;
                    rep_dist = distance as u32;
                }
            }
            if rep_len > 0 {
                best = (rep_len, rep_dist);
            }
        }
        // Undo the match the previous position was holding, if this one beats
        // it: emit that byte as a literal and keep this match pending. That is
        // the whole of the official's laziness.
        if let Some((pending_len, pending_dist)) = pending
            && best.0 >= 2
            && best.0 > pending_len
            && if lazy2 {
                // Official FUN_14004600c: a cached (free) distance is emitted at
                // once; otherwise the deferred match is dropped only when the
                // new one is clearly longer (`best_len + 1 < len`), or near
                // enough to pay for it (`dist * 4 < best_dist`), and never when
                // it is more than 128x farther.
                !reps.contains(&pending_dist)
                    && (best.1 as u64) <= (pending_dist as u64) * 128
                    && (pending_len + 1 < best.0 || (best.1 as u64) * 4 < pending_dist as u64)
            } else {
                !extends_at(combined, pos, pending_len, pending_dist)
            }
        {
            tokens.push((0, u32::from(combined[pos - 1])));
            pending = Some(best);
            pos += 1;
            continue;
        }
        let best = if best.0 >= min_match { best } else { (0, 0) };
        match pending.take() {
            Some((length, distance)) => {
                tokens.push((length, distance));
                if !(distance == reps[0] && length == last_length) {
                    if let Some(index) = reps.iter().position(|&d| d == distance) {
                        reps[..=index].rotate_right(1);
                    } else {
                        reps.rotate_right(1);
                    }
                    reps[0] = distance;
                    last_length = length;
                }
                // Skip the bytes the match covers (the official's `pos += len`);
                // the match started at `pos - 1`, where it was parked.
                pos = pos - 1 + length as usize;
                debug_assert!(pos <= block.end, "parked match overran its block");
            }
            None => {
                if best.0 >= 2 && greedy {
                    // Emit now: the parked form would visit the next position
                    // only to re-derive the same match and then skip it.
                    let (length, distance) = best;
                    tokens.push(best);
                    if !(distance == reps[0] && length == last_length) {
                        if let Some(index) = reps.iter().position(|&d| d == distance) {
                            reps[..=index].rotate_right(1);
                        } else {
                            reps.rotate_right(1);
                        }
                        reps[0] = distance;
                        last_length = length;
                    }
                    pos += length as usize;
                } else if best.0 >= 2 {
                    pending = Some(best);
                    pos += 1;
                } else {
                    tokens.push((0, u32::from(combined[pos])));
                    pos += 1;
                }
            }
        }
    }
    if let Some((length, distance)) = pending {
        tokens.push((length, distance));
    }
    tokens
}

/// Whether the block parser runs the official's one-step lazy walk instead of
/// the price-driven DP (`RAR_RS_LAZY`).
pub(crate) fn lazy_config() -> bool {
    static LAZY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *LAZY.get_or_init(|| {
        crate::tuning::var("RAR_RS_LAZY")
            .map(|value| {
                let value = value.trim();
                !(value.is_empty() || value == "0")
            })
            .unwrap_or(false)
    })
}

/// One-step lazy walk over the block's candidates, shaped after WinRAR's
/// `FUN_1400478e0` + `FUN_140047698`: the longest candidate wins, a cached
/// distance only takes over when it is nearly as long, and the tolerances sit
/// on the distance-code boundaries (255, 2047, 32767) so a one/two/three-byte
/// shorter match is rejected only when the current best is far enough to cost
/// more than it saves.
///
/// Whether the lazy walk prefers the nearest nearly-as-long candidate
/// (`RAR_RS_LAZY_NEAR`), which is what WinRAR's distance rules encode. Off
/// by default: over a candidate list ordered by length it costs ratio (measured
/// 49.27 % -> 50.18 % on ntoskrnl m3), because the nearest report is usually a
/// four-byte one.
pub(crate) fn near_first() -> bool {
    static NEAR: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *NEAR.get_or_init(|| {
        crate::tuning::var("RAR_RS_LAZY_NEAR")
            .map(|value| {
                let value = value.trim();
                !(value.is_empty() || value == "0")
            })
            .unwrap_or(false)
    })
}

/// One-step lazy walk over the block's candidates, shaped after WinRAR's
/// `FUN_1400478e0` + `FUN_140047698`: the longest candidate wins, a cached
/// distance only takes over when it is nearly as long, and the tolerances sit
/// on the distance-code boundaries (255, 2047, 32767) so a one/two/three-byte
/// shorter match is rejected only when the current best is far enough to cost
/// more than it saves.
///
/// This exists as a measurement of the official's parse, not as a candidate
/// default: the DP buys 3.5 pp of ratio for ~0.8 s, and the lazy walk needs a
/// candidate set ordered by distance class to be worth revisiting (ADR 0011).
pub(crate) fn lazy_tokens(
    combined: &[u8],
    block: &std::ops::Range<usize>,
    matches: &BlockMatches,
    state: &EncoderMatchState,
    limits: super::super::MatchLimits,
) -> Vec<(u32, u32)> {
    let window = limits.window;
    let max_match = limits.max_match;
    let mut reps = state.reps;
    let mut last_length = state.last_length;
    let mut tokens: Vec<(u32, u32)> = Vec::with_capacity(block.end - block.start);
    let mut pos = block.start;
    while pos < block.end {
        let max_distance = pos.min(window);
        let max_length = (block.end - pos).min(max_match);
        let mut best = (0u32, 0u32);
        if max_distance > 0 && max_length >= 4 {
            for &(length, distance) in matches.at(pos - block.start) {
                // A fresh distance must still be long enough to pay for its
                // distance code, which is what `convert_tokens` demands.
                let encodable =
                    reps.contains(&distance) || length >= length_bonus(distance).saturating_add(2);
                if encodable && length > best.0 {
                    best = (length, distance);
                }
            }
            if near_first() {
                // WinRAR's parse prefers the nearest candidate that is
                // nearly as long, but only when one qualifies: falling back
                // to the longest is what keeps a strict tolerance from
                // turning a real match into a literal.
                let longest = best;
                best = (0, 0);
                for &(length, distance) in matches.at(pos - block.start) {
                    let encodable = reps.contains(&distance)
                        || length >= length_bonus(distance).saturating_add(2);
                    if !encodable {
                        continue;
                    }
                    if length * 4 >= longest.0 * 3 || length.saturating_add(3) >= longest.0 {
                        best = (length, distance);
                        break;
                    }
                }
                if best.0 == 0 {
                    best = longest;
                }
            }
            let mut pick = (1u32, 0u32);
            for &repeat in reps.iter() {
                let repeat_len = repeat as usize;
                if repeat_len == 0 || repeat_len > max_distance || repeat == best.1 {
                    continue;
                }
                let length = match_length_at(combined, pos, repeat_len, max_length) as u32;
                let near_enough = best.0.saturating_sub(3) <= length || best.0 * 3 <= length * 4;
                let cheaper = (length + 1 != best.0 || best.1 > 0xff)
                    && (length + 2 != best.0 || best.1 > 0x7ff)
                    && (length + 3 != best.0 || best.1 > 0x7fff);
                if near_enough && cheaper && length > pick.0 {
                    pick = (length, repeat);
                }
            }
            if pick.0 > 1 {
                best = pick;
            }
        }
        if best.0 >= 2 {
            tokens.push(best);
            // Mirror the cache update `convert_tokens` applies, so the rule
            // above sees the cache the emission will.
            if !(best.1 == reps[0] && best.0 == last_length) {
                if let Some(index) = reps.iter().position(|&d| d == best.1) {
                    reps[..=index].rotate_right(1);
                } else {
                    reps.rotate_right(1);
                }
                reps[0] = best.1;
                last_length = best.0;
            }
            pos += best.0 as usize;
        } else {
            tokens.push((0, combined[pos] as u32));
            pos += 1;
        }
    }
    tokens
}
