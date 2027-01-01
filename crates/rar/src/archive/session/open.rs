//! Archive open/append entry points and accessors for the private `RarArchive` session.

use super::*;

impl RarArchive {
    /// Open an existing RAR archive for reading.
    pub fn open(path: impl AsRef<Path>) -> RarResult<Self> {
        let path = path.as_ref();
        let mut archive = Self::new_session(path.to_path_buf(), Session::reader(), None);
        crate::format::dispatch::read::open::open_read(&mut archive)
            .map_err(|error| with_io_path("open", path, error))?;
        Ok(archive)
    }

    /// Open an existing RAR archive with a password for encrypted content.
    pub fn open_with_password(path: impl AsRef<Path>, password: &str) -> RarResult<Self> {
        let path = path.as_ref();
        let mut archive = Self::new_session(
            path.to_path_buf(),
            Session::reader(),
            Some(Password::from(password)),
        );
        crate::format::dispatch::read::open::open_read(&mut archive)
            .map_err(|error| with_io_path("open", path, error))?;
        Ok(archive)
    }

    /// Open for reading with a key-derivation strength ceiling that is in
    /// place *before* the first header is decrypted.
    ///
    /// A header-encrypted archive carries its archive-encryption record in the
    /// clear, and that record's strength field drives `2^strength` chained
    /// HMAC-SHA256 passes the moment the scan reaches it. `ExtractOptions` is
    /// only consulted when a member payload is read, so the ceiling has to be
    /// installed on the archive shell first — this is the single opener the
    /// [`ArchiveReader`] facade uses.
    pub(crate) fn open_capped(
        path: impl AsRef<Path>,
        password: Option<&str>,
        strategy: crate::archive::facade::open_options::ScanStrategy,
        max_kdf_strength: u8,
        cancel: Option<crate::options::CancelToken>,
    ) -> RarResult<Self> {
        let path = path.as_ref();
        let mut archive = Self::new_session(
            path.to_path_buf(),
            Session::reader(),
            password.map(Password::from),
        );
        archive.cancel = cancel;
        archive.read_ctx_mut().read_limits.max_kdf_strength = max_kdf_strength;
        let opened = match strategy {
            crate::archive::facade::open_options::ScanStrategy::Full => {
                crate::format::dispatch::read::open::open_read(&mut archive)
            }
            crate::archive::facade::open_options::ScanStrategy::PreferQuickOpen => {
                crate::format::dispatch::read::open::open_read_quick(&mut archive)
            }
            crate::archive::facade::open_options::ScanStrategy::QuickOpenComplete => {
                crate::format::dispatch::read::open::open_read_complete(&mut archive)
            }
        };
        opened.map_err(|error| with_io_path("open", path, error))?;
        Ok(archive)
    }

    /// Open a damaged archive for reading, tolerating corrupt block headers:
    /// the RAR5/RAR4 scans resync past them and the catalog keeps the members
    /// that still parse; RAR 1.3/1.4 instead only publishes split fragments at
    /// a missing-volume boundary (see `open_read_salvage`). Used by `rar r`'s
    /// reconstruct fallback and the CLI's listing/print fallback.
    pub(crate) fn open_salvage(path: impl AsRef<Path>, password: Option<&str>) -> RarResult<Self> {
        Self::open_salvage_with(path, password, crate::MAX_KDF_STRENGTH, None)
    }

    /// [`Self::open_salvage`] with the header-key derivation ceiling installed
    /// before the scan, like [`Self::open_capped`].
    pub(crate) fn open_salvage_with(
        path: impl AsRef<Path>,
        password: Option<&str>,
        max_kdf_strength: u8,
        cancel: Option<crate::options::CancelToken>,
    ) -> RarResult<Self> {
        let path = path.as_ref();
        let mut archive = Self::new_session(
            path.to_path_buf(),
            Session::reader(),
            password.map(Password::from),
        );
        archive.cancel = cancel;
        archive.read_ctx_mut().read_limits.max_kdf_strength = max_kdf_strength;
        crate::format::dispatch::read::open::open_read_salvage(&mut archive)
            .map_err(|error| with_io_path("open", path, error))?;
        Ok(archive)
    }

    /// Set the password for decryption. In-crate test helper: public callers
    /// pass the password to [`ArchiveReader::open_with`] /
    /// [`ArchiveWriter::create_with`].
    #[cfg(test)]
    pub fn set_password(&mut self, password: &str) {
        self.password = Some(Password::from(password));
        // A cached header key belongs to the previous password; the next
        // header operation must derive from the new one.
        self.archive_keys = None;
    }

    /// Open an existing single-volume RAR5 (RAR50/RAR70) archive for
    /// appending new members (like `rar a` on an existing archive). RAR4
    /// archives are rejected with [`RarError::Unsupported`]: appending
    /// requires the RAR5 container.
    ///
    /// Existing members are preserved verbatim: the trailing quick-open and
    /// recovery records are truncated, new members are written after the
    /// existing blocks, and [`Self::close`] rebuilds the quick-open record
    /// and the recovery record over the whole archive. Existing members are
    /// never recompressed.
    ///
    /// The append is staged in a temporary sibling file (the surviving
    /// prefix is copied over) and moved to the archive path only when
    /// [`Self::close`] succeeds, so a failed or interrupted append never
    /// truncates or corrupts the original archive.
    #[allow(dead_code)] // thin crate-local wrappers; appends go through
    // `open_append_options`.
    pub fn open_append(path: impl AsRef<Path>) -> RarResult<Self> {
        Self::open_append_with_password(path, "")
    }

    /// Set the dictionary used for members added to an already-open
    /// archive (WinRAR's `-md`; `None` = default selection). Applies to
    /// archives opened with `open_append*`, where the create options are
    /// not available.
    pub fn set_dictionary(
        &mut self,
        dict_size_log: Option<u8>,
        dict_size_bytes: Option<u64>,
    ) -> RarResult<()> {
        if !self.accepts_writes() {
            return Err(RarError::invalid_state(
                "dictionary can only be set while writing or appending",
            ));
        }
        crate::options::validate_dictionary(dict_size_log, dict_size_bytes)?;
        if self.is_rar15_to40() && dict_size_bytes.is_some() {
            return Err(RarError::invalid_option(
                "RAR4 does not support byte-sized RAR7 dictionaries",
            ));
        }
        let write = self.write_ctx_mut();
        write.compression.dict_size_log = dict_size_log;
        write.compression.dict_size_bytes = dict_size_bytes;
        Ok(())
    }

    /// Open an existing archive for appending, with a password for
    /// encrypted content.
    #[allow(dead_code)]
    pub fn open_append_with_password(path: impl AsRef<Path>, password: &str) -> RarResult<Self> {
        Self::open_append_rewrite(path, password, None)
    }

    /// Open an existing archive for appending and ask the append to reshape it
    /// into a multi-volume set of `volume_size` bytes (WinRAR `-v` on an
    /// existing archive, which the official tools refuse). `None` keeps the
    /// archive's own shape: a single file appends in place, a set is rebuilt at
    /// its existing volume size.
    #[allow(dead_code)]
    pub(crate) fn open_append_rewrite(
        path: impl AsRef<Path>,
        password: &str,
        volume_size: Option<u64>,
    ) -> RarResult<Self> {
        let settings = crate::options::AppendSettings {
            password: (!password.is_empty()).then(|| Password::from(password)),
            volume_size,
            save_mtime: true,
            ..Default::default()
        };
        Self::open_append_options(path, settings)
    }

    /// Like [`Self::open_append_rewrite`], also carrying the `-ams` flag into
    /// the write context before the append prepares its staged rewrite (a
    /// volume set is rebuilt inside `prepare_append`).
    pub(crate) fn open_append_options(
        path: impl AsRef<Path>,
        settings: crate::options::AppendSettings,
    ) -> RarResult<Self> {
        if settings.volume_size == Some(0) {
            return Err(RarError::invalid_option(
                "volume size must be greater than zero",
            ));
        }
        let mut archive = Self::new_session(
            path.as_ref().to_path_buf(),
            Session::append(),
            settings.password.clone(),
        );
        {
            let write = archive.write_ctx_mut();
            write.meta.save_archive_metadata = settings.save_archive_metadata;
            write.meta.archive_metadata_time = settings.archive_metadata_time;
            write.meta.archive_metadata_base = settings.archive_metadata_base.clone();
            write.meta.ctime = settings.save_ctime;
            write.meta.atime = settings.save_atime;
            write.meta.mtime = settings.save_mtime;
            write.meta.time_precision_seconds =
                settings.time_precision == crate::options::TimePrecision::Seconds;
            write.meta.owner = settings.save_owner;
            write.meta.streams = settings.save_streams;
            write.meta.ignore_attributes = settings.ignore_attributes;
            write.meta.blake2 = settings.blake2;
            write.compression.filters = settings.filters;
            write.append_volume_size = settings.volume_size;
        }
        // Recovery can replace the very headers used to plan an append.
        // Recover before scanning, then keep cooperating installations out
        // until the catalog and its source snapshot agree.
        let parent = crate::fs::atomic::parent_dir(&archive.path);
        let base = crate::fs::volume::volume_base_of(&archive.path);
        let appended = crate::fs::atomic::recover_interrupted_commit(&parent, &base)
            .and_then(|()| {
                crate::fs::atomic::with_commit_lock(&parent, &base, || {
                    crate::format::dispatch::read::open::open_read(&mut archive)?;
                    archive.edit_commit.refresh(&archive.volume_paths)
                })
            })
            .and_then(|()| {
                crate::archive::session::write::validate_append_settings(
                    archive.container_version(),
                    &settings,
                )?;
                archive.prepare_append()
            });
        if let Err(error) = appended {
            archive.abort();
            return Err(with_io_path("append", &archive.path, error));
        }
        // The write context is built from the caller's `CreateOptions`, whose
        // version defaults to RAR5. An append to a legacy container must emit
        // members with the archive's own `unp_ver` (otherwise they are stamped
        // as RAR 2.0 headers and the ENDARC block is skipped).
        if archive.is_rar15_to40() && archive.write_ctx().solid.rar4_unp_ver == 0 {
            let unp_ver = archive
                .entries
                .first()
                .map(|entry| entry.header.unp_ver)
                .filter(|version| *version != 0)
                .unwrap_or(29);
            archive.write_ctx_mut().solid.rar4_unp_ver = unp_ver;
        }
        Ok(archive)
    }

    /// Prepare an archive for appending: verify it is modifiable, capture
    /// the main header locator state, cache the existing file headers for
    /// the rebuilt quick-open record, and truncate the trailing end /
    /// quick-open / recovery blocks.
    pub(crate) fn prepare_append(&mut self) -> RarResult<()> {
        if self.is_rar13() {
            return Err(RarError::unsupported(
                "appending to RAR 1.3/1.4 archives is not supported",
            ));
        }
        // The RAR5 path stages a rewrite: re-parse RAR5 block headers,
        // rebuild the quick-open record and patch the RAR5 main-header
        // locator. The RAR4 path (ADR 0005 stage B) has its own prelude
        // below instead of misparsing fixed-width headers.
        if self.is_rar15_to40() {
            // RAR4 append (ADR 0005 stage B): gate on the main-header
            // flags, drop the trailing NEWSUB record / end-of-archive block
            // (rebuilding the record at close when the archive had one),
            // and stage the surviving prefix into a temporary sibling.
            let prelude = crate::archive::edit::rar4::append_prelude(self)?;
            self.write_ctx_mut().rar4.rr_sectors = prelude.rr_sectors;
            if prelude.header_encrypted {
                // `-hp`: the blocks appended below (members, recovery
                // record, end-of-archive) are header-encrypted with the
                // archive password, like everything already in the file.
                self.header_encryption = true;
            }
            if prelude.whole_set {
                // A volume set cannot grow in place: defer the append to a
                // whole-set repack at close (the additions are buffered in
                // the write context). The original volumes are left untouched
                // until the repack replaces them atomically.
                self.write_ctx_mut().rar4.solid_append = true;
                self.write_ctx_mut().rar4.multivolume_append = true;
                self.write_ctx_mut().rar4.solid_append_entries.clear();
                return Ok(());
            }
            if prelude.solid {
                // A solid chain cannot be streamed after: defer the append
                // to a whole-archive repack at close (the additions are
                // buffered in the write context). The original file is left
                // untouched until the repack replaces it atomically.
                self.write_ctx_mut().rar4.solid_append = true;
                self.write_ctx_mut().rar4.solid_append_entries.clear();
                return Ok(());
            }
            let path = self.path.clone();
            let (tmp_path, dst) = create_temp(&path)?;
            self.write_ctx_mut().output.pending = Some(PendingCommit::Single(tmp_path.clone()));
            let mut src = File::open(&path)?;
            let mut dst = dst;
            copy_prefix(
                &mut src,
                &mut dst,
                prelude
                    .truncate_pos
                    .expect("non-solid prelude carries a truncation point"),
            )?;
            self.stream = Some(Box::new(dst));
            return Ok(());
        }
        if self.volume_paths.len() > 1 || self.write_ctx().append_volume_size.is_some() {
            // A volume set cannot be appended to in place: the new members
            // would need a fresh volume plus a rebuilt quick-open record and
            // recovery record per volume. Rebuild the whole set instead, the
            // same model the multi-volume editor uses: every existing member
            // is copied verbatim into a staged set and the appended members
            // stream into its last volume. The official rar refuses this; we
            // follow the whole-set rebuild model.
            if self.sfx_offset != 0 {
                return Err(RarError::unsupported(
                    "appending to a multi-volume self-extracting archive is not supported",
                ));
            }
            if self.main_header_is_locked()? {
                return Err(RarError::ArchiveLocked);
            }
            self.carry_multivolume_recovery(None)?;
            self.stage_multivolume_append()?;
            return Ok(());
        }
        let path = self.path.clone();
        let mut reader = File::open(&path)?;
        let file_len = reader.metadata().map_err(RarError::Io)?.len();

        let main = crate::format::rar5::read::open::read_main_header(self, &mut reader)?;
        let ah = main.parsed;
        if ah.flags & ARCHIVE_FLAG_LOCKED != 0 {
            return Err(RarError::ArchiveLocked);
        }
        let (had_qo, had_rr, _) = split_main_extra(&ah.extra_data)?;
        let (qo_field_pos, rr_field_pos) = main_header_locator_fields(&main.meta)?;
        self.write_ctx_mut().locator.main_header_start = Some(main.meta.block_start);
        self.write_ctx_mut().locator.qo_offset_field_pos = qo_field_pos.map(|p| p as u64);
        self.write_ctx_mut().locator.rr_offset_field_pos = rr_field_pos.map(|p| p as u64);
        self.write_ctx_mut().locator.quick_open = had_qo && !self.header_encryption;

        // Walk the remaining blocks: cache existing headers for the rebuilt
        // quick-open record and find the truncation point (the first
        // trailing QO/RR service block, or the end block).
        let mut truncate_pos = None;
        let mut last_file_end = 0u64;
        let mut rr_percent = None;
        let mut blocks = BlockCursor::new(
            file_len,
            crate::format::rar5::read::verify::archive_block_key(self)?,
        );
        while let Some(meta) = blocks.next(&mut reader)? {
            match meta.block_type {
                BLOCK_TYPE_END_ARCHIVE => {
                    if truncate_pos.is_none() {
                        truncate_pos = Some(meta.block_start);
                    }
                    break;
                }
                BLOCK_TYPE_FILE_HEADER => {
                    if self.write_ctx().locator.quick_open {
                        self.write_ctx_mut()
                            .locator
                            .quick_open_entries
                            .push((meta.block_start, meta.header_bytes.clone()));
                    }
                    last_file_end = meta.data_end;
                }
                BLOCK_TYPE_SERVICE_HEADER => {
                    let name = parse_service_block_name(&meta.raw.header_data)?;
                    if name.as_deref() == Some("RR") {
                        rr_percent = parse_service_recovery_percent(&meta.raw.header_data);
                    }
                    if (name.as_deref() == Some("QO") || name.as_deref() == Some("RR"))
                        && meta.block_start >= last_file_end
                        && truncate_pos.is_none()
                    {
                        truncate_pos = Some(meta.block_start);
                    }
                }
                _ => {}
            }
        }
        let truncate_pos = truncate_pos.unwrap_or(last_file_end);

        self.recovery_percent = if had_rr { rr_percent } else { None };

        // Stage the append: copy the surviving prefix into a temporary
        // sibling file and append the new members there. The temp is moved
        // over the archive on close, so a failed or interrupted append
        // never truncates or corrupts the original archive.
        let (tmp_path, dst) = create_temp(&path)?;
        self.write_ctx_mut().output.pending = Some(PendingCommit::Single(tmp_path.clone()));
        let mut src = File::open(&path)?;
        let mut dst = dst;
        copy_prefix(&mut src, &mut dst, truncate_pos)?;
        self.stream = Some(Box::new(dst));
        Ok(())
    }
}
