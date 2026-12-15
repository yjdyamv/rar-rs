//! Inherent methods the [`Engine`](crate::engine::Engine) impl forwards to.
//!
//! `archive/ctx.rs` wires the family-facing [`Engine`](crate::engine::Engine)
//! trait to [`RarArchive`]. Seven of its methods are thin forwards to an
//! inherent method (`handle_archive_encrypt_header`, `on_disk_header_len`,
//! `write_block_header`, `start_next_volume`, `start_next_volume_rar13`,
//! `effective_threads`, `reset_catalog_token`), and the engine's own code
//! calls a handful more (`is_rar15_to40`/`is_rar13`/`is_rar13_to40`,
//! `check_cancel`, `ensure_write_ctx`, `report_rewrite_progress`). Those live here, next to each
//! other, instead of being scattered between `mod.rs` (struct, lifecycle,
//! constructors) and `create.rs` (write finalization).
//!
//! Nothing else moved: the constructors, the open/append/lock lifecycle and
//! [`Drop`](super::RarArchive) stay in `mod.rs`, and the write finalization
//! (quick-open / recovery records / end block, volume staging) stays in
//! `create.rs`.

use std::io::Write;

use crate::crypto;
use crate::crypto::ENCR_IV_SIZE;
use crate::detect::ArchiveFamily;
use crate::engine::WriteState;
use crate::error::{RarError, RarResult};
use crate::fs::atomic::read_write_create;
use crate::fs::volume::{volume_path, volume_path_rar4};

use super::{PendingCommit, RarArchive, cancel_requested};

impl RarArchive {
    /// Whether the container is the legacy RAR 1.5–4.x family.
    pub(crate) fn is_rar15_to40(&self) -> bool {
        self.family == ArchiveFamily::Rar15To40
    }

    /// Whether the container is the RAR 1.3/1.4 family.
    pub(crate) fn is_rar13(&self) -> bool {
        self.family == ArchiveFamily::Rar13To14
    }

    /// Whether the container is any legacy family (RAR 1.3–4.x).
    pub(crate) fn is_rar13_to40(&self) -> bool {
        self.is_rar15_to40() || self.is_rar13()
    }

    /// Whether the container is the modern RAR5/RAR7 family (`Rar50Plus`).
    pub(crate) fn is_rar50_plus(&self) -> bool {
        self.family == ArchiveFamily::Rar5Plus
    }

    /// Verify the password against a parsed archive-encryption (header
    /// encryption) record and enable header encryption on this archive.
    /// Shared by every path that encounters the leading `BLOCK_TYPE_ENCRYPT_HEADER`.
    pub(crate) fn handle_archive_encrypt_header(
        &mut self,
        params: crypto::EncryptionParams,
    ) -> RarResult<()> {
        let password = self.password.as_ref().ok_or_else(|| {
            RarError::encrypted("archive has encrypted headers; provide a password")
        })?;
        // Every header below this one is decrypted with keys derived from this
        // record, so the strength ceiling has to be enforced here: `2^24`
        // chained HMAC-SHA256 passes are several seconds of CPU per attempt,
        // and this record is plaintext even in an otherwise opaque archive.
        let cap = self.read_ctx().extract_options.limits.max_kdf_strength;
        if params.strength > cap {
            return Err(RarError::limit_exceeded(
                u64::from(cap),
                format!(
                    "archive header key derivation strength {} exceeds the extraction cap",
                    params.strength
                ),
            ));
        }
        let keys = params
            .derive_and_verify(password)?
            .ok_or(RarError::WrongPassword)?;
        self.archive_encr = Some(params);
        self.archive_keys = Some(keys);
        self.header_encryption = true;
        Ok(())
    }

    /// On-disk size of a block header: header encryption wraps every header
    /// in `[16-byte IV][PKCS7-padded ciphertext]`.
    pub(crate) fn on_disk_header_len(&self, plain_len: u64) -> u64 {
        if self.header_encryption {
            16 + ((plain_len + 15) & !15)
        } else {
            plain_len
        }
    }

    /// Write a block header, wrapping it in `[16-byte IV][AES-256-CBC
    /// encrypted header]` when header encryption is enabled.
    pub(crate) fn write_block_header(&mut self, header_bytes: &[u8]) -> RarResult<()> {
        if self.archive_encr.is_some() {
            let key = self.archive_header_key()?;
            let mut iv = [0u8; ENCR_IV_SIZE];
            rand::fill(&mut iv);
            let ciphertext = crypto::encrypt_data(header_bytes, &key, &iv);
            let stream = self.stream.as_mut().unwrap();
            stream.write_all(&iv)?;
            stream.write_all(&ciphertext)?;
        } else {
            self.stream.as_mut().unwrap().write_all(header_bytes)?;
        }
        Ok(())
    }

    pub(crate) fn start_next_volume(&mut self) -> RarResult<()> {
        if self.is_rar15_to40() {
            return self.start_next_volume_rar4();
        }
        // WinRAR `-sv`: always reset the solid statistics at the start of a
        // new volume so each volume is an independent solid group.
        if self.write_ctx().solid.mode
            && self.write_ctx().solid.reset == crate::options::SolidReset::PerVolume
        {
            self.write_ctx_mut().solid.encoder_state = None;
            self.write_ctx_mut().solid.last_ext = None;
        }
        // Finish this volume's trailing records before closing it: with `-rr`
        // that writes the volume's own inline recovery record, which protects
        // everything written so far (its patched main header included).
        self.finish_volume(true)?;
        // Each volume carries its own quick-open catalog, and every entry's
        // distance is measured back from *that* volume's record, so the
        // catalog restarts empty here (WinRAR's `-qo` + `-v` layout). The
        // automatic rule restarts too: a volume earns its record on its own
        // data, not on the previous volume's.
        self.write_ctx_mut().locator.quick_open_entries.clear();
        self.write_ctx_mut().locator.quick_open_hit = false;
        self.write_ctx_mut().locator.volume_data_run = 0;
        self.stream = None;
        self.write_ctx_mut().output.current_volume += 1;
        self.advance_volume_size();
        let number = self.write_ctx().output.current_volume as u64;
        self.notify_volume_start(number)?;
        let (parent, tmp_base, final_base) = self.staged_volume_set()?;
        // The volume is staged under the temporary base and moved over its
        // final name on close.
        let tmp_vol = volume_path(&parent, &tmp_base, self.write_ctx().output.current_volume);
        let final_vol = volume_path(&parent, &final_base, self.write_ctx().output.current_volume);
        self.volume_paths.push(final_vol);
        let f = read_write_create(&tmp_vol)?;
        self.stream = Some(Box::new(f));
        self.write_signature()?;
        // Header-encrypted multi-volume sets repeat the plaintext encryption
        // header on every volume (WinRAR convention); the archive params are
        // generated once and shared across volumes.
        self.write_archive_encryption_header_if_needed()?;
        // Volume number: part2 → 1, part3 → 2, etc.
        let vol_num = (self.write_ctx().output.current_volume - 1) as u64;
        self.write_archive_header_vol(Some(vol_num))?;
        self.write_ctx_mut().output.bytes_written =
            self.stream.as_mut().unwrap().stream_position()?;
        Ok(())
    }

    /// Roll a RAR 1.3/1.4 volume set: every volume starts with the signature
    /// and a plaintext main header carrying `MHD_VOLUME` (only the first
    /// volume holds the archive comment extension).
    pub(crate) fn start_next_volume_rar13(&mut self) -> RarResult<()> {
        if self.write_ctx().output.current_volume >= crate::fs::volume::LEGACY_VOLUME_MAX {
            return Err(RarError::invalid_option(format!(
                "volume set exceeds the {}-volume legacy `.rNN` naming limit",
                crate::fs::volume::LEGACY_VOLUME_MAX
            )));
        }
        self.stream = None;
        self.write_ctx_mut().output.current_volume += 1;
        self.advance_volume_size();
        let number = self.write_ctx().output.current_volume as u64;
        self.notify_volume_start(number)?;
        let (parent, tmp_base, final_base) = self.staged_volume_set()?;
        let tmp_vol = volume_path(&parent, &tmp_base, self.write_ctx().output.current_volume);
        let final_vol =
            volume_path_rar4(&parent, &final_base, self.write_ctx().output.current_volume);
        self.volume_paths.push(final_vol);
        let f = read_write_create(&tmp_vol)?;
        self.stream = Some(Box::new(f));
        let header = crate::format::rar13::write::build_main_header(
            self.write_ctx().solid.mode,
            None,
            true,
        )?;
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(&header)?;
        self.write_ctx_mut().output.bytes_written = header.len() as u64;
        Ok(())
    }

    /// The staged volume set this archive is being written into, as
    /// `(parent, tmp_base, final_base)`: each volume lands under the temporary
    /// base and is moved onto its final name at close.
    ///
    /// Only a multivolume write stages one — `open_write` or
    /// `rewrite_multivolume` does it before the first volume is opened — so a
    /// missing set means the caller rolled a volume in single-volume mode.
    pub(crate) fn staged_volume_set(&self) -> RarResult<(std::path::PathBuf, String, String)> {
        match &self.write_ctx().output.pending {
            Some(PendingCommit::Volumes {
                parent,
                tmp_base,
                final_base,
            }) => Ok((parent.clone(), tmp_base.clone(), final_base.clone())),
            _ => Err(RarError::format(
                "internal error: volume created without a staged volume set",
            )),
        }
    }

    /// Effective compression worker count for this archive: the per-archive
    /// override when set, otherwise the process-global default.
    pub(crate) fn effective_threads(&self) -> usize {
        crate::parallel::effective_threads(self.write_ctx().compression.threads)
    }

    /// Check the cancellation flag; returns [`crate::RarError::Cancelled`]
    /// when the caller requested an abort.
    pub(crate) fn check_cancel(&self) -> RarResult<()> {
        if cancel_requested(self.cancel.as_deref()) {
            return Err(RarError::Cancelled);
        }
        Ok(())
    }

    /// Mint a fresh catalog identity. Called after every catalog rebuild so
    /// IDs minted from the previous catalog are rejected as stale.
    pub(crate) fn reset_catalog_token(&mut self) -> RarResult<()> {
        self.read_ctx_mut().catalog_token = super::entries::allocate_catalog_token()?;
        Ok(())
    }

    /// Ensure the write-side state exists. Read-mode mutation operations
    /// (`delete`, `rename`, `set_comment`, `add_recovery_record`) rewrite
    /// the archive and so need a write context even though the archive was
    /// opened for reading.
    pub(super) fn ensure_write_ctx(&mut self) {
        self.write.get_or_insert_with(WriteState::default);
    }

    /// Report rewrite progress `(processed_input_bytes, total_bytes)` for an
    /// in-place edit transaction. Unlike the per-member [`WriteServices`
    /// report_progress](crate::engine::WriteServices::report_progress) hook,
    /// transaction progress is not tied to a catalog member or the
    /// per-member display callback, so it goes straight to the aggregate
    /// tracker.
    pub(crate) fn report_rewrite_progress(&mut self, processed: u64, total: u64) {
        if let Some(progress) = self.progress.clone() {
            let member = self.progress_member;
            progress
                .lock()
                .expect("progress lock")
                .report(member, processed, total);
        }
    }
}
