//! RAR 2.x (unp_ver 20/26) LZSS+Huffman encoder — write-side counterpart of
//! [`super::rar20`].
//!
//! Ported from the encode half of the `rars` project (Apache-2.0)
//! `codec/rar20.rs` `Unpack20Encoder`.  Produces the RAR2-family compressed
//! block stream (member blocks incl. header words), not the FILE_HEAD; the
//! write pipeline handles headers, encryption, and multi-volume splitting.
//!
//! Audio blocks are emitted verbatim like rars.

use std::io::{Read, Write};

use crate::codec::common::bitstream::BitWriter;
use crate::codec::common::huffman::build_code_lengths_from_freqs;
use crate::codec::legacy::encode_core::{
    self, LENGTH_BASES, LENGTH_BITS, LENGTH_COUNT, LevelAlphabet, LevelToken, SHORT_BITS,
    match_length_adjustment, push_old_offset,
};
use crate::codec::legacy::rar20::MAX_HISTORY;
use crate::error::{RarError, RarResult};

/// Least member size encoded as independent LZ blocks so the block analyses can
/// run on the compression pool. Below it the whole member is one block.
#[cfg(feature = "parallel")]
const RAR20_PARALLEL_MEMBER_THRESHOLD: usize = 4 * 1024 * 1024;

/// Bytes per block in the blocked encoder. Each block repeats the flat table
/// header, so it is larger than the 64 KiB streaming window.
#[cfg(feature = "parallel")]
const RAR20_MT_BLOCK_SIZE: usize = 2 * 1024 * 1024;

/// One block's tokens and flat table, produced independently of every other
/// block: the repeat-offset state starts fresh per block, so the block only
/// references offsets it pushes itself. (The decoder's `old_offsets` ring
/// carries across the block boundary, but a slot the block did not fill holds
/// a stale value it never reads — the same reasoning the RAR29 block MT relies
/// on.)
#[cfg(feature = "parallel")]
struct BlockAnalysis {
    tokens: Vec<EncodeToken>,
}

/// Tokenize one block against `history` with a fresh repeat-offset state. The
/// table is built and the block written later, in order (see
/// [`serialize_block`]), so this is the independent unit the pool runs.
#[cfg(feature = "parallel")]
fn analyze_block(block: &[u8], history: &[u8], options: EncodeOptions) -> RarResult<BlockAnalysis> {
    let mut state = ParseState::default();
    let tokens = encode_tokens_with_state(block, history, options, None, None, &mut state)?;
    Ok(BlockAnalysis { tokens })
}

/// Build one block's table over the tokens (plus the `EndOfBlock` 269 between
/// blocks) and append a fresh header + that table + the tokens. The table must
/// cover 269, so it is computed here where `is_last` is known.
#[cfg(feature = "parallel")]
fn serialize_block(
    bits: &mut BitWriter,
    analysis: &BlockAnalysis,
    is_last: bool,
    table: FixedEncodeTable,
) -> RarResult<()> {
    let mut tokens = Vec::with_capacity(analysis.tokens.len() + 1);
    tokens.extend_from_slice(&analysis.tokens);
    if !is_last {
        tokens.push(EncodeToken::EndOfBlock);
    }
    let table_lengths = table_lengths_for_tokens(&tokens, Some(table))?;
    write_lz_block(bits, &tokens, &table_lengths, true)
}

/// Route large members through the block-parallel encoder.
#[cfg(feature = "parallel")]
fn encode_large(
    encoder: &mut Unpack20Encoder,
    input: &[u8],
    table: FixedEncodeTable,
) -> RarResult<Option<Vec<u8>>> {
    if input.len() < RAR20_PARALLEL_MEMBER_THRESHOLD {
        return Ok(None);
    }
    let threads = crate::parallel::compression_threads_scoped(encoder.options.threads);
    let packed = encode_member_blocks(input, &encoder.history, encoder.options, table, threads)?;
    encoder.remember(input);
    Ok(Some(packed))
}

/// Encode `input` as independent blocks (`threads > 1` analyses them on the
/// compression pool, `threads <= 1` runs them one at a time), then write every
/// block in order into one bit stream. Both paths produce identical bytes: a
/// block only reads `history ++ input[..start]` and its own fresh repeat state.
#[cfg(feature = "parallel")]
fn encode_member_blocks(
    input: &[u8],
    history: &[u8],
    options: EncodeOptions,
    table: FixedEncodeTable,
    threads: usize,
) -> RarResult<Vec<u8>> {
    let mut combined = Vec::with_capacity(history.len() + input.len());
    combined.extend_from_slice(history);
    combined.extend_from_slice(input);
    let hist_len = history.len();
    let block_size = RAR20_MT_BLOCK_SIZE.max(1);
    let block_count = input.len().div_ceil(block_size).max(1);
    let analyze_at = |k: usize| {
        let start = hist_len + k * block_size;
        let end = (hist_len + (k + 1) * block_size).min(combined.len());
        analyze_block(&combined[start..end], &combined[..start], options)
    };
    let analyses: Vec<BlockAnalysis> = if threads <= 1 {
        (0..block_count)
            .map(analyze_at)
            .collect::<RarResult<Vec<_>>>()?
    } else {
        crate::parallel::compression_pool_scoped(threads).install(|| {
            use rayon::prelude::*;
            (0..block_count)
                .into_par_iter()
                .map(analyze_at)
                .collect::<RarResult<Vec<_>>>()
        })?
    };
    let mut bits = BitWriter::default();
    for (k, analysis) in analyses.iter().enumerate() {
        serialize_block(&mut bits, analysis, k + 1 == block_count, table)?;
    }
    Ok(bits.into_bytes())
}

// ═══════════════════════════════════════════════════════════════════════════
//  table_lengths_for_tokens
// ═══════════════════════════════════════════════════════════════════════════

// ── Table geometry ─────────────────────────────────────────────────────────

const MAIN_COUNT: usize = 298;
const OFFSET_COUNT: usize = 48;
const LEVEL_COUNT: usize = 19;
const TABLE_COUNT: usize = MAIN_COUNT + OFFSET_COUNT + LENGTH_COUNT;
const AUDIO_COUNT: usize = 257;
const MAX_CHANNELS: usize = 4;

const OFFSET_BASES: [usize; OFFSET_COUNT] = [
    0, 1, 2, 3, 4, 6, 8, 12, 16, 24, 32, 48, 64, 96, 128, 192, 256, 384, 512, 768, 1024, 1536,
    2048, 3072, 4096, 6144, 8192, 12288, 16384, 24576, 32768, 49152, 65536, 98304, 131072, 196608,
    262144, 327680, 393216, 458752, 524288, 589824, 655360, 720896, 786432, 851968, 917504, 983040,
];
const OFFSET_BITS: [u8; OFFSET_COUNT] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13, 14, 14, 15, 15, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16,
];
const MAX_ENCODER_MATCH_OFFSET: usize = MAX_HISTORY;
const MAX_ENCODER_MATCH_LENGTH: usize = 258;
const MAX_MATCH_CANDIDATES: usize = 256;

// ── Error helper ───────────────────────────────────────────────────────────

fn enc_err(msg: &'static str) -> RarError {
    RarError::format(format!("RAR 2.0 encoder: {msg}"))
}

// ═══════════════════════════════════════════════════════════════════════════
//  EncodeOptions
// ═══════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct EncodeOptions {
    pub max_match_candidates: usize,
    pub max_match_distance: usize,
    pub lazy_matching: bool,
    pub lazy_lookahead: usize,
    /// Parse by shortest path rather than greedily. Costs several times the
    /// encode time, so it belongs at the top of the level ladder.
    pub optimal_parse: bool,
    pub try_audio: bool,
    /// Worker count this member may use, mirroring the RAR29 option: `0`
    /// means the process-global compression setting applies.
    pub threads: usize,
}

impl EncodeOptions {
    pub const fn new(max_match_candidates: usize) -> Self {
        Self {
            max_match_candidates,
            max_match_distance: MAX_ENCODER_MATCH_OFFSET,
            lazy_matching: false,
            lazy_lookahead: 1,
            optimal_parse: false,
            try_audio: true,
            threads: 0,
        }
    }

    /// Bound this member's block wave to the archive's worker count.
    #[must_use]
    pub const fn with_threads(mut self, threads: usize) -> Self {
        self.threads = threads;
        self
    }

    pub const fn with_lazy_matching(mut self, enabled: bool) -> Self {
        self.lazy_matching = enabled;
        self
    }

    pub const fn with_optimal_parse(mut self, enabled: bool) -> Self {
        self.optimal_parse = enabled;
        self
    }

    pub const fn with_lazy_lookahead(mut self, bytes: usize) -> Self {
        self.lazy_lookahead = bytes;
        self
    }

    pub const fn with_try_audio(mut self, enabled: bool) -> Self {
        self.try_audio = enabled;
        self
    }
}

impl Default for EncodeOptions {
    fn default() -> Self {
        Self::new(MAX_MATCH_CANDIDATES)
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Unpack20Encoder
// ═══════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Default)]
pub struct Unpack20Encoder {
    history: Vec<u8>,
    table: Option<FixedEncodeTable>,
    options: EncodeOptions,
}

impl Unpack20Encoder {
    pub fn with_options(options: EncodeOptions) -> Self {
        Self {
            history: Vec::new(),
            table: None,
            options,
        }
    }

    pub fn encode_member(&mut self, input: &[u8]) -> RarResult<Vec<u8>> {
        self.encode_member_inner(input, None)
    }

    fn encode_member_inner(
        &mut self,
        input: &[u8],
        progress: Option<&mut dyn FnMut(usize) -> bool>,
    ) -> RarResult<Vec<u8>> {
        if input.is_empty() {
            return Ok(Vec::new());
        }
        let table = match self.table {
            Some(table) => table,
            None => {
                let table = FixedEncodeTable::new()?;
                self.table = Some(table);
                table
            }
        };
        #[cfg(feature = "parallel")]
        if let Some(packed) = encode_large(self, input, table)? {
            return Ok(packed);
        }
        let packed = encode_member(input, &self.history, Some(table), self.options, progress)?;
        self.remember(input);
        Ok(packed)
    }

    fn remember(&mut self, input: &[u8]) {
        self.history.extend_from_slice(input);
        let keep_from = self
            .history
            .len()
            .saturating_sub(self.options.max_match_distance);
        if keep_from != 0 {
            self.history.drain(..keep_from);
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Free functions
// ═══════════════════════════════════════════════════════════════════════════

pub fn unpack20_encode_literals_with_options(
    input: &[u8],
    options: EncodeOptions,
) -> RarResult<Vec<u8>> {
    encode_member(input, &[], None, options, None)
}

pub fn unpack20_encode_auto(input: &[u8]) -> RarResult<Vec<u8>> {
    unpack20_encode_auto_with_options(input, EncodeOptions::default())
}

pub fn unpack20_encode_auto_with_options(
    input: &[u8],
    options: EncodeOptions,
) -> RarResult<Vec<u8>> {
    let lz = unpack20_encode_literals_with_options(input, options)?;
    let mut best = lz;
    if options.try_audio {
        for channels in 1..=MAX_CHANNELS {
            if input.len() < channels * 64 {
                continue;
            }
            let audio = encode_audio_member(input, channels)?;
            if audio.len() < best.len() {
                best = audio;
            }
        }
    }
    Ok(best)
}

// ═══════════════════════════════════════════════════════════════════════════
//  encode_member (top-level)
// ═══════════════════════════════════════════════════════════════════════════

fn encode_member(
    input: &[u8],
    history: &[u8],
    fixed_table: Option<FixedEncodeTable>,
    options: EncodeOptions,
    mut progress: Option<&mut dyn FnMut(usize) -> bool>,
) -> RarResult<Vec<u8>> {
    if input.is_empty() {
        return Ok(Vec::new());
    }

    let tokens = match progress.as_mut() {
        Some(report) => {
            encode_tokens_with_progress(input, history, options, None, Some(&mut **report))?
        }
        None => encode_tokens_with_progress(input, history, options, None, None)?,
    };
    let table_lengths = table_lengths_for_tokens(&tokens, fixed_table)?;
    let packed = encode_member_with_tables(&tokens, history, fixed_table, &table_lengths)?;
    if fixed_table.is_some() {
        return Ok(packed);
    }

    // Re-parse against the prices the first pass implies, then again against
    // the prices that produced. A greedy parse has converged by the first
    // re-parse and a second buys 0.02%, but the shortest-path parse is far more
    // sensitive to its prices and a second pass is worth 0.12% to it.
    let refinements = if options.optimal_parse { 2 } else { 1 };
    let mut best_tokens = tokens;
    let mut best_table = table_lengths;
    let mut best_packed = packed;
    for _ in 0..refinements {
        let cost_model = CostModel::new(&best_table);
        let next_tokens = match progress.as_mut() {
            Some(report) => encode_tokens_with_progress(
                input,
                history,
                options,
                Some(&cost_model),
                Some(&mut **report),
            )?,
            None => encode_tokens_with_progress(input, history, options, Some(&cost_model), None)?,
        };
        if next_tokens == best_tokens {
            break;
        }
        let next_table = table_lengths_for_tokens(&next_tokens, fixed_table)?;
        let next_packed =
            encode_member_with_tables(&next_tokens, history, fixed_table, &next_table)?;
        if next_packed.len() >= best_packed.len() {
            break;
        }
        best_tokens = next_tokens;
        best_table = next_table;
        best_packed = next_packed;
    }
    Ok(best_packed)
}

// ═══════════════════════════════════════════════════════════════════════════
//  Blocked member encoding (multi-threaded)
// ═══════════════════════════════════════════════════════════════════════════

fn table_lengths_for_tokens(
    tokens: &[EncodeToken],
    fixed_table: Option<FixedEncodeTable>,
) -> RarResult<[u8; TABLE_COUNT]> {
    let mut main_frequencies = [0usize; MAIN_COUNT];
    let mut offset_frequencies = [0usize; OFFSET_COUNT];
    let mut length_frequencies = [0usize; LENGTH_COUNT];
    for token in tokens {
        match *token {
            EncodeToken::Literal(byte) => main_frequencies[byte as usize] += 1,
            EncodeToken::RepeatLast => main_frequencies[256] += 1,
            EncodeToken::OldOffset {
                index,
                length,
                offset,
            } => {
                main_frequencies[257 + index] += 1;
                let (slot, _) = old_length_slot_for_match(length, offset)?;
                length_frequencies[slot] += 1;
            }
            EncodeToken::ShortOffset { offset } => {
                let (slot, _) = short_slot_for_match(offset)?;
                main_frequencies[261 + slot] += 1;
            }
            EncodeToken::Match { length, offset } => {
                let encoded_length = length
                    .checked_sub(match_length_adjustment(offset))
                    .ok_or(enc_err("adjusted match length underflows"))?;
                let (slot, _) = length_slot_for_match(encoded_length)?;
                main_frequencies[270 + slot] += 1;
                let (offset_slot, _) = offset_slot_for_match(offset)?;
                offset_frequencies[offset_slot] += 1;
            }
            EncodeToken::EndOfBlock => main_frequencies[269] += 1,
        }
    }
    let mut table_lengths = [0u8; TABLE_COUNT];
    let literal_len = if let Some(table) = fixed_table {
        table.length
    } else {
        let main_symbol_count = main_frequencies
            .iter()
            .filter(|&&frequency| frequency != 0)
            .count()
            + offset_frequencies
                .iter()
                .filter(|&&frequency| frequency != 0)
                .count()
            + length_frequencies
                .iter()
                .filter(|&&frequency| frequency != 0)
                .count();
        literal_code_len(main_symbol_count)?
    };

    if fixed_table.is_some() {
        for len in &mut table_lengths[..256] {
            *len = literal_len;
        }
        table_lengths[256] = literal_len;
        // Symbol 269 is the LZ end-of-block marker; only the windowed encoder
        // emits it. Giving it a code just when it appears keeps the
        // single-block output bit-identical.
        if main_frequencies[269] != 0 {
            table_lengths[269] = literal_len;
        }
        for len in &mut table_lengths[270..270 + LENGTH_COUNT] {
            *len = literal_len;
        }
        for len in &mut table_lengths[257..269] {
            *len = literal_len;
        }
        for len in &mut table_lengths[MAIN_COUNT..MAIN_COUNT + OFFSET_COUNT] {
            *len = literal_len;
        }
        for len in &mut table_lengths[MAIN_COUNT + OFFSET_COUNT..TABLE_COUNT] {
            *len = literal_len;
        }
    } else {
        table_lengths[..MAIN_COUNT]
            .copy_from_slice(&validated_lengths_for_frequencies(&main_frequencies, 15));
        table_lengths[MAIN_COUNT..MAIN_COUNT + OFFSET_COUNT]
            .copy_from_slice(&validated_lengths_for_frequencies(&offset_frequencies, 15));
        table_lengths[MAIN_COUNT + OFFSET_COUNT..TABLE_COUNT]
            .copy_from_slice(&validated_lengths_for_frequencies(&length_frequencies, 15));
    }
    Ok(table_lengths)
}

// ═══════════════════════════════════════════════════════════════════════════
//  encode_member_with_tables
// ═══════════════════════════════════════════════════════════════════════════

fn encode_member_with_tables(
    tokens: &[EncodeToken],
    history: &[u8],
    fixed_table: Option<FixedEncodeTable>,
    table_lengths: &[u8; TABLE_COUNT],
) -> RarResult<Vec<u8>> {
    let mut bits = BitWriter::default();
    write_lz_block(
        &mut bits,
        tokens,
        table_lengths,
        fixed_table.is_none() || history.is_empty(),
    )?;
    Ok(bits.into_bytes())
}

/// Minimum interface the block writer needs: append `n` bits of `value`
/// (MSB-first). Implemented by the in-memory [`BitWriter`] and by
/// [`StreamingBitSink`], which flushes whole bytes so a streamed member never
/// holds its packed output.
trait BitSink {
    fn write_bits(&mut self, value: u32, n: u8);
}

impl BitSink for BitWriter {
    fn write_bits(&mut self, value: u32, n: u8) {
        BitWriter::write_bits(self, value, n);
    }
}

/// Append one LZ block to `sink`: the optional block header + level table, then
/// the token stream. `with_header` writes a fresh block (`keep_tables = 0`);
/// the single-block path writes it only for a fresh member, while the windowed
/// streaming encoder writes one per window.
fn write_lz_block<S: BitSink>(
    sink: &mut S,
    tokens: &[EncodeToken],
    table_lengths: &[u8; TABLE_COUNT],
    with_header: bool,
) -> RarResult<()> {
    let level_tokens = encode_table_level_tokens(table_lengths);
    let level_lengths = level_code_lengths_for_tokens(&level_tokens);
    let level_codes = canonical_codes(&level_lengths)?;
    let main_codes = canonical_codes(&table_lengths[..MAIN_COUNT])?;

    if with_header {
        sink.write_bits(0, 2); // LZ block, do not keep previous tables.
        for &len in &level_lengths {
            sink.write_bits(len as u32, 4);
        }
        for token in level_tokens {
            let code = level_codes[token.symbol].ok_or(enc_err("missing level Huffman code"))?;
            sink.write_bits(code.code as u32, code.len);
            if token.extra_bits != 0 {
                sink.write_bits(token.extra_value as u32, token.extra_bits);
            }
        }
    }
    let offset_codes = canonical_codes(&table_lengths[MAIN_COUNT..MAIN_COUNT + OFFSET_COUNT])?;
    let length_codes = canonical_codes(&table_lengths[MAIN_COUNT + OFFSET_COUNT..TABLE_COUNT])?;
    for token in tokens {
        match *token {
            EncodeToken::Literal(byte) => {
                let code =
                    main_codes[byte as usize].ok_or(enc_err("missing literal Huffman code"))?;
                sink.write_bits(code.code as u32, code.len);
            }
            EncodeToken::RepeatLast => {
                let code = main_codes[256].ok_or(enc_err("missing repeat-last Huffman code"))?;
                sink.write_bits(code.code as u32, code.len);
            }
            EncodeToken::OldOffset {
                index,
                length,
                offset,
            } => {
                let code =
                    main_codes[257 + index].ok_or(enc_err("missing old-offset Huffman code"))?;
                sink.write_bits(code.code as u32, code.len);
                let (slot, extra) = old_length_slot_for_match(length, offset)?;
                let length_code =
                    length_codes[slot].ok_or(enc_err("missing old-offset length Huffman code"))?;
                sink.write_bits(length_code.code as u32, length_code.len);
                if LENGTH_BITS[slot] != 0 {
                    sink.write_bits(extra as u32, LENGTH_BITS[slot]);
                }
            }
            EncodeToken::ShortOffset { offset } => {
                let (slot, extra) = short_slot_for_match(offset)?;
                let code =
                    main_codes[261 + slot].ok_or(enc_err("missing short-offset Huffman code"))?;
                sink.write_bits(code.code as u32, code.len);
                if SHORT_BITS[slot] != 0 {
                    sink.write_bits(extra as u32, SHORT_BITS[slot]);
                }
            }
            EncodeToken::Match { length, offset } => {
                let encoded_length = length
                    .checked_sub(match_length_adjustment(offset))
                    .ok_or(enc_err("adjusted match length underflows"))?;
                let (slot, extra) = length_slot_for_match(encoded_length)?;
                let code = main_codes[270 + slot].ok_or(enc_err("missing match Huffman code"))?;
                sink.write_bits(code.code as u32, code.len);
                if LENGTH_BITS[slot] != 0 {
                    sink.write_bits(extra as u32, LENGTH_BITS[slot]);
                }
                let (offset_slot, offset_extra) = offset_slot_for_match(offset)?;
                let offset =
                    offset_codes[offset_slot].ok_or(enc_err("missing offset Huffman code"))?;
                sink.write_bits(offset.code as u32, offset.len);
                if OFFSET_BITS[offset_slot] != 0 {
                    sink.write_bits(offset_extra as u32, OFFSET_BITS[offset_slot]);
                }
            }
            EncodeToken::EndOfBlock => {
                let code = main_codes[269].ok_or(enc_err("missing end-of-block Huffman code"))?;
                sink.write_bits(code.code as u32, code.len);
            }
        }
    }
    Ok(())
}

/// Bytes buffered by [`StreamingBitSink`] before a write.
const STREAM_SINK_FLUSH: usize = 64 * 1024;

/// A [`BitSink`] that flushes whole bytes to `writer`, keeping only the partial
/// byte and a small buffer, so a streamed member's packed output is bounded.
struct StreamingBitSink<'a, W: Write> {
    writer: &'a mut W,
    buf: Vec<u8>,
    current_byte: u8,
    bit_pos: u8,
    written: u64,
    error: Option<std::io::Error>,
}

impl<'a, W: Write> StreamingBitSink<'a, W> {
    fn new(writer: &'a mut W) -> Self {
        Self {
            writer,
            buf: Vec::with_capacity(STREAM_SINK_FLUSH),
            current_byte: 0,
            bit_pos: 0,
            written: 0,
            error: None,
        }
    }

    fn push_byte(&mut self, byte: u8) {
        self.buf.push(byte);
        self.written += 1;
        if self.buf.len() >= STREAM_SINK_FLUSH {
            self.flush_buf();
        }
    }

    fn flush_buf(&mut self) {
        if self.error.is_none()
            && !self.buf.is_empty()
            && let Err(error) = self.writer.write_all(&self.buf)
        {
            self.error = Some(error);
        }
        self.buf.clear();
    }

    /// Surface a buffered write error (none is reported while bits are written,
    /// because [`BitSink::write_bits`] cannot fail).
    fn check(&mut self) -> RarResult<()> {
        match self.error.take() {
            Some(error) => Err(RarError::Io(error)),
            None => Ok(()),
        }
    }

    fn finish(mut self) -> RarResult<u64> {
        if self.bit_pos > 0 {
            let byte = self.current_byte;
            self.push_byte(byte);
            self.current_byte = 0;
            self.bit_pos = 0;
        }
        self.flush_buf();
        self.check()?;
        Ok(self.written)
    }
}

impl<W: Write> BitSink for StreamingBitSink<'_, W> {
    fn write_bits(&mut self, value: u32, n: u8) {
        if n == 0 {
            return;
        }
        let mut remaining = n;
        while remaining > 0 {
            let avail = 8 - self.bit_pos;
            let take = avail.min(remaining);
            let shift = remaining - take;
            let bits = ((value >> shift) & ((1 << take) - 1)) as u8;
            self.current_byte |= bits << (avail - take);
            self.bit_pos += take;
            remaining -= take;
            if self.bit_pos >= 8 {
                let byte = self.current_byte;
                self.push_byte(byte);
                self.current_byte = 0;
                self.bit_pos = 0;
            }
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Windowed streaming (multi-block members)
// ═══════════════════════════════════════════════════════════════════════════

/// Window size for [`encode_member_windowed_streaming`]: the encoder emits one
/// LZ block per window, which bounds its working set.
pub(crate) const RAR20_STREAM_WINDOW: usize = 64 * 1024;

/// Encode one member as independent LZ blocks, one per `window`, so a member at
/// or above the streaming threshold can be compressed with bounded memory.
///
/// [`encode_member`] emits a single block for the whole input; this emits the
/// multi-block shape RAR2 also allows (see the `unpack20_multiblock` fixture):
/// each block carries its own flat table and, unless it is the last, the
/// end-of-block symbol 269 — `decode_lz` returns on 269 and `decode_until` then
/// reads the next block's tables. Blocks are bit-contiguous, so they all go
/// through one [`BitSink`] and the member's packed output is never held in
/// memory.
///
/// The match state ([`ParseState`]) is threaded across windows, so a window may
/// reference matches from earlier windows exactly like a single-block parse
/// would.
pub(crate) fn encode_member_windowed_streaming<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    options: EncodeOptions,
    window: usize,
    mut progress: Option<&mut dyn FnMut(usize) -> bool>,
) -> RarResult<u64> {
    let table = FixedEncodeTable::new()?;
    let mut sink = StreamingBitSink::new(writer);
    let mut state = ParseState::default();
    let mut history: Vec<u8> = Vec::new();
    let mut consumed = 0usize;
    let mut current = read_window(reader, window)?;
    while !current.is_empty() {
        let next = read_window(reader, window)?;
        let is_last = next.is_empty();

        let mut tokens =
            encode_tokens_with_state(&current, &history, options, None, None, &mut state)?;
        if !is_last {
            tokens.push(EncodeToken::EndOfBlock);
        }
        let table_lengths = table_lengths_for_tokens(&tokens, Some(table))?;
        write_lz_block(&mut sink, &tokens, &table_lengths, true)?;
        sink.check()?;

        history.extend_from_slice(&current);
        let excess = history.len().saturating_sub(options.max_match_distance);
        if excess > 0 {
            history.drain(..excess);
        }
        consumed += current.len();
        if let Some(report) = progress.as_deref_mut()
            && !report(consumed)
        {
            return Err(RarError::Cancelled);
        }
        current = next;
    }
    sink.finish()
}

/// Read up to `window` bytes (fewer only at end of input).
fn read_window<R: Read>(reader: &mut R, window: usize) -> RarResult<Vec<u8>> {
    let mut buf = vec![0u8; window.max(1)];
    let mut filled = 0usize;
    while filled < buf.len() {
        let n = reader.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);
    Ok(buf)
}

// ═══════════════════════════════════════════════════════════════════════════
//  FixedEncodeTable
// ═══════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Copy)]
struct FixedEncodeTable {
    length: u8,
}

impl FixedEncodeTable {
    fn new() -> RarResult<Self> {
        Ok(Self {
            length: literal_code_len(256 + LENGTH_COUNT + OFFSET_COUNT)?,
        })
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  EncodeToken
// ═══════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EncodeToken {
    Literal(u8),
    RepeatLast,
    OldOffset {
        index: usize,
        length: usize,
        offset: usize,
    },
    ShortOffset {
        offset: usize,
    },
    Match {
        length: usize,
        offset: usize,
    },
    /// End of an LZ block (main symbol 269). Only the windowed streaming
    /// encoder emits it, between windows.
    EndOfBlock,
}

// ═══════════════════════════════════════════════════════════════════════════
//  Candidate lengths
// ═══════════════════════════════════════════════════════════════════════════

/// Lengths worth trying for a match at one position.
///
/// Every length inside a length slot is priced the same: the slot's Huffman
/// code plus its fixed extra bits, with the extra value itself costing nothing.
/// So the parse only needs the longest length in each slot, plus the longest
/// match found. That is at most twenty-nine candidates where trying every
/// length is up to two hundred and fifty-six, for 0.03% of packed size.
fn candidate_lengths(best_length: usize, offset: usize, out: &mut Vec<usize>) {
    out.clear();
    let adjustment = match_length_adjustment(offset);
    for slot in 0..LENGTH_COUNT {
        let widest = LENGTH_BASES[slot] + (1usize << LENGTH_BITS[slot]) - 1;
        let length = widest + 3 + adjustment;
        if (3..=best_length).contains(&length) {
            out.push(length);
        }
    }
    if best_length >= 3 {
        out.push(best_length);
    }
    out.sort_unstable();
    out.dedup();
}

// ═══════════════════════════════════════════════════════════════════════════
//  Optimal parse (shortest-path)
// ═══════════════════════════════════════════════════════════════════════════

/// Parse the member by shortest path, priced by the previous pass's tables.
///
/// The greedy parse commits to a match the moment it finds one, with a two
/// position lazy check as its only way out. This asks instead what the cheapest
/// route to the end of the member is, so a match that looks good on its own can
/// lose to one that leaves the positions after it cheaper. Worth about 0.9% on
/// the bench corpus, which is more than everything else tried put together.
///
/// One approximation. The four recent offsets depend on the route taken, and
/// carrying every reachable rep state would multiply the search out of reach.
/// Each position keeps the rep list of the cheapest route that reached it,
/// which is what LZMA's optimal parser does with the same justification.
fn encode_tokens_optimal(
    input: &[u8],
    start: usize,
    end: usize,
    finder: &mut Rar20MatchFinder,
    options: EncodeOptions,
    cost_model: &CostModel<'_>,
) -> Vec<EncodeToken> {
    const UNREACHED: u64 = u64::MAX / 4;
    let span = end - start;
    let mut cost = vec![UNREACHED; span + 1];
    let mut from = vec![0usize; span + 1];
    let mut token: Vec<Option<EncodeToken>> = vec![None; span + 1];
    let mut reps = vec![[0usize; 4]; span + 1];
    let mut lengths = Vec::new();
    cost[0] = 0;

    for index in 0..span {
        if cost[index] == UNREACHED {
            continue;
        }
        let pos = start + index;
        let here = cost[index];
        let node_reps = reps[index];

        let mut relax = |next: usize, price: u64, what: EncodeToken, next_reps: [usize; 4]| {
            if next <= span && here + price < cost[next] {
                cost[next] = here + price;
                from[next] = index;
                token[next] = Some(what);
                reps[next] = next_reps;
            }
        };

        relax(
            index + 1,
            cost_model.literal_bits(input, pos, 1) as u64,
            EncodeToken::Literal(input[pos]),
            node_reps,
        );

        let cap = (end - pos).min(MAX_ENCODER_MATCH_LENGTH);
        if let Some((best_length, offset)) =
            best_match(input, pos, end, finder, options, Some(cost_model))
        {
            let mut pushed = node_reps;
            push_old_offset(&mut pushed, offset);
            candidate_lengths(best_length.min(cap), offset, &mut lengths);
            for &length in &lengths {
                let candidate = SelectedMatch::Fresh { length, offset };
                if let Some(price) = cost_model.selected_cost(candidate) {
                    relax(
                        index + length,
                        price as u64,
                        EncodeToken::Match { length, offset },
                        pushed,
                    );
                }
            }
        }

        for (rep_index, &offset) in node_reps.iter().enumerate() {
            let reach = match_run_length(input, pos, offset, cap);
            if reach < 3 {
                continue;
            }
            let mut pushed = node_reps;
            push_old_offset(&mut pushed, offset);
            candidate_lengths(reach, offset, &mut lengths);
            for &length in &lengths {
                let candidate = SelectedMatch::OldOffset {
                    index: rep_index,
                    length,
                    offset,
                };
                if let Some(price) = cost_model.selected_cost(candidate) {
                    relax(
                        index + length,
                        price as u64,
                        EncodeToken::OldOffset {
                            index: rep_index,
                            length,
                            offset,
                        },
                        pushed,
                    );
                }
            }
        }

        if let Some(short @ SelectedMatch::ShortOffset { offset }) =
            best_short_offset_match(input, pos, end)
            && let Some(price) = cost_model.selected_cost(short)
        {
            let mut pushed = node_reps;
            push_old_offset(&mut pushed, offset);
            relax(
                index + 2,
                price as u64,
                EncodeToken::ShortOffset { offset },
                pushed,
            );
        }

        finder.insert(input, pos);
    }

    let mut out = Vec::new();
    let mut at = span;
    while at > 0 {
        let Some(what) = token[at] else { break };
        out.push(what);
        at = from[at];
    }
    out.reverse();
    out
}

/// How far the bytes at `pos` repeat the bytes `offset` back, up to `cap`.
fn match_run_length(input: &[u8], pos: usize, offset: usize, cap: usize) -> usize {
    if offset == 0 || offset > pos {
        return 0;
    }
    let mut length = 0;
    while length < cap && input[pos + length] == input[pos - offset + length] {
        length += 1;
    }
    length
}

// ═══════════════════════════════════════════════════════════════════════════
//  Tokenizer (greedy + lazy)
// ═══════════════════════════════════════════════════════════════════════════

/// Parse state that outlives one LZ block: the repeat-offset ring and the
/// last-match registers. The decoder keeps both across a block boundary, so the
/// windowed encoder threads them from window to window instead of rewriting
/// tokens.
#[derive(Default, Clone, Copy)]
struct ParseState {
    old_offsets: [usize; 4],
    last_match: Option<(usize, usize)>,
}

fn encode_tokens_with_progress(
    input: &[u8],
    history: &[u8],
    options: EncodeOptions,
    cost_model: Option<&CostModel>,
    progress: Option<&mut dyn FnMut(usize) -> bool>,
) -> RarResult<Vec<EncodeToken>> {
    let mut state = ParseState::default();
    encode_tokens_with_state(input, history, options, cost_model, progress, &mut state)
}

/// Like [`encode_tokens_with_progress`], but continues (and updates) the match
/// state a previous block left behind, so consecutive blocks stay decodable
/// without rewriting their tokens.
///
/// Only the greedy/lazy parser maintains `state`: a `cost_model` parse runs the
/// shortest-path parser, which restarts from a fresh state and is only used by
/// the single-block refinement passes.
fn encode_tokens_with_state(
    input: &[u8],
    history: &[u8],
    options: EncodeOptions,
    cost_model: Option<&CostModel>,
    mut progress: Option<&mut dyn FnMut(usize) -> bool>,
    state: &mut ParseState,
) -> RarResult<Vec<EncodeToken>> {
    let mut tokens = Vec::new();
    let history = &history[history.len().saturating_sub(options.max_match_distance)..];
    let mut combined = Vec::with_capacity(history.len() + input.len());
    combined.extend_from_slice(history);
    combined.extend_from_slice(input);
    let mut finder = Rar20MatchFinder::new(combined.len());
    for history_pos in 0..history.len() {
        finder.insert(&combined, history_pos);
    }

    if let Some(cost_model) = cost_model.filter(|_| options.optimal_parse) {
        debug_assert!(
            state.last_match.is_none() && state.old_offsets == [0; 4],
            "the shortest-path parser restarts from a fresh state"
        );
        let start = history.len();
        let end = combined.len();
        return Ok(encode_tokens_optimal(
            &combined,
            start,
            end,
            &mut finder,
            options,
            cost_model,
        ));
    }

    let mut pos = history.len();
    let end = combined.len();
    let mut last_match = state.last_match;
    let mut old_offsets = state.old_offsets;
    let mut next_report = 0usize;
    while pos < end {
        let selected = select_match(
            &combined,
            pos,
            end,
            &finder,
            options,
            &old_offsets,
            cost_model,
        );
        if let Some(selected) = selected {
            let lazy = LazyMatchContext {
                input: &combined,
                end,
                finder: &finder,
                options,
                old_offsets: &old_offsets,
                cost_model,
            };
            if should_lazy_emit_literal(pos, selected, lazy) {
                tokens.push(EncodeToken::Literal(combined[pos]));
                finder.insert(&combined, pos);
                pos += 1;
                continue;
            }
            let (length, offset) = match selected {
                SelectedMatch::Fresh { length, offset } => {
                    if last_match == Some((length, offset)) {
                        tokens.push(EncodeToken::RepeatLast);
                    } else {
                        tokens.push(EncodeToken::Match { length, offset });
                        last_match = Some((length, offset));
                    }
                    (length, offset)
                }
                SelectedMatch::OldOffset {
                    index,
                    length,
                    offset,
                } => {
                    if last_match == Some((length, offset)) {
                        tokens.push(EncodeToken::RepeatLast);
                    } else {
                        tokens.push(EncodeToken::OldOffset {
                            index,
                            length,
                            offset,
                        });
                        last_match = Some((length, offset));
                    }
                    (length, offset)
                }
                SelectedMatch::ShortOffset { offset } => {
                    let length = 2;
                    tokens.push(EncodeToken::ShortOffset { offset });
                    last_match = Some((length, offset));
                    (length, offset)
                }
            };
            push_old_offset(&mut old_offsets, offset);
            for history_pos in pos..pos + length {
                finder.insert(&combined, history_pos);
            }
            pos += length;
        } else {
            tokens.push(EncodeToken::Literal(combined[pos]));
            finder.insert(&combined, pos);
            pos += 1;
        }
        let consumed = pos.saturating_sub(history.len());
        if consumed >= next_report {
            if progress
                .as_deref_mut()
                .is_some_and(|report| !report(consumed))
            {
                return Err(RarError::Cancelled);
            }
            next_report = consumed.saturating_add(1024 * 1024);
        }
    }
    if progress.is_some_and(|report| !report(input.len())) {
        return Err(RarError::Cancelled);
    }
    state.last_match = last_match;
    state.old_offsets = old_offsets;
    Ok(tokens)
}

// ═══════════════════════════════════════════════════════════════════════════
//  CostModel / SelectedMatch
// ═══════════════════════════════════════════════════════════════════════════

/// Stand-in price for a literal the current table has no code for.
const ABSENT_LITERAL_BITS: usize = 15;

#[derive(Debug, Clone, Copy)]
struct CostModel<'a> {
    main: &'a [u8],
    offsets: &'a [u8],
    lengths: &'a [u8],
}

impl<'a> CostModel<'a> {
    fn new(table_lengths: &'a [u8; TABLE_COUNT]) -> Self {
        Self {
            main: &table_lengths[..MAIN_COUNT],
            offsets: &table_lengths[MAIN_COUNT..MAIN_COUNT + OFFSET_COUNT],
            lengths: &table_lengths[MAIN_COUNT + OFFSET_COUNT..TABLE_COUNT],
        }
    }

    fn selected_cost(self, selected: SelectedMatch) -> Option<usize> {
        match selected {
            SelectedMatch::Fresh { length, offset } => {
                let encoded_length = length.checked_sub(match_length_adjustment(offset))?;
                let (length_slot, _) = length_slot_for_match(encoded_length).ok()?;
                let (offset_slot, _) = offset_slot_for_match(offset).ok()?;
                Some(
                    usize::from(self.main[270 + length_slot])
                        + usize::from(LENGTH_BITS[length_slot])
                        + usize::from(self.offsets[offset_slot])
                        + usize::from(OFFSET_BITS[offset_slot]),
                )
            }
            SelectedMatch::OldOffset {
                index,
                length,
                offset,
            } => {
                let (length_slot, _) = old_length_slot_for_match(length, offset).ok()?;
                Some(
                    usize::from(self.main[257 + index])
                        + usize::from(self.lengths[length_slot])
                        + usize::from(LENGTH_BITS[length_slot]),
                )
            }
            SelectedMatch::ShortOffset { offset } => {
                let (slot, _) = short_slot_for_match(offset).ok()?;
                Some(usize::from(self.main[261 + slot]) + usize::from(SHORT_BITS[slot]))
            }
        }
    }

    /// What these bytes cost spelled out one literal at a time, in bits.
    ///
    /// A symbol the previous pass never emitted as a literal has no code, so it
    /// cannot be spelled that way at all. Price it high rather than free.
    fn literal_bits(self, input: &[u8], pos: usize, length: usize) -> usize {
        input[pos..(pos + length).min(input.len())]
            .iter()
            .map(|&byte| match self.main[usize::from(byte)] {
                0 => ABSENT_LITERAL_BITS,
                bits => usize::from(bits),
            })
            .sum()
    }

    /// Bits saved by taking this match instead of the literals it covers.
    ///
    /// The literals are priced from the table rather than assumed to be eight
    /// bits each. On text they run nearer four, so a flat eight overstates what
    /// every match is worth by around half.
    fn selected_score(self, selected: SelectedMatch, input: &[u8], pos: usize) -> Option<isize> {
        let cost = self.selected_cost(selected)?;
        let saved = self.literal_bits(input, pos, selected.length());
        Some(saved as isize - cost as isize)
    }
}

#[derive(Debug, Clone, Copy)]
enum SelectedMatch {
    Fresh {
        length: usize,
        offset: usize,
    },
    OldOffset {
        index: usize,
        length: usize,
        offset: usize,
    },
    ShortOffset {
        offset: usize,
    },
}

impl SelectedMatch {
    fn length(self) -> usize {
        match self {
            SelectedMatch::Fresh { length, .. } | SelectedMatch::OldOffset { length, .. } => length,
            SelectedMatch::ShortOffset { .. } => 2,
        }
    }

    fn score(self) -> isize {
        let length_score = self.length() as isize * 8;
        let cost = match self {
            SelectedMatch::OldOffset { .. } | SelectedMatch::ShortOffset { .. } => 4,
            SelectedMatch::Fresh { offset, .. } => 8 + OFFSET_BITS[offset_slot_index(offset)],
        };
        length_score - isize::from(cost)
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  select_match (greedy path)
// ═══════════════════════════════════════════════════════════════════════════

fn select_match(
    input: &[u8],
    pos: usize,
    end: usize,
    finder: &Rar20MatchFinder,
    options: EncodeOptions,
    old_offsets: &[usize; 4],
    cost_model: Option<&CostModel<'_>>,
) -> Option<SelectedMatch> {
    let fresh = best_match(input, pos, end, finder, options, cost_model)
        .map(|(length, offset)| SelectedMatch::Fresh { length, offset });
    let old = best_old_offset_match(input, pos, end, old_offsets, cost_model).map(
        |(index, length, offset)| SelectedMatch::OldOffset {
            index,
            length,
            offset,
        },
    );
    if let Some(cost_model) = cost_model {
        return [fresh, old, best_short_offset_match(input, pos, end)]
            .into_iter()
            .flatten()
            .max_by_key(|&selected| {
                (
                    cost_model
                        .selected_score(selected, input, pos)
                        .unwrap_or(isize::MIN),
                    selected.length(),
                )
            });
    }

    let fresh = fresh.and_then(|selected| match selected {
        SelectedMatch::Fresh { length, offset } => Some((length, offset)),
        _ => None,
    });
    let old = old.and_then(|selected| match selected {
        SelectedMatch::OldOffset {
            index,
            length,
            offset,
        } => Some((index, length, offset)),
        _ => None,
    });
    match (fresh, old) {
        (Some((fresh_length, _)), Some((index, old_length, old_offset)))
            if old_length + 1 >= fresh_length =>
        {
            Some(SelectedMatch::OldOffset {
                index,
                length: old_length,
                offset: old_offset,
            })
        }
        (Some((length, offset)), _) => Some(SelectedMatch::Fresh { length, offset }),
        (None, Some((index, length, offset))) => Some(SelectedMatch::OldOffset {
            index,
            length,
            offset,
        }),
        (None, None) => best_short_offset_match(input, pos, end),
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Lazy match
// ═══════════════════════════════════════════════════════════════════════════

struct LazyMatchContext<'a> {
    input: &'a [u8],
    end: usize,
    finder: &'a Rar20MatchFinder,
    options: EncodeOptions,
    old_offsets: &'a [usize; 4],
    cost_model: Option<&'a CostModel<'a>>,
}

fn should_lazy_emit_literal(
    pos: usize,
    current: SelectedMatch,
    context: LazyMatchContext<'_>,
) -> bool {
    if !context.options.lazy_matching || pos + 1 >= context.end {
        return false;
    }
    let lookahead = context.options.lazy_lookahead.max(1);
    (1..=lookahead)
        .take_while(|offset| pos + offset < context.end)
        .any(|offset| {
            select_match(
                context.input,
                pos + offset,
                context.end,
                context.finder,
                context.options,
                context.old_offsets,
                context.cost_model,
            )
            .is_some_and(|next| {
                let current_score = context
                    .cost_model
                    .and_then(|cost_model| cost_model.selected_score(current, context.input, pos))
                    .unwrap_or_else(|| current.score());
                let next_score = context
                    .cost_model
                    .and_then(|cost_model| {
                        cost_model.selected_score(next, context.input, pos + offset)
                    })
                    .unwrap_or_else(|| next.score());
                let skipped_literal_score = context
                    .cost_model
                    .map_or(offset as isize * 8, |cost_model| {
                        cost_model.literal_bits(context.input, pos, offset) as isize
                    });
                next_score > current_score + skipped_literal_score
            })
        })
}

// ═══════════════════════════════════════════════════════════════════════════
//  best_match / best_old_offset_match / best_short_offset_match
// ═══════════════════════════════════════════════════════════════════════════

fn best_match(
    input: &[u8],
    pos: usize,
    end: usize,
    finder: &Rar20MatchFinder,
    options: EncodeOptions,
    cost_model: Option<&CostModel<'_>>,
) -> Option<(usize, usize)> {
    let max_offset = pos.min(options.max_match_distance);
    let max_length = (end - pos).min(MAX_ENCODER_MATCH_LENGTH);
    if options.max_match_candidates == 0
        || max_offset == 0
        || max_length < 3
        || pos + 2 >= input.len()
    {
        return None;
    }
    let mut best = None;
    let mut checked = 0usize;
    let mut candidate = finder.first(input, pos);
    while candidate != Rar20MatchFinder::NO_POSITION {
        if candidate >= pos {
            candidate = finder.previous(candidate);
            continue;
        }
        let offset = pos - candidate;
        if offset > max_offset {
            break;
        }
        checked += 1;
        // Without a cost model, a candidate can only improve on the current
        // best when it matches at least one byte past the best length, so
        // probe that byte first. The cost-model pass may prefer shorter but
        // cheaper matches, so it must evaluate every candidate. Probing is
        // safe because a best match reaching `max_length` breaks the loop.
        let best_length = best.map_or(0, |(length, _)| length);
        let probe_ok = cost_model.is_some()
            || best_length == 0
            || input[candidate + best_length] == input[pos + best_length];
        if probe_ok {
            let length = match_length(input, pos, offset, max_length);
            let encodable = length >= 3 + match_length_adjustment(offset);
            if encodable && is_better_fresh_match(cost_model, input, pos, length, offset, best) {
                best = Some((length, offset));
                if length == max_length {
                    break;
                }
            }
        }
        if checked >= options.max_match_candidates {
            break;
        }
        candidate = finder.previous(candidate);
    }
    best
}

fn offset_slot_index(offset: usize) -> usize {
    offset_slot_for_match(offset)
        .map(|(slot, _)| slot)
        .unwrap_or(OFFSET_BITS.len() - 1)
}

/// Whether a candidate beats the incumbent on geometry alone: the longer match
/// wins, and on equal length the smaller offset does.
///
/// Both match loops (`best_match` over the finder's chain, `best_old_offset_match`
/// over the repeat slots) decide with this, and so does the priced comparison
/// below when two candidates price the same — so the ordering is written once
/// and a change cannot leave one loop preferring what the other rejects.
fn beats_on_geometry(length: usize, offset: usize, best: (usize, usize)) -> bool {
    let (best_length, best_offset) = best;
    length > best_length || (length == best_length && offset < best_offset)
}

/// Whether a priced candidate beats the incumbent: the higher price wins, and an
/// equal price defers to [`beats_on_geometry`] rather than letting the model
/// reorder equal matches.
fn beats_with_price(
    candidate_score: isize,
    length: usize,
    offset: usize,
    best_score: isize,
    best: (usize, usize),
) -> bool {
    candidate_score > best_score
        || (candidate_score == best_score && beats_on_geometry(length, offset, best))
}

fn is_better_fresh_match(
    cost_model: Option<&CostModel<'_>>,
    input: &[u8],
    pos: usize,
    length: usize,
    offset: usize,
    best: Option<(usize, usize)>,
) -> bool {
    let Some((best_length, best_offset)) = best else {
        return true;
    };
    if let Some(cost_model) = cost_model {
        let candidate = SelectedMatch::Fresh { length, offset };
        let best = SelectedMatch::Fresh {
            length: best_length,
            offset: best_offset,
        };
        let candidate_score = cost_model
            .selected_score(candidate, input, pos)
            .unwrap_or(isize::MIN);
        let best_score = cost_model
            .selected_score(best, input, pos)
            .unwrap_or(isize::MIN);
        return beats_with_price(
            candidate_score,
            length,
            offset,
            best_score,
            (best_length, best_offset),
        );
    }
    beats_on_geometry(length, offset, (best_length, best_offset))
}

fn best_old_offset_match(
    input: &[u8],
    pos: usize,
    end: usize,
    old_offsets: &[usize; 4],
    cost_model: Option<&CostModel<'_>>,
) -> Option<(usize, usize, usize)> {
    let max_length = (end - pos).min(MAX_ENCODER_MATCH_LENGTH);
    let mut best = None;
    for (index, &offset) in old_offsets.iter().enumerate() {
        if offset == 0 || offset > pos {
            continue;
        }
        let length = match_length(input, pos, offset, max_length);
        if old_length_slot_for_match(length, offset).is_ok()
            && is_better_old_offset_match(cost_model, input, pos, index, length, offset, best)
        {
            best = Some((index, length, offset));
        }
    }
    best
}

fn is_better_old_offset_match(
    cost_model: Option<&CostModel<'_>>,
    input: &[u8],
    pos: usize,
    index: usize,
    length: usize,
    offset: usize,
    best: Option<(usize, usize, usize)>,
) -> bool {
    let Some((best_index, best_length, best_offset)) = best else {
        return true;
    };
    if let Some(cost_model) = cost_model {
        let candidate = SelectedMatch::OldOffset {
            index,
            length,
            offset,
        };
        let best = SelectedMatch::OldOffset {
            index: best_index,
            length: best_length,
            offset: best_offset,
        };
        let candidate_score = cost_model
            .selected_score(candidate, input, pos)
            .unwrap_or(isize::MIN);
        let best_score = cost_model
            .selected_score(best, input, pos)
            .unwrap_or(isize::MIN);
        return beats_with_price(
            candidate_score,
            length,
            offset,
            best_score,
            (best_length, best_offset),
        );
    }
    beats_on_geometry(length, offset, (best_length, best_offset))
}

fn best_short_offset_match(input: &[u8], pos: usize, end: usize) -> Option<SelectedMatch> {
    if end - pos < 2 {
        return None;
    }
    let max_offset = pos.min(256);
    (1..=max_offset)
        .find(|&offset| {
            input[pos] == input[pos - offset] && input[pos + 1] == input[pos + 1 - offset]
        })
        .map(|offset| SelectedMatch::ShortOffset { offset })
}

// ═══════════════════════════════════════════════════════════════════════════
//  Match length helpers
// ═══════════════════════════════════════════════════════════════════════════

/// Byte-by-byte match length measurement (rars `fast::match_length` equivalent).
fn match_length(input: &[u8], pos: usize, distance: usize, max_length: usize) -> usize {
    if distance == 0 || distance > pos {
        return 0;
    }
    let mut length = 0;
    while length < max_length && input[pos + length] == input[pos + length - distance] {
        length += 1;
    }
    length
}

fn old_length_adjustment(offset: usize) -> usize {
    usize::from(offset >= 0x101) + usize::from(offset >= 0x2000) + usize::from(offset >= 0x40000)
}

fn length_slot_for_match(length: usize) -> RarResult<(usize, usize)> {
    encode_core::length_slot_for_match(length).map_err(enc_err)
}

fn old_length_slot_for_match(length: usize, offset: usize) -> RarResult<(usize, usize)> {
    let encoded = length
        .checked_sub(old_length_adjustment(offset))
        .ok_or_else(|| enc_err("adjusted old-offset length underflows"))?;
    if encoded < 2 {
        return Err(enc_err("old-offset match length is too short"));
    }
    let adjusted = encoded - 2;
    encode_core::slot_for(&LENGTH_BASES, &LENGTH_BITS, adjusted)
        .ok_or_else(|| enc_err("old-offset match length is too long"))
}

fn offset_slot_for_match(offset: usize) -> RarResult<(usize, usize)> {
    encode_core::offset_slot_for(offset, &OFFSET_BASES, &OFFSET_BITS).map_err(enc_err)
}

fn short_slot_for_match(offset: usize) -> RarResult<(usize, usize)> {
    encode_core::short_slot_for_match(offset).map_err(enc_err)
}

fn literal_code_len(symbol_count: usize) -> RarResult<u8> {
    if symbol_count == 0 {
        return Err(enc_err("encoder has no literal symbols"));
    }
    let len = usize::BITS - (symbol_count - 1).leading_zeros();
    u8::try_from(len.max(1)).map_err(|_| enc_err("literal table is too large"))
}

// ═══════════════════════════════════════════════════════════════════════════
//  Level token encoding
// ═══════════════════════════════════════════════════════════════════════════

/// RAR20's level alphabet: literal levels, one repeat form (symbol 16, 2
/// extra bits, chunks of at most 6) and zero runs on symbols 17 (3 extra
/// bits) and 18 (7 extra bits).
struct Rar20LevelMap;

impl LevelAlphabet for Rar20LevelMap {
    fn plain(_pos: usize, value: u8, _base: &[u8]) -> LevelToken {
        LevelToken::plain(value as usize)
    }

    fn repeat_previous(value: u8, run: usize, out: &mut Vec<LevelToken>) {
        let mut remaining = run;
        while remaining != 0 {
            let chunk = remaining.min(6);
            if chunk >= 3 {
                out.push(LevelToken::new(16, 2, (chunk - 3) as u8));
                remaining -= chunk;
            } else {
                out.extend(std::iter::repeat_n(
                    LevelToken::plain(value as usize),
                    chunk,
                ));
                remaining = 0;
            }
        }
    }

    fn zero_run_short(run: usize) -> LevelToken {
        LevelToken::new(17, 3, (run - 3) as u8)
    }

    fn zero_run_long(run: usize) -> LevelToken {
        LevelToken::new(18, 7, (run - 11) as u8)
    }
}

fn encode_table_level_tokens(lengths: &[u8; TABLE_COUNT]) -> Vec<LevelToken> {
    encode_level_tokens(lengths)
}

fn encode_level_tokens(lengths: &[u8]) -> Vec<LevelToken> {
    encode_core::encode_level_tokens::<Rar20LevelMap>(lengths, &[])
}

fn level_code_lengths_for_tokens(tokens: &[LevelToken]) -> [u8; LEVEL_COUNT] {
    let mut used = [false; LEVEL_COUNT];
    for token in tokens {
        used[token.symbol] = true;
    }
    level_code_lengths_for_used_symbols(used)
}

fn validated_lengths_for_frequencies<const N: usize>(
    frequencies: &[usize; N],
    max_bits: u8,
) -> [u8; N] {
    let mut lengths = [0u8; N];
    let freqs_u32: Vec<u32> = frequencies.iter().map(|&f| f as u32).collect();
    lengths.copy_from_slice(&build_code_lengths_from_freqs(
        &freqs_u32,
        max_bits as usize,
    ));
    if canonical_codes(&lengths).is_ok() {
        return lengths;
    }

    // Fallback to uniform lengths
    let used_count = frequencies.iter().filter(|&&f| f != 0).count();
    let uniform_length = match used_count {
        0 | 1 => 1,
        _ => usize::BITS as u8 - (used_count - 1).leading_zeros() as u8,
    };
    for (slot, &freq) in frequencies.iter().enumerate() {
        lengths[slot] = if freq == 0 { 0 } else { uniform_length };
    }
    lengths
}

// ═══════════════════════════════════════════════════════════════════════════
//  Audio encoding
// ═══════════════════════════════════════════════════════════════════════════

fn encode_audio_member(input: &[u8], channels: usize) -> RarResult<Vec<u8>> {
    if channels == 0 || channels > MAX_CHANNELS {
        return Err(enc_err("audio channel count is invalid"));
    }
    let deltas = audio_encode(input, channels)?;
    let mut levels = vec![0u8; AUDIO_COUNT * channels];
    for channel in 0..channels {
        let mut frequencies = [0usize; AUDIO_COUNT];
        for index in (channel..deltas.len()).step_by(channels) {
            frequencies[deltas[index] as usize] += 1;
        }
        let freqs_u32: Vec<u32> = frequencies.iter().map(|&f| f as u32).collect();
        let channel_lengths = build_code_lengths_from_freqs(&freqs_u32, 15);
        for (symbol, len) in channel_lengths.into_iter().enumerate() {
            levels[channel * AUDIO_COUNT + symbol] = len;
        }
    }

    let level_symbols = encode_audio_table_level_symbols(&levels);
    let level_lengths = level_code_lengths_for_symbols(&level_symbols);
    let level_codes = canonical_codes(&level_lengths)?;
    let mut bits = BitWriter::default();
    bits.write_bits(0b10, 2); // audio block, do not keep previous tables.
    bits.write_bits((channels - 1) as u32, 2);
    for &len in &level_lengths {
        bits.write_bits(len as u32, 4);
    }
    for symbol in level_symbols {
        let code = level_codes[symbol].ok_or(enc_err("missing audio-level Huffman code"))?;
        bits.write_bits(code.code as u32, code.len);
        match symbol {
            17 => bits.write_bits(0, 3),
            18 => bits.write_bits(127, 7),
            _ => {}
        }
    }

    for channel in 0..channels {
        let table = &levels[channel * AUDIO_COUNT..(channel + 1) * AUDIO_COUNT];
        validate_audio_table(table)?;
    }
    let audio_codes = (0..channels)
        .map(|channel| canonical_codes(&levels[channel * AUDIO_COUNT..(channel + 1) * AUDIO_COUNT]))
        .collect::<RarResult<Vec<_>>>()?;
    for (index, &delta) in deltas.iter().enumerate() {
        let channel = index % channels;
        let code =
            audio_codes[channel][delta as usize].ok_or(enc_err("missing audio Huffman code"))?;
        bits.write_bits(code.code as u32, code.len);
    }
    Ok(bits.into_bytes())
}

fn encode_audio_table_level_symbols(levels: &[u8]) -> Vec<usize> {
    levels.iter().map(|&len| len as usize).collect()
}

fn level_code_lengths_for_symbols(symbols: &[usize]) -> [u8; LEVEL_COUNT] {
    let mut used = [false; LEVEL_COUNT];
    for &symbol in symbols {
        used[symbol] = true;
    }
    level_code_lengths_for_used_symbols(used)
}

fn level_code_lengths_for_used_symbols(used: [bool; LEVEL_COUNT]) -> [u8; LEVEL_COUNT] {
    let mut lengths = [0u8; LEVEL_COUNT];
    for (symbol, is_used) in used.into_iter().enumerate() {
        if is_used {
            lengths[symbol] = 1;
        }
    }
    huffman_assign_flat_complete_code(&mut lengths);
    lengths
}

fn validate_audio_table(lengths: &[u8]) -> RarResult<()> {
    let mut count = [0u16; 16];
    for &len in lengths {
        if len > 15 {
            return Err(enc_err("Huffman length is too large"));
        }
        if len != 0 {
            count[len as usize] += 1;
        }
    }
    validate_huffman_counts(&count)
}

fn audio_encode(input: &[u8], channels: usize) -> RarResult<Vec<u8>> {
    if channels == 0 || channels > MAX_CHANNELS {
        return Err(enc_err("audio channel count is invalid"));
    }
    let mut states = [AudioState::default(); MAX_CHANNELS];
    let mut channel_delta = 0i32;
    let mut deltas = Vec::with_capacity(input.len());
    for (index, &byte) in input.iter().enumerate() {
        let channel = index % channels;
        let state = &mut states[channel];
        state.byte_count = state.byte_count.wrapping_add(1);
        state.d4 = state.d3;
        state.d3 = state.d2;
        state.d2 = state.last_delta - state.d1;
        state.d1 = state.last_delta;

        let predicted = 8 * state.last_char
            + state.k[0] * state.d1
            + state.k[1] * state.d2
            + state.k[2] * state.d3
            + state.k[3] * state.d4
            + state.k[4] * channel_delta;
        let predicted = (predicted >> 3) & 0xff;
        let delta = (predicted as u8).wrapping_sub(byte);

        let d = (delta as i8 as i32) << 3;
        state.dif[0] = state.dif[0].wrapping_add(d.unsigned_abs());
        state.dif[1] = state.dif[1].wrapping_add((d - state.d1).unsigned_abs());
        state.dif[2] = state.dif[2].wrapping_add((d + state.d1).unsigned_abs());
        state.dif[3] = state.dif[3].wrapping_add((d - state.d2).unsigned_abs());
        state.dif[4] = state.dif[4].wrapping_add((d + state.d2).unsigned_abs());
        state.dif[5] = state.dif[5].wrapping_add((d - state.d3).unsigned_abs());
        state.dif[6] = state.dif[6].wrapping_add((d + state.d3).unsigned_abs());
        state.dif[7] = state.dif[7].wrapping_add((d - state.d4).unsigned_abs());
        state.dif[8] = state.dif[8].wrapping_add((d + state.d4).unsigned_abs());
        state.dif[9] = state.dif[9].wrapping_add((d - channel_delta).unsigned_abs());
        state.dif[10] = state.dif[10].wrapping_add((d + channel_delta).unsigned_abs());

        channel_delta = (byte.wrapping_sub(state.last_char as u8)) as i8 as i32;
        state.last_delta = channel_delta;
        state.last_char = byte as i32;

        if state.byte_count & 0x1f == 0 {
            let mut min_dif = state.dif[0];
            let mut num_min_dif = 0usize;
            state.dif[0] = 0;
            for diff_index in 1..state.dif.len() {
                if state.dif[diff_index] < min_dif {
                    min_dif = state.dif[diff_index];
                    num_min_dif = diff_index;
                }
                state.dif[diff_index] = 0;
            }
            match num_min_dif {
                1 if state.k[0] >= -16 => state.k[0] -= 1,
                2 if state.k[0] < 16 => state.k[0] += 1,
                3 if state.k[1] >= -16 => state.k[1] -= 1,
                4 if state.k[1] < 16 => state.k[1] += 1,
                5 if state.k[2] >= -16 => state.k[2] -= 1,
                6 if state.k[2] < 16 => state.k[2] += 1,
                7 if state.k[3] >= -16 => state.k[3] -= 1,
                8 if state.k[3] < 16 => state.k[3] += 1,
                9 if state.k[4] >= -16 => state.k[4] -= 1,
                10 if state.k[4] < 16 => state.k[4] += 1,
                _ => {}
            }
        }

        deltas.push(delta);
    }
    Ok(deltas)
}

#[derive(Debug, Clone, Copy, Default)]
struct AudioState {
    k: [i32; 5],
    d1: i32,
    d2: i32,
    d3: i32,
    d4: i32,
    last_delta: i32,
    last_char: i32,
    byte_count: u32,
    dif: [u32; 11],
}

// ═══════════════════════════════════════════════════════════════════════════
//  Huffman canonical codes (in-file, rars-identical)
// ═══════════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Copy)]
struct HuffmanCode {
    code: u16,
    len: u8,
}

fn canonical_codes(lengths: &[u8]) -> RarResult<Vec<Option<HuffmanCode>>> {
    let mut count = [0u16; 16];
    for &len in lengths {
        if len > 15 {
            return Err(enc_err("Huffman length is too large"));
        }
        if len != 0 {
            count[len as usize] += 1;
        }
    }
    validate_huffman_counts(&count)?;

    let mut next_code = [0u16; 16];
    let mut code = 0u16;
    for len in 1..=15 {
        code = (code + count[len - 1]) << 1;
        next_code[len] = code;
    }

    let mut codes = vec![None; lengths.len()];
    for (symbol, &len) in lengths.iter().enumerate() {
        if len == 0 {
            continue;
        }
        let code = next_code[len as usize];
        next_code[len as usize] += 1;
        codes[symbol] = Some(HuffmanCode { code, len });
    }
    Ok(codes)
}

fn validate_huffman_counts(count: &[u16; 16]) -> RarResult<()> {
    let mut available = 1i32;
    for &len_count in count.iter().skip(1) {
        available = (available << 1) - i32::from(len_count);
        if available < 0 {
            return Err(enc_err("oversubscribed Huffman table"));
        }
    }
    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════════
//  huffman_assign_flat_complete_code (ported from rars huffman.rs)
// ═══════════════════════════════════════════════════════════════════════════

fn huffman_assign_flat_complete_code(lengths: &mut [u8]) {
    let used: Vec<usize> = lengths
        .iter()
        .enumerate()
        .filter(|&(_, &len)| len != 0)
        .map(|(symbol, _)| symbol)
        .collect();
    let n = used.len();
    if n == 0 {
        return;
    }
    for len in lengths.iter_mut() {
        *len = 0;
    }
    if n == 1 {
        lengths[used[0]] = 1;
        // Pad with one phantom length-1 code so the two codes fill the space.
        let phantom = if used[0] == 0 { 1 } else { 0 };
        if phantom < lengths.len() {
            lengths[phantom] = 1;
        }
        return;
    }
    // Complete "flat" code: with k = ceil(log2 n), assign `2^k - n` symbols
    // length k-1 and the remaining `2n - 2^k` symbols length k. This satisfies
    // Kraft equality exactly.
    let k = (usize::BITS - (n - 1).leading_zeros()) as u8; // ceil(log2 n)
    let cap = 1usize << k;
    let short_count = cap - n; // symbols at length k-1
    for (i, &symbol) in used.iter().enumerate() {
        lengths[symbol] = if i < short_count { k - 1 } else { k };
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Rar20MatchFinder — in-file hash chain (rars-identical API)
// ═══════════════════════════════════════════════════════════════════════════
//
// rars' rar20 encoder uses `match_finder::MatchFinder<3>` which exposes
// `first(input, pos)`, `previous(candidate)`, and `insert(input, pos)` — a
// simple hash chain API.  Our `crate::codec::common::match_finder::MatchFinder`
// has a different API (`new`, `find_match`, `find_match_cached`, `insert`).
// To keep the encode logic byte-identical we replicate the simple hash chain
// inline, exactly as rar29.rs keeps its own bit reader in-file.

const RAR20_HASH_BITS: u32 = 16; // 64 KiB hash table
const RAR20_HASH_SIZE: usize = 1 << RAR20_HASH_BITS;

struct Rar20MatchFinder {
    head: Vec<u32>,
    prev: Vec<u32>,
    mask: usize,
    newest: usize,
}

const NO_LINK_20: u32 = u32::MAX;

impl Rar20MatchFinder {
    const NO_POSITION: usize = usize::MAX;

    fn new(window: usize) -> Self {
        let window = window.max(1).next_power_of_two();
        Self {
            head: vec![NO_LINK_20; RAR20_HASH_SIZE],
            prev: vec![0; window],
            mask: window - 1,
            newest: 0,
        }
    }

    fn hash(input: &[u8], pos: usize) -> usize {
        let value = u32::from(input[pos])
            | (u32::from(input[pos + 1]) << 8)
            | (u32::from(input[pos + 2]) << 16);
        ((value.wrapping_mul(0x9E37_79B1)) >> (32 - RAR20_HASH_BITS)) as usize
    }

    fn resolve(newest: usize, link: u32) -> usize {
        if link == NO_LINK_20 {
            return Self::NO_POSITION;
        }
        newest - (newest as u32).wrapping_sub(link) as usize
    }

    fn insert(&mut self, input: &[u8], pos: usize) {
        if pos + 3 <= input.len() {
            let hash = Self::hash(input, pos);
            self.prev[pos & self.mask] = self.head[hash];
            self.head[hash] = pos as u32;
            self.newest = self.newest.max(pos);
        }
    }

    fn first(&self, input: &[u8], pos: usize) -> usize {
        Self::resolve(self.newest, self.head[Self::hash(input, pos)])
    }

    fn previous(&self, candidate: usize) -> usize {
        let older = Self::resolve(self.newest, self.prev[candidate & self.mask]);
        if older >= candidate {
            return Self::NO_POSITION;
        }
        older
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::codec::legacy::rar20::Rar20Decoder;

    /// A fixed corpus mixing structured, constant, x86-shaped and random
    /// regions, so the per-level ladders produce distinct parses.
    fn golden_corpus() -> Vec<u8> {
        let mut data = Vec::with_capacity(48 * 1024);
        data.extend((0..12_000usize).map(|i| (i * 7 % 251) as u8));
        data.extend(std::iter::repeat_n(0x41u8, 12_000));
        while data.len() < 36_000 {
            data.extend_from_slice(&[0u8; 12]);
            for k in 0..8u32 {
                data.push(0xE8);
                data.extend_from_slice(&(k * 0x100 + 0x40).to_le_bytes());
                data.extend_from_slice(&[0x90, 0x90]);
            }
        }
        data.truncate(36_000);
        let mut x = 0x1234_5678u32;
        for _ in 0..12_000 {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            data.push((x >> 24) as u8);
        }
        data
    }

    fn fnv(bytes: &[u8]) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for &byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
        hash
    }

    /// The blocked encoder is byte-identical whether its blocks are analysed one
    /// at a time or on the pool, and its output decodes back to the input. The
    /// carried solid-chain window does not change the bytes either.
    #[cfg(feature = "parallel")]
    #[test]
    fn block_mt_matches_sequential() {
        use super::encode_member_blocks;
        let corpus = golden_corpus();
        // Larger than one 2 MiB block so there is more than one to fan out.
        let data: Vec<u8> = corpus.iter().copied().cycle().take(5_000_000).collect();
        let table = FixedEncodeTable::new().expect("table");
        let options = golden_options(3);

        // No carried history: serial and MT match, and decode back.
        let serial = encode_member_blocks(&data, &[], options, table, 1).expect("serial");
        let mt = encode_member_blocks(&data, &[], options, table, 4).expect("mt");
        assert_eq!(serial, mt, "block analyses must be scheduling-independent");
        let mut decoder = Rar20Decoder::new();
        let out = decoder
            .decode_member(&mt, data.len() as u64)
            .expect("decode");
        assert_eq!(out, data, "blocked output round-trips");

        // A carried (solid-chain) window must not change the bytes either.
        let history = &data[..64 * 1024];
        let serial_h = encode_member_blocks(&data, history, options, table, 1).expect("serial");
        let mt_h = encode_member_blocks(&data, history, options, table, 4).expect("mt");
        assert_eq!(serial_h, mt_h, "the chain window must not change the bytes");
    }

    /// Mirrors the writer's `legacy_rar20_options` ladder.
    fn golden_options(level: u8) -> EncodeOptions {
        let candidates = match level {
            1 => 16,
            2 => 64,
            3 => 256,
            4 => 512,
            _ => 1024,
        };
        EncodeOptions::new(candidates)
            .with_lazy_matching(true)
            .with_lazy_lookahead(2)
            .with_optimal_parse(level >= 4)
            .with_try_audio(level > 1)
    }

    /// The level-table token emission and slot math are byte-level contracts:
    /// a different but still valid encoding would still round-trip, so pin
    /// the exact packed bytes of a fixed corpus per level.
    #[test]
    fn packed_bytes_are_stable_across_refactors() {
        let data = golden_corpus();
        for (level, len, hash) in [
            (1u8, 14008usize, 0x9ba5_2be8_2d26_2ad1u64),
            (2, 14008, 0x9ba5_2be8_2d26_2ad1),
            (3, 14008, 0x9ba5_2be8_2d26_2ad1),
            (4, 14008, 0x9ba5_2be8_2d26_2ad1),
            (5, 14008, 0x9ba5_2be8_2d26_2ad1),
        ] {
            let mut encoder = Unpack20Encoder::with_options(golden_options(level));
            let packed = encoder.encode_member(&data).expect("encode");
            assert_eq!(packed.len(), len, "level {level} packed length");
            assert_eq!(fnv(&packed), hash, "level {level} packed bytes");
        }
    }
    fn roundtrip(data: &[u8], options: EncodeOptions) {
        let mut encoder = Unpack20Encoder::with_options(options);
        let packed = encoder.encode_member(data).expect("rar20 encode");
        let mut decoder = Rar20Decoder::new();
        let out = decoder
            .decode_member(&packed, data.len() as u64)
            .expect("rar20 decode");
        assert_eq!(out, data, "roundtrip mismatch");
    }

    fn pseudo_random(len: usize) -> Vec<u8> {
        let mut state = 0x9E37_9B97_7F4A_7C15u64;
        (0..len)
            .map(|_| {
                state ^= state >> 12;
                state ^= state << 25;
                state ^= state >> 27;
                (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u8
            })
            .collect()
    }

    /// Interleaved 16-bit stereo with a slow random walk, the shape the
    /// audio predictor is meant to catch.
    fn waveform(frames: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(frames * 4);
        let (mut l, mut r) = (0i16, 0i16);
        let mut seed = 7u32;
        for _ in 0..frames {
            l = l.wrapping_add(((seed >> 16) & 0x3f) as i16 - 30);
            r = r.wrapping_add(((seed >> 8) & 0x3f) as i16 - 20);
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            out.extend_from_slice(&l.to_le_bytes());
            out.extend_from_slice(&r.to_le_bytes());
        }
        out
    }

    /// LZ, optimal-parse and audio-block paths must each roundtrip.
    #[test]
    fn roundtrip_text_binary_audio_and_empty() {
        let text = b"the quick brown fox jumps over the lazy dog 0123456789\n".repeat(2_000);
        let binary = pseudo_random(120_000);
        let audio = waveform(40_000);
        for options in [
            EncodeOptions::new(256),
            EncodeOptions::new(256)
                .with_lazy_matching(true)
                .with_lazy_lookahead(2),
            EncodeOptions::new(512)
                .with_optimal_parse(true)
                .with_try_audio(true),
        ] {
            for data in [text.as_slice(), binary.as_slice(), audio.as_slice(), &[]] {
                roundtrip(data, options);
            }
        }
    }
}
