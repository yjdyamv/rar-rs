//! Rewrite planning: walk the archive and emit the op list.

use super::*;

use std::fs::File;

use crate::archive::RarArchive;
use crate::error::{RarError, RarResult};
use crate::format::rar5::headers::{
    BlockCursor, parse_service_block_name, parse_service_recovery_percent, split_main_extra,
};
use crate::format::rar5::{
    BLOCK_FLAG_DEPENDS_PREV, BLOCK_TYPE_END_ARCHIVE, BLOCK_TYPE_FILE_HEADER,
    BLOCK_TYPE_SERVICE_HEADER, COMP_METHOD_STORE,
};

impl RarArchive {
    /// Walk the archive and build the rewrite plan: verbatim copies for
    /// every kept block, recompression ops for the affected solid chains,
    /// and the dropped QO/RR service records (the RR percentage is parsed
    /// so the record can be rebuilt).
    #[allow(clippy::too_many_arguments)] // mirrors the rewrite state machine
    pub(crate) fn plan_rewrite(
        &mut self,
        reader: &mut File,
        deleted: &[bool],
        chains: &[(usize, usize)],
        force_rr: Option<u8>,
        rename_map: Option<&std::collections::HashMap<usize, String>>,
        version_map: Option<&std::collections::HashMap<usize, u64>>,
        replacements: &std::collections::HashMap<usize, Replacement>,
        comment: Option<&[u8]>,
    ) -> RarResult<RewritePlan> {
        let file_len = reader.metadata().map_err(RarError::Io)?.len();

        // Leading blocks: optional archive encryption header (plaintext),
        // then the main archive header (rebuilt so the locator stays
        // consistent with the rewritten archive). The opener re-emits the
        // encryption header verbatim for the rewrite.
        let main = crate::format::rar5::read::open::read_main_header(self, reader)?;
        let encrypt_header = main.encrypt_header;
        let main_meta = main.meta;
        let ah = main.parsed;

        // Decide quick-open capture and recovery rebuild from the main
        // header (write_main_header re-derives them from the same data).
        let (had_qo, _had_rr, _) = split_main_extra(&ah.extra_data)?;
        let capture_qo = had_qo && !self.header_encryption;

        let mut ops = Vec::new();
        let mut entry_idx = 0usize;
        let mut chain_active = false;
        let mut chain_start = usize::MAX;
        let mut chain_end = usize::MAX;
        // Cursor into the sorted, disjoint affected-chain ranges: advance it
        // as each chain closes.
        let mut chain_cursor = 0usize;
        // Some(0) is an explicit removal: do not carry an existing RR block
        // over and do not rebuild one.
        let explicit_rr = force_rr;
        let mut rr_percent = force_rr.filter(|p| *p > 0);
        // Service blocks flagged as dependent on the previous block (e.g.
        // NTFS streams/ACLs) belong to their file: drop them when that file
        // was deleted.
        let mut prev_file_deleted = false;

        let mut blocks = BlockCursor::new(
            file_len,
            crate::format::rar5::read::verify::archive_block_key(self)?,
        );
        while let Some(meta) = blocks.next(reader)? {
            // A block whose declared data area runs past the file means the
            // archive is truncated. `BlockCursor` stops on it but still
            // yields the block; copying it verbatim would emit a block
            // claiming more bytes than the destination holds, and the damage
            // would only surface on the post-commit re-scan — after the
            // original had already been replaced. Refuse here, before a byte
            // is written, so the atomic-rewrite promise ("a failed rewrite
            // leaves the original untouched") holds.
            if meta.raw.data_size > 0 && meta.data_end > file_len {
                return Err(RarError::format(
                    "RAR5: truncated block data area; refusing to edit a damaged archive",
                ));
            }
            match meta.block_type {
                BLOCK_TYPE_END_ARCHIVE => break,
                BLOCK_TYPE_FILE_HEADER => {
                    let idx = entry_idx;
                    entry_idx += 1;
                    if !chain_active
                        && let Some(&(s, e)) = chains.get(chain_cursor)
                        && s == idx
                    {
                        chain_active = true;
                        chain_start = s;
                        chain_end = e;
                    }
                    if chain_active && idx <= chain_end {
                        let entry = &self.entries[idx];
                        if let Some(replacement) = replacements.get(&idx) {
                            // Replace INSIDE a solid chain: the executor
                            // decodes the old bytes (advancing the shared
                            // decoder window, so the chain's later members
                            // still decode) then recompresses the new ones.
                            ops.push(RewriteOp::Replace {
                                idx,
                                data: replacement.data.clone(),
                                mtime: replacement.mtime,
                                mtime_ns: replacement.mtime_ns,
                            });
                        } else if entry.is_dir() || entry.header.comp_method == COMP_METHOD_STORE {
                            // Directories and STORE members never
                            // participate in the LZ window, but their copied
                            // headers still belong in the rebuilt quick-open
                            // record.
                            if !deleted[idx] {
                                ops.push(RewriteOp::CopyBlock {
                                    rebuild_header: false,
                                    qo_header: capture_qo.then(|| meta.header_bytes.clone()),
                                    header_bytes: meta.header_bytes,
                                    src_data: meta.data_offset,
                                    len: meta.raw.data_size,
                                });
                            }
                        } else {
                            ops.push(RewriteOp::Recompress {
                                idx,
                                is_deleted: deleted[idx],
                                chain_head: idx == chain_start,
                            });
                        }
                        if idx == chain_end {
                            chain_active = false;
                            chain_cursor += 1;
                        }
                        prev_file_deleted = deleted[idx];
                    } else if let Some(replacement) = replacements.get(&idx) {
                        // A non-chain in-place replacement keeps the member at
                        // its own slot.
                        ops.push(RewriteOp::Replace {
                            idx,
                            data: replacement.data.clone(),
                            mtime: replacement.mtime,
                            mtime_ns: replacement.mtime_ns,
                        });
                        prev_file_deleted = false;
                    } else if deleted[idx] {
                        prev_file_deleted = true;
                    } else {
                        // A rename re-serializes the header in plaintext (it
                        // must be re-encrypted for `-hp`); every other kept
                        // member copies its original on-disk header bytes.
                        // Marking an old file version (`-ver`) rebuilds the
                        // header too, with a fresh VERSION extra record.
                        let renamed = rename_map.and_then(|m| m.get(&idx));
                        let version = version_map.and_then(|m| m.get(&idx));
                        let (header_bytes, rebuild_header) = if renamed.is_some()
                            || version.is_some()
                        {
                            let mut fh = self.entries[idx].header.clone();
                            if let Some(new_name) = renamed {
                                fh.name = new_name.clone();
                            }
                            if let Some(version) = version {
                                fh.version = Some(*version);
                                fh.extra_data = crate::format::rar5::headers::retain_extra_records(
                                    &fh.extra_data,
                                    &[crate::format::rar5::EXTRA_FILE_VERSION],
                                );
                                fh.extra_data.extend_from_slice(
                                    &crate::format::rar5::headers::version_extra_record(*version),
                                );
                            }
                            (fh.to_bytes(), true)
                        } else {
                            (meta.header_bytes, false)
                        };
                        ops.push(RewriteOp::CopyBlock {
                            rebuild_header,
                            qo_header: if capture_qo {
                                Some(header_bytes.clone())
                            } else {
                                None
                            },
                            header_bytes,
                            src_data: meta.data_offset,
                            len: meta.raw.data_size,
                        });
                        prev_file_deleted = false;
                    }
                }
                BLOCK_TYPE_SERVICE_HEADER => {
                    let name = parse_service_block_name(&meta.raw.header_data)?;
                    if name.as_deref() == Some("RR")
                        && explicit_rr.is_none()
                        && rr_percent.is_none()
                    {
                        rr_percent = parse_service_recovery_percent(&meta.raw.header_data)
                            .filter(|p| *p > 0);
                    }
                    let drops = name.as_deref() == Some("QO")
                        || name.as_deref() == Some("RR")
                        || (comment.is_some() && name.as_deref() == Some("CMT"))
                        || (meta.flags & BLOCK_FLAG_DEPENDS_PREV != 0 && prev_file_deleted);
                    if !drops {
                        ops.push(RewriteOp::CopyBlock {
                            rebuild_header: false,
                            qo_header: None,
                            header_bytes: meta.header_bytes,
                            src_data: meta.data_offset,
                            len: meta.raw.data_size,
                        });
                    }
                }
                _ => ops.push(RewriteOp::CopyBlock {
                    rebuild_header: false,
                    qo_header: None,
                    header_bytes: meta.header_bytes,
                    src_data: meta.data_offset,
                    len: meta.raw.data_size,
                }),
            }
        }

        Ok(RewritePlan {
            ops,
            encrypt_header,
            main_meta,
            rr_percent: rr_percent.filter(|p| *p > 0),
            comment: comment.map(|c| c.to_vec()),
        })
    }
}
