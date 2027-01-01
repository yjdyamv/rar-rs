//! Member reads by archive-order catalog index.

use std::io::Write;

use crate::engine::ReadEngine;
use crate::error::{RarError, RarResult};
use crate::options::DecodeSpec;

/// Read an entry selected by its archive-order catalog index.
pub(crate) fn read_entry_at(
    cx: &mut dyn ReadEngine,
    target_idx: usize,
    spec: &DecodeSpec,
) -> RarResult<Vec<u8>> {
    if target_idx >= cx.entries().len() {
        return Err(RarError::invalid_state(
            "entry index is outside the current catalog",
        ));
    }
    crate::format::dispatch::read::members::validate_entry_limits(cx, target_idx, spec)?;
    crate::format::dispatch::read::decode_entry_at(cx, target_idx, spec)
}

/// Stream an entry selected by its archive-order catalog index.
pub(crate) fn copy_entry_to_index(
    cx: &mut dyn ReadEngine,
    target_idx: usize,
    writer: &mut dyn Write,
    spec: &DecodeSpec,
) -> RarResult<u64> {
    if target_idx >= cx.entries().len() {
        return Err(RarError::invalid_state(
            "entry index is outside the current catalog",
        ));
    }
    crate::format::dispatch::read::members::validate_entry_limits(cx, target_idx, spec)?;
    crate::format::dispatch::read::decode_entry_to(cx, target_idx, writer, spec)
}
