//! Write lifecycle: opening the write stream, the archive-header envelope,
//! finalization (quick-open / recovery records / end block) and volume
//! rolling. Methods on [RarArchive] in a sibling impl block (see
//! `crate::archive::mod` for the shared state).

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use super::{
    Mode, PendingCommit, RarArchive, volume_base_of, volume_path, volume_path_padded,
    volume_path_rar4,
};
use crate::crypto;
use crate::detect::RAR5_SIGNATURE;
use crate::error::{RarError, RarResult};
use crate::format::rar5::headers::EndOfArchiveHeader;
use crate::format::rar5::{
    ARCHIVE_FLAG_RECOVERY, ARCHIVE_FLAG_SOLID, ARCHIVE_FLAG_VOLUME, BLOCK_FLAG_EXTRA_DATA,
    END_FLAG_NEXT_VOLUME,
};
use crate::fs::atomic::{
    commit_files, create_staged_volume, create_temp, install_durable, parent_dir,
    read_write_create, recover_interrupted_commit,
};
use crate::vint;

/// Longest member data run a volume may hold without earning a quick-open
/// record. WinRAR's default (no `-qo` switch) writes the "QO" record only for
/// volumes that carry a longer run; the main header keeps reserving the
/// locator either way. Measured against 7.23 and 6.23: 4096 bytes writes no
/// record, 4097 does.
pub(super) const QUICK_OPEN_AUTO_THRESHOLD: u64 = 4096;

/// Clear `ARCHIVE_FLAG_VOLUME` in a staged single-volume archive's main header
/// and recompute its CRC, in place. Used when a `-v` set turned out to hold a
/// single volume: WinRAR writes it as the plain archive you would get without
/// `-v`. Clearing only the low bit cannot change the flags vint's width, so the
/// header length (and every later offset) is stable.
fn clear_volume_flag(path: &Path) -> RarResult<()> {
    let mut bytes = std::fs::read(path)?;
    let sig = RAR5_SIGNATURE.len();
    let (size, size_len) = vint::decode_from_slice(&bytes, sig + 4)
        .map_err(|e| RarError::format(format!("volume main header size: {e}")))?;
    let mut p = sig + 4 + size_len;
    let (_ty, n) = vint::decode_from_slice(&bytes, p)?;
    p += n;
    let (block_flags, n) = vint::decode_from_slice(&bytes, p)?;
    p += n;
    if block_flags & BLOCK_FLAG_EXTRA_DATA != 0 {
        let (_extra, n) = vint::decode_from_slice(&bytes, p)?;
        p += n;
    }
    let (arch_flags, flags_len) = vint::decode_from_slice(&bytes, p)?;
    let cleared = vint::encode(arch_flags & !ARCHIVE_FLAG_VOLUME);
    let body_end = sig
        + 4
        + size_len
        + usize::try_from(size)
            .map_err(|_| RarError::format("volume main header size overflows usize"))?;
    if cleared.len() != flags_len || body_end > bytes.len() {
        return Ok(());
    }
    bytes[p..p + flags_len].copy_from_slice(&cleared);
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&bytes[sig + 4..body_end]);
    bytes[sig..sig + 4].copy_from_slice(&hasher.finalize().to_le_bytes());
    std::fs::write(path, &bytes)?;
    Ok(())
}

impl RarArchive {
    // ── Lifecycle ──────────────────────────────────────────────────────────

    pub(super) fn open_write(&mut self) -> RarResult<()> {
        // Finish or roll back a multi-volume commit that a previous process
        // was killed in the middle of, before staging anything new.
        let parent = parent_dir(&self.path);
        recover_interrupted_commit(&parent, &volume_base_of(&self.path))?;
        if self.is_rar13() {
            return self.open_write_rar13();
        }
        if self.is_rar4() {
            return self.open_write_rar4();
        }
        if let Some(volume_size) = self.write_ctx().output.volume_size {
            if volume_size == 0 {
                return Err(RarError::format("volume size must be greater than zero"));
            }
            let base = volume_base_of(&self.path);
            let parent = parent_dir(&self.path);
            // Stage the volumes under a temporary volume base hidden next to
            // the archive (`.{base}.tmp.part1.rar`); they are moved over the
            // final `{base}.partN.rar` names on close. The staged base is
            // budgeted so the widest part suffix still fits one component;
            // the final names are never shortened.
            let (tmp_base, f) =
                create_staged_volume(&base, |staged| volume_path(&parent, staged, 1))?;
            self.volume_paths = vec![volume_path(&parent, &base, 1)];
            self.write_ctx_mut().output.current_volume = 1;
            self.write_ctx_mut().output.pending = Some(PendingCommit::Volumes {
                parent: parent.clone(),
                tmp_base,
                final_base: base,
            });
            self.stream = Some(Box::new(f));
            self.write_signature()?;
            self.write_archive_encryption_header_if_needed()?;
            self.write_archive_header_vol(None)?;
            self.write_ctx_mut().output.bytes_written =
                self.stream.as_mut().unwrap().stream_position()?;
            return Ok(());
        }

        // Stage the archive under a temporary sibling name; it is moved
        // over the final path on close, so a failed or interrupted
        // creation never leaves a partial archive at the target path.
        self.volume_paths = vec![self.path.clone()];
        let (tmp_path, f) = create_temp(&self.path)?;
        self.write_ctx_mut().output.pending = Some(PendingCommit::Single(tmp_path));
        self.stream = Some(Box::new(f));
        self.write_signature()?;
        self.write_archive_encryption_header_if_needed()?;
        self.write_archive_header()?;
        Ok(())
    }

    /// Write the plaintext archive-level encryption header block (type 0x04)
    /// when header encryption is on, generating the archive params once.
    ///
    /// WinRAR writes this header at the start of EVERY volume of a
    /// header-encrypted multi-volume set (same salt/check on each volume);
    /// every block after it is `[16-byte IV][AES-256-CBC encrypted header]`.
    pub(super) fn write_archive_encryption_header_if_needed(&mut self) -> RarResult<()> {
        if !self.header_encryption {
            return Ok(());
        }
        if self.archive_encr.is_none() {
            let password = self
                .password
                .as_ref()
                .ok_or_else(|| RarError::encrypted("header encryption requires a password"))?;
            let (encr, keys) =
                crypto::EncryptionParams::generate_with_keys(password, self.kdf_strength);
            self.archive_encr = Some(encr);
            self.archive_keys = Some(keys);
        }
        let params = self.archive_encr.as_ref().expect("set just above");
        let block = crate::format::rar5::headers::build_archive_encrypt_header_block(params);
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(&block)?;
        Ok(())
    }

    /// Finalize the archive (writes end-of-archive block in write mode).
    pub(crate) fn close(&mut self) -> RarResult<()> {
        self.check_cancel()?;
        // Finalization runs exactly once. A failure can leave the stream
        // positioned mid-header and may already have written service
        // records; re-running it (a second `close`, or `Drop`'s automatic
        // retry) would append a second quick-open/recovery record or patch
        // the wrong offset. The flag is set before the first trailing write,
        // so neither path can re-enter it.
        if self.finalize_started {
            return Err(RarError::invalid_state(
                "archive finalization was already attempted",
            ));
        }
        self.finish_writing()?;
        self.stream = None;
        // Move the staged files over their final paths: only now does the
        // archive become visible at the target path. Recovery volumes are
        // generated from the staged set and committed in the same
        // transaction, so a committed volume set always has its `.rev`
        // siblings (a failure before the commit leaves the previous set
        // untouched). On failure the staged files are left for [`Drop`] to
        // clean up.
        self.commit_pending()?;
        Ok(())
    }

    /// Write the trailing service records (quick-open, recovery) and the
    /// end-of-archive block. The stream is left open so a caller can take
    /// it back afterwards (in-memory sink seam).
    pub(super) fn finish_writing(&mut self) -> RarResult<()> {
        if self.finalize_started {
            return Err(RarError::invalid_state(
                "archive finalization was already attempted",
            ));
        }
        self.finalize_started = true;
        if self.is_rar13() {
            return self.finish_writing_rar13();
        }
        if self.is_rar4() {
            return self.finish_writing_rar4();
        }
        if self.stream.is_some() && (self.mode == Mode::Write || self.mode == Mode::Append) {
            self.finish_volume(false)?;
            self.mode = Mode::Read; // prevent double-write
        }
        Ok(())
    }

    /// Write the trailing records and the end block of the volume currently
    /// being written: the quick-open record (single-volume archives only), the
    /// inline recovery record and the end-of-archive block, in that order.
    ///
    /// Every volume finishes through here — [`Self::start_next_volume`] for the
    /// volumes that fill up, [`Self::finish_writing`] for the last one — so a
    /// multi-volume set carries one inline recovery record *per volume*,
    /// matching WinRAR's `-rr` (each volume's record protects that volume's own
    /// prefix, its freshly patched main header included). The archive rewrite
    /// path reuses the same rules by simply setting `recovery_percent`.
    pub(super) fn finish_volume(&mut self, next_volume: bool) -> RarResult<()> {
        // Reserve for the record once the volume earns it, but only write it
        // when it actually caches a header: a volume of small members earns the
        // budget yet caches nothing, and WinRAR then writes no record (the
        // reserved tail stays zero padding).
        let quick_open = self.quick_open_record_wanted()
            && !self.write_ctx().locator.quick_open_entries.is_empty();
        let qo_offset = if quick_open {
            Some(self.write_quick_open_record()?)
        } else {
            None
        };
        let rr_offset = if self.recovery_percent.is_some() {
            Some(self.stream.as_mut().unwrap().stream_position()?)
        } else {
            None
        };
        // The locator itself is written whenever quick-open is on at all — in
        // automatic mode even for a volume that earns no record, where both
        // fields stay zero, exactly like WinRAR's default output.
        if rr_offset.is_some() || self.write_ctx().locator.quick_open {
            // The header of THIS volume (with its real QO/RR offsets) must be
            // in place before the parity is computed: the record protects the
            // raw volume bytes, its own main header included.
            self.patch_main_header_locator(qo_offset, rr_offset)?;
        }
        if rr_offset.is_some() {
            self.write_recovery_record()?;
        }
        self.write_end_block_flags(next_volume)?;
        self.pad_volume_tail(next_volume)
    }

    /// Finish writing and hand the underlying stream back (test seam for
    /// in-memory archives; the caller owns the sink afterwards).
    #[cfg(test)]
    pub(crate) fn finish_into_sink(mut self) -> RarResult<Box<dyn super::ArchiveStream>> {
        self.finish_writing()?;
        self.stream
            .take()
            .ok_or_else(|| RarError::format("no archive stream to take"))
    }

    /// Generate the `.rev` recovery-volume files for a multi-volume archive
    /// set (WinRAR `-rv` equivalent), reading the staged volume files that
    /// are about to be committed. Returns the staged `.rev` paths so the
    /// caller can install them in the same atomic commit as the data
    /// volumes; if the generation fails, no data volume is committed.
    ///
    /// WinRAR silently skips recovery volumes when `-v` produced a single
    /// volume (the data fit), and so do we.
    fn stage_recovery_volumes(
        &self,
        parent: &Path,
        tmp_base: &str,
        nd: usize,
    ) -> RarResult<Vec<PathBuf>> {
        if nd < 2 {
            return Ok(Vec::new());
        }
        // Exact count wins; the percent variant is converted at close time.
        // The count is taken as given, even above the data-volume count: WinRAR
        // writes `-rv9` over a four-volume set as nine `.rev` files, and the
        // caller asked for nine. The builder still bounds it by the format's
        // volume limits.
        let rec_count = if let Some(count) = self.recovery_volumes_count {
            count as usize
        } else if let Some(percent) = self.recovery_volumes_percent {
            crate::recovery::rev50::plan_recovery_volume_count(nd, percent as u64)?
        } else if let Some((rec, data)) = self.write_ctx().output.recovery_ratio {
            // A deferred multi-volume append carries the set's old ratio: scale
            // it to the new data-volume count (full protection stays full; a
            // partial set keeps its proportion).
            if data == 0 {
                0
            } else {
                ((rec as usize) * nd).div_ceil(data as usize)
            }
        } else {
            return Ok(Vec::new());
        };
        let staged: Vec<PathBuf> = (1..=nd)
            .map(|n| self.rar4_staged_volume_path(parent, tmp_base, n))
            .collect();
        crate::recovery::rev50::build_recovery_volumes_for_set(&staged, rec_count)
    }

    /// Compute the RAR5 recovery record over the archive written so far
    /// and append the `"RR"` service header. The main header locator was
    /// already patched by [`Self::close`].
    pub(super) fn write_recovery_record(&mut self) -> RarResult<()> {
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
    pub(super) fn write_file_path(&self) -> PathBuf {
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
    pub(super) fn recovery_volume_reserve(&self, prefix_len: u64) -> u64 {
        if self.is_legacy() {
            // The legacy record's strength may be an exact `-rr<N>` sector
            // count rather than a percent, so it is resolved separately.
            return self.recovery_volume_reserve_legacy(prefix_len);
        }
        let Some(percent) = self.recovery_percent else {
            return 0;
        };
        let Ok(payload) =
            crate::recovery::rar50::inline_recovery_payload_len(prefix_len, u64::from(percent))
        else {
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

    /// WinRAR's per-volume "term" (see [`crate::format::rar5::write::emit::volume_tail_reserve`]):
    /// the byte budget a volume of `volume_size` keeps after its member data.
    /// Without `-rr` that is `volume_size - 8` (the end block); with `-rr` it is
    /// the largest RR-start prefix `u` with
    /// `u + inline_recovery_payload_len(u, pct) + 0x16 <= volume_size - 8`,
    /// minus 8. Mirrors `FUN_14007de58` (`Rar7.exe` 7-23); the `0x16` is
    /// `FUN_140054100`'s fixed RR header estimate. See PLAN.md「已知差异」.
    pub(super) fn volume_term(&self, volume_size: u64) -> u64 {
        let bound = volume_size.saturating_sub(8);
        let Some(percent) = self.recovery_percent else {
            return bound;
        };
        let percent = u64::from(percent);
        let fits = |u: u64| {
            crate::recovery::rar50::inline_recovery_payload_len(u, percent)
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
    fn pad_volume_tail(&mut self, next_volume: bool) -> RarResult<()> {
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
    pub(super) fn quick_open_volume_reserve(&self, pending_header: Option<u64>) -> u64 {
        if !self.quick_open_record_wanted() {
            return 0;
        }
        // Single-volume archives keep no per-volume budget for the record.
        if self.write_ctx().output.volume_size.is_none() {
            return 0;
        }
        let mut payload = 0u64;
        for (_, header) in &self.write_ctx().locator.quick_open_entries {
            // For an already-cached header WinRAR's per-entry reserve is a flat
            // `header_len + 16` — measured against 7.23 across header sizes (the
            // old `entry_len_upper` under-reserved a few bytes, moving where
            // member data stops in a full volume).
            payload += 16 + header.len() as u64;
        }
        if let Some(len) = pending_header {
            // WinRAR estimates the pending header with a fixed 3-byte distance.
            payload += crate::format::rar5::headers::quick_open::entry_len_upper(3, len);
        }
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
    pub(super) fn quick_open_record_wanted(&self) -> bool {
        let locator = &self.write_ctx().locator;
        locator.quick_open && (!locator.quick_open_auto || locator.quick_open_hit)
    }

    /// Note that `packed_run` bytes of member data are about to be written to
    /// the current volume, which is what the automatic quick-open rule keys
    /// on. Measured against WinRAR 7.23: a 4096-byte run writes no record, a
    /// 4097-byte run does, and the run is measured *packed* (a 100 KB member
    /// that compresses to 61 bytes earns nothing).
    pub(super) fn mark_quick_open_data(&mut self, packed_run: u64) {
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
    pub(super) fn quick_open_caches(&self, packed_run: u64) -> bool {
        let locator = &self.write_ctx().locator;
        locator.quick_open && (!locator.quick_open_auto || packed_run > QUICK_OPEN_AUTO_THRESHOLD)
    }

    /// Move the staged write files over their final paths. Called on
    /// successful close only; on failure the staged files are left in
    /// place for [`Drop`] to clean up.
    pub(super) fn commit_pending(&mut self) -> RarResult<()> {
        // An archive opened purely for reading has no write context (and no
        // staged pending commit); `close` runs on every `Drop`, so this
        // must be a no-op there rather than panic in `write_ctx_mut`.
        let Some(pending) = self.write.as_mut().and_then(|w| w.output.pending.take()) else {
            return Ok(());
        };
        let result = match &pending {
            PendingCommit::Single(tmp) => install_durable(tmp, &self.path),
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
                let rar5_demote = demote && !self.is_legacy();
                let mut data_paths = Vec::with_capacity(nd);
                let mut install = Vec::with_capacity(nd);
                for n in 1..=nd {
                    let tmp = self.rar4_staged_volume_path(parent, tmp_base, n);
                    // RAR4 sets use the zero-padded `.partNN.rar` naming
                    // (WinRAR's default) unless `-vn` asked for the old
                    // `.rar`/`.rNN` scheme; RAR13 always uses the old names;
                    // RAR5 always the zero-padded ones. (`is_legacy()` covers
                    // RAR13 too, so test RAR13 first.)
                    let final_path = if self.is_rar13() {
                        volume_path_rar4(parent, final_base, n)
                    } else if demote {
                        parent.join(format!("{final_base}.rar"))
                    } else if self.is_legacy() {
                        self.rar4_final_volume_path(parent, final_base, n, width)
                    } else {
                        volume_path_padded(parent, final_base, n, width)
                    };
                    if rar5_demote {
                        clear_volume_flag(&tmp)?;
                    }
                    data_paths.push(final_path.clone());
                    install.push((tmp, final_path));
                }
                // Recovery volumes are generated from the staged data
                // volumes and installed by the same journaled commit, so a
                // committed set always carries matching `.rev` files and a
                // failure before the commit leaves the previous set intact.
                let revs = match self.stage_recovery_volumes(parent, tmp_base, nd) {
                    Ok(revs) => revs,
                    Err(error) => {
                        // The builder writes the `.rev` files one by one;
                        // drop the ones it managed to write before failing
                        // so no partial parity set is left next to the
                        // staged volumes.
                        Self::remove_staged_recovery_files(parent, tmp_base);
                        self.write_ctx_mut().output.pending = Some(pending);
                        return Err(error);
                    }
                };
                let rev_install = match recovery_install_paths(parent, final_base, &revs, width) {
                    Ok(install) => install,
                    Err(error) => {
                        Self::remove_staged_recovery_files(parent, tmp_base);
                        self.write_ctx_mut().output.pending = Some(pending);
                        return Err(error);
                    }
                };
                install.extend(rev_install);
                // A shorter overwrite must not leave parts of the previous,
                // longer set behind: retire every existing volume the new
                // set does not replace. The commit below parks them with the
                // replaced originals and restores them if it rolls back.
                // The new `.rev` files are in `keep`, so a stale-set scan
                // never retires the parity generated in this same commit.
                let keep: Vec<PathBuf> = install.iter().map(|(_, f)| f.clone()).collect();
                let retire = crate::fs::volume::stale_volume_paths(
                    parent,
                    final_base,
                    self.is_legacy(),
                    &keep,
                    &crate::recovery::rev3::rev_name_belongs_to_set,
                );
                let result = commit_files(parent, final_base, &install, &retire);
                if result.is_ok() {
                    // A deferred append rewrote the set from a temporary base;
                    // follow the (possibly re-padded) installed first volume.
                    self.path = data_paths[0].clone();
                    self.volume_paths = data_paths;
                    // The .rev generation is one-shot: never re-run it on a
                    // later close (the data volumes are already installed).
                    self.recovery_volumes_percent = None;
                    self.recovery_volumes_count = None;
                    self.write_ctx_mut().output.recovery_ratio = None;
                }
                result
            }
        };
        match result {
            Ok(()) => Ok(()),
            Err(e) => {
                // Keep the pending state so the drop guard removes any
                // staged files that were not committed.
                self.write_ctx_mut().output.pending = Some(pending);
                Err(e)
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
    fn demotes_single_volume(&self) -> bool {
        if !self.write_ctx().output.demote_single_volume {
            return false;
        }
        if self.is_rar13() {
            return false;
        }
        if self.is_rar4() {
            return true;
        }
        !self.header_encryption
    }

    /// Remove the staged `.rev` files the recovery-volume builder may have
    /// written before failing. Called with the staged volume base; the
    /// builder names every file after it, so the sweep cannot match
    /// anything else.
    pub(super) fn remove_staged_recovery_files(parent: &Path, tmp_base: &str) {
        let Ok(entries) = std::fs::read_dir(parent) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(tmp_base) && name.ends_with(".rev") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Append the `"RR"` service header with parity over the archive
    /// prefix read from `prefix_path` (the file being written: the archive
    /// itself in append mode, the replacement file during a rewrite).
    pub(super) fn write_recovery_record_from(&mut self, prefix_path: &Path) -> RarResult<()> {
        let percent = self.recovery_percent.unwrap_or(0) as u64;
        let stream = self.stream.as_mut().unwrap();
        let archive_size = stream.stream_position()?;
        // Stream the recovery parity from disk instead of buffering the entire
        // prefix in memory, so arbitrarily large archives can carry a recovery
        // record without a multi-gigabyte RAM buffer.
        let rr_data = {
            let reader = std::fs::File::open(prefix_path)?;
            let mut limited = reader.take(archive_size);
            crate::recovery::rar50::build_structural_inline_recovery_data_streaming(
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
    pub(super) fn write_quick_open_record(&mut self) -> RarResult<u64> {
        let stream = self.stream.as_mut().unwrap();
        let qo_pos = stream.stream_position()?;

        let mut payload = Vec::new();
        for (offset, header) in &self.write_ctx().locator.quick_open_entries {
            let rel = qo_pos.checked_sub(*offset).ok_or_else(|| {
                RarError::format("quick-open cached header is after the QO record")
            })?;
            payload.extend(crate::format::rar5::headers::quick_open::encode_entry(
                rel, header,
            ));
        }

        // With header encryption the data area is sealed too: a fresh IV
        // followed by padded AES-CBC ciphertext, like WinRAR.
        if let Some(key) = crate::format::rar5::extract::verify::archive_block_key(self)? {
            let mut iv = [0u8; 16];
            rand::fill(&mut iv);
            let mut sealed = iv.to_vec();
            sealed.extend(crate::crypto::encrypt_data(&payload, &key, &iv));
            payload = sealed;
        }

        // Service header: type 3, name "QO". WinRAR 7.23 writes no SUBDATA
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
    pub(super) fn patch_main_header_locator(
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

    // ── Signature ──────────────────────────────────────────────────────────

    pub(super) fn write_signature(&mut self) -> RarResult<()> {
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(RAR5_SIGNATURE)?;
        Ok(())
    }

    // ── Writing ────────────────────────────────────────────────────────────

    /// Reserved width of the locator's QO/RR offset fields: the caller's size
    /// estimate selects a WinRAR-matching width, otherwise the default
    /// preallocated 5 bytes.
    pub(super) fn locator_offset_width(&self) -> usize {
        self.write_ctx()
            .locator
            .offset_width
            .unwrap_or(crate::format::rar5::headers::locator::DEFAULT_OFFSET_WIDTH)
    }

    /// Extra records to place in a main header before the locator: the
    /// `-ams` metadata record when the writer saves one, otherwise nothing.
    fn archive_metadata_extra(&self, volume_number: Option<u64>) -> Vec<u8> {
        let meta = &self.write_ctx().meta;
        if !meta.save_archive_metadata {
            return Vec::new();
        }
        let stored_name = meta.archive_metadata_base.clone().unwrap_or_else(|| {
            self.path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
        });
        // A rebuild writes the staged set under its first volume's name
        // (`v.part1.rar`), but `-ams` must record the set's real base name.
        let stored_name = match stored_name.strip_suffix(".part1.rar") {
            Some(base) if stored_name != ".part1.rar" => format!("{base}.rar"),
            _ => stored_name,
        };
        let name = match volume_number {
            None => stored_name,
            Some(number) => {
                // The volume number field is one less than the part number
                // (`part2` carries 1), so the stored name uses `number + 1`.
                let part = number + 1;
                match stored_name.rsplit_once(".rar") {
                    Some((base, "")) => format!("{base}.part{part}.rar"),
                    _ => format!("{stored_name}.part{part}"),
                }
            }
        };
        let time = meta
            .archive_metadata_time
            .unwrap_or_else(std::time::SystemTime::now);
        crate::format::rar5::headers::archive_metadata_record(&name, time)
    }

    pub(super) fn write_archive_header(&mut self) -> RarResult<()> {
        if self.recovery_percent.is_some() || self.write_ctx().locator.quick_open {
            return self.write_archive_header_with_locators();
        }
        let flags = if self.write_ctx().solid.mode {
            ARCHIVE_FLAG_SOLID
        } else {
            0
        };
        let extra = self.archive_metadata_extra(None);
        let (hdr, _, _) = crate::format::rar5::headers::locator::build_main_header(
            flags,
            &extra,
            false,
            false,
            None,
            self.locator_offset_width(),
        );
        self.write_block_header(&hdr)
    }

    /// Write the main archive header with a locator record for the
    /// quick-open and/or recovery-record offsets, plus the archive flags
    /// (`MHFL_RECOVERY`, `MHFL_SOLID`) as needed.
    ///
    /// The offset fields are preallocated as fixed 5-byte vints so the
    /// header length never changes; the real offsets are patched in at
    /// close time.
    pub(super) fn write_archive_header_with_locators(&mut self) -> RarResult<()> {
        let quick_open = self.write_ctx().locator.quick_open;
        let recovery = self.recovery_percent.is_some();
        let mut arch_flags = 0u64;
        if recovery {
            arch_flags |= ARCHIVE_FLAG_RECOVERY;
        }
        if self.write_ctx().solid.mode {
            arch_flags |= ARCHIVE_FLAG_SOLID;
        }
        let extra = self.archive_metadata_extra(None);
        let (hdr, qo_field, rr_field) = crate::format::rar5::headers::locator::build_main_header(
            arch_flags,
            &extra,
            quick_open,
            recovery,
            None,
            self.locator_offset_width(),
        );

        let main_header_start = self.stream.as_mut().unwrap().stream_position()?;
        self.write_block_header(&hdr)?;
        let ctx = self.write_ctx_mut();
        ctx.locator.main_header_start = Some(main_header_start);
        ctx.locator.qo_offset_field_pos = qo_field.map(|p| p as u64);
        ctx.locator.rr_offset_field_pos = rr_field.map(|p| p as u64);
        Ok(())
    }

    /// Write a non-first volume's main header (volume flag + number) with its
    /// own locator record when this archive carries an inline recovery
    /// record: WinRAR protects **every** volume of a set with one of its own,
    /// so each volume's header advertises `ARCHIVE_FLAG_RECOVERY` and carries
    /// the RR offset field that [`Self::finish_volume`] patches at close.
    pub(super) fn write_archive_header_vol(&mut self, volume_number: Option<u64>) -> RarResult<()> {
        let recovery = self.recovery_percent.is_some();
        let quick_open = self.write_ctx().locator.quick_open;
        let mut arch_flags = ARCHIVE_FLAG_VOLUME;
        if recovery {
            arch_flags |= ARCHIVE_FLAG_RECOVERY;
        }
        if self.write_ctx().solid.mode || self.archive_solid {
            arch_flags |= ARCHIVE_FLAG_SOLID;
        }
        let extra = self.archive_metadata_extra(volume_number);
        let (hdr, qo_field, rr_field) = crate::format::rar5::headers::locator::build_main_header(
            arch_flags,
            &extra,
            quick_open,
            recovery,
            volume_number,
            self.locator_offset_width(),
        );
        let main_header_start = self.stream.as_mut().unwrap().stream_position()?;
        self.write_block_header(&hdr)?;
        let ctx = self.write_ctx_mut();
        ctx.locator.main_header_start = Some(main_header_start);
        ctx.locator.qo_offset_field_pos = qo_field.map(|p| p as u64);
        ctx.locator.rr_offset_field_pos = rr_field.map(|p| p as u64);
        Ok(())
    }

    pub(super) fn write_end_block(&mut self) -> RarResult<()> {
        self.write_end_block_flags(false)
    }

    pub(super) fn write_end_block_flags(&mut self, next_volume: bool) -> RarResult<()> {
        let flags = if next_volume { END_FLAG_NEXT_VOLUME } else { 0 };
        let eoa = EndOfArchiveHeader { flags };
        let hdr_bytes = eoa.to_bytes();
        self.write_block_header(&hdr_bytes)
    }

    // ── RAR4 write path ──────────────────────────────────────────────────

    // ── RAR 1.3/1.4 write path ───────────────────────────────────────────

    /// Stage a RAR 1.3/1.4 archive: the signature is written immediately,
    /// the main header is deferred until the archive comment is known (first
    /// member or close). Multi-volume sets stage under a temporary base and
    /// are installed as the legacy `.rar`/`.rNN` names on close.
    fn open_write_rar13(&mut self) -> RarResult<()> {
        if let Some(volume_size) = self.write_ctx().output.volume_size {
            if volume_size == 0 {
                return Err(RarError::format("volume size must be greater than zero"));
            }
            let base = volume_base_of(&self.path);
            let parent = parent_dir(&self.path);
            let (tmp_base, f) =
                create_staged_volume(&base, |staged| volume_path(&parent, staged, 1))?;
            self.volume_paths = vec![volume_path_rar4(&parent, &base, 1)];
            self.write_ctx_mut().output.current_volume = 1;
            self.write_ctx_mut().output.pending = Some(PendingCommit::Volumes {
                parent: parent.clone(),
                tmp_base,
                final_base: base,
            });
            self.stream = Some(Box::new(f));
            let ctx = self.write_ctx_mut();
            ctx.output.rar13_header_pending = true;
            ctx.output.bytes_written = 0;
            return Ok(());
        }

        self.volume_paths = vec![self.path.clone()];
        let (tmp_path, f) = create_temp(&self.path)?;
        self.write_ctx_mut().output.pending = Some(PendingCommit::Single(tmp_path));
        self.stream = Some(Box::new(f));
        // The main header (signature included) is deferred until the archive
        // comment is known: first member or close.
        let ctx = self.write_ctx_mut();
        ctx.output.rar13_header_pending = true;
        ctx.output.bytes_written = 0;
        Ok(())
    }

    fn finish_writing_rar13(&mut self) -> RarResult<()> {
        if self.stream.is_some() && (self.mode == Mode::Write || self.mode == Mode::Append) {
            self.emit_rar13_main_header()?;
            self.mode = Mode::Read; // prevent double-write
        }
        Ok(())
    }

    fn open_write_rar4(&mut self) -> RarResult<()> {
        if let Some(volume_size) = self.write_ctx().output.volume_size {
            if volume_size == 0 {
                return Err(RarError::format("volume size must be greater than zero"));
            }
            let base = volume_base_of(&self.path);
            let parent = parent_dir(&self.path);
            let old_numbering = self.old_volume_numbering();
            let (tmp_base, f) = create_staged_volume(&base, |staged| {
                if old_numbering {
                    volume_path_rar4(&parent, staged, 1)
                } else {
                    volume_path(&parent, staged, 1)
                }
            })?;
            self.volume_paths = vec![self.rar4_final_volume_path(&parent, &base, 1, 1)];
            self.write_ctx_mut().output.current_volume = 1;
            self.write_ctx_mut().output.pending = Some(PendingCommit::Volumes {
                parent: parent.clone(),
                tmp_base,
                final_base: base,
            });
            self.stream = Some(Box::new(f));
            self.write_rar4_signature()?;
            self.write_rar4_main_header()?;
            self.write_ctx_mut().output.bytes_written =
                self.stream.as_mut().unwrap().stream_position()?;
            return Ok(());
        }

        self.volume_paths = vec![self.path.clone()];
        let (tmp_path, f) = create_temp(&self.path)?;
        self.write_ctx_mut().output.pending = Some(PendingCommit::Single(tmp_path));
        self.stream = Some(Box::new(f));
        self.write_rar4_signature()?;
        self.write_rar4_main_header()?;
        Ok(())
    }

    fn write_rar4_signature(&mut self) -> RarResult<()> {
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(crate::detect::RAR4_SIGNATURE)?;
        Ok(())
    }

    fn write_rar4_main_header(&mut self) -> RarResult<()> {
        use crate::format::rar4::{MHD_FIRSTVOLUME, MHD_NEWNUMBERING, MHD_SOLID, MHD_VOLUME};
        let is_solid = self.write_ctx().solid.mode;
        let is_multivolume = self.write_ctx().output.volume_size.is_some();
        let mut flags: u16 = 0;
        if is_solid {
            flags |= MHD_SOLID;
        }
        if is_multivolume {
            flags |= MHD_VOLUME;
            // WinRAR flags every volume of a modern set MHD_NEWNUMBERING
            // (`.partNN.rar` names); `-vn` (`old_numbering`) leaves it clear.
            if !self.old_volume_numbering() {
                flags |= MHD_NEWNUMBERING;
            }
            // The first volume of a RAR 3.0+ set flags MHD_FIRSTVOLUME
            // alongside MHD_VOLUME; the RAR 1.5/2.x writers left it clear
            // (WinRAR 2.90 writes 0x0001 on every volume).
            if self.write_ctx().output.current_volume == 1
                && self.write_ctx().solid.rar4_unp_ver >= 29
            {
                flags |= MHD_FIRSTVOLUME;
            }
        }
        if self.header_encryption {
            // `-hp`: the main header is written in plaintext as the marker,
            // and every block after it is header-encrypted (RAR4 convention,
            // matching `scan_volume`).
            flags |= crate::format::rar4::MHD_PASSWORD;
        }
        if self.recovery_percent.is_some() || self.recovery_sectors.is_some_and(|count| count > 0) {
            // MHD_RECOVERY: the archive carries a recovery record (the
            // NEWSUB `RR` block written at close). WinRAR's repair looks
            // for this bit before scanning for the record.
            flags |= crate::format::rar4::MHD_RECOVERY;
        }
        let buf = crate::format::rar4::write::build_main_header(flags);
        let stream = self.stream.as_mut().unwrap();
        let offset = stream.stream_position()?;
        stream.write_all(&buf)?;
        if self.write_ctx().output.current_volume <= 1 {
            // Kept so a legacy (`unp_ver < 29`) archive comment — which lives
            // *inside* this header rather than in a `CMT` NEWSUB block — can
            // be spliced in before the first member is written.
            self.write_ctx_mut().rar4.main_header = Some((offset, buf));
        }
        Ok(())
    }

    fn finish_writing_rar4(&mut self) -> RarResult<()> {
        if self
            .write
            .as_ref()
            .is_some_and(|w| w.rar4.multivolume_append)
        {
            // Deferred multi-volume append: close repacks the whole set
            // (surviving members + buffered additions) at the set's original
            // volume size — or a requested one (`-v` on an existing archive) —
            // numbering, solid flag, comment and per-volume recovery strength,
            // then replaces the volumes atomically.
            let additions = std::mem::take(&mut self.write_ctx_mut().rar4.solid_append_entries);
            let comment = self.write_ctx_mut().rar4.writer_comment.take();
            self.write_ctx_mut().rar4.solid_append = false;
            self.write_ctx_mut().rar4.multivolume_append = false;
            let none_deleted = vec![false; self.entries.len()];
            // New numbering names volumes `.partNN.rar`; old numbering uses
            // `.rar`/`.r00`. It is a property of an existing set's names, so a
            // single-file source (a `-v` reshape) defaults to the modern names.
            let old_numbering = self.volume_paths.len() > 1
                && self.volume_paths.iter().skip(1).all(|path| {
                    path.file_name()
                        .map(|name| {
                            !name
                                .to_string_lossy()
                                .to_ascii_lowercase()
                                .contains(".part")
                        })
                        .unwrap_or(false)
                });
            let solid = self.archive_solid;
            let volume_size_override = self.write_ctx().append_volume_size;
            crate::archive::rar4_edit::repack_multivolume_archive(
                self,
                &none_deleted,
                &std::collections::HashMap::new(),
                comment.as_deref(),
                None,
                None,
                0,
                &additions,
                &[],
                solid,
                old_numbering,
                volume_size_override,
            )?;
            self.mode = Mode::Read;
            return Ok(());
        }
        if self.write.as_ref().is_some_and(|w| w.rar4.solid_append) {
            // Deferred solid append: close repacks the whole archive
            // (surviving members re-encoded in chain order + the buffered
            // additions), preserving the original comment and rebuilding
            // the recovery record. The original file is replaced atomically
            // inside the repack.
            let additions = std::mem::take(&mut self.write_ctx_mut().rar4.solid_append_entries);
            self.write_ctx_mut().rar4.solid_append = false;
            let none_deleted = vec![false; self.entries.len()];
            crate::archive::rar4_edit::repack_solid_archive(
                self,
                &none_deleted,
                &std::collections::HashMap::new(),
                None,
                None,
                None,
                0,
                &additions,
                &[],
            )?;
            self.mode = Mode::Read;
            return Ok(());
        }
        if self.stream.is_some() && (self.mode == Mode::Write || self.mode == Mode::Append) {
            // Demote a `-v` set that turned out to hold a single volume to the
            // plain archive *before* the recovery record is computed, so the
            // record protects the demoted header (matching WinRAR).
            self.demote_rar4_single_volume()?;
            // `-rr`: the legacy NEWSUB (0x7a) recovery record goes between
            // the last member and the end-of-archive block, in every volume of
            // a set (matching WinRAR's RAR4 writer). Appending to an archive
            // that carried a record rebuilds it over the whole new prefix at
            // its original parity strength.
            self.finish_volume_rar4(false)?;
            self.mode = Mode::Read;
        }
        Ok(())
    }

    /// Clear the volume flags of a `-v` set that turned out to hold a single
    /// volume, in the staged main header, in place — WinRAR writes such a set
    /// as the plain archive you would get without `-v`. Only the first (and
    /// only) volume qualifies. Run before the recovery record so the record
    /// protects the demoted header; [`Self::write_rar4_end_block`] then takes
    /// the short single-volume ENDARC, and [`Self::commit_pending`] renames the
    /// staged file to `{base}.rar`.
    fn demote_rar4_single_volume(&mut self) -> RarResult<()> {
        if !self.write_ctx().output.demote_single_volume
            || !self.is_rar4()
            || self.write_ctx().output.volume_size.is_none()
            || self.write_ctx().output.current_volume != 1
        {
            return Ok(());
        }
        let Some((offset, _)) = self.write_ctx().rar4.main_header else {
            return Ok(());
        };
        // Read the header back (a legacy RAR 1.5/2.x comment is nested inside
        // it, so it can be longer than the fixed 13 bytes).
        let stream = self.stream.as_mut().unwrap();
        let end = stream.stream_position()?;
        stream.seek(SeekFrom::Start(offset))?;
        let mut fixed = [0u8; 13];
        stream.read_exact(&mut fixed)?;
        let head_size = u16::from_le_bytes([fixed[5], fixed[6]]) as usize;
        let mut header = vec![0u8; head_size];
        header[..13].copy_from_slice(&fixed);
        if head_size > 13 {
            stream.read_exact(&mut header[13..])?;
        }
        use crate::format::rar4::{MHD_FIRSTVOLUME, MHD_NEWNUMBERING, MHD_VOLUME};
        let flags = u16::from_le_bytes([header[3], header[4]]);
        let cleared = flags & !(MHD_VOLUME | MHD_FIRSTVOLUME | MHD_NEWNUMBERING);
        if cleared != flags {
            header[3..5].copy_from_slice(&cleared.to_le_bytes());
            // The header CRC still covers only the fixed 13 bytes (a nested
            // comment carries its own CRC), matching `embed_legacy_main_comment`.
            let crc = crate::format::shared::checksum::header_crc16(&header[2..13]);
            header[..2].copy_from_slice(&crc.to_le_bytes());
            stream.seek(SeekFrom::Start(offset))?;
            stream.write_all(&header)?;
        }
        stream.seek(SeekFrom::Start(end))?;
        Ok(())
    }

    /// Legacy equivalent of [`Self::finish_volume`]: append this volume's
    /// NEWSUB recovery record and its end-of-archive block. `next_volume`
    /// marks a volume that continues into a successor (every volume but the
    /// last); it drives the ENDARC's `EHFL_NEXTVOLUME` bit.
    fn finish_volume_rar4(&mut self, next_volume: bool) -> RarResult<()> {
        if self.rar4_recovery_requested() {
            self.write_rar4_recovery_block()?;
        }
        // RAR 1.5/2.x writers end a volume after the last member: neither the
        // 2.90 `a` nor any `-v` set it writes carries an end-of-archive block
        // (`UnRAR 2.90` and the era's readers stop at the last data block).
        if self.write_ctx().solid.rar4_unp_ver < 29 {
            return Ok(());
        }
        self.write_rar4_end_block(next_volume)?;
        // WinRAR pads a non-final legacy volume out to `volume_size` when the
        // content ends within its padding threshold (the same rule the RAR5
        // path applies); the `-rr` reserve is what leaves that slack.
        if self.rar4_recovery_requested() {
            self.pad_volume_tail(next_volume)?;
        }
        Ok(())
    }

    /// Whether a legacy recovery record was requested (`-rr` in any form, or
    /// carried over from the archive being rewritten).
    fn rar4_recovery_requested(&self) -> bool {
        self.recovery_percent.is_some()
            || self.recovery_sectors.is_some_and(|count| count > 0)
            || self.write_ctx().rar4.rr_sectors.is_some()
    }

    /// Build and append the RAR 3.x/4.x NEWSUB recovery block protecting
    /// everything written so far. Reads the prefix back through the staged
    /// file (the write stream is positioned at its end); the sector grid is
    /// anchored at the archive start, so the recovery block itself is the
    /// only thing left outside the protected range. The parity-sector count
    /// comes from the `-rr` percent, or — when appending to an archive that
    /// had a record — from the original record's strength.
    fn write_rar4_recovery_block(&mut self) -> RarResult<()> {
        let path = self.write_file_path().to_path_buf();
        let prefix_len = {
            let stream = self.stream.as_mut().unwrap();
            stream.stream_position()? as usize
        };
        let mut prefix = vec![0u8; prefix_len];
        {
            let mut reader = std::fs::File::open(&path)?;
            std::io::Read::read_exact(&mut reader, &mut prefix)?;
        }
        // An explicit parity-sector count (WinRAR RAR4 `-rr<N>`) is used
        // verbatim; otherwise the record is sized by percent (or, when an
        // existing archive is rewritten, at its original strength).
        let rec_sectors = self
            .rar4_recovery_sectors(prefix_len)
            .ok_or_else(|| RarError::format("no recovery record was requested"))?;
        let block = crate::recovery::legacy_rr::build_legacy_recovery_block(&prefix, rec_sectors)?;
        let stream = self.stream.as_mut().unwrap();
        if self.header_encryption {
            // `-hp`: only the 54-byte NEWSUB header is encrypted (the same
            // rule as FILE members); the tag table and parity sectors follow
            // as plaintext data, so readers advance past the block with the
            // decrypted head_size and the parity stays recoverable.
            let password = self
                .password
                .as_deref()
                .ok_or_else(|| RarError::encrypted("header encryption requires a password"))?;
            let (ciphertext, on_disk) =
                crate::format::rar4::write::encrypt_block_header(&block[..54], password)?;
            stream.write_all(&ciphertext)?;
            stream.write_all(&block[54..])?;
            self.write_ctx_mut().output.bytes_written += on_disk + (block.len() - 54) as u64;
        } else {
            stream.write_all(&block)?;
            self.write_ctx_mut().output.bytes_written += block.len() as u64;
        }
        Ok(())
    }

    /// Legacy (RAR 1.5–4.x) counterpart of [`Self::recovery_volume_reserve`]:
    /// the 54-byte NEWSUB header (header-encrypted under `-hp`), the
    /// two-byte-per-sector tag table and the parity sectors, all sized from
    /// the volume's own prefix.
    fn recovery_volume_reserve_legacy(&self, prefix_len: u64) -> u64 {
        let Some(rec_sectors) = self.rar4_recovery_sectors(prefix_len as usize) else {
            return 0;
        };
        let total_blocks = prefix_len.div_ceil(512);
        self.on_disk_header_len(54) + total_blocks * 2 + u64::from(rec_sectors) * 512
    }

    /// Parity-sector strength for a legacy recovery record over a
    /// `prefix_len`-byte prefix: an explicit `-rr<N>` (or the strength carried
    /// over from the archive being rewritten) verbatim, otherwise the
    /// `-rr<N>%` percent, rounded up to whole 512-byte sectors. `None` when no
    /// record is requested.
    fn rar4_recovery_sectors(&self, prefix_len: usize) -> Option<u32> {
        let carried = self.write_ctx().rar4.rr_sectors;
        if !self.rar4_recovery_requested() {
            return None;
        }
        Some(match self.recovery_sectors.or(carried) {
            // WinRAR never writes more parity sectors than the prefix has
            // sectors: `-rr1000` over a 1072-byte archive stores 3 (and
            // `-rr0` turns the record off, measured on 6.23). The global
            // 0x80000 cap matches the RE'd count function.
            Some(0) => return None,
            Some(rec) => {
                let total_sectors = u32::try_from(prefix_len >> 9).unwrap_or(u32::MAX) + 1;
                rec.min(total_sectors).min(0x8_0000)
            }
            None => crate::recovery::legacy_rr::recovery_sector_count(
                prefix_len,
                self.recovery_percent.unwrap_or(0),
            ),
        })
    }

    /// CRC-32 of the first `len` bytes of the file currently being written —
    /// the volume's protected prefix. Read back through a second handle
    /// (like the recovery record's prefix) and hashed in bounded chunks, so a
    /// large volume is never buffered.
    fn rar4_prefix_crc32(&self, len: u64) -> RarResult<u32> {
        let path = self.write_file_path();
        let mut reader = std::fs::File::open(&path)?;
        let mut hasher = crc32fast::Hasher::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut remaining = len;
        while remaining > 0 {
            let want = remaining.min(buf.len() as u64) as usize;
            std::io::Read::read_exact(&mut reader, &mut buf[..want])?;
            hasher.update(&buf[..want]);
            remaining -= want as u64;
        }
        Ok(hasher.finalize())
    }

    /// Whether `-vn` (`old_numbering`) is in effect for this writer. Only the
    /// RAR 1.5–4.x family has two naming schemes — RAR13 always uses the old
    /// names (selected per call site, not this flag) and RAR5 only has the
    /// zero-padded ones — so the flag is ignored everywhere else. The RAR5
    /// commit path shares the RAR4 staged/final naming helpers, so an
    /// ungated flag would look for the wrong staged files and fail the
    /// install.
    fn old_volume_numbering(&self) -> bool {
        self.is_rar4() && self.write_ctx().output.old_numbering
    }

    /// Staged path of volume `n` (1-based) of a RAR4 set under the naming
    /// policy: `{base}.partN.rar` for the default new numbering,
    /// `{base}.rar`/`{base}.rNN` for `-vn` (old numbering). The staged names
    /// must match the final family so the recovery-volume builder recognises
    /// them (`identify` keys off the name shape).
    fn rar4_staged_volume_path(&self, parent: &Path, tmp_base: &str, n: usize) -> PathBuf {
        if self.old_volume_numbering() {
            volume_path_rar4(parent, tmp_base, n)
        } else {
            volume_path(parent, tmp_base, n)
        }
    }

    /// Final path of volume `n` (1-based) of a RAR4 set under the naming
    /// policy, with the part number zero-padded to `width` digits for the
    /// new numbering (matching WinRAR's `part01..part15`).
    fn rar4_final_volume_path(&self, parent: &Path, base: &str, n: usize, width: usize) -> PathBuf {
        if self.old_volume_numbering() {
            volume_path_rar4(parent, base, n)
        } else {
            volume_path_padded(parent, base, n, width)
        }
    }

    /// Append this volume's ENDARC_HEAD. A multi-volume set uses WinRAR's
    /// 20-byte form carrying the protected prefix's CRC-32 and the zero-based
    /// volume index; a single-volume archive — including a `-v` set that was
    /// demoted to one volume — keeps the short 7-byte form.
    fn write_rar4_end_block(&mut self, next_volume: bool) -> RarResult<()> {
        let single_volume = self.write_ctx().output.volume_size.is_none()
            || (self.write_ctx().output.current_volume == 1 && !next_volume);
        let buf: Vec<u8> = if single_volume {
            crate::format::rar4::write::build_endarc_single().to_vec()
        } else {
            let prefix_crc = {
                let stream = self.stream.as_mut().unwrap();
                let prefix_len = stream.stream_position()?;
                self.rar4_prefix_crc32(prefix_len)?
            };
            let index = self.write_ctx().output.current_volume.saturating_sub(1) as u16;
            crate::format::rar4::write::build_endarc(next_volume, prefix_crc, index).to_vec()
        };
        let stream = self.stream.as_mut().unwrap();
        if self.header_encryption {
            // `-hp`: the end-of-archive block is header-encrypted like every
            // other block after the main header.
            let password = self
                .password
                .as_deref()
                .ok_or_else(|| RarError::encrypted("header encryption requires a password"))?;
            let (ciphertext, on_disk) =
                crate::format::rar4::write::encrypt_block_header(&buf, password)?;
            stream.write_all(&ciphertext)?;
            self.write_ctx_mut().output.bytes_written += on_disk;
        } else {
            stream.write_all(&buf)?;
            self.write_ctx_mut().output.bytes_written += buf.len() as u64;
        }
        Ok(())
    }

    /// Switch to the next volume's size from a WinRAR `-v` schedule.
    pub(super) fn advance_volume_size(&mut self) {
        let ctx = self.write_ctx_mut();
        if let Some(size) = ctx
            .output
            .volume_sizes
            .get(ctx.output.current_volume.saturating_sub(1))
            .copied()
        {
            ctx.output.volume_size = Some(size);
        }
    }

    pub(super) fn start_next_volume_rar4(&mut self) -> RarResult<()> {
        if self.write_ctx().output.current_volume >= crate::fs::volume::LEGACY_VOLUME_MAX {
            return Err(RarError::invalid_option(format!(
                "volume set exceeds the {}-volume legacy `.rNN` naming limit",
                crate::fs::volume::LEGACY_VOLUME_MAX
            )));
        }
        self.finish_volume_rar4(true)?;
        self.stream = None;
        self.write_ctx_mut().output.current_volume += 1;
        self.advance_volume_size();
        let number = self.write_ctx().output.current_volume as u64 + 1;
        self.notify_volume_start(number)?;
        let (parent, tmp_base, final_base) = match &self.write_ctx().output.pending {
            Some(PendingCommit::Volumes {
                parent,
                tmp_base,
                final_base,
            }) => (parent.clone(), tmp_base.clone(), final_base.clone()),
            _ => {
                return Err(RarError::format(
                    "internal error: volume created without a staged volume set",
                ));
            }
        };
        let index = self.write_ctx().output.current_volume;
        let tmp_vol = self.rar4_staged_volume_path(&parent, &tmp_base, index);
        let final_vol = self.rar4_final_volume_path(&parent, &final_base, index, 1);
        self.volume_paths.push(final_vol);
        let f = read_write_create(&tmp_vol)?;
        self.stream = Some(Box::new(f));
        self.write_rar4_signature()?;
        self.write_rar4_main_header()?;
        self.write_ctx_mut().output.bytes_written =
            self.stream.as_mut().unwrap().stream_position()?;
        Ok(())
    }
}

/// Extra area of the RAR5 recovery-record ("RR") service header: one
/// service-data record (type `0x07`) carrying the requested percent as a
/// single byte.
fn recovery_record_subdata(percent: u8) -> Vec<u8> {
    let mut extra = Vec::new();
    extra.extend(vint::encode(2u64)); // record size: type vint + 1 data byte
    extra.extend(vint::encode(0x07u64)); // service data record type
    extra.push(percent);
    extra
}

/// Map the staged `.rev` files returned by the recovery-volume builder (named
/// after the staged volume base) to the canonical final names of the set.
///
/// The names are rebuilt from the generated files themselves: RAR5 uses the
/// zero-padded `<base>.partNN.rev` scheme (matching the data volumes),
/// while legacy (RAR 1.5–4.x) sets keep the rev3 name shape — including the
/// counts it embeds — for the final base.
fn recovery_install_paths(
    parent: &Path,
    final_base: &str,
    revs: &[PathBuf],
    part_width: usize,
) -> RarResult<Vec<(PathBuf, PathBuf)>> {
    if revs.is_empty() {
        return Ok(Vec::new());
    }
    let names =
        crate::recovery::rev3::canonical_recovery_names(final_base, revs, Some(part_width))?;
    Ok(revs
        .iter()
        .zip(names)
        .map(|(staged, name)| (staged.clone(), parent.join(name)))
        .collect())
}

// ── Write options: the one seam the format families are validated through ──

/// The subset of write options a format family validates.
///
/// Both write surfaces build this: the typed facade
/// ([`WriterOptions`](super::WriterOptions)) and the plain
/// [`CreateOptions`](crate::options::CreateOptions). Keeping the mapping in one
/// place is what stops the two surfaces from drifting, and it keeps the
/// format-specific rules (`format::{rar4,rar13}::create`) off the facades.
pub(super) struct WriteOptionFlags {
    quick_open: bool,
    blake2: bool,
    recovery_percent: Option<u8>,
    recovery_sectors: Option<u32>,
    recovery_volumes_percent: Option<u8>,
    recovery_volume_count: Option<u32>,
    save_owner: bool,
    save_streams: bool,
    has_dictionary: bool,
    /// RAR4 `-md` window bits (0..=6), if requested.
    rar4_dict_bits: Option<u8>,
    encrypt_headers: bool,
}

impl WriteOptionFlags {
    /// From the typed facade options.
    pub(super) fn from_writer(options: &super::writer::WriterOptions) -> Self {
        Self {
            quick_open: options.quick_open || options.quick_open_auto,
            blake2: options.blake2,
            recovery_percent: options.recovery_percent,
            recovery_sectors: options.recovery_sectors.filter(|count| *count > 0),
            recovery_volumes_percent: options.recovery_volumes_percent,
            recovery_volume_count: options.recovery_volume_count,
            save_owner: options.save_owner,
            save_streams: options.save_streams,
            has_dictionary: options.dictionary_size.is_some(),
            rar4_dict_bits: options.rar4_dict_bits,
            encrypt_headers: options.encrypt_headers,
        }
    }

    /// From the plain options struct.
    pub(super) fn from_create(options: &crate::options::CreateOptions) -> Self {
        Self {
            quick_open: options.quick_open || options.quick_open_auto,
            blake2: options.blake2,
            // `new_with_options` already dropped a zero percent ("no record",
            // like WinRAR's `-rr0%`), so both write surfaces arrive here with
            // `Some(1..=100)` or `None`.
            recovery_percent: options.recovery_percent,
            recovery_sectors: options.recovery_sectors.filter(|count| *count > 0),
            recovery_volumes_percent: options.recovery_volumes_percent,
            recovery_volume_count: options.recovery_volume_count,
            save_owner: options.save_owner,
            save_streams: options.save_streams,
            // The legacy pipeline picks its own per-member window, so either
            // dictionary field would be silently ignored — reject both.
            has_dictionary: options.dict_size_log.is_some() || options.dict_size_bytes.is_some(),
            rar4_dict_bits: options.rar4_dict_bits,
            encrypt_headers: options.encrypt_headers,
        }
    }
}

/// Family-specific policy for the option set `flags` describes. The rules
/// belong to the family that cannot express them, so this layer carries no
/// duplicated rule set — it only routes.
pub(super) fn validate_write_options(
    version: crate::version::ArchiveVersion,
    flags: &WriteOptionFlags,
) -> RarResult<()> {
    // The RAR4 dictionary window is a fixed-width `-ma4` field; reject it for
    // every other family instead of silently ignoring it.
    if flags.rar4_dict_bits.is_some() && (!version.is_legacy() || version.is_rar13()) {
        return Err(RarError::invalid_option(
            "RAR4 dictionary bits are only supported for -ma4 archives",
        ));
    }
    if version.is_legacy() {
        crate::format::rar4::create::validate_rar4_only(
            crate::format::rar4::create::Rar4WriteOptions {
                quick_open: flags.quick_open,
                blake2: flags.blake2,
                save_owner: flags.save_owner,
                save_streams: flags.save_streams,
                has_dictionary: flags.has_dictionary,
                rar4_dict_bits: flags.rar4_dict_bits,
            },
        )?;
    }
    if version.is_rar13() {
        crate::format::rar13::create::validate_rar13_only(
            crate::format::rar13::create::Rar13WriteOptions {
                quick_open: flags.quick_open,
                blake2: flags.blake2,
                recovery_percent: flags.recovery_percent,
                recovery_sectors: flags.recovery_sectors.filter(|count| *count > 0),
                recovery_volumes_percent: flags.recovery_volumes_percent,
                recovery_volume_count: flags.recovery_volume_count,
                save_owner: flags.save_owner,
                save_streams: flags.save_streams,
                has_dictionary: flags.has_dictionary,
                encrypt_headers: flags.encrypt_headers,
            },
        )?;
    }
    // Parity sectors are the legacy RAR4 record's native unit; a RAR5 record is
    // sized by percent, so an exact count would otherwise be dropped silently.
    if flags.recovery_sectors.is_some_and(|count| count > 0)
        && !version.is_legacy()
        && !version.is_rar13()
    {
        return Err(RarError::invalid_option(
            "an exact recovery-sector count is a legacy RAR4 option; a RAR5 recovery record is sized by percent",
        ));
    }
    Ok(())
}

/// RAR5 dictionary fields for the requested size. Dictionary mapping is owned
/// by the RAR5 format module; legacy versions take no dictionary.
pub(super) fn rar5_dictionary_fields(
    v70: bool,
    size: Option<crate::options::DictionarySize>,
) -> (Option<u8>, Option<u64>) {
    crate::format::rar5::create::dictionary_fields(v70, size)
}
