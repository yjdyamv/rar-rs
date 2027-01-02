//! RAR5/RAR7 (v70) LZSS+Huffman decoder.
//!
//! Role split:
//! - [`symbols`] — the symbol-stream state machine (block framing,
//!   checksums, Huffman tables, cache/repeat resolution),
//! - [`api`] — public entry points and the single window/output loop,
//! - [`analysis`] — symbol-stream analysis/tracing tooling over
//!   [`symbols`],
//! - [`tables`] — Huffman-table reading and length/distance/filter
//!   primitives.
//!
//! Shared vocabulary ([`DecoderState`], [`DecodeOptions`]) and the pending
//! filter record passed between parse and api live here.
//!
//! Clean-room implementation for software conservation and educational
//! purposes. Bitstream format derived from analysis of libarchive's
//! `archive_read_support_format_rar5.c`, Copyright (c) 2018 Grzegorz Antoniak,
//! an independent BSD-2-Clause licensed implementation.
//!
//! License: BSD-2-Clause

mod analysis;
mod api;
mod symbols;
mod tables;
#[cfg(test)]
mod tests;

pub use analysis::{BlockStat, StreamAnalysis, TraceSymbol, analyze_stream};
pub(crate) use api::{checked_dict_size, checked_window_bytes, decode_blocks, decode_standalone};
pub use api::{decode_raw, decode_to_writer};

use symbols::SymbolState;

use crate::codec::primitives::window::SlidingWindow;
use crate::error::{RarError, RarResult};
use crate::version::ArchiveVersion;

/// A filter record parsed from the symbol stream and awaiting its region.
struct PendingFilter {
    filter_type: u8,
    block_start: u64,
    block_length: u64,
    channels: u8,
    applied: bool,
}

/// Persistent decoder state for solid archive support.
///
/// In a solid archive, the sliding window and the symbol-stream state
/// (distance cache, Huffman tables) carry over between files. The fields are
/// codec-private; the archive layer only creates and holds the state.
pub struct DecoderState {
    window: SlidingWindow,
    symbols: SymbolState,
}

impl DecoderState {
    /// Fresh decoder state with a sliding window of `dict_size` bytes.
    ///
    /// Panics with a clear message if `dict_size` is zero or not a power of
    /// two, or if the window allocation fails. Use [`Self::try_new`] to get a
    /// classified error instead.
    pub fn new(dict_size: usize) -> Self {
        Self::try_new(dict_size)
            .unwrap_or_else(|error| panic!("DecoderState::new({dict_size}): {error}"))
    }

    /// Fallible constructor for [`DecoderState`](Self).
    ///
    /// Rejects a zero or non-power-of-two dictionary size and reports a
    /// failed window allocation as an error instead of aborting.
    pub fn try_new(dict_size: usize) -> RarResult<Self> {
        let window = SlidingWindow::try_new(dict_size).ok_or_else(|| {
            if SlidingWindow::is_valid_size(dict_size) {
                RarError::limit_exceeded(
                    u64::try_from(dict_size).unwrap_or(u64::MAX),
                    format!("cannot allocate {dict_size}-byte decoder dictionary window"),
                )
            } else {
                RarError::invalid_option(format!(
                    "decoder dictionary size {dict_size} must be a non-zero power of two"
                ))
            }
        })?;
        Ok(DecoderState {
            window,
            symbols: SymbolState::default(),
        })
    }

    /// Capacity, in bytes, of the shared window.
    pub fn window_capacity(&self) -> usize {
        self.window.capacity()
    }

    /// Grow the shared window to `new_capacity` (a larger power of two),
    /// carrying the lookbehind tail, distance cache, last-length state and
    /// Huffman tables forward. A no-op when the window is already at least
    /// that large.
    ///
    /// Panics with a clear message if `new_capacity` is zero or not a power
    /// of two, or if the new window allocation fails. Use
    /// [`Self::try_grow_window`] to get a classified error instead.
    pub fn grow_window(&mut self, new_capacity: usize) {
        self.try_grow_window(new_capacity)
            .unwrap_or_else(|error| panic!("DecoderState::grow_window({new_capacity}): {error}"));
    }

    /// Fallible version of [`Self::grow_window`].
    pub fn try_grow_window(&mut self, new_capacity: usize) -> RarResult<()> {
        self.window.try_grow(new_capacity).ok_or_else(|| {
            if SlidingWindow::is_valid_size(new_capacity) {
                RarError::limit_exceeded(
                    u64::try_from(new_capacity).unwrap_or(u64::MAX),
                    format!("cannot grow decoder dictionary window to {new_capacity} bytes"),
                )
            } else {
                RarError::invalid_option(format!(
                    "decoder dictionary size {new_capacity} must be a non-zero power of two"
                ))
            }
        })
    }
}

/// Options for decoding one member.
///
/// `dict_size_log` sizes the window for standalone members only: when
/// `state` is carried (solid chains), the state owns its window and the
/// log is ignored by construction.
#[derive(Default)]
pub struct DecodeOptions<'a> {
    /// WinRAR compression method byte: 0 = store, 1..=5 = fastest..best.
    pub method: u8,
    /// Expected decompressed size in bytes.
    pub unpacked_size: u64,
    /// Dictionary size as log2(size/128KB), 0 = 128KB. Used when `state`
    /// is `None`.
    pub dict_size_log: u8,
    /// Actual dictionary size in bytes (RAR7, `comp_version` 1): may be
    /// non-power-of-two; the window rounds up to a power of two.
    pub dict_size_bytes: Option<u64>,
    /// RAR7 algorithm variant (extended distance codes, `v70`).
    pub variant: ArchiveVersion,
    /// Shared decoder state for solid-chain continuity (`None` for
    /// standalone members).
    pub state: Option<&'a mut DecoderState>,
}

impl<'a> DecodeOptions<'a> {
    /// Create options for decoding one member with `method`, expected
    /// `unpacked_size` bytes and the given dictionary size; the remaining
    /// fields carry their defaults (RAR5 v50, no solid state).
    pub fn new(method: u8, unpacked_size: u64, dictionary: crate::options::DictionarySize) -> Self {
        let (dict_size_log, dict_size_bytes) = match dictionary.rar5_log() {
            Some(log) => (log, None),
            None => (0, Some(dictionary.bytes())),
        };
        Self {
            method,
            unpacked_size,
            dict_size_log,
            dict_size_bytes,
            variant: ArchiveVersion::default(),
            state: None,
        }
    }
}
