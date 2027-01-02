//! Hash-chain match finding for the RAR5 encoder: short-window chains, the
//! long-range sample table and the four-slot repeat-distance cache.
//!
//! `TreeMatchFinder` is ported from the `rars` project (Apache-2.0)
//! `codec/match_finder.rs`; the hash-chain and long-range finders are original
//! to this repository. See NOTICE and THIRD_PARTY_LICENSES.md.

use std::collections::HashMap;

use crate::codec::lzss_huff::DIST_CACHE_SIZE;
use crate::codec::lzss_huff::profile;

/// Sampling step of the long-range hash table: one 4-byte sample per
/// `LONG_RANGE_STEP` bytes of history. Finer steps catch more matches at
/// higher memory cost; 16 bytes keeps the table at ~2x the history size
/// in memory (entries are 8 bytes and the table is double-hashed).
pub const LONG_RANGE_STEP: usize = 16;

/// Long-range history window: match distances beyond the near window
/// (tail + chunk, a few MiB) are found through a sampled hash table over
/// the most recent input. Match distances are inherently bounded by the
/// dictionary (the decoder window can only reach `dict_size` back —
/// WinRAR 7.30 also refuses to compress a beyond-dictionary distant copy
/// at default or `-md32m`, and only does so with a dictionary that covers
/// the distance), so the retained history never needs to exceed
/// `LONG_RANGE_MAX.min(dictionary)`. The 128 MiB cap additionally bounds
/// table memory for huge dictionaries: history + table stay under ~256
/// MiB even for multi-GiB (or RAR7) dictionaries. WinRAR's `-mcl` long
/// range search works the same way (sampled, bounded memory).
pub const LONG_RANGE_MAX: usize = 128 * 1024 * 1024;

/// Open-addressing hash table mapping a 4-byte sample hash to its most
/// recent position inside the long-range history (a relative offset).
///
/// Keys are stored through [`LongRangeTable::slot_key`] so 0 marks an
/// empty slot; values are i32 because the history is bounded by
/// [`LONG_RANGE_MAX`]. The table starts small and grows geometrically as
/// history is pushed, so memory tracks the actual data size instead of the
/// declared dictionary.
struct LongRangeTable {
    keys: Vec<u32>,
    vals: Vec<i32>,
    /// Second-newest offset per key. The multi-threaded encoder pre-builds
    /// the table over a whole window before any slice parses, so a slice's
    /// own positions are already in it: a probe at a position that is the
    /// newest occurrence of its 4-byte window would find itself (distance
    /// 0) and miss the real copy source it shadows. Keeping the previous
    /// occurrence lets the probe fall back to it. The sequential encoder
    /// pushes history incrementally (never the chunk being parsed), so its
    /// newest entry is always valid and this slot is never consulted.
    vals2: Vec<i32>,
    mask: usize,
}

/// Smallest initial capacity (entries); grows on demand up to the size
/// needed for [`LONG_RANGE_MAX`] of history.
const TABLE_MIN_CAP: usize = 1024;

impl LongRangeTable {
    /// Largest table capacity needed for `history_max` bytes of history
    /// (one sample per [`LONG_RANGE_STEP`] bytes, kept at <= 50% load).
    fn max_cap_for(history_max: usize) -> usize {
        let samples = history_max / LONG_RANGE_STEP;
        (samples * 2).max(TABLE_MIN_CAP).next_power_of_two()
    }

    /// Allocate a table with exactly `cap` entries (a power of two).
    fn with_capacity(cap: usize) -> Self {
        Self {
            keys: vec![0; cap],
            vals: vec![0; cap],
            vals2: vec![0; cap],
            mask: cap - 1,
        }
    }

    fn cap(&self) -> usize {
        self.keys.len()
    }

    /// Grow the table so it can hold `samples` samples (<= 50% load),
    /// rehashing the existing entries; never exceeds `max_cap`.
    fn grow_to(&mut self, samples: usize, max_cap: usize) {
        let want = (samples * 2)
            .max(TABLE_MIN_CAP)
            .next_power_of_two()
            .min(max_cap);
        if want <= self.cap() {
            return;
        }
        let mut grown = LongRangeTable::with_capacity(want);
        for (i, k) in self.keys.iter().enumerate() {
            if *k != 0 {
                // Insert the second-newest first so the newest ends up in
                // `vals` and the chain survives the rehash. `slot_key` is
                // not invertible, so only the already-transformed value is
                // available here; `insert_slot` takes it as-is.
                let v2 = self.vals2[i];
                if v2 != 0 {
                    grown.insert_slot(*k, v2);
                }
                grown.insert_slot(*k, self.vals[i]);
            }
        }
        *self = grown;
    }
    /// table from scratch (used when the window slides).
    fn clear_and_rebuild(&mut self, hist: &[u8], max_cap: usize) {
        self.grow_to(hist.len() / LONG_RANGE_STEP, max_cap);
        self.keys.fill(0);
        let mut off = 0usize;
        while off + 4 <= hist.len() {
            let key = long_hash4(hist, off);
            self.insert(key, off as i32);
            off += LONG_RANGE_STEP;
        }
    }

    /// Stored representation of a hash key: never 0 (the empty-slot
    /// sentinel). Plain `key + 1` overflowed at `u32::MAX` — in release the
    /// wrap to 0 made the slot look empty (the entry became silently
    /// invisible to probes), in debug it panicked. No map from `u32` into
    /// the nonzero `u32` values can be injective, so this merges exactly
    /// one pair, `{0, u32::MAX}`; every other key keeps its own value. A
    /// merged pair can only make a probe return the other key's offset,
    /// which `find_from` re-verifies against the real bytes — it costs a
    /// candidate, never returns a wrong match.
    #[inline]
    fn slot_key(key: u32) -> u32 {
        key.wrapping_add(1).max(1)
    }

    #[inline]
    fn probe(&self, slot: u32) -> usize {
        (slot.wrapping_mul(0x9E3779B1) as usize) & self.mask
    }

    /// Insert or refresh `(key, offset)` — the newest position wins for
    /// repeated keys (LZ favors the most recent candidate); the previous
    /// newest drops to the second slot (see [`LongRangeTable::vals2`]).
    fn insert(&mut self, key: u32, offset: i32) {
        self.insert_slot(Self::slot_key(key), offset);
    }

    /// [`Self::insert`] for an already-transformed value; the rehash only
    /// has the stored slot form left.
    fn insert_slot(&mut self, slot: u32, offset: i32) {
        debug_assert!(slot != 0, "0 is the empty-slot sentinel");
        let mut i = self.probe(slot);
        let step = 1;
        loop {
            if self.keys[i] == 0 || self.keys[i] == slot {
                if self.keys[i] == slot {
                    self.vals2[i] = self.vals[i];
                }
                self.keys[i] = slot;
                self.vals[i] = offset;
                return;
            }
            i = (i + step) & self.mask;
        }
    }

    /// Most recent offset for `key` strictly before `limit` (hist-relative):
    /// the newest entry when it qualifies, else the second-newest. Used by
    /// the pre-built-table path where the newest can be the probing
    /// position itself (self-shadowing).
    #[inline]
    fn get_before(&self, key: u32, limit: i32) -> Option<i32> {
        let key = Self::slot_key(key);
        let mut i = self.probe(key);
        loop {
            match self.keys[i] {
                0 => return None,
                k if k == key => {
                    let v = self.vals[i];
                    if v < limit {
                        return Some(v);
                    }
                    let v2 = self.vals2[i];
                    return (v2 != 0 && v2 < limit).then_some(v2);
                }
                _ => i = (i + 1) & self.mask,
            }
        }
    }

    /// Drop all entries (used when the history window slides).
    fn clear(&mut self) {
        self.keys.fill(0);
    }
}

/// 4-byte sample hash used by both the long-range table and the finder.
fn long_hash4(data: &[u8], pos: usize) -> u32 {
    let h = (data[pos] as u32)
        | ((data[pos + 1] as u32) << 8)
        | ((data[pos + 2] as u32) << 16)
        | ((data[pos + 3] as u32) << 24);
    h.wrapping_mul(0x9E3779B1)
}

/// Long-range match history: a sliding window of input bytes plus a
/// sampled hash table over it. Matches found here have distances up to
/// the history length; the history itself is bounded by both
/// [`LONG_RANGE_MAX`] and the encoder's dictionary window (candidates
/// beyond the window can never be emitted, so keeping them wastes table
/// memory and lookup time). The window slides by dropping the oldest
/// bytes and rebuilding the table when full.
pub struct LongRange {
    hist: Vec<u8>,
    table: LongRangeTable,
    /// Largest table capacity needed for `max_hist` bytes of history.
    max_cap: usize,
    /// Maximum match distance (the encoder's dictionary window).
    window: usize,
    /// History bound: `LONG_RANGE_MAX.min(window)`.
    max_hist: usize,
    /// Total bytes ever pushed (absolute stream length covered). `base()`
    /// derives the absolute offset of `hist[0]` after window slides.
    total_pushed: usize,
}

impl LongRange {
    pub fn new(window: usize) -> Self {
        let max_hist = LONG_RANGE_MAX.min(window.max(LONG_RANGE_STEP));
        Self {
            // Memory tracks the actual history: the buffer and the sample
            // table start small and grow on demand, instead of paying
            // ~2x the declared dictionary up front (64 MiB at the default
            // 32 MiB dict, even for a one-byte archive).
            hist: Vec::new(),
            table: LongRangeTable::with_capacity(TABLE_MIN_CAP),
            max_cap: LongRangeTable::max_cap_for(max_hist),
            window,
            max_hist,
            total_pushed: 0,
        }
    }

    pub fn reset(&mut self) {
        self.hist.clear();
        self.table.clear();
    }

    /// Current history length in bytes (≤ [`LONG_RANGE_MAX`]). Assertions in
    /// this module's tests read it; nothing on the encode path does.
    #[allow(dead_code)]
    pub fn hist_len(&self) -> usize {
        self.hist.len()
    }

    #[inline]
    fn hash4(&self, data: &[u8], pos: usize) -> u32 {
        long_hash4(data, pos)
    }

    /// Find the longest match for `chunk[pos..]` against the history.
    /// `min_dist` skips candidates the near match finder already covers
    /// (distances up to tail + chunk); candidates beyond `self.window`
    /// are rejected (the decoder window could not reach them).
    ///
    /// Only this module's tests probe the long-range finder directly; the
    /// chunked encoder reaches history through [`Self::push`].
    #[allow(dead_code)]
    pub fn find(
        &self,
        chunk: &[u8],
        pos: usize,
        min_dist: usize,
        max_len: usize,
    ) -> Option<(u32, usize)> {
        // The query chunk directly abuts the history end, so its anchor
        // (absolute stream position) is simply total pushed bytes.
        self.find_from(chunk, pos, self.total_pushed, min_dist, max_len)
    }

    /// Append `chunk` to the history, sliding the window and rebuilding
    /// the sample table when the bound is exceeded. Call after the chunk
    /// has been matched (so the chunk itself is searchable later).
    ///
    /// To keep the amortized cost linear, the window drops back to half
    /// its size (not just the overflow) before rebuilding the table; the
    /// long-range reachable distance then oscillates between
    /// `max_hist/2` and `max_hist`.
    /// Account for `len` bytes without indexing them, because they are older than
    /// the history bound and so can never be candidates.
    ///
    /// They must precede everything this table has already indexed: `base()`
    /// derives the absolute offset of `hist[0]` as `total_pushed - hist.len()`,
    /// which only holds while the retained bytes are the most recent ones
    /// overall.
    #[cfg_attr(not(feature = "parallel"), allow(dead_code))]
    pub(crate) fn skip(&mut self, len: usize) {
        self.total_pushed += len;
    }

    pub fn push(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        self.total_pushed += chunk.len();
        if chunk.len() >= self.max_hist {
            // A single chunk fills (or exceeds) the whole window: keep
            // only its tail and rebuild the table from scratch.
            let tail = &chunk[chunk.len() - self.max_hist..];
            self.hist.clear();
            self.hist.extend_from_slice(tail);
            self.rebuild_table();
            return;
        }
        if self.hist.len() + chunk.len() > self.max_hist {
            // Keep the full `max_hist` window rather than halving it. The
            // near finder (tail + chunk) already covers distances up to
            // `near_max`; this table must cover everything beyond that, up to
            // the dictionary window. If it only kept `max_hist/2`, its whole
            // retained history would sit inside the near finder's reach, while
            // its *minimum* candidate distance (`near_max + 1`) would fall
            // short of that history — so it could never return a match. That
            // left the third member of a solid chain (whose only references to
            // the previous member sit near the dictionary edge) unable to chain
            // at all.
            let drop = (self.hist.len() + chunk.len() - self.max_hist).min(self.hist.len());
            self.hist.drain(0..drop);
            self.rebuild_table();
        }
        let base = self.hist.len();
        self.hist.extend_from_slice(chunk);
        // Grow the table for the new sample count, then index the new
        // region only (existing entries stay valid).
        self.table
            .grow_to(self.hist.len() / LONG_RANGE_STEP, self.max_cap);
        let mut off = base;
        while off + 4 <= self.hist.len() {
            let key = self.hash4(&self.hist, off);
            self.table.insert(key, off as i32);
            off += LONG_RANGE_STEP;
        }
    }

    fn rebuild_table(&mut self) {
        self.table.clear_and_rebuild(&self.hist, self.max_cap);
    }

    /// Absolute stream offset of `hist[0]` (total pushed minus what the
    /// sliding window still holds).
    pub(crate) fn hist_base(&self) -> usize {
        self.total_pushed - self.hist.len()
    }

    /// Total bytes ever pushed (the absolute stream position of the
    /// history end).
    pub(crate) fn total_pushed(&self) -> usize {
        self.total_pushed
    }

    /// Maximum match distance this table was built for.
    #[cfg_attr(not(feature = "parallel"), allow(dead_code))]
    pub(crate) fn window(&self) -> usize {
        self.window
    }

    /// Read-only view of the retained history bytes (callers seed a fresh
    /// table for parallel workers with the same content).
    #[cfg_attr(not(feature = "parallel"), allow(dead_code))]
    pub(crate) fn hist_bytes(&self) -> &[u8] {
        &self.hist
    }

    /// Like [`Self::find`], but the query chunk starts at absolute stream
    /// position `anchor` (history may cover more than just the bytes right
    /// before it, e.g. when several slices of one buffer are encoded in
    /// parallel against a shared table). Candidates at or after `anchor`
    /// are rejected; distances are measured from the true absolute
    /// positions, so emitted matches stay valid LZ.
    pub(crate) fn find_from(
        &self,
        chunk: &[u8],
        pos: usize,
        anchor: usize,
        min_dist: usize,
        max_len: usize,
    ) -> Option<(u32, usize)> {
        if pos + 4 > chunk.len() {
            return None;
        }
        // The query position must lie inside the retained window: when the
        // history was truncated (input larger than the window), positions
        // older than `hist_base` are gone and there is no candidate. This
        // happens with small dictionaries against a large chunk (and with
        // multi-window MT chains); without the guard the subtraction below
        // underflows.
        let query_abs = anchor + pos;
        if query_abs < self.hist_base() {
            return None;
        }
        let key = self.hash4(chunk, pos);
        // Strictly before the probing position: in a pre-built table the
        // newest entry for this key can be the probing position itself
        // (self-shadow), so ask for the newest qualifying entry and let
        // the table fall back to the previous occurrence.
        let cand = self
            .table
            .get_before(key, (query_abs - self.hist_base()) as i32)? as usize;
        let cand_abs = self.hist_base() + cand;
        if cand_abs >= anchor {
            return None;
        }
        let dist = anchor + pos - cand_abs;
        if dist < min_dist || dist > self.window {
            return None;
        }
        // Comparisons may read past `anchor` into later slices' plaintext:
        // those are real input bytes, and overlap semantics keep every
        // referenced source strictly behind the destination.
        let limit = max_len.min(self.hist.len() - cand).min(chunk.len() - pos);
        if limit < 2 {
            return None;
        }
        let len = long_match_len(&self.hist, chunk, cand, pos, limit);
        (len >= 2).then_some((dist as u32, len))
    }
}

/// Compare `hist[cand..]` against `chunk[pos..]`, capped at `limit`
/// (both slices' remaining lengths included), using 64-bit word compares
/// with a scalar tail.
fn long_match_len(hist: &[u8], chunk: &[u8], cand: usize, pos: usize, limit: usize) -> usize {
    let mut l = 0;
    while l + 8 <= limit {
        let a = u64::from_le_bytes(hist[cand + l..cand + l + 8].try_into().unwrap());
        let b = u64::from_le_bytes(chunk[pos + l..pos + l + 8].try_into().unwrap());
        if a != b {
            return l + ((a ^ b).trailing_zeros() / 8) as usize;
        }
        l += 8;
    }
    while l < limit && hist[cand + l] == chunk[pos + l] {
        l += 1;
    }
    l
}

pub struct MatchFinder<'a> {
    data: &'a [u8],
    size: usize,
    head: Vec<i32>,
    prev: Vec<i32>,
    min_match: usize,
    max_match: usize,
    chain_len: usize,
    window: usize,
    hash_mask: usize,
    prev_mask: usize,
    /// Added to every stored position, so a slot left over from an earlier
    /// epoch reads as `< base` and needs no clearing. See `MatchFinder::reuse`.
    base: i32,
}

const HASH_BITS: usize = 20;
const HASH_SIZE: usize = 1 << HASH_BITS;

/// Hint that the cache line holding `addr` will be read soon.
///
/// `prfm` is AArch64's `prefetcht0`: the same "into L1, for a read" hint. Both
/// forms are pure hints — they never fault and never change memory — so the
/// only requirement is that the address is computable.
#[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
#[inline]
fn prefetch_line(addr: *const u8) {
    #[cfg(target_arch = "x86")]
    // SAFETY: `_mm_prefetch` has no memory-safety requirements.
    unsafe {
        std::arch::x86::_mm_prefetch(addr.cast(), std::arch::x86::_MM_HINT_T0);
    }
    #[cfg(target_arch = "x86_64")]
    // SAFETY: `_mm_prefetch` has no memory-safety requirements.
    unsafe {
        std::arch::x86_64::_mm_prefetch(addr.cast(), std::arch::x86_64::_MM_HINT_T0);
    }
    #[cfg(target_arch = "aarch64")]
    // SAFETY: `prfm` neither faults nor writes.
    unsafe {
        // `core::arch::aarch64::_prefetch` is still unstable
        // (`stdarch_aarch64_prefetch`, rust-lang/rust#117217), so the hint is
        // issued directly.
        std::arch::asm!(
            "prfm pldl1keep, [{addr}]",
            addr = in(reg) addr,
            options(nostack, readonly, preserves_flags)
        );
    }
}

/// Hint the cache for the byte the chain walk is about to compare.
#[inline]
fn prefetch(data: *const u8, offset: usize) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
    {
        // SAFETY: reading a byte through the pointer only needs it to be
        // derived from a live slice, which the caller guarantees, and a
        // prefetch never faults.
        unsafe { prefetch_line(data.add(offset)) };
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")))]
    {
        let _ = (data, offset);
    }
}

/// Extend a match at `data[cand + start..]` vs `data[pos + start..]`,
/// capped at `limit`, using 64-bit word compares with a scalar tail.
/// Returns the total matched length (from `start`).
///
/// This is the innermost loop of every parse: a long PPMd trial walks tens of
/// thousands of candidates per position, so the word loads are unaligned raw
/// reads instead of slice indexing — the bounds checks on both sides cost more
/// than the compare itself, and the `try_into().unwrap()` pair on each
/// 8-byte slice reliably fails to fold away.
#[inline]
fn match_length(data: &[u8], cand: usize, pos: usize, start: usize, limit: usize) -> usize {
    // Callers already cap `limit` to both sides' remaining bytes; clamping
    // again here is one min per call and makes the loads below unconditionally
    // sound for every caller.
    let limit = limit
        .min(data.len().saturating_sub(cand))
        .min(data.len().saturating_sub(pos));
    let mut length = start;
    // SAFETY: the loop condition keeps `length + 8 <= limit`, and
    // `limit <= data.len() - {cand, pos}`, so `{cand, pos} + length + 8` never
    // passes the end of `data`.
    unsafe {
        let a = data.as_ptr().add(cand);
        let b = data.as_ptr().add(pos);
        while length + 8 <= limit {
            let word_a = u64::from_le(std::ptr::read_unaligned(a.add(length).cast::<u64>()));
            let word_b = u64::from_le(std::ptr::read_unaligned(b.add(length).cast::<u64>()));
            let diff = word_a ^ word_b;
            if diff != 0 {
                // Little-endian: the lowest differing byte is the first
                // mismatch, so its index is the trailing zero byte count.
                return length + (diff.trailing_zeros() as usize / 8);
            }
            length += 8;
        }
        while length < limit && *a.add(length) == *b.add(length) {
            length += 1;
        }
    }
    length
}

impl<'a> MatchFinder<'a> {
    pub fn new(
        data: &'a [u8],
        min_match: usize,
        max_match: usize,
        chain_len: usize,
        window: usize,
    ) -> Self {
        // The prev ring only needs to cover the LZ window: older slots are
        // safely aliased because the finder is rebuilt per chunk and every
        // chained candidate is strictly older than the current position.
        // Keeping the ring at window size keeps it hot in cache.
        //
        // The ring is capped at the input length so a huge declared
        // dictionary (RAR7 `-md` up to 126 GiB) can never allocate a
        // multi-GiB `prev` array (or overflow its i32 slots) — with
        // chunked compression the match finder only ever sees one
        // chunk + tail anyway.
        let prev_size = window.min(data.len()).next_power_of_two().max(1 << 17);
        MatchFinder {
            data,
            size: data.len(),
            head: vec![0; HASH_SIZE],
            prev: vec![0; prev_size],
            min_match,
            max_match,
            chain_len,
            window,
            hash_mask: HASH_SIZE - 1,
            prev_mask: prev_size - 1,
            base: 1,
        }
    }

    /// Read the 4 bytes at `pos` as a little-endian word.
    ///
    /// # Safety
    /// `pos + 4 <= data.len()`. Both callers (`insert`, `find_match`) return
    /// early while fewer than 4 bytes remain.
    #[inline]
    unsafe fn word_at(&self, pos: usize) -> u32 {
        // SAFETY: the caller guarantees four readable bytes at `pos`.
        u32::from_le(unsafe { std::ptr::read_unaligned(self.data.as_ptr().add(pos).cast::<u32>()) })
    }

    #[inline]
    fn hash4(&self, pos: usize) -> usize {
        // SAFETY: both callers only reach here with 4 bytes left.
        let h = unsafe { self.word_at(pos) };
        ((h.wrapping_mul(0x9E3779B1)) >> 14) as usize & self.hash_mask
    }

    /// Insert position into the hash chain without searching.
    pub fn insert(&mut self, pos: usize) {
        if pos + 3 >= self.size {
            return;
        }
        let h = self.hash4(pos);
        self.prev[pos & self.prev_mask] = self.head[h];
        self.head[h] = pos as i32 + self.base;
    }

    /// Find the best match at `pos`. Returns (distance, length) or (0, 0).
    pub fn find_match(&mut self, pos: usize) -> (usize, usize) {
        if pos + self.min_match > self.size {
            return (0, 0);
        }
        if pos + 3 >= self.size {
            return self.find_short(pos);
        }

        let h = self.hash4(pos);
        self.prev[pos & self.prev_mask] = self.head[h];
        self.head[h] = pos as i32 + self.base;

        let data = self.data;
        let mut best_len = self.min_match - 1;
        let mut best_dist = 0;
        let max_len = self.max_match.min(self.size - pos);
        let mut chain_count = self.chain_len;

        // The chain walk is the hottest loop in the crate — a PPMd trial
        // visits hundreds of candidates per position — so it indexes raw
        // bytes instead of slices.
        //
        // SAFETY: `pos + 4 <= size` is guaranteed above, and every candidate
        // satisfies `cand < pos`, hence `cand + best_len < pos + max_len <=
        // size`; the low two bytes are read through one 4-byte load because
        // `cand + 4 <= cand + best_len` is not guaranteed for a 2-byte
        // `min_match`. `prev` is addressed through its own power-of-two mask,
        // which keeps the index inside the ring.
        let bytes = data.as_ptr();
        let pos_word =
            unsafe { u32::from_le(std::ptr::read_unaligned(bytes.add(pos).cast::<u32>())) };
        let mut candidate = self.prev[pos & self.prev_mask];
        while candidate >= self.base && chain_count > 0 {
            let cand = (candidate - self.base) as usize;
            // A ring slot can alias a later position than `pos` once the ring is
            // smaller than the window; release builds wrapped that subtraction
            // into a distance past the window and broke out, while debug builds
            // panicked on it. Saturating keeps both on the same "too far" path.
            let dist = pos.saturating_sub(cand);
            if dist == 0 || dist > self.window {
                break;
            }

            // Load the next link before the compare: it is a dependent random
            // access into the ring, and issuing it first lets the load latency
            // overlap with the match extension below instead of stalling after
            // it. `prev[cand]` cannot change during this walk.
            let next = unsafe { *self.prev.get_unchecked(cand & self.prev_mask) };
            // Pull the next candidate's compare byte into cache while this
            // candidate is still being tested: the walk is a pointer chase
            // through a multi-MiB ring, so the load latency dominates and one
            // iteration of lookahead is the difference between stalling and
            // hiding it. `best_len` may still grow this iteration; a stale
            // (shorter) offset is fine for a prefetch hint.
            if next >= self.base {
                prefetch(bytes, (next - self.base) as usize + best_len.min(max_len));
            }
            let same_head = unsafe {
                let cand_word =
                    u32::from_le(std::ptr::read_unaligned(bytes.add(cand).cast::<u32>()));
                *bytes.add(cand + best_len) == *bytes.add(pos + best_len)
                    && (cand_word & 0xffff) == (pos_word & 0xffff)
            };
            if same_head {
                let limit = max_len.min(self.size - cand);
                let length = match_length(data, cand, pos, 0, limit);
                if length > best_len || (length == best_len && dist < best_dist) {
                    best_len = length;
                    best_dist = dist;
                    if best_len >= max_len {
                        break;
                    }
                }
            }

            candidate = next;
            chain_count -= 1;
        }

        if best_len >= self.min_match {
            (best_dist, best_len)
        } else {
            (0, 0)
        }
    }

    fn find_short(&self, pos: usize) -> (usize, usize) {
        let data = self.data;
        let mut best_len = self.min_match - 1;
        let mut best_dist = 0;
        let max_len = self.max_match.min(self.size - pos);
        let max_dist = (pos + 1).min(self.window + 1).min(256);

        for dist in 1..max_dist {
            let cand = pos - dist;
            let limit = max_len.min(self.size - cand);
            let length = match_length(data, cand, pos, 0, limit);
            if length > best_len {
                best_len = length;
                best_dist = dist;
                if best_len >= max_len {
                    break;
                }
            }
        }

        if best_len >= self.min_match {
            (best_dist, best_len)
        } else {
            (0, 0)
        }
    }

    /// Find the best match, preferring cached distances.
    pub fn find_match_cached(
        &mut self,
        pos: usize,
        dist_cache: &[u32; DIST_CACHE_SIZE],
    ) -> (usize, usize) {
        if pos + self.min_match > self.size {
            return (0, 0);
        }

        let data = self.data;
        let max_len = self.max_match.min(self.size - pos);

        // Check cached distances
        let mut best_cache_dist = 0usize;
        let mut best_cache_len = 0usize;
        for &cached_dist in dist_cache {
            let cd = cached_dist as usize;
            if cd == 0 || cd > pos {
                continue;
            }
            let cand = pos - cd;
            // 3-byte prefilter before the O(len) comparison — the cache
            // rarely matches on non-repetitive data, so skipping the full
            // comparison avoids most of the work on random/unique input.
            // Bounds-check BOTH sides before the 3-byte prefilter: `pos` can
            // be within 2 bytes of the end (min_match = 2 passes the entry
            // guard), and reading `data[pos + 2]` there is out of bounds.
            // The tail (fewer than 3 bytes left) cannot form a cached 3-byte
            // match anyway; `find_match` handles the remaining bytes safely.
            if cand + 2 >= self.size || self.size - pos < 3 || data[cand] != data[pos] {
                continue;
            }
            if data[cand + 1] != data[pos + 1] || data[cand + 2] != data[pos + 2] {
                continue;
            }
            let limit = max_len.min(self.size - cand);
            let length = match_length(data, cand, pos, 3, limit);
            if length > best_cache_len && length >= self.min_match {
                best_cache_len = length;
                best_cache_dist = cd;
            }
        }

        let (normal_dist, normal_len) = self.find_match(pos);

        if best_cache_len > 0 && best_cache_len >= normal_len {
            (best_cache_dist, best_cache_len)
        } else {
            (normal_dist, normal_len)
        }
    }

    /// Rebuild a finder over fresh `data` reusing preallocated `head`/`prev`
    /// arrays (the two multi-MiB allocations of [`MatchFinder::new`]). The
    /// caller hands back the arrays via [`MatchFinder::into_parts`] and
    /// caches them across parses.
    ///
    /// The arrays keep their contents; the position epoch advances instead.
    /// Clearing is what stale entries used to need: `head` maps a hash to a
    /// position, and a position from an earlier parse looks like a real
    /// candidate whose distance can still fall inside the window, so the chain
    /// walk's distance check does not reject it. Every stored position now
    /// carries `base`, so a slot from an earlier epoch reads as less than
    /// `base` and the walk stops on it. That turns two multi-MiB `fill`s into a
    /// counter bump — measured at 18.3 ns/B on a 13.9 MB kernel image, 19% of
    /// the run. A full clear only happens when the base would overflow `i32`,
    /// which takes thousands of reuses.
    ///
    /// `base` must be handed back through [`MatchFinder::into_parts`] with the
    /// arrays.
    #[allow(clippy::too_many_arguments)]
    #[cfg(feature = "parallel")]
    pub fn reuse(
        data: &'a [u8],
        min_match: usize,
        max_match: usize,
        chain_len: usize,
        window: usize,
        mut head: Vec<i32>,
        mut prev: Vec<i32>,
        base: i32,
    ) -> Self {
        let prev_size = window.min(data.len()).next_power_of_two().max(1 << 17);
        let step = data.len() as i64 + 1;
        let (head, prev, base) = if i64::from(base) + step > i64::from(i32::MAX) {
            (vec![0; HASH_SIZE], vec![0; prev_size], 1)
        } else {
            head.resize(HASH_SIZE, 0);
            prev.resize(prev_size, 0);
            (head, prev, base + step as i32)
        };
        MatchFinder {
            data,
            size: data.len(),
            head,
            prev,
            min_match,
            max_match,
            chain_len,
            window,
            hash_mask: HASH_SIZE - 1,
            prev_mask: prev_size - 1,
            base,
        }
    }

    /// Hand back the `head`/`prev` arrays and the position epoch for caching
    /// across parses.
    #[cfg(feature = "parallel")]
    pub fn into_parts(self) -> (Vec<i32>, Vec<i32>, i32) {
        (self.head, self.prev, self.base)
    }

    /// Insert `pos` and report the candidates there the way
    /// `RowIndex::collect` does: one `(length, distance)` run per chain link
    /// that beats the best length so far, nearest first, at most `depth` links
    /// compared.
    ///
    /// [`find_match`](Self::find_match) only ever hands back the single best
    /// match, which is enough for the greedy tiers but not for a walk that
    /// trades a shorter near match against a longer far one. This is that same
    /// chain walk with the frontier kept, and it is what lets a per-slice
    /// chain stand in for the member-wide row index.
    #[cfg(feature = "parallel")]
    pub fn collect_candidates(
        &mut self,
        pos: usize,
        max_distance: usize,
        max_length: usize,
        depth: usize,
        out: &mut Vec<(u32, u32)>,
    ) {
        out.clear();
        if pos + 3 >= self.size {
            return;
        }
        let h = self.hash4(pos);
        let mut candidate = self.head[h];
        self.prev[pos & self.prev_mask] = candidate;
        self.head[h] = pos as i32 + self.base;

        let data = self.data;
        let limit = max_length.min(self.size - pos);
        let reach = max_distance.min(self.window);
        let mut best_length = 0usize;
        let mut steps = depth;
        while candidate >= self.base && steps > 0 {
            let cand = (candidate - self.base) as usize;
            let distance = pos.saturating_sub(cand);
            if distance == 0 || distance > reach {
                break;
            }
            candidate = self.prev[cand & self.prev_mask];
            steps -= 1;
            if best_length == 0 || data[cand + best_length] == data[pos + best_length] {
                let length = match_length(data, cand, pos, 0, limit);
                if length >= 4 && length > best_length {
                    out.push((length as u32, distance as u32));
                    best_length = length;
                    if length == limit {
                        break;
                    }
                }
            }
        }
    }
}

/// Sentinel for "no position" in `head`/`son` links.
const NO_LINK: u32 = u32::MAX;

/// Reads a truncated link back as a position, given the newest position
/// (always the one being searched for).
///
/// The final subtraction is wrapping: [`TreeMatchFinder::rebase`] drops
/// out-of-window links by letting them wrap to huge values, and a wrapped
/// link must resolve to a huge position (past every real floor) so the
/// descent's `current >= floor` guard ends it — never a subtraction
/// underflow.
///
/// `newest` must be expressible as a `u32`, because the tree stores positions
/// in `u32` links (`head`/`son`, offset by one so a zeroed table reads empty)
/// and every insertion truncates with `pos as u32 + 1`. The bound is asserted
/// rather than enforced: a buffer position past `u32::MAX` would make the
/// stored links ambiguous, and the failure would be a silently wrong match
/// rather than anything a later check could catch.
fn resolve(newest: usize, link: u32) -> usize {
    debug_assert!(
        newest <= u32::MAX as usize,
        "match-finder position does not fit a u32 link: {newest}"
    );
    if link == NO_LINK {
        return usize::MAX;
    }
    newest.wrapping_sub((newest as u32).wrapping_sub(link) as usize)
}

/// One finder query: the buffer being searched, the position to insert (the
/// descent searches and inserts in one walk) and the three limits that bound
/// it. `out` collects `(length, distance)` pairs with both strictly
/// increasing.
///
/// The tree's `matches` / `matches_seeded` / `descent` and the chain form all
/// walk this same tuple; bundling it stops every call site from spelling six
/// positional arguments and keeps the seeded and unseeded forms visibly the
/// same query.
pub(crate) struct MatchQuery<'a> {
    /// The whole searchable buffer; `pos + len_limit` must be readable.
    pub input: &'a [u8],
    /// The position being inserted and searched from.
    pub pos: usize,
    /// How far a match may be compared.
    pub len_limit: usize,
    /// Largest distance the decoder window can reach.
    pub max_distance: usize,
    /// Bound on the nodes visited (the tree's budget, the chain's length).
    pub cut: usize,
    /// Collected `(length, distance)` pairs, nearest distance per length.
    pub out: &'a mut Vec<(u32, u32)>,
}

/// A descent suspended between two nodes: every local [`TreeMatchFinder::step`]
/// carries from one node to the next.
///
/// The serial form ([`TreeMatchFinder::matches`]) drives this straight through
/// in a loop; a caller may instead hold several of them and advance them round
/// robin, which would be the only way to overlap the tree's dependent DRAM
/// loads (each step waits on the child pair it just loaded). Measured 2026-12-05
/// (`walk_cost_interleaved`): there is nothing to win, because the steps are not
/// latency-bound — see the "逐节点调度器" bullet in `docs/PITFALLS.md`'s
/// 压缩内核 section. Interleaving would also
/// only be byte-identical for descents whose four-byte hashes differ: same-hash
/// positions share one tree and must stay ordered.
pub(crate) struct Descent {
    pos: usize,
    len_limit: usize,
    max_distance: usize,
    /// Comparable bytes at `pos`; the walk never reports past it.
    bound: usize,
    /// Nodes still allowed; a spent budget seals the attachment points.
    budget: usize,
    /// Newest node already compared, so a reused or wrapped link ends the walk.
    floor: usize,
    current: usize,
    ptr0: usize,
    ptr1: usize,
    len0: usize,
    len1: usize,
    longest: usize,
    seed: Option<(u32, u32)>,
    done: bool,
}

/// The position and the three limits a descent walks, without the buffers.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub pos: usize,
    pub len_limit: usize,
    pub max_distance: usize,
    pub cut: usize,
}

/// A binary-tree match finder, after LZMA's BT4 (ported from the `rars`
/// project `codec/match_finder.rs`, Apache-2.0).
///
/// Positions sharing a hash of their first four bytes form a binary search
/// tree ordered by the bytes at them, newest position at the root. One
/// descent finds every improving match and re-hangs the tree under the new
/// position, and each node on the way down narrows a proven-prefix bound,
/// so the descent never re-reads bytes it has already matched. That is
/// what a deep chain walk cannot avoid, and why the tree serves the
/// optimal parse, which searches at every position anyway. The price is
/// that inserting *is* a descent, so history cannot be seeded cheaply, and
/// the tree costs eight bytes per byte of window against the chain's four.
/// How long a candidate may be before the descent stops looking, from
/// `RAR_RS_STOP` (WinRAR's rule is "longer than eleven bytes"; `0` or absent
/// disables it). Cached on first use, like the other knobs.
fn stop_from_env() -> usize {
    static STOP: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *STOP.get_or_init(|| {
        crate::tuning::var("RAR_RS_STOP")
            .ok()
            .and_then(|value| value.trim().parse().ok())
            .filter(|stop: &usize| *stop >= 4)
            .unwrap_or(usize::MAX)
    })
}

/// Bucket table of [`TreeMatchFinder`].
///
/// The bucket count is fixed by the dictionary (at least 2^23 slots, 32 MiB),
/// which is the right shape for the working set of a normal member but far too
/// much to allocate and release once per tiny member: the `mmap`/`munmap`
/// churn dominates encoding a directory of small files and serializes threads
/// on TLB shootdowns. Small frames only ever touch as many buckets as they have
/// positions, so they keep the same bucket indices in a sparse map instead;
/// lookups see the identical bucket (0 = empty), so the parsed bytes stay
/// byte-identical.
#[derive(Debug, PartialEq, Eq)]
enum HeadTable {
    Dense(Vec<u32>),
    Sparse(HashMap<u32, u32>),
}

impl HeadTable {
    fn new(bits: u32, sparse: bool) -> Self {
        if sparse {
            Self::Sparse(HashMap::new())
        } else {
            Self::Dense(vec![0; 1 << bits])
        }
    }

    #[inline]
    fn get(&self, hash: usize) -> u32 {
        match self {
            Self::Dense(head) => head[hash],
            Self::Sparse(head) => head.get(&(hash as u32)).copied().unwrap_or(0),
        }
    }

    #[inline]
    fn set(&mut self, hash: usize, value: u32) {
        match self {
            Self::Dense(head) => head[hash] = value,
            Self::Sparse(head) => {
                head.insert(hash as u32, value);
            }
        }
    }

    fn clear(&mut self) {
        match self {
            Self::Dense(head) => head.fill(0),
            Self::Sparse(head) => head.clear(),
        }
    }
}

pub struct TreeMatchFinder {
    head: HeadTable,
    /// Two links per window slot: the child whose bytes compare lesser
    /// first, then the greater-or-equal one, in LZMA's layout.
    son: Vec<u32>,
    mask: usize,
    /// How far the mixed four-byte key is shifted to index `head`. Sized so
    /// that a bucket holds the positions sharing four bytes with roughly one
    /// window slot: wider buckets grow every tree deeper and cost a step
    /// each, while a table larger than the window working set costs a cache
    /// miss on the same load.
    head_shift: u32,
    /// Stop the descent once a candidate is at least this long, sealing
    /// the attachment points exactly as a spent budget does. WinRAR ends its
    /// walk on a match longer than eleven bytes; this knob tests what that
    /// rule buys and costs here.
    stop: usize,
    /// Set once [`Self::rebase`] has slid the frame. From then on a tree link
    /// can name a position whose bytes changed with the slide, so the collector
    /// must re-verify descent reports against the input. A member that fits the
    /// window never slides, so its reports are exact and the verify is skipped.
    frame_slid: bool,
}

impl TreeMatchFinder {
    /// Bucket-count bounds. The official matcher sizes its head from the
    /// dictionary (`min(dict, 8 MiB)` entries); scaling with the window is
    /// the same idea, because what a bucket holds is *positions that share
    /// four bytes*, not positions in general.
    const HASH_BITS_MIN: u32 = 23;
    const HASH_BITS_MAX: u32 = 24;
    const MIN_MATCH: usize = 4;
    /// Frames up to this size use the sparse head table.
    const SPARSE_HEAD_MAX_WINDOW: usize = 1 << 18;

    /// Builds a finder that remembers the last `window` positions, at
    /// eight bytes of links per byte of window.
    pub fn new(window: usize) -> Self {
        let window = window.max(1).next_power_of_two();
        let bits = Self::head_bits_for(window);
        Self {
            // Zero is the empty marker here (a bucket holds `pos + 1`), so
            // the dense table is an untouched zeroed allocation: it is sized
            // from the window the finder will eventually span, and only the
            // buckets a member actually hashes ever fault in.
            head: HeadTable::new(bits, window <= Self::SPARSE_HEAD_MAX_WINDOW),
            // Zero rather than the sentinel: a slot is always written
            // during its position's own insertion before any link can lead
            // to it, and untouched zeroes let the allocator defer the
            // pages.
            son: vec![0; window * 2],
            mask: window - 1,
            head_shift: 32 - bits,
            stop: stop_from_env(),
            frame_slid: false,
        }
    }

    /// Whether the descent's reports are exact against the current input: true
    /// until a frame slide (`rebase`) can leave links naming changed bytes.
    pub(crate) fn links_are_exact(&self) -> bool {
        !self.frame_slid
    }

    /// One bucket per window position, clamped (see `HASH_BITS_MIN`).
    fn head_bits_for(window: usize) -> u32 {
        window
            .trailing_zeros()
            .clamp(Self::HASH_BITS_MIN, Self::HASH_BITS_MAX)
    }

    /// Grow the window in place, keeping every existing link (positions
    /// below the old mask map identically under a larger one: slot
    /// `(pos & old_mask) << 1` equals `(pos & new_mask) << 1` for every
    /// live position, so the old links are copied verbatim). Grows the
    /// `son` array when the window grew; shrinking keeps the larger
    /// allocation (the mask bounds the reachable window either way). Used
    /// by the persistent-finder path, where the finder spans chunks of one
    /// member instead of being rebuilt (and the tail re-seeded) each chunk.
    pub fn grow_to(&mut self, window: usize) {
        let window = window.max(1).next_power_of_two();
        if window * 2 > self.son.len() {
            // Copy, never wipe: the head table persists across chunks and
            // points at positions whose subtree links live in this array.
            // Replacing it with fresh zeros turned every unwritten slot
            // into a link to position 0 (0 is a valid position, only
            // `NO_LINK` marks empty), and the next descent followed those
            // zeros to the member head — a corrupt match. This was the
            // multi-chunk DLL corruption (bogus matches copying the MZ
            // header over real code).
            let old = std::mem::take(&mut self.son);
            let mut grown = vec![0; window * 2];
            grown[..old.len()].copy_from_slice(&old);
            self.son = grown;
        }
        self.mask = window - 1;
        // A wider window earns a wider head, but the stored roots were mixed
        // into buckets of the old width: resizing would leave every slot
        // disagreeing with the key that now points at it, so the table is
        // emptied instead and rebuilt by the positions that insert from here
        // on. Stale `son` links stay unreachable because no head reaches
        // them. Only growth applies: the caller creates the finder at the
        // window it will grow to, and a frame that starts narrower keeps the
        // wider table rather than throwing its tree away.
        let bits = Self::head_bits_for(window);
        if bits > 32 - self.head_shift {
            self.head = HeadTable::new(bits, window <= Self::SPARSE_HEAD_MAX_WINDOW);
            self.head_shift = 32 - bits;
        }
    }

    /// The head entry for `hash`, as a link (`NO_LINK` for an empty bucket).
    /// Positions are stored offset by one so that a zeroed table reads empty.
    #[inline]
    fn head_link(&self, hash: usize) -> u32 {
        match self.head.get(hash) {
            0 => NO_LINK,
            link => link - 1,
        }
    }

    /// Clear the head table, keeping the `son` array (a slot is always
    /// written during its own position's insertion before any link can
    /// lead to it, so stale links are unreachable once the head is empty).
    /// Used when a reused finder starts a fresh frame (multi-threaded
    /// worker slices) instead of rebasing a continued one.
    pub fn clear_head(&mut self) {
        self.head.clear();
    }

    /// Shift every stored link back by `sub`, dropping positions below it:
    /// a link whose value underflows wraps to a huge value, which `resolve`
    /// turns into a self-terminating descent (the `current >= floor` guard)
    /// — so dropped entries cost nothing and can never resolve to a live
    /// in-window position. Used when the persistent finder's frame slides.
    ///
    /// Links are *migrated*, not just value-shifted: the son array is
    /// indexed by `(pos & mask) << 1`, so a link belonging to old position
    /// `p` must move from slot `(p & mask) << 1` to slot
    /// `((p - sub) & mask) << 1` when the frame slides by `sub`. Shifting
    /// the values in place left them at the wrong slots, and the slots the
    /// new frame read were either stale or zero — and zero is a valid link
    /// to position 0, so the descent could jump to the member head and
    /// report a corrupt match (the multi-chunk DLL corruption).
    pub fn rebase(&mut self, sub: usize) {
        if sub == 0 {
            return;
        }
        self.frame_slid = true;
        let sub = sub as u32;
        // The head table's values are positions too: shift them, dropping
        // the ones that slid out of the frame (underflow wraps to a huge
        // value, which `resolve` self-terminates — safe, but the slot
        // stays; the parse overwrites it on the next insertion of that
        // hash).
        let shift = |slot: &mut u32| {
            if *slot != 0 {
                *slot = slot.wrapping_sub(sub);
            }
        };
        match &mut self.head {
            HeadTable::Dense(head) => head.iter_mut().for_each(shift),
            HeadTable::Sparse(head) => head.values_mut().for_each(shift),
        }
        // The son array is indexed by `(pos & mask) << 1`, so a link that
        // belonged to old position `p` must move to the slot of `p - sub`.
        // Shifting the values in place left them at the wrong slots, and
        // the slots the new frame read were either stale or zero — and
        // zero is a valid link to position 0, so the descent could jump to
        // the member head and report a corrupt match (the multi-chunk DLL
        // corruption). Only links whose position *and* value both survive
        // the slide are migrated; the rest are dropped.
        let mut remapped = vec![NO_LINK; self.son.len()];
        for (i, &slot) in self.son.iter().enumerate() {
            let pos = i >> 1;
            if slot != NO_LINK && pos >= sub as usize && slot >= sub {
                let new_pos = (pos - sub as usize) & self.mask;
                let side = i & 1;
                remapped[(new_pos << 1) | side] = slot - sub;
            }
        }
        self.son = remapped;
    }

    /// Warm both children of the node a walk just loaded: their pair slots
    /// (the next step's first load) and their input byte at the proven
    /// prefix (the next step's second load). Absolute hops that do not point
    /// inside the window are skipped — they are either the sentinel or a
    /// stale link the descent's own guard consumes without reading.
    #[inline]
    fn prefetch_children(&self, input: &[u8], pos: usize, len: usize, less: u32, greater: u32) {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
        {
            let son = self.son.as_ptr();
            let bytes = input.as_ptr();
            for child in [less, greater] {
                if child == NO_LINK {
                    continue;
                }
                let current = resolve(pos, child);
                if current >= pos || pos - current > self.mask {
                    continue;
                }
                let pair = (current & self.mask) << 1;
                // SAFETY: `pair + 1 < son.len()` because `pair` masks the
                // index into the ring and the array holds two slots per
                // ring position. `current + len < input.len()` because
                // `current < pos` and the descent's own `bound` keeps
                // `pos + len` inside the slice. A prefetch never faults and
                // never dereferences, so the only requirement is a
                // computable address inside one allocation.
                unsafe {
                    prefetch_line(son.add(pair).cast());
                    prefetch_line(bytes.add(current + len));
                }
            }
        }
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")))]
        {
            let _ = (input, pos, len, less, greater);
        }
    }

    #[inline]
    fn hash4(&self, input: &[u8], pos: usize) -> usize {
        let value =
            u32::from_le_bytes([input[pos], input[pos + 1], input[pos + 2], input[pos + 3]]);
        (value.wrapping_mul(0x9E37_79B1) >> self.head_shift) as usize
    }

    /// Finds the matches at `pos` and inserts `pos`, in one descent.
    ///
    /// Pushes `(length, distance)` pairs onto `out` with both strictly
    /// increasing, so each pair is the nearest distance found that reaches
    /// its length; nothing shorter than four bytes or further than
    /// `max_distance` is reported. Comparing stops at `len_limit`, which
    /// must leave `pos + len_limit` readable; a pair whose length equals it
    /// may really extend further, which the caller measures if it cares. A
    /// node that matches the whole limit gives its place to the new
    /// position, since the two are interchangeable prefixes and the new one
    /// is nearer everything to come. `cut` bounds the nodes visited.
    pub fn matches(&mut self, q: MatchQuery<'_>) {
        let MatchQuery {
            input,
            pos,
            len_limit,
            max_distance,
            cut,
            out,
        } = q;
        let Some(mut descent) = self.start(input, pos, len_limit, max_distance, cut) else {
            return;
        };
        while !self.step(&mut descent, input, out) {}
    }

    /// Resolves `pos`'s bucket head, links `pos` in as the new head, and
    /// returns the descent suspended before its first node — the serial
    /// [`Self::matches`] runs it straight through, a scheduler holds several of
    /// them. `None` when `pos` is too near the end of `input` to hash four
    /// bytes.
    pub(crate) fn start(
        &mut self,
        input: &[u8],
        pos: usize,
        len_limit: usize,
        max_distance: usize,
        cut: usize,
    ) -> Option<Descent> {
        if pos + Self::MIN_MATCH > input.len() {
            return None;
        }
        let hash = self.hash4(input, pos);
        let current = resolve(pos, self.head_link(hash));
        self.head.set(hash, pos as u32 + 1);
        Some(self.begin(
            input,
            Limits {
                pos,
                len_limit,
                max_distance,
                cut,
            },
            current,
            None,
        ))
    }

    /// Like [`Self::matches`], but the first step's loads are supplied
    /// instead of read here: `current` is the head-resolved descendant and
    /// `son_less`/`son_greater` are the two links in that node's pair of
    /// child slots. The caller computed them with [`Self::seed_for`] at a
    /// point where they are guaranteed settled (every position before `pos`
    /// has already inserted), so the descent is byte-identical to the
    /// serial form — this is the software-pipelined first step (see the
    /// batch-descent issue).
    pub(crate) fn matches_seeded(
        &mut self,
        q: MatchQuery<'_>,
        current: usize,
        son_less: u32,
        son_greater: u32,
    ) {
        let MatchQuery {
            input,
            pos,
            len_limit,
            max_distance,
            cut,
            out,
        } = q;
        if pos + Self::MIN_MATCH > input.len() {
            return;
        }
        let hash = self.hash4(input, pos);
        self.head.set(hash, pos as u32 + 1);
        let mut descent = self.begin(
            input,
            Limits {
                pos,
                len_limit,
                max_distance,
                cut,
            },
            current,
            Some((son_less, son_greater)),
        );
        while !self.step(&mut descent, input, out) {}
    }

    /// The values [`Self::matches_seeded`] needs for `pos`, read up to one
    /// position early: the head-resolved descendant and its pair of child
    /// links. Must only be called for a position that genuinely descends
    /// (the collector's gate); the pair computation is guarded by the same
    /// floor/window check the descent starts with, so a head sentinel or a
    /// wrapped link yields placeholder links that the guard then consumes.
    pub(crate) fn seed_for(&self, input: &[u8], pos: usize) -> (usize, u32, u32) {
        let hash = self.hash4(input, pos);
        let current = resolve(pos, self.head_link(hash));
        if current >= pos || pos - current > self.mask {
            return (current, NO_LINK, NO_LINK);
        }
        let pair = (current & self.mask) << 1;
        (current, self.son[pair], self.son[pair + 1])
    }

    /// Warm the head slot for `pos` (address known ahead of time) so the
    /// early [`Self::seed_for`] read hits. No-op off x86-64 and AArch64; a
    /// prefetch is also harmless on this position's own future insert (the line
    /// comes back into L1 either way).
    pub(crate) fn prefetch_head_for(&self, input: &[u8], pos: usize) {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
        {
            if let HeadTable::Dense(head) = &self.head {
                let hash = self.hash4(input, pos);
                // SAFETY: the pointer is `head`'s base offset by `hash`.
                // `hash4` shifts the product right by `head_shift`, so
                // `hash < 1 << (32 - head_shift) == head.len()` and the address
                // stays inside the allocation. A prefetch only warms the cache
                // — it never faults and never dereferences — so a stale `head`
                // entry is harmless. The caller's `pos + 3 < input.len()` guard
                // is what makes `hash4`'s own 4-byte read sound; that is a
                // separate bound from the one this pointer needs.
                unsafe { prefetch_line(head.as_ptr().add(hash).cast()) };
            }
        }
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")))]
        {
            let _ = (input, pos);
        }
    }

    /// Second pipeline stage: read the head slot for `pos` (warmed sixteen
    /// positions ago by [`Self::prefetch_head_for`]) and warm the node's child
    /// pair plus the input byte its first compare needs. On its own this read
    /// would be the miss; after the first stage it is a hit, and the two loads
    /// it points at are the ones that actually stall. No-op off x86-64 and
    /// AArch64.
    pub(crate) fn prefetch_node_for(&self, input: &[u8], pos: usize) {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64"))]
        {
            if pos + Self::MIN_MATCH > input.len() {
                return;
            }
            let hash = self.hash4(input, pos);
            let current = resolve(pos, self.head_link(hash));
            if current == usize::MAX || current >= pos || pos - current > self.mask {
                return;
            }
            let pair = (current & self.mask) << 1;
            let son = self.son.as_ptr();
            let bytes = input.as_ptr();
            // SAFETY: `pair` and `pair + 1` are inside `son` (same bound
            // `prefetch_children` relies on), and `current + MIN_MATCH` is
            // inside `input` because `current < pos` and
            // `pos + MIN_MATCH <= input.len()`. A prefetch never faults.
            unsafe {
                prefetch_line(son.add(pair).cast());
                prefetch_line(bytes.add(current));
            }
        }
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")))]
        {
            let _ = (input, pos);
        }
    }

    /// The shared descent of [`Self::matches`] and [`Self::matches_seeded`].
    /// `pos` is both the position being inserted (its byte stream is
    /// compared against candidates, its ring slots are the attachment
    /// points) and the query wavefront whose distance bounds which
    /// candidates count as matches and whether a candidate is still inside
    /// the window. `seed=Some(...)` supplies the first iteration's child
    /// links (so the step carries no load); afterwards, and for `None`,
    /// both child links of the current node are loaded at the top of each
    /// iteration. The two links live in one 8-byte pair so loading both is
    /// a single line, and moving the load ahead of the byte compare is
    /// equivalent: within one descent every node the walk compares is
    /// written only after it is read (attachment points and the current
    /// node never alias inside a window-sized walk), so no write sits
    /// between the load and its uses.
    /// The shared descent of [`Self::matches`] and [`Self::matches_seeded`],
    /// set up but not run: [`Self::step`] advances it one node at a time.
    ///
    /// `seed=Some(...)` supplies the first step's child links (so that step
    /// carries no load); afterwards, and for `None`, both child links of the
    /// current node are loaded at the top of each step. The two links live in
    /// one 8-byte pair so loading both is a single line, and moving the load
    /// ahead of the byte compare is equivalent: within one descent every node
    /// the walk compares is written only after it is read (attachment points
    /// and the current node never alias inside a window-sized walk), so no
    /// write sits between the load and its uses.
    // `inline(always)` on both halves is load-bearing: the suspended state is a
    // plain struct, and when LLVM cannot inline `step` it spills every field to
    // the stack on each of the ~5.5 steps per position — measured 3–4% slower
    // collect phase. Inlined, the state stays in registers and the split costs
    // nothing.
    #[inline(always)]
    fn begin(
        &mut self,
        input: &[u8],
        limits: Limits,
        current: usize,
        seed: Option<(u32, u32)>,
    ) -> Descent {
        let Limits {
            pos,
            len_limit,
            max_distance,
            cut,
        } = limits;
        // Bytes past the end of `input` cannot be compared, so a position near
        // the end inserts with a truncated prefix. Such a node must never adopt
        // a subtree: adoption claims the node's whole comparable prefix
        // matched, and a truncated prefix proves nothing about the bytes beyond
        // it, which would leave the tree unordered and make later walks
        // overstate their lengths. `bound` is what can actually be compared at
        // `pos`; the budget-limited descent below stays exact without it only
        // because callers pass a limit within the input. It does not: the
        // collector passes `avail.min(verify_cap())`, i.e. the frame's last
        // bytes get a truncated limit.
        Descent {
            pos,
            len_limit,
            max_distance,
            bound: len_limit.min(input.len() - pos),
            budget: cut,
            floor: pos,
            current,
            // The two attachment points still waiting for a subtree, starting
            // as the new position's own child slots. Each step down hangs the
            // node just compared on one of them and moves that side into the
            // node's matching child slot.
            ptr0: ((pos & self.mask) << 1) + 1,
            ptr1: (pos & self.mask) << 1,
            // How much of the prefix is proven to match on each side of the
            // descent. Everything below a node compares the same way the node
            // did up to its recorded length, so bytes before the smaller of the
            // two never need reading again.
            len0: 0,
            len1: 0,
            longest: Self::MIN_MATCH - 1,
            seed,
            done: pos + Self::MIN_MATCH > input.len(),
        }
    }

    /// Advances a suspended descent by one node, appending any improving
    /// `(length, distance)` pair to `out`; `true` once the walk has ended.
    ///
    /// The early exits of the serial walk become `done` here: sealing the two
    /// attachment points, adopting a node's children, or running into the end
    /// of the input all end the walk after writing `son` exactly where the
    /// serial form writes it, so a descent driven one step at a time through
    /// [`Self::matches`] is the same descent.
    #[inline(always)]
    fn step(&mut self, d: &mut Descent, input: &[u8], out: &mut Vec<(u32, u32)>) -> bool {
        debug_assert!(!d.done, "stepping a finished descent");
        let pos = d.pos;
        // A candidate that does not step back is a reused slot or the
        // sentinel; one further back than the window has fallen out of it.
        // Either ends the descent, sealing both attachment points so no stale
        // link survives below them. A spent budget ends it the same way,
        // dropping whatever subtree the budget could not reach.
        if d.current >= d.floor || pos - d.current > self.mask || d.budget == 0 {
            self.son[d.ptr0] = NO_LINK;
            self.son[d.ptr1] = NO_LINK;
            d.done = true;
            return true;
        }
        d.budget -= 1;
        profile::count(profile::STEPS, 1);
        d.floor = d.current;
        let current = d.current;
        let pair = (current & self.mask) << 1;
        let (child_less, child_greater) = match d.seed.take() {
            Some((less, greater)) => (less, greater),
            None => (self.son[pair], self.son[pair + 1]),
        };
        // Both child links were just read, so the next node's address is
        // known *before* the compare that picks which child the walk
        // takes. Warming both sides turns the step's two serial misses
        // (pair load, then the input byte of the node it points at) into
        // one: whichever child the compare chooses, its pair and its
        // input byte are already in flight.
        self.prefetch_children(input, pos, d.len0.min(d.len1), child_less, child_greater);
        let mut len = d.len0.min(d.len1);
        if input[current + len] == input[pos + len] {
            len += 1;
            // Compare in 8-byte words: the candidate byte range is a
            // random access (the tree walks scattered history), so a
            // word compare fetches the same cache lines but with a
            // fraction of the loop iterations; the trailing_zeros
            // finds the exact divergence inside the word.
            while len + 8 <= d.bound {
                let a =
                    u64::from_le_bytes(input[current + len..current + len + 8].try_into().unwrap());
                let b = u64::from_le_bytes(input[pos + len..pos + len + 8].try_into().unwrap());
                if a != b {
                    len += ((a ^ b).trailing_zeros() / 8) as usize;
                    break;
                }
                len += 8;
            }
            while len < d.bound && input[current + len] == input[pos + len] {
                len += 1;
            }
            if len > d.longest {
                if pos - current <= d.max_distance {
                    out.push((len as u32, (pos - current) as u32));
                }
                d.longest = len;
                if len == d.len_limit {
                    // The node's whole comparable prefix is the new
                    // position's prefix, so the new position adopts its
                    // children and the node drops out as the farther of
                    // two interchangeable candidates.
                    self.son[d.ptr1] = child_less;
                    self.son[d.ptr0] = child_greater;
                    d.done = true;
                    return true;
                }
            }
            if len >= d.bound {
                // The comparison ran into the end of the input, so this
                // subtree's order relative to `pos` is unknown: seal the
                // attachment points instead of guessing a side.
                self.son[d.ptr0] = NO_LINK;
                self.son[d.ptr1] = NO_LINK;
                d.done = true;
                return true;
            }
            if d.longest >= self.stop {
                // A candidate this long is good enough: whatever the rest
                // of the walk would find is at most a few bytes longer,
                // and the parse has cheaper ways to spend a byte. Seal the
                // attachment points so the tree stays ordered.
                self.son[d.ptr0] = NO_LINK;
                self.son[d.ptr1] = NO_LINK;
                d.done = true;
                return true;
            }
        }
        if input[current + len] < input[pos + len] {
            self.son[d.ptr1] = current as u32;
            d.ptr1 = pair + 1;
            d.len1 = len;
            d.current = resolve(pos, child_greater);
        } else {
            self.son[d.ptr0] = current as u32;
            d.ptr0 = pair;
            d.len0 = len;
            d.current = resolve(pos, child_less);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Micro-benchmark: walks every position of a real file with a few step
    /// budgets, so the cost of a step (the slope) separates from the cost of
    /// a position (the intercept). The collector's time is the sum of those
    /// two, and which one dominates decides what to optimise.
    ///
    /// ```text
    /// WALKBENCH_FILE=/path/to/file RAR_RS_PROFILE=1 \
    ///   cargo test --release -p rar-rs --features parallel --lib walk_cost \
    ///   -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "micro-benchmark: needs WALKBENCH_FILE and a release build"]
    fn walk_cost_breakdown() {
        let Ok(path) = crate::tuning::var("WALKBENCH_FILE") else {
            return;
        };
        let data = std::fs::read(&path).expect("read WALKBENCH_FILE");
        let window = 32 * 1024 * 1024usize;
        let limit = 64usize;
        let positions = data.len().saturating_sub(limit + 1);
        println!("walkbench {path} {} B, {positions} positions", data.len());
        for cut in [4usize, 16, 48, 96, 192] {
            let mut finder = TreeMatchFinder::new(window);
            let mut out: Vec<(u32, u32)> = Vec::new();
            let before = crate::codec::lzss_huff::profile::snapshot();
            let started = std::time::Instant::now();
            let mut pos = 0usize;
            while pos + limit < data.len() {
                finder.matches(MatchQuery {
                    input: &data,
                    pos,
                    len_limit: limit,
                    max_distance: pos.min(window),
                    cut,
                    out: &mut out,
                });
                out.clear();
                pos += 1;
            }
            let elapsed = started.elapsed().as_secs_f64();
            let after = crate::codec::lzss_huff::profile::snapshot();
            let steps = (after[crate::codec::lzss_huff::profile::STEPS]
                - before[crate::codec::lzss_huff::profile::STEPS]) as f64;
            println!(
                "cut {cut:4}: {:8.1} ms  {:6.1} ns/pos  steps/pos {:5.2}  {:5.1} ns/step",
                elapsed * 1e3,
                elapsed * 1e9 / positions as f64,
                steps / positions as f64,
                elapsed * 1e9 / steps.max(1.0),
            );
        }
    }

    /// Micro-benchmark: the same walk, but with `lanes` independent descents
    /// advanced round robin instead of one at a time. Each lane walks its own
    /// slice of the file, so the descents share no tree state — the same
    /// independence the collector has between positions whose four-byte hashes
    /// differ. The gap between `lanes=1` and `lanes=8` ns/step is what a
    /// per-step scheduler can win by overlapping the dependent DRAM loads.
    ///
    /// Measured 2026-12-05 on this host: nothing, and past two lanes it is
    /// worse on every corpus (ntoskrnl 33.2 → 38.6 ns/step, docs.md 27.0 →
    /// 83.7). The steps are not latency-bound, so there is no stall to overlap
    /// — see the "逐节点调度器" bullet in `docs/PITFALLS.md`'s 压缩内核
    /// section. The test is kept
    /// because it is cheap and it is the seam's whole justification.
    ///
    /// ```text
    /// WALKBENCH_FILE=/path/to/file RAR_RS_PROFILE=1 \
    ///   cargo test --release -p rar-rs --features parallel --lib \
    ///   walk_cost_interleaved -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "micro-benchmark: needs WALKBENCH_FILE and a release build"]
    fn walk_cost_interleaved() {
        let Ok(path) = crate::tuning::var("WALKBENCH_FILE") else {
            return;
        };
        let data = std::fs::read(&path).expect("read WALKBENCH_FILE");
        let window = 32 * 1024 * 1024usize;
        let limit = 64usize;
        let cut = 96usize;
        for lanes in [1usize, 2, 4, 8] {
            let chunk = data.len() / lanes;
            let mut finders: Vec<TreeMatchFinder> =
                (0..lanes).map(|_| TreeMatchFinder::new(window)).collect();
            let slices: Vec<&[u8]> = (0..lanes)
                .map(|i| &data[i * chunk..(i + 1) * chunk])
                .collect();
            let mut next: Vec<usize> = vec![0; lanes];
            let mut live: Vec<Option<Descent>> = (0..lanes).map(|_| None).collect();
            let mut out: Vec<(u32, u32)> = Vec::new();
            let mut steps = 0f64;
            let started = std::time::Instant::now();
            loop {
                let mut progressed = false;
                for lane in 0..lanes {
                    let input = slices[lane];
                    if live[lane].is_none() && next[lane] + limit + 1 < input.len() {
                        let pos = next[lane];
                        next[lane] = pos + 1;
                        live[lane] = finders[lane].start(input, pos, limit, pos.min(window), cut);
                    }
                    if let Some(d) = live[lane].as_mut() {
                        steps += 1.0;
                        if finders[lane].step(d, input, &mut out) {
                            live[lane] = None;
                            out.clear();
                        }
                        progressed = true;
                    }
                }
                if !progressed {
                    break;
                }
            }
            let elapsed = started.elapsed().as_secs_f64();
            println!(
                "lanes {lanes}: {:8.1} ms  steps {:.1}M  {:5.1} ns/step",
                elapsed * 1e3,
                steps / 1e6,
                elapsed * 1e9 / steps.max(1.0),
            );
        }
    }

    fn random_bytes(seed: u64, n: usize) -> Vec<u8> {
        let mut state = seed
            .wrapping_mul(0x2545_F491_4F6C_DD1D)
            .wrapping_add(0x9E37_79B9);
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            out.push((state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as u8);
        }
        out
    }
    /// allocates nothing for the history and only a small initial table,
    /// growing as data is pushed (was: ~2x the declared dictionary up
    /// front — 64 MiB at the default 32 MiB dict, even for 1-byte files).
    #[test]
    fn long_range_memory_tracks_pushed_data() {
        let mut lr = LongRange::new(32 * 1024 * 1024); // default-like dict
        assert_eq!(lr.hist.capacity(), 0, "no upfront history allocation");
        assert_eq!(lr.table.cap(), TABLE_MIN_CAP, "small initial table");

        let data = random_bytes(42, 4 * 1024 * 1024);
        for chunk in data.chunks(64 * 1024) {
            lr.push(chunk);
        }
        assert_eq!(
            lr.hist_len(),
            4 * 1024 * 1024,
            "history retains pushed bytes"
        );
        assert!(
            lr.table.cap() > TABLE_MIN_CAP,
            "table must grow with the data"
        );
        // Growing to the 4 MiB history, not the 32 MiB dict.
        assert!(
            lr.table.cap() < LongRangeTable::max_cap_for(32 * 1024 * 1024),
            "table must not reach the full-dictionary size"
        );
    }

    /// Distant matches are found through the sampled table, but only up
    /// to the dictionary window: a copy at exactly window distance is
    /// emitted, one beyond it is rejected (the decoder window could not
    /// reach it — matches WinRAR, which also cannot compress beyond the
    /// dictionary).
    #[test]
    fn long_range_reach_is_bounded_by_the_dictionary() {
        // 32 KiB window: the history is capped at the window.
        let mut lr = LongRange::new(32 * 1024);
        let data = random_bytes(7, 32 * 1024);
        lr.push(&data);

        // Copy from hist[24 KiB..] (an aligned sample): distance ~8 KiB,
        // within the window — must be found.
        let chunk: Vec<u8> = data[24 * 1024..24 * 1024 + 64]
            .iter()
            .copied()
            .cycle()
            .take(256)
            .collect();
        let found = lr.find(&chunk, 0, 1024, 256);
        let (dist, len) = found.expect("in-window distant match must be found");
        assert!(
            (8192..8320).contains(&(dist as usize)),
            "expected ~8 KiB distance, got {dist}"
        );
        assert!(len >= 64, "expected a long match, got {len}");

        // Copy from hist[0..64] (aligned sample at offset 0) queried at
        // pos 2048: distance = 32 KiB + 2048, beyond the window — must be
        // rejected even though the bytes exist in the history.
        let beyond: Vec<u8> = data[..64].iter().copied().cycle().take(4096).collect();
        assert!(
            lr.find(&beyond, 2048, 1024, 256).is_none(),
            "beyond-window match must be rejected"
        );
    }

    // Sliding: once more than the window is pushed, the history drops
    // the oldest bytes and stays bounded while still finding matches in
    // the retained range.
    #[test]
    fn long_range_window_slides_and_stays_bounded() {
        let mut lr = LongRange::new(64 * 1024);
        for i in 0..8u64 {
            lr.push(&random_bytes(i, 32 * 1024));
        }
        assert_eq!(lr.hist_len(), 64 * 1024, "history capped at the window");
        assert_eq!(lr.total_pushed(), 256 * 1024);
        // The oldest data slid out: the retained history starts at
        // 256 KiB - 64 KiB.
        assert_eq!(lr.hist_base(), 256 * 1024 - 64 * 1024);
    }

    /// The hash value `0xFFFF_FFFF` is a valid 4-byte sample hash. The old
    /// `key + 1` encoding overflowed there: debug panicked, release wrapped
    /// to the 0 empty-slot sentinel and the entry vanished. The transformed
    /// key must insert, refresh, survive a rehash and be found through the
    /// full `LongRange` path.
    #[test]
    fn long_range_hash_max_value_is_found() {
        // `AF D0 74 F1` little-endian = 0xF174D0AF; times the hash constant
        // wraps to 0xFFFF_FFFF.
        let bytes = [0xAF, 0xD0, 0x74, 0xF1];
        let key = long_hash4(&bytes, 0);
        assert_eq!(key, u32::MAX);

        let mut table = LongRangeTable::with_capacity(TABLE_MIN_CAP);
        table.insert(key, 123);
        assert_eq!(
            table.get_before(key, 200),
            Some(123),
            "inserted entry must be found"
        );

        // Refresh: the previous newest must drop to the second slot.
        table.insert(key, 456);
        assert_eq!(table.get_before(key, 500), Some(456));
        assert_eq!(table.get_before(key, 456), Some(123));

        // Rehash (the grow path only has the transformed value left).
        table.grow_to(TABLE_MIN_CAP, TABLE_MIN_CAP * 2);
        assert_eq!(
            table.get_before(key, 500),
            Some(456),
            "entry must survive the rehash"
        );

        // End to end: the pattern must be found through the sampled table.
        let mut lr = LongRange::new(64 * 1024);
        let mut chunk = [0u8; LONG_RANGE_STEP];
        chunk[..4].copy_from_slice(&bytes);
        lr.push(&chunk);
        let found = lr.find(&chunk, 0, 1, LONG_RANGE_STEP);
        let (dist, len) = found.expect("the pattern must be found");
        assert_eq!((dist as usize, len), (LONG_RANGE_STEP, LONG_RANGE_STEP));
    }

    /// The software-pipelined first step ([`TreeMatchFinder::seed_for`]
    /// feeding [`TreeMatchFinder::matches_seeded`]) must be byte-identical
    /// to the serial [`TreeMatchFinder::matches`]: the same reports and
    /// the same tree state afterwards, across every position and window
    /// wrap.
    #[test]
    fn seeded_first_step_is_byte_identical_to_serial() {
        let mut data = Vec::with_capacity(280 * 1024);
        let phrase = b"the quick brown fox jumps over the lazy dog ";
        for _ in 0..(96 * 1024 / phrase.len() + 1) {
            data.extend_from_slice(phrase);
        }
        data.extend(std::iter::repeat_n(0u8, 24 * 1024));
        data.extend_from_slice(&random_bytes(0xDEAD_BEEF, 90 * 1024));
        for _ in 0..(64 * 1024 / phrase.len() + 1) {
            data.extend_from_slice(phrase);
        }

        let window = 1 << 15;
        let mut serial = TreeMatchFinder::new(window);
        let mut seeded = TreeMatchFinder::new(window);
        for pos in 0..(data.len() - 3) {
            let max_distance = pos.min(window);
            let len_limit = (data.len() - pos).min(127);
            let mut out_s = Vec::new();
            serial.matches(MatchQuery {
                input: &data,
                pos,
                len_limit,
                max_distance,
                cut: 1000,
                out: &mut out_s,
            });
            let (current, less, greater) = seeded.seed_for(&data, pos);
            let mut out_p = Vec::new();
            seeded.matches_seeded(
                MatchQuery {
                    input: &data,
                    pos,
                    len_limit,
                    max_distance,
                    cut: 1000,
                    out: &mut out_p,
                },
                current,
                less,
                greater,
            );
            assert_eq!(out_s, out_p, "report mismatch at position {pos}");
        }
        assert_eq!(
            serial.head, seeded.head,
            "head slots diverge from the pipelined path"
        );
        assert_eq!(
            serial.son, seeded.son,
            "son slots diverge from the pipelined path"
        );
    }
}
