//! RAR5 sliding window shared by the modern decoder and encoder.

use std::alloc::{Layout, alloc_zeroed};

/// Allocate a zero-initialized byte buffer through the fallible allocator
/// instead of the infallible `vec![0u8; size]` path (which aborts the process
/// on allocation failure).
fn allocate_zeroed(size: usize) -> Option<Vec<u8>> {
    if size == 0 || size > isize::MAX as usize {
        return None;
    }
    let layout = Layout::from_size_align(size, 1).ok()?;
    // SAFETY: `size` is non-zero and the layout is valid for `u8`.
    let ptr = unsafe { alloc_zeroed(layout) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` was just allocated with `alloc_zeroed` for `size` bytes
    // with align 1, matching `Vec<u8>`'s global allocator layout; all bytes
    // are initialized to zero.
    Some(unsafe { Vec::from_raw_parts(ptr, size, size) })
}

/// RAR5 sliding window (circular buffer) for LZSS decompression.
pub struct SlidingWindow {
    buf: Vec<u8>,
    mask: usize,
    pos: usize,
    total_written: u64,
}

impl SlidingWindow {
    /// Whether `size` is a valid window size (non-zero power of two).
    pub const fn is_valid_size(size: usize) -> bool {
        size != 0 && size.is_power_of_two()
    }

    /// Create a new window of the given size, panicking explicitly on an
    /// invalid size or allocation failure.
    ///
    /// `size` must be a non-zero power of two. The check is unconditional: a
    /// zero-sized window would make `mask` wrap and turn `put_byte`'s
    /// `get_unchecked_mut` into an out-of-bounds write.
    #[cfg(test)]
    pub fn new(size: usize) -> Self {
        Self::try_new(size).unwrap_or_else(|| {
            if Self::is_valid_size(size) {
                panic!("failed to allocate {size}-byte sliding window")
            } else {
                panic!("sliding window size must be a non-zero power of two, got {size}")
            }
        })
    }

    /// Fallible constructor: returns `None` for an invalid size or when the
    /// backing allocation fails.
    pub fn try_new(size: usize) -> Option<Self> {
        if !Self::is_valid_size(size) {
            return None;
        }
        let buf = allocate_zeroed(size)?;
        Some(SlidingWindow {
            buf,
            mask: size - 1,
            pos: 0,
            total_written: 0,
        })
    }

    #[inline]
    pub fn total_written(&self) -> u64 {
        self.total_written
    }

    /// Number of bytes the ring can hold. `get_output` can only return a
    /// region no longer than this, so a caller materializing more than the
    /// ring holds must bound the request.
    #[inline]
    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    /// Grow the ring to `new_size` (a larger power of two), carrying the
    /// lookbehind tail forward: the last `min(old capacity, total_written)`
    /// bytes stay addressable at their stream offsets, the write cursor and
    /// `total_written` are preserved. Smaller or equal sizes are a no-op.
    ///
    /// `new_size` must be a power of two; callers are internal and derive it
    /// from a dictionary size.
    ///
    /// A solid-chain continuation may declare a dictionary larger than the
    /// chain head's; growing (rather than rejecting) matches the reference
    /// reader, whose window is sized by the largest dictionary it has seen.
    #[cfg(test)]
    pub fn grow(&mut self, new_size: usize) {
        self.try_grow(new_size).unwrap_or_else(|| {
            if Self::is_valid_size(new_size) {
                panic!("failed to allocate {new_size}-byte sliding window")
            } else {
                panic!("sliding window size must be a non-zero power of two, got {new_size}")
            }
        });
    }

    /// Fallible grow: returns `None` for an invalid size or when the new
    /// allocation fails, leaving the current window unchanged.
    pub fn try_grow(&mut self, new_size: usize) -> Option<()> {
        if !Self::is_valid_size(new_size) {
            return None;
        }
        if new_size <= self.buf.len() {
            return Some(());
        }
        let new_pos = (self.total_written % new_size as u64) as usize;
        let mut buf = allocate_zeroed(new_size)?;
        let old = &self.buf;
        let preserve = usize::try_from(self.total_written)
            .unwrap_or(usize::MAX)
            .min(old.len());
        let tail_start = old.len() - preserve;
        let new_tail_start = new_size - preserve;
        for i in 0..preserve {
            let src = (self.pos.wrapping_add(tail_start + i)) & self.mask;
            buf[(new_pos + new_tail_start + i) % new_size] = old[src];
        }
        self.buf = buf;
        self.mask = new_size - 1;
        self.pos = new_pos;
        Some(())
    }

    /// Write a single literal byte.
    #[inline]
    pub fn put_byte(&mut self, b: u8) {
        // `pos` is kept masked below `buf.len()`, so the bounds check here is
        // pure overhead on the hottest path in the decoder.
        unsafe {
            *self.buf.get_unchecked_mut(self.pos) = b;
        }
        self.pos = (self.pos + 1) & self.mask;
        self.total_written += 1;
    }

    /// Copy `length` bytes from `dist` bytes back.
    ///
    /// Handles overlapping copies correctly: an LZ match may refer forward into
    /// the bytes it is producing (`dist < length`), which is why this cannot be
    /// one `copy_within`. The common case — source and destination both inside
    /// the ring, source behind the destination — copies in chunks of at most
    /// `dist` bytes with a memmove each; a source that wraps past the end of the
    /// ring (at most once per lap) takes the plain byte loop.
    pub fn copy_match(&mut self, dist: usize, length: usize) {
        let size = self.buf.len();
        let src = self.pos.wrapping_sub(dist) & self.mask;
        let dst = self.pos;
        if dist > 0 && src < dst && src + length <= size && dst + length <= size {
            if dist >= length {
                self.buf.copy_within(src..src + length, dst);
            } else {
                // Overlapping: the output repeats with period `dist`, so copy
                // that period once and then double the copied prefix.
                let mut done = dist;
                self.buf.copy_within(src..src + done, dst);
                while done < length {
                    let n = done.min(length - done);
                    self.buf.copy_within(dst..dst + n, dst + done);
                    done += n;
                }
            }
            self.pos = (dst + length) & self.mask;
            self.total_written += length as u64;
            return;
        }
        let mut src = src;
        let mut dst = dst;
        for _ in 0..length {
            self.buf[dst] = self.buf[src];
            src = (src + 1) & self.mask;
            dst = (dst + 1) & self.mask;
        }
        self.pos = dst;
        self.total_written += length as u64;
    }

    /// Extract `length` bytes starting from a total-written offset.
    #[cfg(test)]
    pub fn get_output(&self, start_total: u64, length: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(length);
        self.append_output_into(start_total, length, &mut out);
        out
    }

    /// Append `length` bytes starting from a total-written offset to `out`,
    /// straight from the ring — no intermediate buffer.
    pub fn append_output_into(&self, start_total: u64, length: usize, out: &mut Vec<u8>) {
        let buf_size = self.buf.len();
        assert!(length <= buf_size, "requested output exceeds window size");
        let offset = (self.total_written - start_total) as usize;
        let start_pos = (self.pos.wrapping_sub(offset)) & self.mask;
        if start_pos + length <= buf_size {
            out.extend_from_slice(&self.buf[start_pos..start_pos + length]);
        } else {
            let first = buf_size - start_pos;
            out.extend_from_slice(&self.buf[start_pos..]);
            out.extend_from_slice(&self.buf[..length - first]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_and_output() {
        let mut w = SlidingWindow::new(256);
        for b in b"hello" {
            w.put_byte(*b);
        }
        assert_eq!(w.total_written(), 5);
        assert_eq!(&w.get_output(0, 5), b"hello");
    }

    #[test]
    fn copy_match_non_overlapping() {
        let mut w = SlidingWindow::new(256);
        for b in b"abcd" {
            w.put_byte(*b);
        }
        w.copy_match(4, 4); // copy "abcd" again
        assert_eq!(&w.get_output(0, 8), b"abcdabcd");
    }

    #[test]
    fn copy_match_overlapping() {
        let mut w = SlidingWindow::new(256);
        w.put_byte(b'a');
        w.copy_match(1, 5); // repeat 'a' 5 times
        assert_eq!(&w.get_output(0, 6), b"aaaaaa");
    }

    /// A long run with a small distance must come out as the repeating pattern,
    /// at every length around the doubling boundaries.
    ///
    /// The copy doubles the already-written prefix instead of moving one
    /// `dist`-sized chunk per iteration: `dist == 1` over a megabyte of zeros
    /// used to mean a million single-byte memmoves (2.3x slower end to end on
    /// a 13 MB run than the doubling form). The bytes must not change.
    #[test]
    fn copy_match_overlapping_is_the_repeating_pattern() {
        for dist in [1usize, 2, 3, 4, 7] {
            for length in [1usize, 2, 3, 5, 8, 17, 64, 1000, 4096] {
                let mut w = SlidingWindow::new(8192);
                let pattern: Vec<u8> = (0..dist).map(|i| (i as u8).wrapping_mul(37)).collect();
                for &b in &pattern {
                    w.put_byte(b);
                }
                w.copy_match(dist, length);
                let produced = dist + length;
                let out = w.get_output(0, produced);
                for (i, &byte) in out.iter().enumerate() {
                    assert_eq!(
                        byte,
                        pattern[i % dist],
                        "dist {dist} length {length} byte {i}"
                    );
                }
            }
        }
    }

    /// Fill past capacity (so the write cursor wraps and the ring is full of
    /// wrapped data), then grow and check the whole obtainable tail against a
    /// plain `Vec` model of the same stream.
    #[test]
    fn grow_preserves_the_wrapped_tail_and_cursor() {
        let mut window = SlidingWindow::new(64);
        let mut model: Vec<u8> = Vec::new();
        let mut state = 0x1234_5678u32;
        for _ in 0..300 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let byte = (state >> 24) as u8;
            window.put_byte(byte);
            model.push(byte);
        }
        // A `copy_match` advancing the ring too, so both write paths touch
        // the wrapped region.
        window.copy_match(5, 40);
        let src = model.len() - 5;
        for i in 0..40 {
            let byte = model[src + i];
            model.push(byte);
        }

        let total = model.len() as u64;
        assert_eq!(window.total_written(), total);
        let old_capacity = window.capacity();
        for len in 1..=old_capacity {
            assert_eq!(
                window.get_output(total - len as u64, len),
                model[model.len() - len..],
                "pre-grow tail of {len} bytes"
            );
        }

        window.grow(256);
        assert_eq!(window.capacity(), 256);
        assert_eq!(window.total_written(), total, "total_written must survive");
        // Every byte the old ring could serve is still at the same stream
        // offset.
        for len in 1..=old_capacity {
            assert_eq!(
                window.get_output(total - len as u64, len),
                model[model.len() - len..],
                "post-grow tail of {len} bytes"
            );
        }

        // The new headroom becomes addressable as new data is written: after
        // more than `new_size` bytes the 250-byte tail crosses the ring's
        // wrap and must still match the model.
        for _ in 0..300 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let byte = (state >> 24) as u8;
            window.put_byte(byte);
            model.push(byte);
        }
        let total = model.len() as u64;
        assert_eq!(window.total_written(), total);
        assert_eq!(
            window.get_output(total - 250, 250),
            model[model.len() - 250..]
        );

        // The cursor continues where the stream left off: new writes land at
        // `total` and read back through `get_output`.
        for byte in [0xAA, 0x55, 0x00, 0xFF] {
            window.put_byte(byte);
            model.push(byte);
        }
        assert_eq!(window.total_written(), model.len() as u64);
        assert_eq!(window.get_output(total, 4), [0xAA, 0x55, 0x00, 0xFF]);
        assert_eq!(window.get_output(total - 50, 54), model[model.len() - 54..]);
    }

    /// Growing to the same or a smaller size is a no-op: capacity and the
    /// cursor stay put.
    #[test]
    fn grow_to_smaller_size_is_a_no_op() {
        let mut window = SlidingWindow::new(64);
        for byte in 0..100u8 {
            window.put_byte(byte);
        }
        let total = window.total_written();
        window.grow(64);
        window.grow(32);
        assert_eq!(window.capacity(), 64);
        assert_eq!(window.total_written(), total);
        window.put_byte(0xEE);
        assert_eq!(window.get_output(total, 1), [0xEE]);
    }
}
