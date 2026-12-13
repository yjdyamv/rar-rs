//! Legacy container write paths: RAR 1.3/1.4 (`RE~^`) and RAR 1.5–4.x
//! (`.rar`/`.rNN`). Split out of `create.rs` so the RAR5 lifecycle and the
//! legacy formats stay readable on their own; the entry points
//! (`open_write_rar13`, `open_write_rar4`, ...) are still dispatched from the
//! parent module, hence the `pub(crate)` visibility.

use super::*;

impl RarArchive {
    // ── RAR4 write path ──────────────────────────────────────────────────

    // ── RAR 1.3/1.4 write path ───────────────────────────────────────────

    /// Stage a RAR 1.3/1.4 archive: the signature is written immediately,
    /// the main header is deferred until the archive comment is known (first
    /// member or close). Multi-volume sets stage under a temporary base and
    /// are installed as the legacy `.rar`/`.rNN` names on close.
    pub(crate) fn open_write_rar13(&mut self) -> RarResult<()> {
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

    pub(crate) fn finish_writing_rar13(&mut self) -> RarResult<()> {
        if self.stream.is_some() && (self.mode == Mode::Write || self.mode == Mode::Append) {
            self.emit_rar13_main_header()?;
            self.mode = Mode::Read; // prevent double-write
        }
        Ok(())
    }

    pub(crate) fn open_write_rar4(&mut self) -> RarResult<()> {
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

    pub(crate) fn write_rar4_signature(&mut self) -> RarResult<()> {
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(crate::detect::RAR4_SIGNATURE)?;
        Ok(())
    }

    pub(crate) fn write_rar4_main_header(&mut self) -> RarResult<()> {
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

    pub(crate) fn finish_writing_rar4(&mut self) -> RarResult<()> {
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
    pub(crate) fn demote_rar4_single_volume(&mut self) -> RarResult<()> {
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
    pub(crate) fn finish_volume_rar4(&mut self, next_volume: bool) -> RarResult<()> {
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
    pub(crate) fn rar4_recovery_requested(&self) -> bool {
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
    pub(crate) fn write_rar4_recovery_block(&mut self) -> RarResult<()> {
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
    pub(crate) fn recovery_volume_reserve_legacy(&self, prefix_len: u64) -> u64 {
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
    pub(crate) fn rar4_recovery_sectors(&self, prefix_len: usize) -> Option<u32> {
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
    pub(crate) fn rar4_prefix_crc32(&self, len: u64) -> RarResult<u32> {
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
    pub(crate) fn old_volume_numbering(&self) -> bool {
        self.is_rar4() && self.write_ctx().output.old_numbering
    }

    /// Staged path of volume `n` (1-based) of a RAR4 set under the naming
    /// policy: `{base}.partN.rar` for the default new numbering,
    /// `{base}.rar`/`{base}.rNN` for `-vn` (old numbering). The staged names
    /// must match the final family so the recovery-volume builder recognises
    /// them (`identify` keys off the name shape).
    pub(crate) fn rar4_staged_volume_path(
        &self,
        parent: &Path,
        tmp_base: &str,
        n: usize,
    ) -> PathBuf {
        if self.old_volume_numbering() {
            volume_path_rar4(parent, tmp_base, n)
        } else {
            volume_path(parent, tmp_base, n)
        }
    }

    /// Final path of volume `n` (1-based) of a RAR4 set under the naming
    /// policy, with the part number zero-padded to `width` digits for the
    /// new numbering (matching WinRAR's `part01..part15`).
    pub(crate) fn rar4_final_volume_path(
        &self,
        parent: &Path,
        base: &str,
        n: usize,
        width: usize,
    ) -> PathBuf {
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
    pub(crate) fn write_rar4_end_block(&mut self, next_volume: bool) -> RarResult<()> {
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
    pub(crate) fn advance_volume_size(&mut self) {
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

    pub(crate) fn start_next_volume_rar4(&mut self) -> RarResult<()> {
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
        let number = self.write_ctx().output.current_volume as u64;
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
