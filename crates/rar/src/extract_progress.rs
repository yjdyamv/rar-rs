//! Display-only in-flight byte counting for extraction and verification.
//!
//! The extraction loops stage a member to a temporary file and install it
//! atomically, so the aggregate `ExtractOptions::on_progress` sink can only
//! report a member once it has landed. A progress display still wants a
//! percentage while one large member streams, which is what this writer
//! adapter provides: it counts the bytes handed to the staging file and
//! forwards them to `ExtractOptions::on_member_bytes`.
//!
//! It lives in its own module (rather than `format` or `archive`) because both
//! the format-level extraction loop and the archive-level verification loop
//! wrap their sink with it, and the role facades must not reach format
//! internals.

use std::io::{self, Write};

use crate::options::ExtractionMemberBytes;

/// Counts the bytes a decoder writes into one member's staging file and
/// forwards them to [`crate::ExtractOptions::on_member_bytes`].
///
/// Display-only: the bytes are written but not yet installed (the staging
/// file is renamed only after the integrity check), so a failed member may
/// have reported bytes that are later discarded. Verification wraps its
/// `io::sink` with the same counter.
pub(crate) struct MemberByteCounter<'a> {
    inner: &'a mut dyn Write,
    sink: Option<ExtractionMemberBytes>,
    index: usize,
    total: u64,
    written: u64,
}

impl<'a> MemberByteCounter<'a> {
    pub(crate) fn new(
        inner: &'a mut dyn Write,
        sink: Option<ExtractionMemberBytes>,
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
            if let Some(sink) = &self.sink
                && let Ok(mut guard) = sink.lock()
                && let Some(callback) = guard.as_mut()
            {
                let (index, written, total) = (self.index, self.written, self.total);
                // Same policy as the aggregate progress callbacks: a
                // panicking display callback must not poison the sink or
                // abort the extraction.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    callback(index, written, total);
                }));
            }
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Tell the per-member completion sink that `size` bytes were decoded. The
/// byte counter never reports the final byte (the CRC check follows), so the
/// verification loop uses this after a member decodes cleanly.
pub(crate) fn report_member_done(sink: &Option<crate::options::ExtractionProgress>, size: u64) {
    let Some(progress) = sink else {
        return;
    };
    let Ok(mut guard) = progress.lock() else {
        return;
    };
    if let Some(callback) = guard.as_mut() {
        // A panicking display callback must not abort verification.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            callback(size, size);
        }));
    }
}
