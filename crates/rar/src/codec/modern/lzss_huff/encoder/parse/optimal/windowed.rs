//! The windowed priced parse: candidate sources and price carry.

#[cfg(feature = "parallel")]
use super::*;

/// The windowed priced parse's candidate source, filled one position at a time.
///
/// Collecting a whole block up front costs far more than the DP itself
/// (measured at 83% of the parse's CPU on a 99 MB DLL corpus at `-m5`), and the
/// DP never asks about the positions it steps over after committing to a long
/// match (`committed_through`). Candidates depend only on the position — every
/// source is read against the block's *entry* distance cache, not the DP state
/// — so filling on demand produces exactly the candidates the eager pass did.
#[cfg(feature = "parallel")]
pub(crate) struct LazySources<'a, F> {
    pub(crate) matches: BlockMatches,
    pub(crate) combined: &'a [u8],
    /// First byte of the slice (the DP's `span.start`); `anchor` is absolute
    /// for this position, so the block range below needs it to place a probe.
    pub(crate) origin: usize,
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) max_match: usize,
    pub(crate) lr: Option<(&'a match_finder::LongRange, usize, usize)>,
    pub(crate) probe_cache: &'a [u32; DIST_CACHE_SIZE],
    pub(crate) emit: F,
    pub(crate) heads: Option<ShortHeads>,
    pub(crate) inserted: usize,
    pub(crate) short: Vec<(u32, u32)>,
    pub(crate) filled: usize,
}

#[cfg(feature = "parallel")]
impl<F> LazySources<'_, F>
where
    F: FnMut(usize, &[u32; DIST_CACHE_SIZE], &mut Vec<(u32, u32)>),
{
    pub(crate) fn reset(&mut self, start: usize, end: usize, span: usize) {
        self.matches.reset(span);
        self.start = start;
        self.end = end;
        self.filled = 0;
    }

    /// Record the positions between the last filled one and `index` without
    /// querying them: the DP committed to a match that covers them.
    pub(crate) fn skip_to(&mut self, index: usize) {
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
    limits: super::super::MatchLimits,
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
    let block_size = crate::tuning::var("RAR_RS_MT_DP_BLOCK")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&value| (16 * 1024..=4 * 1024 * 1024).contains(&value))
        .unwrap_or(super::super::super::chunked::MT_ROW_INDEX_DP_BLOCK);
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
pub(crate) static PRICE_CARRY_DISABLED: AtomicBool = AtomicBool::new(false);

#[cfg(all(test, feature = "parallel"))]
pub(crate) fn set_price_carry_enabled(enabled: bool) {
    PRICE_CARRY_DISABLED.store(!enabled, Ordering::Relaxed);
}
