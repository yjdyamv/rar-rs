//! Public decode entry points over the single decoding engine.
//!
//! Every entry point runs the same window loop over
//! [`SymbolReader`]: `decode_raw` collects the
//! output into a buffer, while [`decode_to_writer`] streams through
//! `OutputSink`, which applies pending filters before bytes leave and bounds
//! held-back output by [`MAX_STREAMING_FILTER_BUFFER`]. The solid-chain entry
//! points reuse the window and symbol state owned by
//! [`super::DecoderState`].
#![deny(clippy::cast_possible_truncation)] // filter records are untrusted; their offsets/lengths must not truncate to `usize`

use super::*;

use super::symbols::{Symbol, SymbolReader, SymbolState};
use crate::codec::primitives::filters::apply_filter_decode_in_place;
use crate::error::{RarError, RarResult};

/// Decode RAR5 compressed data into a buffer.
///
/// - `data`: raw compressed bytes (the data area from the file block)
/// - `unpacked_size`: expected decompressed size in bytes
pub fn decode_raw(data: &[u8], unpacked_size: u64, opts: DecodeOptions<'_>) -> RarResult<Vec<u8>> {
    let mut output = Vec::new();
    decode_to_writer(data, unpacked_size, opts, &mut output)?;
    Ok(output)
}

/// Maximum bytes of decompressed output held back for RAR5 filters during
/// streaming decode. Filtered regions beyond this are rejected instead of
/// buffering the whole member.
pub const MAX_STREAMING_FILTER_BUFFER: u64 = 64 * 1024 * 1024;

/// Decode RAR5 compressed data, streaming output to `writer` instead of
/// allocating the whole member. Returns the number of bytes written.
///
/// Filters are applied before bytes leave the stream; the total held-back
/// region is bounded by [`MAX_STREAMING_FILTER_BUFFER`].
pub fn decode_to_writer(
    data: &[u8],
    unpacked_size: u64,
    opts: DecodeOptions<'_>,
    writer: &mut dyn std::io::Write,
) -> RarResult<u64> {
    if unpacked_size == 0 {
        return Ok(0);
    }
    match opts.state {
        Some(st) => run_engine(
            Input::Slice(Some(data)),
            unpacked_size,
            &mut st.window,
            &mut st.symbols,
            opts.variant,
            writer,
        ),
        None => decode_standalone_to_writer(
            data,
            unpacked_size,
            opts.dict_size_log,
            opts.dict_size_bytes,
            opts.variant,
            writer,
        ),
    }
}

/// Decode a standalone member (no solid state) to a writer.
pub fn decode_standalone_to_writer(
    data: &[u8],
    unpacked_size: u64,
    dict_size_log: u8,
    dict_size_bytes: Option<u64>,
    variant: ArchiveVersion,
    writer: &mut dyn std::io::Write,
) -> RarResult<u64> {
    let dict_size = checked_dict_size(dict_size_log, dict_size_bytes)?;
    let mut window = SlidingWindow::try_new(dict_size).ok_or_else(|| {
        RarError::limit_exceeded(
            u64::try_from(dict_size).unwrap_or(u64::MAX),
            format!("cannot allocate {dict_size}-byte decoder dictionary window"),
        )
    })?;
    let mut symbols = SymbolState::default();
    run_engine(
        Input::Slice(Some(data)),
        unpacked_size,
        &mut window,
        &mut symbols,
        variant,
        writer,
    )
}

/// Decode RAR5/RAR7 compressed data (standalone, no solid state).
pub(crate) fn decode_standalone(
    data: &[u8],
    unpacked_size: u64,
    dict_size_log: u8,
    dict_size_bytes: Option<u64>,
    variant: ArchiveVersion,
) -> RarResult<Vec<u8>> {
    let mut output = Vec::new();
    decode_standalone_to_writer(
        data,
        unpacked_size,
        dict_size_log,
        dict_size_bytes,
        variant,
        &mut output,
    )?;
    Ok(output)
}

/// Compute the rounded window in `u64` so memory limits can be checked even
/// when the window exceeds the host address space.
///
/// For RAR5 (`dict_size_bytes == None`) the size comes from the 4-bit log
/// field (up to 4 GiB); for RAR7 the actual byte count is given (up to
/// 126 GiB, possibly non-power-of-two — the window rounds up to a power of
/// two so the circular buffer keeps its fast mask arithmetic).
pub(crate) fn checked_window_bytes(
    dict_size_log: u8,
    dict_size_bytes: Option<u64>,
) -> RarResult<u64> {
    let bytes = match dict_size_bytes {
        Some(bytes) => bytes,
        None => {
            if dict_size_log > 15 {
                return Err(RarError::format(format!(
                    "dictionary size log {dict_size_log} exceeds supported maximum 15"
                )));
            }
            (128u64 * 1024) << dict_size_log
        }
    };
    if bytes > crate::options::MAX_RAR7_DICTIONARY_BYTES {
        return Err(RarError::limit_exceeded(
            crate::options::MAX_RAR7_DICTIONARY_BYTES,
            format!(
                "dictionary size {bytes} exceeds the supported maximum {} bytes",
                crate::options::MAX_RAR7_DICTIONARY_BYTES
            ),
        ));
    }
    // The format ceiling above keeps the rounded size within u64.
    Ok(bytes.next_power_of_two())
}

/// Convert the validated window to the host size only for allocation.
pub(crate) fn checked_dict_size(
    dict_size_log: u8,
    dict_size_bytes: Option<u64>,
) -> RarResult<usize> {
    let bytes = checked_window_bytes(dict_size_log, dict_size_bytes)?;
    usize::try_from(bytes).map_err(|_| {
        RarError::format(format!(
            "dictionary size {bytes} overflows host address space"
        ))
    })
}

/// Supply complete RAR5 blocks rather than a complete packed member. The
/// exact-read callback owns fragment validation, CBC carry and cancellation.
pub(crate) fn decode_blocks(
    read: &mut dyn FnMut(&mut [u8]) -> RarResult<()>,
    unpacked_size: u64,
    state: &mut DecoderState,
    variant: ArchiveVersion,
    writer: &mut dyn std::io::Write,
) -> RarResult<u64> {
    run_engine(
        Input::Blocks {
            read,
            frame: Vec::new(),
            last: false,
        },
        unpacked_size,
        &mut state.window,
        &mut state.symbols,
        variant,
        writer,
    )
}

enum Input<'a> {
    Slice(Option<&'a [u8]>),
    Blocks {
        read: &'a mut dyn FnMut(&mut [u8]) -> RarResult<()>,
        frame: Vec<u8>,
        last: bool,
    },
}

impl Input<'_> {
    fn next(&mut self) -> RarResult<Option<&[u8]>> {
        match self {
            Self::Slice(data) => Ok(data.take()),
            Self::Blocks { last: true, .. } => Ok(None),
            Self::Blocks { read, frame, last } => {
                // RAR5's block size occupies one to three little-endian
                // bytes. Refuse the reserved width before allocating.
                let mut prefix = [0u8; 5];
                read(&mut prefix[..2])?;
                let width = super::symbols::block_width(prefix[0]);
                if width > 3 {
                    return Err(RarError::format("invalid RAR5 block size width"));
                }
                let head = 2 + width;
                read(&mut prefix[2..head])?;
                let size =
                    super::symbols::block_len(prefix[0], prefix[1], &prefix[2..head])? as usize;
                *last = prefix[0] & 0x40 != 0;
                frame.clear();
                frame.try_reserve_exact(head + size).map_err(|_| {
                    RarError::limit_exceeded(size as u64, "cannot allocate RAR5 block")
                })?;
                frame.extend_from_slice(&prefix[..head]);
                frame.resize(head + size, 0);
                read(&mut frame[head..])?;
                Ok(Some(frame))
            }
        }
    }
}

/// The single decode loop: apply every symbol to the window and stream the
/// produced bytes through [`OutputSink`].
///
/// `window` and `symbols` are the two halves of the decoder state; a
/// standalone member gets fresh ones, a solid-chain member the shared ones.
fn run_engine(
    mut input: Input<'_>,
    unpacked_size: u64,
    window: &mut SlidingWindow,
    symbols: &mut SymbolState,
    variant: ArchiveVersion,
    writer: &mut dyn std::io::Write,
) -> RarResult<u64> {
    const COPY_THRESHOLD: u64 = 64 * 1024;

    let output_start = window.total_written();
    let framed = matches!(input, Input::Blocks { .. });
    let mut pending_filters: Vec<PendingFilter> = Vec::new();
    let mut sink = OutputSink::new(writer, output_start);
    let mut copied_abs = output_start;
    // Mirror of `window.total_written()`, advanced right where the bytes are
    // produced. Reading it back through the window on every symbol cost two
    // field loads per literal (distance check + staging check) for a value
    // only this loop changes.
    let mut written = output_start;

    // Neither pending filters nor the member-relative output origin reset
    // at a block boundary. Only the bit reader borrows a different slice.
    while written - output_start < unpacked_size
        && let Some(data) = input.next()?
    {
        let mut symbols = SymbolReader::new(
            data,
            variant,
            written,
            unpacked_size - (written - output_start),
            symbols,
        );
        if framed {
            symbols.one_block()?;
        }
        while let Some(symbol) = symbols.next() {
            match symbol {
                Symbol::Literal(byte) => {
                    window.put_byte(byte);
                    written = written
                        .checked_add(1)
                        .ok_or_else(|| RarError::format("decoded output position overflow"))?;
                }
                Symbol::Match { dist, len, .. } => {
                    // Reject distances no real encoder can emit: zero (a match
                    // must refer back) and those beyond the retained window /
                    // produced output. `copy_match` masks the source address, so
                    // an out-of-window match would silently decode aliased ring
                    // bytes instead of failing like unrar/libarchive.
                    let max_dist = written.min(window.capacity() as u64);
                    if dist == 0 || dist > max_dist {
                        return Err(RarError::format(format!(
                            "match distance {dist} exceeds the {max_dist}-byte window"
                        )));
                    }
                    let dist = usize::try_from(dist)
                        .map_err(|_| RarError::format("match distance overflows usize"))?;
                    let len = usize::try_from(len)
                        .map_err(|_| RarError::format("match length overflows usize"))?;
                    window.copy_match(dist, len);
                    written = written
                        .checked_add(len as u64)
                        .ok_or_else(|| RarError::format("decoded output position overflow"))?;
                }
                Symbol::Filter(filter) => pending_filters.push(*filter),
            }

            // Copy newly produced window bytes into staging before the ring can
            // overwrite them, then drain as far as filters allow.
            debug_assert_eq!(
                written,
                window.total_written(),
                "window write counter diverged"
            );
            debug_assert_eq!(
                written,
                symbols.pos(),
                "symbol reader and window positions diverged"
            );
            if written - copied_abs >= COPY_THRESHOLD {
                sink.append_window(window, copied_abs, written)?;
                copied_abs = written;
                sink.apply_complete_filters(&mut pending_filters)?;
                sink.drain_up_to(window.total_written(), &pending_filters)?;
                pending_filters.retain(|filter| !filter.applied);
            }
        }

        if let Some(err) = symbols.take_error() {
            return Err(err);
        }
    }

    let written = window.total_written();
    if written > copied_abs {
        sink.append_window(window, copied_abs, written)?;
    }
    sink.apply_complete_filters(&mut pending_filters)?;
    sink.drain_up_to(written, &pending_filters)?;

    // Any filter whose region was never produced is malformed.
    if pending_filters.iter().any(|f| !f.applied) {
        return Err(RarError::format("unapplied RAR5 filter at end of stream"));
    }
    if sink.staging_len() != 0 {
        return Err(RarError::format("internal streaming decode staging error"));
    }
    let produced = written - output_start;
    if produced != unpacked_size {
        return Err(RarError::format(format!(
            "decompressed size mismatch: expected {unpacked_size}, got {produced}"
        )));
    }
    Ok(produced)
}

/// Buffered output staging for streaming decode.
///
/// Holds decoded bytes that cannot yet be written (RAR5 filters transform
/// regions before they leave) and flushes the rest to the underlying writer.
struct OutputSink<'a> {
    writer: &'a mut dyn std::io::Write,
    staging: Vec<u8>,
    staging_start: u64,
    /// Absolute stream position where this member's output starts; the
    /// base for member-relative filter transform offsets.
    member_start: u64,
    consumed: usize,
}

impl<'a> OutputSink<'a> {
    fn new(writer: &'a mut dyn std::io::Write, start: u64) -> Self {
        Self {
            writer,
            staging: Vec::new(),
            staging_start: start,
            member_start: start,
            consumed: 0,
        }
    }

    fn staging_len(&self) -> usize {
        self.staging.len() - self.consumed
    }

    fn append_window(&mut self, window: &SlidingWindow, from: u64, to: u64) -> RarResult<()> {
        if to <= from {
            return Ok(());
        }
        let length = usize::try_from(to - from)
            .map_err(|_| RarError::format("filtered region too large"))?;
        let staged = (self.staging_len() as u64)
            .checked_add(length as u64)
            .ok_or_else(|| RarError::format("filtered region too large"))?;
        if staged > MAX_STREAMING_FILTER_BUFFER {
            return Err(RarError::format(format!(
                "filtered output region exceeds streaming buffer limit {}",
                MAX_STREAMING_FILTER_BUFFER
            )));
        }
        window.append_output_into(from, length, &mut self.staging);
        Ok(())
    }

    fn apply_complete_filters(&mut self, pending: &mut [PendingFilter]) -> RarResult<()> {
        for filt in pending.iter_mut().filter(|f| !f.applied) {
            let staging_end = self
                .staging_start
                .checked_add(self.staging_len() as u64)
                .ok_or_else(|| RarError::format("filtered output position overflow"))?;
            let filter_end = filt
                .block_start
                .checked_add(filt.block_length)
                .ok_or_else(|| RarError::format("filter region overflow"))?;
            if staging_end < filter_end {
                continue; // region not fully produced yet
            }
            let start_off = filt
                .block_start
                .checked_sub(self.staging_start)
                .ok_or_else(|| RarError::format("filter region precedes staging buffer"))?;
            let start_off = usize::try_from(start_off)
                .map_err(|_| RarError::format("filter start overflows usize"))?;
            let end_off = start_off
                .checked_add(
                    usize::try_from(filt.block_length)
                        .map_err(|_| RarError::format("filter length overflows usize"))?,
                )
                .ok_or_else(|| RarError::format("filter region overflows usize"))?;
            // `consumed` bytes were already written out but not yet
            // compacted, so the staging slot for `staging_start` is at
            // index `consumed`, not 0.
            let base = self.consumed;
            let start_index = base
                .checked_add(start_off)
                .ok_or_else(|| RarError::format("filter region overflows staging"))?;
            let end_index = base
                .checked_add(end_off)
                .ok_or_else(|| RarError::format("filter region overflows staging"))?;
            if end_index > self.staging.len() {
                return Err(RarError::format("filter region out of staging bounds"));
            }
            let region = &mut self.staging[start_index..end_index];
            // The E8/ARM inverse transforms read a file-relative position
            // (WinRAR's `WrittenFileSize` is per-file), while `block_start`
            // is stream-absolute for solid chains — subtract the member
            // start to get the member-relative offset. `staging_start`
            // advances as data drains, so it is not a valid base here.
            let member_offset = filt
                .block_start
                .checked_sub(self.member_start)
                .ok_or_else(|| RarError::format("filter precedes member start"))?;
            apply_filter_decode_in_place(filt.filter_type, region, filt.channels, member_offset)?;
            filt.applied = true;
        }
        Ok(())
    }

    fn drain_up_to(&mut self, written: u64, pending: &[PendingFilter]) -> RarResult<()> {
        let earliest_filter = pending
            .iter()
            .filter(|f| !f.applied)
            .map(|f| f.block_start)
            .min()
            .unwrap_or(written);
        let drain_to = earliest_filter.min(written);
        let drain_delta = drain_to
            .checked_sub(self.staging_start)
            .ok_or_else(|| RarError::format("drain precedes staging buffer"))?;
        let n = usize::try_from(drain_delta)
            .map_err(|_| RarError::format("drain range overflows usize"))?;
        if n > self.staging_len() {
            return Err(RarError::format("internal drain beyond staging"));
        }
        if n > 0 {
            let end = self
                .consumed
                .checked_add(n)
                .ok_or_else(|| RarError::format("drain range overflows staging"))?;
            if end > self.staging.len() {
                return Err(RarError::format("internal drain beyond staging"));
            }
            self.writer
                .write_all(&self.staging[self.consumed..end])
                .map_err(|e| RarError::Format(e.to_string()))?;
            self.consumed = end;
            self.staging_start = self
                .staging_start
                .checked_add(n as u64)
                .ok_or_else(|| RarError::format("drain position overflow"))?;
            if self.consumed > 1024 * 1024 || self.consumed == self.staging.len() {
                self.staging.drain(..self.consumed);
                self.consumed = 0;
            }
        }
        Ok(())
    }
}
