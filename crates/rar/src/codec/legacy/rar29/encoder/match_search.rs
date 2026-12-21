//! Slot and bit-cost helpers plus the LZ candidate search (`best_match` and
//! the lazy lookahead) used by the tokeniser.
//!
//! Ported from the `rars` project (Apache-2.0) `codec/rar29.rs` encode half;
//! see NOTICE and THIRD_PARTY_LICENSES.md.

use super::*;

// ═══════════════════════════════════════════════════════════════════════════
//  Slot / cost helpers
// ═══════════════════════════════════════════════════════════════════════════

pub(super) fn length_slot_for_match(length: usize) -> RarResult<(usize, usize)> {
    encode_core::length_slot_for_match(length).map_err(enc_err)
}

pub(super) fn length_slot_for_repeat_match(length: usize) -> RarResult<(usize, usize)> {
    if length < 2 {
        return Err(enc_err("repeat match length is too short"));
    }
    encode_core::slot_for(&LENGTH_BASES, &LENGTH_BITS, length - 2)
        .ok_or_else(|| enc_err("repeat match length is too long"))
}

pub(super) fn offset_slot_for_match(offset: usize) -> RarResult<(usize, usize)> {
    encode_core::offset_slot_for(offset, &OFFSET_BASES, &OFFSET_BITS).map_err(enc_err)
}

/// The short-distance symbol and extra bits for `offset`, if the format's
/// short table reaches it: offsets 1..=256, in eight slots carrying 2..6 bits.
pub(super) fn short_offset_slot(offset: usize) -> Option<(usize, usize)> {
    let adjusted = offset.checked_sub(1)?;
    encode_core::slot_for(&SHORT_BASES, &SHORT_BITS, adjusted)
}

fn estimated_match_cost(
    state: &EncoderMatchState,
    length: usize,
    offset: usize,
) -> RarResult<usize> {
    match state.encode_match(length, offset)? {
        EncodedMatch::LastLengthRepeat => Ok(2),
        EncodedMatch::RepeatOffset { length_slot, .. } => {
            Ok(5 + usize::from(LENGTH_BITS[length_slot]))
        }
        EncodedMatch::Fresh {
            length_slot,
            offset_slot,
            ..
        } => {
            let low_offset_cost = usize::from(offset_slot > 9) * 4;
            Ok(8 + usize::from(LENGTH_BITS[length_slot])
                + usize::from(OFFSET_BITS[offset_slot])
                + low_offset_cost)
        }
        EncodedMatch::Short { index, .. } => Ok(8 + usize::from(SHORT_BITS[index])),
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Match search
// ═══════════════════════════════════════════════════════════════════════════

pub(super) fn best_match(
    pos: usize,
    end: usize,
    finder: &mut MatchFinder,
    options: EncodeOptions,
    state: &EncoderMatchState,
) -> Option<MatchCandidate> {
    let max_length = (end - pos).min(MAX_ENCODER_MATCH_LENGTH);
    if options.max_match_candidates == 0 || pos + 3 >= end || max_length < 4 {
        return None;
    }
    // The shared finder checks the 4-slot repeat-offset cache itself; carry
    // RAR29's old_offsets as that cache.
    let mut cache = [0u32; DIST_CACHE_SIZE];
    for (slot, &offset) in cache.iter_mut().zip(state.old_offsets.iter()) {
        *slot = offset as u32;
    }
    let (offset, length) = finder.find_match_cached(pos, &cache);
    if length < 4 || offset == 0 || offset > options.max_match_distance {
        return None;
    }
    let Ok(score) = estimated_match_cost(state, length, offset) else {
        return None;
    };
    Some(MatchCandidate {
        length,
        offset,
        score: (length as isize * 8) - score as isize,
    })
}

pub(super) fn lazy_match_decision(
    pos: usize,
    end: usize,
    finder: &mut MatchFinder,
    options: EncodeOptions,
    state: &EncoderMatchState,
    current: MatchCandidate,
) -> (bool, Option<MatchCandidate>) {
    if !options.lazy_matching || pos + 1 >= end {
        return (false, None);
    }
    let lookahead = options.lazy_lookahead.max(1);
    let mut cached_next = None;
    for offset in 1..=lookahead {
        if pos + offset >= end {
            break;
        }
        let next = best_match(pos + offset, end, finder, options, state);
        if offset == 1 {
            cached_next = next;
        }
        let skipped_literal_score = offset as isize * 8;
        if next.is_some_and(|next| next.score > current.score + skipped_literal_score) {
            return (true, cached_next);
        }
    }
    (false, None)
}
