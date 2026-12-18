//! Ciphertext range bookkeeping shared by the member writers.
//!
//! Both format families let a volume split a member's on-disk bytes at any
//! boundary (WinRAR's volumes are byte-exact), but their ciphers only produce
//! whole blocks. The emit loop therefore reads the plaintext ahead to the next
//! block boundary and carries the produced-but-unemitted tail into the next
//! range. The read-ahead, the carry and the "file changed size" guard are the
//! same for RAR4 and RAR5 — only the cipher and the sink differ — so the loop
//! lives here once.

use std::io::{self, Read, Seek, SeekFrom};

use crate::error::{RarError, RarResult};

/// Block size of the member ciphers (RAR 2.x/3.x AES-128-CBC, RAR5
/// AES-256-CBC). A range boundary may land inside a block; the block is
/// produced whole and split when it is emitted.
const BLOCK: u64 = 16;

/// Read-ahead bound: one sub-range of plaintext at a time, so the buffer stays
/// at ~1 MiB even for multi-GiB volume chunks.
const SUB_RANGE: u64 = 1 << 20;

/// Where a member's ciphertext stream stands between ranges.
#[derive(Default)]
pub(crate) struct RangeState {
    /// Plaintext position whose ciphertext is already in [`Self::carry`].
    ///
    /// Block-aligned: every block below it has been through the cipher.
    pub(crate) consumed: u64,
    /// Ciphertext already produced that belongs to a later range (fewer than
    /// [`BLOCK`] bytes).
    pub(crate) carry: Vec<u8>,
}

impl RangeState {
    /// Emit the ciphertext for plaintext range `[start, end)` of `reader`.
    ///
    /// Ranges must be issued in ascending order and cover `[0, plain_len)`
    /// exactly, so the boundary bytes can be carried forward. `encrypt` runs on
    /// each freshly read block; `emit` receives exactly the bytes of this
    /// range.
    pub(crate) fn emit_to<R: Read + Seek + ?Sized>(
        &mut self,
        reader: &mut R,
        plain_len: u64,
        start: u64,
        end: u64,
        encrypt: &mut dyn FnMut(&mut [u8]) -> RarResult<()>,
        emit: &mut dyn FnMut(&[u8]) -> RarResult<()>,
    ) -> RarResult<()> {
        let mut pos = start;
        while pos < end {
            let sub_end = (pos + SUB_RANGE).min(end);
            let read_end = sub_end.div_ceil(BLOCK) * BLOCK;
            let mut out = std::mem::take(&mut self.carry);
            if self.consumed < read_end {
                let total = (read_end - self.consumed) as usize;
                let mut block = vec![0u8; total];
                let want = plain_len.saturating_sub(self.consumed).min(total as u64) as usize;
                if want > 0 {
                    reader.seek(SeekFrom::Start(self.consumed))?;
                    let mut filled = 0usize;
                    while filled < want {
                        let n = reader.read(&mut block[filled..want])?;
                        if n == 0 {
                            return Err(RarError::Io(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                format!(
                                    "file changed size while being archived: expected {plain_len} plaintext bytes"
                                ),
                            )));
                        }
                        filled += n;
                    }
                }
                encrypt(&mut block)?;
                out.extend_from_slice(&block);
                self.consumed = read_end;
            }
            let keep = (read_end - sub_end) as usize;
            let split = out.len() - keep;
            self.carry = out.split_off(split);
            emit(&out)?;
            pos = sub_end;
        }
        Ok(())
    }
}
