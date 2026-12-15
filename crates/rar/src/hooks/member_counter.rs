//! Display-only in-flight byte counting for extraction and verification.

use std::io::{self, Write};

use super::progress::{MemberProgressFn, ProgressFn};
use super::slot::CallbackSlot;

/// Counts the bytes a decoder writes into one member's staging file and
/// forwards them to the member-progress slot.
pub(crate) struct MemberByteCounter<'a> {
    inner: &'a mut dyn Write,
    sink: CallbackSlot<MemberProgressFn>,
    index: usize,
    total: u64,
    written: u64,
}

impl<'a> MemberByteCounter<'a> {
    pub(crate) fn new(
        inner: &'a mut dyn Write,
        sink: CallbackSlot<MemberProgressFn>,
        index: usize,
        total: u64,
    ) -> Self {
        Self {
            inner,
            sink,
            index,
            total,
            written: 0,
        }
    }
}

impl Write for MemberByteCounter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        if n > 0 {
            self.written = self.written.saturating_add(n as u64);
            let (index, written, total) = (self.index, self.written, self.total);
            self.sink.with(|cb| cb(index, written, total));
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Tell the aggregate progress sink that `size` bytes were decoded.
pub(crate) fn report_member_done(sink: &CallbackSlot<ProgressFn>, size: u64) {
    sink.with(|cb| cb(size, size));
}
