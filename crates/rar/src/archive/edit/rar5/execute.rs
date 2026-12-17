//! Rewrite execution: write the planned ops, QO/RR records and end block.

use super::*;

use std::fs::File;
use std::path::Path;

use std::io::{self, Read, Seek, SeekFrom, Write};

use crate::archive::RarArchive;
use crate::detect::RAR5_SIGNATURE;
#[cfg(feature = "parallel")]
use crate::error::RarError;
use crate::error::RarResult;
use crate::format::rar5::headers::build_comment_block;

/// Read-ahead copy job: `len` bytes from `src` in the original archive.
#[cfg(feature = "parallel")]
#[derive(Clone, Copy)]
struct CopyJob {
    src: u64,
    len: u64,
}

/// Bounded producer thread that prefetches verbatim block data ahead of the
/// writer, overlapping source reads with destination writes (and, for solid
/// chains, with the CPU-bound recompression).
#[cfg(feature = "parallel")]
struct CopyPipeline {
    rx: std::sync::mpsc::Receiver<Result<Vec<u8>, RarError>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(feature = "parallel")]
impl CopyPipeline {
    const CHUNK: usize = 4 * 1024 * 1024;
    const QUEUE: usize = 4;

    fn start(src_path: &Path, jobs: &[CopyJob]) -> Self {
        let src_path = src_path.to_path_buf();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Vec<u8>, RarError>>(Self::QUEUE);
        let jobs = jobs.to_vec();
        let handle = std::thread::spawn(move || {
            let mut f = match File::open(src_path) {
                Ok(f) => f,
                Err(e) => {
                    let _ = tx.send(Err(e.into()));
                    return;
                }
            };
            for job in jobs {
                if let Err(e) = f.seek(SeekFrom::Start(job.src)) {
                    let _ = tx.send(Err(e.into()));
                    return;
                }
                let mut left = job.len;
                while left > 0 {
                    let want = left.min(Self::CHUNK as u64) as usize;
                    let mut buf = vec![0u8; want];
                    if let Err(e) = f.read_exact(&mut buf) {
                        let _ = tx.send(Err(e.into()));
                        return;
                    }
                    if tx.send(Ok(buf)).is_err() {
                        return; // consumer aborted
                    }
                    left -= want as u64;
                }
            }
        });
        CopyPipeline {
            rx,
            handle: Some(handle),
        }
    }

    /// Next prefetched buffer, in job order.
    fn take(&self) -> RarResult<Option<Vec<u8>>> {
        match self.rx.recv() {
            Ok(Ok(buf)) => Ok(Some(buf)),
            Ok(Err(e)) => Err(e),
            Err(_) => Ok(None),
        }
    }

    fn finish(mut self) {
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Start the read-ahead pipeline when the verbatim copy volume justifies it.
/// Serial builds never start one, they read each block inline.
#[cfg(feature = "parallel")]
fn pipeline_for(plan: &RewritePlan, src_path: &Path) -> Option<CopyPipeline> {
    const PARALLEL_MIN_COPY: u64 = 32 * 1024 * 1024;
    let total_copy: u64 = plan
        .ops
        .iter()
        .map(|op| match op {
            RewriteOp::CopyBlock { len, .. } => *len,
            RewriteOp::Recompress { .. } | RewriteOp::Replace { .. } => 0,
        })
        .sum();
    if total_copy < PARALLEL_MIN_COPY || plan.ops.len() < 4 {
        return None;
    }
    let jobs: Vec<CopyJob> = plan
        .ops
        .iter()
        .filter_map(|op| match op {
            RewriteOp::CopyBlock { src_data, len, .. } => Some(CopyJob {
                src: *src_data,
                len: *len,
            }),
            RewriteOp::Recompress { .. } | RewriteOp::Replace { .. } => None,
        })
        .collect();
    Some(CopyPipeline::start(src_path, &jobs))
}

impl RarArchive {
    /// Write the plan to `self.stream`: signature, archive encryption
    /// header, rebuilt main header, then every op in order, and finally
    /// the quick-open record, the main header locator patch, the recovery
    /// record and the end block.
    pub(crate) fn execute_rewrite(
        &mut self,
        plan: &RewritePlan,
        src_path: &Path,
        tmp_path: &Path,
    ) -> RarResult<()> {
        let out = self.stream.as_mut().unwrap();
        if self.sfx_offset > 0 {
            // Preserve the embedded SFX stub of the original archive.
            let mut stub = File::open(src_path)?;
            stub.seek(SeekFrom::Start(0))?;
            let mut limited = stub.take(self.sfx_offset + RAR5_SIGNATURE.len() as u64);
            io::copy(&mut limited, out)?;
        } else {
            out.write_all(RAR5_SIGNATURE)?;
        }
        if let Some(ref enc) = plan.encrypt_header {
            out.write_all(enc)?;
        }
        let (main_start, qo_field_pos, rr_field_pos, main_hdr) =
            self.write_main_header(&plan.main_meta, plan.rr_percent)?;
        if let Some(ref comment) = plan.comment
            && !comment.is_empty()
        {
            // A header-encrypted archive encrypts the comment data area too
            // (a plaintext comment in a `-hp` archive leaks its text and is
            // not what WinRAR writes), so the session is built here and the
            // header/record/payload all come from one builder call.
            let session = self.service_block_encryption()?;
            let (block, payload) = build_comment_block(comment, session.as_ref());
            self.write_block_header(&block)?;
            self.stream.as_mut().unwrap().write_all(&payload)?;
        }

        // Prefetch every verbatim block with a background reader when the
        // total volume justifies the thread; serial builds read inline.
        #[cfg(feature = "parallel")]
        let pipeline = pipeline_for(plan, src_path);
        let mut reader = File::open(src_path)?;
        let mut chain: Option<super::solid_repack::SolidChainState> = None;
        // Rewrite progress: `(processed_input_bytes, total_bytes)` where
        // total is the rewrite work (kept payload bytes + recompressed
        // input) and `processed` counts input bytes consumed, so the
        // fraction reaches 100% even when deletion shrinks the output.
        let total_bytes: u64 = plan
            .ops
            .iter()
            .map(|op| match op {
                RewriteOp::CopyBlock { len, .. } => *len,
                RewriteOp::Recompress { idx, .. } => self.entries[*idx].header.unpacked_size,
                RewriteOp::Replace { data, .. } => data.len() as u64,
            })
            .sum();
        let mut processed = 0u64;

        for op in &plan.ops {
            self.check_cancel()?;
            if self.progress.is_some() {
                self.report_rewrite_progress(processed, total_bytes);
            }
            match op {
                RewriteOp::CopyBlock {
                    header_bytes,
                    src_data,
                    len,
                    rebuild_header,
                    qo_header,
                } => {
                    let out_pos = self.stream.as_mut().unwrap().stream_position()?;
                    if let Some(qh) = qo_header {
                        self.write_ctx_mut()
                            .locator
                            .quick_open_entries
                            .push((out_pos, qh.clone()));
                    }
                    if *rebuild_header {
                        // Re-serialized plaintext header (a rename): emit it
                        // through the encrypting writer so `-hp` re-encrypts it.
                        self.write_block_header(header_bytes)?;
                    } else {
                        // Verbatim copy: the on-disk header bytes are already
                        // encrypted on an `-hp` archive.
                        self.stream.as_mut().unwrap().write_all(header_bytes)?;
                    }
                    processed += len;
                    // Prefetched in waves when the pipeline runs; anything the
                    // pipeline did not cover (or every byte, without it) is
                    // read straight from the source below.
                    #[cfg(feature = "parallel")]
                    let left = {
                        let mut left = *len;
                        if let Some(pipe) = &pipeline {
                            while left > 0 {
                                let buf = pipe.take()?.ok_or_else(|| {
                                    RarError::Io(io::Error::new(
                                        io::ErrorKind::UnexpectedEof,
                                        "copy pipeline ended early",
                                    ))
                                })?;
                                self.stream.as_mut().unwrap().write_all(&buf)?;
                                left -= buf.len() as u64;
                            }
                        }
                        left
                    };
                    #[cfg(not(feature = "parallel"))]
                    let left = *len;
                    if left > 0 {
                        reader.seek(SeekFrom::Start(*src_data))?;
                        let mut limited = (&mut reader).take(left);
                        io::copy(&mut limited, self.stream.as_mut().unwrap())?;
                    }
                }
                RewriteOp::Recompress {
                    idx,
                    is_deleted,
                    chain_head,
                } => {
                    // A chain head starts a fresh shared window; reusing the
                    // previous chain's state would make this member's stream
                    // reference a window the output no longer holds in that
                    // position.
                    if *chain_head || chain.is_none() {
                        chain = Some(super::solid_repack::SolidChainState::start(
                            crate::format::rar5::read::decode::member_dict_window(
                                self,
                                *idx,
                                &crate::options::DecodeSpec::default(),
                            )?,
                        )?);
                    }
                    let state = chain.as_mut().unwrap();
                    let mut source = crate::format::rar5::read::payload::SingleFileReader {
                        reader: &mut reader,
                    };
                    if *is_deleted {
                        // Advance the shared window without emitting.
                        let _ = state.decode_member(self, &mut source, *idx)?;
                    } else {
                        let name = self.entries[*idx].header.name.clone();
                        state.recompress_member(self, &mut source, *idx, &name)?;
                    }
                    processed += self.entries[*idx].header.unpacked_size;
                }
                RewriteOp::Replace {
                    idx,
                    data,
                    mtime,
                    mtime_ns,
                } => {
                    if self.member_replaceable_at(*idx) {
                        // A standalone (non-solid) member recompresses in a
                        // fresh window.
                        self.emit_replacement(*idx, data, *mtime, *mtime_ns)?;
                    } else {
                        // A solid-chain member: reuse the shared chain state
                        // started by the preceding recompresses, or start it
                        // here when this member is the chain head.
                        if chain.is_none() {
                            chain = Some(super::solid_repack::SolidChainState::start(
                                crate::format::rar5::read::decode::member_dict_window(
                                    self,
                                    *idx,
                                    &crate::options::DecodeSpec::default(),
                                )?,
                            )?);
                        }
                        let state = chain.as_mut().unwrap();
                        let mut source = crate::format::rar5::read::payload::SingleFileReader {
                            reader: &mut reader,
                        };
                        state.replace_solid_member(
                            self,
                            &mut source,
                            *idx,
                            data,
                            *mtime,
                            *mtime_ns,
                        )?;
                    }
                    processed += data.len() as u64;
                }
            }
        }
        #[cfg(feature = "parallel")]
        if let Some(pipe) = pipeline {
            pipe.finish();
        }

        if self.progress.is_some() {
            self.report_rewrite_progress(processed, total_bytes);
        }

        // Quick-open record (rebuilt from the kept headers), locator patch
        // (with the recovery offset), recovery record and end block.
        let qo_pos = if self.write_ctx().locator.quick_open {
            Some(self.write_quick_open_record()?)
        } else {
            None
        };
        let rr_pos = if self.recovery_percent.is_some() {
            Some(self.stream.as_mut().unwrap().stream_position()?)
        } else {
            None
        };
        if qo_pos.is_some() || rr_pos.is_some() {
            self.patch_main_header(
                qo_pos,
                rr_pos,
                main_start,
                qo_field_pos,
                rr_field_pos,
                &main_hdr,
            )?;
        }
        if rr_pos.is_some() {
            self.write_recovery_record_from(tmp_path)?;
        }
        self.write_end_block()?;
        Ok(())
    }
}
