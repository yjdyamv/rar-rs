//! Multi-volume rewrite: re-split kept members at the volume limit.
//!
//! `VolumeReaders` opens the original volumes lazily; the rewrite walks
//! the members in order, copies kept payloads verbatim and recompresses
//! the affected solid chain, then regenerates `.rev` recovery volumes.

use std::fs::{self, File};
use std::path::{Path, PathBuf};

use std::io::{Read, Seek, SeekFrom};

use crate::archive::RarArchive;
use crate::engine::MemberPlan;
use crate::error::{RarError, RarResult};
use crate::format::rar5::headers::FileHeader;
use crate::format::rar5::{COMP_METHOD_STORE, FILE_FLAG_DIRECTORY};
use crate::fs::atomic::{VOLUME_TAIL, parent_dir, read_write_create, temp_name};

use crate::archive::{PendingCommit, volume_base_of, volume_path, volume_path_padded};

/// Lazily opened readers for every volume of the original archive.
struct VolumeReaders {
    files: Vec<Option<File>>,
    paths: Vec<PathBuf>,
}

impl VolumeReaders {
    fn new(paths: &[PathBuf]) -> Self {
        VolumeReaders {
            files: (0..paths.len()).map(|_| None).collect(),
            paths: paths.to_vec(),
        }
    }
}

impl crate::format::rar5::read::payload::ChunkReader for VolumeReaders {
    fn read_chunk(&mut self, vol: usize, offset: u64, len: u64) -> RarResult<Vec<u8>> {
        let file = self
            .files
            .get_mut(vol)
            .ok_or_else(|| RarError::format(format!("chunk references missing volume {vol}")))?;
        if file.is_none() {
            *file = Some(File::open(&self.paths[vol])?);
        }
        let f = file.as_mut().unwrap();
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
    let data = std::fs::read(path)?;
    if data.len() < 8 + 4 + 4 + 1 + 2 + 2 + 2 + 4
        || &data[..8] != crate::recovery::volumes::rar5::REV5_SIGNATURE
    {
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
    volume_size: u64,
    parent: PathBuf,
    base: String,
    tmp_base: String,
}

struct StagedVolumeRewrite<'a, 'plan> {
    archive: &'a mut RarArchive,
    plan: VolumeRewritePlan<'plan>,
    completed: bool,
}

impl Drop for StagedVolumeRewrite<'_, '_> {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        // Never let close install a partial append. Release the write handle
        // before sweeping all staged data and recovery volumes.
        self.archive.stream = None;
        let output = &mut self.archive.write_ctx_mut().output;
        output.pending = None;
        output.volume_size = None;
        self.plan.remove_staged_volume_set();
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
        // Only an append can reshape the set with an explicit `-v`.
        let requested = match mode {
            VolumeRewriteMode::Edit => None,
            VolumeRewriteMode::DeferredAppend => archive.write_ctx().append_volume_size,
        };
        let volume_size = match requested {
            Some(size) => size,
            None => {
                // Every volume except the last is exactly the size limit.
                let mut sizes = Vec::with_capacity(archive.volume_paths.len());
                for path in &archive.volume_paths {
                    sizes.push(fs::metadata(path)?.len());
                }
                *sizes[..sizes.len() - 1].iter().min().unwrap_or(&sizes[0])
            }
        };
        if volume_size == 0 {
            return Err(RarError::format(match mode {
                VolumeRewriteMode::Edit => "cannot rewrite: volume size is zero",
                VolumeRewriteMode::DeferredAppend => "cannot append: volume size is zero",
            }));
        }

        let base = volume_base_of(&archive.path);
        let parent = parent_dir(&archive.path);
        crate::fs::atomic::recover_interrupted_commit(&parent, &base)?;
        let tmp_base = temp_name(&base, 0, VOLUME_TAIL);
        Ok(Self {
            mode,
            members,
            comment,
            original_path: archive.path.clone(),
            original_volumes: archive.volume_paths.clone(),
            volume_size,
            parent,
            base,
            tmp_base,
        })
    }

    fn staged_part_number(&self, name: &std::ffi::OsStr, suffix: &str) -> Option<usize> {
        name.to_str()?
            .strip_prefix(&self.tmp_base)?
            .strip_prefix(".part")?
            .strip_suffix(suffix)?
            .parse()
            .ok()
    }

    /// Include partial recovery files whose paths the builder never returned,
    /// but not unrelated siblings that merely share the temporary prefix.
    fn remove_staged_volume_set(&self) {
        let Ok(entries) = fs::read_dir(&self.parent) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if self.staged_part_number(&name, ".rar").is_some()
                || self.staged_part_number(&name, ".rev").is_some()
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// Existing `.rev` protection as (recovery volumes, data volumes).
    fn existing_recovery_volume_params(&self) -> RarResult<Option<(u32, u32)>> {
        let orig_width = crate::fs::volume::volume_part_width(&self.original_volumes[0]).max(1);
        for w in [orig_width, 1, 2, 3, 4] {
            let probe = self
                .parent
                .join(format!("{}.part{:0w$}.rev", self.base, 1, w = w));
            if probe.exists() {
                return Ok(Some(rev_params_from_file(&probe)?));
            }
        }
        Ok(None)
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
        readers: &mut VolumeReaders,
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
            completed: false,
        };
        staged.archive.write_staged_volume_set(&staged.plan)?;
        staged.completed = true;
        Ok(())
    }

    fn write_staged_volume_set(&mut self, plan: &VolumeRewritePlan<'_>) -> RarResult<()> {
        // Write the new volume set. `self.path` is only used to place the
        // streamed payload spill (`.{base}.rar.tmp`, next to the final
        // archive); volume naming itself comes from the staged `pending`
        // set, so the staged base never has to reach the spill path.
        let super::MemberEdits {
            deleted,
            chains,
            renames,
            ..
        } = plan.members;
        self.path = plan.parent.join(format!("{}.rar", plan.base));
        self.write_ctx_mut().output.volume_size = Some(plan.volume_size);
        self.volume_paths = vec![volume_path(&plan.parent, &plan.base, 1)];
        self.write_ctx_mut().output.current_volume = 1;
        self.write_ctx_mut().output.bytes_written = 0;
        self.write_ctx_mut().output.pending = Some(PendingCommit::Volumes {
            parent: plan.parent.clone(),
            tmp_base: plan.tmp_base.clone(),
            final_base: plan.base.clone(),
        });
        self.write_signature()?;
        // A header-encrypted set repeats the plaintext encryption header at
        // the start of every volume (WinRAR convention); the first volume
        // needs it here too, and the later ones get it in `start_next_volume`.
        self.write_archive_encryption_header_if_needed()?;
        self.write_archive_header_vol(None)?;
        self.write_ctx_mut().output.bytes_written =
            self.stream.as_mut().unwrap().stream_position()?;
        if let Some(comment) = plan.comment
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
            if prefix + eoa_size + self.recovery_volume_reserve(prefix) > plan.volume_size {
                return Err(RarError::unsupported(
                    "rewriting a multi-volume archive whose comment does not fit in one volume is not supported",
                ));
            }
            self.write_block_header(&block)?;
            self.stream.as_mut().unwrap().write_all(&payload)?;
            self.write_ctx_mut().output.bytes_written =
                self.stream.as_mut().unwrap().stream_position()?;
        }

        let mut readers = VolumeReaders::new(&plan.original_volumes);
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
                    name: entry_name.clone(),
                    attributes: entry.header.attributes,
                    mtime: entry.header.mtime,
                    host_os: entry.header.host_os,
                    file_flags: entry.header.file_flags | FILE_FLAG_DIRECTORY,
                    is_directory: true,
                    ..Default::default()
                };
                let hdr_bytes = fh.to_bytes();
                self.write_block_header(&hdr_bytes)?;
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
                    unpacked_size: hdr.unpacked_size,
                    file_crc: hdr.crc32_val.unwrap_or(0),
                    method: hdr.comp_method,
                    dict_size_log: hdr.comp_dict_size,
                    dict_size_bytes: hdr.dict_size_bytes,
                    extra_data: hdr.extra_data.clone(),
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
        match plan.mode {
            VolumeRewriteMode::Edit => self.commit_staged_volume_set(plan),
            VolumeRewriteMode::DeferredAppend => {
                // Keep the last volume open and pending armed for `close`.
                // A failed parity probe must still abort the staged set.
                if let Some(ratio) = plan.existing_recovery_volume_params()? {
                    self.write_ctx_mut().output.recovery_ratio = Some(ratio);
                }
                Ok(())
            }
        }
    }

    fn commit_staged_volume_set(&mut self, plan: &VolumeRewritePlan<'_>) -> RarResult<()> {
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
        let mut staged_paths: Vec<PathBuf> = Vec::new();
        let result = (|| -> RarResult<()> {
            // The staged set — not the original volume count — is
            // authoritative: a rewrite whose members grew (longer names,
            // additional volumes) can produce more volumes than the archive
            // had, and every one of them must be installed.
            let mut staged: Vec<(usize, PathBuf)> = Vec::new();
            for entry in fs::read_dir(parent)? {
                let entry = entry?;
                let Some(n) = plan.staged_part_number(&entry.file_name(), ".rar") else {
                    continue;
                };
                let path = entry.path();
                if !fs::metadata(&path).map(|m| m.len() > 0).unwrap_or(false) {
                    let _ = fs::remove_file(&path);
                    continue;
                }
                staged_paths.push(path.clone());
                staged.push((n, path));
            }
            staged.sort_by_key(|(n, _)| *n);
            if staged.len() > 65535 {
                return Err(RarError::format(format!(
                    "volume set of {} parts exceeds the RAR5 limit of 65535",
                    staged.len()
                )));
            }
            // WinRAR zero-pads the part number to the digit count of the
            // volume count (part01..part15); the installed set and the
            // regenerated `.rev` files share that canonical naming.
            let width = staged.len().to_string().len().max(1);
            let mut install: Vec<(PathBuf, PathBuf)> = Vec::new();
            let mut final_volumes: Vec<PathBuf> = Vec::new();
            for (n, tmp) in &staged {
                let final_path = volume_path_padded(parent, base, *n, width);
                install.push((tmp.clone(), final_path.clone()));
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
                let written = crate::recovery::volumes::rar5::build_recovery_volumes_for_set(
                    &staged_data,
                    rec_count,
                )?;
                for (k, staged_rev) in written.into_iter().enumerate() {
                    staged_paths.push(staged_rev.clone());
                    let final_rev =
                        parent.join(format!("{base}.part{:0width$}.rev", k + 1, width = width));
                    install.push((staged_rev, final_rev));
                }
            }

            let keep: Vec<PathBuf> = install.iter().map(|(_, f)| f.clone()).collect();
            let retire = crate::fs::volume::stale_volume_paths(
                parent,
                base,
                false,
                &keep,
                &crate::recovery::volumes::rar4::rev_name_belongs_to_set,
            );
            self.check_cancel()?;
            self.edit_commit
                .install(|| crate::fs::atomic::commit_files(parent, base, &install, &retire))?;
            self.volume_paths = final_volumes;
            // Canonical padding can differ from the original name (an
            // unpadded set that grew past nine volumes); reopen from the
            // installed first volume so the catalog reload rediscovers the
            // new set from `self.path`.
            if let Some(first) = self.volume_paths.first() {
                self.path = first.clone();
            }
            Ok(())
        })();
        // `commit_files` installed the staged files (or restored them to
        // their staged names on rollback), so the drop guard must not touch
        // them again.
        self.write_ctx_mut().output.pending = None;
        if result.is_err() {
            for path in &staged_paths {
                let _ = fs::remove_file(path);
            }
        }
        result
    }
}
