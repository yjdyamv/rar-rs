//! RAR 3.x/4.x LZSS+Huffman encoder — the write-side counterpart of
//! [`super::rar29`].
//!
//! Ported from the encode half of the `rars` project (Apache-2.0)
//! `codec/rar29.rs` `Unpack29Encoder`.  Produces RAR3/4-format compressed
//! block sequences (不含 FILE_HEAD，只含压缩数据流).  The write pipeline
//! (`format/rar4/write/`) handles headers, encryption, and multi-volume
//! splitting.
//!
//! Phase 1: LZSS only (m1–m5).  Phase 2 adds PPMd member encoding (m4/m5):
//! a whole member is one PPMd block whose model either starts fresh
//! (order-8, 25 MiB suballocator) or continues a solid chain's, with LZ
//! matches escaped into the model where the tokeniser prices them cheaper
//! than literals.  Phase 3 adds the six standard VM filters (E8/E8E9,
//! Delta, Audio, RGB, Itanium) through
//! [`Unpack29Encoder::encode_member_with_filter_records`], and the solid-chain
//! variant [`Unpack29Encoder::encode_solid_member_with_filter_candidates`].
//!
//! The implementation lives in the submodules: `block` (level tables, block
//! serialisation, member entry points), `filters`, `match_search`,
//! `tokenize`, and `ppmd_encode`.  This module holds the constants, options,
//! token types, `EncoderMatchState` and the `Unpack29Encoder` methods.

use crate::codec::common::bitstream::BitWriter;
use crate::codec::common::huffman::EncodeTable;
use crate::codec::common::match_finder::MatchFinder;
use crate::codec::legacy::encode_core::{
    self, LENGTH_BASES, LENGTH_BITS, LENGTH_COUNT, LevelAlphabet, LevelToken, SHORT_BASES,
    SHORT_BITS, match_length_adjustment, push_old_offset,
};
use crate::codec::legacy::ppmd::PpmdEncoder;
use crate::codec::lzss_huff::DIST_CACHE_SIZE;
use crate::error::{RarError, RarResult};

mod block;

#[cfg(feature = "parallel")]
const RAR29_SOLID_PARALLEL_MIN_BYTES: usize = 128 * 1024;

/// Largest member whose solid candidate search fans out: the search holds one
/// working set per candidate, and members past
/// `RAR29_PARALLEL_MEMBER_THRESHOLD` have their own block-level parallelism.
#[cfg(feature = "parallel")]
const RAR29_SOLID_PARALLEL_MAX_BYTES: usize = 8 * 1024 * 1024;

#[cfg(feature = "parallel")]
impl Unpack29Encoder {
    /// Whether the solid search should fan out: the candidates have to be big
    /// enough to pay for the hand-off, small enough that the pool holds one
    /// working set per candidate, and there has to be a pool to fan out to.
    /// Members past `RAR29_PARALLEL_MEMBER_THRESHOLD` slice their own blocks
    /// across the pool instead, and nesting that inside a candidate search
    /// would only queue slices behind each other.
    pub(super) fn solid_search_parallel_worthwhile(&self, len: usize) -> bool {
        #[cfg(test)]
        if SOLID_SEARCH_SERIAL.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        (RAR29_SOLID_PARALLEL_MIN_BYTES..=RAR29_SOLID_PARALLEL_MAX_BYTES).contains(&len)
            && crate::parallel::compression_threads_scoped(self.options.threads) > 1
    }

    /// The parallel search: every LZ candidate and the PPMd trial code at the
    /// same time, then the results are ranked exactly as the serial search
    /// ranks them (smallest LZ wins, ties keep the earlier candidate, then
    /// PPMd wins only if strictly smaller). Bytes are identical to
    /// [`Self::search_solid_member_serial`] because no candidate can observe
    /// another: each one takes the pre-member `levels`, borrows the same
    /// `history` and either clones the carried model or starts a fresh one.
    pub(super) fn search_solid_member_parallel(
        &mut self,
        input: &[u8],
        candidates: &[Rar29FilterCandidate],
    ) -> RarResult<Vec<u8>> {
        let saved = self.ppmd.clone();
        let saved_for_trial = saved.clone();
        // The trial codes against the best LZ size known so far: it starts at
        // the member's own size (an LZ result at least that big is stored,
        // never emitted) and every finished LZ candidate lowers it.
        let live_best = std::sync::atomic::AtomicUsize::new(input.len());
        let lz_slots = candidates.len() + 1; // plain + filters
        let lz_results = std::sync::Mutex::new(
            (0..lz_slots)
                .map(|_| None)
                .collect::<Vec<Option<RarResult<LzCandidate>>>>(),
        );
        let ppmd_result = std::sync::Mutex::new(None);
        let this: &Self = self;
        {
            let lz_results = &lz_results;
            let ppmd_result = &ppmd_result;
            let live_best = &live_best;
            let pool = crate::parallel::compression_pool_scoped(this.options.threads);
            pool.scope(|scope| {
                scope.spawn(move |_| {
                    let started = std::time::Instant::now();
                    let analysed = this.best_lz_candidate(input, &[]);
                    if crate::tuning::present("RAR_RS_MTTIME") {
                        eprintln!(
                            "MTTIME rar29 candidate plain {}ms",
                            started.elapsed().as_millis()
                        );
                    }
                    if let Ok(candidate) = &analysed {
                        live_best.fetch_min(
                            candidate.packed.len(),
                            std::sync::atomic::Ordering::Relaxed,
                        );
                    }
                    *lz_results.lock().unwrap().get_mut(0).expect("plain slot") = Some(analysed);
                });
                for (index, (kind, ranges)) in candidates.iter().enumerate() {
                    // A candidate with no ranges is not one: the serial search
                    // skips those before measuring (a filter that found nothing
                    // to rewrite would only re-code the plain member).
                    if ranges.is_empty() {
                        continue;
                    }
                    let slot = index + 1;
                    scope.spawn(move |_| {
                        let started = std::time::Instant::now();
                        let analysed = this.filtered_lz_candidate(input, *kind, ranges);
                        if crate::tuning::present("RAR_RS_MTTIME") {
                            eprintln!(
                                "MTTIME rar29 candidate filter{} {}ms",
                                index,
                                started.elapsed().as_millis()
                            );
                        }
                        if let Ok(candidate) = &analysed {
                            live_best.fetch_min(
                                candidate.packed.len(),
                                std::sync::atomic::Ordering::Relaxed,
                            );
                        }
                        *lz_results
                            .lock()
                            .unwrap()
                            .get_mut(slot)
                            .expect("filter slot") = Some(analysed);
                    });
                }
                scope.spawn(move |_| {
                    let started = std::time::Instant::now();
                    let trial = this.ppmd_trial(input, saved_for_trial, None, Some(live_best));
                    if crate::tuning::present("RAR_RS_MTTIME") {
                        eprintln!("MTTIME rar29 ppmd {}ms", started.elapsed().as_millis());
                    }
                    *ppmd_result.lock().unwrap() = Some(trial);
                });
            });
        }
        // Plain first, then the filters in the order `best_lz_candidate` walks
        // them: a tie keeps the earlier candidate.
        let mut best: Option<LzCandidate> = None;
        let collected = std::mem::take(&mut *lz_results.lock().unwrap());
        for (index, slot) in collected.into_iter().enumerate() {
            let Some(slot) = slot else { continue };
            match slot {
                // A filter these bytes cannot carry is not a candidate; the
                // plain result stands, the same tolerance the serial search
                // has.
                Err(_) if index > 0 => continue,
                Err(err) => return Err(err),
                Ok(candidate) => match &best {
                    Some(current) if candidate.packed.len() >= current.packed.len() => {}
                    _ => best = Some(candidate),
                },
            }
        }
        let lz = best.expect("plain candidate");
        let trial = std::mem::take(&mut *ppmd_result.lock().unwrap()).expect("PPMd trial ran");
        self.finish_solid_member(input, lz, trial, saved)
    }
}

/// Fan the solid search out when the member is in the parallel window.
#[cfg(feature = "parallel")]
pub(super) fn search_solid(
    encoder: &mut Unpack29Encoder,
    input: &[u8],
    candidates: &[Rar29FilterCandidate],
) -> RarResult<Option<Vec<u8>>> {
    if !encoder.solid_search_parallel_worthwhile(input.len()) {
        return Ok(None);
    }
    encoder
        .search_solid_member_parallel(input, candidates)
        .map(Some)
}
mod filters;
mod match_search;
mod ppmd_encode;
mod tokenize;

use self::block::{
    analyze_block, block_history, encode_member_inner, encode_member_with_options_impl, read_block,
    serialize_block,
};
use self::filters::{apply_rar29_filter, encode_filtered_member_blocks};
use self::match_search::{
    best_match, lazy_match_decision, length_slot_for_match, length_slot_for_repeat_match,
    offset_slot_for_match, short_offset_slot,
};
use self::ppmd_encode::ppmd_chain_packed;

pub(crate) use self::filters::{Rar29FilterCandidate, Rar29FilterKind, split_rar29_filter_range};
pub(crate) use self::ppmd_encode::encode_ppmd_member_packed;

// ── Table geometry ─────────────────────────────────────────────────────────

const MAIN_COUNT: usize = 299;
const OFFSET_COUNT: usize = 60;
const LOW_OFFSET_COUNT: usize = 17;
const LEVEL_COUNT: usize = 20;
const TABLE_COUNT: usize = MAIN_COUNT + OFFSET_COUNT + LOW_OFFSET_COUNT + LENGTH_COUNT;

/// Sliding-window cap (4 MiB, the RAR3/4 dictionary ceiling).
const MAX_HISTORY: usize = 4 * 1024 * 1024;

// ── Encoder tuning constants ──────────────────────────────────────────────

const MAX_ENCODER_MATCH_OFFSET: usize = 1024 * 1024;
/// The format's longest match. A repeat-offset match adds 2 to its length slot
/// and a fresh one adds 3, and the last slot covers 224..=255, so 257 is the
/// ceiling either way; 258 leaves `slot_for` with an extra value that does not
/// fit its 5 bits and silently truncates the length.
const MAX_ENCODER_MATCH_LENGTH: usize = 257;

/// The farthest offset the format's short-distance symbols reach:
/// `SHORT_BASES[7] + 1 + (1 << SHORT_BITS[7]) - 1` = 192 + 1 + 63.
const SHORT_MATCH_MAX_OFFSET: usize = 256;
const MAX_MATCH_CANDIDATES: usize = 256;

/// Default LZ block size for table splitting.
///
/// This is the number that sets the match finder's redundant work: every block
/// gets its own finder and indexes the whole window behind it, so the inserts
/// per input byte are `window / block_size`. At 64 KiB against a 1 MiB window
/// that is 16 inserts per byte, where WinRAR's single sliding finder does one.
/// Raising it to 256 KiB cuts that to 4 while leaving a 13.9 MB member with 54
/// blocks to spread over the pool.
pub(crate) const RAR29_LZ_BLOCK_SIZE: usize = 256 * 1024;

// ── PPMd tuning constants (m4/m5) ──────────────────────────────────────────

/// Order-8 PPMd, 25 MiB suballocator, escape char 2 — the values rars and
/// WinRAR use for RAR3/4 PPMd members. The wire header byte is
/// `0x80 | 0x20 | (order-1)` for a fresh model and `0x80 | (order-1)` when a
/// solid chain continues an existing one; a fresh block appends
/// `(dictionary_mb - 1)` after the header byte.
const PPMD_ORDER: usize = 8;
const PPMD_DICTIONARY_MB: u8 = 25;
const PPMD_ESC: u8 = 2;

/// A PPMd escape match can only carry lengths 32..=287 (one byte past the
/// escape-4 symbol); shorter repeats use the offset-one form (4..=259).
const MAX_PPMD_MATCH_LENGTH: usize = 255;
const MIN_PPMD_MATCH_LENGTH: usize = 32;
const MAX_PPMD_REPEAT_LENGTH: usize = 259;

// Seeds and EMA weights for the escape-token cost model in
// `encode_ppmd_hybrid` (ported from rars): the tokeniser prices an escape
// token against the literals it would replace using the range coder's
// measured bit cost of each kind of token.
const PPMD_LITERAL_BITS_SEED: f64 = 4.0;
const PPMD_MATCH_BITS_SEED: f64 = 60.0;
const PPMD_REPEAT_BITS_SEED: f64 = 24.0;
const PPMD_LITERAL_EMA_WEIGHT: f64 = 1.0 / 32.0;
const PPMD_TOKEN_EMA_WEIGHT: f64 = 1.0 / 8.0;
const PPMD_CONTEXT_BREAK_BITS: f64 = 16.0;
const PPMD_REJECT_SEARCH_COOLDOWN: usize = 8;

// ── Shared lookup tables (identical to the decoder) ───────────────────────

const OFFSET_BASES: [usize; OFFSET_COUNT] = [
    0, 1, 2, 3, 4, 6, 8, 12, 16, 24, 32, 48, 64, 96, 128, 192, 256, 384, 512, 768, 1024, 1536,
    2048, 3072, 4096, 6144, 8192, 12288, 16384, 24576, 32768, 49152, 65536, 98304, 131072, 196608,
    262144, 327680, 393216, 458752, 524288, 589824, 655360, 720896, 786432, 851968, 917504, 983040,
    1048576, 1310720, 1572864, 1835008, 2097152, 2359296, 2621440, 2883584, 3145728, 3407872,
    3670016, 3932160,
];
const OFFSET_BITS: [u8; OFFSET_COUNT] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13, 14, 14, 15, 15, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 18, 18, 18, 18, 18,
    18, 18, 18, 18, 18, 18, 18,
];

// ── Error helper ───────────────────────────────────────────────────────────

fn enc_err(msg: &'static str) -> RarError {
    RarError::format(format!("RAR 2.9 encoder: {msg}"))
}

// ═══════════════════════════════════════════════════════════════════════════
//  EncodeOptions
// ═══════════════════════════════════════════════════════════════════════════

/// Test seam: force the serial search even where the pool could fan out, so a
/// test can encode the same chain both ways and compare the bytes. It can only
/// take work away from the pool — never change what the search picks — so tests
/// running next to it need no lock.
#[cfg(all(test, feature = "parallel"))]
static SOLID_SEARCH_SERIAL: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// See [`SOLID_SEARCH_SERIAL`].
#[cfg(all(test, feature = "parallel"))]
fn set_solid_search_serial(serial: bool) {
    SOLID_SEARCH_SERIAL.store(serial, std::sync::atomic::Ordering::Relaxed);
}

/// Encoder configuration for one member (or chain of members).
#[derive(Debug, Clone, Copy)]
pub struct EncodeOptions {
    pub max_match_candidates: usize,
    pub lazy_matching: bool,
    pub lazy_lookahead: usize,
    pub max_match_distance: usize,
    pub block_size: Option<usize>,
    /// Worker count this member may use (`-mt` / `WriterOptions::threads`).
    /// `0` means the writer has no archive-local override and the
    /// process-global compression setting applies; any other value bounds the
    /// block waves and the solid candidate search to that archive's pool.
    pub threads: usize,
}

impl EncodeOptions {
    const fn new(max_match_candidates: usize) -> Self {
        Self {
            max_match_candidates,
            lazy_matching: false,
            lazy_lookahead: 1,
            max_match_distance: MAX_ENCODER_MATCH_OFFSET,
            block_size: None,
            threads: 0,
        }
    }

    /// Bound this member's parallelism to the archive's worker count.
    #[must_use]
    pub const fn with_threads(mut self, threads: usize) -> Self {
        self.threads = threads;
        self
    }

    const fn with_lazy_matching(mut self, enabled: bool) -> Self {
        self.lazy_matching = enabled;
        self
    }

    const fn with_block_size(mut self, bytes: usize) -> Self {
        self.block_size = Some(bytes);
        self
    }
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self::new(MAX_MATCH_CANDIDATES)
    }
}

/// Map a WinRAR compression level (1–5) to encoder options.
pub fn options_for_level(level: u8) -> EncodeOptions {
    let candidates = match level {
        1 => 8,
        2 => 32,
        3 => 64,
        4 => 96,
        5 => 128,
        _ => 64,
    };
    let opts = EncodeOptions::new(candidates);
    let opts = if level >= 4 {
        opts.with_lazy_matching(true)
    } else {
        opts
    };
    opts.with_block_size(RAR29_LZ_BLOCK_SIZE)
}

// ═══════════════════════════════════════════════════════════════════════════
//  Token types
// ═══════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Copy)]
enum EncodeToken {
    Literal(u8),
    Match { length: usize, offset: usize },
}

#[derive(Debug, Clone, Copy, Default)]
struct EncoderMatchState {
    old_offsets: [usize; 4],
    last_offset: usize,
    last_length: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EncodedMatch {
    LastLengthRepeat,
    RepeatOffset {
        index: usize,
        length_slot: usize,
        length_extra: usize,
    },
    Fresh {
        length_slot: usize,
        length_extra: usize,
        offset_slot: usize,
        offset_extra: usize,
    },
    /// A two-byte match within 256 bytes, carried by the format's own eight
    /// short-distance symbols (263..270) with the length implied. The decoder
    /// reads these as `SHORT_BASES[index] + 1 + bits`, length 2.
    Short {
        index: usize,
        extra: usize,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MatchCandidate {
    length: usize,
    offset: usize,
    score: isize,
}

// ═══════════════════════════════════════════════════════════════════════════
//  EncoderMatchState
// ═══════════════════════════════════════════════════════════════════════════

impl EncoderMatchState {
    /// True when this match is exactly the one just coded. The symbol form
    /// (`EncodedMatch::LastLengthRepeat`) and the state update (`remember`)
    /// both hinge on this, and they must agree: a `remember` that treated a
    /// repeat as new would rotate the offset history the reader keeps in
    /// step, and an `encode_match` that missed one would spend a longer symbol
    /// on the same bytes.
    fn repeats_last(&self, length: usize, offset: usize) -> bool {
        offset == self.last_offset && length == self.last_length && self.last_length != 0
    }

    fn encode_match(&self, length: usize, offset: usize) -> RarResult<EncodedMatch> {
        if self.repeats_last(length, offset) {
            return Ok(EncodedMatch::LastLengthRepeat);
        }
        // A repeat-offset match carries its length through the same slot table
        // as a fresh one, but offset by two, so the longest match has no slot:
        // 224 + 31 + 2 = 257 < 258. Falling through to the fresh form keeps the
        // match encodable instead of failing the whole member.
        if let Some(index) = self
            .old_offsets
            .iter()
            .position(|&old_offset| old_offset == offset && old_offset != 0)
            && let Ok((length_slot, length_extra)) = length_slot_for_repeat_match(length)
        {
            return Ok(EncodedMatch::RepeatOffset {
                index,
                length_slot,
                length_extra,
            });
        }
        let encoded_length = length
            .checked_sub(match_length_adjustment(offset))
            .ok_or_else(|| enc_err("adjusted match length underflows"))?;
        // A two-byte match that is not already a cached offset has no other
        // cheap form: the fresh-match slots start at length 3, so without this
        // the parser can only spend two literals on it. WinRAR's `-m3` stream
        // carries 112,261 of these where ours carries none.
        if length == 2
            && let Some((index, extra)) = short_offset_slot(offset)
        {
            return Ok(EncodedMatch::Short { index, extra });
        }
        let (length_slot, length_extra) = length_slot_for_match(encoded_length)?;
        let (offset_slot, offset_extra) = offset_slot_for_match(offset)?;
        Ok(EncodedMatch::Fresh {
            length_slot,
            length_extra,
            offset_slot,
            offset_extra,
        })
    }

    /// The state update a short-distance match needs, which is not the one
    /// `remember` performs: the decoder pushes the offset unconditionally for
    /// symbol 263..270 (`push_old_offset`), where the repeat-offset form
    /// (259..262) rotates an existing entry to the front instead.
    fn remember_short(&mut self, offset: usize) {
        push_old_offset(&mut self.old_offsets, offset);
        self.last_offset = offset;
        self.last_length = 2;
    }

    fn remember(&mut self, length: usize, offset: usize) {
        if self.repeats_last(length, offset) {
            return;
        }
        if let Some(index) = self
            .old_offsets
            .iter()
            .position(|&old_offset| old_offset == offset)
        {
            self.old_offsets[..=index].rotate_right(1);
        } else {
            self.old_offsets.rotate_right(1);
            self.old_offsets[0] = offset;
        }
        self.last_offset = offset;
        self.last_length = length;
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Unpack29Encoder — public API
// ═══════════════════════════════════════════════════════════════════════════

/// RAR 3.x/4.x LZSS+Huffman encoder.
///
/// One LZ way of coding a solid-chain member and the chain state it would
/// leave behind.
///
/// A candidate is measured without committing: the reader rebuilds its
/// code-length table from the bytes it actually reads and holds the coded
/// (possibly filtered) bytes in its window, so a loser must not move the
/// chain at all.
struct LzCandidate {
    packed: Vec<u8>,
    /// The bytes the LZ layer coded when a filter rewrote them; `None` when
    /// the candidate coded the input as it came.
    coded: Option<Vec<u8>>,
    levels: [u8; TABLE_COUNT],
}

/// Maintains the sliding window and Huffman table state needed for solid
/// chains.  For non-solid archives, create a fresh encoder per member.
#[derive(Debug, Clone)]
pub struct Unpack29Encoder {
    history: Vec<u8>,
    options: EncodeOptions,
    /// The code-length table a reader holds after reading all coded members
    /// so far.  A solid chain carries it from one member to the next.
    levels: [u8; TABLE_COUNT],
    /// The PPMd model a reader holds, once some member of a solid run has
    /// built one. A chain can interleave LZ and PPMd members: each engine
    /// keeps its own state and only the winning member's state advances.
    /// Boxed: the model carries ~20 KB of fixed tables (see the decoder's
    /// own `ppmd: Box<...>` note) and must not inline into `WriteState`,
    /// whose `RarArchive` frame already brushes the 1 MiB main-thread stack.
    ppmd: Option<Box<crate::codec::legacy::ppmd::PpmdDecoder>>,
    /// Whether the last COMPRESSED member was PPMd: decides whether the next
    /// PPMd member continues the model (0x87 header) or starts fresh (0xA7).
    last_was_ppmd: bool,
}

impl Default for Unpack29Encoder {
    fn default() -> Self {
        Self::with_options(EncodeOptions::default())
    }
}

impl Unpack29Encoder {
    #[allow(dead_code)] // kept: symmetric constructor, used solely by tests
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_options(options: EncodeOptions) -> Self {
        Self {
            history: Vec::new(),
            options,
            levels: [0; TABLE_COUNT],
            ppmd: None,
            last_was_ppmd: false,
        }
    }

    /// Encode one member.  Returns the compressed block sequence (不含
    /// FILE_HEAD; the write pipeline handles headers).
    pub fn encode_member(&mut self, input: &[u8]) -> RarResult<Vec<u8>> {
        let packed = encode_member_with_options_impl(
            input,
            &self.history,
            self.options,
            &mut self.levels,
            None,
        )?;
        self.last_was_ppmd = false;
        self.remember(input);
        Ok(packed)
    }

    /// Encode one member from a reader with bounded memory: the input is
    /// consumed in [`RAR29_LZ_BLOCK_SIZE`] blocks, each analyzed against the
    /// rolling window carried in `self.history` and serialized straight to
    /// `writer`. Returns the number of unpacked bytes read.
    ///
    /// Byte-identical to [`Self::encode_member`] for the LZ engine: the
    /// in-memory path feeds `encode_member_blocks` the same blocks with the
    /// same rolling history. The PPMd trial and the automatic VM filters need
    /// whole-member buffers, so members taking this path use the LZ engine
    /// only.
    pub fn encode_member_streaming<R: std::io::Read, W: std::io::Write>(
        &mut self,
        reader: &mut R,
        writer: &mut W,
        mut progress: Option<&mut dyn FnMut(usize) -> bool>,
    ) -> RarResult<u64> {
        let mut options = self.options;
        options.block_size = None;
        let mut current = vec![0u8; RAR29_LZ_BLOCK_SIZE];
        let mut next = vec![0u8; RAR29_LZ_BLOCK_SIZE];
        let mut have_current = read_block(reader, &mut current)?;
        if have_current == 0 {
            let packed = encode_member_inner(
                &[],
                &self.history,
                &[],
                options,
                false,
                &mut self.levels,
                progress,
            )?;
            writer.write_all(&packed).map_err(RarError::Io)?;
            self.last_was_ppmd = false;
            return Ok(0);
        }
        let mut read_total = 0u64;
        loop {
            let have_next = read_block(reader, &mut next)?;
            let base = read_total;
            let mut block_progress = |position: usize| {
                progress.as_deref_mut().is_none_or(|report| {
                    let done = base.saturating_add(position as u64);
                    report(usize::try_from(done).unwrap_or(usize::MAX))
                })
            };
            let packed = encode_member_inner(
                &current[..have_current],
                &self.history,
                &[],
                options,
                have_next > 0,
                &mut self.levels,
                Some(&mut block_progress),
            )?;
            writer.write_all(&packed).map_err(RarError::Io)?;
            self.remember(&current[..have_current]);
            read_total += have_current as u64;
            if have_next == 0 {
                break;
            }
            std::mem::swap(&mut current, &mut next);
            have_current = have_next;
        }
        self.last_was_ppmd = false;
        Ok(read_total)
    }

    /// Solid-run member: the plain member and every `(kind, ranges)` filter
    /// candidate are measured against the chain as it stands, the smallest LZ
    /// result then competes with the chain-continuing PPMd trial (which reuses
    /// the carried model when the last member was PPMd; the model is cloned so
    /// a losing trial never disturbs it), and only the winner advances the
    /// chain state.
    ///
    /// A filtered member stays an ordinary chain link: the LZ layer codes the
    /// transformed bytes, so those are what the reader's window holds and what
    /// the next member matches against — the same thing this encoder
    /// remembers (`remember(coded)`), which is why a solid `-mcx` run keeps
    /// its cross-member wins instead of breaking the chain.
    ///
    /// No candidate can see another's result (each codes against the same
    /// pre-member `history`/`levels`, on the carried model or a copy of it), so
    /// with the `parallel` feature the search runs them all at once — see
    /// `search_solid_member_parallel`. The winner is still picked in
    /// the serial order afterwards, which keeps the bytes identical.
    pub(crate) fn encode_solid_member_with_filter_candidates(
        &mut self,
        input: &[u8],
        candidates: &[Rar29FilterCandidate],
    ) -> RarResult<Vec<u8>> {
        #[cfg(feature = "parallel")]
        if let Some(out) = search_solid(self, input, candidates)? {
            return Ok(out);
        }
        self.search_solid_member_serial(input, candidates)
    }

    /// The serial search: LZ candidates one after another, then the PPMd
    /// trial. This is the reference order the parallel search reproduces.
    fn search_solid_member_serial(
        &mut self,
        input: &[u8],
        candidates: &[Rar29FilterCandidate],
    ) -> RarResult<Vec<u8>> {
        // LZ first, without committing: the member's table levels must end in
        // the state a decoder holds after reading it. An LZ member's decoder
        // read the LZ tables (so levels are the member's final absolute
        // tables), while a PPMd member's decoder never read them (so levels
        // stay at the pre-member value). The next member's keep/delta table
        // decision is made against exactly that state.
        let lz = self.best_lz_candidate(input, candidates)?;
        // The PPMd trial continues the carried model when the previous
        // compressed member was PPMd (`ppmd_chain_packed` reads the carried
        // flag for that) and starts a fresh one otherwise. Trying
        // on a clone means a loss leaves the model untouched for a later
        // member.
        let saved = self.ppmd.clone();
        let trial = self.ppmd_trial(input, saved.clone(), Some(lz.packed.len()), None);
        self.finish_solid_member(input, lz, trial, saved)
    }

    /// Run the same PPMd trial the chain expects: continue the carried model
    /// when the last emitted member was PPMd, else start a fresh one. `None`
    /// means the trial lost — it gave up past `limit`, or the codec errored,
    /// which the search has always treated as a loss.
    fn ppmd_trial(
        &self,
        input: &[u8],
        model: Option<Box<crate::codec::legacy::ppmd::PpmdDecoder>>,
        limit: Option<usize>,
        live_limit: Option<&std::sync::atomic::AtomicUsize>,
    ) -> Option<(Vec<u8>, Box<crate::codec::legacy::ppmd::PpmdDecoder>)> {
        let carrying = model.is_some() && self.last_was_ppmd;
        match ppmd_chain_packed(input, model, carrying, limit, live_limit) {
            Ok(Some((packed, model))) => Some((packed, Box::new(model))),
            _ => None,
        }
    }

    /// Commit the winner of a solid-member search. `trial` is the PPMd
    /// candidate (a losing, failed or abandoned one leaves the chain
    /// untouched), `saved` the model the chain carried before the search.
    fn finish_solid_member(
        &mut self,
        input: &[u8],
        lz: LzCandidate,
        trial: Option<(Vec<u8>, Box<crate::codec::legacy::ppmd::PpmdDecoder>)>,
        saved: Option<Box<crate::codec::legacy::ppmd::PpmdDecoder>>,
    ) -> RarResult<Vec<u8>> {
        match trial {
            Some((ppmd, model)) if ppmd.len() < lz.packed.len() => {
                // PPMd member emitted: the decoder's levels never moved past
                // the pre-member value, and both engines feed the window with
                // the member's own bytes.
                self.ppmd = Some(model);
                self.last_was_ppmd = true;
                self.remember(input);
                Ok(ppmd)
            }
            _ => {
                // LZ member emitted: commit this candidate's table and the
                // bytes its LZ layer actually coded. Only the failed or
                // losing PPMd trial is rolled back, and the next PPMd member
                // starts a fresh model because the last emitted member was
                // not PPMd.
                self.ppmd = saved;
                self.last_was_ppmd = false;
                self.levels = lz.levels;
                self.remember(lz.coded.as_deref().unwrap_or(input));
                Ok(lz.packed)
            }
        }
    }

    /// Measure the plain member and every filter candidate against the chain
    /// as it stands, keeping the smallest. Nothing is committed: each
    /// candidate codes against `self.history` with its own copy of the
    /// code-length table, so a loser cannot move the chain. Ties keep the
    /// earlier candidate (the plain one first), matching the non-solid path.
    fn best_lz_candidate(
        &self,
        input: &[u8],
        candidates: &[Rar29FilterCandidate],
    ) -> RarResult<LzCandidate> {
        let mut levels = self.levels;
        let mut best = LzCandidate {
            packed: encode_member_with_options_impl(
                input,
                &self.history,
                self.options,
                &mut levels,
                None,
            )?,
            coded: None,
            levels,
        };
        for (kind, ranges) in candidates {
            if ranges.is_empty() {
                continue;
            }
            // A filter these bytes cannot carry (bad range, degenerate
            // program) is simply not a candidate; the plain result stands,
            // the same tolerance the non-solid search has.
            let Ok(candidate) = self.filtered_lz_candidate(input, *kind, ranges) else {
                continue;
            };
            if candidate.packed.len() < best.packed.len() {
                best = candidate;
            }
        }
        Ok(best)
    }

    /// One filtered LZ candidate, measured without committing.
    fn filtered_lz_candidate(
        &self,
        input: &[u8],
        kind: Rar29FilterKind,
        ranges: &[std::ops::Range<usize>],
    ) -> RarResult<LzCandidate> {
        let mut data = input.to_vec();
        let mut records = Vec::new();
        for range in ranges {
            for chunk in split_rar29_filter_range(kind, range.clone()) {
                records.push(apply_rar29_filter(&mut data, kind, chunk)?);
            }
        }
        if records.is_empty() {
            return Err(enc_err("RAR 2.9 filter candidate covers no bytes"));
        }
        let mut levels = self.levels;
        let (packed, coded) = encode_filtered_member_blocks(
            &data,
            &self.history,
            &records,
            self.options,
            &mut levels,
        )?;
        Ok(LzCandidate {
            packed,
            coded: Some(coded),
            levels,
        })
    }

    /// Code one member as a PPMd block (m4/m5 text path). Always starts a
    /// fresh model; [`ppmd_chain_packed`] is the solid-run variant that
    /// continues the carried model.
    pub fn encode_ppmd_member(&mut self, input: &[u8]) -> RarResult<Vec<u8>> {
        encode_ppmd_member_packed(input, true)
    }

    /// PPMd with LZ escapes disabled (pure literals) — used by the caller
    /// when the member is small enough that the tokeniser overhead is not
    /// worth it, and by tests.
    #[allow(dead_code)] // exercised via `encode_ppmd_member_packed` in tests
    pub fn encode_ppmd_literals_member(&mut self, input: &[u8]) -> RarResult<Vec<u8>> {
        encode_ppmd_member_packed(input, false)
    }

    /// Code one member through the RAR3 standard filter `kind` over
    /// `range`, then LZ-code the transformed bytes with the filter records
    /// announced at the head of the block each range starts in. The window
    /// is advanced with the TRANSFORMED bytes (what a decoder holds).
    /// `None` ranges cover the whole member.
    #[allow(dead_code)] // single-range convenience; the ranges variant is the production path
    pub fn encode_member_with_filter(
        &mut self,
        input: &[u8],
        kind: Rar29FilterKind,
        range: Option<std::ops::Range<usize>>,
    ) -> RarResult<Vec<u8>> {
        let range = range.unwrap_or(0..input.len());
        let mut data = input.to_vec();
        let mut filters = Vec::new();
        for chunk in split_rar29_filter_range(kind, range) {
            filters.push(apply_rar29_filter(&mut data, kind, chunk)?);
        }
        let (packed, transformed) = encode_filtered_member_blocks(
            &data,
            &self.history,
            &filters,
            self.options,
            &mut self.levels,
        )?;
        self.remember(&transformed);
        Ok(packed)
    }

    /// Code one member through per-range filter records, where the filter can
    /// differ from range to range — WinRAR's own x86 members mix E8E9 and E8
    /// from region to region. Ranges are transformed in the order given and
    /// each keeps its own VM program.
    pub fn encode_member_with_filter_records(
        &mut self,
        input: &[u8],
        records: &[(Rar29FilterKind, std::ops::Range<usize>)],
    ) -> RarResult<Vec<u8>> {
        if records.is_empty() {
            return self.encode_member(input);
        }
        let mut data = input.to_vec();
        let mut filters = Vec::new();
        for (kind, range) in records {
            for chunk in split_rar29_filter_range(*kind, range.clone()) {
                filters.push(apply_rar29_filter(&mut data, *kind, chunk)?);
            }
        }
        let (packed, transformed) = encode_filtered_member_blocks(
            &data,
            &self.history,
            &filters,
            self.options,
            &mut self.levels,
        )?;
        self.remember(&transformed);
        Ok(packed)
    }

    fn remember(&mut self, input: &[u8]) {
        self.history.extend_from_slice(input);
        let keep_from = self.history.len().saturating_sub(MAX_HISTORY);
        if keep_from != 0 {
            self.history.drain(..keep_from);
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Tests
// ═══════════════════════════════════════════════════════════════════════════

#[cfg(all(test, feature = "parallel"))]
mod parallel_tests;
#[cfg(test)]
mod tests;
