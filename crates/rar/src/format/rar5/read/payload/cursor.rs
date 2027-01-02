//! Sequential access to one member's **on-disk** bytes. Input fragment
//! boundaries belong to the source catalog, not to the decoder's AES blocks
//! or the new writer's volume budgets.

use super::{ChunkReader, PayloadLimits};
use crate::error::{RarError, RarResult};
use crate::format::rar5::blake2sp;
use crate::hooks::CancelToken;
use crate::model::DataChunk;
use std::io::{ErrorKind, SeekFrom};

#[cfg(test)]
mod tests;

/// A multiple of the AES block size. Never size the scratch buffer from an
/// untrusted member or volume length without this cap.
pub(crate) const BLOCK_SIZE: usize = 128 * 1024;

enum FragmentCheck {
    None,
    Crc(u32, crc32fast::Hasher),
    Blake([u8; 32], Box<blake2sp::Hasher>),
}

impl FragmentCheck {
    fn for_chunk(chunk: &DataChunk) -> RarResult<Self> {
        // Only the decoded member can verify the last header. Old rar-rs
        // writers repeated the whole-member hash alongside a fragment CRC;
        // in this case the CRC alone describes the packed fragment.
        if !chunk.is_final {
            if let Some(expected) = chunk.crc32_val {
                return Ok(Self::Crc(expected, crc32fast::Hasher::new()));
            }
            if let (_, Some(expected)) =
                crate::format::rar5::headers::parse::parse_hash_record(&chunk.extra_data)?
            {
                return Ok(Self::Blake(expected, Box::new(blake2sp::Hasher::new())));
            }
        }
        Ok(Self::None)
    }

    fn update(&mut self, data: &[u8]) {
        match self {
            Self::None => (),
            Self::Crc(_, h) => h.update(data),
            Self::Blake(_, h) => h.update(data),
        }
    }

    fn verify(self, name: &str, volume: usize) -> RarResult<()> {
        match self {
            Self::None => (),
            Self::Crc(expected, h) => {
                let actual = h.finalize();
                if actual != expected {
                    return Err(RarError::crc(
                        expected,
                        actual,
                        format!("{name} vol {volume}"),
                    ));
                }
            }
            Self::Blake(expected, h) => {
                let actual = h.finalize();
                if !crate::crypto::constant_time_eq(&expected, &actual) {
                    return Err(RarError::hash_mismatch(
                        expected,
                        actual,
                        format!("{name} vol {volume}"),
                    ));
                }
            }
        }
        Ok(())
    }
}

pub(crate) struct PackedInput<'a, R: ?Sized> {
    reader: &'a mut R,
    chunks: &'a [DataChunk],
    name: &'a str,
    cancel: Option<&'a CancelToken>,
    total: u64,
    position: u64,
    in_chunk: u64,
    check: FragmentCheck,
    allow_truncated: bool,
    short: Option<(u64, u64)>,
    forward: Option<&'a mut dyn std::io::Write>,
}

impl<'a, R: ChunkReader + ?Sized> PackedInput<'a, R> {
    pub(crate) fn new(
        reader: &'a mut R,
        chunks: &'a [DataChunk],
        name: &'a str,
        limits: PayloadLimits,
        cancel: Option<&'a CancelToken>,
    ) -> RarResult<Self> {
        let mut total = 0u64;
        for chunk in chunks {
            total = total.checked_add(chunk.packed_size).ok_or_else(|| {
                RarError::limit_exceeded(limits.max_packed, format!("{name}: packed size overflow"))
            })?;
            if total > limits.max_packed {
                return Err(RarError::limit_exceeded(
                    limits.max_packed,
                    format!("{name}: packed data {total} bytes exceeds limit"),
                ));
            }
        }
        let input = Self {
            reader,
            chunks,
            name,
            cancel,
            total,
            position: 0,
            in_chunk: 0,
            check: FragmentCheck::None,
            allow_truncated: limits.allow_truncated,
            short: None,
            forward: None,
        };
        input.check_cancel()?;
        Ok(input)
    }

    /// Mirror exactly the bytes we validate, before in-place decryption.
    /// The writer must be staged: a later checksum can still fail.
    pub(crate) fn forward_to(mut self, writer: &'a mut dyn std::io::Write) -> Self {
        self.forward = Some(writer);
        self
    }

    pub(crate) fn len(&self) -> u64 {
        self.total
    }

    pub(crate) fn buffer(&self) -> Vec<u8> {
        vec![0; self.total.min(BLOCK_SIZE as u64) as usize]
    }

    fn check_cancel(&self) -> RarResult<()> {
        if crate::engine::cancel_requested(self.cancel) {
            return Err(RarError::Cancelled);
        }
        Ok(())
    }

    /// Fill across as many old fragments as necessary. A short read from
    /// the OS is not EOF; an actual EOF must never skip to the next part.
    pub(crate) fn fill(&mut self, buf: &mut [u8]) -> RarResult<usize> {
        let mut filled = 0;
        while let Some((chunk, rest)) = self.chunks.split_first() {
            if self.short.is_some() || (filled == buf.len() && chunk.packed_size != 0) {
                break;
            }
            self.check_cancel()?;
            let stream = self.reader.volume(chunk.volume_index)?;
            if self.in_chunk == 0 {
                stream.seek(SeekFrom::Start(chunk.data_offset))?;
                self.check = FragmentCheck::for_chunk(chunk)?;
            }
            let remaining = chunk.packed_size - self.in_chunk;
            let want = remaining.min((buf.len() - filled).min(BLOCK_SIZE) as u64) as usize;
            if want != 0 {
                let n = match stream.read(&mut buf[filled..filled + want]) {
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    result => result?,
                };
                if n == 0 {
                    self.short = Some((self.position, self.position + remaining));
                    if !self.allow_truncated {
                        self.require_complete()?;
                    }
                    break;
                }
                self.check.update(&buf[filled..filled + n]);
                self.in_chunk += n as u64;
                self.position += n as u64;
                filled += n;
            }
            if self.in_chunk == chunk.packed_size {
                std::mem::replace(&mut self.check, FragmentCheck::None)
                    .verify(self.name, chunk.volume_index)?;
                self.in_chunk = 0;
                self.chunks = rest;
            }
        }
        if let Some(writer) = &mut self.forward {
            writer.write_all(&buf[..filled])?;
        }
        Ok(filled)
    }

    pub(super) fn short(&self) -> Option<(u64, u64)> {
        self.short
    }

    pub(crate) fn require_complete(&self) -> RarResult<()> {
        self.check_cancel()?;
        if !self.chunks.is_empty() {
            let (got, want) = self.short.unwrap_or((self.position, self.total));
            return Err(RarError::format(format!(
                "{}: packed payload is truncated (read {got} of {want} bytes)",
                self.name
            )));
        }
        Ok(())
    }
}
