//! Bridge the filter-aware old decoder to the new Solid encoder. No member
//! bytes reach the archive until the old member's final checksum passes.
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};

use crate::archive::RarArchive;
use crate::codec::DEFAULT_CHUNK_SIZE;
use crate::codec::lzss_huff::{self, EncodeSpec, EncoderState};
use crate::error::{RarError, RarResult};
use crate::fs::atomic::scratch_file;
use crate::model::FileHeader;

/// The packed size and the STORE decision are only known at end-of-member.
/// Keep a rewindable fallback rather than replaying the chain from its head
/// (quadratic for successive incompressible members). Both handles are private.
pub(super) struct RepackSink<'a> {
    archive: &'a RarArchive,
    state: &'a mut EncoderState,
    spec: EncodeSpec<'static>,
    window: Vec<u8>,
    remaining: u64,
    size: u64,
    plain: File,
    packed: File,
    packed_len: u64,
    error: Option<RarError>,
}

impl<'a> RepackSink<'a> {
    pub(super) fn new(
        archive: &'a RarArchive,
        state: &'a mut EncoderState,
        hdr: &FileHeader,
    ) -> RarResult<Self> {
        Ok(Self {
            archive,
            state,
            spec: EncodeSpec {
                method: hdr.comp_method,
                dict_size_log: super::encoder_dict_log(hdr),
                chunk_size: DEFAULT_CHUNK_SIZE,
                is_final: false,
                variant: crate::version::ArchiveVersion::v50_or_v70(hdr.dict_size_bytes.is_some()),
                filter_records: &[],
            },
            window: Vec::with_capacity(DEFAULT_CHUNK_SIZE),
            remaining: hdr.unpacked_size,
            size: hdr.unpacked_size,
            plain: scratch_file(&archive.path)?,
            packed: scratch_file(&archive.path)?,
            packed_len: 0,
            error: None,
        })
    }

    fn consume(&mut self, mut data: &[u8]) -> RarResult<()> {
        if data.len() as u64 > self.remaining {
            return Err(RarError::format("Solid member exceeds declared size"));
        }
        while !data.is_empty() {
            self.archive.check_cancel()?;
            let n = data.len().min(DEFAULT_CHUNK_SIZE - self.window.len());
            self.window.extend_from_slice(&data[..n]);
            data = &data[n..];
            self.remaining -= n as u64;
            if self.window.len() == DEFAULT_CHUNK_SIZE || self.remaining == 0 {
                self.encode_window()?;
                self.window.clear();
            }
        }
        Ok(())
    }

    fn encode_window(&mut self) -> RarResult<()> {
        // Avoid materializing holes in the fallback copy of sparse files.
        if self.window.iter().all(|&b| b == 0) {
            self.plain
                .seek(SeekFrom::Start(self.size - self.remaining))?;
        } else {
            self.plain.write_all(&self.window)?;
        }
        if self.packed_len < self.size {
            self.spec.is_final = self.remaining == 0;
            let bytes = lzss_huff::encode_chunked_raw_with_lead(
                &self.window,
                self.spec,
                Some(self.state),
                None,
            )?;
            self.packed_len += bytes.len() as u64;
            if self.packed_len < self.size {
                self.packed.write_all(&bytes)?;
            }
        }
        Ok(())
    }

    pub(super) fn finish<T>(self, decoded: RarResult<T>) -> RarResult<(T, File, u64)> {
        // Preserve typed cancellation, codec and filesystem errors through
        // the decoder's std::io::Write boundary.
        if let Some(err) = self.error {
            return Err(err);
        }
        let result = decoded?;
        self.archive.check_cancel()?;
        if self.remaining != 0 {
            return Err(RarError::format("short decoded Solid member"));
        }
        if self.packed_len < self.size {
            Ok((result, self.packed, self.packed_len))
        } else {
            self.plain.set_len(self.size)?;
            Ok((result, self.plain, self.size))
        }
    }
}

impl Write for RepackSink<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if let Err(err) = self.consume(data) {
            self.error = Some(err);
            return Err(io::Error::other("Solid recompression failed"));
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
