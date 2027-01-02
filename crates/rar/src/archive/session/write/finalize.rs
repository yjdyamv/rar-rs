//! RAR5 finalization: recovery ("RR") and quick-open ("QO") records, main
//! header locator patching, the staged-volume commit and volume-tail padding.
//! Split out of `create.rs`; the parent module still dispatches the entry
//! points, hence `pub(crate)` visibility.

use super::*;

/// The writer retains the data paths until installation succeeds. Recovery
/// builders manage their own transaction, then transfer the exact staged paths.
struct PendingInstall<'a> {
    archive: &'a mut RarArchive,
    recovery: Vec<PathBuf>,
}

impl Drop for PendingInstall<'_> {
    fn drop(&mut self) {
        for path in &self.recovery {
            let _ = std::fs::remove_file(path);
        }
        if self
            .archive
            .session
            .write()
            .is_some_and(|w| w.output.pending.is_some())
        {
            self.archive.discard_pending();
        }
    }
}

#[cfg(test)]
#[test]
fn unwinding_install_releases_data_and_recovery_paths() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("existing.rar");
    std::fs::write(&dest, b"original").unwrap();
    let mut archive = RarArchive::create_with_options(&dest, Default::default()).unwrap();
    archive.add_bytes("member", b"new", 0).unwrap();
    archive.finish_writing().unwrap();
    archive.stream = None;
    let recovery = dir.path().join("staged.part1.rev");
    std::fs::write(&recovery, b"staged").unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _install = PendingInstall {
            archive: &mut archive,
            recovery: vec![recovery],
        };
        panic!("before journal commit");
    }));
    assert!(result.is_err());
    assert!(archive.write_ctx().output.pending.is_none());
    assert_eq!(std::fs::read(&dest).unwrap(), b"original");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

impl RarArchive {
    /// Compute the RAR5 recovery record over the archive written so far
    /// and append the `"RR"` service header. The main header locator was
    /// already patched by [`Self::close`].
    pub(crate) fn write_recovery_record(&mut self) -> RarResult<()> {
        let path = self.write_file_path();
        self.write_recovery_record_from(&path)
    }

    /// The file currently being written: the staged temporary sibling during
    /// an uncommitted create/append, the **staged volume** being filled for an
    /// uncommitted multi-volume set, the final path otherwise.
    ///
    /// A multi-volume create stages every volume under a temporary base, so
    /// `self.path` is the final (not yet written) first volume — the
    /// per-volume recovery record has to read the volume that is actually on
    /// disk, which is `volume_path(parent, tmp_base, current_volume)`.
    pub(crate) fn write_file_path(&self) -> PathBuf {
        match &self.write_ctx().output.pending {
            Some(PendingCommit::Single(tmp)) => tmp.clone(),
            Some(PendingCommit::Volumes {
                parent, tmp_base, ..
            }) => {
                let volume = self.write_ctx().output.current_volume;
                if self.old_volume_numbering() {
                    volume_path_rar4(parent, tmp_base, volume)
                } else {
                    volume_path(parent, tmp_base, volume)
                }
            }
            _ => self.path.clone(),
        }
    }

    /// Bytes the inline recovery record will occupy at the tail of a volume
    /// whose protected prefix spans `prefix_len` bytes — `0` when no record is
    /// requested or the container has no inline record.
    ///
    /// Pure geometry (no parity is computed), so the family writers budget a
    /// volume against it and keep every volume within its `volume_size`: a
    /// per-volume record protects the bytes written before it, so it has to
    /// fit inside the same budget as the end block.
    pub(crate) fn recovery_volume_reserve(&self, prefix_len: u64) -> u64 {
        if self.is_rar13_to40() {
            // The legacy record's strength may be an exact `-rr<N>` sector
            // count rather than a percent, so it is resolved separately.
            return self.recovery_volume_reserve_legacy(prefix_len);
        }
        let Some(percent) = self.recovery_percent else {
            return 0;
        };
        // The QO reserve includes estimated entry lengths. The actual RR
        // may start earlier and require more bytes at a shard boundary.
        let estimate = if self.header_encryption && self.quick_open_record_wanted() {
            crate::recovery::inline::rar5::inline_recovery_payload_bound
        } else {
            crate::recovery::inline::rar5::inline_recovery_payload_len
        };
        let Ok(payload) = estimate(prefix_len, u64::from(percent)) else {
            return 0;
        };
        let hdr = crate::format::rar5::headers::build_service_block(
            "RR",
            &recovery_record_subdata(percent),
            payload,
            crate::format::rar5::BLOCK_FLAG_SKIP_IF_UNKNOWN,
        );
        self.on_disk_header_len(hdr.len() as u64) + payload
    }

    /// WinRAR's per-volume "term" (see `volume_tail_reserve`):
    /// the byte budget a volume of `volume_size` keeps after its member data.
    /// Without `-rr` that is `volume_size - 8` (the end block); with `-rr` it is
    /// the largest RR-start prefix `u` with
    /// `u + inline_recovery_payload_len(u, pct) + 0x16 <= volume_size - 8`,
    /// minus 8. Mirrors `FUN_14007de58` (`Rar7.exe` 7-23); the `0x16` is
    /// `FUN_140054100`'s fixed RR header estimate. See PLAN.md「已知差异」.
    pub(crate) fn volume_term(&self, volume_size: u64) -> u64 {
        let bound = volume_size.saturating_sub(8);
        let Some(percent) = self.recovery_percent else {
            return bound;
        };
        let percent = u64::from(percent);
        let fits = |u: u64| {
            crate::recovery::inline::rar5::inline_recovery_payload_len(u, percent)
                .map(|payload| u.saturating_add(payload).saturating_add(0x16) <= bound)
                .unwrap_or(false)
        };
        if !fits(0) {
            return bound.saturating_sub(8);
        }
        let (mut lo, mut hi) = (0u64, bound);
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if fits(mid) {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        lo.saturating_sub(8)
    }

    /// WinRAR preallocates each non-final volume to `volume_size`, leaving the
    /// unwritten tail zero — but only when the content ends within
    /// `max(volume_size / 128, 1024)` bytes of `volume_size`; a bigger leftover
    /// is *not* padded and the volume stops at its content. The final volume is
    /// never padded. Measured against `Rar7.exe` 7-23 across
    /// `-v{32k..512k} × -rr{1..100}%` (1000/1000 volume sizes). See PLAN.md.
    pub(crate) fn pad_volume_tail(&mut self, next_volume: bool) -> RarResult<()> {
        if !next_volume {
            return Ok(());
        }
        let Some(volume_size) = self.write_ctx().output.volume_size else {
            return Ok(());
        };
        let stream = self.stream.as_mut().unwrap();
        let content = stream.stream_position()?;
        let gap = volume_size.saturating_sub(content);
        let threshold = std::cmp::max(volume_size / 128, 1024);
        if gap == 0 || gap > threshold {
            return Ok(());
        }
        let zeros = [0u8; 8192];
        let mut remaining = gap;
        while remaining > 0 {
            let n = remaining.min(zeros.len() as u64) as usize;
            stream.write_all(&zeros[..n])?;
            remaining -= n as u64;
        }
        Ok(())
    }

    /// Record a cached header and charge it once, including headers copied
    /// during append or a verbatim edit. The traditional 16-byte overhead
    /// suffices unless both the distance and header-size vints are wide.
    pub(crate) fn cache_quick_open_at(&mut self, offset: u64, header: &[u8]) {
        let size = self.write_ctx().output.volume_size.unwrap_or_default();
        let max_width = vint::encoded_size(size.saturating_sub(1)) as u64;
        let len = header.len() as u64;
        let cost = crate::format::rar5::headers::quick_open::entry_len_upper(max_width, len);
        self.write_ctx_mut()
            .locator
            .quick_open_entries
            .cache(offset, header, cost.max(len + 16));
    }

    /// Bytes the per-volume quick-open record will occupy at the tail of the
    /// volume being written: the `QO` service header plus one entry per member
    /// header cached *in this volume*, including the `pending_header`-byte
    /// header about to be emitted. `0` when quick-open is off or the archive is
    /// single-volume (there the record is written once, at close, and no volume
    /// budget has to hold it).
    ///
    /// WinRAR writes one such record per volume, and each entry's distance is
    /// measured from that volume's record back to that volume's copy of the
    /// header, so the catalog never reaches across a volume boundary —
    /// `start_next_volume` empties it for exactly that reason.
    pub(crate) fn quick_open_volume_reserve(&self, pending_header: Option<u64>) -> u64 {
        if !self.quick_open_record_wanted() {
            return 0;
        }
        // Single-volume archives keep no per-volume budget for the record.
        let Some(volume_size) = self.write_ctx().output.volume_size else {
            return 0;
        };
        let mut payload = self.write_ctx().locator.quick_open_entries.reserved();
        if let Some(len) = pending_header {
            // Plain volumes have eight spare bytes after QO. A sealed
            // payload has no such slack: for a distance >= 2 MiB even one
            // additional vint byte can require an entire extra AES block.
            let width = if self.header_encryption {
                (vint::encoded_size(volume_size.saturating_sub(1)) as u64).max(3)
            } else {
                3
            };
            payload += crate::format::rar5::headers::quick_open::entry_len_upper(width, len);
        }
        // With -hp the QO payload is a second, independently sealed
        // block. Its own IV and padding also count towards the size vint.
        let payload = self.on_disk_header_len(payload);
        let hdr = crate::format::rar5::headers::build_service_block(
            "QO",
            &[],
            payload,
            crate::format::rar5::BLOCK_FLAG_SKIP_IF_UNKNOWN,
        );
        self.on_disk_header_len(hdr.len() as u64) + payload
    }

    /// Whether this volume earns a quick-open record.
    ///
    /// `-qo+` always writes one and `-qo-` never does; WinRAR's default (and
    /// ours) only writes one once a member's data run in the volume has grown
    /// past [`QUICK_OPEN_AUTO_THRESHOLD`], which is why a small archive
    /// carries no record even though its main header still reserves the
    /// locator for one.
    pub(crate) fn quick_open_record_wanted(&self) -> bool {
        let locator = &self.write_ctx().locator;
        locator.quick_open && (!locator.quick_open_auto || locator.quick_open_hit)
    }

    /// Note that `packed_run` bytes of member data are about to be written to
    /// the current volume, which is what the automatic quick-open rule keys
    /// on. Measured against WinRAR 7.30: a 4096-byte run writes no record, a
    /// 4097-byte run does, and the run is measured *packed* (a 100 KB member
    /// that compresses to 61 bytes earns nothing).
    pub(crate) fn mark_quick_open_data(&mut self, packed_run: u64) {
        let locator = &mut self.write_ctx_mut().locator;
        locator.volume_data_run = locator.volume_data_run.saturating_add(packed_run);
        if locator.quick_open_auto && locator.volume_data_run > QUICK_OPEN_AUTO_THRESHOLD {
            locator.quick_open_hit = true;
        }
    }

    /// Whether a member header whose packed data run in the current volume is
    /// `packed_run` earns a quick-open entry. WinRAR caches only members whose
    /// run exceeds [`QUICK_OPEN_AUTO_THRESHOLD`]; `-qo+` caches every header and
    /// `-qo-` none.
    pub(crate) fn quick_open_caches(&self, packed_run: u64) -> bool {
        let locator = &self.write_ctx().locator;
        locator.quick_open && (!locator.quick_open_auto || packed_run > QUICK_OPEN_AUTO_THRESHOLD)
    }

    /// Close has already released the stream. On error or unwind, discard
    /// staged files immediately rather than waiting for the writer to drop.
    pub(crate) fn commit_pending(&mut self) -> RarResult<()> {
        let mut install = PendingInstall {
            archive: self,
            recovery: Vec::new(),
        };
        let archive = &mut *install.archive;
        let Some(pending) = archive
            .session
            .write()
            .and_then(|w| w.output.pending.as_ref())
        else {
            return Ok(());
        };
        let installed = archive.install_pending(pending, &mut install.recovery)?;
        archive.write_ctx_mut().output.pending = None;
        install.recovery.clear();
        if let Some(paths) = installed {
            // Deferred append may have changed the volume number padding.
            archive.path = paths[0].clone();
            archive.volume_paths = paths;
            archive.recovery_volumes_percent = None;
            archive.recovery_volumes_count = None;
            archive.write_ctx_mut().output.recovery_ratio = None;
        }
        Ok(())
    }

    fn install_pending(
        &self,
        pending: &PendingCommit,
        recovery: &mut Vec<PathBuf>,
    ) -> RarResult<Option<Vec<PathBuf>>> {
        match pending {
            PendingCommit::Single(tmp) => {
                with_commit_lock(&parent_dir(&self.path), &volume_base_of(&self.path), || {
                    self.edit_commit.verify_sources()?;
                    if let Some(inputs) = &self.edit_commit.pending_volumes {
                        inputs.verify_candidates()?;
                    }
                    install_durable(tmp, &self.path).map(|()| None)
                })
            }
            PendingCommit::Volumes {
                parent,
                tmp_base,
                final_base,
            } => {
                // WinRAR zero-pads the part number to the digit count of
                // the total volume count (part01..part15 for 10+ volumes);
                // the final names carry the same padding.
                let nd = self.volume_paths.len();
                let width = nd.to_string().len().max(1);
                // WinRAR demotes a set that turned out to hold a single volume
                // to a plain `{base}.rar` with no volume flag (a `-v` that fits
                // in one volume is the archive you would get without `-v`). The
                // RAR4 writer already cleared the flag and wrote the short
                // ENDARC before the recovery record, so only the rename is
                // left; the RAR5 commit clears the flag in the staged header.
                let demote = nd == 1 && self.demotes_single_volume();
                let rar5_demote = demote && self.is_rar50_plus();
                let mut data_paths = Vec::with_capacity(nd);
                let mut install = Vec::with_capacity(nd);
                for n in 1..=nd {
                    let tmp = self.rar4_staged_volume_path(parent, tmp_base, n);
                    // RAR4 sets use the zero-padded `.partNN.rar` naming
                    // (WinRAR's default) unless `-vn` asked for the old
                    // `.rar`/`.rNN` scheme; RAR13 always uses the old names;
                    // RAR5 always the zero-padded ones. (`is_rar13_to40()` covers
                    // RAR13 too, so test RAR13 first.)
                    let final_path = if self.is_rar13() {
                        volume_path_rar4(parent, final_base, n)
                    } else if demote {
                        parent.join(format!("{final_base}.rar"))
                    } else if self.is_rar13_to40() {
                        self.rar4_final_volume_path(parent, final_base, n, width)
                    } else {
                        volume_path_padded(parent, final_base, n, width)
                    };
                    if rar5_demote {
                        clear_volume_flag(&tmp, self.sfx_offset)?;
                    }
                    data_paths.push(final_path.clone());
                    install.push((tmp, final_path));
                }
                // Recovery volumes are generated from the staged data
                // volumes and installed by the same journaled commit, so a
                // committed set always carries matching `.rev` files and a
                // failure before the commit leaves the previous set intact.
                *recovery = self.stage_recovery_volumes(parent, tmp_base, nd)?;
                let rev_install = recovery_install_paths(parent, final_base, recovery, nd)?;
                install.extend(rev_install);
                let inputs = self
                    .edit_commit
                    .pending_volumes
                    .as_ref()
                    .ok_or_else(|| RarError::invalid_state("missing volume install plan"))?;
                with_commit_lock(parent, final_base, || {
                    self.edit_commit.verify_sources()?;
                    let retire = inputs.retire_for(&install)?;
                    commit_files_locked(parent, final_base, &install, &retire)
                })?;
                Ok(Some(data_paths))
            }
        }
    }

    /// Whether a `-v` set that turned out to hold exactly one volume is
    /// written as the plain `{base}.rar` archive WinRAR produces without `-v`.
    ///
    /// RAR 1.5–4.x sets qualify: the writer patches the staged main header and
    /// writes the short single-volume ENDARC before the recovery record
    /// ([`Self::demote_rar4_single_volume`]), so the commit only renames. RAR5
    /// sets qualify when the first volume is not header-encrypted (its header
    /// cannot be parsed back to clear `ARCHIVE_FLAG_VOLUME`). RAR 1.3/1.4 keeps
    /// its `.rar`/`.rNN` naming. A single-volume set writes no `.rev` files
    /// regardless (the recovery-volume builder skips a one-volume set), so a
    /// `-rv` request does not change the answer.
    pub(crate) fn demotes_single_volume(&self) -> bool {
        if !self.write_ctx().output.demote_single_volume {
            return false;
        }
        if self.is_rar13() {
            return false;
        }
        if self.is_rar15_to40() {
            return true;
        }
        !self.header_encryption
    }

    /// Append the `"RR"` service header with parity over the archive
    /// prefix read from `prefix_path` (the file being written: the archive
    /// itself in append mode, the replacement file during a rewrite).
    pub(crate) fn write_recovery_record_from(&mut self, prefix_path: &Path) -> RarResult<()> {
        let percent = self.recovery_percent.unwrap_or(0) as u64;
        let stream = self.stream.as_mut().unwrap();
        let archive_size = stream.stream_position()?;
        // Stream the recovery parity from disk instead of buffering the entire
        // prefix in memory, so arbitrarily large archives can carry a recovery
        // record without a multi-gigabyte RAM buffer.
        let rr_data = {
            let reader = std::fs::File::open(prefix_path)?;
            let mut limited = reader.take(archive_size);
            crate::recovery::inline::rar5::build_structural_inline_recovery_data_streaming(
                &mut limited,
                archive_size,
                percent,
                None,
                1,
            )
            .map_err(|e| RarError::format(format!("recovery record encode: {e}")))?
        };

        // RR service header: type 3, name "RR", SubData = the requested percent
        // byte (WinRAR stores it verbatim, including above 100%).
        let subdata = recovery_record_subdata(percent as u8);
        let hdr = crate::format::rar5::headers::build_service_block(
            "RR",
            &subdata,
            rr_data.len() as u64,
            crate::format::rar5::BLOCK_FLAG_SKIP_IF_UNKNOWN,
        );

        self.write_block_header(&hdr)?;
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(&rr_data)?;
        Ok(())
    }

    /// Write the quick-open ("QO") service record at the end of the
    /// archive, caching a full copy of every file header. Returns the
    /// absolute offset of the record for the main-header locator.
    pub(crate) fn write_quick_open_record(&mut self) -> RarResult<u64> {
        let stream = self.stream.as_mut().unwrap();
        let qo_pos = stream.stream_position()?;

        let mut payload = Vec::new();
        for (offset, header) in self.write_ctx().locator.quick_open_entries.iter() {
            let rel = qo_pos.checked_sub(*offset).ok_or_else(|| {
                RarError::format("quick-open cached header is after the QO record")
            })?;
            payload.extend(crate::format::rar5::headers::quick_open::encode_entry(
                rel, header,
            ));
        }

        // With header encryption the data area is sealed too: a fresh IV
        // followed by padded AES-CBC ciphertext, like WinRAR.
        if let Some(key) = crate::format::rar5::read::verify::archive_block_key(self)? {
            let mut iv = [0u8; 16];
            rand::fill(&mut iv);
            let mut sealed = iv.to_vec();
            sealed.extend(crate::crypto::encrypt_data(&payload, &key, &iv));
            payload = sealed;
        }

        // Service header: type 3, name "QO". WinRAR 7.30 writes no SUBDATA
        // record for it (its extra area is empty), so the payload is the data
        // area and nothing else.
        let hdr = crate::format::rar5::headers::build_service_block(
            "QO",
            &[],
            payload.len() as u64,
            crate::format::rar5::BLOCK_FLAG_SKIP_IF_UNKNOWN,
        );

        self.write_block_header(&hdr)?;
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(&payload)?;
        Ok(qo_pos)
    }

    /// Rewrite the main archive header with the real quick-open and/or
    /// recovery-record offsets. Locator fields are stored as vints
    /// relative to the archive start (after the 8-byte signature), matching
    /// WinRAR; fields were preallocated as fixed 5-byte vints at header
    /// write time.
    pub(crate) fn patch_main_header_locator(
        &mut self,
        qo_offset: Option<u64>,
        rr_offset: Option<u64>,
    ) -> RarResult<()> {
        let start = self
            .write_ctx()
            .locator
            .main_header_start
            .ok_or_else(|| RarError::format("main header position unknown"))?;

        // Rebuild the main header: read it back from the stream (plaintext
        // or decrypted), so the patch also works for in-memory sinks. The
        // header key is derived once (cached) and reused for the read-back
        // and the rewrite.
        let header_key = if self.header_encryption {
            Some(self.archive_header_key()?)
        } else {
            None
        };
        let plain = if let Some(key) = header_key.as_ref() {
            let stream = self.stream.as_mut().unwrap();
            let mut iv = [0u8; 16];
            stream.seek(SeekFrom::Start(start))?;
            stream.read_exact(&mut iv)?;
            // Decrypt the first block to learn the header size.
            let mut first = [0u8; 16];
            stream.read_exact(&mut first)?;
            let first_pt = crypto::decrypt_data(&first, key, &iv)?;
            let (hsize, vint_len) = vint::decode_from_slice(&first_pt, 4)
                .map_err(|e| RarError::format(format!("main header vint: {e}")))?;
            let total_raw = 4 + vint_len + hsize as usize;
            let enc_size = total_raw.div_ceil(16) * 16;
            let mut full_ct = vec![0u8; enc_size];
            full_ct[..16].copy_from_slice(&first);
            if enc_size > 16 {
                stream.read_exact(&mut full_ct[16..])?;
            }
            let full_pt = crypto::decrypt_data(&full_ct, key, &iv)?;
            full_pt[..total_raw].to_vec()
        } else {
            let stream = self.stream.as_mut().unwrap();
            stream.seek(SeekFrom::Start(start))?;
            // Read the whole header: parse the size first.
            let mut crc_hdr = [0u8; 5];
            stream.read_exact(&mut crc_hdr)?;
            let (hsize, vint_len) = vint::decode_from_slice(&crc_hdr, 4)
                .map_err(|e| RarError::format(format!("main header vint: {e}")))?;
            let total = 4 + vint_len + hsize as usize;
            let mut hdr = vec![0u8; total];
            hdr[..5].copy_from_slice(&crc_hdr);
            stream.read_exact(&mut hdr[5..])?;
            hdr
        };

        let mut new_header = plain;
        // Locator offsets are relative to the start of the main header block:
        // with header encryption an ENCR block sits in front of it, so
        // `sfx + 8` would be short by that block's size.
        let base = start;
        crate::format::rar5::headers::locator::patch_locator_fields(
            &mut new_header,
            qo_offset,
            rr_offset,
            self.write_ctx()
                .locator
                .qo_offset_field_pos
                .map(|p| p as usize),
            self.write_ctx()
                .locator
                .rr_offset_field_pos
                .map(|p| p as usize),
            base,
        )?;

        let stream = self.stream.as_mut().unwrap();
        if let Some(key) = header_key.as_ref() {
            let mut iv = [0u8; 16];
            rand::fill(&mut iv);
            let ciphertext = crypto::encrypt_data(&new_header, key, &iv);
            stream.seek(SeekFrom::Start(start))?;
            stream.write_all(&iv)?;
            stream.write_all(&ciphertext)?;
        } else {
            stream.seek(SeekFrom::Start(start))?;
            stream.write_all(&new_header)?;
        }
        stream.seek(SeekFrom::End(0))?;
        Ok(())
    }
}
