//! Bounded-memory writer adapters shared by both containers' write paths:
//! byte counting, progress reporting, CRC sinks/sources and the temporary
//! spill-file guard.

use std::fs;
use std::io::{self, Read, Write};
use std::path::PathBuf;

use crate::hooks::ProgressHandle;

/// Wraps a writer and counts the bytes written through it.
pub(crate) struct CountingWriter<'a> {
    pub(crate) inner: &'a mut dyn Write,
    written: u64,
}

impl<'a> CountingWriter<'a> {
    pub(crate) fn new(inner: &'a mut dyn Write) -> Self {
        Self { inner, written: 0 }
    }

    pub(crate) fn written(&self) -> u64 {
        self.written
    }
}

impl Write for CountingWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Report intermediate STORE writes. Count physical bytes across volumes
/// but never report encrypted padding as input. The caller completes the
/// member only after backfilling its checksums and writing any streams.
pub(crate) struct ProgressWriter<'a> {
    pub(crate) inner: &'a mut dyn Write,
    pub(crate) total: u64,
    pub(crate) written: u64,
    pub(crate) member: usize,
    pub(crate) progress: Option<ProgressHandle>,
}

impl Write for ProgressWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        if self.written < self.total
            && let Some(progress) = &self.progress
        {
            progress.report(self.member, self.written, self.total);
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Reader adapter that hashes everything it hands out. The RAR4 streaming
/// path computes the member's plaintext CRC during the compression pass, so
/// the source file is read once.
pub(crate) struct CrcReader<R> {
    pub(crate) inner: R,
    pub(crate) hasher: crc32fast::Hasher,
    /// Bytes actually read, so callers can detect a source that changed
    /// size mid-archive.
    pub(crate) read: u64,
}

impl<R: Read> Read for CrcReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hasher.update(&buf[..n]);
        self.read += n as u64;
        Ok(n)
    }
}

/// Removes a temporary spill file on drop (covers every error path).
pub(crate) struct SpillGuard(pub(crate) PathBuf);

impl Drop for SpillGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
