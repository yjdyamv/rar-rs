//! Solid-chain decode drivers.
//!
//! A chain member's bytes depend on the shared window, so decoding starts at
//! the chain head and runs forward to the target; `decode_solid_through_to`
//! additionally streams the intermediate output away.

use std::io::{self, Write};

use crate::codec::lzss_huff::DecoderState;
use crate::engine::ReadEngine;
use crate::error::RarResult;
use crate::format::rar5::COMP_METHOD_STORE;

/// Check if entry at `idx` is in a solid chain (is solid itself, or
/// the next entry after it is solid).
pub(crate) fn is_solid_chain_member(cx: &dyn ReadEngine, idx: usize) -> bool {
    let hdr = &cx.entries()[idx].header;
    if hdr.comp_solid {
        return true;
    }
    // First file in a solid group isn't flagged solid but the next one is
    if idx + 1 < cx.entries().len() && cx.entries()[idx + 1].header.comp_solid {
        return true;
    }
    false
}

/// Reset RAR5 solid state to immediately before the current chain. Keeping
/// the state and marker in lockstep is essential after a decoder or writer
/// error because the local decoder may already have been partially mutated.
fn reset_solid_decoder(cx: &mut dyn ReadEngine, chain_start: usize) {
    let ctx = cx.read_ctx_mut();
    ctx.solid_state = None;
    ctx.solid_decoded_through = chain_start as isize - 1;
}

/// Decode all files in the solid chain up through `target_idx`,
/// returning the data for `target_idx`.
pub(crate) fn decode_solid_through(
    cx: &mut dyn ReadEngine,
    target_idx: usize,
    spec: &crate::options::DecodeSpec,
) -> RarResult<Vec<u8>> {
    let mut target_data = Vec::new();
    decode_solid_through_to(cx, target_idx, &mut target_data, spec)?;
    Ok(target_data)
}

/// Find the start index of the solid chain containing `target_idx`:
/// walk back across members flagged `comp_solid` (each continues its
/// predecessor) to the first member that is not solid. A member that is
/// not solid itself starts a new group even when its predecessor is
/// solid (`-se`/`-sv` resets), so the walk must not cross it.
fn find_solid_chain_start(cx: &dyn ReadEngine, target_idx: usize) -> usize {
    let mut chain_start = target_idx;
    while cx.entries()[chain_start].header.comp_solid {
        let Some(previous) = (0..chain_start).rev().find(|&i| !cx.entries()[i].is_dir()) else {
            break;
        };
        chain_start = previous;
    }
    chain_start
}

/// Streaming variant of [`decode_solid_through`]: decodes the
/// chain up to `target_idx`, writing only the target member to
/// `writer` (intermediate members are decoded to a discard sink so the
/// shared window advances).
pub(crate) fn decode_solid_through_to(
    cx: &mut dyn ReadEngine,
    target_idx: usize,
    writer: &mut dyn Write,
    spec: &crate::options::DecodeSpec,
) -> RarResult<u64> {
    let chain_start = find_solid_chain_start(cx, target_idx);

    let can_continue = {
        let ctx = cx.read_ctx();
        ctx.solid_state.as_ref().is_some_and(|state| {
            spec.limits
                .max_memory_bytes
                .is_none_or(|limit| state.window_capacity() as u64 <= limit)
        }) && ctx.solid_decoded_through >= chain_start as isize
            && ctx.solid_decoded_through < target_idx as isize
    };
    if can_continue {
        // The caller may have tightened -mdx since the chain was started.
        crate::format::rar5::read::decode::member_dict_window(cx, chain_start, spec)?;
    } else {
        reset_solid_decoder(cx, chain_start);
    }

    let start_from = (cx.read_ctx_mut().solid_decoded_through + 1) as usize;
    let mut target_written = 0u64;
    let mut discard = io::sink();

    for i in start_from..=target_idx {
        let entry = cx.entries()[i].clone();
        if entry.is_dir() {
            continue;
        }
        // A continuation may declare a dictionary larger than the chain
        // head's (official archives do this); grow the shared window so
        // its distances stay addressable, carrying the lookbehind tail
        // and codec state forward instead of rejecting the archive.
        // `-mdx` still bounds the declared size via `member_dict_window`.
        // STORE needs no dictionary, even at the head of a chain.
        if entry.header.comp_method != COMP_METHOD_STORE {
            // decode_file_to checks these too, but only after the window
            // would have been allocated. Replay uses this call's limits.
            crate::format::dispatch::read::members::validate_entry_limits(cx, i, spec)?;
            let member_window = crate::format::rar5::read::decode::member_dict_window(cx, i, spec)?;
            let state = &mut cx.read_ctx_mut().solid_state;
            match state {
                Some(decoder) if member_window > decoder.window_capacity() => {
                    decoder.try_grow_window(member_window)?;
                }
                None => *state = Some(DecoderState::try_new(member_window)?),
                _ => {}
            }
        }
        let sink: &mut dyn Write = if i == target_idx {
            writer
        } else {
            &mut discard
        };
        let mut state = cx.read_ctx_mut().solid_state.take();
        let written = match crate::format::rar5::read::decode::decode_file_to(
            cx,
            i,
            sink,
            spec,
            state.as_mut(),
        ) {
            Ok(written) => written,
            Err(err) => {
                reset_solid_decoder(cx, chain_start);
                return Err(err);
            }
        };
        cx.read_ctx_mut().solid_state = state;
        cx.read_ctx_mut().solid_decoded_through = i as isize;
        if i == target_idx {
            target_written = written;
        }
    }

    Ok(target_written)
}
