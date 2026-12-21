//! PPMd member encoding for m4/m5: the escape-token cost model, the hybrid
//! LZ/PPMd tokeniser, and the packed-block entry points.
//!
//! Ported from the `rars` project (Apache-2.0) `codec/rar29.rs` encode half;
//! see NOTICE and THIRD_PARTY_LICENSES.md.

use super::*;

// ═══════════════════════════════════════════════════════════════════════════
//  PPMd member encoding (m4/m5) — Phase 2
// ═══════════════════════════════════════════════════════════════════════════

fn ppmd_err(e: crate::codec::legacy::ppmd::Error) -> RarError {
    RarError::format(format!("RAR 2.9 PPMd encode: {e}"))
}

/// Code a member as PPMd, continuing `model` when `continuing` (0x80 header)
/// or starting a fresh order-8 / 25 MiB model (0xA7 + dict byte header). The
/// advanced model comes back so the caller can store it for the next PPMd
/// member; nothing here reads or writes the encoder, which is what lets the
/// solid search run this trial on a pool worker while it codes the LZ
/// candidates.
///
/// `limit` (a fixed cap in bytes) and `live_limit` (a counter the LZ candidates
/// keep lowering) bound the size the coded member may reach before it can no
/// longer beat the LZ result. The serial search knows the LZ winner up front and
/// passes it as `limit`; the parallel search passes the counter its LZ
/// candidates keep lowering while the trial runs. Either way the bound never
/// sits below the final LZ winner, and a PPMd member is only emitted when it is
/// *strictly* smaller, so a trial that runs past the cap had already lost —
/// giving up cannot change the bytes. Both `None` codes it out in full; a trial
/// that gives up returns `None` and the model it carried is discarded, exactly
/// as a losing trial's always is.
pub(super) fn ppmd_chain_packed(
    input: &[u8],
    model: Option<Box<crate::codec::legacy::ppmd::PpmdDecoder>>,
    continuing: bool,
    limit: Option<usize>,
    live_limit: Option<&std::sync::atomic::AtomicUsize>,
) -> RarResult<Option<(Vec<u8>, crate::codec::legacy::ppmd::PpmdDecoder)>> {
    use crate::codec::legacy::ppmd::PpmdEncoder;
    let mut out = Vec::new();
    let mut encoder = match (continuing, model) {
        (true, Some(model)) => {
            out.push(0x80 | (PPMD_ORDER as u8 - 1)); // continuing header
            PpmdEncoder::continuing(*model, PPMD_ESC)
        }
        _ => {
            out.push(0x80 | 0x20 | (PPMD_ORDER as u8 - 1));
            out.push(PPMD_DICTIONARY_MB - 1);
            PpmdEncoder::new(PPMD_ORDER, PPMD_ESC, usize::from(PPMD_DICTIONARY_MB))
                .map_err(ppmd_err)?
        }
    };
    let header = out.len();
    let cap_fn = move || {
        let bound = match (limit, live_limit) {
            (Some(fixed), Some(live)) => fixed.min(live.load(std::sync::atomic::Ordering::Relaxed)),
            (Some(fixed), None) => fixed,
            (None, Some(live)) => live.load(std::sync::atomic::Ordering::Relaxed),
            (None, None) => return f64::INFINITY,
        };
        bound.saturating_sub(header) as f64 * 8.0
    };
    let cap: Option<&dyn Fn() -> f64> = if limit.is_none() && live_limit.is_none() {
        None
    } else {
        Some(&cap_fn)
    };
    if !encode_ppmd_hybrid(input, &mut encoder, cap)? {
        return Ok(None);
    }
    let (packed, model) = encoder.finish_keeping_model().map_err(ppmd_err)?;
    out.extend_from_slice(&packed);
    Ok(Some((out, model)))
}

/// One way of pricing an escape token: `length * literal_bits` is what the
/// model would charge to code those bytes as literals, so an escape pays
/// when that exceeds the measured cost of the token plus the context-break
/// overhead. The slots are EMA-smoothed against the range coder's real
/// per-token bit cost as the member is coded (ported from rars).
struct PpmdTokenCosts {
    literal_bits: f64,
    match_bits: f64,
    repeat_bits: f64,
}

impl PpmdTokenCosts {
    fn new() -> Self {
        Self {
            literal_bits: PPMD_LITERAL_BITS_SEED,
            match_bits: PPMD_MATCH_BITS_SEED,
            repeat_bits: PPMD_REPEAT_BITS_SEED,
        }
    }

    fn match_pays(&self, length: usize) -> bool {
        length as f64 * self.literal_bits > self.match_bits + PPMD_CONTEXT_BREAK_BITS
    }

    fn repeat_pays(&self, length: usize) -> bool {
        length as f64 * self.literal_bits > self.repeat_bits + PPMD_CONTEXT_BREAK_BITS
    }

    fn record_literal(&mut self, bits: f64) {
        ema(&mut self.literal_bits, bits, PPMD_LITERAL_EMA_WEIGHT);
    }

    fn record_match(&mut self, bits: f64) {
        ema(&mut self.match_bits, bits, PPMD_TOKEN_EMA_WEIGHT);
    }

    fn record_repeat(&mut self, bits: f64) {
        ema(&mut self.repeat_bits, bits, PPMD_TOKEN_EMA_WEIGHT);
    }
}

fn ema(slot: &mut f64, sample: f64, weight: f64) {
    *slot += weight * (sample - *slot);
}

/// Length of an offset-one run (`input[pos] == input[pos-1]` repeated),
/// 4..=259, or `None`.
fn ppmd_offset_one_repeat(input: &[u8], pos: usize) -> Option<usize> {
    if pos == 0 || input[pos] != input[pos - 1] {
        return None;
    }
    let mut length = 0usize;
    while pos + length < input.len()
        && input[pos + length] == input[pos - 1]
        && length < MAX_PPMD_REPEAT_LENGTH
    {
        length += 1;
    }
    (length >= 4).then_some(length)
}

/// Feed the member through PPMd, escaping to an LZ token only where the
/// tokeniser prices it cheaper than letting the model code the same bytes
/// as literals (ported from rars `encode_ppmd_hybrid`). Tokenising and
/// encoding are one loop so each decision can read the cost of the last one
/// straight off the range coder.
///
/// The match finder covers only the member itself (a PPMd block's escape
/// matches are intra-member); the model carries the cross-member context.
///
/// `limit_bits` bounds the trial: the range coder only appends bytes, so once
/// the coded size passes the bound the member can no longer win and the trial
/// returns `false` early. Callers that keep the result (a member actually
/// coded as PPMd) pass `None`.
fn encode_ppmd_hybrid(
    input: &[u8],
    encoder: &mut PpmdEncoder,
    limit_bits: Option<&dyn Fn() -> f64>,
) -> RarResult<bool> {
    let mut costs = PpmdTokenCosts::new();
    let mut finder = MatchFinder::new(
        input,
        MIN_PPMD_MATCH_LENGTH,
        MAX_PPMD_MATCH_LENGTH,
        MAX_MATCH_CANDIDATES,
        MAX_ENCODER_MATCH_OFFSET,
    );
    let mut pos = 0usize;
    let mut search_from = 0usize;
    while pos < input.len() {
        if let Some(limit_bits) = limit_bits
            && encoder.spent_bits() > limit_bits()
        {
            return Ok(false);
        }
        if let Some(length) = ppmd_offset_one_repeat(input, pos)
            && costs.repeat_pays(length)
        {
            let before = encoder.spent_bits();
            encoder.encode_repeat_offset_one(length).map_err(ppmd_err)?;
            costs.record_repeat(encoder.spent_bits() - before);
            for history_pos in pos..pos + length {
                finder.insert(history_pos);
            }
            pos += length;
            continue;
        }

        if pos >= search_from {
            // find_match inserts `pos` itself before searching.
            let (offset, length) = finder.find_match(pos);
            if length >= MIN_PPMD_MATCH_LENGTH && offset >= 2 && costs.match_pays(length) {
                let before = encoder.spent_bits();
                encoder.encode_match(offset, length).map_err(ppmd_err)?;
                costs.record_match(encoder.spent_bits() - before);
                for history_pos in pos + 1..pos + length {
                    finder.insert(history_pos);
                }
                pos += length;
                continue;
            }
            // Rejected match: `pos` was already inserted; back off the
            // search for a few positions and code literals.
            search_from = pos + PPMD_REJECT_SEARCH_COOLDOWN;
        } else {
            finder.insert(pos);
        }

        let before = encoder.spent_bits();
        encoder.encode_literal(input[pos]).map_err(ppmd_err)?;
        costs.record_literal(encoder.spent_bits() - before);
        pos += 1;
    }
    Ok(true)
}

/// Code one member as a single fresh-model PPMd block (order-8, 25 MiB
/// suballocator), optionally escaping LZ matches into the model.
/// Returns the wire bytes: `[0x80|0x20|order-1][dict_mb-1]` + range-coded
/// payload. The model is not retained; solid-chain continuation lives in
/// [`ppmd_chain_packed`].
pub(crate) fn encode_ppmd_member_packed(input: &[u8], lz_escapes: bool) -> RarResult<Vec<u8>> {
    let mut out = vec![0x80 | 0x20 | (PPMD_ORDER as u8 - 1), PPMD_DICTIONARY_MB - 1];
    let mut encoder =
        PpmdEncoder::new(PPMD_ORDER, PPMD_ESC, PPMD_DICTIONARY_MB as usize).map_err(ppmd_err)?;
    if lz_escapes {
        encode_ppmd_hybrid(input, &mut encoder, None)?;
    } else {
        for &byte in input {
            encoder.encode_literal(byte).map_err(ppmd_err)?;
        }
    }
    let (packed, _model) = encoder.finish_keeping_model().map_err(ppmd_err)?;
    out.extend_from_slice(&packed);
    Ok(out)
}
