//! RAR5/RAR7 (v70) LZSS+Huffman encoder.
//!
//! Role split:
//! - [`chunked`] — public raw entry points and the chunk/MT pipeline,
//! - [`filter`] — pre-compression VM filters (delta, E8, E8E9, ARM),
//! - [`parse`] — match finding and the lazy/optimal symbol parsers,
//! - [`emit`] — block serialisation (Huffman tables, symbols, checksum).
//!
//! Shared vocabulary ([`EncoderState`], [`FilterSpec`], [`Symbol`]) lives
//! here; constants shared by several role modules live with the role that
//! owns them ([`parse`] owns the parser and the emitted-block policy).
//!
//! Clean-room implementation for software conservation and educational
//! purposes. Bitstream format derived from analysis of libarchive's
//! `archive_read_support_format_rar5.c`, Copyright (c) 2018 Grzegorz Antoniak,
//! an independent BSD-2-Clause licensed implementation.
//!
//! License: BSD-2-Clause

mod chunked;
mod emit;
mod filter;
mod parse;
pub(crate) mod profile;
#[cfg(test)]
mod tests;

pub(crate) use chunked::EncodeSpec;
#[cfg(feature = "parallel")]
pub(crate) use chunked::encode_chunked_mt_with_progress;
pub(crate) use chunked::encode_chunked_raw_with_lead;
pub use chunked::{
    DEFAULT_CHUNK_SIZE, encode_chunked_mt, encode_chunked_raw, encode_raw, mt_min_len,
};
#[cfg(all(test, feature = "parallel"))]
pub(crate) use chunked::{SliceToggles, encode_chunked_mt_toggled};
#[cfg(test)]
pub use filter::FILTER_PROBE_LEN;
pub use filter::{
    FilterProbe, MAX_FILTER_BLOCK_LENGTH, best_combined_specs, encode_with_auto_delta_filter,
    encode_with_auto_x86_filter, encode_with_filters, encode_with_filters_continue,
    encode_with_filters_mt, filter_transform_wins, forced_combined_specs, member_filter_probes,
    pick_delta_channel,
};
pub(crate) use filter::{
    delta_stream_window, forced_combined_stream_window, merge_ranges, solid_filter_specs,
    x86_stream_window,
};
#[cfg(test)]
pub(crate) use parse::set_fast_path_enabled;

/// How many times the matchless fast path returned literals without running
/// the pricing passes. Test seam: a byte-identity check whose corpus never
/// triggers the path would pass vacuously, so the default-suite smoke test
/// asserts this moved (`mt_tests` covers the full corpus matrix).
#[cfg(test)]
pub(crate) static MATCHLESS_FAST_PATH_USES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

use super::DIST_CACHE_SIZE;
use crate::codec::primitives::match_finder;
use parse::{SearchState, ShortFinder};

// ── Shared parameters ──────────────────────────────────────────────────────

// (chain_len, lazy_threshold, max_match)
const LEVEL_PARAMS: [(usize, usize, usize); 6] = [
    (0, 0, 0),         // 0: store (unused)
    (4, 0, 0x1001),    // 1: fastest
    (16, 0, 0x1001),   // 2: fast
    (96, 8, 0x1001),   // 3: normal
    (256, 8, 0x1001),  // 4: good
    (1024, 8, 0x1001), // 5: best
];

const MAX_BLOCK_SIZE: usize = 0x20000; // 128 KB (parse block cap; prices stay localised)
/// Parse-block cap, overridable with `RAR_RS_BLOCK` (KiB) so the adaptive
/// splitter can be swept without a rebuild.
fn max_block_size() -> usize {
    static CAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        crate::tuning::var("RAR_RS_BLOCK")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .map(|kib| (kib * 1024).max(4096))
            .unwrap_or(MAX_BLOCK_SIZE)
    })
}

/// Cut budget for the experimental priced tier, or `None` (the default) to
/// keep the level's own parameters.
///
/// Issue 15, lever B.3 asked for a priced rung between `-m1` and `-m2`. The
/// measured answer is that the rung is not a different *pricer* — the DP
/// costs the same at every budget — it is a different *collector budget*:
/// with the long-range table doing the far work, four candidates per
/// position still carry most of `-m2`'s ratio, and the priced parse stops
/// being a 10-40x jump over `-m1`.
///
/// It changes the packed bytes by design, so it can only ever be opt-in.
/// Kept as a measurement knob: `PLAN.md` closed the question of a public
/// `-m1.5` on 2026-12-05 (a level the official tools do not have), and
/// `docs/adr/0011-official-shaped-matcher.md` plus `docs/testing.md` keep
/// using it to measure the collector floor and the `-m` ladder.
fn price_tier_cut() -> Option<usize> {
    #[cfg(test)]
    if let Some(forced) = PRICE_TIER_OVERRIDE.with(std::cell::Cell::get) {
        return Some(forced);
    }
    static CUT: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *CUT.get_or_init(|| {
        crate::tuning::var("RAR_RS_SEQ_PRICE_TIER")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|&cut| cut >= 1)
    })
}

// Test seam for [`price_tier_cut`], which reads the environment once per
// process and so cannot be varied by a test.
//
// Thread-local on purpose: a process-wide override is read by every encode
// running at that moment, including another test's, and a different tier packs
// different bytes. Both `parse_tier` call sites — the chunked path and the
// filtered one — run on the encoding thread, never in a pool worker, so the
// test's own thread is the whole scope that needs to see it.
#[cfg(test)]
thread_local! {
    static PRICE_TIER_OVERRIDE: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// Force the priced parse's candidate budget on this thread; `None` restores
/// the level's own tier.
#[cfg(test)]
pub(crate) fn set_price_tier_cut(cut: Option<usize>) {
    PRICE_TIER_OVERRIDE.with(|slot| slot.set(cut));
}

/// Dictionary size in bytes; saturates where `usize` is too narrow (32-bit).
fn dict_size_bytes(dict_size_log: u8) -> usize {
    usize::try_from((128u64 * 1024) << dict_size_log as u32).unwrap_or(usize::MAX)
}

/// Parse tier for a level: `(chain_len, miss_threshold)`.
///
/// Both parser entry points — the buffered chunked path and the filtered one
/// ([`encode_with_filters`], which serves every
/// member that gets an automatic x86/delta filter) — must take these from
/// here. Keeping a second copy of the level lookup in the filtered path is how
/// a tier ends up half-applied: binaries move, text does not, and the A/B
/// quietly compares two different parsers.
fn parse_tier(method: u8) -> (usize, usize) {
    let level = (method as usize).clamp(1, 5);
    let (chain_len, _, _) = LEVEL_PARAMS[level];
    let miss_threshold = parse::COLLECT_MISS_THRESHOLD[level];
    match price_tier_cut() {
        // Level 1 parses greedily and has no price table to work from, so the
        // tier cannot override it without turning it into level 2.
        Some(cut) if level >= 2 => (cut, miss_threshold),
        _ => (chain_len, miss_threshold),
    }
}

/// Near-window (tail) context cap shared by the sequential and parallel
/// encoders: the hash-chain matcher only needs short distances, longer
/// ones come from the sampled long-range history.
///
/// It also sets the tree's `son` size (two `u32` per byte), so it decides how
/// far a descent's random reads have to travel. `RAR_RS_NEAR` overrides it in
/// KiBs for measurement.
fn near_window_max() -> usize {
    static CAP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        crate::tuning::var("RAR_RS_NEAR")
            .ok()
            .and_then(|raw| raw.parse::<usize>().ok())
            .map(|kib| kib * 1024)
            .unwrap_or(8 * 1024 * 1024)
    })
}

/// A RAR5 output filter applied to a region of the decompressed member.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FilterSpec {
    /// FILTER_DELTA, FILTER_E8, FILTER_E8E9 or FILTER_ARM.
    pub filter_type: u8,
    /// Delta channel count (1-4); ignored for other filter types.
    pub channels: u8,
    /// Start offset of the filtered region within the member.
    pub block_start: u32,
    /// Length of the filtered region.
    pub block_length: u32,
}

impl FilterSpec {
    /// A filter covering `[block_start, block_start + block_length)` with
    /// `channels` interleaved streams.
    pub fn new(filter_type: u8, channels: u8, block_start: u32, block_length: u32) -> Self {
        Self {
            filter_type,
            channels,
            block_start,
            block_length,
        }
    }
}

/// Symbol representation for the match finder output.
#[derive(Clone, Debug)]
pub(crate) enum Symbol {
    Literal(u8),
    Match {
        distance: u32,
        length: u32,
    },
    CacheRef {
        index: usize,
        length: u32,
    },
    Repeat,
    Filter {
        block_start: u32,
        block_length: u32,
        filter_type: u8,
        channels: u8,
    },
}

/// Persistent encoder state for solid archive support.
///
/// Carries the lookbehind window tail, distance cache and last length
/// across files (and across chunks within a file) so consecutive
/// compressed members share one LZ window. Also carries the long-range
/// match history (WinRAR `-mcl` style sampled table over the recent
/// input) so distant repeated blocks compress across chunk boundaries.
#[derive(Default)]
pub struct EncoderState {
    tail: Vec<u8>,
    dist_cache: [u32; DIST_CACHE_SIZE],
    last_length: u32,
    /// Long-range match history; `None` for compression levels where the
    /// long range search is disabled (method 1, like WinRAR).
    long_range: Option<match_finder::LongRange>,
    /// The previous member's bytes waiting to enter `long_range`, and how many of
    /// its leading bytes are already past the history bound (counted, not kept:
    /// those could not be candidates anyway).
    ///
    /// The push only ever matters to a member that *follows*, and a standalone
    /// member never queries the table at all, so it is deferred until one does.
    /// That skips one member's worth of indexing per archive, which is the whole
    /// cost when there is only one member.
    pending: Vec<u8>,
    pending_skipped: usize,
    /// BT4 tree finder reused across chunks of a member. Rebuilding it per
    /// chunk cost a full 32 MiB son-array memset plus page faults (and the
    /// tail re-seed walked the cold array); persisting it keeps the array
    /// warm, with links rebased by the frame slide instead of re-seeding.
    tree: Option<match_finder::TreeMatchFinder>,
    /// Length of the previous chunk's `combined` frame; the persistent
    /// finder's links are rebased by `combined_len - keep` when the frame
    /// slides.
    combined_len: usize,
    /// Nearest 2- and 3-byte prefix tables the collector consults where the
    /// tree finds nothing (the tree hashes four bytes and cannot report a
    /// shorter match). Coordinates are frame positions like the tree's, so the
    /// frame slide shifts them; a fresh frame clears and re-seeds the tail.
    short: ShortFinder,
    /// Tree fast-mode state carried across parse blocks (see
    /// [`parse::SearchState`]).
    search: SearchState,
    /// Cached hash-chain finder arrays (head/prev) for the MT low-step
    /// parse, reused across slices. The `combined` frame is reallocated per
    /// slice (the finder borrows it), but the two multi-MiB `head`/`prev`
    /// arrays survive in `MatchFinder::reuse`/`MatchFinder::into_parts` — re-arming
    /// a warm ring beats a fresh allocation per slice, and the position epoch
    /// that travels with them is what lets the ring skip its clear entirely.
    chain_parts: Option<(Vec<i32>, Vec<i32>, i32)>,
}

/// Coarse probe of a long-range history: whether any sampled 4-byte window of
/// `chunk` already occurs there.
///
/// The screen judges a chunk by the distinctness of its own windows, which
/// cannot tell a random chunk from a copy of an earlier random chunk; this
/// probe is what keeps a repeated block compressible. The serial chunk loop and
/// the pooled one (`encoder::chunked`) take the decision separately, so both
/// have to sample the same way or they would screen different chunks.
fn probe_repeats_history(lr: &match_finder::LongRange, chunk: &[u8]) -> bool {
    const SAMPLES: usize = 32;
    // History indexes one position in every LONG_RANGE_STEP bytes. An even
    // stride can miss that residue for an entire unaligned worker slice and
    // send an exact copy down the literal-only path. An odd stride visits
    // every residue of the power-of-two step within one sampling cycle.
    const {
        assert!(
            match_finder::LONG_RANGE_STEP.is_power_of_two()
                && match_finder::LONG_RANGE_STEP < SAMPLES
        )
    };
    let stride = (chunk.len() / SAMPLES) | 1;
    let mut pos = 0usize;
    while pos + 4 <= chunk.len() {
        if lr.find(chunk, pos, 0, 8).is_some() {
            return true;
        }
        pos += stride;
    }
    false
}

impl EncoderState {
    /// Reset the solid chain. Call after any member that does not
    /// participate in the LZ window (directories, STORE files, empty
    /// files).
    pub fn reset(&mut self) {
        self.tail.clear();
        self.dist_cache = [0; DIST_CACHE_SIZE];
        self.last_length = 0;
        self.pending.clear();
        self.pending_skipped = 0;
        if let Some(lr) = self.long_range.as_mut() {
            lr.reset();
        }
        self.tree = None;
        self.combined_len = 0;
        self.short.clear();
        self.search.clear();
        self.chain_parts = None;
    }

    /// Start a new member on this state.
    ///
    /// The persistent tree stores links as offsets into the *frame* it was
    /// built for (`tail + chunk`), so it only survives inside one frame
    /// sequence: the next member slides that frame away, and rebasing assumes
    /// a continuation that does not hold across a member boundary (measured:
    /// the third member of a solid chain silently stopped finding matches at
    /// all). Dropping it costs one re-seed per member and nothing else — the
    /// window tail, repeat cache and long-range history still carry over.
    pub(crate) fn begin_member(&mut self) {
        self.tree = None;
        self.combined_len = 0;
    }

    /// Whether a long-range table exists that [`Self::chunk_repeats_history`]
    /// could consult. Skipping a chunk is only sound when it does.
    pub(crate) fn has_long_range(&self) -> bool {
        self.long_range.is_some()
    }

    /// Whether a coarse sample of `chunk` already occurs in the long-range
    /// history, i.e. the chunk repeats bytes the chain has seen.
    ///
    /// The screen judges a chunk by the distinctness of its own windows, which
    /// cannot tell a random chunk from a copy of an earlier random chunk. This
    /// probe is what keeps a repeated block compressible: skipping it would
    /// drop the very matches the long-range table exists to find.
    pub(crate) fn chunk_repeats_history(&self, chunk: &[u8]) -> bool {
        self.long_range
            .as_ref()
            .is_some_and(|lr| probe_repeats_history(lr, chunk))
    }

    /// Absorb a chunk that was emitted without a parse (the incompressible
    /// screen in `encoder::chunked`).
    ///
    /// The bytes still belong to the window — a later chunk or member may match
    /// into them — but nothing was searched, so the finder frame is dropped
    /// instead of rebased: its links are frame offsets into a `combined` frame
    /// that no longer exists, and rebasing them across the missing chunk would
    /// silently produce wrong distances. The next parse rebuilds and re-seeds.
    ///
    /// The skipped bytes do enter the long-range index: they cost one sampled
    /// insert per window stride, and without them a later chunk that repeats
    /// this one loses the match entirely — the screen only looks inside the
    /// chunk it screens.
    pub(crate) fn absorb_skipped(&mut self, chunk: &[u8], window: usize, long_range: bool) {
        if long_range {
            // A chunk skipped before any parse ran still has to create the
            // table: the first parsed chunk allocates it lazily, and a skipped
            // one must leave the same history behind.
            let window = window.max(1);
            let lr = self
                .long_range
                .get_or_insert_with(|| match_finder::LongRange::new(window));
            lr.push(chunk);
            self.pending_skipped = 0;
        }
        let keep = window
            .min(near_window_max())
            .min(self.tail.len() + chunk.len());
        if chunk.len() >= keep {
            self.tail.clear();
            self.tail.extend_from_slice(&chunk[chunk.len() - keep..]);
        } else {
            let drop = (self.tail.len() + chunk.len()).saturating_sub(keep);
            self.tail.drain(..drop);
            self.tail.extend_from_slice(chunk);
        }
        self.tree = None;
        self.combined_len = 0;
        self.short.clear();
        self.search.clear();
    }

    /// Whether this state carries no history yet — i.e. nothing precedes
    /// the data about to be encoded. Only then may a call STORE the data
    /// wholesale: once a window exists, skipping the encode would silently
    /// drop members that could have matched into it.
    pub(crate) fn is_fresh(&self) -> bool {
        self.tail.is_empty()
            && self.combined_len == 0
            && self.tree.is_none()
            && self.dist_cache == [0; DIST_CACHE_SIZE]
            && self.last_length == 0
            && self
                .long_range
                .as_ref()
                .is_none_or(|lr| lr.total_pushed() == 0)
    }
}
