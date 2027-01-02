//! Solid-chain decode drivers. A chain member depends on the window left
//! by its predecessors, even when only the last member is requested.

use std::io::{self, Write};

use crate::codec::lzss_huff::DecoderState;
use crate::engine::{ReadEngine, SolidCursor};
use crate::error::RarResult;
use crate::format::rar5::COMP_METHOD_STORE;
use crate::options::DecodeSpec;

/// The unflagged head must start a decoder too. Directories do not
/// participate in the chain, even between the head and first continuation.
pub(crate) fn is_solid_chain_member(cx: &dyn ReadEngine, idx: usize) -> bool {
    let entries = cx.entries();
    !entries[idx].is_dir()
        && (entries[idx].header.comp_solid
            || entries[idx + 1..]
                .iter()
                .find(|entry| !entry.is_dir())
                .is_some_and(|entry| entry.header.comp_solid))
}

pub(crate) fn decode_solid_through(
    cx: &mut dyn ReadEngine,
    target_idx: usize,
    spec: &DecodeSpec,
) -> RarResult<Vec<u8>> {
    let mut target_data = Vec::new();
    decode_solid_through_to(cx, target_idx, &mut target_data, spec)?;
    Ok(target_data)
}

/// Walk only the unseen gap. Reaching the known prefix proves membership;
/// a new unflagged file before it is a reset, not a continuation. A seek
/// within the prefix still needs decoder replay, but not another lookup.
fn find_solid_chain_start(cx: &mut dyn ReadEngine, target: usize) -> usize {
    let prefix = cx
        .read_ctx()
        .solid_cursor
        .as_ref()
        .map(|c| c.first..=c.through);
    let mut first = target;
    for i in (0..=target).rev() {
        #[cfg(test)]
        {
            cx.read_ctx_mut().solid_lookup_visits += 1;
        }
        if let Some(known) = &prefix
            && known.contains(&i)
        {
            return *known.start();
        }
        let entry = &cx.entries()[i];
        if entry.is_dir() {
            continue;
        }
        first = i;
        if !entry.header.comp_solid {
            break;
        }
    }
    first
}

/// Stream the target to `writer`, discarding intermediate output only
/// after checking it. Taking the cursor before advancing means any error
/// or unwind invalidates the partially mutated decoder as well as its index.
pub(crate) fn decode_solid_through_to(
    cx: &mut dyn ReadEngine,
    target_idx: usize,
    writer: &mut dyn Write,
    spec: &DecodeSpec,
) -> RarResult<u64> {
    let first = find_solid_chain_start(cx, target_idx);
    let dict_limit = spec.limits.max_dict_size;
    let cursor = cx.read_ctx_mut().solid_cursor.take().filter(|c| {
        c.first == first && c.through < target_idx
            // Replay under a changed -mdx. Any intermediate member (not
            // just the head) could have declared a larger dictionary.
            && c.dict_limit == dict_limit
            && spec.limits.max_memory_bytes.is_none_or(|limit| c.decoder.window_capacity() as u64 <= limit)
    });
    let (start, mut state) = match cursor {
        Some(c) => (c.through + 1, Some(c.decoder)),
        None => (first, None),
    };
    let mut target_written = 0;
    let mut discard = io::sink();
    for i in start..=target_idx {
        let entry = &cx.entries()[i];
        if entry.is_dir() {
            continue;
        }
        if entry.header.comp_method != COMP_METHOD_STORE {
            // Preflight before allocating or growing the shared window.
            crate::format::dispatch::read::members::validate_entry_limits(cx, i, spec)?;
            let window = super::decode::member_dict_window(cx, i, spec)?;
            match &mut state {
                Some(decoder) if window > decoder.window_capacity() => {
                    decoder.try_grow_window(window)?
                }
                None => state = Some(DecoderState::try_new(window)?),
                _ => {}
            }
        }
        let sink: &mut dyn Write = if i == target_idx {
            writer
        } else {
            &mut discard
        };
        target_written = super::decode::decode_file_to(cx, i, sink, spec, state.as_mut())?;
    }
    cx.read_ctx_mut().solid_cursor = state.map(|decoder| SolidCursor {
        first,
        through: target_idx,
        decoder,
        dict_limit,
    });
    Ok(target_written)
}
