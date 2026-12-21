//! Tokeniser: turns input plus history into priced literals, matches and
//! repeats, reusing the shared match finder across calls.
//!
//! Ported from the `rars` project (Apache-2.0) `codec/rar29.rs` encode half;
//! see NOTICE and THIRD_PARTY_LICENSES.md.

use super::*;

#[cfg(feature = "parallel")]
use std::cell::RefCell;

#[cfg(feature = "parallel")]
type FinderParts = (Vec<i32>, Vec<i32>, i32);

#[cfg(feature = "parallel")]
thread_local! {
    static FINDER_PARTS: RefCell<Option<FinderParts>> = const { RefCell::new(None) };
}

/// Take the calling thread's finder back, or build a fresh one.
///
/// Pool workers encode one member after another on the same thread, so the
/// finder's head/prev arrays are worth recycling there. A serial build makes a
/// fresh finder per member instead; `MatchFinder::reuse` does not exist without
/// the pool.
fn take_finder(combined: &[u8], options: EncodeOptions) -> MatchFinder<'_> {
    #[cfg(feature = "parallel")]
    {
        match FINDER_PARTS.with(|parts| parts.borrow_mut().take()) {
            Some((head, prev, base)) => MatchFinder::reuse(
                combined,
                4,
                MAX_ENCODER_MATCH_LENGTH,
                options.max_match_candidates,
                options.max_match_distance,
                head,
                prev,
                base,
            ),
            None => MatchFinder::new(
                combined,
                4,
                MAX_ENCODER_MATCH_LENGTH,
                options.max_match_candidates,
                options.max_match_distance,
            ),
        }
    }
    #[cfg(not(feature = "parallel"))]
    {
        MatchFinder::new(
            combined,
            4,
            MAX_ENCODER_MATCH_LENGTH,
            options.max_match_candidates,
            options.max_match_distance,
        )
    }
}

/// Keep the finder on this thread for the next member.
fn stash_finder(finder: MatchFinder<'_>) {
    #[cfg(feature = "parallel")]
    FINDER_PARTS.with(|slot| *slot.borrow_mut() = Some(finder.into_parts()));
    #[cfg(not(feature = "parallel"))]
    drop(finder);
}

// ═══════════════════════════════════════════════════════════════════════════
//  Tokenizer
// ═══════════════════════════════════════════════════════════════════════════

pub(super) fn encode_tokens_with_progress(
    input: &[u8],
    history: &[u8],
    options: EncodeOptions,
    progress: Option<&mut dyn FnMut(usize) -> bool>,
) -> RarResult<Vec<EncodeToken>> {
    let history = &history[history.len().saturating_sub(options.max_match_distance)..];
    let mut combined = Vec::with_capacity(history.len() + input.len());
    combined.extend_from_slice(history);
    combined.extend_from_slice(input);
    let finder_started = std::time::Instant::now();
    let mut finder = take_finder(&combined, options);
    if crate::tuning::present("RAR_RS_MTTIME") {
        eprintln!(
            "MTTIME rar29 finder-new bytes={} {}us",
            input.len(),
            finder_started.elapsed().as_micros()
        );
    }
    let insert_started = std::time::Instant::now();
    for history_pos in 0..history.len() {
        finder.insert(history_pos);
    }
    if crate::tuning::present("RAR_RS_MTTIME") {
        eprintln!(
            "MTTIME rar29 history-insert bytes={} {}us",
            history.len(),
            insert_started.elapsed().as_micros()
        );
    }
    let tokenize_started = std::time::Instant::now();
    let tokens = tokenize(
        &combined,
        history.len(),
        combined.len(),
        &mut finder,
        options,
        progress,
    );
    if crate::tuning::present("RAR_RS_MTTIME") {
        eprintln!(
            "MTTIME rar29 tokenize bytes={} {}ms",
            input.len(),
            tokenize_started.elapsed().as_millis()
        );
    }
    stash_finder(finder);
    tokens
}

// RAR4 codes one member in 64 KiB blocks, each of which needs a finder over
// `history + block`. Building a fresh `MatchFinder` per block allocates and
// clears a 4 MB `head`, and re-inserting the block's history on top of that
// measured 34 ns/B together — 35% of a `-m1` run on a 13.9 MB kernel image,
// for setup rather than search. These two keep the arrays alive per worker
// thread instead; the epoch in `MatchFinder::reuse` is what makes that safe
// without a clear.
/// Tokenise `combined[start..end]` against `finder`, which must already index
/// every position before `start` and be visible up to `end`.
///
/// The caller owns the finder so one member can share it across its blocks.
fn tokenize(
    combined: &[u8],
    start: usize,
    end: usize,
    finder: &mut MatchFinder<'_>,
    options: EncodeOptions,
    mut progress: Option<&mut dyn FnMut(usize) -> bool>,
) -> RarResult<Vec<EncodeToken>> {
    let mut tokens = Vec::new();
    let mut pos = start;
    let mut state = EncoderMatchState::default();
    let mut next_report = 0usize;
    let mut pending_match: Option<MatchCandidate> = None;
    // Two-byte repeats within `SHORT_MATCH_MAX_OFFSET` have their own symbol
    // (263..270, length implied). The shared finder hashes four bytes and is
    // built with `min_match = 4`, so it can never report one - which is why our
    // streams carry none while WinRAR's `-m3` stream carries 112,261. This
    // table tracks the nearest position of each byte pair so the parser can.
    // Seeding it from the window just before `start` keeps a block's parse
    // identical whether the sequential path or a parallel worker ran it: both
    // see the same `combined`.
    let mut pair_seen = vec![0u32; 1 << 16];
    // `combined[p + 1]` must stay in bounds: an empty member at the end of the
    // carried window tokenizes `start == combined.len()`, so clamp one short.
    let seed_end = start.min(combined.len().saturating_sub(1));
    for p in start.saturating_sub(SHORT_MATCH_MAX_OFFSET)..seed_end {
        let key = u16::from_le_bytes([combined[p], combined[p + 1]]);
        pair_seen[key as usize] = p as u32 + 1;
    }
    while pos < end {
        // Take the previous occurrence of this pair before overwriting it.
        let mut pair_previous = 0u32;
        if pos + 1 < end {
            let key = u16::from_le_bytes([combined[pos], combined[pos + 1]]);
            pair_previous = pair_seen[key as usize];
            pair_seen[key as usize] = pos as u32 + 1;
        }
        let candidate = pending_match
            .take()
            .or_else(|| best_match(pos, end, finder, options, &state));
        if let Some(candidate) = candidate {
            let (emit_literal, cached_next) =
                lazy_match_decision(pos, end, finder, options, &state, candidate);
            if emit_literal {
                tokens.push(EncodeToken::Literal(combined[pos]));
                pos += 1;
                pending_match = cached_next;
                continue;
            }
            let MatchCandidate { length, offset, .. } = candidate;
            tokens.push(EncodeToken::Match { length, offset });
            state.remember(length, offset);
            // The shared finder already inserted the match start; index the
            // covered interior positions so future matches can reference them.
            for history_pos in (pos + 1)..(pos + length) {
                finder.insert(history_pos);
                if history_pos + 1 < end {
                    let key =
                        u16::from_le_bytes([combined[history_pos], combined[history_pos + 1]]);
                    pair_seen[key as usize] = history_pos as u32 + 1;
                }
            }
            pos += length;
        } else if pair_previous != 0
            && (1..=SHORT_MATCH_MAX_OFFSET).contains(&(pos - (pair_previous as usize - 1)))
        {
            // Advance the ring the way the coder will. A two-byte match can
            // still take the last-length or repeat-offset form, and both update
            // `old_offsets` differently from the short form, so assuming the
            // short form here would leave this state out of step with the
            // stream the parser goes on to choose against.
            let offset = pos - (pair_previous as usize - 1);
            if matches!(state.encode_match(2, offset)?, EncodedMatch::Short { .. }) {
                state.remember_short(offset);
            } else {
                state.remember(2, offset);
            }
            tokens.push(EncodeToken::Match { length: 2, offset });
            finder.insert(pos + 1);
            pos += 2;
        } else {
            tokens.push(EncodeToken::Literal(combined[pos]));
            pos += 1;
        }
        let consumed = pos.saturating_sub(start);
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
    if progress.is_some_and(|report| !report(end - start)) {
        return Err(RarError::Cancelled);
    }
    Ok(tokens)
}
