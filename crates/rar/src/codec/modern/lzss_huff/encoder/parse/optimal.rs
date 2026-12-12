//! The symbol parsers: the fast/lazy walker and the price-driven optimal parse.
//!
//! Both share the match finders (hash chain, BT4 tree, sampled long range) and
//! emit the [`Symbol`] stream consumed by [`super::super::emit`]; the emitted
//! grouping lives in [`super::block`], the candidate collection in
//! [`super::collect`].

pub(super) use super::super::max_block_size;
pub(crate) use super::super::*;

#[cfg(feature = "parallel")]
pub(super) use std::sync::atomic::AtomicBool;
pub(super) use std::sync::atomic::Ordering;

#[cfg(any(feature = "parallel", test))]
pub(super) use super::super::super::MAX_CODE_LENGTH;
pub(super) use super::super::super::{
    HUFF_DC, HUFF_DCX, HUFF_LDC, HUFF_NC, HUFF_RC, SYM_CACHE_BASE, SYM_MATCH_BASE, SYM_REPEAT,
};
#[cfg(feature = "parallel")]
pub(super) use super::super::emit::ensure_nonzero;
pub(super) use super::super::emit::{
    apply_length_bonus, cache_find, cache_push, cache_touch, encode_distance_slot,
    encode_length_slot, remove_length_bonus,
};
pub(super) use super::super::profile;
pub(super) use super::collect::{
    BlockMatches, BlockSource, DISABLE_MATCHLESS_FAST_PATH, FAST_RECOVER_INTERVAL,
    NICE_MATCH_LENGTH, RELAXED_MATCHLESS_MAX_LEN, SearchState, ShortFinder, collect_block_matches,
    match_length_at,
};
#[cfg(feature = "parallel")]
pub(super) use crate::codec::common::huffman::build_code_lengths_from_freqs;
pub(super) use crate::codec::common::match_finder::MatchFinder;
pub(super) use crate::version::ArchiveVersion;
pub(super) use std::time::Instant;

/// Fresh-frame tail seeding shape from the MT worker path (issue 12): the
/// newest `MT_NEAR_TIGHT_FRONTIER` tail bytes are seeded densely, and the
/// older tail up to `near_window_max()` at `MT_FAR_SEED_STRIDE` with a shorter
/// descent budget. Matched copies anchor on the first seeded source position
/// within a few bytes of the copy start, so the stride preserves the far
/// reach at a fraction of the insert cost. (Dormant since the MT workers
/// moved to the low-step chain tier — the `lr_shared` gate that fed the
/// stride never fires on the remaining sequential-only callers; the shape is
/// kept for the record.)
const MT_NEAR_TIGHT_FRONTIER: usize = 2 * 1024 * 1024;
const MT_FAR_SEED_STRIDE: usize = 16;
const MT_FAR_SEED_CHAIN: usize = 2;

/// Find matches for `chunk`, searching against `state.tail` as lookbehind.
/// Advances `state` so a following chunk/file continues the LZ window.
/// When `long_range` is set, distances beyond the near window are found
/// through the sampled long-range history (WinRAR `-mcl` semantics).
pub(crate) fn find_matches_with_tail(
    state: &mut EncoderState,
    chunk: &[u8],
    chain_len: usize,
    lazy_thresh: usize,
    max_match: usize,
    window: usize,
    long_range: bool,
) -> Vec<Symbol> {
    let tail_len = state.tail.len();
    let mut combined = Vec::with_capacity(tail_len + chunk.len());
    combined.extend_from_slice(&state.tail);
    combined.extend_from_slice(chunk);

    let mut finder = MatchFinder::new(&combined, 2, max_match, chain_len, window);
    for pos in 0..tail_len {
        finder.insert(pos);
    }

    // Borrow the long-range state read-only for the search; the history
    // is only updated (mutably) after the symbol stream is produced.
    let lr = if long_range {
        let lr = state
            .long_range
            .get_or_insert_with(|| match_finder::LongRange::new(window));
        // The near finder covers distances up to tail + chunk; long-range
        // candidates only matter beyond that.
        let near_max = tail_len + chunk.len();
        Some((&*lr, near_max, lr.total_pushed()))
    } else {
        None
    };

    let mut dist_cache = state.dist_cache;
    let mut last_length = state.last_length;
    let symbols = find_matches_in_range(
        &combined,
        &mut finder,
        tail_len,
        combined.len(),
        lazy_thresh,
        &mut dist_cache,
        &mut last_length,
        max_match,
        lr,
    );

    if long_range && let Some(lr) = state.long_range.as_mut() {
        lr.push(chunk);
    }

    // The near window (tail) only needs to cover short-distance matches:
    // longer distances come from the sampled long-range history. Capping
    // the tail keeps the per-chunk rebuild cost (inserting the whole
    // tail into the hash chain) bounded instead of O(window) per chunk.
    let keep = window.min(near_window_max()).min(combined.len());
    state.tail = combined[combined.len() - keep..].to_vec();
    state.dist_cache = dist_cache;
    state.last_length = last_length;
    symbols
}

mod priced;
#[cfg(feature = "parallel")]
mod row_index;
mod tail;
mod walk;
#[cfg(feature = "parallel")]
mod windowed;

pub(crate) use priced::*;
#[cfg(feature = "parallel")]
pub(crate) use row_index::*;
pub(crate) use tail::*;
pub(crate) use walk::*;
#[cfg(feature = "parallel")]
pub(crate) use windowed::*;

/// Match-finding loop over `data[start..end]` with a distance cache.
/// `lr` (when present) adds long-range candidates from the sampled
/// history: `(long_range, near_max)` where `near_max` is the largest
/// distance the near finder can produce (tail + chunk), so long-range
/// hits are only considered beyond it.
///
/// The argument list keeps its `too_many_arguments` allow on purpose: unlike
/// the block parser's clump, it mixes the two mutable decoder registers
/// (`dist_cache` / `last_length`, borrowed as disjoint fields of the encoder
/// state by both callers) with the search limits, so bundling what is left
/// would have to move those registers into a struct and change the callers'
/// data flow for one allow.
#[allow(clippy::too_many_arguments)]
pub(crate) fn find_matches_in_range(
    data: &[u8],
    finder: &mut MatchFinder<'_>,
    start: usize,
    end: usize,
    lazy_thresh: usize,
    dist_cache: &mut [u32; DIST_CACHE_SIZE],
    last_length: &mut u32,
    max_match: usize,
    // Long-range probe: (table, near_max, anchor). Anchor is the absolute
    // stream position of data[start]; sequential callers pass the history total
    // total pushed length, parallel workers pass their slice's absolute start.
    lr: Option<(&match_finder::LongRange, usize, usize)>,
) -> Vec<Symbol> {
    let mut symbols = Vec::with_capacity(end - start);
    let mut pos = start;

    // After this many consecutive non-matching positions the finder
    // switches to fast mode: every position is still inserted into the
    // hash chain (the window stays complete for later matches), the
    // literal is emitted directly, and only the sampled long-range table
    // is probed (on its 16-byte grid). Incompressible runs (random data,
    // media) then cost one hash insertion per byte instead of a full
    // match attempt with its cache-missing random accesses, while the
    // distant repeats that justify the compression pass are still found.
    let mut no_match_run = 0usize;
    let mut fast = false;

    while pos < end {
        let (mut dist, mut length) = if fast {
            finder.insert(pos);
            let mut d = 0usize;
            let mut l = 0usize;
            // Periodic recovery: a full search every FAST_RECOVER_INTERVAL
            // positions even in fast mode.
            if (pos & (FAST_RECOVER_INTERVAL - 1)) == 0 {
                (d, l) = finder.find_match_cached(pos, dist_cache);
            }
            if let Some((long_range, near_max, anchor)) = lr
                && pos + 4 <= end
                && (pos & (match_finder::LONG_RANGE_STEP - 1)) == 0
            {
                let chunk_off = pos - start;
                if let Some((ld, ll)) = long_range.find_from(
                    &data[start..end],
                    chunk_off,
                    anchor,
                    near_max + 1,
                    max_match,
                ) && ll > l
                {
                    d = ld as usize;
                    l = ll;
                }
            }
            (d, l)
        } else {
            let (mut d, mut l) = finder.find_match_cached(pos, dist_cache);

            // Long-range candidate: only when the near window found
            // nothing useful (a good near match is never worse than a
            // far one).
            if let Some((long_range, near_max, anchor)) = lr
                && l < 64
                && pos + 4 <= end
            {
                let chunk_off = pos - start;
                if let Some((ld, ll)) = long_range.find_from(
                    &data[start..end],
                    chunk_off,
                    anchor,
                    near_max + 1,
                    max_match,
                ) && ll > l
                {
                    d = ld as usize;
                    l = ll;
                }
            }
            (d, l)
        };

        if dist > 0 && lazy_thresh > 0 && length < lazy_thresh && pos + 1 < end {
            let (dist2, length2) = finder.find_match_cached(pos + 1, dist_cache);
            if length2 > length {
                symbols.push(Symbol::Literal(data[pos]));
                *last_length = 0;
                pos += 1;
                dist = dist2;
                length = length2;
            }
        }

        if dist > 0 {
            if fast {
                // A match (long-range) resumes full matching.
                fast = false;
                no_match_run = 0;
            }
            let cache_idx = cache_find(dist_cache, dist as u32);
            if let Some(idx) = cache_idx {
                if idx == 0 && length as u32 == *last_length && *last_length > 0 {
                    symbols.push(Symbol::Repeat);
                } else {
                    symbols.push(Symbol::CacheRef {
                        index: idx,
                        length: length as u32,
                    });
                    *last_length = length as u32;
                }
                cache_touch(dist_cache, idx);
            } else {
                let raw_length = remove_length_bonus(length as u32, dist as u32);
                if raw_length >= 2 {
                    symbols.push(Symbol::Match {
                        distance: dist as u32,
                        length: raw_length,
                    });
                    cache_push(dist_cache, dist as u32);
                    *last_length = apply_length_bonus(raw_length, dist as u32);
                } else {
                    for i in 0..length {
                        symbols.push(Symbol::Literal(data[pos + i]));
                        finder.insert(pos + i);
                    }
                    *last_length = 0;
                    pos += length;
                    continue;
                }
            }

            for i in 1..length {
                finder.insert(pos + i);
            }
            pos += length;
        } else {
            symbols.push(Symbol::Literal(data[pos]));
            *last_length = 0;
            no_match_run += 1;
            if !fast && no_match_run >= FAST_MODE_AFTER {
                fast = true;
            }
            pos += 1;
        }
    }

    symbols
}
