//! Read-only archive info and health projections for the private `RarArchive` session.

use super::*;
use crate::recovery::volumes::{RecoveryScan, rar4, rar5};

impl RarArchive {
    /// The writer version that reproduces this archive's container when its
    /// members are re-emitted ("plain `a` never changes the format").
    ///
    /// The member `unp_ver` alone is not enough: RAR 3.0+ containers store
    /// STORE members as `unp_ver 20`, while a genuine RAR 2.0 archive has no
    /// `ENDARC_HEAD` block. The end block (or a member already at 29+) marks
    /// the modern container; anything else is the oldest member's era.
    pub(crate) fn container_version(&self) -> crate::version::ArchiveVersion {
        use crate::version::ArchiveVersion;
        if self.is_rar13() {
            return ArchiveVersion::V14;
        }
        if !self.is_rar15_to40() {
            return if self
                .entries
                .iter()
                .any(|entry| entry.header.comp_version == 1)
            {
                ArchiveVersion::V70
            } else {
                ArchiveVersion::V50
            };
        }
        let endarc = self
            .session
            .read()
            .is_some_and(|read| read.legacy.saw_endarc);
        let newest = self
            .entries
            .iter()
            .map(|entry| entry.header.unp_ver)
            .max()
            .unwrap_or(0);
        if endarc || newest >= 29 {
            return if newest >= 36 {
                ArchiveVersion::V36
            } else {
                ArchiveVersion::V29
            };
        }
        ArchiveVersion::from_unp_ver(newest).unwrap_or(ArchiveVersion::V20)
    }

    /// STORE in an ENDARC container can declare v20. Select the writable
    /// codec from the container, including on a repack with no compressed files.
    pub(crate) fn legacy_write_codec(&self) -> crate::version::LegacyCodec {
        use crate::version::{ArchiveVersion, LegacyCodec};
        debug_assert!(self.is_rar15_to40());
        match self.container_version() {
            ArchiveVersion::V15 => LegacyCodec::Rar15,
            ArchiveVersion::V20 | ArchiveVersion::V26 => LegacyCodec::Rar20,
            _ => LegacyCodec::Rar29,
        }
    }

    /// Whether any catalogued member came from a header whose checksum failed.
    pub(crate) fn any_member_damaged(&self) -> bool {
        self.entries.iter().any(EntryMetadata::damaged)
    }

    /// Build the public scan snapshot once for every facade; reading it never
    /// touches the filesystem.
    pub(crate) fn info(&self) -> ArchiveInfo {
        let ctx = self.read_ctx();
        ArchiveInfo {
            family: self.family,
            version: self.container_version(),
            solid: self.archive_solid || self.entries.iter().any(|entry| entry.header.comp_solid),
            volume_set: ctx.volume_set,
            new_numbering: ctx.legacy.new_numbering,
            headers_encrypted: self.headers_encrypted(),
            quick_open: ctx.quick_open_present,
            health: ArchiveHealth {
                salvage_damaged: ctx.salvage_damaged,
                catalog_truncated: ctx.catalog_truncated,
                main_header_damaged: ctx.main_header_damaged,
                end_header_damaged: ctx.end_header_damaged,
                trailing_header_damaged: ctx.trailing_header_damaged,
                any_member_damaged: self.any_member_damaged(),
                truncated_service: ctx.truncated_service.clone(),
            },
        }
    }

    pub(crate) fn volume_ownership_report(&self) -> VolumeOwnershipReport {
        let count = self.read_ctx().confirmed_volumes;
        let mut data_len = count.max(1).min(self.volume_paths.len());
        // A requested suffix can have an unrelated, independently readable
        // prefix. Never attribute that prefix to an unconfirmed suffix.
        if self.volume_paths[data_len..].contains(&self.path)
            || (self.is_rar13() && crate::engine::mixed_legacy_names(&self.volume_paths))
        {
            data_len = 0;
        }
        let (data, unconfirmed_data) = self.volume_paths.split_at(data_len);
        let mut confirmed = data.to_vec();
        let mut scan = RecoveryScan::default();
        let recovery_check_attempted = count != 0 && !data.is_empty() && !self.is_rar13();
        if recovery_check_attempted {
            let recovery = if self.is_rar15_to40() {
                rar4::matching_recovery_volumes(
                    data,
                    self.cancel
                        .as_ref()
                        .map(crate::hooks::CancelToken::as_atomic),
                    &mut scan,
                )
            } else {
                rar5::matching_recovery_volumes(data, || self.check_cancel(), &mut scan)
            };
            // Only publish rows once the family check succeeds. On failure all
            // observed candidates stay unconfirmed, even if some rows passed.
            match recovery {
                Ok(paths) => {
                    for path in paths {
                        scan.candidates.remove(&path);
                        confirmed.push(path);
                    }
                }
                Err(error) => scan.diagnostics.push(error),
            }
        }
        VolumeOwnershipReport {
            confirmed,
            data_len,
            unconfirmed_data: unconfirmed_data
                .iter()
                .chain(&self.read_ctx().ignored_volumes)
                .cloned()
                .collect(),
            unconfirmed_recovery: scan.candidates.into_iter().collect(),
            recovery_check_attempted,
            diagnostics: scan.diagnostics,
        }
    }

    /// Original archive name and creation time saved by `-ams`, if the
    /// archive carries the main-header metadata record.
    ///
    /// Header-encrypted archives are read with the password already set on
    /// this handle (the main header sits behind the encryption block). RAR
    /// 1.3–4 archives have no such record and return `Ok(None)`.
    pub fn archive_origin(&mut self) -> RarResult<Option<super::ArchiveOrigin>> {
        if self.is_rar13_to40() {
            return Ok(None);
        }
        let mut reader =
            File::open(&self.path).map_err(|e| RarError::io_context_with("open", &self.path, e))?;
        let main = crate::format::rar5::read::open::read_main_header(self, &mut reader)?;
        let Some((secs, ns)) = main.parsed.original_time else {
            return Ok(None);
        };
        let name = main.parsed.original_name.unwrap_or_default();
        let Some(time) = crate::format::dispatch::entry_view::signed_unix_time(secs, ns) else {
            return Ok(None);
        };
        Ok((!name.is_empty()).then_some(super::ArchiveOrigin { name, time }))
    }

    /// Inline recovery-record strength of the opened archive, for the
    /// recreate paths that rebuild an archive from scratch (`rar a` replacing
    /// its last member). The scan reads block headers only.
    pub(crate) fn inline_recovery_record(&mut self) -> RarResult<Option<RecoveryRecord>> {
        if self.is_rar13() {
            return Ok(None);
        }
        if self.is_rar15_to40() {
            let password = self.password.as_deref().filter(|pw| !pw.is_empty());
            let scan = crate::recovery::legacy_rr::scan_protect_file(
                &self.path,
                password.map(str::as_bytes),
            )?;
            return Ok(scan
                .protect
                .map(|protect| RecoveryRecord::Sectors(protect.rec_sectors)));
        }
        let mut reader =
            File::open(&self.path).map_err(|e| RarError::io_context_with("open", &self.path, e))?;
        let file_len = reader
            .metadata()
            .map_err(|e| RarError::io_context_with("read metadata", &self.path, e))?
            .len();
        crate::format::rar5::read::open::read_main_header(self, &mut reader)?;
        let mut blocks = BlockCursor::new(
            file_len,
            crate::format::rar5::read::verify::archive_block_key(self)?,
        );
        while let Some(meta) = blocks.next(&mut reader)? {
            if meta.block_type == BLOCK_TYPE_SERVICE_HEADER {
                let name = parse_service_block_name(&meta.raw.header_data)?;
                if name.as_deref() == Some("RR") {
                    return Ok(parse_service_recovery_percent(&meta.raw.header_data)
                        .map(RecoveryRecord::Percent));
                }
            }
            if meta.block_type == BLOCK_TYPE_END_ARCHIVE {
                break;
            }
        }
        Ok(None)
    }
}
