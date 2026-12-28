//! PPMd variant H codec (RAR 3.x/4.x m5 members), ported from bitplane's
//! `rars` (Apache-2.0) `codec/ppmd.rs`, which is validated against
//! genuine WinRAR archives. The decoder drives RAR4 reads and the encoder half is
//! used by [`crate::codec::legacy::rar29::encoder`] for m4/m5 member
//! writes; the direct encoder/decoder tests live at the bottom of this
//! file. The shared Suballocator + context model follow the RAR PPMd
//! specification as re-documented in rars' own format notes.
//!
//! Errors use a private enum mirroring the rars codec error so the body can
//! stay close to the reference; [`crate::codec::legacy::rar29`] maps them.

use std::fmt;

/// Codec error mirroring the rars `codec::Error` variants this decoder uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Error {
    /// Structurally invalid PPMd stream data.
    InvalidData(&'static str),
    /// The packed stream ended before the range coder needed another byte.
    NeedMoreInput,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::InvalidData(message) => f.write_str(message),
            Error::NeedMoreInput => f.write_str("PPMd stream is truncated"),
        }
    }
}

impl std::error::Error for Error {}

pub(crate) type Result<T> = std::result::Result<T, Error>;

const MAX_FREQ: u32 = 124;
const MIN_MODEL_CONTEXTS: usize = 1;

/// Independent ceiling on the estimated live heap of one PPMd model.
///
/// The reference allocator bounds the model by its declared dictionary
/// (the simulated pool), but the Rust representation needs a `Vec<State>`
/// per context and a `Vec<Context>` header array — roughly 80–100 bytes per
/// binary context against 12 simulated dictionary bytes. A crafted header
/// can therefore declare a 256 MiB dictionary and grow the real heap into
/// the gigabytes. This cap is checked against the accounted Rust
/// allocations and turns the overrun into a clean data error instead of
/// letting the process exhaust memory. The 256 MiB budget still leaves
/// ample room for ordinary archives (whose dictionaries are far below the
/// 256 MiB header maximum and whose models are mostly text, not millions of
/// distinct contexts).
const MAX_PPMD_MODEL_HEAP_BYTES: usize = 256 * 1024 * 1024;

/// Per-`Vec<State>` allocator overhead. Even a one-state context is a heap
/// allocation (minimum malloc chunk + bookkeeping).
const STATES_ALLOC_OVERHEAD: usize = 32;

fn states_allocation_bytes(capacity: usize) -> usize {
    if capacity == 0 {
        0
    } else {
        STATES_ALLOC_OVERHEAD + capacity.saturating_mul(std::mem::size_of::<State>())
    }
}

// PPMd-H suballocator parameters, per the format-level spec at
// rar-research/doc/PPMD_ALGORITHM_SPECIFICATION.md §4.
const ALLOC_UNIT_BYTES: usize = 12;
const N_BUCKETS: usize = 38;
const MAX_BUCKET_UNITS: usize = 128;
// Spec §4.3: countdown reset value after a successful glue pass.
const GLUE_RESET: u32 = 255;
// Sentinel offset for "no allocation" (binary contexts carry their state
// inline; their array_offset field is unused but typed `u32`).
const NULL_OFFSET: u32 = u32::MAX;

// Lookup tables built once from the spec's bucket-construction algorithm
// (§4.2):
//   for i in 0..38: step = if i >= 12 { 4 } else { i / 4 + 1 }
//                   repeat step times: units_to_index[k++] = i
//                   index_to_units[i] = k
struct AllocTables {
    units_to_index: [u8; MAX_BUCKET_UNITS],
    index_to_units: [u8; N_BUCKETS],
}

fn build_alloc_tables() -> AllocTables {
    let mut units_to_index = [0u8; MAX_BUCKET_UNITS];
    let mut index_to_units = [0u8; N_BUCKETS];
    let mut k: usize = 0;
    for (i, index_to_unit) in index_to_units.iter_mut().enumerate() {
        let step = if i >= 12 { 4 } else { i / 4 + 1 };
        for _ in 0..step {
            if k < units_to_index.len() {
                units_to_index[k] = i as u8;
            }
            k += 1;
        }
        *index_to_unit = k.min(u8::MAX as usize) as u8;
    }
    AllocTables {
        units_to_index,
        index_to_units,
    }
}

fn alloc_tables() -> &'static AllocTables {
    use std::sync::OnceLock;
    static TABLES: OnceLock<AllocTables> = OnceLock::new();
    TABLES.get_or_init(build_alloc_tables)
}

// Spec §4.1 layout: contexts grow downward from `hi_unit`, state arrays
// grow upward from `lo_unit`. Tracking the side matters for adjacency
// patterns (gluing) and for which bump pointer advances.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AllocSide {
    Lo, // state arrays
    Hi, // context headers
}

#[derive(Debug, Clone)]
struct Suballocator {
    // Original pool size in bytes (C's p->Size). Preserved across restarts so
    // the text/units split — which depends on the exact byte size, not the
    // unit-truncated one — stays identical to the reference each restart.
    size_bytes: usize,
    // Total unit budget (= dict_mb * 1 MiB / 12, capped at u32::MAX).
    pool_units: u32,
    // Byte slack at the pool top (= Size % UNIT_SIZE). The C reference sets
    // HiUnit = Base + Size with Size not necessarily a unit multiple, so all
    // its pointers sit at `unit*12 + rem`. We keep unit offsets but fold this
    // remainder into byte-domain comparisons (text capacity / fallback bump)
    // so restart timing matches the reference exactly.
    rem: u32,
    // Text region capacity in bytes. text_ptr reaching this triggers a
    // restart. Mirrors C's UnitsStart byte pointer (= Size - 84*text_units).
    text_capacity_bytes: usize,
    // Bump pointers (in units). lo_bump grows up, hi_bump grows down;
    // valid bumpable space is [lo_bump, hi_bump). Both start at units_start.
    units_start: u32,
    lo_bump: u32,
    hi_bump: u32,
    // Free lists hold released block offsets (in units), one list per bucket.
    free_lists: [Vec<u32>; N_BUCKETS],
    // Countdown for the glue pass (spec §4.3). Starts at 0, gets refreshed
    // to GLUE_RESET after each successful glue.
    glue_count: u32,
    // Test escape hatch: when reset hasn't been called (pool_units == 0),
    // act as unbounded so unit tests bypassing decode_init still work.
    unbounded: bool,
}

impl Default for Suballocator {
    fn default() -> Self {
        const EMPTY: Vec<u32> = Vec::new();
        Self {
            size_bytes: 0,
            pool_units: 0,
            rem: 0,
            text_capacity_bytes: 0,
            units_start: 0,
            lo_bump: 0,
            hi_bump: 0,
            free_lists: [EMPTY; N_BUCKETS],
            glue_count: 0,
            unbounded: true,
        }
    }
}

impl Suballocator {
    fn reset(&mut self, pool_bytes: usize) {
        let pool_units_usize = pool_bytes / ALLOC_UNIT_BYTES;
        // Cap at u32::MAX-1 (NULL_OFFSET is u32::MAX). Even 256 MiB / 12 =
        // ~22M fits comfortably, so this is theoretical.
        let pool_units = pool_units_usize.min(u32::MAX as usize - 1) as u32;
        // Ppmd7_RestartModel byte layout:
        //   text_units  = Size / 8 / UNIT_SIZE
        //   UnitsStart  = HiUnit - 7 * text_units * UNIT_SIZE
        // i.e. the units region is exactly 7*text_units units carved off the
        // top; the leftover slack (Size % 96, plus Size % 12) all stays in the
        // text region. The previous code took `pool_units / 8` for text and
        // gave the slack to the units region — 5+ extra bump units versus the
        // reference, which desynchronised restart timing on large inputs.
        let text_units = (pool_bytes / 8 / ALLOC_UNIT_BYTES) as u32;
        let units_region = text_units.saturating_mul(7).min(pool_units);
        self.size_bytes = pool_bytes;
        self.pool_units = pool_units;
        self.rem = (pool_bytes % ALLOC_UNIT_BYTES) as u32;
        self.units_start = pool_units - units_region;
        self.lo_bump = self.units_start;
        self.hi_bump = pool_units;
        // UnitsStart byte pointer = units_start*12 + rem (= Size - 84*text_units).
        self.text_capacity_bytes = self.units_start as usize * ALLOC_UNIT_BYTES + self.rem as usize;
        for fl in &mut self.free_lists {
            fl.clear();
        }
        self.glue_count = 0;
        self.unbounded = pool_bytes == 0;
    }

    fn bucket_for(units: usize) -> Option<usize> {
        if units == 0 || units > MAX_BUCKET_UNITS {
            return None;
        }
        Some(alloc_tables().units_to_index[units - 1] as usize)
    }

    fn bucket_units(bucket: usize) -> usize {
        alloc_tables().index_to_units[bucket] as usize
    }

    fn alloc(&mut self, units: usize, side: AllocSide, text_len_bytes: usize) -> Option<u32> {
        let bucket = Self::bucket_for(units)?;
        // Reference ordering differs by side. Lo-side state arrays go through
        // `Ppmd7_AllocUnits` (free_list first, then lo-bump, then rare). Hi-side
        // 1-unit context headers go through the inlined sequence in
        // `Ppmd7_CreateSuccessors` (hi-bump first, then free_list[0], then
        // `Ppmd7_AllocUnitsRare(0)`). The two are not interchangeable: every
        // time a free 1-unit block exists alongside hi-side headroom, the two
        // orderings consume different memory cells. Adjacency at the next glue
        // diverges, and the drift compounds across millions of decode steps.
        match side {
            AllocSide::Hi => {
                if let Some(offset) = self.try_bump(bucket, side) {
                    return Some(offset);
                }
                if let Some(offset) = self.free_lists[bucket].pop() {
                    return Some(offset);
                }
            }
            AllocSide::Lo => {
                if let Some(offset) = self.free_lists[bucket].pop() {
                    return Some(offset);
                }
                if let Some(offset) = self.try_bump(bucket, side) {
                    return Some(offset);
                }
            }
        }
        // Rare path (mirrors Ppmd7_AllocUnitsRare):
        //   1. If glue_count == 0, glue and retry the bucket's free list.
        //   2. Walk upward through larger buckets; if found, split.
        //   3. Otherwise shrink units_start (consume text-reservation).
        if self.glue_count == 0 {
            self.glue();
            self.glue_count = GLUE_RESET;
            if let Some(offset) = self.free_lists[bucket].pop() {
                return Some(offset);
            }
        }
        for i in (bucket + 1)..N_BUCKETS {
            if let Some(offset) = self.free_lists[i].pop() {
                let large_size = Self::bucket_units(i) as u32;
                let need = Self::bucket_units(bucket) as u32;
                let leftover = large_size - need;
                self.emit_run(offset + need, leftover);
                return Some(offset);
            }
        }
        self.glue_count = self.glue_count.saturating_sub(1);
        self.fallback_bump(bucket, text_len_bytes)
    }

    // Spec / ref Ppmd7_AllocUnitsRare bump-fallback: when no free block at
    // any bucket size satisfies the request, shrink `units_start` downward
    // (into the text-reservation zone). Succeeds only if the new units
    // floor would still sit above the current text-write position.
    fn fallback_bump(&mut self, bucket: usize, text_len_bytes: usize) -> Option<u32> {
        if self.unbounded {
            return None;
        }
        let need_units = Self::bucket_units(bucket) as u32;
        let need_bytes = need_units as u64 * ALLOC_UNIT_BYTES as u64;
        // UnitsStart byte pointer includes the pool-top remainder, matching
        // the C reference (all its pointers sit at unit*12 + rem).
        let units_start_bytes = self.units_start as u64 * ALLOC_UNIT_BYTES as u64 + self.rem as u64;
        // Match C: `(us - Text) > numBytes`. Strict greater-than (not ≥).
        if units_start_bytes <= text_len_bytes as u64 + need_bytes {
            return None;
        }
        let new_units_start = self.units_start - need_units;
        self.units_start = new_units_start;
        // Lower the text capacity so text_has_room reflects the new boundary.
        self.text_capacity_bytes = new_units_start as usize * ALLOC_UNIT_BYTES + self.rem as usize;
        Some(new_units_start)
    }

    fn try_bump(&mut self, bucket: usize, side: AllocSide) -> Option<u32> {
        let block = Self::bucket_units(bucket) as u32;
        if self.unbounded {
            // No real pool; hand out monotonic offsets so each alloc is
            // distinguishable but never adjacent to another (so gluing is
            // a no-op for the tests).
            let off = self.lo_bump;
            self.lo_bump = self.lo_bump.saturating_add(block);
            return Some(off);
        }
        // hi_bump - lo_bump is the bumpable headroom in units.
        if self.hi_bump.saturating_sub(self.lo_bump) < block {
            return None;
        }
        match side {
            AllocSide::Lo => {
                let off = self.lo_bump;
                self.lo_bump += block;
                Some(off)
            }
            AllocSide::Hi => {
                self.hi_bump -= block;
                Some(self.hi_bump)
            }
        }
    }

    fn free(&mut self, offset: u32, units: usize) {
        if offset == NULL_OFFSET {
            return;
        }
        if let Some(bucket) = Self::bucket_for(units) {
            self.free_lists[bucket].push(offset);
        }
    }

    // Ppmd7_SplitBlock: carve a block of `old_units` (bucket I2U value) down
    // to `new_units` (bucket I2U value) in place. The first `new_units`
    // stay at `base_offset`; the (old_units - new_units) residue is pushed
    // onto the appropriate smaller bucket(s). The "kept" prefix is NOT
    // pushed — the caller is still using it as live storage.
    fn split_in_place(&mut self, base_offset: u32, old_units: u32, new_units: u32) {
        let nu = old_units - new_units;
        let residue_offset = base_offset + new_units;
        let Some(mut i) = Self::bucket_for(nu as usize) else {
            return;
        };
        if Self::bucket_units(i) as u32 != nu {
            // Inexact fit: the C reference pushes the smaller piece first
            // (at offset + bucket_units(i-1)) onto bucket index `nu - k - 1`,
            // then the i-1-sized prefix onto bucket i-1. Order across
            // buckets is irrelevant; per-bucket LIFO is unaffected.
            let k = Self::bucket_units(i - 1) as u32;
            let small_bucket = (nu - k - 1) as usize;
            self.free_lists[small_bucket].push(residue_offset + k);
            i -= 1;
        }
        self.free_lists[i].push(residue_offset);
    }

    fn glue(&mut self) {
        self.glue_inner()
    }

    // Faithful port of Ppmd7_GlueFreeBlocks (§4.4). The earlier
    // sort-by-offset version diverged from the reference in three ways that
    // all change the resulting free-list state — and therefore the timing of
    // the next allocation failure / model restart:
    //   1. Threading order: the reference walks free_list[0..38], each list
    //      head-first (most-recent first), prepending every node to a single
    //      glue list. We rebuild that exact order so the fill pass re-buckets
    //      runs in the same sequence (per-bucket LIFO must match).
    //   2. Merge cap: a merged run may not reach 0x10000 units (NU is 16-bit).
    //   3. Fill split: runs are emitted as repeated 128-unit blocks, then the
    //      <=128 remainder via Ppmd7_SplitBlock's exact-or-two-piece rule —
    //      not "largest bucket fitting" greedily.
    fn glue_inner(&mut self) {
        use std::collections::HashMap;
        // Step 1: thread free blocks into the reference's list order.
        // The reference walks free_list[0..38] head-first (most-recent first)
        // and prepends each node to one glue list, so the result is bucket
        // 37 down to bucket 0, oldest block first within a bucket. Walking
        // the buckets backwards and pushing produces that exact sequence in
        // one pass; front-inserting into the Vec was Theta(n^2) in the free
        // block count (a hostile member can steer the model into repeated
        // glue passes).
        let mut list: Vec<(u32, u32)> = Vec::new();
        for bucket in (0..N_BUCKETS).rev() {
            let nu = Self::bucket_units(bucket) as u32;
            for &off in &self.free_lists[bucket] {
                list.push((off, nu));
            }
        }
        for free_list in &mut self.free_lists {
            free_list.clear();
        }
        if list.is_empty() {
            return;
        }

        // Step 2: glue pass. Absorb the physically-next free block while the
        // combined size stays < 0x10000. `nu_at` maps a block's start offset
        // to its current size; absorbed blocks are set to 0.
        let mut nu_at: HashMap<u32, u32> = HashMap::with_capacity(list.len() * 2);
        for &(off, nu) in &list {
            nu_at.insert(off, nu);
        }
        for &(off, _) in &list {
            let mut cur = match nu_at.get(&off) {
                Some(&n) if n != 0 => n,
                _ => continue,
            };
            loop {
                let next_off = off + cur;
                match nu_at.get(&next_off) {
                    Some(&n2) => {
                        let new = cur + n2;
                        if new >= 0x10000 {
                            break;
                        }
                        cur = new;
                        nu_at.insert(next_off, 0);
                    }
                    None => break,
                }
            }
            nu_at.insert(off, cur);
        }

        // Step 3: fill pass in list order.
        for &(off, _) in &list {
            let nu = match nu_at.get(&off) {
                Some(&n) if n != 0 => n,
                _ => continue,
            };
            self.emit_run(off, nu);
        }
    }

    // Re-bucket a single merged run exactly as Ppmd7_GlueFreeBlocks' fill /
    // Ppmd7_SplitBlock do: peel 128-unit (bucket 37) blocks, then split the
    // <=128 remainder into its exact bucket, or two pieces when inexact.
    fn emit_run(&mut self, mut offset: u32, mut remaining: u32) {
        const LAST_BUCKET: usize = N_BUCKETS - 1; // 37 == 128 units
        while remaining > MAX_BUCKET_UNITS as u32 {
            self.push_free(LAST_BUCKET, offset);
            offset += MAX_BUCKET_UNITS as u32;
            remaining -= MAX_BUCKET_UNITS as u32;
        }
        if remaining == 0 {
            return;
        }
        let Some(mut i) = Self::bucket_for(remaining as usize) else {
            return;
        };
        if Self::bucket_units(i) as u32 != remaining {
            let k = Self::bucket_units(i - 1) as u32;
            let small_bucket = (remaining - k - 1) as usize;
            self.push_free(small_bucket, offset + k);
            i -= 1;
        }
        self.push_free(i, offset);
    }

    fn push_free(&mut self, bucket: usize, offset: u32) {
        self.free_lists[bucket].push(offset);
    }

    fn text_has_room(&self, text_len: usize) -> bool {
        // When pool isn't initialised (test fixtures that bypass decode_init),
        // text_capacity is 0 — treat that as "unbounded" so we don't break
        // out-of-band callers.
        self.text_capacity_bytes == 0 || text_len < self.text_capacity_bytes
    }
}
const BIN_SCALE: u32 = 1 << 14;
const INT_BITS: u32 = 7;
const PERIOD_BITS: u8 = 7;
const TOP: u32 = 1 << 24;
const BOT: u32 = 1 << 15;
const INIT_BIN_ESC: [u16; 8] = [
    0x3cdd, 0x1f3f, 0x59bf, 0x48f3, 0x64a1, 0x5abc, 0x6632, 0x6051,
];
const EXP_ESCAPE: [u8; 16] = [25, 14, 9, 7, 5, 5, 4, 4, 4, 3, 3, 3, 2, 2, 2, 2];

pub trait PpmdByteReader {
    fn read_ppmd_byte(&mut self) -> Result<u8>;
}

#[derive(Debug, Clone)]
pub struct PpmdDecoder {
    min_context: usize,
    max_context: usize,
    found_state: StateRef,
    order_fall: usize,
    init_esc: u32,
    prev_success: u32,
    max_order: usize,
    hi_bits_flag: u32,
    run_length: i32,
    init_rl: i32,
    ns2bs_indx: [u8; 256],
    ns2indx: [u8; 256],
    bin_summ: [[u16; 64]; 128],
    see: [[See; 16]; 25],
    dummy_see: See,
    contexts: Vec<Context>,
    text: Vec<u8>,
    range: RangeDecoder,
    allocated: bool,
    max_contexts: usize,
    /// Estimated live Rust heap owned by `contexts`/their state vectors.
    heap_bytes: usize,
    /// Limit checked against `heap_bytes` (field so tests can lower it).
    heap_limit: usize,
    suballoc: Suballocator,
    /// Counting probes, reported by `finish_keeping_model` under
    /// `RAR_RS_MTTIME`. They separate algorithmic work (how many states get
    /// examined per symbol) from the cost of the memory those states live in,
    /// which is what decides whether the model wants a flatter layout or a
    /// smaller one. Plain adds: a few cycles against a ~1600-cycle symbol.
    probes: u64,
    escapes: u64,
    scanned: u64,
    summed: u64,
    swept: u64,
}

#[derive(Debug, Clone)]
struct Context {
    states: Vec<State>,
    summ_freq: u16,
    suffix: Option<usize>,
    // Simulated suballoc offsets so gluing (spec §4.3) can detect adjacency.
    // header_offset: from Hi side (1 unit). array_offset: from Lo side,
    // set to NULL_OFFSET for binary contexts (states.len() == 1) which
    // carry their state inline.
    header_offset: u32,
    array_offset: u32,
}

#[derive(Debug, Clone, Copy)]
struct State {
    symbol: u8,
    freq: u8,
    successor: Successor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Successor {
    None,
    /// A position in `text`, or a `contexts` index — both well inside `u32`
    /// (the dictionary bounds the text at a few tens of MiB). Held at 4 bytes
    /// rather than `usize` because the model is walked at random: 1.6 M states
    /// at 24 bytes each is a ~40 MB working set, and at 12 bytes it is half
    /// that. The reference packs the same fields into 2 bytes.
    Raw(u32),
    Context(u32),
}

#[derive(Debug, Clone, Copy)]
struct StateRef {
    context: usize,
    index: usize,
}

#[derive(Debug, Clone, Copy)]
struct See {
    summ: u16,
    shift: u8,
    count: u8,
}

#[derive(Debug, Clone)]
struct RangeDecoder {
    range: u32,
    code: u32,
    low: u32,
}

impl PpmdDecoder {
    pub fn new() -> Self {
        let mut ns2bs_indx = [0u8; 256];
        ns2bs_indx[0] = 0;
        ns2bs_indx[1] = 2;
        ns2bs_indx[2..11].fill(4);
        ns2bs_indx[11..].fill(6);

        let mut ns2indx = [0u8; 256];
        ns2indx[0] = 0;
        ns2indx[1] = 1;
        ns2indx[2] = 2;
        let mut m = 3u8;
        let mut k = 1u8;
        for item in ns2indx.iter_mut().skip(3) {
            *item = m;
            k -= 1;
            if k == 0 {
                m += 1;
                k = m - 2;
            }
        }

        Self {
            min_context: 0,
            max_context: 0,
            found_state: StateRef {
                context: 0,
                index: 0,
            },
            order_fall: 0,
            init_esc: 0,
            prev_success: 0,
            max_order: 0,
            hi_bits_flag: 0,
            run_length: 0,
            init_rl: 0,
            ns2bs_indx,
            ns2indx,
            bin_summ: [[0; 64]; 128],
            see: [[See {
                summ: 0,
                shift: 0,
                count: 0,
            }; 16]; 25],
            dummy_see: See {
                summ: 0,
                shift: PERIOD_BITS,
                count: 64,
            },
            contexts: Vec::new(),
            text: Vec::new(),
            range: RangeDecoder::new(),
            allocated: false,
            max_contexts: MIN_MODEL_CONTEXTS,
            heap_bytes: 0,
            heap_limit: MAX_PPMD_MODEL_HEAP_BYTES,
            suballoc: Suballocator::default(),
            probes: 0,
            escapes: 0,
            scanned: 0,
            summed: 0,
            swept: 0,
        }
    }

    // Units occupied by a context's state array. Single-state (binary)
    // contexts store the state inline, so the array is 0 units. Otherwise
    // ceil(n/2) units fit n states at 2-per-unit (states are 6 bytes each).
    fn state_array_units(n: usize) -> usize {
        if n < 2 { 0 } else { n.div_ceil(2) }
    }

    pub fn decode_init(
        &mut self,
        first_byte: u8,
        input: &mut impl PpmdByteReader,
        esc_char: &mut u8,
    ) -> Result<()> {
        let reset = first_byte & 0x20 != 0;
        let max_mb = if reset {
            Some(input.read_ppmd_byte()?)
        } else {
            None
        };
        if first_byte & 0x40 != 0 {
            *esc_char = input.read_ppmd_byte()?;
        }
        self.range.init(input)?;
        if reset {
            let mut max_order = ((first_byte & 0x1f) as usize) + 1;
            if max_order > 16 {
                max_order = 16 + (max_order - 16) * 3;
            }
            if max_order == 1 {
                return Err(Error::InvalidData("RAR PPMd order is invalid"));
            }
            let dictionary_mb = max_mb.unwrap_or(0) as usize + 1;
            self.reset_model(max_order, dictionary_mb);
            if crate::tuning::present("RAR_RS_MTTIME") {
                eprintln!(
                    "MTTIME ppmd header order={max_order} dictionary_mb={dictionary_mb} esc_char={}",
                    *esc_char
                );
            }
        } else if !self.allocated {
            return Err(Error::InvalidData("RAR PPMd block reuses missing model"));
        }
        Ok(())
    }

    pub fn decode_symbol(&mut self, input: &mut impl PpmdByteReader) -> Result<Option<u8>> {
        self.decode_symbol_inner(input)
    }

    fn decode_symbol_inner(&mut self, input: &mut impl PpmdByteReader) -> Result<Option<u8>> {
        let mut mask = [true; 256];
        let min = self.min_context;
        if self.contexts[min].states.len() != 1 {
            let summ_freq = self.contexts[min].summ_freq as u32;
            if summ_freq > self.range.range {
                return Err(Error::InvalidData("RAR PPMd range is invalid"));
            }
            let mut count = self.range.get_threshold(summ_freq)?;
            let mut hi_cnt = 0u32;
            let mut found = None;
            for (index, state) in self.contexts[min].states.iter().enumerate() {
                if count < state.freq as u32 {
                    found = Some((index, hi_cnt, state.freq as u32, state.symbol));
                    break;
                }
                count -= state.freq as u32;
                hi_cnt += state.freq as u32;
            }
            if let Some((index, start, size, symbol)) = found {
                self.range.decode(start, size);
                self.found_state = StateRef {
                    context: min,
                    index,
                };
                if index == 0 {
                    self.update1_0()?;
                } else {
                    self.prev_success = 0;
                    self.update1()?;
                }
                self.range.normalize(input)?;
                return Ok(Some(symbol));
            }
            if hi_cnt >= summ_freq {
                return Err(Error::InvalidData("RAR PPMd frequency sum is invalid"));
            }
            self.prev_success = 0;
            self.range.decode(hi_cnt, summ_freq - hi_cnt);
            self.hi_bits_flag = hi_bits_flag(self.state(self.found_state)?.symbol, 3);
            for state in &self.contexts[min].states {
                mask[state.symbol as usize] = false;
            }
        } else {
            let state = self.contexts[min].states[0];
            let idx = self.bin_summ_index(state)?;
            let prob = self.bin_summ[idx.0][idx.1] as u32;
            let size0 = (self.range.range >> 14).wrapping_mul(prob);
            let next_prob = update_prob_1(prob);
            if self.range.code.wrapping_sub(self.range.low) < size0 {
                self.bin_summ[idx.0][idx.1] = (next_prob + (1 << INT_BITS)) as u16;
                self.range.decode_bit0(size0);
                self.found_state = StateRef {
                    context: min,
                    index: 0,
                };
                self.update_bin()?;
                self.range.normalize(input)?;
                return Ok(Some(state.symbol));
            }
            self.bin_summ[idx.0][idx.1] = next_prob as u16;
            self.init_esc = EXP_ESCAPE[(next_prob >> 10) as usize] as u32;
            self.range.decode_bit1(size0);
            mask[state.symbol as usize] = false;
            self.prev_success = 0;
        }

        loop {
            self.range.normalize(input)?;
            let mut mc = self.min_context;
            let num_masked = self.contexts[mc].states.len();
            loop {
                self.order_fall += 1;
                let Some(suffix) = self.contexts[mc].suffix else {
                    return Ok(None);
                };
                mc = suffix;
                if self.contexts[mc].states.len() != num_masked {
                    break;
                }
            }
            self.min_context = mc;

            let hi_cnt = self.contexts[mc]
                .states
                .iter()
                .filter(|state| mask[state.symbol as usize])
                .map(|state| state.freq as u32)
                .sum::<u32>();
            let (see_ref, esc_freq) = self.make_esc_freq(num_masked)?;
            let freq_sum = hi_cnt + esc_freq;
            if freq_sum > self.range.range {
                return Err(Error::InvalidData("RAR PPMd escape range is invalid"));
            }
            let mut count = self.range.get_threshold(freq_sum)?;
            if count < hi_cnt {
                let mut start = 0u32;
                for (index, state) in self.contexts[mc].states.iter().enumerate() {
                    if !mask[state.symbol as usize] {
                        continue;
                    }
                    let freq = state.freq as u32;
                    if count < freq {
                        let symbol = state.symbol;
                        self.range.decode(start, freq);
                        self.update_see(see_ref);
                        self.found_state = StateRef { context: mc, index };
                        self.update2()?;
                        self.range.normalize(input)?;
                        return Ok(Some(symbol));
                    }
                    count -= freq;
                    start += freq;
                }
                return Err(Error::InvalidData("RAR PPMd masked symbol is invalid"));
            }
            if count >= freq_sum {
                return Err(Error::InvalidData("RAR PPMd escape symbol is invalid"));
            }
            self.range.decode(hi_cnt, freq_sum - hi_cnt);
            self.add_see_summ(see_ref, freq_sum);
            for state in &self.contexts[mc].states {
                mask[state.symbol as usize] = false;
            }
        }
    }

    /// Encode one symbol against the current model into the range coder.
    ///
    /// Mirror of [`Self::decode_symbol_inner`]: the same frequency walk, but
    /// the symbol is known up front so each step narrows the interval at the
    /// symbol's own cumulative range instead of reading a threshold off the
    /// code stream. Model updates (`update1_0`/`update1`/`update2`/
    /// `update_bin`/`update_see`/`add_see_summ`) are shared with decoding.
    fn encode_symbol(&mut self, symbol: u8, output: &mut RangeEncoder) -> Result<()> {
        self.probes += 1;
        let mut mask = [true; 256];
        let min = self.min_context;
        if self.contexts[min].states.len() != 1 {
            let summ_freq = self.contexts[min].summ_freq as u32;
            let mut start = 0u32;
            let mut found = None;
            let width = self.contexts[min].states.len() as u64;
            for (index, state) in self.contexts[min].states.iter().enumerate() {
                if state.symbol == symbol {
                    found = Some((index, start, state.freq as u32));
                    break;
                }
                start += state.freq as u32;
            }
            // Exact without a counter inside the loop: the scan stops at the
            // match, so the break index is the visit count.
            self.scanned += match found {
                Some((index, _, _)) => index as u64 + 1,
                None => width,
            };
            if let Some((index, start, size)) = found {
                output.encode(start, size, summ_freq);
                self.found_state = StateRef {
                    context: min,
                    index,
                };
                if index == 0 {
                    self.update1_0()?;
                } else {
                    self.prev_success = 0;
                    self.update1()?;
                }
                output.normalize();
                return Ok(());
            }
            if start >= summ_freq {
                return Err(Error::InvalidData("RAR PPMd frequency sum is invalid"));
            }
            self.prev_success = 0;
            output.encode(start, summ_freq - start, summ_freq);
            self.hi_bits_flag = hi_bits_flag(self.state(self.found_state)?.symbol, 3);
            let width = self.contexts[min].states.len() as u64;
            self.swept += width;
            for state in &self.contexts[min].states {
                mask[state.symbol as usize] = false;
            }
        } else {
            let state = self.contexts[min].states[0];
            let idx = self.bin_summ_index(state)?;
            let prob = self.bin_summ[idx.0][idx.1] as u32;
            let size0 = (output.range >> 14).wrapping_mul(prob);
            let next_prob = update_prob_1(prob);
            if state.symbol == symbol {
                self.bin_summ[idx.0][idx.1] = (next_prob + (1 << INT_BITS)) as u16;
                output.encode_bit0(size0);
                self.found_state = StateRef {
                    context: min,
                    index: 0,
                };
                self.update_bin()?;
                output.normalize();
                return Ok(());
            }
            self.bin_summ[idx.0][idx.1] = next_prob as u16;
            self.init_esc = EXP_ESCAPE[(next_prob >> 10) as usize] as u32;
            output.encode_bit1(size0);
            mask[state.symbol as usize] = false;
            self.prev_success = 0;
        }

        loop {
            self.escapes += 1;
            output.normalize();
            let mut mc = self.min_context;
            let num_masked = self.contexts[mc].states.len();
            loop {
                self.order_fall += 1;
                let Some(suffix) = self.contexts[mc].suffix else {
                    return Err(Error::InvalidData("RAR PPMd symbol is not encodable"));
                };
                mc = suffix;
                if self.contexts[mc].states.len() != num_masked {
                    break;
                }
            }
            self.min_context = mc;

            let width = self.contexts[mc].states.len() as u64;
            self.summed += width;
            let hi_cnt = self.contexts[mc]
                .states
                .iter()
                .filter(|state| mask[state.symbol as usize])
                .map(|state| state.freq as u32)
                .sum::<u32>();
            let (see_ref, esc_freq) = self.make_esc_freq(num_masked)?;
            let freq_sum = hi_cnt + esc_freq;
            let mut start = 0u32;
            let mut found = None;
            for (index, state) in self.contexts[mc].states.iter().enumerate() {
                if !mask[state.symbol as usize] {
                    continue;
                }
                let freq = state.freq as u32;
                if state.symbol == symbol {
                    found = Some((index, start, freq));
                    break;
                }
                start += freq;
            }
            self.scanned += match found {
                Some((index, _, _)) => index as u64 + 1,
                None => width,
            };
            if let Some((index, start, freq)) = found {
                output.encode(start, freq, freq_sum);
                self.update_see(see_ref);
                self.found_state = StateRef { context: mc, index };
                self.update2()?;
                output.normalize();
                return Ok(());
            }
            output.encode(hi_cnt, freq_sum - hi_cnt, freq_sum);
            self.add_see_summ(see_ref, freq_sum);
            self.swept += width;
            for state in &self.contexts[mc].states {
                mask[state.symbol as usize] = false;
            }
        }
    }

    /// Give the model a fresh dictionary of `dictionary_mb` mebibytes and
    /// `max_order` contexts — what a reset header in the bitstream and
    /// `PpmdEncoder::new` both have to do before the first symbol.
    ///
    /// The pool is sized here first because [`Self::init_model`] restarts with
    /// whatever size it finds (an unseeded pool restarts unbounded), and the
    /// dictionary size decides the text/units split the allocator works from.
    fn reset_model(&mut self, max_order: usize, dictionary_mb: usize) {
        self.max_contexts = model_context_limit(dictionary_mb);
        self.suballoc
            .reset(dictionary_mb.saturating_mul(1024 * 1024));
        self.init_model(max_order);
        self.allocated = true;
    }

    fn init_model(&mut self, max_order: usize) {
        self.contexts.clear();
        // `clear` drops every Context (and its state Vec) but keeps the
        // outer Vec allocation; account that retained capacity.
        self.heap_bytes = self
            .contexts
            .capacity()
            .saturating_mul(std::mem::size_of::<Context>());
        self.text.clear();
        // Spec §5.2 RestartModel: clear free lists, reserve root context
        // (1 unit from Hi) + its 256-state array (128 units from Lo).
        // Reuse the exact original byte size (C's p->Size) so the text/units
        // split and the pool-top remainder survive the restart unchanged.
        let unbounded_before = self.suballoc.unbounded;
        let reset_arg = if unbounded_before {
            0
        } else {
            self.suballoc.size_bytes
        };
        self.suballoc.reset(reset_arg);
        // At init time text is empty.
        let header_offset = self
            .suballoc
            .alloc(1, AllocSide::Hi, 0)
            .unwrap_or(NULL_OFFSET);
        let array_offset = self
            .suballoc
            .alloc(128, AllocSide::Lo, 0)
            .unwrap_or(NULL_OFFSET);
        self.max_order = max_order;
        self.order_fall = max_order;
        self.init_rl = -(max_order.min(12) as i32) - 1;
        self.run_length = self.init_rl;
        self.prev_success = 0;

        let states: Vec<State> = (0..=255)
            .map(|symbol| State {
                symbol,
                freq: 1,
                successor: Successor::None,
            })
            .collect();
        let states_capacity = states.capacity();
        let old_context_capacity = self.contexts.capacity();
        self.contexts.push(Context {
            states,
            summ_freq: 257,
            suffix: None,
            header_offset,
            array_offset,
        });
        let grown = self
            .contexts
            .capacity()
            .saturating_sub(old_context_capacity)
            .saturating_mul(std::mem::size_of::<Context>());
        self.heap_bytes = self
            .heap_bytes
            .saturating_add(grown)
            .saturating_add(states_allocation_bytes(states_capacity));
        self.min_context = 0;
        self.max_context = 0;
        self.found_state = StateRef {
            context: 0,
            index: 0,
        };

        for (i, row) in self.bin_summ.iter_mut().enumerate() {
            for (k, &init_bin_esc) in INIT_BIN_ESC.iter().enumerate() {
                let value = BIN_SCALE - u32::from(init_bin_esc) / (i as u32 + 2);
                for m in (0..64).step_by(8) {
                    row[k + m] = value as u16;
                }
            }
        }
        for (i, row) in self.see.iter_mut().enumerate() {
            let summ = ((5 * i + 10) << (PERIOD_BITS - 4)) as u16;
            for slot in row.iter_mut() {
                *slot = See {
                    summ,
                    shift: PERIOD_BITS - 4,
                    count: 4,
                };
            }
        }
        self.dummy_see = See {
            summ: 0,
            shift: PERIOD_BITS,
            count: 64,
        };
    }

    fn bin_summ_index(&mut self, state: State) -> Result<(usize, usize)> {
        let suffix = self.contexts[self.min_context]
            .suffix
            .ok_or(Error::InvalidData("RAR PPMd binary context has no suffix"))?;
        let suffix_stats = self.contexts[suffix].states.len();
        self.hi_bits_flag = hi_bits_flag(self.state(self.found_state)?.symbol, 3);
        let row = state.freq as usize - 1;
        let col = self.prev_success as usize
            + ((self.run_length >> 26) as usize & 0x20)
            + self.ns2bs_indx[suffix_stats - 1] as usize
            + hi_bits_flag(state.symbol, 4) as usize
            + self.hi_bits_flag as usize;
        Ok((row, col))
    }

    fn make_esc_freq(&mut self, num_masked: usize) -> Result<(SeeRef, u32)> {
        let mc = self.min_context;
        let num_stats = self.contexts[mc].states.len();
        if num_stats == 256 {
            return Ok((SeeRef::Dummy, 1));
        }
        if num_masked >= num_stats {
            return Err(Error::InvalidData("RAR PPMd masked-state count is invalid"));
        }
        let non_masked = num_stats
            .checked_sub(num_masked)
            .ok_or(Error::InvalidData("RAR PPMd masked-state count is invalid"))?;
        let suffix = self.contexts[mc].suffix.unwrap_or(mc);
        let suffix_stats = self.contexts[suffix].states.len();
        // Spec §9.1: the subtraction is unsigned C wraparound — when
        // `suffix.num_stats < min_context.num_stats`, the underflow yields a
        // very large value and the `non_masked < suffix_delta` comparison
        // evaluates to TRUE. Replicate the wraparound here.
        let suffix_delta = suffix_stats.wrapping_sub(num_stats);
        let col = (non_masked < suffix_delta) as usize
            + 2 * ((self.contexts[mc].summ_freq as usize) < 11 * num_stats) as usize
            + 4 * (num_masked > non_masked) as usize
            + self.hi_bits_flag as usize;
        let row = self.ns2indx[non_masked - 1] as usize;
        let see = &mut self.see[row][col];
        let summ = see.summ;
        let r = (summ >> see.shift) as u32;
        see.summ = summ.wrapping_sub(r as u16);
        Ok((SeeRef::Table(row, col), r + u32::from(r == 0)))
    }

    fn update_see(&mut self, see_ref: SeeRef) {
        let see = match see_ref {
            SeeRef::Dummy => &mut self.dummy_see,
            SeeRef::Table(row, col) => &mut self.see[row][col],
        };
        if see.shift < PERIOD_BITS {
            see.count = see.count.wrapping_sub(1);
            if see.count == 0 {
                see.summ = see.summ.wrapping_shl(1);
                see.count = 3 << see.shift;
                see.shift += 1;
            }
        }
    }

    fn add_see_summ(&mut self, see_ref: SeeRef, value: u32) {
        let see = match see_ref {
            SeeRef::Dummy => &mut self.dummy_see,
            SeeRef::Table(row, col) => &mut self.see[row][col],
        };
        see.summ = see.summ.wrapping_add(value as u16);
    }

    fn update1_0(&mut self) -> Result<()> {
        let fs = self.found_state;
        let freq = self.state(fs)?.freq as u32;
        let summ_freq = self.contexts[fs.context].summ_freq as u32;
        self.prev_success = u32::from(2 * freq > summ_freq);
        self.run_length += self.prev_success as i32;
        self.contexts[fs.context].summ_freq = self.contexts[fs.context].summ_freq.wrapping_add(4);
        self.state_mut(fs)?.freq = (freq + 4) as u8;
        if freq + 4 > MAX_FREQ {
            self.rescale()?;
        }
        self.next_context()
    }

    fn update1(&mut self) -> Result<()> {
        let fs = self.found_state;
        let freq = self.state(fs)?.freq as u32 + 4;
        self.contexts[fs.context].summ_freq = self.contexts[fs.context].summ_freq.wrapping_add(4);
        self.state_mut(fs)?.freq = freq as u8;
        if fs.index > 0
            && self.contexts[fs.context].states[fs.index].freq
                > self.contexts[fs.context].states[fs.index - 1].freq
        {
            self.contexts[fs.context]
                .states
                .swap(fs.index, fs.index - 1);
            self.found_state.index -= 1;
            if freq > MAX_FREQ {
                self.rescale()?;
            }
        }
        self.next_context()
    }

    fn update2(&mut self) -> Result<()> {
        let fs = self.found_state;
        let freq = self.state(fs)?.freq as u32 + 4;
        self.run_length = self.init_rl;
        self.contexts[fs.context].summ_freq = self.contexts[fs.context].summ_freq.wrapping_add(4);
        self.state_mut(fs)?.freq = freq as u8;
        if freq > MAX_FREQ {
            self.rescale()?;
        }
        self.update_model()
    }

    fn update_bin(&mut self) -> Result<()> {
        let fs = self.found_state;
        let freq = self.state(fs)?.freq;
        self.state_mut(fs)?.freq = freq.wrapping_add(u8::from(freq < 128));
        self.prev_success = 1;
        self.run_length += 1;
        self.next_context()
    }

    fn next_context(&mut self) -> Result<()> {
        let successor = self.state(self.found_state)?.successor;
        if let Successor::Context(context) = successor
            && self.order_fall == 0
        {
            self.max_context = context as usize;
            self.min_context = context as usize;
            return Ok(());
        }
        self.update_model()
    }

    fn update_model(&mut self) -> Result<()> {
        let fs = self.state(self.found_state)?;
        let found_symbol = fs.symbol;
        if fs.freq < (MAX_FREQ / 4) as u8 && self.contexts[self.min_context].suffix.is_some() {
            let suffix = self.contexts[self.min_context].suffix.unwrap();
            if self.contexts[suffix].states.len() == 1 {
                let freq = self.contexts[suffix].states[0].freq;
                if freq < 32 {
                    self.contexts[suffix].states[0].freq += 1;
                }
            } else if let Some(mut index) = self.contexts[suffix]
                .states
                .iter()
                .position(|state| state.symbol == found_symbol)
            {
                if index > 0
                    && self.contexts[suffix].states[index].freq
                        >= self.contexts[suffix].states[index - 1].freq
                {
                    self.contexts[suffix].states.swap(index, index - 1);
                    index -= 1;
                }
                if self.contexts[suffix].states[index].freq < (MAX_FREQ - 9) as u8 {
                    self.contexts[suffix].states[index].freq += 2;
                    self.contexts[suffix].summ_freq =
                        self.contexts[suffix].summ_freq.wrapping_add(2);
                }
            }
        }

        if self.order_fall == 0 {
            let Some(context) = self.create_successors()? else {
                self.init_model(self.max_order);
                return Ok(());
            };
            self.max_context = context;
            self.min_context = context;
            self.state_mut(self.found_state)?.successor = Successor::Context(context as u32);
            return Ok(());
        }

        // Match Ppmd7_UpdateModel exactly: advance text first, then check
        // `text >= UnitsStart`. The previous "check then push" version
        // restarted one symbol later than the reference, advancing the range
        // coder by one extra symbol before resetting — which left the
        // post-restart state out of sync.
        self.text.push(found_symbol);
        let max_successor = Successor::Raw(self.text.len() as u32);
        if !self.suballoc.text_has_room(self.text.len()) {
            self.init_model(self.max_order);
            return Ok(());
        }
        let mut min_successor = fs.successor;
        if min_successor != Successor::None {
            if matches!(min_successor, Successor::Raw(_)) {
                let Some(context) = self.create_successors()? else {
                    self.init_model(self.max_order);
                    return Ok(());
                };
                min_successor = Successor::Context(context as u32);
            }
            self.order_fall -= 1;
            if self.order_fall == 0 && self.max_context != self.min_context {
                self.text.pop();
            }
        } else {
            self.state_mut(self.found_state)?.successor = max_successor;
            min_successor = Successor::Context(self.min_context as u32);
        }

        let mc = self.min_context;
        let mut c = self.max_context;
        self.min_context = match min_successor {
            Successor::Context(context) => context as usize,
            _ => self.min_context,
        };
        self.max_context = self.min_context;
        if c == mc {
            return Ok(());
        }

        let ns = self.contexts[mc].states.len() as u32;
        let s0 = self.contexts[mc]
            .summ_freq
            .checked_sub(ns as u16)
            .map(u32::from)
            .and_then(|value| value.checked_sub(fs.freq as u32 - 1))
            .ok_or(Error::InvalidData("RAR PPMd model frequency is invalid"))?;
        while c != mc {
            let ns1 = self.contexts[c].states.len() as u32;
            let mut sum;
            if ns1 != 1 {
                sum = self.contexts[c].summ_freq as u32;
                sum += u32::from(2 * ns1 < ns) + 2 * u32::from(4 * ns1 <= ns && sum <= 8 * ns1);
            } else {
                let old = self.contexts[c].states[0];
                let freq = if old.freq < (MAX_FREQ / 4 - 1) as u8 {
                    old.freq * 2
                } else {
                    (MAX_FREQ - 4) as u8
                };
                self.contexts[c].states[0].freq = freq;
                sum = freq as u32 + self.init_esc + u32::from(ns > 3);
            }

            let mut cf = (sum + 6)
                .checked_mul(2)
                .and_then(|value| value.checked_mul(fs.freq as u32))
                .ok_or(Error::InvalidData("RAR PPMd model frequency overflows"))?;
            let sf = s0
                .checked_add(sum)
                .ok_or(Error::InvalidData("RAR PPMd model frequency overflows"))?;
            if sf == 0 {
                return Err(Error::InvalidData("RAR PPMd model frequency is invalid"));
            }
            if cf < 6 * sf {
                cf = 1 + u32::from(cf > sf) + u32::from(cf >= 4 * sf);
                sum += 3;
            } else {
                cf = 4
                    + u32::from(cf >= 9 * sf)
                    + u32::from(cf >= 12 * sf)
                    + u32::from(cf >= 15 * sf);
                sum += cf;
            }
            let old_n = self.contexts[c].states.len();
            if !self.grow_state_array(c, old_n + 1) {
                self.init_model(self.max_order);
                return Ok(());
            }
            let old_capacity = self.contexts[c].states.capacity();
            self.contexts[c].states.push(State {
                symbol: found_symbol,
                freq: cf as u8,
                successor: if self.order_fall == 0 {
                    min_successor
                } else {
                    max_successor
                },
            });
            let new_capacity = self.contexts[c].states.capacity();
            if new_capacity != old_capacity {
                self.account_state_vec_resize(old_capacity, new_capacity)?;
            }
            self.contexts[c].summ_freq = u16::try_from(sum)
                .map_err(|_| Error::InvalidData("RAR PPMd model frequency overflows"))?;
            c = self.contexts[c].suffix.unwrap_or(mc);
        }
        Ok(())
    }

    fn create_successors(&mut self) -> Result<Option<usize>> {
        let up_branch = match self.state(self.found_state)?.successor {
            Successor::Raw(pos) => pos,
            Successor::Context(context) if self.order_fall == 0 => {
                return Ok(Some(context as usize));
            }
            _ => return Ok(None),
        };
        let mut c = self.min_context;
        let mut ps = Vec::new();
        if self.order_fall != 0 {
            ps.push(self.found_state);
        }
        while let Some(suffix) = self.contexts[c].suffix {
            c = suffix;
            let found_symbol = self.state(self.found_state)?.symbol;
            let Some(index) = self.contexts[c]
                .states
                .iter()
                .position(|state| state.symbol == found_symbol)
            else {
                return Ok(None);
            };
            let successor = self.contexts[c].states[index].successor;
            if successor != Successor::Raw(up_branch) {
                if let Successor::Context(context) = successor {
                    c = context as usize;
                    if ps.is_empty() {
                        return Ok(Some(c));
                    }
                    break;
                }
                return Ok(None);
            }
            ps.push(StateRef { context: c, index });
        }
        if ps.is_empty() {
            return Ok(Some(c));
        }

        let Some(&new_sym) = self.text.get(up_branch as usize) else {
            return Ok(None);
        };
        let up_successor = Successor::Raw(up_branch + 1);
        let new_freq = if self.contexts[c].states.len() == 1 {
            self.contexts[c].states[0].freq
        } else {
            let Some(state) = self.contexts[c]
                .states
                .iter()
                .find(|state| state.symbol == new_sym)
            else {
                return Ok(None);
            };
            let cf = state.freq as u32 - 1;
            let s0 = self.contexts[c].summ_freq as u32 - self.contexts[c].states.len() as u32 - cf;
            (1 + if 2 * cf <= s0 {
                u32::from(5 * cf > s0)
            } else {
                (2 * cf + 3 * s0 - 1) / (2 * s0)
            }) as u8
        };

        while let Some(state_ref) = ps.pop() {
            let Some(context) = self.push_context(Context {
                states: vec![State {
                    symbol: new_sym,
                    freq: new_freq,
                    successor: up_successor,
                }],
                summ_freq: 0,
                suffix: Some(c),
                header_offset: NULL_OFFSET,
                array_offset: NULL_OFFSET,
            })?
            else {
                return Ok(None);
            };
            self.state_mut(state_ref)?.successor = Successor::Context(context as u32);
            c = context;
        }
        Ok(Some(c))
    }

    fn push_context(&mut self, mut context: Context) -> Result<Option<usize>> {
        if self.contexts.len() >= self.max_contexts {
            return Ok(None);
        }
        let states_capacity = context.states.capacity();
        let projected = self
            .heap_bytes
            .saturating_add(std::mem::size_of::<Context>())
            .saturating_add(states_allocation_bytes(states_capacity));
        if projected > self.heap_limit {
            return Err(Error::InvalidData("RAR PPMd model memory limit exceeded"));
        }
        // 1 unit for the context header (Hi side); binary contexts (1 state)
        // carry their state inline, multi-state contexts also need a state
        // array (Lo side).
        let text_len = self.text.len();
        let Some(header_offset) = self.suballoc.alloc(1, AllocSide::Hi, text_len) else {
            return Ok(None);
        };
        let array_units = Self::state_array_units(context.states.len());
        let array_offset = if array_units > 0 {
            match self.suballoc.alloc(array_units, AllocSide::Lo, text_len) {
                Some(off) => off,
                None => {
                    self.suballoc.free(header_offset, 1);
                    return Ok(None);
                }
            }
        } else {
            NULL_OFFSET
        };
        context.header_offset = header_offset;
        context.array_offset = array_offset;
        let index = self.contexts.len();
        let old_context_capacity = self.contexts.capacity();
        self.contexts.push(context);
        let grown = self
            .contexts
            .capacity()
            .saturating_sub(old_context_capacity)
            .saturating_mul(std::mem::size_of::<Context>());
        self.heap_bytes = self
            .heap_bytes
            .saturating_add(grown)
            .saturating_add(states_allocation_bytes(states_capacity));
        if self.heap_bytes > self.heap_limit {
            return Err(Error::InvalidData("RAR PPMd model memory limit exceeded"));
        }
        Ok(Some(index))
    }

    // Grow a context's state array from its current size → `new_n` states.
    // Models ExpandUnits: if the same bucket still fits, no realloc happens;
    // otherwise allocate the new size first, then release the old slot. The
    // context's array_offset is updated to point at the new block when
    // moved.
    fn grow_state_array(&mut self, ctx_idx: usize, new_n: usize) -> bool {
        let old_n = self.contexts[ctx_idx].states.len();
        let old_units = Self::state_array_units(old_n);
        let new_units = Self::state_array_units(new_n);
        if new_units == 0 || new_units <= old_units {
            return true;
        }
        if old_units > 0 {
            let old_b = Suballocator::bucket_for(old_units);
            let new_b = Suballocator::bucket_for(new_units);
            if old_b == new_b {
                return true;
            }
        }
        let text_len = self.text.len();
        let new_offset = match self.suballoc.alloc(new_units, AllocSide::Lo, text_len) {
            Some(off) => off,
            None => return false,
        };
        if old_units > 0 {
            let old_offset = self.contexts[ctx_idx].array_offset;
            self.suballoc.free(old_offset, old_units);
        }
        self.contexts[ctx_idx].array_offset = new_offset;
        true
    }

    // Rescale shrinks a state array. Mirrors Ppmd7_Rescale's branch at
    // Ppmd7.c:901-919: if the target bucket has a free block, swap to it
    // (pop i1, push old to i0); otherwise SplitBlock the existing block in
    // place — the first i1 units stay at the current address as the new
    // array, the (i0 - i1)-unit residue is bucketed onto smaller free lists.
    // No bump is consumed on the in-place path, which matters because over
    // many rescales the reference never grows lo_bump from shrinks.
    //
    // Collapse-to-unary (new_n == 1, new_units == 0) is handled by Rescale's
    // earlier branch (Ppmd7.c:881-898), which frees `stats` at bucket
    // U2I(n0) and copies the surviving state into the inline OneState slot.
    fn shrink_state_array(&mut self, ctx_idx: usize, old_n: usize, new_n: usize) {
        let old_units = Self::state_array_units(old_n);
        let new_units = Self::state_array_units(new_n);
        if old_units == 0 || new_units >= old_units {
            return;
        }
        if new_units == 0 {
            // Collapse to unary: free the whole array, clear the pointer.
            let old_offset = self.contexts[ctx_idx].array_offset;
            self.suballoc.free(old_offset, old_units);
            self.contexts[ctx_idx].array_offset = NULL_OFFSET;
            return;
        }
        let Some(i0) = Suballocator::bucket_for(old_units) else {
            return;
        };
        let Some(i1) = Suballocator::bucket_for(new_units) else {
            return;
        };
        if i0 == i1 {
            return;
        }
        let old_offset = self.contexts[ctx_idx].array_offset;
        if let Some(swap_offset) = self.suballoc.free_lists[i1].pop() {
            // Swap path: take a same-sized block from the target bucket,
            // return the oversized block to its bucket. Data lives in
            // self.contexts[ctx_idx].states (Vec), so no MEM_12_CPY needed.
            self.suballoc.free(old_offset, old_units);
            self.contexts[ctx_idx].array_offset = swap_offset;
        } else {
            // SplitBlock in place: keep the first I2U(i1) units at the same
            // address, bucket the residue. Matches Ppmd7_SplitBlock.
            let i0_units = Suballocator::bucket_units(i0) as u32;
            let i1_units = Suballocator::bucket_units(i1) as u32;
            self.suballoc.split_in_place(old_offset, i0_units, i1_units);
            // array_offset is unchanged.
        }
    }

    fn rescale(&mut self) -> Result<()> {
        let ctx = self.min_context;
        let original_state_count = self.contexts[ctx].states.len();
        let old_capacity = self.contexts[ctx].states.capacity();
        let mut states = self.contexts[ctx].states.clone();
        let found = self.found_state.index;
        if found != 0 {
            let state = states.remove(found);
            states.insert(0, state);
            self.found_state.index = 0;
        }
        let mut sum_freq = states[0].freq as u32;
        let mut esc_freq = self.contexts[ctx].summ_freq as u32 - sum_freq;
        let adder = u32::from(self.order_fall != 0);
        sum_freq = (sum_freq + 4 + adder) >> 1;
        states[0].freq = sum_freq as u8;
        for index in 1..states.len() {
            let freq = states[index].freq as u32;
            esc_freq -= freq;
            let freq = (freq + adder) >> 1;
            sum_freq += freq;
            states[index].freq = freq as u8;
            let mut j = index;
            while j > 0 && states[j].freq > states[j - 1].freq {
                states.swap(j, j - 1);
                j -= 1;
            }
        }
        while states.last().is_some_and(|state| state.freq == 0) {
            states.pop();
            esc_freq += 1;
        }
        if states.len() == 1 {
            let mut freq = states[0].freq as u32;
            while esc_freq > 1 {
                esc_freq >>= 1;
                freq = (freq + 1) >> 1;
            }
            states[0].freq = freq as u8;
            self.shrink_state_array(ctx, original_state_count, 1);
            self.contexts[ctx].states = states;
            let new_capacity = self.contexts[ctx].states.capacity();
            self.account_state_vec_resize(old_capacity, new_capacity)?;
            self.found_state.index = 0;
            return Ok(());
        }
        self.contexts[ctx].summ_freq = (sum_freq + esc_freq - (esc_freq >> 1)) as u16;
        self.shrink_state_array(ctx, original_state_count, states.len());
        self.contexts[ctx].states = states;
        let new_capacity = self.contexts[ctx].states.capacity();
        self.account_state_vec_resize(old_capacity, new_capacity)?;
        self.found_state.index = 0;
        Ok(())
    }

    fn account_state_vec_resize(&mut self, old_capacity: usize, new_capacity: usize) -> Result<()> {
        let old_bytes = states_allocation_bytes(old_capacity);
        let new_bytes = states_allocation_bytes(new_capacity);
        self.heap_bytes = self
            .heap_bytes
            .saturating_sub(old_bytes)
            .saturating_add(new_bytes);
        if self.heap_bytes > self.heap_limit {
            return Err(Error::InvalidData("RAR PPMd model memory limit exceeded"));
        }
        Ok(())
    }

    fn state(&self, state: StateRef) -> Result<State> {
        self.contexts
            .get(state.context)
            .and_then(|context| context.states.get(state.index))
            .copied()
            .ok_or(Error::InvalidData("RAR PPMd state reference is invalid"))
    }

    fn state_mut(&mut self, state: StateRef) -> Result<&mut State> {
        self.contexts
            .get_mut(state.context)
            .and_then(|context| context.states.get_mut(state.index))
            .ok_or(Error::InvalidData("RAR PPMd state reference is invalid"))
    }
}

#[derive(Debug, Clone, Copy)]
enum SeeRef {
    Dummy,
    Table(usize, usize),
}

impl RangeDecoder {
    fn new() -> Self {
        Self {
            range: 0xffff_ffff,
            code: 0,
            low: 0,
        }
    }

    fn init(&mut self, input: &mut impl PpmdByteReader) -> Result<()> {
        self.code = 0;
        self.range = 0xffff_ffff;
        self.low = 0;
        for _ in 0..4 {
            self.code = (self.code << 8) | input.read_ppmd_byte()? as u32;
        }
        if self.code == 0xffff_ffff {
            return Err(Error::InvalidData("RAR PPMd range code is invalid"));
        }
        Ok(())
    }

    fn get_threshold(&mut self, total: u32) -> Result<u32> {
        if total == 0 {
            return Err(Error::InvalidData("RAR PPMd frequency sum is zero"));
        }
        self.range /= total;
        Ok(self.code.wrapping_sub(self.low) / self.range)
    }

    fn decode(&mut self, start: u32, size: u32) {
        let start = start.wrapping_mul(self.range);
        self.low = self.low.wrapping_add(start);
        self.range = self.range.wrapping_mul(size);
    }

    fn decode_bit0(&mut self, size0: u32) {
        self.range = size0;
    }

    fn decode_bit1(&mut self, size0: u32) {
        self.low = self.low.wrapping_add(size0);
        self.range = (self.range & !(BIN_SCALE - 1)).wrapping_sub(size0);
    }

    fn normalize(&mut self, input: &mut impl PpmdByteReader) -> Result<()> {
        while (self.low ^ self.low.wrapping_add(self.range)) < TOP
            || (self.range < BOT && {
                self.range = self.low.wrapping_neg() & (BOT - 1);
                true
            })
        {
            self.code = (self.code << 8) | input.read_ppmd_byte()? as u32;
            self.range <<= 8;
            self.low <<= 8;
        }
        Ok(())
    }
}

/// One step of the binary-context probability update (Ppmd7 `UPDATE_1`,
/// `prob - ((prob + 32) >> 7)`).
///
/// `prob` always comes from a `bin_summ` entry, which is a `u16` holding a
/// `BIN_SCALE`-relative (14-bit) probability: rows start below `BIN_SCALE`
/// (see the `INIT_BIN_ESC` loop in `new`) and the update's fixed point is
/// `BIN_SCALE - 256`, so the value stays below `1 << 15`. The bound is what
/// keeps `prob + (1 << 5)` from wrapping and what lets callers store
/// `next_prob + (1 << INT_BITS)` back into a `u16` without truncation.
fn update_prob_1(prob: u32) -> u32 {
    debug_assert!(
        prob < 1 << 15,
        "binary-context probability out of range: {prob}"
    );
    prob - ((prob + (1 << 5)) >> INT_BITS)
}

/// Bit `bits` of `symbol + 0xc0`, used to index the binary-context column.
///
/// Only called with `bits` in `3..=4` (`bin_summ_index` uses `3` and `4`);
/// `bits > 8` would underflow `8 - bits` and, in release builds, mask the
/// shift amount into a silently wrong index rather than a panic.
fn hi_bits_flag(symbol: u8, bits: u32) -> u32 {
    debug_assert!(bits <= 8, "binary-context bit index out of range: {bits}");
    ((symbol as u32 + 0xc0) >> (8 - bits)) & (1 << bits)
}

// Upper bound on the number of live context records. The C reference
// (Ppmd7.c) has NO independent context cap — model restart is driven solely
// by suballocator exhaustion (`Ppmd7_AllocUnits`/`AllocUnitsRare` returning
// NULL). A context header is one 12-byte unit, and headers + state arrays
// share the pool, so the live context count can never exceed `pool_units`
// (= Size / UNIT_SIZE). Sizing the cap to that makes the suballocator the
// binding constraint, exactly as in the reference, while still bounding Vec
// growth defensively. A smaller cap (the old Size/16) forced a premature
// RestartModel that desynchronised the decoder from the reference.
fn model_context_limit(dictionary_mb: usize) -> usize {
    dictionary_mb
        .saturating_mul(1024 * 1024)
        .checked_div(ALLOC_UNIT_BYTES)
        .unwrap_or(usize::MAX)
        .max(MIN_MODEL_CONTEXTS)
}

// ── Range encoder (write side) ──────────────────────────────────────────────

/// Range coder for PPMd encoding: the exact inverse of [`RangeDecoder`].
#[derive(Debug, Clone)]
struct RangeEncoder {
    low: u32,
    range: u32,
    out: Vec<u8>,
}

impl RangeEncoder {
    fn new() -> Self {
        Self {
            low: 0,
            range: 0xffff_ffff,
            out: Vec::new(),
        }
    }

    fn encode(&mut self, start: u32, size: u32, total: u32) {
        self.range /= total;
        self.low = self.low.wrapping_add(start.wrapping_mul(self.range));
        self.range = self.range.wrapping_mul(size);
    }

    fn encode_bit0(&mut self, size0: u32) {
        self.range = size0;
    }

    fn encode_bit1(&mut self, size0: u32) {
        self.low = self.low.wrapping_add(size0);
        self.range = (self.range & !(BIN_SCALE - 1)).wrapping_sub(size0);
    }

    fn normalize(&mut self) {
        while (self.low ^ self.low.wrapping_add(self.range)) < TOP
            || (self.range < BOT && {
                self.range = self.low.wrapping_neg() & (BOT - 1);
                true
            })
        {
            self.out.push((self.low >> 24) as u8);
            self.range <<= 8;
            self.low <<= 8;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        for _ in 0..4 {
            self.out.push((self.low >> 24) as u8);
            self.low <<= 8;
        }
        self.out
    }
}

// ── PpmdEncoder ──────────────────────────────────────────────────────────────

/// PPMd variant-H block encoder (RAR 3.x/4.x m4/m5 members), ported from
/// bitplane's `rars` (Apache-2.0) `codec/ppmd.rs`. The decoder's model is reused
/// as-is; [`PpmdDecoder::encode_symbol`] narrows the range coder instead of
/// reading it, and every model update is shared with decoding.
#[derive(Debug)]
pub(crate) struct PpmdEncoder {
    model: PpmdDecoder,
    range: RangeEncoder,
    esc_char: u8,
}

impl PpmdEncoder {
    /// Start a fresh model (`0x80|0x20|order-1` block header by the caller).
    pub(crate) fn new(max_order: usize, esc_char: u8, dictionary_mb: usize) -> Result<Self> {
        if !(2..=64).contains(&max_order) {
            return Err(Error::InvalidData("RAR PPMd order is invalid"));
        }
        if dictionary_mb == 0 {
            return Err(Error::InvalidData("RAR PPMd dictionary size is invalid"));
        }
        let mut model = PpmdDecoder::new();
        model.reset_model(max_order, dictionary_mb);
        Ok(Self {
            model,
            range: RangeEncoder::new(),
            esc_char,
        })
    }

    /// Carry a model from one block into the next (the caller writes a
    /// `0x80|order-1` continuing header). Each block still gets a fresh range
    /// coder, so a member's packed bytes start on a byte boundary of their
    /// own while the model keeps its context across the chain.
    pub(crate) fn continuing(model: PpmdDecoder, esc_char: u8) -> Self {
        Self {
            model,
            range: RangeEncoder::new(),
            esc_char,
        }
    }

    /// End the block (escape + end symbol) and hand the model back for the
    /// next block to continue.
    pub(crate) fn finish_keeping_model(mut self) -> Result<(Vec<u8>, PpmdDecoder)> {
        self.model.encode_symbol(self.esc_char, &mut self.range)?;
        self.model.encode_symbol(2, &mut self.range)?;
        if crate::tuning::present("RAR_RS_MTTIME") {
            let states: usize = self.model.contexts.iter().map(|c| c.states.len()).sum();
            eprintln!(
                "MTTIME ppmd model contexts={} states={} state_bytes={} size_of_state={} size_of_context={}",
                self.model.contexts.len(),
                states,
                states * std::mem::size_of::<State>(),
                std::mem::size_of::<State>(),
                std::mem::size_of::<Context>(),
            );
            eprintln!(
                "MTTIME ppmd work probes={} escapes={} scanned={} summed={} swept={} touched={}",
                self.model.probes,
                self.model.escapes,
                self.model.scanned,
                self.model.summed,
                self.model.swept,
                self.model.scanned + self.model.summed + self.model.swept,
            );
        }
        Ok((self.range.finish(), self.model))
    }

    pub(crate) fn encode_literal(&mut self, symbol: u8) -> Result<()> {
        self.model.encode_symbol(symbol, &mut self.range)?;
        if symbol == self.esc_char {
            self.model.encode_symbol(1, &mut self.range)?;
        }
        Ok(())
    }

    pub(crate) fn encode_repeat_offset_one(&mut self, length: usize) -> Result<()> {
        if !(4..=259).contains(&length) {
            return Err(Error::InvalidData(
                "RAR PPMd offset-one repeat length is invalid",
            ));
        }
        self.model.encode_symbol(self.esc_char, &mut self.range)?;
        self.model.encode_symbol(5, &mut self.range)?;
        self.model
            .encode_symbol((length - 4) as u8, &mut self.range)?;
        Ok(())
    }

    pub(crate) fn encode_match(&mut self, offset: usize, length: usize) -> Result<()> {
        if !(2..=0x1000001).contains(&offset) || !(32..=287).contains(&length) {
            return Err(Error::InvalidData("RAR PPMd match is invalid"));
        }
        let encoded_offset = offset - 2;
        self.model.encode_symbol(self.esc_char, &mut self.range)?;
        self.model.encode_symbol(4, &mut self.range)?;
        self.model
            .encode_symbol(((encoded_offset >> 16) & 0xff) as u8, &mut self.range)?;
        self.model
            .encode_symbol(((encoded_offset >> 8) & 0xff) as u8, &mut self.range)?;
        self.model
            .encode_symbol((encoded_offset & 0xff) as u8, &mut self.range)?;
        self.model
            .encode_symbol((length - 32) as u8, &mut self.range)?;
        Ok(())
    }

    /// Bits spent so far, to fractional precision. log2 of the range register
    /// falls as symbols narrow the interval and rises by eight for every byte
    /// normalisation flushes, so the difference between two readings is the
    /// cost of whatever was coded between them. The tokeniser reads this to
    /// price escape tokens against the literals they would replace.
    pub(crate) fn spent_bits(&self) -> f64 {
        8.0 * self.range.out.len() as f64 - f64::from(self.range.range.max(1)).log2()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The RAR3/4 PPMd parameters rars (and WinRAR) use for m4/m5 members.
    const ORDER: usize = 8;
    const ESC: u8 = 2;
    const MB: usize = 1;

    struct SliceReader<'a> {
        data: &'a [u8],
        pos: usize,
    }

    impl<'a> SliceReader<'a> {
        fn new(data: &'a [u8]) -> Self {
            Self { data, pos: 0 }
        }
    }

    impl PpmdByteReader for SliceReader<'_> {
        fn read_ppmd_byte(&mut self) -> Result<u8> {
            let byte = *self.data.get(self.pos).ok_or(Error::NeedMoreInput)?;
            self.pos += 1;
            Ok(byte)
        }
    }

    /// Fresh-block header: reset flag + order (no explicit escape byte).
    fn fresh_header() -> u8 {
        0x80 | 0x20 | (ORDER as u8 - 1)
    }

    /// Continuing-block header: same order, model kept from the previous block.
    fn continuing_header() -> u8 {
        0x80 | (ORDER as u8 - 1)
    }

    /// The bytes a fresh block feeds the range decoder: the max-MB byte
    /// (`dictionary_mb - 1`), then the packed range stream.
    fn fresh_stream(packed: &[u8]) -> Vec<u8> {
        let mut stream = vec![(MB - 1) as u8];
        stream.extend_from_slice(packed);
        stream
    }

    fn required(decoder: &mut PpmdDecoder, reader: &mut SliceReader<'_>) -> Result<u8> {
        decoder
            .decode_symbol(reader)?
            .ok_or(Error::InvalidData("PPMd stream ended early"))
    }

    fn copy_match(out: &mut Vec<u8>, offset: usize, length: usize) {
        for _ in 0..length {
            let byte = out[out.len() - offset];
            out.push(byte);
        }
    }

    /// Decode a PPMd symbol stream exactly like `rar29::decode_ppmd` does:
    /// literals pass through, escapes introduce a command (1 = literal
    /// escape, 2/None = end, 4 = match, 5 = offset-one repeat).
    fn decode_block(decoder: &mut PpmdDecoder, reader: &mut SliceReader<'_>) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        while let Some(symbol) = decoder.decode_symbol(reader)? {
            if symbol != ESC {
                out.push(symbol);
                continue;
            }
            let Some(command) = decoder.decode_symbol(reader)? else {
                break;
            };
            match command {
                0 | 2 => break,
                1 | 6..=u8::MAX => out.push(ESC),
                4 => {
                    let mut offset = 0usize;
                    for _ in 0..3 {
                        offset = (offset << 8) | required(decoder, reader)? as usize;
                    }
                    let length = required(decoder, reader)? as usize + 32;
                    copy_match(&mut out, offset + 2, length);
                }
                5 => {
                    let length = required(decoder, reader)? as usize + 4;
                    copy_match(&mut out, 1, length);
                }
                unexpected => panic!("unknown PPMd escape command {unexpected}"),
            }
        }
        Ok(out)
    }

    fn encode_all(payload: &[u8]) -> Vec<u8> {
        let mut encoder = PpmdEncoder::new(ORDER, ESC, MB).unwrap();
        for &byte in payload {
            encoder.encode_literal(byte).unwrap();
        }
        encoder.finish_keeping_model().unwrap().0
    }

    fn decode_fresh(packed: &[u8]) -> Result<Vec<u8>> {
        let mut decoder = PpmdDecoder::new();
        let mut esc = ESC;
        let stream = fresh_stream(packed);
        let mut reader = SliceReader::new(&stream);
        decoder.decode_init(fresh_header(), &mut reader, &mut esc)?;
        decode_block(&mut decoder, &mut reader)
    }

    #[test]
    fn literals_roundtrip_through_the_range_coder() {
        let payload = b"the quick brown fox jumps over the lazy dog, again and again";
        let decoded = decode_fresh(&encode_all(payload)).unwrap();
        assert_eq!(decoded, payload);
    }

    #[test]
    fn literal_equal_to_the_escape_byte_is_escaped() {
        let payload = [b'a', ESC, b'b'];
        let decoded = decode_fresh(&encode_all(&payload)).unwrap();
        assert_eq!(decoded, [b'a', ESC, b'b']);
    }

    #[test]
    fn match_and_repeat_commands_expand_to_the_original_output() {
        let mut expected = Vec::new();
        let mut encoder = PpmdEncoder::new(ORDER, ESC, MB).unwrap();
        for &byte in b"banana" {
            encoder.encode_literal(byte).unwrap();
            expected.push(byte);
        }
        // Copy from distance 6 (the whole "banana") and then extend the last
        // byte eight times.
        encoder.encode_match(6, 40).unwrap();
        copy_match(&mut expected, 6, 40);
        encoder.encode_repeat_offset_one(8).unwrap();
        copy_match(&mut expected, 1, 8);
        encoder.encode_literal(b'z').unwrap();
        expected.push(b'z');
        let (packed, _) = encoder.finish_keeping_model().unwrap();

        let decoded = decode_fresh(&packed).unwrap();
        assert_eq!(decoded, expected);
    }

    #[test]
    fn a_continuing_block_keeps_the_model_from_the_previous_block() {
        let mut first = PpmdEncoder::new(ORDER, ESC, MB).unwrap();
        for &byte in b"first block content " {
            first.encode_literal(byte).unwrap();
        }
        let (packed_a, model) = first.finish_keeping_model().unwrap();

        let mut second = PpmdEncoder::continuing(model, ESC);
        for &byte in b"second block content" {
            second.encode_literal(byte).unwrap();
        }
        let (packed_b, _) = second.finish_keeping_model().unwrap();

        let mut decoder = PpmdDecoder::new();
        let mut esc = ESC;
        let stream_a = fresh_stream(&packed_a);
        let mut reader_a = SliceReader::new(&stream_a);
        decoder
            .decode_init(fresh_header(), &mut reader_a, &mut esc)
            .unwrap();
        assert_eq!(
            decode_block(&mut decoder, &mut reader_a).unwrap(),
            b"first block content "
        );

        let mut reader_b = SliceReader::new(&packed_b);
        decoder
            .decode_init(continuing_header(), &mut reader_b, &mut esc)
            .unwrap();
        assert_eq!(
            decode_block(&mut decoder, &mut reader_b).unwrap(),
            b"second block content"
        );
    }

    #[test]
    fn a_continuing_header_without_a_model_is_rejected() {
        let mut decoder = PpmdDecoder::new();
        let mut esc = ESC;
        let mut reader = SliceReader::new(&[0, 0, 0, 0]);
        let error = decoder
            .decode_init(continuing_header(), &mut reader, &mut esc)
            .unwrap_err();
        assert!(matches!(error, Error::InvalidData(_)), "{error:?}");
    }

    #[test]
    fn invalid_headers_and_encoder_arguments_are_rejected() {
        // Order bits 0 encode order 1, which the format does not allow.
        let stream = fresh_stream(&[0, 0, 0, 0]);
        let mut decoder = PpmdDecoder::new();
        let mut esc = ESC;
        let mut reader = SliceReader::new(&stream);
        assert!(matches!(
            decoder.decode_init(0x80 | 0x20, &mut reader, &mut esc),
            Err(Error::InvalidData(_))
        ));
        assert!(matches!(
            PpmdEncoder::new(1, ESC, MB),
            Err(Error::InvalidData(_))
        ));
        assert!(matches!(
            PpmdEncoder::new(ORDER, ESC, 0),
            Err(Error::InvalidData(_))
        ));
    }

    #[test]
    fn truncated_and_out_of_range_streams_error_instead_of_panicking() {
        let mut decoder = PpmdDecoder::new();
        let mut esc = ESC;
        // Only the max-MB byte: the range code needs four more.
        let mut short = SliceReader::new(&[0]);
        assert!(matches!(
            decoder.decode_init(fresh_header(), &mut short, &mut esc),
            Err(Error::NeedMoreInput)
        ));
        // A range code of all ones is the reserved invalid value.
        let stream = fresh_stream(&[0xff; 4]);
        let mut all_ones = SliceReader::new(&stream);
        assert!(matches!(
            decoder.decode_init(fresh_header(), &mut all_ones, &mut esc),
            Err(Error::InvalidData(_))
        ));

        let mut encoder = PpmdEncoder::new(ORDER, ESC, MB).unwrap();
        assert!(matches!(
            encoder.encode_match(1, 40),
            Err(Error::InvalidData(_))
        ));
        assert!(matches!(
            encoder.encode_match(3, 31),
            Err(Error::InvalidData(_))
        ));
        assert!(matches!(
            encoder.encode_repeat_offset_one(3),
            Err(Error::InvalidData(_))
        ));
    }

    #[test]
    fn a_large_skewed_payload_roundtrips_through_the_suballocator() {
        let mut payload = Vec::with_capacity(24 * 1024);
        let line = b"the model keeps allocating contexts for this repeated line\n";
        while payload.len() < 24 * 1024 {
            payload.extend_from_slice(line);
        }
        payload.truncate(24 * 1024);
        let decoded = decode_fresh(&encode_all(&payload)).unwrap();
        assert_eq!(decoded, payload);
    }

    #[test]
    fn model_heap_cap_rejects_context_growth_with_a_data_error() {
        let mut decoder = PpmdDecoder::new();
        decoder.reset_model(4, 1);
        decoder.heap_limit = decoder.heap_bytes + 64;
        let err = decoder
            .push_context(Context {
                states: vec![State {
                    symbol: b'a',
                    freq: 1,
                    successor: Successor::None,
                }],
                summ_freq: 0,
                suffix: Some(0),
                header_offset: NULL_OFFSET,
                array_offset: NULL_OFFSET,
            })
            .unwrap_err();
        assert!(matches!(
            err,
            Error::InvalidData("RAR PPMd model memory limit exceeded")
        ));
    }

    #[test]
    fn suballoc_alloc_until_exhaustion() {
        // Pool needs the text reservation (1/8) plus units area. 16 units
        // total gives 2-unit text region + 14 units of headroom for bumping.
        let mut suballoc = Suballocator::default();
        suballoc.reset(16 * ALLOC_UNIT_BYTES);
        // 14 units between lo_bump and hi_bump → 7 × 2-unit blocks.
        for _ in 0..7 {
            assert!(suballoc.alloc(2, AllocSide::Lo, 0).is_some());
        }
        assert!(suballoc.alloc(2, AllocSide::Lo, 0).is_none()); // pool full
    }

    #[test]
    fn glue_merges_adjacent_free_blocks() {
        let mut suballoc = Suballocator::default();
        suballoc.reset(16 * ALLOC_UNIT_BYTES);
        // Four consecutive 1-unit blocks from the Lo side are adjacent.
        let a = suballoc.alloc(1, AllocSide::Lo, 0).unwrap();
        let b = suballoc.alloc(1, AllocSide::Lo, 0).unwrap();
        let c = suballoc.alloc(1, AllocSide::Lo, 0).unwrap();
        let d = suballoc.alloc(1, AllocSide::Lo, 0).unwrap();
        assert_eq!(b, a + 1);
        assert_eq!(c, a + 2);
        assert_eq!(d, a + 3);
        suballoc.free(a, 1);
        suballoc.free(b, 1);
        suballoc.free(c, 1);
        suballoc.free(d, 1);
        assert_eq!(suballoc.free_lists[0].len(), 4);
        assert!(suballoc.free_lists[3].is_empty());
        suballoc.glue();
        // The 4-adjacent run becomes one 4-unit block in bucket 3.
        assert!(suballoc.free_lists[0].is_empty());
        assert_eq!(suballoc.free_lists[3].len(), 1);
        assert_eq!(suballoc.alloc(4, AllocSide::Lo, 0), Some(a));
    }

    #[test]
    fn glue_keeps_non_adjacent_blocks_separate() {
        let mut suballoc = Suballocator::default();
        suballoc.reset(16 * ALLOC_UNIT_BYTES);
        // Two 1-unit blocks separated by a still-live 2-unit allocation.
        let a = suballoc.alloc(1, AllocSide::Lo, 0).unwrap();
        let _live = suballoc.alloc(2, AllocSide::Lo, 0).unwrap();
        let b = suballoc.alloc(1, AllocSide::Lo, 0).unwrap();
        suballoc.free(a, 1);
        suballoc.free(b, 1);
        suballoc.glue();
        // Still two separate 1-unit free entries; no merged 2-unit block.
        assert_eq!(suballoc.free_lists[0].len(), 2);
    }

    #[test]
    fn glue_splits_oversized_run_into_buckets() {
        let mut suballoc = Suballocator::default();
        suballoc.reset(256 * ALLOC_UNIT_BYTES);
        // Three adjacent 64-unit allocs → a run of 192 units after freeing.
        let bucket_64 = Suballocator::bucket_for(64).unwrap();
        assert_eq!(Suballocator::bucket_units(bucket_64), 64);
        let a = suballoc.alloc(64, AllocSide::Lo, 0).unwrap();
        let b = suballoc.alloc(64, AllocSide::Lo, 0).unwrap();
        let c = suballoc.alloc(64, AllocSide::Lo, 0).unwrap();
        assert_eq!(b, a + 64);
        assert_eq!(c, a + 128);
        suballoc.free(a, 64);
        suballoc.free(b, 64);
        suballoc.free(c, 64);
        suballoc.glue();
        // One 128-unit block plus one 64-unit block, in address order.
        let bucket_128 = Suballocator::bucket_for(128).unwrap();
        assert_eq!(suballoc.free_lists[bucket_128].len(), 1);
        assert_eq!(suballoc.free_lists[bucket_64].len(), 1);
        assert_eq!(suballoc.free_lists[bucket_128][0], a);
        assert_eq!(suballoc.free_lists[bucket_64][0], a + 128);
    }

    // The glue fill pass must re-bucket runs in the reference order: higher
    // buckets first, and within a bucket oldest free block first. The decoder
    // pops these lists LIFO, so a different order changes which offset the
    // next allocation gets and desynchronises real PPMd streams.
    #[test]
    fn glue_preserves_reference_visit_order() {
        let mut suballoc = Suballocator::default();
        suballoc.reset(16 * ALLOC_UNIT_BYTES);
        // Pairs of non-adjacent free blocks in buckets 0 (1 unit) and 1
        // (2 units), separated by live allocations.
        let x = suballoc.alloc(1, AllocSide::Lo, 0).unwrap();
        let _live1 = suballoc.alloc(2, AllocSide::Lo, 0).unwrap();
        let y = suballoc.alloc(1, AllocSide::Lo, 0).unwrap();
        let _gap = suballoc.alloc(2, AllocSide::Lo, 0).unwrap();
        let p = suballoc.alloc(2, AllocSide::Lo, 0).unwrap();
        let _live2 = suballoc.alloc(2, AllocSide::Lo, 0).unwrap();
        let q = suballoc.alloc(2, AllocSide::Lo, 0).unwrap();
        suballoc.free(x, 1);
        suballoc.free(y, 1);
        suballoc.free(p, 2);
        suballoc.free(q, 2);
        suballoc.glue();
        assert_eq!(suballoc.free_lists[0], vec![x, y]);
        assert_eq!(suballoc.free_lists[1], vec![p, q]);
    }
}
