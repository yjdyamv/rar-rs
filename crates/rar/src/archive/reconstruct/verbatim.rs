//! RAR5 block-copy strategy. Preflight the whole layout before decoding;
//! only a verified staged archive may replace the destination.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Range;

use super::{ArchiveReader, Payload, ReconstructReport, Reconstruction, open_options};
use crate::detect::RAR5_SIGNATURE;
use crate::error::{ErrorCode, RarError, RarResult};
use crate::format::rar5::headers::{
    ArchiveHeader, BlockCursor, EndOfArchiveHeader, FileHeader, build_main_header, split_main_extra,
};
use crate::format::rar5::{
    ARCHIVE_FLAG_RECOVERY, ARCHIVE_FLAG_VOLUME, ARCHIVE_FLAG_VOLUME_NUM, BLOCK_TYPE_ARCHIVE_HEADER,
    BLOCK_TYPE_END_ARCHIVE, BLOCK_TYPE_FILE_HEADER,
};
use crate::fs::atomic::StagedFile;

/// One contiguous `[header][data]` span per catalog file, in catalog order.
struct BlockPlan {
    source: File,
    header: Vec<u8>,
    spans: Vec<Range<u64>>,
}

struct KeptBlock {
    index: usize,
    locked: bool,
}

/// Only catalog/layout or decode failures permit a second strategy. In
/// particular, this policy is never applied to writing or committing output.
fn allow_fallback<T>(result: RarResult<Option<T>>) -> RarResult<Option<T>> {
    match result {
        Err(error)
            if matches!(
                error.code(),
                ErrorCode::Format
                    | ErrorCode::CrcMismatch
                    | ErrorCode::HashMismatch
                    | ErrorCode::Unsupported
            ) =>
        {
            Ok(None)
        }
        other => other,
    }
}

impl Reconstruction<'_> {
    pub(super) fn try_verbatim(
        &self,
        reader: &mut ArchiveReader,
        progress: &mut impl FnMut(u64),
    ) -> RarResult<Option<ReconstructReport>> {
        let Some(mut plan) = allow_fallback(self.block_plan())? else {
            return Ok(None);
        };
        let mut kept = Vec::new();
        let report = self.recover(reader, progress, |index, _, payload| {
            kept.push(KeptBlock {
                index,
                locked: matches!(payload, Payload::Locked),
            });
            Ok(true)
        })?;
        let staged = self.stage_blocks(&mut plan, &kept)?;
        let Some(verified) = allow_fallback(self.verify_blocks(staged, &kept))? else {
            return Ok(None);
        };
        self.check_cancel()?;
        verified.commit()?;
        Ok(Some(report))
    }

    fn block_plan(&self) -> RarResult<Option<BlockPlan>> {
        let mut source =
            File::open(self.src).map_err(|e| RarError::io_context_with("open", self.src, e))?;
        let len = source.metadata()?.len();
        let mut signature = [0; RAR5_SIGNATURE.len()];
        source.read_exact(&mut signature)?;
        if &signature != RAR5_SIGNATURE {
            // SFX and other prefixed archives require the regular decoder.
            return Ok(None);
        }
        let mut cursor = BlockCursor::new(len, None);
        let mut main = None;
        let mut spans = Vec::with_capacity(self.members.len());
        while let Some(meta) = cursor.next(&mut source)? {
            self.check_cancel()?;
            match meta.block_type {
                BLOCK_TYPE_ARCHIVE_HEADER => main = Some(ArchiveHeader::from_raw(&meta.raw)?),
                BLOCK_TYPE_FILE_HEADER => {
                    let header = FileHeader::from_raw(&meta.raw, meta.block_start)?;
                    if self
                        .members
                        .get(spans.len())
                        .is_none_or(|m| m.name != header.name || m.is_dir != header.is_directory)
                    {
                        return Ok(None);
                    }
                    spans.push(meta.block_start..meta.data_end);
                }
                BLOCK_TYPE_END_ARCHIVE => break,
                _ => {}
            }
        }
        let Some(main) = main else { return Ok(None) };
        if spans.len() != self.members.len() {
            return Ok(None);
        }
        let (_, _, extra) = split_main_extra(&main.extra_data)?;
        let flags =
            main.flags & !(ARCHIVE_FLAG_VOLUME | ARCHIVE_FLAG_VOLUME_NUM | ARCHIVE_FLAG_RECOVERY);
        let (header, _, _) = build_main_header(flags, &extra, false, false, None, 8);
        Ok(Some(BlockPlan {
            source,
            header,
            spans,
        }))
    }

    fn stage_blocks(&self, plan: &mut BlockPlan, kept: &[KeptBlock]) -> RarResult<StagedFile> {
        let (staged, mut out) = StagedFile::create(self.dst)?;
        let write = |e| RarError::io_context_with("write", self.dst, e);
        let read = |e| RarError::io_context_with("read", self.src, e);
        out.write_all(RAR5_SIGNATURE).map_err(write)?;
        out.write_all(&plan.header).map_err(write)?;
        let mut buffer = vec![0u8; 1 << 20];
        for block in kept {
            let span = &plan.spans[block.index];
            plan.source
                .seek(SeekFrom::Start(span.start))
                .map_err(read)?;
            let mut left = span.end - span.start;
            while left > 0 {
                self.check_cancel()?;
                let want = left.min(buffer.len() as u64) as usize;
                plan.source.read_exact(&mut buffer[..want]).map_err(read)?;
                out.write_all(&buffer[..want]).map_err(write)?;
                left -= want as u64;
            }
        }
        out.write_all(&EndOfArchiveHeader { flags: 0 }.to_bytes())
            .map_err(write)?;
        Ok(staged)
    }

    fn verify_blocks(
        &self,
        staged: StagedFile,
        kept: &[KeptBlock],
    ) -> RarResult<Option<StagedFile>> {
        let mut check = ArchiveReader::open_with(staged.path(), open_options(self.options))?;
        let ids: Vec<_> = check.entries().map(|entry| entry.id()).collect();
        if ids.len() != kept.len() {
            return Ok(None);
        }
        for (id, block) in ids.into_iter().zip(kept) {
            self.check_cancel()?;
            let member = &self.members[block.index];
            let entry = check.entry(id)?;
            if entry.name() != member.name || entry.is_dir() != member.is_dir {
                return Ok(None);
            }
            if member.is_dir {
                continue;
            }
            match check.read_entry_with(id, self.read.clone()) {
                Ok(_) => {}
                Err(RarError::Encrypted(_) | RarError::WrongPassword) if block.locked => {}
                Err(error) => return Err(error),
            }
        }
        Ok(Some(staged))
    }
}
