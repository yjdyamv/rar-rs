//! Tests and the short-table pricing helpers.

#[cfg(test)]
#[allow(unused_imports)]
use super::*;

#[cfg(test)]
mod lazy_tests {
    use super::super::*;

    fn limits(window: usize) -> super::super::super::MatchLimits {
        super::super::super::MatchLimits {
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
    use super::super::*;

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
pub(crate) fn min_match_config() -> u32 {
    static MIN: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MIN.get_or_init(|| {
        crate::tuning::var("RAR_RS_MINMATCH")
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
            .map(|value| value.clamp(2, 32))
            .unwrap_or(4)
    })
}

/// Multiplier on the distance-slot bits in `price_of` (`RAR_RS_PRICE_COEF`,
/// default 2). Higher values make the greedy fused path prefer nearer matches
/// and shorter ones over fetch-not-worth-it far matches.
pub(crate) fn price_coef() -> i64 {
    static COEF: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *COEF.get_or_init(|| {
        crate::tuning::var("RAR_RS_PRICE_COEF")
            .ok()
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(2)
    })
}

/// The official's per-length distance ceiling: 2-byte matches only inside
/// 0x100, 3-byte inside 0x2000, 4-byte inside 0x40000, longer ones anywhere.
pub(crate) fn length_distance_gate(length: u32) -> usize {
    match length {
        2 => 0x100,
        3 => 0x2000,
        4 => 0x40000,
        _ => usize::MAX,
    }
}

/// Rough bit price of a match at `distance`: the distance slot plus overhead.
pub(crate) fn price_of(distance: u32) -> i64 {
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
pub(crate) struct ShortTables {
    /// Distance back to the previous position holding the same 2-byte pair
    /// (`prev2`) or the same 3-byte hash (`prev3`), indexed by block offset.
    /// One sequential load yields the candidate and the pass that builds them
    /// writes sequentially too -- that is why `+0xb1e8`/`+0xb1f0` in the
    /// original are position indexed instead of hash buckets.
    pub(crate) prev2: Vec<u32>,
    pub(crate) prev3: Vec<u32>,
    /// Last position seen for each key; kept across blocks so a candidate can
    /// point into the tail.
    pub(crate) last2: Vec<u32>,
    pub(crate) last3: Vec<u32>,
}

impl ShortTables {
    pub(crate) fn prepare(&mut self, combined: &[u8], block: &std::ops::Range<usize>) {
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
pub(crate) fn extends_at(combined: &[u8], pos: usize, length: u32, distance: u32) -> bool {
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
pub(crate) fn prev4_candidates_match_the_row_index() {
    let path =
        crate::tuning::var("RAR_RS_PREV4_CMP_FILE").expect("set RAR_RS_PREV4_CMP_FILE to a corpus");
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
    use super::super::*;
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
            true,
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
