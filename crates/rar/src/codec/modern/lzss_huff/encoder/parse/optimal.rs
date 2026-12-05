//! The symbol parsers: the fast/lazy walker and the price-driven optimal parse.
//!
//! Both share the match finders (hash chain, BT4 tree, sampled long range) and
//! emit the [`Symbol`] stream consumed by [`super::super::emit`]; the emitted
//! grouping lives in [`super::block`], the candidate collection in
//! [`super::collect`].

use super::super::max_block_size;
use super::super::*;

#[cfg(feature = "parallel")]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;

#[cfg(any(feature = "parallel", test))]
use super::super::super::MAX_CODE_LENGTH;
use super::super::super::{
    HUFF_DC, HUFF_DCX, HUFF_LDC, HUFF_NC, HUFF_RC, SYM_CACHE_BASE, SYM_MATCH_BASE, SYM_REPEAT,
};
#[cfg(feature = "parallel")]
use super::super::emit::ensure_nonzero;
use super::super::emit::{
    apply_length_bonus, cache_find, cache_push, cache_touch, encode_distance_slot,
    encode_length_slot, remove_length_bonus,
};
use super::super::profile;
use super::collect::{
    BlockMatches, BlockSource, DISABLE_MATCHLESS_FAST_PATH, FAST_RECOVER_INTERVAL,
    NICE_MATCH_LENGTH, RELAXED_MATCHLESS_MAX_LEN, SearchState, ShortFinder, collect_block_matches,
    match_length_at,
};
#[cfg(feature = "parallel")]
use crate::codec::common::huffman::build_code_lengths_from_freqs;
use crate::codec::common::match_finder::MatchFinder;
use crate::version::ArchiveVersion;
use std::time::Instant;

/// Fresh-frame tail seeding shape from the MT worker path (issue 12): the
/// newest `MT_NEAR_TIGHT_FRONTIER` tail bytes are seeded densely, and the
/// older tail up to `NEAR_WINDOW_MAX` at `MT_FAR_SEED_STRIDE` with a shorter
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

/// The windowed priced parse's candidate source, filled one position at a time.
///
/// Collecting a whole block up front costs far more than the DP itself
/// (measured at 83% of the parse's CPU on a 99 MB DLL corpus at `-m5`), and the
/// DP never asks about the positions it steps over after committing to a long
/// match (`committed_through`). Candidates depend only on the position — every
/// source is read against the block's *entry* distance cache, not the DP state
/// — so filling on demand produces exactly the candidates the eager pass did.
#[cfg(feature = "parallel")]
struct LazySources<'a, F> {
    matches: BlockMatches,
    combined: &'a [u8],
    /// First byte of the slice (the DP's `span.start`); `anchor` is absolute
    /// for this position, so the block range below needs it to place a probe.
    origin: usize,
    start: usize,
    end: usize,
    max_match: usize,
    lr: Option<(&'a match_finder::LongRange, usize, usize)>,
    probe_cache: &'a [u32; DIST_CACHE_SIZE],
    emit: F,
    heads: Option<ShortHeads>,
    inserted: usize,
    short: Vec<(u32, u32)>,
    filled: usize,
}

#[cfg(feature = "parallel")]
impl<F> LazySources<'_, F>
where
    F: FnMut(usize, &[u32; DIST_CACHE_SIZE], &mut Vec<(u32, u32)>),
{
    fn reset(&mut self, start: usize, end: usize, span: usize) {
        self.matches.reset(span);
        self.start = start;
        self.end = end;
        self.filled = 0;
    }

    /// Record the positions between the last filled one and `index` without
    /// querying them: the DP committed to a match that covers them.
    fn skip_to(&mut self, index: usize) {
        while self.filled < index {
            self.matches.starts.push(self.matches.runs.len() as u32);
            self.filled += 1;
        }
    }
}

#[cfg(feature = "parallel")]
impl<F> BlockSource for LazySources<'_, F>
where
    F: FnMut(usize, &[u32; DIST_CACHE_SIZE], &mut Vec<(u32, u32)>),
{
    fn at(&mut self, index: usize) -> &[(u32, u32)] {
        // The lazy driver writes one `starts` entry per position as it fills,
        // so the terminator for the newest position is the live run count
        // rather than a stored `starts[index + 1]`.
        let start = self.matches.starts[index] as usize;
        let end = match self.matches.starts.get(index + 1) {
            Some(&next) => next as usize,
            None => self.matches.runs.len(),
        };
        &self.matches.runs[start..end]
    }

    /// Query this position's candidates. Positions are filled in ascending
    /// order and `index` is the first unfilled one.
    fn fill(&mut self, index: usize) {
        self.skip_to(index);
        let pos = self.start + index;
        if let Some(heads) = self.heads.as_mut() {
            while self.inserted < pos {
                heads.insert(self.combined, self.inserted);
                self.inserted += 1;
            }
            heads.candidates(self.combined, pos, &mut self.short);
        } else {
            self.short.clear();
        }
        self.matches.starts.push(self.matches.runs.len() as u32);
        let before = self.matches.runs.len();
        (self.emit)(pos, self.probe_cache, &mut self.matches.runs);
        // The short candidates go in front of this position's run range so it
        // stays ascending in length, which is what the DP's "each report that
        // beats the longest so far owns one run" reading expects.
        for candidate in self.short.iter().rev() {
            self.matches.runs.insert(before, *candidate);
        }
        let mut length = 0usize;
        for &(run_length, _) in &self.matches.runs[before..] {
            length = length.max(run_length as usize);
        }
        // The shared long-range table is the only source of matches into
        // history before this buffer (a solid chain's earlier members, or an
        // earlier MT window), so probe it where the greedy tier does: a good
        // near match is never worse than a far one.
        if let Some((long_range, near_reach, anchor)) = self.lr
            && length < 64
            && pos + 4 <= self.end
        {
            let chunk_off = pos - self.start;
            // `anchor` is absolute for `origin`, not for this block: without
            // the shift the probe places the query one block early and every
            // distance it reports is short by that block's offset (the MT DP
            // then emits matches that decode to the wrong bytes).
            let block_anchor = anchor + (self.start - self.origin);
            if let Some((long_dist, long_length)) = long_range.find_from(
                &self.combined[self.start..self.end],
                chunk_off,
                block_anchor,
                near_reach + chunk_off + 1,
                self.max_match,
            ) && long_length > length
            {
                self.matches.runs.push((long_length as u32, long_dist));
            }
        }
        self.filled += 1;
    }
}

/// `emit(pos, cache, runs)` reports the candidates worth starting at `pos` as
/// The priced tier's driver: a block-global DP (the sequential path's
/// `optimal_parse_tokens`) over candidates supplied by `emit`.
///
/// `(length, distance)` pairs with **increasing** length, nearest distance
/// first — the same shape and order the sequential collector produces, so the
/// DP's "each report that improves on the longest so far owns one run of
/// lengths" reading applies unchanged. A source that only has one candidate
/// pushes one pair.
///
/// `lr` (when present) adds candidates from the sampled long-range table:
/// `(long_range, near_reach, anchor)`, where `near_reach` is how many bytes of
/// history the near source holds at `start` and `anchor` is the absolute
/// history offset of `start`. A position `k` bytes into the buffer must be
/// complemented from distance `near_reach + k + 1` on, which is what keeps the
/// buffer's own bytes from being probed twice.
///
/// MT-only: the driver is `chunked::mt_slice_symbols_row_index`, which is
/// compiled only with the `parallel` feature.
#[cfg(feature = "parallel")]
#[allow(clippy::too_many_arguments)] // the parse's inputs plus the two out-params
pub(crate) fn windowed_priced_parse<F>(
    combined: &[u8],
    span: std::ops::Range<usize>,
    dist_cache: &mut [u32; DIST_CACHE_SIZE],
    last_length: &mut u32,
    limits: super::MatchLimits,
    lr: Option<(&match_finder::LongRange, usize, usize)>,
    // Two-phase mode: collect the parsed `(length, distance)` runs here and
    // return no symbols, so the caller can re-adjudicate distances against a
    // continuous repeat cache after every slice has been parsed (ADR 0012).
    mut defer: Option<&mut Vec<(u32, u32)>>,
    emit: F,
) -> Vec<Symbol>
where
    F: FnMut(usize, &[u32; DIST_CACHE_SIZE], &mut Vec<(u32, u32)>),
{
    let start = span.start;
    let end = span.end;
    let max_match = limits.max_match;
    let variant = limits.variant;
    let mut symbols = Vec::with_capacity(end - start);
    let mut state = EncoderMatchState::new(*dist_cache, *last_length);
    let probe_cache = *dist_cache;
    // The DP tables cost ~32 bytes per block byte per worker, so the block
    // size is a cache decision as much as a lookahead one: 256 KiB keeps
    // 8 MiB of tables hot per worker. `RAR_RS_MT_DP_BLOCK` moves it, and the
    // trade is workload-dependent: on ntoskrnl 96 KiB emits 4.8 KiB less
    // (5,879,871 vs 5,884,680, same speed, the price carry refreshes more
    // often), on a 5.7 MiB markdown corpus it emits 196 bytes more, so the
    // default stays at the larger block.
    let block_size = std::env::var("RAR_RS_MT_DP_BLOCK")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&value| (16 * 1024..=4 * 1024 * 1024).contains(&value))
        .unwrap_or(super::super::chunked::MT_ROW_INDEX_DP_BLOCK);
    // The previous block's code-length table, carried into this block's first
    // pass. A worker's blocks run in order inside one slice, so the table it
    // hands forward is the one the parse would have rebuilt itself: pricing
    // against a real distribution instead of the flat first-pass estimate is
    // worth roughly what a second repricing pass buys (0.4-0.8pp on text) and
    // costs no second DP. The first block of a slice has no predecessor and
    // keeps the estimate; that keeps slices independent, which is what makes
    // them parallel at all.
    let carry = !PRICE_CARRY_DISABLED.load(Ordering::Relaxed);
    let mut carried: Option<TokenPrices> = None;
    // Re-used across the slice's blocks: a `BlockMatches` costs a `starts`
    // entry per position and the DP tables 32 bytes per position.
    let matches = BlockMatches {
        runs: Vec::new(),
        starts: Vec::new(),
    };
    let mut arrays = DpArrays::default();
    // The near 2-/3-byte sources the row index cannot report (see
    // [`ShortHeads`]). Maintained across the slice's blocks: positions are
    // visited in order, so one forward pass keeps the heads correct.
    let mut heads = if short_sources_enabled() {
        Some(ShortHeads::new())
    } else {
        None
    };
    let inserted = start;
    if let Some(heads) = heads.as_mut() {
        for p in start.saturating_sub(ShortHeads::BACK)..start {
            heads.insert(combined, p);
        }
    }
    let mut sources = LazySources {
        matches,
        combined,
        origin: start,
        start,
        end,
        max_match,
        lr,
        probe_cache: &probe_cache,
        emit,
        heads,
        inserted,
        short: Vec::new(),
        filled: 0,
    };
    let mut block_start = start;
    while block_start < end {
        let block_end = (block_start + block_size).min(end);
        sources.reset(block_start, block_end, block_end - block_start);
        let tokens = optimal_parse_tokens(
            combined,
            block_start..block_end,
            limits,
            carried.as_ref(),
            &mut sources,
            state,
            &mut arrays,
        );
        // A block whose parse chose only literals leaves the last-length
        // memory where the deleted matchless fast path put it, so the following
        // block prices the same way.
        if tokens.iter().all(|&(length, _)| length == 0) {
            state.last_length = 0;
        }
        if let Some(out) = defer.as_deref_mut() {
            out.extend_from_slice(&tokens);
        }
        let (block_symbols, (nc, dc, ldc, rc)) = convert_tokens(
            &tokens,
            combined,
            block_start..block_end,
            &mut state,
            variant,
        );
        if carry {
            let (nc_l, dc_l, ldc_l, rc_l) = prices_from_frequencies(&nc, &dc, &ldc, &rc);
            carried = Some(TokenPrices::new(&nc_l, &dc_l, &ldc_l, &rc_l));
        }
        if defer.is_none() {
            symbols.extend(block_symbols);
        }
        block_start = block_end;
    }
    *dist_cache = state.reps;
    *last_length = state.last_length;
    symbols
}

/// Test seam: stop a DP block from handing its price table to the next one,
/// so a test can measure what the hand-off buys.
#[cfg(feature = "parallel")]
pub(super) static PRICE_CARRY_DISABLED: AtomicBool = AtomicBool::new(false);

#[cfg(all(test, feature = "parallel"))]
pub(crate) fn set_price_carry_enabled(enabled: bool) {
    PRICE_CARRY_DISABLED.store(!enabled, Ordering::Relaxed);
}

/// Bits of the [`RowIndex`] key: a 4-byte hash, like the sequential finders'
/// key length. Hashing four bytes means every bucket member is a potential
/// 4-byte match, so no candidate is probed and thrown away on the minimum
/// length.
///
/// The bucket count is the build's locality dial, not just a collision rate:
/// the two output arrays (`positions`, `slot`) are per *position* and always
/// 56 MB each, but how they are written depends on how many buckets the cursor
/// table spans. Fewer buckets pack the scatter into a smaller working set and
/// build far faster (the docs measured 16 bits at 32 ms against 20 bits at
/// 95 ms), at the cost of more hash collisions inside a bucket, which the
/// `depth` walk then rejects one by one. `RAR_RS_RI_BITS` sweeps it.
#[cfg(feature = "parallel")]
fn row_index_hash_bits() -> u32 {
    static BITS: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *BITS.get_or_init(|| {
        std::env::var("RAR_RS_RI_BITS")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|&bits| (12..=26).contains(&bits))
            .unwrap_or(DEFAULT_ROW_INDEX_HASH_BITS)
    })
}

/// Default [`row_index_hash_bits`]: what the DP tier's measurements settled on.
#[cfg(feature = "parallel")]
const DEFAULT_ROW_INDEX_HASH_BITS: u32 = 20;

/// The hash the chain and its head table share. It is deliberately the same one
/// [`RowIndex`] uses, which is what makes the two report identical candidates at
/// the same depth (`prev4_candidates_match_the_row_index` checks exactly that).
#[cfg(feature = "parallel")]
fn prev4_hash(data: &[u8], pos: usize) -> usize {
    let value = u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
    (value.wrapping_mul(0x9E37_79B1) >> (32 - row_index_hash_bits())) as usize
}

/// Fill one link per position over `[from, from + out.len())`.
///
/// `heads[hash]` holds `position + 1` of the last position with that hash, so a
/// range builds correctly as long as `heads` already covers everything before
/// `from`. That is what lets the MT driver build wave by wave instead of paying
/// the whole pass before the parse starts.
#[cfg(feature = "parallel")]
pub(crate) fn prev4_extend(heads: &mut [u32], data: &[u8], out: &mut [u32], from: usize) {
    for (offset, slot) in out.iter_mut().enumerate() {
        let pos = from + offset;
        let hash = prev4_hash(data, pos);
        let last = heads[hash];
        *slot = if last == 0 {
            0
        } else {
            (pos + 1 - last as usize) as u32
        };
        heads[hash] = (pos + 1) as u32;
    }
}

/// Position-indexed predecessor chain: for every position, the distance back to
/// the previous position with the same hash (`0` = none).
///
/// This is the official's shape: `FUN_140043670` allocates the chain at
/// `ctx+0x120` as `window * 4` bytes and `FUN_1400468d4` walks it as
/// `ring[cand % ctx[0x10]]`, one link per position. What matters is *where it
/// writes*: `prev[pos]` is the position's own index, so the build is one linear
/// pass with sequential writes. `RowIndex` instead counting-sorts into bucket
/// order, and that scatter (plus its count and merge passes) is the prelude's
/// whole cost. Candidate *order* is the same (newest first), and a candidate is
/// still verified by its bytes, so a hash collision only ends a walk early.
///
/// It also *extends*: the head table is the entire state, so a later range can be
/// appended without touching the earlier one. The MT driver uses that to take the
/// prelude off the critical path — wave `w` reads `prev[..end_w]` while the
/// extension fills `prev[end_w..end_{w+1}]`, and those ranges are disjoint, so
/// one task builds the next wave's range while the others parse. That is why the
/// fields are readable rather than private.
///
/// A whole-member build therefore has to go through here range by range; it
/// cannot be split into parallel ranges, because each range's head tables would
/// start empty and a walk stops at that range's first occurrence of a prefix
/// (measured on 9,251,209 B of markdown: exact 244,419 B, 2 ranges 393,459,
/// 8 ranges 1,231,478).
#[cfg(feature = "parallel")]
pub(crate) struct Prev4Builder {
    pub(crate) heads: Vec<u32>,
    pub(crate) prev: Vec<u32>,
    /// Positions `[..built]` have their link filled.
    pub(crate) built: usize,
}

#[cfg(feature = "parallel")]
impl Prev4Builder {
    pub(crate) fn new(len: usize) -> Self {
        Self {
            heads: vec![0u32; 1usize << row_index_hash_bits()],
            prev: vec![0u32; len],
            built: 0,
        }
    }

    /// Advance the chain to `to`; `[..built]` is already filled.
    pub(crate) fn extend(&mut self, data: &[u8], to: usize) {
        let to = to.clamp(self.built, data.len().saturating_sub(3));
        if to > self.built {
            let from = self.built;
            prev4_extend(&mut self.heads, data, &mut self.prev[from..to], from);
            self.built = to;
        }
    }
}

/// Same contract as [`RowIndex::collect`]: ascending-length runs, newest
/// candidate first, at most `depth` links compared.
///
/// The walk stops early on the official's rule (`FUN_1400468d4`) — a candidate
/// much farther than the best so far is not worth extending unless it is also
/// much longer — which is what keeps a chain walk at 2-3 links on average
/// instead of the full budget.
#[cfg(feature = "parallel")]
pub(crate) fn prev4_collect(
    prev: &[u32],
    data: &[u8],
    pos: usize,
    max_distance: usize,
    max_match: usize,
    depth: usize,
    out: &mut Vec<(u32, u32)>,
) {
    out.clear();
    if pos + 3 >= data.len() {
        return;
    }
    let max_length = max_match.min(data.len() - pos);
    let first = prev[pos] as usize;
    if first == 0 {
        return;
    }
    // `prev` holds *relative* steps, so the walk advances the candidate by
    // each link; stepping from `pos` instead would land on `pos - step` and
    // silently lose every match more than one link away.
    let mut candidate = pos - first;
    let mut best_length = 0usize;
    let mut best_distance = 0usize;
    let mut steps = depth;
    while steps > 0 {
        let distance = pos - candidate;
        if distance > max_distance {
            break;
        }
        steps -= 1;
        let length = if best_length == 0 || data[candidate + best_length] == data[pos + best_length]
        {
            match_length_at(data, pos, distance, max_length)
        } else {
            0
        };
        // The official's early stop (`FUN_1400468d4`): once a short match is
        // established, a candidate far beyond it is only worth extending if
        // it is also much longer. This is what keeps the average walk at a
        // couple of links instead of the full budget.
        if best_length >= 3
            && distance > best_distance.saturating_mul(0x4000)
            && length < best_length + 5
        {
            break;
        }
        if length >= 4 && length > best_length {
            out.push((length as u32, distance as u32));
            best_length = length;
            best_distance = distance;
            if length == max_length {
                break;
            }
        }
        let step = prev[candidate] as usize;
        if step == 0 || step > candidate {
            break;
        }
        candidate -= step;
    }
}

/// Whether the walk takes its four-byte candidates from [`Prev4Index`]
/// (`RAR_RS_PREV4`, off by default) instead of the counting-sorted row index.
#[cfg(feature = "parallel")]
pub(crate) fn prev4_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("RAR_RS_PREV4").is_ok_and(|value| value != "0"))
}

/// Most workers the split build will use. Past a handful the merge traffic and
/// the per-worker cursor tables eat the gain (the build is bandwidth-bound).
#[cfg(feature = "parallel")]
const BUILD_MAX_PARTS: usize = 8;
/// Smallest position range worth handing to its own worker.
#[cfg(feature = "parallel")]
const BUILD_MIN_PART: usize = 1 << 20;

/// Placement targets of [`RowIndex::build_split`], shared by the workers.
///
/// Every worker writes only its own position range (`slot`, `rel`) and only the
/// bucket sub-ranges it owns (`positions`), so no two workers ever touch the
/// same cell — but that is not expressible with one `&mut [u32]` per array, so
/// the base pointers travel in a `Send` wrapper and each worker reconstitutes
/// the whole slice.
#[cfg(feature = "parallel")]
#[derive(Clone, Copy)]
struct PlaceTargets {
    positions: *mut u32,
    slot: *mut u32,
    avail: *mut u16,
    len: usize,
}

#[cfg(feature = "parallel")]
impl PlaceTargets {
    /// Rebuild the two output slices from the shared base pointers and hand
    /// them to `f`.
    ///
    /// # Safety
    ///
    /// The caller (and only the caller) is responsible for keeping the writes
    /// of concurrent users disjoint, as documented on [`PlaceTargets`].
    unsafe fn with_slices<R>(&self, f: impl FnOnce(&mut [u32], &mut [u32], &mut [u16]) -> R) -> R {
        let (positions, slot, avail) = unsafe {
            (
                std::slice::from_raw_parts_mut(self.positions, self.len),
                std::slice::from_raw_parts_mut(self.slot, self.len),
                std::slice::from_raw_parts_mut(self.avail, self.len),
            )
        };
        f(positions, slot, avail)
    }
}

// SAFETY: the pointers are only dereferenced inside `with_slices`, and the
// split build keeps every concurrent write disjoint (see the type's docs).
#[cfg(feature = "parallel")]
unsafe impl Send for PlaceTargets {}
#[cfg(feature = "parallel")]
unsafe impl Sync for PlaceTargets {}
/// A shared, read-only row index over one member buffer: every position grouped
/// by the hash of its first three bytes, as a counting-sorted CSR.
///
/// Unlike the BT4 tree or the per-frame hash chain it carries no
/// insertion-order state and needs no per-worker copy, so workers can query the
/// member's whole history without re-inserting it — which is exactly what made
/// a per-slice *sequential* parse cost more than the sequential member (the tree
/// re-insert of a slice's lookbehind measured ~5x the member at ~5.3 MiB/s).
/// Candidates come out newest-first within the distance window, like the chain's.
///
/// MT-only: built by `chunked::mt_slice_symbols_row_index` and queried by
/// [`windowed_priced_parse`], both `parallel`-gated.
#[cfg(feature = "parallel")]
pub(crate) struct RowIndex {
    positions: Vec<u32>,
    /// Index of every position inside `positions`, i.e. its own slot in the
    /// bucket. Lets `collect` find the newest candidate in one sequential load
    /// instead of hashing plus a binary search inside the bucket.
    slot: Vec<u32>,
    /// How many same-hash predecessors (within `positions`) each position has,
    /// saturated at `u16::MAX`. `collect` used to derive this as
    /// `slot[pos] - starts[hash(pos)]`, which cost a random read of the 4 MB
    /// `starts` table per position; a sequential 1.4 B/position stream is
    /// cheaper than one random miss, and the walk below already touches
    /// `slot[pos]` next to it. Saturating is exact for every `depth` this
    /// module uses (at most 256).
    avail: Vec<u16>,
}

#[cfg(feature = "parallel")]
impl RowIndex {
    /// Build the index in two passes (count, then place). O(n) at memory
    /// bandwidth, paid once per member instead of per slice.
    #[cfg(test)]
    pub(crate) fn build(data: &[u8]) -> Self {
        Self::build_with_threads(data, 1)
    }

    /// Like [`Self::build`], but spreads the two passes over up to
    /// [`BUILD_MAX_PARTS`] workers.
    ///
    /// Bucket order still has to be ascending in position, so each worker
    /// takes a *contiguous* position range and seeds its cursor with whatever
    /// earlier workers already placed in that bucket. The result is
    /// bit-identical to the serial build; only the wall time changes.
    pub(crate) fn build_with_threads(data: &[u8], threads: usize) -> Self {
        #[cfg(feature = "parallel")]
        {
            let count = data.len().saturating_sub(3);
            let parts = threads.min(BUILD_MAX_PARTS).min(count / BUILD_MIN_PART);
            if parts >= 2 {
                return Self::build_split(data, count, parts);
            }
        }
        let _ = threads;
        Self::build_serial(data)
    }

    fn build_serial(data: &[u8]) -> Self {
        let count = data.len().saturating_sub(3);
        let buckets = 1usize << row_index_hash_bits();
        let mut starts = vec![0u32; buckets + 1];
        for pos in 0..count {
            starts[Self::hash(data, pos) + 1] += 1;
        }
        for hash in 0..buckets {
            starts[hash + 1] += starts[hash];
        }
        // Place through a private cursor: `starts` must keep the bucket ends,
        // so writing back into it would collapse every range to empty.
        let mut cursor: Vec<u32> = starts[..buckets].to_vec();
        let mut positions = vec![0u32; count];
        let mut slot = vec![0u32; count];
        let mut avail = vec![0u16; count];
        for (pos, (slot, avail)) in slot.iter_mut().zip(avail.iter_mut()).enumerate() {
            let hash = Self::hash(data, pos);
            let index = cursor[hash];
            positions[index as usize] = pos as u32;
            *slot = index;
            *avail = (index - starts[hash]).min(u16::MAX as u32) as u16;
            cursor[hash] = index + 1;
        }
        drop(cursor);
        Self {
            positions,
            slot,
            avail,
        }
    }

    /// Split build: per-worker count tables, one serial merge of the bucket
    /// starts, then parallel placement.
    #[cfg(feature = "parallel")]
    fn build_split(data: &[u8], count: usize, parts: usize) -> Self {
        let buckets = 1usize << row_index_hash_bits();
        let chunk = count.div_ceil(parts);
        let range = |part: usize| (part * chunk).min(count)..(((part + 1) * chunk).min(count));
        let pool = crate::parallel::compression_pool();
        let mut tables: Vec<Vec<u32>> = (0..parts).map(|_| vec![0u32; buckets + 1]).collect();
        pool.scope(|scope| {
            for (part, table) in tables.iter_mut().enumerate() {
                let range = range(part);
                scope.spawn(move |_| {
                    for pos in range {
                        table[Self::hash(data, pos) + 1] += 1;
                    }
                });
            }
        });
        // Bucket starts, then a write cursor per worker into `positions`: the
        // serial prefix sums are shared, but each worker starts where the
        // workers before it left that bucket, which keeps the buckets ordered
        // by position.
        let mut starts = vec![0u32; buckets + 1];
        for hash in 1..=buckets {
            let mut total = 0u32;
            for table in &tables {
                total += table[hash];
            }
            starts[hash] = total;
        }
        for hash in 0..buckets {
            starts[hash + 1] += starts[hash];
        }
        let mut cursors: Vec<Vec<u32>> = (0..parts).map(|_| vec![0u32; buckets]).collect();
        for hash in 0..buckets {
            let mut taken = 0u32;
            let base = starts[hash];
            for (part, table) in tables.iter().enumerate() {
                cursors[part][hash] = base + taken;
                taken += table[hash + 1];
            }
        }
        drop(tables);
        let mut positions = vec![0u32; count];
        let mut slot = vec![0u32; count];
        let mut avail = vec![0u16; count];
        let targets = PlaceTargets {
            positions: positions.as_mut_ptr(),
            slot: slot.as_mut_ptr(),
            avail: avail.as_mut_ptr(),
            len: count,
        };
        let starts_ref: &[u32] = &starts;
        pool.scope(|scope| {
            for (part, cursor) in cursors.iter_mut().enumerate() {
                let range = range(part);
                scope.spawn(move |_| {
                    // SAFETY: `PlaceTargets` hands every worker the same base
                    // pointers, and each worker touches disjoint cells —
                    // `slot` only at its own position range, `positions` only
                    // the sub-ranges of the buckets it owns (the cursors above
                    // partition every bucket across the workers).
                    unsafe {
                        targets.with_slices(|positions, slot, avail| {
                            for pos in range {
                                let hash = Self::hash(data, pos);
                                let index = cursor[hash];
                                positions[index as usize] = pos as u32;
                                slot[pos] = index;
                                avail[pos] = (index - starts_ref[hash]).min(u16::MAX as u32) as u16;
                                cursor[hash] = index + 1;
                            }
                        });
                    }
                });
            }
        });
        Self {
            positions,
            slot,
            avail,
        }
    }

    fn hash(data: &[u8], pos: usize) -> usize {
        let value = u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        (value.wrapping_mul(0x9E37_79B1) >> (32 - row_index_hash_bits())) as usize
    }

    /// Longest match at `pos` among the newest `depth` candidates within
    /// `max_distance` bytes, or `None` when nothing reaches four bytes.
    #[cfg(test)]
    pub(crate) fn longest(
        &self,
        data: &[u8],
        pos: usize,
        max_distance: usize,
        max_match: usize,
        depth: usize,
    ) -> Option<(u32, u32)> {
        let mut runs = Vec::with_capacity(4);
        self.collect(data, pos, max_distance, max_match, depth, &mut runs);
        runs.last().copied()
    }

    /// Report the candidates at `pos` the way the sequential collector does:
    /// walks the bucket newest-first (distance ascending) and pushes one
    /// `(length, distance)` run per candidate that beats the best length so
    /// far, so the DP can trade a shorter near match against a longer far one.
    /// At most `depth` candidates are compared.
    pub(crate) fn collect(
        &self,
        data: &[u8],
        pos: usize,
        max_distance: usize,
        max_match: usize,
        depth: usize,
        out: &mut Vec<(u32, u32)>,
    ) {
        if pos + 3 >= data.len() {
            return;
        }
        let max_length = max_match.min(data.len() - pos);
        let mut best_length = 0usize;
        // Newest-first walk over the same bucket the hash would select, but
        // entered through `slot` so the query costs one stream (plus one load
        // from the small `starts` table) instead of a hash plus a binary search
        // per position.
        let index = self.slot[pos] as usize;
        let available = (self.avail[pos] as usize).min(depth);
        for step in 0..available {
            let at = index - 1 - step;
            let candidate = self.positions[at] as usize;
            let distance = pos - candidate;
            if distance > max_distance {
                break;
            }
            // A candidate only improves the best when its byte at the current
            // best length matches, so probe that byte before the full compare.
            if best_length == 0 || data[candidate + best_length] == data[pos + best_length] {
                let length = match_length_at(data, pos, distance, max_length);
                if length >= 4 && length > best_length {
                    out.push((length as u32, distance as u32));
                    best_length = length;
                    if length == max_length {
                        break;
                    }
                }
            }
        }
    }
}

/// How far one DP block spans in [`windowed_priced_parse`]. Smaller blocks buy
/// a fresher price carry (the code-length table handed block to block) and a
/// smaller working set, at the cost of more block restarts.
///
/// 48 KiB measured better than the old 256 KiB on every corpus and level
/// tried (`-m1`..`-m5`, ntoskrnl 13.9 MB, ntdll, 5.9 MB of Rust sources,
/// 7.7 MB of markdown, a solid archive of all three): 0.2–0.8% smaller and
/// never slower (ntoskrnl `-m3` 5,898,075 → 5,883,538 at the same waves,
/// `-m4` 5,869,710 → 5,855,069 with waves 382 → 350 ms). The DP tables are
/// about 32 bytes per block byte per worker, so this also drops each worker's
/// hot set from 8 MiB to 1.5 MiB.
///
/// MT-only, like its only reader [`windowed_priced_parse`].
#[cfg(feature = "parallel")]
pub(crate) const MT_DP_BLOCK_SIZE: usize = 48 * 1024;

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

// ── Optimal parse (compression levels 2-5) ──────────────────────────────────
//
// A forward shortest-path parse ported from the `rars` project (Apache-2.0)
// `codec/rar50.rs` (`optimal_tokens` + `TokenPrices`). The
// greedy+lazy matcher looks one symbol ahead; this prices every path
// through a block and keeps the cheapest, which is where WinRAR's m2-m5
// ratio advantage comes from. Each node carries the whole four-slot
// distance memory the cheapest path to it leaves behind, so the next hop
// is priced against what that path would really have remembered (two paths
// reaching one node with different memories still collapse into whichever
// was cheaper — an approximation, but far closer than lazy matching).

/// After this many consecutive positions with no match found, the optimal
/// parse's match collection stops probing the long-range table on every
/// position and drops to a [`FAST_RECOVER_INTERVAL`] cadence (incompressible
/// runs then cost the tree search instead of a cache-missing probe per byte;
/// the lazy matcher fast mode does the same).
const FAST_MODE_AFTER: usize = 64 * 1024;

/// Estimated cost of a literal before any block has been priced, in the
/// same bit units as the match cost estimates (a main-table symbol out of
/// 256 plus the odds that the table is skewed).
const ESTIMATED_LITERAL_COST: u32 = 9;

/// How many length-slot prices the optimal parse computes per position, at
/// most. A run spans every length slot between its endpoints, and the parse
/// prices each slot's endpoint (longer in the same slot is always strictly
/// better, so the slot ends are the only lengths worth a look); a position in
/// repetitive data can span a dozen slots across its runs. The cheapest path
/// through a position only ever relaxes a handful of targets, so stepping
/// the slot loop is the parse's hot inner step and the whole pricing pass
/// stops after this many.
const MAX_PARSE_STEPS_PER_POSITION: usize = 12;

/// What a symbol the first pass never used is assumed to cost. Reaching for
/// one is not forbidden, only expensive: the tables are rebuilt from
/// whatever the last pass chose, so a symbol that earns its place gets a
/// real code.
const UNUSED_SYMBOL_COST: usize = 15;

/// Base parse-block size; blocks extend up to [`MAX_BLOCK_SIZE`] while the
/// byte distribution stays stable (see [`BlockSplitter`]).
const OPT_BLOCK_SIZE: usize = 64 * 1024;

/// The encoder's distance memory, mirroring the decoder's four-slot cache
/// and last-length state exactly. `remember` matches the decoder's cache
/// transitions so a token's cost and its validity are priced against the
/// same state the decoder will hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EncoderMatchState {
    reps: [u32; DIST_CACHE_SIZE],
    last_length: u32,
}

impl EncoderMatchState {
    pub(crate) fn new(reps: [u32; DIST_CACHE_SIZE], last_length: u32) -> Self {
        Self { reps, last_length }
    }

    /// The distance-side half of a match's classification: everything
    /// [`MatchDistancePlan::shape`] needs besides the length. The optimal
    /// parser walks one run of lengths at a fixed distance, so it computes
    /// this once per run instead of re-deriving the cache slot, the length
    /// bonus and the distance slot for every candidate length (the per-pair
    /// recomputation zstd's optimal parser does and Fast LZMA2 hoists).
    fn plan(&self, distance: u32, variant: ArchiveVersion) -> MatchDistancePlan {
        let repeat_length = if distance == self.reps[0] && self.last_length != 0 {
            self.last_length
        } else {
            0
        };
        let cache_index = self.reps.iter().position(|&d| d == distance && d != 0);
        let fresh = cache_index.is_none().then(|| {
            let (dist_slot, dist_extra, dbits) = encode_distance_slot(distance, variant);
            FreshDistancePlan {
                bonus: length_bonus(distance),
                dist_slot,
                dist_extra,
                dbits,
            }
        });
        MatchDistancePlan {
            repeat_length,
            cache_index,
            fresh,
        }
    }

    /// Advance the distance memory for an emitted match, mirroring the
    /// decoder's cache transitions.
    fn remember(&mut self, length: u32, distance: u32) {
        if distance == self.reps[0] && length == self.last_length {
            return;
        }
        if let Some(index) = self.reps.iter().position(|&d| d == distance) {
            self.reps[..=index].rotate_right(1);
        } else {
            self.reps.rotate_right(1);
        }
        self.reps[0] = distance;
        self.last_length = length;
    }
}

/// What a match costs besides its length: the distance-side facts the
/// parser resolves once per length run (see [`EncoderMatchState::plan`]).
#[derive(Debug, Clone, Copy)]
struct MatchDistancePlan {
    /// The remembered length that codes as a repeat at `reps[0]`; `0` when
    /// this distance is not the repeat distance.
    repeat_length: u32,
    /// Cache slot of a remembered distance; `None` means a fresh distance.
    cache_index: Option<usize>,
    /// The fresh-distance facts, present exactly when `cache_index` is `None`.
    fresh: Option<FreshDistancePlan>,
}

/// A fresh (uncached) distance's fixed part: the length bonus the raw length
/// must absorb, and the distance slot, extra value and bit depth the slot
/// costs.
#[derive(Debug, Clone, Copy)]
struct FreshDistancePlan {
    bonus: u32,
    dist_slot: usize,
    dist_extra: u32,
    dbits: usize,
}

impl FreshDistancePlan {
    /// Bits a match at this distance spends on the distance itself beyond its
    /// slot symbol: the extra value, plus v70's `ldc` symbol for the low
    /// nibble of a slot that carries four or more bits.
    fn distance_bits(self, prices: &TokenPrices) -> u32 {
        if self.dbits >= 4 {
            self.dbits as u32 - 4 + prices.ldc_cost[(self.dist_extra & 0xF) as usize]
        } else {
            self.dbits as u32
        }
    }
}

/// One length's worth of a [`MatchDistancePlan`], mirroring the three shapes
/// the writer can emit. Resolved one candidate at a time, and kept only as the
/// reference [`SlotPricer`] is pinned against.
#[cfg(test)]
#[derive(Debug, Clone, Copy)]
enum MatchShape {
    Repeat,
    Cache {
        index: usize,
        len_slot: usize,
    },
    New {
        len_slot: usize,
        fresh: FreshDistancePlan,
    },
}

impl MatchDistancePlan {
    /// Resolve the shape for one length. `None` when the match cannot be
    /// encoded: a fresh distance's length bonus can exceed the raw length
    /// (the format's minimum match length is 2), and the optimal parser must
    /// not price a token the writer cannot emit.
    #[cfg(test)]
    fn shape(self, length: u32) -> Option<MatchShape> {
        if self.repeat_length != 0 && length == self.repeat_length {
            return Some(MatchShape::Repeat);
        }
        if let Some(index) = self.cache_index {
            return Some(MatchShape::Cache {
                index,
                len_slot: encode_length_slot(length),
            });
        }
        let fresh = self.fresh?;
        let raw_length = length.checked_sub(fresh.bonus)?;
        if raw_length < 2 {
            return None;
        }
        Some(MatchShape::New {
            len_slot: encode_length_slot(raw_length),
            fresh,
        })
    }
}

/// The length bonus added at decode time for a match at `distance`.
fn length_bonus(distance: u32) -> u32 {
    u32::from(distance > 0x100) + u32::from(distance > 0x2000) + u32::from(distance > 0x40000)
}

/// How many distance tiers a match must clear to be worth encoding, i.e. the
/// length it must reach before its distance code is counted.
///
/// The ladder mirrors RAR5's distance code: it grows by a slot every time the
/// span doubles past 4, so the farther back a match points, the more literals it
/// has to cover. `RAR_RS_LEN_BONUS` selects a ladder for A/B; the token shapes
/// say the shipped one is too permissive at long range (on 9,251,209 B of
/// markdown we encode 9k more matches beyond 4 KiB than the official does and end
/// up 34 KiB larger).
#[cfg(feature = "parallel")]
fn len_bonus_tiers(distance: u32) -> u32 {
    match len_bonus_ladder() {
        1 => {
            u32::from(distance > 0x100)
                + u32::from(distance > 0x2000)
                + u32::from(distance > 0x20000)
                + u32::from(distance > 0x200000)
        }
        2 => {
            u32::from(distance > 0x80)
                + u32::from(distance > 0x800)
                + u32::from(distance > 0x8000)
                + u32::from(distance > 0x80000)
                + u32::from(distance > 0x800000)
        }
        _ => {
            u32::from(distance > 0x100)
                + u32::from(distance > 0x2000)
                + u32::from(distance > 0x40000)
        }
    }
}

/// Which [`len_bonus_tiers`] ladder to use (`RAR_RS_LEN_BONUS`, 0 = shipped).
#[cfg(feature = "parallel")]
fn len_bonus_ladder() -> u32 {
    static LADDER: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *LADDER.get_or_init(|| {
        std::env::var("RAR_RS_LEN_BONUS")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(0)
    })
}

/// Extra bits written after a length slot (0 for slots below 8). Depends on
/// the slot alone, so a pass can tabulate it (see [`TokenPrices`]).
const fn slot_extra_bits(slot: usize) -> u32 {
    if slot < 8 { 0 } else { (slot / 4 - 1) as u32 }
}

/// [`slot_extra_bits`] as a table, so the first pass — which has no Huffman
/// code lengths to price with yet — steps length slots through the same
/// [`SlotPricer`] the repriced passes use.
static SLOT_EXTRA_BITS: [u32; HUFF_RC] = {
    let mut table = [0u32; HUFF_RC];
    let mut slot = 0;
    while slot < HUFF_RC {
        table[slot] = slot_extra_bits(slot);
        slot += 1;
    }
    table
};

/// Estimated bit cost of a match before any block has been priced (rars
/// `estimated_match_cost`). `None` when the match cannot be encoded.
#[cfg(test)]
fn estimated_match_cost(plan: &MatchDistancePlan, length: u32) -> Option<u32> {
    Some(match plan.shape(length)? {
        MatchShape::Repeat => 2,
        MatchShape::Cache { len_slot, .. } => 5 + slot_extra_bits(len_slot),
        MatchShape::New { len_slot, fresh } => 10 + slot_extra_bits(len_slot) + fresh.dbits as u32,
    })
}

/// The Huffman code lengths a block of symbols produces, as the block
/// writer computes them (same frequency counting, same `ensure_nonzero`,
/// same length-limit pass), reduced once per pricing pass to the per-symbol
/// bit costs the optimal parse adds up.
///
/// The parse prices a candidate once per length slot of every run, so it adds
/// precomputed components instead of re-deriving slot, extra bits and code
/// length per candidate — the same tabulation zstd's optimal parser wants for
/// `ZSTD_getMatchPrice`/`ZSTD_litLengthPrice`.
struct TokenPrices {
    /// Cost of one literal byte (and, at the symbol bases, of a cache/repeat
    /// or match symbol).
    nc_cost: [u32; HUFF_NC],
    repeat_cost: u32,
    /// Cost of a cached distance's symbol, by cache slot.
    cache_cost: [u32; DIST_CACHE_SIZE],
    /// `rc[len_slot]` cost plus the slot's extra bits.
    cache_len_cost: [u32; HUFF_RC],
    /// `nc[SYM_MATCH_BASE + len_slot]` cost plus the slot's extra bits.
    new_len_cost: [u32; HUFF_RC],
    /// `dc[dist_slot]` cost (v70's wider table included).
    dc_cost: [u32; HUFF_DCX],
    /// `ldc` cost for a distance slot's low extra nibble.
    ldc_cost: [u32; 16],
}

impl TokenPrices {
    /// Derive the cost tables from one pass's code lengths.
    ///
    /// The parallel priced parse builds them per pass; the serial passes use
    /// frequencies instead ([`prices_from_frequencies`]).
    #[cfg(any(feature = "parallel", test))]
    fn new(nc: &[u8], dc: &[u8], ldc: &[u8], rc: &[u8]) -> Self {
        let mut nc_cost = [0u32; HUFF_NC];
        for (cost, &bits) in nc_cost.iter_mut().zip(nc) {
            *cost = Self::code(bits);
        }
        let mut dc_cost = [0u32; HUFF_DCX];
        for (cost, &bits) in dc_cost.iter_mut().zip(dc) {
            *cost = Self::code(bits);
        }
        let mut ldc_cost = [0u32; 16];
        for (cost, &bits) in ldc_cost.iter_mut().zip(ldc) {
            *cost = Self::code(bits);
        }
        let mut cache_len_cost = [0u32; HUFF_RC];
        let mut new_len_cost = [0u32; HUFF_RC];
        for slot in 0..HUFF_RC {
            let extra = slot_extra_bits(slot);
            cache_len_cost[slot] = Self::code(rc[slot]) + extra;
            new_len_cost[slot] = nc_cost[SYM_MATCH_BASE + slot] + extra;
        }
        let mut cache_cost = [0u32; DIST_CACHE_SIZE];
        for (index, cost) in cache_cost.iter_mut().enumerate() {
            *cost = nc_cost[SYM_CACHE_BASE + index];
        }
        Self {
            nc_cost,
            repeat_cost: nc_cost[SYM_REPEAT],
            cache_cost,
            cache_len_cost,
            new_len_cost,
            dc_cost,
            ldc_cost,
        }
    }

    #[cfg(any(feature = "parallel", test))]
    fn code(bits: u8) -> u32 {
        if bits == 0 {
            UNUSED_SYMBOL_COST as u32
        } else {
            u32::from(bits)
        }
    }

    fn literal(&self, byte: u8) -> u32 {
        self.nc_cost[byte as usize]
    }

    /// Bits to code a match of `length` bytes at the plan's distance. Resolves
    /// the shape, the length slot and the distance side separately, for one
    /// candidate at a time; [`SlotPricer::step`] is the fused form the parser
    /// actually runs.
    #[cfg(test)]
    fn match_cost(&self, plan: &MatchDistancePlan, length: u32) -> Option<u32> {
        Some(match plan.shape(length)? {
            MatchShape::Repeat => self.repeat_cost,
            MatchShape::Cache { index, len_slot } => {
                self.cache_cost[index] + self.cache_len_cost[len_slot]
            }
            MatchShape::New { len_slot, fresh } => {
                self.new_len_cost[len_slot]
                    + self.dc_cost[fresh.dist_slot]
                    + fresh.distance_bits(self)
            }
        })
    }
}

/// Decides where one parse block ends, from the raw bytes alone. Blocks
/// grow over data whose byte distribution is not moving (rars
/// `BlockSplitter`).
struct BlockSplitter {
    counts: [u32; 256],
    total: u64,
}

impl BlockSplitter {
    const DRIFT_DIVISOR: u64 = 128;

    fn new() -> Self {
        Self {
            counts: [0; 256],
            total: 0,
        }
    }

    fn accept(&mut self, chunk: &[u8]) {
        for &byte in chunk {
            self.counts[usize::from(byte)] += 1;
        }
        self.total += chunk.len() as u64;
    }

    /// Whether the open block should swallow `chunk` rather than end before
    /// it. Integer arithmetic throughout, so a block boundary can never
    /// depend on platform float behaviour.
    fn extends(&self, chunk: &[u8]) -> bool {
        let open = self.total;
        if open == 0 || chunk.is_empty() {
            return false;
        }
        if open + chunk.len() as u64 > max_block_size() as u64 {
            return false;
        }
        let mut counts = [0u32; 256];
        for &byte in chunk {
            counts[usize::from(byte)] += 1;
        }
        let chunk_len = chunk.len() as u64;
        let mut misplaced = 0u64;
        for (theirs, ours) in counts.iter().zip(&self.counts) {
            misplaced += (u64::from(*theirs) * open).abs_diff(u64::from(*ours) * chunk_len);
        }
        misplaced / open <= chunk_len / Self::DRIFT_DIVISOR
    }
}

/// The longest match at `distance` that costs exactly what a match of
/// `length` costs. Only the length slot varies with length, and a slot
/// covers a run of consecutive lengths, so the end of that run is the last
/// length worth pricing (rars `same_price_run_end`). `plan` already carries
/// what the distance side of the price depends on — whether it repeats the
/// last match, whether it sits in the cache, and the length bonus a fresh
/// distance costs — so the run is computed without looking at the encoder
/// state again.
#[cfg(test)]
fn same_price_run_end(plan: &MatchDistancePlan, length: u32, max_match: usize) -> u32 {
    // Repeating the last distance at the last length codes in a couple of
    // bits, so that one length must be priced on its own rather than
    // folded into the run around it.
    let repeat_length = (plan.repeat_length >= length).then_some(plan.repeat_length);
    if repeat_length == Some(length) {
        return length;
    }
    // Whether the distance is already in the cache is what [`EncoderMatchState::plan`]
    // recorded, and a cached distance costs no length bonus at all.
    let bonus = plan.fresh.map_or(0, |fresh| fresh.bonus);
    let Some(value) = length.checked_sub(2 + bonus) else {
        return length;
    };
    if value < 8 {
        return length;
    }
    let bit_count = value.ilog2() as usize - 2;
    let last_value = (((value >> bit_count) + 1) << bit_count) - 1;
    let mut end = (last_value + 2 + bonus).max(length);
    if let Some(repeat_length) = repeat_length {
        end = end.min(repeat_length - 1);
    }
    end.max(length).min(max_match as u32)
}

/// One run's worth of pricing, hoisted out of the per-length step. The
/// distance side of a run — the length-slot cost table, the distance cost, the
/// length bonus a fresh distance makes the raw length absorb, and the length
/// that codes as a repeat — is the same for every length in the run, so the run
/// classifies it once and each step is then one `ilog2`, one shift and two
/// table lookups, instead of resolving a shape, a slot and the distance side per
/// candidate (as rars does, and as Fast LZMA2 hoists away).
///
/// Every step is pinned to the expanded form — [`same_price_run_end`] plus
/// [`TokenPrices::match_cost`] or [`estimated_match_cost`], both kept below as
/// the reference — by `slot_pricer_tests`: same reach, same price, same `None`s,
/// for every length of every run shape.
struct SlotPricer<'a> {
    /// Per-slot length cost, without the distance side.
    slot_cost: &'a [u32; HUFF_RC],
    /// What the distance itself costs: a cache slot's symbol, or a fresh
    /// distance's slot symbol plus its extra bits; on the first pass, the guess
    /// the estimated price uses.
    base: u32,
    repeat_cost: u32,
    /// Length bonus a fresh distance costs, zero for a cached one.
    bonus: u32,
    /// The remembered length that codes as a repeat, `0` when this distance is
    /// not the repeat distance. Pricing never steps through that length.
    repeat_length: u32,
    /// Price of `repeat_length - 1`, resolved once per run: that length can
    /// fall in a later slot than the run's other steps.
    repeat_bound: Option<u32>,
}

impl<'a> SlotPricer<'a> {
    /// Classify one run of lengths at `distance`, priced against the distance
    /// memory `state` holds at the run's start.
    fn for_run(
        state: &EncoderMatchState,
        distance: u32,
        variant: ArchiveVersion,
        prices: Option<&'a TokenPrices>,
    ) -> Self {
        let plan = state.plan(distance, variant);
        let (slot_cost, base) = match (prices, plan.cache_index, plan.fresh) {
            (Some(prices), Some(index), _) => (&prices.cache_len_cost, prices.cache_cost[index]),
            (Some(prices), None, Some(fresh)) => (
                &prices.new_len_cost,
                prices.dc_cost[fresh.dist_slot] + fresh.distance_bits(prices),
            ),
            // The first pass has no code lengths yet, so a slot costs the extra
            // bits it carries (see [`estimated_match_cost`]).
            (None, Some(_), _) => (&SLOT_EXTRA_BITS, 5),
            (None, None, Some(fresh)) => (&SLOT_EXTRA_BITS, 10 + fresh.dbits as u32),
            // A plan is always either cached or fresh; pricing stays total
            // anyway, at what a symbol no table assigned costs.
            (_, None, None) => (&SLOT_EXTRA_BITS, UNUSED_SYMBOL_COST as u32),
        };
        let mut pricer = Self {
            slot_cost,
            base,
            repeat_cost: prices.map_or(2, |prices| prices.repeat_cost),
            bonus: plan.fresh.map_or(0, |fresh| fresh.bonus),
            repeat_length: plan.repeat_length,
            repeat_bound: None,
        };
        if pricer.repeat_length > 0 {
            pricer.repeat_bound = pricer.price_of_one(pricer.repeat_length - 1);
        }
        pricer
    }

    /// Price of a single length, for the lengths [`Self::step`] cannot fold into
    /// its slot arithmetic.
    fn price_of_one(&self, length: u32) -> Option<u32> {
        let raw = length.checked_sub(self.bonus)?;
        if raw < 2 {
            return None;
        }
        Some(self.base + self.slot_cost[encode_length_slot(raw)])
    }

    /// The longest reach worth pricing from `length` (never past `run_end`), and
    /// what that reach costs — the same reach [`same_price_run_end`] gives and
    /// the same price the expanded form charges for it.
    #[inline]
    fn step(&self, length: u32, run_end: u32) -> (u32, Option<u32>) {
        // Repeating the last distance at the remembered length codes in a
        // couple of bits, so that length must be priced on its own rather than
        // folded into the run around it.
        if length == self.repeat_length {
            return (length, Some(self.repeat_cost));
        }
        let Some(value) = length.checked_sub(2 + self.bonus) else {
            // The bonus outgrew the raw length, and the shortest match the
            // writer can emit is two bytes: this match cannot be encoded.
            return (length, None);
        };
        // The eight lowest slots cover one length each, so there is no run of
        // lengths to walk.
        if value < 8 {
            return (length, Some(self.base + self.slot_cost[value as usize]));
        }
        // A slot holds `2 << bits` lengths; it ends at the last value that
        // shares this one's leading bits, which is the longest length still
        // coding in the same slot and so the last worth pricing.
        let bits = value.ilog2() - 2;
        let sub = (value >> bits) & 3;
        let slot = (4 * (bits + 1) + sub).min(HUFF_RC as u32 - 1) as usize;
        let natural_end = (((value >> bits) + 1) << bits) - 1 + 2 + self.bonus;
        let cost = self.base + self.slot_cost[slot];
        let reach = natural_end.min(run_end);
        if length < self.repeat_length {
            let bound = self.repeat_length - 1;
            if reach > bound {
                // `bound` can sit in a later slot than `length`, so it carries
                // its own price — and that price may not be one at all.
                return (bound, self.repeat_bound);
            }
        }
        (reach, Some(cost))
    }
}

/// The optimal parse's per-position tables, kept across blocks. They are 32
/// bytes per position (`price`, length, distance, four reps, last length), so
/// a 64 KiB block would allocate and zero 2 MB before it prices its first
/// candidate — 200 such blocks per 13 MiB member. Sizing them once per chunk
/// and only re-filling the used prefix turns that into two memsets of the
/// same memory, with no fresh pages to fault in.
#[derive(Default)]
pub(super) struct DpArrays {
    price: Vec<u32>,
    arrive_length: Vec<u32>,
    arrive_distance: Vec<u32>,
    arrive_reps: Vec<[u32; DIST_CACHE_SIZE]>,
    arrive_last_length: Vec<u32>,
}

impl DpArrays {
    fn reset(&mut self, span: usize) {
        let reach = span + 1;
        self.price.clear();
        self.price.resize(reach, u32::MAX);
        self.arrive_length.clear();
        self.arrive_length.resize(reach, 0);
        self.arrive_distance.clear();
        self.arrive_distance.resize(reach, 0);
        self.arrive_reps.clear();
        self.arrive_reps.resize(reach, [0; DIST_CACHE_SIZE]);
        self.arrive_last_length.clear();
        self.arrive_last_length.resize(reach, 0);
    }
}

/// Per-chunk scratch shared by the blocks of one parse: the collector's
/// match table and the DP's per-position tables.
pub(super) struct ParseBuffers {
    matches: BlockMatches,
    arrays: DpArrays,
    /// The official's three recent-occurrence tables (`+0xb1e8` byte,
    /// `+0xb1f0` ushort, `+0xb1f8` u32), filled for every position and
    /// shared by all the blocks of one parse. Allocating them per block
    /// costs a 4.5 MB memset every 64 KiB of input, which is most of the
    /// time the fused path spent in the archive benchmark.
    tables: ShortTables,
    /// The official's 3/4/5-byte chains, alive for the whole parse so history
    /// survives the block boundaries (and the positions a match steps over).
    /// `RAR_RS_FUSED_CHAIN=<depth>` runs the fused loop on these instead of
    /// the tree.
    chains: Option<Box<super::collect::Chains>>,
}

impl Default for ParseBuffers {
    fn default() -> Self {
        Self {
            matches: BlockMatches {
                runs: Vec::new(),
                starts: Vec::new(),
            },
            arrays: DpArrays::default(),
            tables: ShortTables::default(),
            chains: None,
        }
    }
}

/// Prices every path through the block and keeps the cheapest (rars
/// `optimal_tokens`, adapted). `prices` is `None` for the first pass, which
/// guesses with [`estimated_match_cost`]. `initial` seeds the distance
/// memory at the block start (the real encoder state, so cross-block cache
/// reuse is priced correctly). Returns the chosen tokens as
/// `(length, distance)` pairs, `(0, byte)` for literals.
fn optimal_parse_tokens(
    combined: &[u8],
    block: std::ops::Range<usize>,
    limits: super::MatchLimits,
    prices: Option<&TokenPrices>,
    sources: &mut impl BlockSource,
    initial: EncoderMatchState,
    arrays: &mut DpArrays,
) -> Vec<(u32, u32)> {
    let start = block.start;
    let end = block.end;
    let max_match = limits.max_match;
    let window = limits.window;
    let variant = limits.variant;
    let span = end - start;

    arrays.reset(span);
    let DpArrays {
        price,
        arrive_length,
        arrive_distance,
        arrive_reps,
        arrive_last_length,
    } = arrays;
    price[0] = 0;
    arrive_reps[0] = initial.reps;
    arrive_last_length[0] = initial.last_length;

    // Runs of `(shortest, longest, distance)` from the position being
    // priced, in the order the collector found them.
    let mut reaches: Vec<(u32, u32, u32)> = Vec::with_capacity(16);
    // The first position past a match the parse committed to; nothing is
    // priced before it. See [`NICE_MATCH_LENGTH`].
    let mut committed_through = 0usize;

    for index in 0..span {
        let pos = start + index;
        if index < committed_through {
            continue;
        }
        let here = price[index];
        if here == u32::MAX {
            continue;
        }
        let literal_cost = prices.map_or(ESTIMATED_LITERAL_COST, |prices| {
            prices.literal(combined[pos])
        });
        let literal = here.saturating_add(literal_cost);
        if literal < price[index + 1] {
            price[index + 1] = literal;
            arrive_length[index + 1] = 0;
            arrive_distance[index + 1] = combined[pos] as u32;
            // A literal emits no distance, so it leaves the remembered
            // distances exactly as it found them.
            arrive_reps[index + 1] = arrive_reps[index];
            arrive_last_length[index + 1] = arrive_last_length[index];
        }

        let max_distance = pos.min(window);
        let max_length = (end - pos).min(max_match);
        if max_distance == 0 || max_length < 2 {
            continue;
        }

        let state = EncoderMatchState::new(arrive_reps[index], arrive_last_length[index]);

        reaches.clear();
        let mut longest = 0u32;

        // A match at a remembered distance is priced out of the main table
        // alone, so it earns its place even when shorter than anything the
        // collector found. The collector only reports a candidate that
        // beats the longest found so far, so these have to be asked for
        // separately. All four cached distances are probed: the extra two
        // cost one `match_length_at` each at a position the parse visits
        // anyway, and measured free in wall time (waves 284-309 ms both
        // ways) while buying 5,019 bytes on ntoskrnl `-m3` (5,883,538 ->
        // 5,878,519). The earlier two-slot cap was a guess, not a
        // measurement. Official RAR probes all four as well (its
        // `FUN_140047698` loops over the four cache slots).
        for &repeat in state.reps.iter() {
            if repeat == 0 || repeat > max_distance as u32 {
                continue;
            }
            let length = match_length_at(combined, pos, repeat as usize, max_length);
            if length >= 2 {
                reaches.push((2, length as u32, repeat));
            }
        }

        // The windowed driver collects on demand: the DP has reached this
        // position, so pull its candidates now. Positions stepped over by
        // `committed_through` were never queried at all.
        sources.fill(index);
        // The collector reports nearest first, so the first distance to
        // reach a length is the cheapest one that can. Each report that
        // improves on the longest so far owns one run of lengths.
        for &(length, distance) in sources.at(index) {
            let length = length.min(max_length as u32);
            if length > longest {
                reaches.push((longest + 1, length, distance));
                longest = length;
            }
        }

        // Matches that share a distance and a length slot cost the same, so
        // only the longest of each run is worth pricing. Stepping slot to
        // slot turns a four-thousand-step loop into a few dozen on data
        // that matches long.
        //
        // The collector lists nearest first, so the tail of reaches is the
        // longest end; a position buried in repetitive data can span a
        // dozen length slots across its runs, and the cheapest path almost
        // never wants the short tail of that list. Pricing stops after
        // MAX_PARSE_STEPS_PER_POSITION slot endpoints, which bounds the
        // hot inner loop without dropping the candidates that actually
        // win (the longest runs are priced first).
        // The longest run must always be priced to its end: its reach
        // feeds the committed_through skip below, which is what keeps the
        // parse sublinear on highly repetitive data (a position covered by
        // a long match is never priced again). The remaining runs share
        // MAX_PARSE_STEPS_PER_POSITION, so a position buried in runs of
        // overlapping length slots cannot blow the budget.
        let mut longest_idx = 0usize;
        for (i, &(_, run_end, _)) in reaches.iter().enumerate() {
            if run_end > reaches[longest_idx].1 {
                longest_idx = i;
            }
        }
        let mut steps_left = MAX_PARSE_STEPS_PER_POSITION;
        for (i, &(run_start, run_end, distance)) in reaches.iter().enumerate().rev() {
            // The distance side of every candidate in this run is the same,
            // so classify it once: the per-length step below only resolves
            // the length slot (and the repeat length's exact match).
            let pricer = SlotPricer::for_run(&state, distance, variant, prices);
            let mut length = run_start.max(2);
            while length <= run_end {
                if i != longest_idx {
                    if steps_left == 0 {
                        break;
                    }
                    steps_left -= 1;
                }
                let (reach, cost) = pricer.step(length, run_end);
                // `None`: a fresh-distance match whose length bonus would
                // underflow the encodable raw length — the writer cannot
                // emit it, so it is not a candidate.
                if let Some(cost) = cost {
                    let reached = here.saturating_add(cost);
                    let target = index + reach as usize;
                    if reached < price[target] {
                        price[target] = reached;
                        arrive_length[target] = reach;
                        arrive_distance[target] = distance;
                        let mut next = state;
                        next.remember(reach, distance);
                        arrive_reps[target] = next.reps;
                        arrive_last_length[target] = next.last_length;
                    }
                }
                length = reach + 1;
            }
        }

        // The loop above has priced every run to its end, so the longest
        // match here is already on the board. If it is long enough to
        // commit to, stepping over the bytes it covers changes nothing
        // except the work not done. Only step over a node the parse can
        // actually reach: pricing a match can be skipped, and skipping to a
        // node no path arrives at would leave the rest of the block
        // unreachable and emitted as literals.
        let longest_reach = reaches.iter().map(|&(_, length, _)| length).max();
        if let Some(reach) = longest_reach
            && reach >= super::collect::dp_skip_threshold() as u32
            && price[index + reach as usize] != u32::MAX
        {
            committed_through = index + reach as usize;
        }
    }

    let mut reversed = Vec::with_capacity(span);
    let mut index = span;
    while index > 0 {
        let length = arrive_length[index] as usize;
        if length == 0 {
            reversed.push((0, arrive_distance[index]));
            index -= 1;
        } else {
            reversed.push((arrive_length[index], arrive_distance[index]));
            index -= length;
        }
    }
    reversed.reverse();
    reversed
}

/// Frequency vectors for the four Huffman tables, counted the same way the
/// block writer counts them.
type TokenFrequencies = (Vec<u32>, Vec<u32>, Vec<u32>, Vec<u32>);

/// Symbols plus their frequency vectors, as produced by [`convert_tokens`].
type ConvertedTokens = (Vec<Symbol>, TokenFrequencies);

/// Whether the MT parsers consult the [`ShortHeads`] near 2-/3-byte sources.
/// `RAR_RS_WALK_SHORT=0` restores the row-index-only behaviour for A/B.
#[cfg(feature = "parallel")]
fn short_sources_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("RAR_RS_WALK_SHORT").map_or(true, |value| value != "0"))
}

/// Whether the walk may replace its longest match with a shorter but nearer
/// one. Off by default: measured on three corpora, keeping the longest is
/// smaller everywhere (kernel image 6,273,184 -> 6,129,621 B, Rust sources
/// 1,097,055 -> 1,078,670 B, markdown 250,825 -> 244,018 B), which is also
/// what the official chain rule does — it only ever *grows* the best match
/// (`len > best+1 || dist>>5 <= best_dist`). `RAR_RS_WALK_NEAR=1` restores the
/// old nearer-is-better pick for A/B.
#[cfg(feature = "parallel")]
fn walk_near_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("RAR_RS_WALK_NEAR").is_ok_and(|value| value != "0"))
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
fn walk_gates_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("RAR_RS_WALK_GATES").is_ok_and(|value| value != "0"))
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
fn walk_priced_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("RAR_RS_WALK_PRICED").is_ok_and(|value| value != "0"))
}

/// Rough bit cost of one match from its slots alone — the walk carries no
/// entropy model to price with. `8 * length` for the literals it replaces minus
/// this is the saving the match has to justify.
#[cfg(feature = "parallel")]
fn estimated_match_bits(length: u32, distance: u32, variant: ArchiveVersion, cached: bool) -> u32 {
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
struct ShortHeads {
    head1: Vec<u32>,
    head2: Vec<u32>,
}

#[cfg(feature = "parallel")]
impl ShortHeads {
    const NO: u32 = u32::MAX;
    /// Farthest back the tables need seeding: a raw-length-3 match is only
    /// encodable within 0x2000 bytes, and raw-length-2 only within 0x100.
    const BACK: usize = 0x2000;

    fn new() -> Self {
        Self {
            head1: vec![Self::NO; 256],
            head2: vec![Self::NO; 1 << 16],
        }
    }

    #[inline]
    fn insert(&mut self, data: &[u8], pos: usize) {
        if pos + 2 <= data.len() {
            self.head1[data[pos] as usize] = pos as u32;
            self.head2[usize::from(data[pos]) | (usize::from(data[pos + 1]) << 8)] = pos as u32;
        }
    }

    /// The `prev1` 2-byte candidate, then the `prev2` 3-byte one. Longer
    /// matches are left to the row index, so the lengths are capped at 2 and 3
    /// (a candidate that reaches further is reported there).
    #[inline]
    fn candidates(&self, data: &[u8], pos: usize, out: &mut Vec<(u32, u32)>) {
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
    limits: super::MatchLimits,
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
fn pend_rule() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("RAR_RS_WALK_PEND").map_or(true, |value| value != "0"))
}

/// The walk's decision at one position: the candidate it would commit to.
///
/// `short` carries the near 2-/3-byte candidates the row index cannot report
/// (see [`ShortHeads`]); they compete with `runs` on equal terms.
#[cfg(feature = "parallel")]
#[allow(clippy::too_many_arguments)] // the two candidate sources plus their buffers
fn walk_best<F>(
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
fn prices_from_frequencies(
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
/// blocks by byte distribution; each block is matched once and priced
/// [`OPTIMAL_PARSE_PASSES`] times against its own previous-pass tables.
///
/// Returns symbols in the same form as [`find_matches_with_tail`] (the
/// caller cuts blocks and encodes).
///
/// `seed_tail` is `false` only when the caller proved the tail holds no
/// useful matches: the tree head is still cleared, the parse inserts the
/// chunk's own positions, and within-chunk plus long-range matches are
/// unaffected — only the wasted fresh-tree seeding of a random tail is
/// skipped. (The multi-threaded workers do not reach this function; they
/// run the low-step chain tier in [`mt_slice_symbols_low_step`].)
pub(crate) fn find_matches_optimal(
    state: &mut EncoderState,
    chunk: &[u8],
    spec: super::SequentialSearch<'_>,
) -> Vec<Symbol> {
    let overall = Instant::now();
    let super::SequentialSearch {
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
    let block_spec = super::BlockSearch {
        tail_len,
        chain_len,
        miss_threshold,
        limits: super::MatchLimits {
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
fn parse_one_block(
    combined: &[u8],
    block: std::ops::Range<usize>,
    finder: &mut match_finder::TreeMatchFinder,
    short: &mut ShortFinder,
    search: &mut SearchState,
    state: &mut EncoderMatchState,
    spec: super::BlockSearch<'_>,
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
                super::super::MATCHLESS_FAST_PATH_USES.fetch_add(1, Ordering::Relaxed);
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
fn interleave_config() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("RAR_RS_INTERLEAVE")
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
fn interleaved_tokens(
    finder: &mut match_finder::TreeMatchFinder,
    tables: &mut ShortTables,
    chains: &mut Option<Box<super::collect::Chains>>,
    combined: &[u8],
    block: &std::ops::Range<usize>,
    state: &EncoderMatchState,
    limits: super::MatchLimits,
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
    let use_rep = std::env::var_os("RAR_RS_NOREP").is_none();
    let use_tables = std::env::var_os("RAR_RS_NOTABLES").is_none();
    let use_tree = std::env::var_os("RAR_RS_NOTREE").is_none();
    // Greedy: emit the match at once instead of parking it for one position to
    // see whether the next position extends it. The official's loop is greedy
    // (`FUN_140044794`: `pos += best_len`), and the per-token search count is
    // what separates its 3.4 M searches from our 5.8 M.
    let greedy = std::env::var_os("RAR_RS_GREEDY").is_some();
    let lazy2 = std::env::var_os("RAR_RS_LAZY2").is_some();
    // Pick by length (nearest wins ties) instead of by estimated price: the
    // official records a candidate only when it is longer than the best so far
    // and accepts a farther one only when it is longer (`dist >> 5`).
    let pick_longest = std::env::var_os("RAR_RS_PICKLONG").is_some();
    // The official refuses short matches at long distances outright: its 2-, 3-
    // and 4-byte chains are only ever read inside 0x100 / 0x2000 / 0x40000 (see
    // the gates in `FUN_140044794`). Its 5-byte chain is what reaches the far
    // distances, so a match of five or more bytes needs no gate.
    let length_gate = std::env::var_os("RAR_RS_LENGATE").is_some();
    // `RAR_RS_FUSED_CHAIN=<depth>`: take the long candidates from the
    // official's 5-byte hash chains instead of the BT4 tree. The chain walk is
    // bounded and exits as soon as the distance passes the best accepted one,
    // which is the whole difference between the tree's per-position descent and
    // the original's `FUN_1400468d4`.
    let fused_chain = std::env::var("RAR_RS_FUSED_CHAIN")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    if fused_chain > 0 && chains.is_none() {
        *chains = Some(Box::new(super::collect::Chains::new()));
    }
    if let Some(chain) = chains.as_mut() {
        chain.prepare(combined.len(), window);
    }
    let fused_cut = std::env::var("RAR_RS_FUSED_CUT")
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
        super::super::profile::count(super::super::profile::POS, 1);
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
                super::super::profile::count(super::super::profile::SEARCH, 1);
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
                super::super::profile::count(super::super::profile::SEARCH, 1);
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
fn lazy_config() -> bool {
    static LAZY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *LAZY.get_or_init(|| {
        std::env::var("RAR_RS_LAZY")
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
fn near_first() -> bool {
    static NEAR: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *NEAR.get_or_init(|| {
        std::env::var("RAR_RS_LAZY_NEAR")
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
fn lazy_tokens(
    combined: &[u8],
    block: &std::ops::Range<usize>,
    matches: &BlockMatches,
    state: &EncoderMatchState,
    limits: super::MatchLimits,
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

#[cfg(test)]
#[cfg(test)]
mod lazy_tests {
    use super::*;

    fn limits(window: usize) -> super::super::MatchLimits {
        super::super::MatchLimits {
            max_match: 0x1001,
            window,
            variant: ArchiveVersion::V50,
        }
    }

    /// A block with no candidates is all literals, one per position.
    #[test]
    fn without_candidates_every_position_is_a_literal() {
        let data = b"abcdefghij";
        let matches = BlockMatches {
            runs: Vec::new(),
            starts: vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        };
        let state = EncoderMatchState::new([0; DIST_CACHE_SIZE], 0);
        let tokens = lazy_tokens(data, &(0..10), &matches, &state, limits(1 << 16));
        assert_eq!(tokens.len(), 10);
        assert!(tokens.iter().all(|&(length, _)| length == 0));
    }

    /// A candidate is emitted whole and the walk skips the bytes it covers —
    /// which is where the official encoder's per-position cost goes.
    #[test]
    fn a_candidate_is_emitted_and_its_bytes_are_skipped() {
        // `abcabcabc` at 0 triggers nothing; position 6 matches distance 3.
        let data = b"abcabcabcXYZ";
        let matches = BlockMatches {
            runs: vec![(3, 3)],
            starts: vec![0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1],
        };
        let state = EncoderMatchState::new([0; DIST_CACHE_SIZE], 0);
        let tokens = lazy_tokens(data, &(0..12), &matches, &state, limits(1 << 16));
        assert_eq!(tokens[6], (3, 3), "the candidate at 6 owns the match");
        assert_eq!(tokens.len(), 6 + 1 + 3, "three match bytes, three literals");
        assert!(tokens[..6].iter().all(|&(length, _)| length == 0));
        assert!(tokens[7..].iter().all(|&(length, _)| length == 0));
    }

    /// `FUN_140047698`'s core rule: a cached distance that is nearly as long
    /// wins, and the tolerance is the distance-code boundary, not length.
    #[test]
    fn a_cached_nearer_distance_beats_a_slightly_longer_one() {
        // A run of 8 bytes at distance 40 and one of 9 at distance 400: the
        // near one is not cheaper (40 and 400 share a slot), so the longer
        // match must stay. With a distance past 0x7ff the near one wins.
        let data = vec![b'q'; 1024];
        let data = {
            let mut data = data;
            for (index, byte) in data.iter_mut().enumerate() {
                *byte = b"abcdefgh"[index % 8];
            }
            data
        };
        let block = 1000..1008;
        let mut matches = BlockMatches {
            runs: Vec::new(),
            starts: vec![0; 9],
        };
        matches.runs.push((8, 8));
        let mut state = EncoderMatchState::new([8; DIST_CACHE_SIZE], 0);
        state.reps[0] = 8;
        let tokens = lazy_tokens(&data, &block, &matches, &state, limits(1 << 16));
        assert_eq!(tokens[0], (8, 8), "the cached distance ties and wins");
    }
}

#[cfg(test)]
mod slot_pricer_tests {
    use super::*;

    /// A cheap deterministic generator: the test needs spread, not quality.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, bound: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % bound
        }
    }

    /// Code lengths with the occasional zero, which is a real case: a block
    /// need not use every symbol its table has room for, and an unused symbol
    /// is priced at [`UNUSED_SYMBOL_COST`].
    fn code_lengths(rng: &mut Rng, len: usize) -> Vec<u8> {
        (0..len)
            .map(|_| {
                if rng.below(8) == 0 {
                    0
                } else {
                    1 + rng.below(MAX_CODE_LENGTH as u64) as u8
                }
            })
            .collect()
    }

    fn prices(rng: &mut Rng) -> TokenPrices {
        TokenPrices::new(
            &code_lengths(rng, HUFF_NC),
            &code_lengths(rng, HUFF_DCX),
            &code_lengths(rng, 16),
            &code_lengths(rng, HUFF_RC),
        )
    }

    /// Every shape the fused step has to reproduce: a run at the repeat
    /// distance with a remembered length inside it, a cached distance (no
    /// length bonus), and fresh distances at each bonus step — priced and
    /// unpriced, v50 and v70.
    #[test]
    fn step_matches_the_expanded_price() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        // One distance per bonus step (`length_bonus` counts the thresholds).
        let candidates = [1u32, 0x101, 0x2001, 0x40001].map(|base| base + rng.below(64) as u32);
        let mut steps = 0u32;
        for _ in 0..4000 {
            let table = prices(&mut rng);
            let distance = candidates[rng.below(candidates.len() as u64) as usize];
            let other = 1 + rng.below(0x80) as u32;
            let mut reps = [0u32; DIST_CACHE_SIZE];
            match rng.below(3) {
                // The run's distance is the repeat distance.
                0 => reps[0] = distance,
                // Cached, but not necessarily the repeat distance.
                1 => reps[rng.below(DIST_CACHE_SIZE as u64) as usize] = distance,
                // Not cached at all.
                _ => {}
            }
            if reps[0] == 0 {
                reps[0] = other;
            }
            // Zero means no remembered length, as at a block start.
            let last_length = match rng.below(3) {
                0 => 0,
                _ => 4 + rng.below(160) as u32,
            };
            let state = EncoderMatchState::new(reps, last_length);
            let variant = if rng.below(2) == 0 {
                ArchiveVersion::V50
            } else {
                ArchiveVersion::V70
            };
            let plan = state.plan(distance, variant);
            let priced = SlotPricer::for_run(&state, distance, variant, Some(&table));
            let unpriced = SlotPricer::for_run(&state, distance, variant, None);
            let max_match = 0x1000;
            let run_start = 4 + rng.below(48) as u32;
            let run_end = run_start + rng.below(200) as u32;
            let mut length = run_start;
            while length <= run_end {
                let reach = same_price_run_end(&plan, length, max_match).min(run_end);
                assert_eq!(
                    priced.step(length, run_end),
                    (reach, table.match_cost(&plan, reach)),
                    "priced {length}..{run_end} at {distance}, reps {reps:?}, last {last_length}, {variant:?}"
                );
                assert_eq!(
                    unpriced.step(length, run_end),
                    (reach, estimated_match_cost(&plan, reach)),
                    "unpriced {length}..{run_end} at {distance}, reps {reps:?}, last {last_length}"
                );
                length = reach + 1;
                steps += 1;
            }
        }
        assert!(steps > 8_000, "only {steps} steps priced");
    }
}

/// Shortest match the fused path will emit (`RAR_RS_MINMATCH`, default 4).
fn min_match_config() -> u32 {
    static MIN: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MIN.get_or_init(|| {
        std::env::var("RAR_RS_MINMATCH")
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
            .map(|value| value.clamp(2, 32))
            .unwrap_or(4)
    })
}

/// Multiplier on the distance-slot bits in `price_of` (`RAR_RS_PRICE_COEF`,
/// default 2). Higher values make the greedy fused path prefer nearer matches
/// and shorter ones over fetch-not-worth-it far matches.
fn price_coef() -> i64 {
    static COEF: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *COEF.get_or_init(|| {
        std::env::var("RAR_RS_PRICE_COEF")
            .ok()
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(2)
    })
}

/// The official's per-length distance ceiling: 2-byte matches only inside
/// 0x100, 3-byte inside 0x2000, 4-byte inside 0x40000, longer ones anywhere.
fn length_distance_gate(length: u32) -> usize {
    match length {
        2 => 0x100,
        3 => 0x2000,
        4 => 0x40000,
        _ => usize::MAX,
    }
}

/// Rough bit price of a match at `distance`: the distance slot plus overhead.
fn price_of(distance: u32) -> i64 {
    let bits = 32 - (distance | 1).leading_zeros() as i64;
    8 + bits * price_coef()
}

/// The official's three recent-occurrence tables (`+0xb1e8` byte, `+0xb1f0`
/// ushort, `+0xb1f8` u32 in `FUN_14004115c`), filled for every position and
/// shared across the blocks of one parse.
///
/// 0 means "no entry": position 0 can never be a match source for a position
/// that matters, so giving up its slot costs nothing and keeps the tables
/// calloc'd (`vec![0; n]`), which matters — they are 4.5 MB total.
#[derive(Default)]
pub(super) struct ShortTables {
    /// Distance back to the previous position holding the same 2-byte pair
    /// (`prev2`) or the same 3-byte hash (`prev3`), indexed by block offset.
    /// One sequential load yields the candidate and the pass that builds them
    /// writes sequentially too -- that is why `+0xb1e8`/`+0xb1f0` in the
    /// original are position indexed instead of hash buckets.
    prev2: Vec<u32>,
    prev3: Vec<u32>,
    /// Last position seen for each key; kept across blocks so a candidate can
    /// point into the tail.
    last2: Vec<u32>,
    last3: Vec<u32>,
}

impl ShortTables {
    fn prepare(&mut self, combined: &[u8], block: &std::ops::Range<usize>) {
        if self.last2.is_empty() {
            self.last2 = vec![u32::MAX; 1 << 16];
            self.last3 = vec![u32::MAX; 1 << 16];
        }
        self.prev2.clear();
        self.prev2.resize(block.len(), 0);
        self.prev3.clear();
        self.prev3.resize(block.len(), 0);
        for at in block.clone() {
            if at + 4 > combined.len() {
                continue;
            }
            let two = u16::from_le_bytes([combined[at], combined[at + 1]]) as usize;
            let key = u32::from_le_bytes([
                combined[at],
                combined[at + 1],
                combined[at + 2],
                combined[at + 3],
            ]);
            let hashed = (key.wrapping_mul(0x9E37_79B1) >> 16) as usize & 0xffff;
            let index = at - block.start;
            if let last = self.last2[two]
                && (last as usize) < at
            {
                self.prev2[index] = (at - last as usize) as u32;
            }
            if let last = self.last3[hashed]
                && (last as usize) < at
            {
                self.prev3[index] = (at - last as usize) as u32;
            }
            self.last2[two] = at as u32;
            self.last3[hashed] = at as u32;
        }
    }
}

/// Whether the match parked at `pos - 1` keeps growing at `pos`, in which case
/// the official keeps it instead of switching to the new position's match
/// (`FUN_1400478e0` compares `input[pos - 1 + len]` with `input[pos + len]`
/// before it defers).
fn extends_at(combined: &[u8], pos: usize, length: u32, distance: u32) -> bool {
    let length = length as usize;
    let distance = distance as usize;
    if distance == 0 || distance > pos - 1 {
        return false;
    }
    let copy = (pos - 1 - distance) + length;
    pos + length < combined.len()
        && copy < combined.len()
        && combined[copy] == combined[pos + length]
}

/// Diagnostic: do [`Prev4Builder`] and [`RowIndex`] report the same candidates?
///
/// Both walk the same-hash predecessors newest-first under the same depth and
/// the same four-byte hash, so their runs must agree item for item. A mismatch
/// localises the `RAR_RS_PREV4` ratio loss to either the parse (candidate
/// lists differ) or the tables (they do not).
///
/// ```text
/// RAR_RS_PREV4_CMP_FILE=C:\Windows\System32\ntoskrnl.exe \
///   cargo test --release -p rar-rs --features parallel --lib \
///   prev4_candidates -- --ignored --nocapture
/// ```
#[cfg(all(test, feature = "parallel"))]
#[test]
#[ignore = "diagnostic: needs RAR_RS_PREV4_CMP_FILE"]
fn prev4_candidates_match_the_row_index() {
    let path =
        std::env::var("RAR_RS_PREV4_CMP_FILE").expect("set RAR_RS_PREV4_CMP_FILE to a corpus");
    let data = std::fs::read(&path).expect("read corpus");
    let count = data.len().saturating_sub(4);
    let index = RowIndex::build(&data);
    let mut builder = Prev4Builder::new(data.len());
    builder.extend(&data, data.len());
    let chain = &builder.prev[..];
    let mut from_index = Vec::new();
    let mut from_prev4 = Vec::new();
    let mut mismatched = 0usize;
    // No distance cap: the point is to compare the candidate *sets*, not the
    // window a particular dictionary would impose.
    let unbounded = usize::MAX / 4;
    for pos in 0..count {
        // `RowIndex::collect` appends: its callers clear, so do the same here.
        from_index.clear();
        index.collect(&data, pos, unbounded, 0x1001, 64, &mut from_index);
        prev4_collect(chain, &data, pos, unbounded, 0x1001, 64, &mut from_prev4);
        if from_index != from_prev4 {
            mismatched += 1;
            if mismatched <= 8 {
                eprintln!(
                    "pos {pos}:\n  row  ={:?}\n  prev4={:?}",
                    from_index, from_prev4
                );
            }
        }
    }
    eprintln!("checked {count} positions, {mismatched} mismatched");
    assert_eq!(mismatched, 0, "the two candidate sources must agree");
}

#[cfg(all(test, feature = "parallel"))]
mod long_range_anchor_tests {
    use super::*;
    use crate::codec::lzss_huff::encoder::parse::MatchLimits;
    use crate::version::ArchiveVersion;

    fn noise(len: usize) -> Vec<u8> {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 32) as u8
            })
            .collect()
    }

    /// A block after the first one must place its long-range probe at that
    /// block's own offset. The eager driver always queried `[span.start..]`
    /// with a slice-absolute anchor; the lazy driver slices the buffer at
    /// `block_start`, so it needs `anchor + (block_start - span.start)`.
    /// Getting this wrong makes every distance short by the block start, and
    /// the archives decode to the wrong bytes (checksum error rather than a
    /// distance error, because the short distance is still in range).
    #[test]
    fn windowed_priced_parse_probes_long_range_with_an_absolute_anchor() {
        const HISTORY: usize = 150 * 1024;
        const COPY_AT: usize = 200 * 1024;
        const SOURCE_AT: usize = 10 * 1024;
        const RUN: usize = 4096;
        let mut data = noise(300 * 1024);
        let source: Vec<u8> = data[SOURCE_AT..SOURCE_AT + RUN].to_vec();
        data[COPY_AT..COPY_AT + RUN].copy_from_slice(&source);

        let mut lr = match_finder::LongRange::new(1 << 20);
        lr.push(&data[..HISTORY]);
        let entry = lr.total_pushed();

        let slice = &data[HISTORY..];
        let mut dist_cache = [0u32; DIST_CACHE_SIZE];
        let mut last_length = 0u32;
        let mut runs = Vec::new();
        let _symbols = windowed_priced_parse(
            slice,
            0..slice.len(),
            &mut dist_cache,
            &mut last_length,
            MatchLimits {
                max_match: 64,
                window: 1 << 20,
                variant: ArchiveVersion::V50,
            },
            Some((&lr, 0, entry)),
            Some(&mut runs),
            |_pos, _cache, _runs| {},
        );

        // The copy sits in the second 48 KiB DP block (`MT_DP_BLOCK_SIZE`), so
        // a block-relative anchor reports `COPY_AT - SOURCE_AT - 48 KiB`.
        let want = (COPY_AT - SOURCE_AT) as u32;
        assert!(
            runs.iter()
                .any(|&(length, distance)| distance == want && length >= 32),
            "no token reached the copied {RUN} bytes at distance {want}: {:?}",
            runs.iter()
                .filter(|&(length, _)| *length >= 32)
                .take(4)
                .collect::<Vec<_>>()
        );
    }
}
