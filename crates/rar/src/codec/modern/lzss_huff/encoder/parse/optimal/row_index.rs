//! The MT row index and its 4-byte predecessor keys.

#[cfg(feature = "parallel")]
use super::*;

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
pub(crate) fn row_index_hash_bits() -> u32 {
    static BITS: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *BITS.get_or_init(|| {
        crate::tuning::var("RAR_RS_RI_BITS")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|&bits| (12..=26).contains(&bits))
            .unwrap_or(DEFAULT_ROW_INDEX_HASH_BITS)
    })
}

/// Default [`row_index_hash_bits`]: what the DP tier's measurements settled on.
#[cfg(feature = "parallel")]
pub(crate) const DEFAULT_ROW_INDEX_HASH_BITS: u32 = 20;

/// The hash the chain and its head table share. It is deliberately the same one
/// [`RowIndex`] uses, which is what makes the two report identical candidates at
/// the same depth (`prev4_candidates_match_the_row_index` checks exactly that).
#[cfg(feature = "parallel")]
pub(crate) fn prev4_hash(data: &[u8], pos: usize) -> usize {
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

/// Whether the walk takes its four-byte candidates from [`Prev4Builder`]
/// (`RAR_RS_PREV4`, off by default) instead of the counting-sorted row index.
#[cfg(feature = "parallel")]
pub(crate) fn prev4_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::tuning::var("RAR_RS_PREV4").is_ok_and(|value| value != "0"))
}

/// Most workers the split build will use. Past a handful the merge traffic and
/// the per-worker cursor tables eat the gain (the build is bandwidth-bound).
#[cfg(feature = "parallel")]
pub(crate) const BUILD_MAX_PARTS: usize = 8;
/// Smallest position range worth handing to its own worker.
#[cfg(feature = "parallel")]
pub(crate) const BUILD_MIN_PART: usize = 1 << 20;

/// Placement targets of [`RowIndex::build_split`], shared by the workers.
///
/// Every worker writes only its own position range (`slot`, `rel`) and only the
/// bucket sub-ranges it owns (`positions`), so no two workers ever touch the
/// same cell — but that is not expressible with one `&mut [u32]` per array, so
/// the base pointers travel in a `Send` wrapper and each worker reconstitutes
/// the whole slice.
#[cfg(feature = "parallel")]
#[derive(Clone, Copy)]
pub(crate) struct PlaceTargets {
    pub(crate) positions: *mut u32,
    pub(crate) slot: *mut u32,
    pub(crate) avail: *mut u16,
    pub(crate) len: usize,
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
    pub(crate) positions: Vec<u32>,
    /// Index of every position inside `positions`, i.e. its own slot in the
    /// bucket. Lets `collect` find the newest candidate in one sequential load
    /// instead of hashing plus a binary search inside the bucket.
    pub(crate) slot: Vec<u32>,
    /// How many same-hash predecessors (within `positions`) each position has,
    /// saturated at `u16::MAX`. `collect` used to derive this as
    /// `slot[pos] - starts[hash(pos)]`, which cost a random read of the 4 MB
    /// `starts` table per position; a sequential 1.4 B/position stream is
    /// cheaper than one random miss, and the walk below already touches
    /// `slot[pos]` next to it. Saturating is exact for every `depth` this
    /// module uses (at most 256).
    pub(crate) avail: Vec<u16>,
}

#[cfg(feature = "parallel")]
impl RowIndex {
    /// Build the index in two passes (count, then place). O(n) at memory
    /// bandwidth, paid once per member instead of per slice.
    #[cfg(test)]
    pub(crate) fn build(data: &[u8]) -> Self {
        Self::build_with_threads(data, 1)
    }

    /// Like `build`, but spreads the two passes over up to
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

    pub(crate) fn build_serial(data: &[u8]) -> Self {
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
    pub(crate) fn build_split(data: &[u8], count: usize, parts: usize) -> Self {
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

    pub(crate) fn hash(data: &[u8], pos: usize) -> usize {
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
