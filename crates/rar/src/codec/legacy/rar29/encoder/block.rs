//! Level-table coding, Huffman code assignment, block analysis and
//! serialisation, and the per-member entry points that split a member into LZ
//! blocks.
//!
//! Ported from the `rars` project (Apache-2.0) `codec/rar29.rs` encode half;
//! see NOTICE and THIRD_PARTY_LICENSES.md.

use super::tokenize::encode_tokens_with_progress;
use super::*;

/// Member size from which a `-mt` member is encoded block-parallel; below it
/// the wave overhead outweighs the analysis.
#[cfg(feature = "parallel")]
pub(in crate::codec::legacy::rar29::encoder) const RAR29_PARALLEL_MEMBER_THRESHOLD: usize =
    1024 * 1024;

/// Multi-threaded member encoding: every 64 KiB block is analyzed concurrently
/// — tokenize + Huffman tables, which is where a large member's time goes
/// (`encode_tokens_with_progress` re-inserts the whole up to 1 MiB window into
/// the match finder per block) — then the blocks are serialized back in order
/// with the sequential outright-vs-delta table decision.
///
/// Analysis never touches the carried `levels` and serialization advances them
/// block by block in the same order, so the output is byte-identical to
/// [`encode_member_blocks`]; only the scheduling differs. Waves of `threads`
/// blocks bound peak memory (each worker holds one block's tokens plus its
/// ~1 MiB finder window) and keep the result deterministic.
#[cfg(feature = "parallel")]
pub(in crate::codec::legacy::rar29::encoder) fn encode_member_blocks_mt(
    input: &[u8],
    history: &[u8],
    options: EncodeOptions,
    block_size: usize,
    levels: &mut [u8; TABLE_COUNT],
    mut progress: Option<&mut dyn FnMut(usize) -> bool>,
) -> RarResult<Vec<u8>> {
    let mut options = options;
    options.block_size = None;
    let history_tail = &history[history.len().saturating_sub(MAX_HISTORY)..];
    let block_count = input.len().div_ceil(block_size).max(1);
    let pool = crate::parallel::compression_pool_scoped(options.threads);
    let wave = pool.current_num_threads().clamp(1, 64);
    let mut out = Vec::new();
    let mut completed = 0usize;
    let mut first = 0usize;
    while first < block_count {
        let last = (first + wave).min(block_count);
        let results = std::sync::Mutex::new((0..last - first).map(|_| None).collect::<Vec<_>>());
        {
            let results_ref = &results;
            pool.scope(|scope| {
                for (slot, k) in (first..last).enumerate() {
                    let start = k * block_size;
                    let end = ((k + 1) * block_size).min(input.len());
                    let chunk = &input[start..end];
                    let window =
                        block_history(history_tail, input, start, options.max_match_distance);
                    scope.spawn(move |_| {
                        let analysis = analyze_block(chunk, &window, 0, options, None);
                        *results_ref
                            .lock()
                            .unwrap()
                            .get_mut(slot)
                            .expect("wave slot") = Some(analysis);
                    });
                }
            });
        }
        let wave_results = std::mem::take(&mut *results.lock().unwrap());
        for (offset, result) in wave_results.into_iter().enumerate() {
            let block_index = first + offset;
            let analysis = result.expect("worker slot filled")?;
            out.extend_from_slice(&serialize_block(
                &analysis,
                &[],
                block_index + 1 < block_count,
                levels,
            )?);
            let chunk_len =
                (((block_index + 1) * block_size).min(input.len())) - (block_index * block_size);
            completed = completed.saturating_add(chunk_len);
            if let Some(cb) = progress.as_deref_mut()
                && !cb(completed)
            {
                return Err(RarError::Cancelled);
            }
        }
        first = last;
    }
    Ok(out)
}

/// Run the multithreaded block encoder when the member is large enough.
#[cfg(feature = "parallel")]
fn encode_large(
    input: &[u8],
    history: &[u8],
    options: EncodeOptions,
    block_size: usize,
    levels: &mut [u8; TABLE_COUNT],
    progress: &mut Option<&mut dyn FnMut(usize) -> bool>,
) -> RarResult<Option<Vec<u8>>> {
    if input.len() < RAR29_PARALLEL_MEMBER_THRESHOLD {
        return Ok(None);
    }
    if crate::tuning::present("RAR_RS_MTTIME") {
        eprintln!(
            "MTTIME rar29 member input={} block={block_size} path=mt",
            input.len()
        );
    }
    let progress: Option<&mut dyn FnMut(usize) -> bool> = match progress {
        Some(inner) => Some(&mut **inner),
        None => None,
    };
    encode_member_blocks_mt(input, history, options, block_size, levels, progress).map(Some)
}

// ═══════════════════════════════════════════════════════════════════════════
//  Level table encoding (Huffman over the 20-symbol level alphabet)
// ═══════════════════════════════════════════════════════════════════════════

/// RAR29's level alphabet: levels are deltas against `base`, repeats use a
/// short (symbol 16, 3 extra bits) and a long form (symbol 17, 7 extra
/// bits), zero runs symbols 18 (3 extra bits) and 19 (7 extra bits).
struct Rar29LevelMap;

impl LevelAlphabet for Rar29LevelMap {
    fn plain(pos: usize, value: u8, base: &[u8]) -> LevelToken {
        LevelToken::plain((value.wrapping_sub(base[pos]) & 0x0f) as usize)
    }

    fn repeat_previous(_value: u8, mut run: usize, out: &mut Vec<LevelToken>) {
        while run != 0 {
            if run >= 11 {
                let mut chunk = run.min(138);
                if matches!(run - chunk, 1 | 2) && chunk >= 14 {
                    chunk -= 3;
                }
                out.push(LevelToken::new(17, 7, (chunk - 11) as u8));
                run -= chunk;
            } else if run >= 3 {
                let chunk = run.min(10);
                out.push(LevelToken::new(16, 3, (chunk - 3) as u8));
                run -= chunk;
            } else {
                break;
            }
        }
    }

    fn zero_run_short(run: usize) -> LevelToken {
        LevelToken::new(18, 3, (run - 3) as u8)
    }

    fn zero_run_long(run: usize) -> LevelToken {
        LevelToken::new(19, 7, (run - 11) as u8)
    }
}

fn encode_table_level_tokens(lengths: &[u8; TABLE_COUNT]) -> Vec<LevelToken> {
    encode_level_tokens_against(lengths, &[0; TABLE_COUNT])
}

fn encode_level_tokens_against(lengths: &[u8], base: &[u8]) -> Vec<LevelToken> {
    encode_core::encode_level_tokens::<Rar29LevelMap>(lengths, base)
}

fn level_tokens_bit_cost(tokens: &[LevelToken]) -> usize {
    let lengths = level_code_lengths(tokens);
    tokens
        .iter()
        .map(|token| usize::from(lengths[token.symbol]) + usize::from(token.extra_bits))
        .sum()
}

/// Huffman-code-lengths for the 20-symbol level alphabet, weighted by usage.
fn level_code_lengths(tokens: &[LevelToken]) -> [u8; LEVEL_COUNT] {
    let mut frequencies = [0usize; LEVEL_COUNT];
    for token in tokens {
        frequencies[token.symbol] += 1;
    }
    // Single symbol in play: flat 1-bit code with a phantom so the table is
    // complete (strict readers reject a table with one branch and an empty
    // sibling).
    if frequencies.iter().filter(|&&count| count != 0).count() <= 1 {
        let mut lengths = [0u8; LEVEL_COUNT];
        for (symbol, &count) in frequencies.iter().enumerate() {
            lengths[symbol] = u8::from(count != 0);
        }
        // Pad with a phantom length-1 code.
        let used = lengths.iter().position(|&l| l != 0).unwrap_or(0);
        let phantom = if used == 0 { 1 } else { 0 };
        if phantom < LEVEL_COUNT {
            lengths[phantom] = 1;
        }
        return lengths;
    }
    // Build optimal Huffman lengths, capped at 15 bits (the 4-bit per-length
    // cap in the block header).
    let mut lengths = [0u8; LEVEL_COUNT];
    lengths.copy_from_slice(
        &crate::codec::primitives::huffman::build_code_lengths_from_freqs(
            &frequencies.iter().map(|&f| f as u32).collect::<Vec<_>>(),
            15,
        ),
    );
    lengths
}

// ═══════════════════════════════════════════════════════════════════════════
//  Canonical Huffman codes — reuse the shared huffman::EncodeTable
// ═══════════════════════════════════════════════════════════════════════════

/// Look up the canonical (code, length) for `symbol`, rejecting a zero-length
/// (unused) symbol so a silently-empty write can never corrupt the stream.
fn encode_code(table: &EncodeTable, symbol: usize) -> RarResult<(u32, u8)> {
    let len = table.lengths[symbol];
    if len == 0 {
        return Err(enc_err("missing Huffman code for emitted symbol"));
    }
    Ok((table.codes[symbol], len))
}

// ═══════════════════════════════════════════════════════════════════════════
//  Block-level encode — the heart of the encoder
// ═══════════════════════════════════════════════════════════════════════════

/// Everything about one LZ block that the block-independent analysis derives
/// up front: the parsed token stream (what gets bit-written) and the four
/// Huffman code-length tables implied by its frequency distribution. Only the
/// table-serialization choice (outright vs. delta against the previous
/// block's carried levels) and the byte emission need the sequential chain
/// state, so blocks of one member can be analyzed in parallel and serialized
/// back in order without changing a single output byte.
pub(super) struct BlockAnalysis {
    tokens: Vec<EncodeToken>,
    table_lengths: [u8; TABLE_COUNT],
}

/// Parse `input` against `history` into tokens and derive the Huffman code
/// lengths they imply. Nothing here touches cross-block state (the
/// [`EncoderMatchState`] used for frequency counting starts fresh per block,
/// exactly as [`encode_tokens_with_progress`] does), so this is the unit of
/// work the multithreaded path parallelizes across blocks.
pub(super) fn analyze_block(
    input: &[u8],
    history: &[u8],
    filter_count: usize,
    options: EncodeOptions,
    progress: Option<&mut dyn FnMut(usize) -> bool>,
) -> RarResult<BlockAnalysis> {
    let clock = crate::tuning::present("RAR_RS_MTTIME");
    let tokens = encode_tokens_with_progress(input, history, options, progress)?;
    let counted = std::time::Instant::now();
    let analysis = analyze_tokens(tokens, filter_count)?;
    if clock {
        eprintln!(
            "MTTIME rar29 analyze-block bytes={} tables={}us",
            input.len(),
            counted.elapsed().as_micros()
        );
    }
    Ok(analysis)
}

/// [`analyze_block`] for a token stream the caller already produced — the
/// member-wide-finder path tokenises each block itself.
fn analyze_tokens(tokens: Vec<EncodeToken>, filter_count: usize) -> RarResult<BlockAnalysis> {
    let table_lengths = build_block_table_lengths(&tokens, filter_count)?;
    Ok(BlockAnalysis {
        tokens,
        table_lengths,
    })
}

/// Frequency-count the token stream and build the four Huffman code-length
/// tables. `filter_count` pre-multiplies the symbol-257 slot by the number of
/// VM filter records this block announces at its head.
fn build_block_table_lengths(
    tokens: &[EncodeToken],
    filter_count: usize,
) -> RarResult<[u8; TABLE_COUNT]> {
    // ── Count frequencies ────────────────────────────────────────────────
    let mut main_frequencies = vec![0usize; MAIN_COUNT];
    let mut offset_frequencies = vec![0usize; OFFSET_COUNT];
    let mut low_offset_frequencies = [0usize; LOW_OFFSET_COUNT];
    let mut length_frequencies = [0usize; LENGTH_COUNT];
    main_frequencies[257] += filter_count;
    let mut match_state = EncoderMatchState::default();
    for token in tokens {
        match *token {
            EncodeToken::Literal(byte) => {
                main_frequencies[byte as usize] += 1;
            }
            EncodeToken::Match { length, offset } => {
                let encoded = match_state.encode_match(length, offset)?;
                match encoded {
                    EncodedMatch::LastLengthRepeat => {
                        main_frequencies[258] += 1;
                    }
                    EncodedMatch::RepeatOffset {
                        index, length_slot, ..
                    } => {
                        main_frequencies[259 + index] += 1;
                        length_frequencies[length_slot] += 1;
                    }
                    EncodedMatch::Fresh {
                        length_slot,
                        offset_slot,
                        offset_extra,
                        ..
                    } => {
                        main_frequencies[271 + length_slot] += 1;
                        offset_frequencies[offset_slot] += 1;
                        if offset_slot > 9 {
                            low_offset_frequencies[offset_extra & 0x0f] += 1;
                        }
                    }
                    EncodedMatch::Short { index, .. } => {
                        main_frequencies[263 + index] += 1;
                    }
                }
                if matches!(encoded, EncodedMatch::Short { .. }) {
                    match_state.remember_short(offset);
                } else {
                    match_state.remember(length, offset);
                }
            }
        }
    }
    main_frequencies[256] += 1; // end-of-block

    // ── Build Huffman code lengths ───────────────────────────────────────
    let mut table_lengths = [0u8; TABLE_COUNT];
    if low_offset_frequencies
        .iter()
        .all(|&frequency| frequency == 0)
    {
        low_offset_frequencies[0] = 1;
    }
    let main_lengths = crate::codec::primitives::huffman::build_code_lengths_from_freqs(
        &main_frequencies
            .iter()
            .map(|&f| f as u32)
            .collect::<Vec<_>>(),
        15,
    );
    let offset_lengths = crate::codec::primitives::huffman::build_code_lengths_from_freqs(
        &offset_frequencies
            .iter()
            .map(|&f| f as u32)
            .collect::<Vec<_>>(),
        15,
    );
    let low_offset_lengths = crate::codec::primitives::huffman::build_code_lengths_from_freqs(
        &low_offset_frequencies
            .iter()
            .map(|&f| f as u32)
            .collect::<Vec<_>>(),
        15,
    );
    let length_lengths = crate::codec::primitives::huffman::build_code_lengths_from_freqs(
        &length_frequencies
            .iter()
            .map(|&f| f as u32)
            .collect::<Vec<_>>(),
        15,
    );
    table_lengths[..MAIN_COUNT].copy_from_slice(&main_lengths);
    table_lengths[MAIN_COUNT..MAIN_COUNT + OFFSET_COUNT].copy_from_slice(&offset_lengths);
    table_lengths[MAIN_COUNT + OFFSET_COUNT..MAIN_COUNT + OFFSET_COUNT + LOW_OFFSET_COUNT]
        .copy_from_slice(&low_offset_lengths);
    table_lengths[MAIN_COUNT + OFFSET_COUNT + LOW_OFFSET_COUNT..].copy_from_slice(&length_lengths);
    Ok(table_lengths)
}

/// Serialize one analyzed block to bytes: decide outright vs. delta table
/// encoding against the carried `previous_levels` (the single cross-block
/// dependency), build the canonical codes and bit-write the block. Advancing
/// `previous_levels` here keeps the state a reader holds in lockstep with the
/// keep/delta bit a later block picks.
pub(super) fn serialize_block(
    analysis: &BlockAnalysis,
    initial_filters: &[Vec<u8>],
    more_blocks_follow: bool,
    previous_levels: &mut [u8; TABLE_COUNT],
) -> RarResult<Vec<u8>> {
    let clock = crate::tuning::present("RAR_RS_MTTIME");
    let started = std::time::Instant::now();
    let BlockAnalysis {
        table_lengths,
        tokens,
    } = analysis;

    // ── Table serialization: outright vs. delta against previous ──────────
    let outright = encode_table_level_tokens(table_lengths);
    let against_previous = encode_level_tokens_against(table_lengths, previous_levels);
    let keep_previous_tables =
        level_tokens_bit_cost(&against_previous) < level_tokens_bit_cost(&outright);
    let level_tokens = if keep_previous_tables {
        against_previous
    } else {
        outright
    };
    *previous_levels = *table_lengths;

    // ── Build canonical codes (shared EncodeTable) ─────────────────────
    let level_lengths_arr = level_code_lengths(&level_tokens);
    let level_codes = EncodeTable::new(&level_lengths_arr);
    let main_codes = EncodeTable::new(&table_lengths[..MAIN_COUNT]);
    let offset_codes = EncodeTable::new(&table_lengths[MAIN_COUNT..MAIN_COUNT + OFFSET_COUNT]);
    let low_offset_codes = EncodeTable::new(
        &table_lengths[MAIN_COUNT + OFFSET_COUNT..MAIN_COUNT + OFFSET_COUNT + LOW_OFFSET_COUNT],
    );
    let length_codes =
        EncodeTable::new(&table_lengths[MAIN_COUNT + OFFSET_COUNT + LOW_OFFSET_COUNT..]);

    // ── Serialize ────────────────────────────────────────────────────────
    let mut bits = BitWriter::new();
    bits.write_bits(false as u32, 1); // LZ block (not PPMd)
    bits.write_bits(keep_previous_tables as u32, 1);
    for &len in &level_lengths_arr {
        bits.write_bits(len as u32, 4);
    }
    for token in &level_tokens {
        let (code, cl) = encode_code(&level_codes, token.symbol)?;
        bits.write_bits(code, cl);
        if token.extra_bits != 0 {
            bits.write_bits(token.extra_value as u32, token.extra_bits);
        }
    }

    // ── VM filter records (main symbol 257) ─────────────────────────────
    // Announced at the head of the block whose range they start in, before
    // any token, so the decoder has them queued when the range arrives.
    for filter in initial_filters {
        let (code, cl) = encode_code(&main_codes, 257)?;
        bits.write_bits(code, cl);
        for &byte in filter {
            bits.write_bits(u32::from(byte), 8);
        }
    }

    let tables_us = started.elapsed().as_micros();
    let tokens_started = std::time::Instant::now();

    // ── Write tokens ─────────────────────────────────────────────────────
    let mut match_state = EncoderMatchState::default();
    for token in tokens {
        match *token {
            EncodeToken::Literal(byte) => {
                let (code, cl) = encode_code(&main_codes, byte as usize)?;
                bits.write_bits(code, cl);
            }
            EncodeToken::Match { length, offset } => {
                let encoded = match_state.encode_match(length, offset)?;
                match encoded {
                    EncodedMatch::LastLengthRepeat => {
                        let (code, cl) = encode_code(&main_codes, 258)?;
                        bits.write_bits(code, cl);
                    }
                    EncodedMatch::RepeatOffset {
                        index,
                        length_slot,
                        length_extra,
                    } => {
                        let (code, cl) = encode_code(&main_codes, 259 + index)?;
                        bits.write_bits(code, cl);
                        let (length_code, length_cl) = encode_code(&length_codes, length_slot)?;
                        bits.write_bits(length_code, length_cl);
                        if LENGTH_BITS[length_slot] != 0 {
                            bits.write_bits(length_extra as u32, LENGTH_BITS[length_slot]);
                        }
                    }
                    EncodedMatch::Fresh {
                        length_slot,
                        length_extra,
                        offset_slot,
                        offset_extra,
                    } => {
                        let (code, cl) = encode_code(&main_codes, 271 + length_slot)?;
                        bits.write_bits(code, cl);
                        if LENGTH_BITS[length_slot] != 0 {
                            bits.write_bits(length_extra as u32, LENGTH_BITS[length_slot]);
                        }
                        let (offset, offset_cl) = encode_code(&offset_codes, offset_slot)?;
                        bits.write_bits(offset, offset_cl);
                        if offset_slot > 9 {
                            let offset_bits = OFFSET_BITS[offset_slot];
                            if offset_bits > 4 {
                                bits.write_bits((offset_extra >> 4) as u32, offset_bits - 4);
                            }
                            let (low_offset, low_offset_cl) =
                                encode_code(&low_offset_codes, offset_extra & 0x0f)?;
                            bits.write_bits(low_offset, low_offset_cl);
                        } else if OFFSET_BITS[offset_slot] != 0 {
                            bits.write_bits(offset_extra as u32, OFFSET_BITS[offset_slot]);
                        }
                    }
                    EncodedMatch::Short { index, extra } => {
                        let (code, cl) = encode_code(&main_codes, 263 + index)?;
                        bits.write_bits(code, cl);
                        if SHORT_BITS[index] != 0 {
                            bits.write_bits(extra as u32, SHORT_BITS[index]);
                        }
                    }
                }
                if matches!(encoded, EncodedMatch::Short { .. }) {
                    match_state.remember_short(offset);
                } else {
                    match_state.remember(length, offset);
                }
            }
        }
    }

    // ── End-of-block ─────────────────────────────────────────────────────
    let (end_code, end_cl) = encode_code(&main_codes, 256)?;
    bits.write_bits(end_code, end_cl);
    // The terminator: one bit saying "another table follows" (true for
    // intermediate blocks), or (false, true) to end the member (the reader
    // carries the true into its solid-chain state).
    if more_blocks_follow {
        bits.write_bits(true as u32, 1);
    } else {
        bits.write_bits(false as u32, 1);
        bits.write_bits(true as u32, 1);
    }
    let packed = bits.into_bytes();
    if clock {
        eprintln!(
            "MTTIME rar29 serialize-block bytes={} tokens={} tables={tables_us}us write={}us",
            packed.len(),
            tokens.len(),
            tokens_started.elapsed().as_micros()
        );
    }
    Ok(packed)
}

/// Encode one LZ block (or a single-block member when `more_blocks_follow` is
/// false).
pub(super) fn encode_member_inner(
    input: &[u8],
    history: &[u8],
    initial_filters: &[Vec<u8>],
    options: EncodeOptions,
    more_blocks_follow: bool,
    previous_levels: &mut [u8; TABLE_COUNT],
    progress: Option<&mut dyn FnMut(usize) -> bool>,
) -> RarResult<Vec<u8>> {
    let clock = crate::tuning::present("RAR_RS_MTTIME");
    let started = std::time::Instant::now();
    let analysis = analyze_block(input, history, initial_filters.len(), options, progress)?;
    let analyze_ms = started.elapsed().as_millis();
    let encode_started = std::time::Instant::now();
    let serialized = serialize_block(
        &analysis,
        initial_filters,
        more_blocks_follow,
        previous_levels,
    );
    if clock {
        eprintln!(
            "MTTIME rar29 block input={} analyze={analyze_ms}ms serialize={}ms",
            input.len(),
            encode_started.elapsed().as_millis()
        );
    }
    serialized
}

// ═══════════════════════════════════════════════════════════════════════════
//  Multi-block splitting
// ═══════════════════════════════════════════════════════════════════════════

pub(super) fn encode_member_with_options_impl(
    input: &[u8],
    history: &[u8],
    options: EncodeOptions,
    levels: &mut [u8; TABLE_COUNT],
    progress: Option<&mut dyn FnMut(usize) -> bool>,
) -> RarResult<Vec<u8>> {
    if let Some(block_size) = options
        .block_size
        .filter(|&size| size != 0 && input.len() > size)
    {
        return encode_member_blocks(input, history, options, block_size, levels, progress);
    }
    encode_member_inner(input, history, &[], options, false, levels, progress)
}

pub(super) fn encode_member_blocks(
    input: &[u8],
    history: &[u8],
    mut options: EncodeOptions,
    block_size: usize,
    levels: &mut [u8; TABLE_COUNT],
    mut progress: Option<&mut dyn FnMut(usize) -> bool>,
) -> RarResult<Vec<u8>> {
    #[cfg(feature = "parallel")]
    if let Some(out) = encode_large(input, history, options, block_size, levels, &mut progress)? {
        return Ok(out);
    }
    if crate::tuning::present("RAR_RS_MTTIME") {
        eprintln!(
            "MTTIME rar29 member input={} block={block_size} path=serial",
            input.len()
        );
    }
    options.block_size = None;
    let mut out = Vec::new();
    let mut local_history = history[history.len().saturating_sub(MAX_HISTORY)..].to_vec();
    let mut completed = 0usize;
    let block_count = input.chunks(block_size).count();
    for (index, chunk) in input.chunks(block_size).enumerate() {
        let mut chunk_progress = |position: usize| {
            progress
                .as_deref_mut()
                .is_none_or(|report| report(completed.saturating_add(position)))
        };
        out.extend_from_slice(&encode_member_inner(
            chunk,
            &local_history,
            &[],
            options,
            index + 1 < block_count,
            levels,
            Some(&mut chunk_progress),
        )?);
        completed = completed.saturating_add(chunk.len());
        local_history.extend_from_slice(chunk);
        let keep_from = local_history.len().saturating_sub(MAX_HISTORY);
        if keep_from != 0 {
            local_history.drain(..keep_from);
        }
    }
    Ok(out)
}

/// Fill `buf` from `reader` until full or EOF; returns the number of bytes
/// read. Used by the streaming encoder, which never holds the whole input.
pub(super) fn read_block<R: std::io::Read>(reader: &mut R, buf: &mut [u8]) -> RarResult<usize> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(RarError::Io(error)),
        }
    }
    Ok(filled)
}

// ═══════════════════════════════════════════════════════════════════════════
//  Multi-block parallelism (feature `parallel`)
// ═══════════════════════════════════════════════════════════════════════════
/// Members at least this large route through the block-parallel encoder: the
/// write pipeline already holds the whole member in memory, and at 64 KiB per
/// block the parse now outweighs the pool/scope overhead. Below this the
/// sequential path is used unchanged.
///
/// 64 MiB kept a 13.9 MB member on the serial path entirely, where every block
/// pays a full 4 MB history insert and only one core tokenises: `-ma4 -m1` took
/// 5.7 s against WinRAR's 0.11 s. The parallel path only overlaps tokenising —
/// the code-length tables still chain block to block in order — so the archive
/// is unchanged; 1 MiB is where the pool starts paying for itself.
/// The exact history window the sequential path hands the tokeniser for the
/// block starting at `block_start`: the last
/// `min(max_distance, |history_tail| + block_start)` bytes of the reader's
/// combined `history_tail ++ input[..block_start]`. `Cow` keeps the common
/// case a borrow straight out of `input`; only blocks whose window straddles
/// the history/input boundary (the first megabytes of a member that follows a
/// carried/solid window) copy the few straddling bytes.
pub(super) fn block_history<'a>(
    history_tail: &'a [u8],
    input: &'a [u8],
    block_start: usize,
    max_distance: usize,
) -> std::borrow::Cow<'a, [u8]> {
    let h0 = history_tail.len();
    let combined_end = h0 + block_start;
    let keep = combined_end.min(max_distance);
    if keep == 0 {
        return std::borrow::Cow::Borrowed(&[]);
    }
    let lo = combined_end - keep;
    if combined_end <= h0 {
        std::borrow::Cow::Borrowed(&history_tail[lo..combined_end])
    } else if lo >= h0 {
        std::borrow::Cow::Borrowed(&input[(lo - h0)..block_start])
    } else {
        let mut buf = Vec::with_capacity(keep);
        buf.extend_from_slice(&history_tail[lo..h0]);
        buf.extend_from_slice(&input[..block_start]);
        std::borrow::Cow::Owned(buf)
    }
}
