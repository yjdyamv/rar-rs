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
    pub(super) fn plan_rewrite(
        &self,
        reader: &mut File,
        main: crate::format::rar5::read::open::MainHeader,
        members: MemberEdits,
        changes: ArchiveChanges,
    ) -> RarResult<RewritePlan> {
        let MemberEdits {
            deleted,
            chains,
            renames,
            mut references,
            versions,
            mut replacements,
        } = members;
        let ArchiveChanges {
            comment,
            force_rr,
            quick_open,
            origin,
        } = changes;
        let file_len = reader.metadata()?.len();
        let (had_qo, _, extra) = split_main_extra(&main.parsed.extra_data)?;
        use crate::options::QuickOpenPolicy;
        let quick_open = quick_open.unwrap_or(if had_qo && !self.header_encryption {
            QuickOpenPolicy::Always
        } else {
            QuickOpenPolicy::Off
        });
        let extra = self.rewrite_main_extra(&extra, origin);

        let mut ops = Vec::new();
        let mut entry_idx = 0usize;
        // Cursor into the sorted, disjoint affected-chain ranges: advance it
        // as each chain closes.
        let mut chain_cursor = 0usize;
        // A filesystem replacement already resets the output encoder. Nothing
        // after that reset can refer to the unchanged prefix. Public byte
        // replacements, on the other hand, continue the encoder's window.
        let mut copy_until = 0;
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
                    let removed = *deleted.get(idx).ok_or(RarError::StaleEntryId)?;
                    prev_file_deleted = removed;
                    let chain = chains
                        .get(chain_cursor)
                        .copied()
                        .filter(|&(start, _)| idx >= start);
                    if let Some((start, end)) = chain {
                        if idx == start {
                            copy_until = (start..=end)
                                .find(|i| deleted[*i] || replacements.contains_key(i))
                                .filter(|i| {
                                    matches!(replacements.get(i), Some(Replacement::File(_)))
                                })
                                .unwrap_or(start);
                        }
                        if idx == end {
                            chain_cursor += 1;
                        }
                        let replacement = replacements.remove(&idx);
                        let entry = &self.entries[idx];
                        // Directories and STORE payloads do not advance the
                        // LZ window. Keep them on the ordinary copy path.
                        if replacement.is_some()
                            || (!entry.is_dir() && entry.header.comp_method != COMP_METHOD_STORE)
                        {
                            let action = match replacement {
                                Some(value) => ChainAction::Replace(value),
                                None if removed => ChainAction::Delete,
                                None if idx < copy_until => {
                                    // No rename/version changes are legal within a
                                    // repacked chain. Require the catalog and the
                                    // reopened block to agree before forwarding it.
                                    if !matches!(entry.chunks.as_slice(), [chunk]
                                        if chunk.data_offset == meta.data_offset && chunk.packed_size == meta.raw.data_size)
                                    {
                                        return Err(RarError::StaleEntryId);
                                    }
                                    ChainAction::CopyPrefix {
                                        header_bytes: meta.header_bytes,
                                        qo_header: quick_open.reserves_locator().then(|| {
                                            crate::format::rar5::headers::frame_block(
                                                &meta.raw.header_data,
                                            )
                                        }),
                                    }
                                }
                                None => ChainAction::Keep,
                            };
                            ops.push(RewriteOp::Recompress {
                                idx,
                                chain_head: idx == start,
                                action,
                            });
                            continue;
                        }
                    } else if let Some(replacement) = replacements.remove(&idx) {
                        if crate::format::rar5::read::solid::is_solid_chain_member(self, idx) {
                            return Err(RarError::unsupported(
                                "cannot replace a member of a solid chain in place",
                            ));
                        }
                        ops.push(RewriteOp::Replace { idx, replacement });
                        continue;
                    }
                    if !removed {
                        // A rename re-serializes the header in plaintext (it
                        // must be re-encrypted for `-hp`); every other kept
                        // member copies its original on-disk header bytes.
                        // Marking an old file version (`-ver`) rebuilds the
                        // header too, with a fresh VERSION extra record.
                        let renamed = renames.get(&idx);
                        let version = versions.get(&idx);
                        let reference = references.remove(&idx);
                        let (header_bytes, rebuild_header) = if renamed.is_some()
                            || version.is_some()
                            || reference.is_some()
                        {
                            let mut fh = self.entries[idx].header.clone();
                            if let Some(new_name) = renamed {
                                fh.name = new_name.clone();
                            }
                            if let Some(update) = reference {
                                fh.extra_data = update.extra_data;
                                fh.unpacked_size = update.size;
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
                            qo_header: if !quick_open.reserves_locator() {
                                None
                            } else if self.header_encryption && !rebuild_header {
                                // The cache contains plaintext headers inside a sealed
                                // QO payload, not the source block's IV and ciphertext.
                                Some(crate::format::rar5::headers::frame_block(
                                    &meta.raw.header_data,
                                ))
                            } else {
                                Some(header_bytes.clone())
                            },
                            header_bytes,
                            src_data: meta.data_offset,
                            len: meta.raw.data_size,
                        });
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
            encrypt_header: main.encrypt_header,
            flags: main.parsed.flags,
            extra,
            quick_open,
            rr_percent: rr_percent.filter(|p| *p > 0),
            comment,
        })
    }
}
