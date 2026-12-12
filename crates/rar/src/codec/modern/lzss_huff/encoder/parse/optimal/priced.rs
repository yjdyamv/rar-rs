//! Pricing tables, distance plans and the single-pass DP.

use super::*;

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
pub(crate) const FAST_MODE_AFTER: usize = 64 * 1024;

/// Estimated cost of a literal before any block has been priced, in the
/// same bit units as the match cost estimates (a main-table symbol out of
/// 256 plus the odds that the table is skewed).
pub(crate) const ESTIMATED_LITERAL_COST: u32 = 9;

/// How many length-slot prices the optimal parse computes per position, at
/// most. A run spans every length slot between its endpoints, and the parse
/// prices each slot's endpoint (longer in the same slot is always strictly
/// better, so the slot ends are the only lengths worth a look); a position in
/// repetitive data can span a dozen slots across its runs. The cheapest path
/// through a position only ever relaxes a handful of targets, so stepping
/// the slot loop is the parse's hot inner step and the whole pricing pass
/// stops after this many.
pub(crate) const MAX_PARSE_STEPS_PER_POSITION: usize = 12;

/// What a symbol the first pass never used is assumed to cost. Reaching for
/// one is not forbidden, only expensive: the tables are rebuilt from
/// whatever the last pass chose, so a symbol that earns its place gets a
/// real code.
pub(crate) const UNUSED_SYMBOL_COST: usize = 15;

/// Base parse-block size; blocks extend up to [`MAX_BLOCK_SIZE`] while the
/// byte distribution stays stable (see [`BlockSplitter`]).
pub(crate) const OPT_BLOCK_SIZE: usize = 64 * 1024;

/// The encoder's distance memory, mirroring the decoder's four-slot cache
/// and last-length state exactly. `remember` matches the decoder's cache
/// transitions so a token's cost and its validity are priced against the
/// same state the decoder will hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EncoderMatchState {
    pub(crate) reps: [u32; DIST_CACHE_SIZE],
    pub(crate) last_length: u32,
}

impl EncoderMatchState {
    pub(crate) fn new(reps: [u32; DIST_CACHE_SIZE], last_length: u32) -> Self {
        Self { reps, last_length }
    }

    /// The distance-side half of a match's classification: everything
    /// `MatchDistancePlan::shape` needs besides the length. The optimal
    /// parser walks one run of lengths at a fixed distance, so it computes
    /// this once per run instead of re-deriving the cache slot, the length
    /// bonus and the distance slot for every candidate length (the per-pair
    /// recomputation zstd's optimal parser does and Fast LZMA2 hoists).
    pub(crate) fn plan(&self, distance: u32, variant: ArchiveVersion) -> MatchDistancePlan {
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
    pub(crate) fn remember(&mut self, length: u32, distance: u32) {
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
pub(crate) struct MatchDistancePlan {
    /// The remembered length that codes as a repeat at `reps[0]`; `0` when
    /// this distance is not the repeat distance.
    pub(crate) repeat_length: u32,
    /// Cache slot of a remembered distance; `None` means a fresh distance.
    pub(crate) cache_index: Option<usize>,
    /// The fresh-distance facts, present exactly when `cache_index` is `None`.
    pub(crate) fresh: Option<FreshDistancePlan>,
}

/// A fresh (uncached) distance's fixed part: the length bonus the raw length
/// must absorb, and the distance slot, extra value and bit depth the slot
/// costs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FreshDistancePlan {
    pub(crate) bonus: u32,
    pub(crate) dist_slot: usize,
    pub(crate) dist_extra: u32,
    pub(crate) dbits: usize,
}

impl FreshDistancePlan {
    /// Bits a match at this distance spends on the distance itself beyond its
    /// slot symbol: the extra value, plus v70's `ldc` symbol for the low
    /// nibble of a slot that carries four or more bits.
    pub(crate) fn distance_bits(self, prices: &TokenPrices) -> u32 {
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
pub(crate) enum MatchShape {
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
    pub(crate) fn shape(self, length: u32) -> Option<MatchShape> {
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
pub(crate) fn length_bonus(distance: u32) -> u32 {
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
pub(crate) fn len_bonus_tiers(distance: u32) -> u32 {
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
pub(crate) fn len_bonus_ladder() -> u32 {
    static LADDER: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *LADDER.get_or_init(|| {
        crate::tuning::var("RAR_RS_LEN_BONUS")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(0)
    })
}

/// Extra bits written after a length slot (0 for slots below 8). Depends on
/// the slot alone, so a pass can tabulate it (see [`TokenPrices`]).
pub(crate) const fn slot_extra_bits(slot: usize) -> u32 {
    if slot < 8 { 0 } else { (slot / 4 - 1) as u32 }
}

/// [`slot_extra_bits`] as a table, so the first pass — which has no Huffman
/// code lengths to price with yet — steps length slots through the same
/// [`SlotPricer`] the repriced passes use.
pub(crate) static SLOT_EXTRA_BITS: [u32; HUFF_RC] = {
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
pub(crate) fn estimated_match_cost(plan: &MatchDistancePlan, length: u32) -> Option<u32> {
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
pub(crate) struct TokenPrices {
    /// Cost of one literal byte (and, at the symbol bases, of a cache/repeat
    /// or match symbol).
    pub(crate) nc_cost: [u32; HUFF_NC],
    pub(crate) repeat_cost: u32,
    /// Cost of a cached distance's symbol, by cache slot.
    pub(crate) cache_cost: [u32; DIST_CACHE_SIZE],
    /// `rc[len_slot]` cost plus the slot's extra bits.
    pub(crate) cache_len_cost: [u32; HUFF_RC],
    /// `nc[SYM_MATCH_BASE + len_slot]` cost plus the slot's extra bits.
    pub(crate) new_len_cost: [u32; HUFF_RC],
    /// `dc[dist_slot]` cost (v70's wider table included).
    pub(crate) dc_cost: [u32; HUFF_DCX],
    /// `ldc` cost for a distance slot's low extra nibble.
    pub(crate) ldc_cost: [u32; 16],
}

impl TokenPrices {
    /// Derive the cost tables from one pass's code lengths.
    ///
    /// The parallel priced parse builds them per pass; the serial passes use
    /// frequencies instead ([`prices_from_frequencies`]).
    #[cfg(any(feature = "parallel", test))]
    pub(crate) fn new(nc: &[u8], dc: &[u8], ldc: &[u8], rc: &[u8]) -> Self {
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
    pub(crate) fn code(bits: u8) -> u32 {
        if bits == 0 {
            UNUSED_SYMBOL_COST as u32
        } else {
            u32::from(bits)
        }
    }

    pub(crate) fn literal(&self, byte: u8) -> u32 {
        self.nc_cost[byte as usize]
    }

    /// Bits to code a match of `length` bytes at the plan's distance. Resolves
    /// the shape, the length slot and the distance side separately, for one
    /// candidate at a time; [`SlotPricer::step`] is the fused form the parser
    /// actually runs.
    #[cfg(test)]
    pub(crate) fn match_cost(&self, plan: &MatchDistancePlan, length: u32) -> Option<u32> {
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
pub(crate) struct BlockSplitter {
    pub(crate) counts: [u32; 256],
    pub(crate) total: u64,
}

impl BlockSplitter {
    pub(crate) const DRIFT_DIVISOR: u64 = 128;

    pub(crate) fn new() -> Self {
        Self {
            counts: [0; 256],
            total: 0,
        }
    }

    pub(crate) fn accept(&mut self, chunk: &[u8]) {
        for &byte in chunk {
            self.counts[usize::from(byte)] += 1;
        }
        self.total += chunk.len() as u64;
    }

    /// Whether the open block should swallow `chunk` rather than end before
    /// it. Integer arithmetic throughout, so a block boundary can never
    /// depend on platform float behaviour.
    pub(crate) fn extends(&self, chunk: &[u8]) -> bool {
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
pub(crate) fn same_price_run_end(plan: &MatchDistancePlan, length: u32, max_match: usize) -> u32 {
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
/// Every step is pinned to the expanded form — `same_price_run_end` plus
/// `TokenPrices::match_cost` or `estimated_match_cost`, both kept below as
/// the reference — by `slot_pricer_tests`: same reach, same price, same `None`s,
/// for every length of every run shape.
pub(crate) struct SlotPricer<'a> {
    /// Per-slot length cost, without the distance side.
    pub(crate) slot_cost: &'a [u32; HUFF_RC],
    /// What the distance itself costs: a cache slot's symbol, or a fresh
    /// distance's slot symbol plus its extra bits; on the first pass, the guess
    /// the estimated price uses.
    pub(crate) base: u32,
    pub(crate) repeat_cost: u32,
    /// Length bonus a fresh distance costs, zero for a cached one.
    pub(crate) bonus: u32,
    /// The remembered length that codes as a repeat, `0` when this distance is
    /// not the repeat distance. Pricing never steps through that length.
    pub(crate) repeat_length: u32,
    /// Price of `repeat_length - 1`, resolved once per run: that length can
    /// fall in a later slot than the run's other steps.
    pub(crate) repeat_bound: Option<u32>,
}

impl<'a> SlotPricer<'a> {
    /// Classify one run of lengths at `distance`, priced against the distance
    /// memory `state` holds at the run's start.
    pub(crate) fn for_run(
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
            // bits it carries (see `estimated_match_cost`).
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
    pub(crate) fn price_of_one(&self, length: u32) -> Option<u32> {
        let raw = length.checked_sub(self.bonus)?;
        if raw < 2 {
            return None;
        }
        Some(self.base + self.slot_cost[encode_length_slot(raw)])
    }

    /// The longest reach worth pricing from `length` (never past `run_end`), and
    /// what that reach costs — the same reach `same_price_run_end` gives and
    /// the same price the expanded form charges for it.
    #[inline]
    pub(crate) fn step(&self, length: u32, run_end: u32) -> (u32, Option<u32>) {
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
pub(crate) struct DpArrays {
    pub(crate) price: Vec<u32>,
    pub(crate) arrive_length: Vec<u32>,
    pub(crate) arrive_distance: Vec<u32>,
    pub(crate) arrive_reps: Vec<[u32; DIST_CACHE_SIZE]>,
    pub(crate) arrive_last_length: Vec<u32>,
}

impl DpArrays {
    pub(crate) fn reset(&mut self, span: usize) {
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
pub(crate) struct ParseBuffers {
    pub(crate) matches: BlockMatches,
    pub(crate) arrays: DpArrays,
    /// The official's three recent-occurrence tables (`+0xb1e8` byte,
    /// `+0xb1f0` ushort, `+0xb1f8` u32), filled for every position and
    /// shared by all the blocks of one parse. Allocating them per block
    /// costs a 4.5 MB memset every 64 KiB of input, which is most of the
    /// time the fused path spent in the archive benchmark.
    pub(crate) tables: ShortTables,
    /// The official's 3/4/5-byte chains, alive for the whole parse so history
    /// survives the block boundaries (and the positions a match steps over).
    /// `RAR_RS_FUSED_CHAIN=<depth>` runs the fused loop on these instead of
    /// the tree.
    pub(crate) chains: Option<Box<super::super::collect::Chains>>,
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
/// guesses with `estimated_match_cost`. `initial` seeds the distance
/// memory at the block start (the real encoder state, so cross-block cache
/// reuse is priced correctly). Returns the chosen tokens as
/// `(length, distance)` pairs, `(0, byte)` for literals.
pub(crate) fn optimal_parse_tokens(
    combined: &[u8],
    block: std::ops::Range<usize>,
    limits: super::super::MatchLimits,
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
            && reach >= super::super::collect::dp_skip_threshold() as u32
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
