//! Multi-volume rewrite: re-split kept members at the volume limit.
//!
//! `VolumeReaders` opens the original volumes lazily; the rewrite walks
//! the members in order, copies kept payloads verbatim and recompresses
//! the affected solid chain, then regenerates `.rev` recovery volumes.

use std::fs::{self, File};
use std::path::{Path, PathBuf};

use std::io::{Read, Seek, SeekFrom};

use crate::archive::RarArchive;
use crate::archive::edit::source::InputStamp;
use crate::archive::edit::volumes::VolumeInputs;
use crate::engine::MemberPlan;
use crate::error::{RarError, RarResult};
use crate::format::rar5::headers::FileHeader;
use crate::format::rar5::{COMP_METHOD_STORE, FILE_FLAG_DIRECTORY};
use crate::fs::atomic::{VOLUME_TAIL, parent_dir, read_write_create, temp_name};

use crate::archive::{PendingCommit, volume_base_of, volume_path, volume_path_padded};

/// Retain one open input, not one descriptor per volume. Interleaved
/// streams may revisit earlier parts, so remember their original identities.
struct VolumeReaders<'a> {
    paths: &'a [PathBuf],
    seen: Vec<Option<InputStamp>>,
    current: Option<(usize, File)>,
}

impl<'a> VolumeReaders<'a> {
    fn new(paths: &'a [PathBuf]) -> Self {
        Self {
            paths,
            seen: paths.iter().map(|_| None).collect(),
            current: None,
        }
    }

    fn select(&mut self, vol: usize) -> RarResult<&mut File> {
        if self.current.as_ref().is_none_or(|(index, _)| *index != vol) {
            let path = self.paths.get(vol).ok_or_else(|| {
                RarError::format(format!("chunk references missing volume {vol}"))
            })?;
            self.current = None;
            let file = File::open(path).map_err(|e| RarError::io_context_with("open", path, e))?;
            let stamp = InputStamp::read(&file)?;
            match &self.seen[vol] {
                None => self.seen[vol] = Some(stamp),
                Some(first) if first != &stamp => {
                    return Err(RarError::invalid_state(
                        "source volume changed during rewrite",
                    ));
                }
                Some(_) => {}
            }
            self.current = Some((vol, file));
        }
        Ok(&mut self.current.as_mut().unwrap().1)
    }
}

impl crate::format::rar5::read::payload::ChunkReader for VolumeReaders<'_> {
    fn read_chunk(&mut self, vol: usize, offset: u64, len: u64) -> RarResult<Vec<u8>> {
        let f = self.select(vol)?;
        f.seek(SeekFrom::Start(offset))?;
        // Grown by the read rather than pre-sized, like the other
        // `ChunkReader` implementations: `len` is a declared size, so it must
        // not drive an allocation on its own, and `take` bounds how much can
        // actually arrive. `try_from` keeps 32-bit targets honest.
        let len = usize::try_from(len)
            .map_err(|_| RarError::format("chunk size does not fit in usize"))?;
        let mut buf = Vec::new();
        f.take(len as u64).read_to_end(&mut buf)?;
        Ok(buf)
    }
}

/// Parse the recovery parameters out of an existing `.rev` file header:
/// `(rec_count, data_count)`.
fn rev_params_from_file(path: &Path) -> RarResult<(u32, u32)> {
    let mut data = [0; 27];
    File::open(path)?.read_exact(&mut data)?;
    if &data[..8] != crate::recovery::volumes::rar5::REV5_SIGNATURE {
        return Err(RarError::format(format!(
            "{}: not a RAR5 recovery volume",
            path.display()
        )));
    }
    let mut off = 8 + 4 + 4; // signature + header CRC + header size
    if data[off] != 1 {
        return Err(RarError::format(format!(
            "{}: unsupported recovery volume version",
            path.display()
        )));
    }
    off += 1;
    let data_count = u16::from_le_bytes(data[off..off + 2].try_into().unwrap()) as u32;
    off += 2;
    let rec_count = u16::from_le_bytes(data[off..off + 2].try_into().unwrap()) as u32;
    Ok((rec_count, data_count))
}

enum VolumeRewriteMode {
    Edit,
    DeferredAppend,
}

/// The original paths remain authoritative for reads and rollback while the
/// archive's writer tracks the new set.
struct VolumeRewritePlan<'a> {
    mode: VolumeRewriteMode,
    members: &'a super::MemberEdits,
    comment: Option<&'a [u8]>,
    original_path: PathBuf,
    original_volumes: Vec<PathBuf>,
    inputs: VolumeInputs,
    volume_sizes: Vec<u64>,
    parent: PathBuf,
    base: String,
    tmp_base: String,
}

struct StagedVolumeRewrite<'a, 'plan> {
    archive: &'a mut RarArchive,
    plan: VolumeRewritePlan<'plan>,
    recovery: Vec<PathBuf>,
    completed: bool,
}

impl Drop for StagedVolumeRewrite<'_, '_> {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        // Never let close install a partial append. Release the write handle
        // before sweeping all staged data and recovery volumes.
        self.archive.discard_pending();
        self.archive.write_ctx_mut().output.volume_size = None;
        for path in &self.recovery {
            let _ = fs::remove_file(path);
        }
        self.archive.path = std::mem::take(&mut self.plan.original_path);
        self.archive.volume_paths = std::mem::take(&mut self.plan.original_volumes);
    }
}

impl<'a> VolumeRewritePlan<'a> {
    fn prepare(
        archive: &RarArchive,
        mode: VolumeRewriteMode,
        members: &'a super::MemberEdits,
        comment: Option<&'a [u8]>,
    ) -> RarResult<Self> {
        let volume_sizes = match mode {
            VolumeRewriteMode::DeferredAppend
                if !archive.write_ctx().output.volume_sizes.is_empty() =>
            {
                archive.write_ctx().output.volume_sizes.clone()
            }
            _ => crate::archive::edit::volumes::inherited_limits(&archive.volume_paths)?,
        };
        if volume_sizes.is_empty() || volume_sizes.contains(&0) {
            return Err(RarError::format(match mode {
                VolumeRewriteMode::Edit => "cannot rewrite: volume size is zero",
                VolumeRewriteMode::DeferredAppend => "cannot append: volume size is zero",
            }));
        }

        let base = volume_base_of(&archive.volume_paths[0]);
        let parent = parent_dir(&archive.path);
        crate::fs::atomic::recover_interrupted_commit(&parent, &base)?;
        let tmp_base = temp_name(&base, 0, VOLUME_TAIL);
        Ok(Self {
            mode,
            members,
            comment,
            original_path: archive.path.clone(),
            original_volumes: archive.volume_paths.clone(),
            inputs: VolumeInputs::capture(archive)?,
            volume_sizes,
            parent,
            base,
            tmp_base,
        })
    }

    /// Existing `.rev` protection as (recovery volumes, data volumes).
    fn existing_recovery_volume_params(&self) -> RarResult<Option<(u32, u32)>> {
        self.inputs
            .paths()
            .get(self.original_volumes.len())
            .map(|path| rev_params_from_file(path))
            .transpose()
    }
}

impl RarArchive {
    /// Re-emit every "STM" stream record owned by kept member `idx` after its
    /// rebuilt block. Payloads are decoded through the original volumes
    /// (decrypting/decompressing when needed) and written as fresh STORE
    /// blocks; an originally encrypted stream is re-encrypted with its own
    /// ENCR record, a plain one stays plain even when a password is set.
    fn rewrite_surviving_streams(
        &mut self,
        readers: &mut VolumeReaders<'_>,
        idx: usize,
    ) -> RarResult<()> {
        let records: Vec<crate::archive::StreamRecord> = self
            .read_ctx()
            .streams
            .iter()
            .filter(|stream| stream.owner_index == idx)
            .cloned()
            .collect();
        if records.is_empty() {
            return Ok(());
        }
        let limit = self.read_ctx().read_limits.metadata_limit();
        let max_dict_size = self.read_ctx().read_limits.max_dict_size;
        let max_kdf_strength = self.read_ctx().read_limits.max_kdf_strength;
        let password = self.password.clone();
        let streams = crate::format::rar5::read::read_streams_with(
            &records,
            readers,
            password.as_deref(),
            limit,
            max_dict_size,
            max_kdf_strength,
        )?;
        for (name, data, was_encrypted) in streams {
            let password = if was_encrypted {
                password.as_deref()
            } else {
                None
            };
            crate::format::rar5::write::stream::write_stream_record(self, &name, data, password)?;
        }
        Ok(())
    }

    /// Rewrite a multi-volume archive, omitting deleted members.
    ///
    /// Kept members keep their exact compressed payloads but are re-split
    /// at the volume size limit (the official `rar` CLI refuses to modify
    /// multi-volume archives at all; this matches WinRAR's rebuild
    /// behavior). Solid chains are decoded and recompressed like in the
    /// single-volume path. Trailing QO service records are dropped; each
    /// volume's inline recovery record is rebuilt over the volume it ends,
    /// from `self.recovery_percent` (see `carry_multivolume_recovery`), and
    /// `.rev` recovery volumes are regenerated.
    pub(super) fn rewrite_multivolume(
        &mut self,
        members: &super::MemberEdits,
        comment: Option<&[u8]>,
    ) -> RarResult<()> {
        self.stage_volume_set(VolumeRewriteMode::Edit, members, comment)
    }

    /// Stage a whole-set rewrite for a deferred multi-volume append: copy
    /// every existing member into a fresh staged set and leave the last
    /// volume open so the caller can stream the appended members into it.
    ///
    /// The live set is untouched; [`RarArchive::close`] finishes the staged
    /// volumes, rebuilds each volume's recovery record and regenerates the
    /// `.rev` set (rescaled from the ratio recorded here) in one journaled
    /// commit. Appended members start a fresh, non-solid chain, which is a
    /// legal solid archive shape and avoids needing the previous chain's
    /// window.
    pub(crate) fn stage_multivolume_append(&mut self) -> RarResult<()> {
        let comment = self.get_comment()?;
        let members = super::MemberEdits {
            deleted: vec![false; self.entries.len()],
            ..Default::default()
        };
        self.stage_volume_set(
            VolumeRewriteMode::DeferredAppend,
            &members,
            comment.as_deref(),
        )
    }

    fn stage_volume_set(
        &mut self,
        mode: VolumeRewriteMode,
        members: &super::MemberEdits,
        comment: Option<&[u8]>,
    ) -> RarResult<()> {
        let plan = VolumeRewritePlan::prepare(self, mode, members, comment)?;
        // Claim the first volume before arming cleanup: a create collision
        // must not remove another writer's staged set.
        let first = volume_path(&plan.parent, &plan.tmp_base, 1);
        self.stream = Some(Box::new(read_write_create(&first)?));
        let mut staged = StagedVolumeRewrite {
            archive: self,
            plan,
            recovery: Vec::new(),
            completed: false,
        };
        staged
            .archive
            .write_staged_volume_set(&staged.plan, &mut staged.recovery)?;
        if matches!(staged.plan.mode, VolumeRewriteMode::DeferredAppend) {
            staged.archive.edit_commit.pending_volumes =
                Some(Box::new(std::mem::take(&mut staged.plan.inputs)));
        }
        staged.completed = true;
        Ok(())
    }

    fn write_staged_volume_set(
        &mut self,
        plan: &VolumeRewritePlan<'_>,
        recovery: &mut Vec<PathBuf>,
    ) -> RarResult<()> {
        // Write the new volume set. `self.path` is only used to place the
        // streamed payload spill (`.{base}.rar.tmp`, next to the final
        // archive); volume naming itself comes from the staged `pending`
        // set, so the staged base never has to reach the spill path.
        let meta = &mut self.write_ctx_mut().meta;
        if meta.save_archive_metadata && meta.archive_metadata_base.is_none() {
            meta.archive_metadata_base = plan.original_volumes[0]
                .file_name()
                .map(|leaf| leaf.to_string_lossy().into_owned());
        }
        self.path = plan.parent.join(format!("{}.rar", plan.base));
        let first_limit = plan.volume_sizes[0];
        self.write_ctx_mut()
            .output
            .volume_sizes
            .clone_from(&plan.volume_sizes);
        self.write_ctx_mut().output.volume_size = Some(first_limit);
        self.volume_paths = vec![volume_path(&plan.parent, &plan.base, 1)];
        self.write_ctx_mut().output.current_volume = 1;
        self.write_ctx_mut().output.bytes_written = 0;
        self.write_ctx_mut().output.pending = Some(PendingCommit::Volumes {
            parent: plan.parent.clone(),
            tmp_base: plan.tmp_base.clone(),
            final_base: plan.base.clone(),
        });
        if self.sfx_offset != 0 {
            if self.sfx_offset >= first_limit {
                return Err(RarError::unsupported(
                    "SFX module does not fit the rewrite volume size",
                ));
            }
            crate::fs::atomic::copy_prefix(
                &mut File::open(&plan.original_volumes[0])?,
                self.stream.as_mut().unwrap(),
                self.sfx_offset,
            )?;
        }
        self.write_signature()?;
        // A header-encrypted set repeats the plaintext encryption header at
        // the start of every volume (WinRAR convention); the first volume
        // needs it here too, and the later ones get it in `start_next_volume`.
        self.write_archive_encryption_header_if_needed()?;
        self.write_archive_header_vol(None)?;
        self.write_ctx_mut().output.bytes_written =
            self.stream.as_mut().unwrap().stream_position()?;
        self.write_volume_members(plan.members, &plan.original_volumes, plan.comment)?;
        match plan.mode {
            VolumeRewriteMode::Edit => self.commit_staged_volume_set(plan, recovery),
            VolumeRewriteMode::DeferredAppend => {
                if let Some(ratio) = plan.existing_recovery_volume_params()? {
                    self.write_ctx_mut().output.recovery_ratio = Some(ratio);
                }
                Ok(())
            }
        }
    }

    pub(in crate::archive) fn write_prefix_comment(
        &mut self,
        comment: Option<&[u8]>,
    ) -> RarResult<()> {
        if let Some(comment) = comment
            && !comment.is_empty()
        {
            // Same rule as the single-volume writer: under `-hp` the comment
            // data area is ciphertext with its own encryption record.
            let session = self.service_block_encryption()?;
            let (block, payload) =
                crate::format::rar5::headers::build_comment_block(comment, session.as_ref());
            let comment_on_disk =
                self.on_disk_header_len(block.len() as u64) + payload.len() as u64;
            let eoa_size = self.on_disk_header_len(8);
            let prefix = self.write_ctx().output.bytes_written + comment_on_disk;
            if let Some(first_limit) = self.write_ctx().output.volume_size
                && prefix + eoa_size + self.recovery_volume_reserve(prefix) > first_limit
            {
                return Err(RarError::unsupported(
                    "rewriting a multi-volume archive whose comment does not fit in one volume is not supported",
                ));
            }
            self.write_block_header(&block)?;
            self.stream.as_mut().unwrap().write_all(&payload)?;
            self.write_ctx_mut().output.bytes_written =
                self.stream.as_mut().unwrap().stream_position()?;
        }

        Ok(())
    }

    /// Emit the retained prefix into a writer whose first volume is open.
    pub(super) fn write_volume_members(
        &mut self,
        members: &super::MemberEdits,
        original_volumes: &[PathBuf],
        comment: Option<&[u8]>,
    ) -> RarResult<()> {
        let super::MemberEdits {
            deleted,
            chains,
            renames,
            ..
        } = members;
        self.write_prefix_comment(comment)?;
        let mut readers = VolumeReaders::new(original_volumes);
        let mut chain_state: Option<super::solid_repack::SolidChainState> = None;
        let mut in_chain = false;
        let mut chain_end = usize::MAX;
        // Cursor into the sorted, disjoint affected-chain ranges.
        let mut chain_cursor = 0usize;
        let total_bytes: u64 = self
            .entries
            .iter()
            .enumerate()
            .filter(|(i, _)| !deleted[*i])
            .map(|(_, e)| e.header.packed_size)
            .sum();
        let mut processed = 0u64;
        let entries = self.entries.to_vec();
        for (idx, entry) in entries.iter().enumerate() {
            self.check_cancel()?;
            if self.progress.is_some() {
                self.report_rewrite_progress(processed, total_bytes);
                #[cfg(test)]
                super::tests::after_rewrite_progress();
            }
            if !in_chain
                && let Some(&(s, e)) = chains.get(chain_cursor)
                && s == idx
            {
                chain_state = Some(super::solid_repack::SolidChainState::start(
                    crate::format::rar5::read::decode::member_dict_window(
                        self,
                        idx,
                        &crate::options::DecodeSpec::default(),
                    )?,
                )?);
                in_chain = true;
                chain_end = e;
            }
            let is_chain = in_chain && idx <= chain_end;
            if is_chain && idx == chain_end {
                in_chain = false;
                chain_cursor += 1;
            }

            if deleted[idx] {
                if is_chain && !entry.is_dir() && entry.header.comp_method != COMP_METHOD_STORE {
                    // Advance the chain window.
                    let _ = chain_state
                        .as_mut()
                        .unwrap()
                        .decode_member(self, &mut readers, idx)?;
                }
                continue;
            }
            let entry_name = renames
                .get(&idx)
                .cloned()
                .unwrap_or_else(|| entry.header.name.clone());
            if entry.is_dir() {
                let fh = FileHeader {
                    name: entry_name,
                    attributes: entry.header.attributes,
                    extra_data: entry.header.extra_data.clone(),
                    crc32_val: entry.header.crc32_val,
                    mtime: entry.header.mtime,
                    mtime_ns: entry.header.mtime_ns,
                    host_os: entry.header.host_os,
                    file_flags: entry.header.file_flags | FILE_FLAG_DIRECTORY,
                    is_directory: true,
                    ..Default::default()
                };
                crate::format::rar5::write::add::emit_header_only(self, fh)?;
                continue;
            }
            if is_chain && entry.header.comp_method != COMP_METHOD_STORE {
                chain_state.as_mut().unwrap().recompress_member(
                    self,
                    &mut readers,
                    idx,
                    &entry_name,
                )?;
                self.rewrite_surviving_streams(&mut readers, idx)?;
                processed += entry.header.unpacked_size;
                continue;
            }

            // Verbatim payload, re-split across the new volumes. Encrypted
            // members come back decrypted; re-encrypt with the original
            // parameters (same salt/IV/key) so the copied ENCR record and
            // MAC'd header CRC stay valid and the stored bytes are exactly
            // the ciphertext that was read. The read side already derived
            // the keys, so no KDF runs here.
            let payload = self.read_member_packed(&mut readers, idx)?;
            processed += payload.data.len() as u64;
            let hdr = &entry.header;
            let reference = members.references.get(&idx);
            let stored_payload = match (payload.params.as_ref(), payload.keys.as_ref()) {
                (Some(params), Some(keys)) => {
                    crate::crypto::encrypt_data(&payload.data, &keys.key, &params.iv)
                }
                _ => payload.data,
            };
            crate::format::rar5::write::emit::write_file_entry(
                self,
                &MemberPlan {
                    name: entry_name,
                    unpacked_size: reference.map_or(hdr.unpacked_size, |r| r.size),
                    file_crc: hdr.crc32_val.unwrap_or(0),
                    method: hdr.comp_method,
                    dict_size_log: hdr.comp_dict_size,
                    dict_size_bytes: hdr.dict_size_bytes,
                    extra_data: reference.map_or(&hdr.extra_data, |r| &r.extra_data).clone(),
                    attrs: hdr.attributes,
                    mtime: hdr.mtime,
                    solid: hdr.comp_solid,
                    stored_hash: hdr.hash_value,
                },
                &stored_payload,
            )?;
            self.rewrite_surviving_streams(&mut readers, idx)?;
        }
        if self.progress.is_some() {
            self.report_rewrite_progress(processed, total_bytes);
        }
        Ok(())
    }

    fn commit_staged_volume_set(
        &mut self,
        plan: &VolumeRewritePlan<'_>,
        recovery: &mut Vec<PathBuf>,
    ) -> RarResult<()> {
        let parent = &plan.parent;
        let base = plan.base.as_str();
        // The last volume finishes like every other one: its per-volume
        // recovery record (when the set carries one) is written here.
        self.finish_volume(false)?;
        self.stream = None;
        self.write_ctx_mut().output.volume_size = None;
        self.path = plan.original_path.clone();

        // Move the new volumes (and regenerated `.rev` recovery volumes)
        // into place as one journaled commit. `commit_files` parks every
        // replaced or retired file first, so a failure or a process kill
        // mid-swap leaves either the complete new set or the untouched old
        // one — never a mix.
        // The writer registers parts only after exclusive creation. Neither
        // the old set nor lookalike directory entries belong to this count.
        let count = self.volume_paths.len();
        if count > 65535 {
            return Err(RarError::format(format!(
                "volume set of {count} parts exceeds the RAR5 limit of 65535"
            )));
        }
        let width = count.to_string().len();
        let mut install = Vec::with_capacity(count);
        let mut final_volumes = Vec::with_capacity(count);
        for n in 1..=count {
            let tmp = volume_path(parent, &plan.tmp_base, n);
            if fs::metadata(&tmp)?.len() == 0 {
                return Err(RarError::format(format!("empty staged volume {n}")));
            }
            let mut final_path = volume_path_padded(parent, base, n, width);
            if n == 1
                && let Some(ext) = plan.original_volumes[0].extension()
                && (ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("sfx"))
            {
                final_path.set_extension(ext);
                #[cfg(unix)]
                crate::fs::atomic::inherit_mode(&tmp, &plan.original_volumes[0])?;
            }
            install.push((tmp, final_path.clone()));
            final_volumes.push(final_path);
        }

        // Regenerate the `.rev` set from the staged volumes so the
        // recovery files commit together with the data volumes instead
        // of after them (a failure used to leave the data set committed
        // with stale or missing recovery files). WinRAR names `.rev`
        // files with the volume set's own padding (`part01.rev` for a
        // padded set), so probe the whole family like
        // `rev50::rebuild_missing_volumes` does.
        if let Some((rec_count, _data_count)) = plan.existing_recovery_volume_params()? {
            let staged_data: Vec<PathBuf> =
                install.iter().map(|(staged, _)| staged.clone()).collect();
            let rec_count = (rec_count as usize).min(staged_data.len());
            *recovery = crate::recovery::volumes::rar5::stage_recovery_volumes_for_set(
                &staged_data,
                rec_count,
            )?;
            for (k, staged_rev) in recovery.iter().enumerate() {
                let final_rev =
                    parent.join(format!("{base}.part{:0width$}.rev", k + 1, width = width));
                install.push((staged_rev.clone(), final_rev));
            }
        }

        self.check_cancel()?;
        self.edit_commit
            .install_set(parent, base, &install, &plan.inputs)?;
        self.write_ctx_mut().output.pending = None;
        recovery.clear();
        self.volume_paths = final_volumes;
        // Canonical padding can differ from the original name (an
        // unpadded set that grew past nine volumes); reopen from the
        // installed first volume so the catalog reload rediscovers the
        // new set from `self.path`.
        if let Some(first) = self.volume_paths.first() {
            self.path = first.clone();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::rar5::read::payload::ChunkReader;

    #[test]
    fn volume_cursor_revisits_and_rejects_replaced_parts() {
        let dir = tempfile::tempdir().unwrap();
        let paths = [dir.path().join("one"), dir.path().join("two")];
        fs::write(&paths[0], b"first").unwrap();
        fs::write(&paths[1], b"other").unwrap();
        let mut reader = VolumeReaders::new(&paths);
        assert_eq!(reader.read_chunk(0, 2, 3).unwrap(), b"rst");
        assert_eq!(reader.read_chunk(1, 1, 2).unwrap(), b"th");
        assert_eq!(reader.read_chunk(0, 0, 2).unwrap(), b"fi");
        assert_eq!(reader.read_chunk(1, 0, 1).unwrap(), b"o");
        fs::rename(&paths[0], dir.path().join("saved")).unwrap();
        fs::write(&paths[0], b"replacement").unwrap();
        assert!(reader.read_chunk(0, 0, 1).is_err());
        assert!(reader.read_chunk(2, 0, 1).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn volume_cursor_holds_only_the_active_input() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let paths: Vec<_> = (0..12).map(|n| root.join(n.to_string())).collect();
        let mut reader = VolumeReaders::new(&paths);
        for (index, path) in paths.iter().enumerate() {
            fs::write(path, b"ab").unwrap();
            assert_eq!(reader.read_chunk(index, 1, 1).unwrap(), b"b");
            // Other tests run concurrently. Count only this fixture's handles.
            let open = fs::read_dir("/proc/self/fd")
                .unwrap()
                .filter_map(|entry| entry.ok()?.path().read_link().ok())
                .filter(|target| paths.contains(target))
                .count();
            assert_eq!(open, 1, "after reading volume {index}");
        }
    }
}
