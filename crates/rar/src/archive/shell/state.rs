use super::*;

impl RarArchive {
    /// Build a default `RarArchive` shell for a given mode and password.
    /// Every field is at its zero/default; the caller must call the
    /// appropriate open/prepare method afterward.
    pub(crate) fn new_for_mode(path: PathBuf, mode: Mode, password: Option<Password>) -> Self {
        let (read, write) = match mode {
            Mode::Read => (Some(Box::new(ReadState::default())), None),
            Mode::Write => (None, Some(WriteState::default())),
            Mode::Append => (
                Some(Box::new(ReadState::default())),
                Some(WriteState::default()),
            ),
        };
        RarArchive {
            path,
            mode,
            finalize_started: false,
            entries: Vec::new(),
            sfx_offset: 0,
            family: crate::detect::ArchiveFamily::Rar5Plus,
            archive_solid: false,
            stream: None,
            // Empty is no password everywhere: keep that invariant on the
            // shell so read/write paths never see `Some("")` as encryption.
            password: password.filter(|password| !password.is_empty()),
            header_encryption: false,
            kdf_strength: crate::options::DEFAULT_KDF_STRENGTH,
            archive_encr: None,
            archive_keys: None,
            recovery_percent: None,
            recovery_sectors: None,
            recovery_volumes_percent: None,
            recovery_volumes_count: None,
            volume_paths: Vec::new(),
            progress: None,
            progress_member: 0,
            volume_start: None,
            cancel: None,
            read,
            write,
        }
    }

    /// Install a cancellation flag. The flag is an `Arc<AtomicBool>` the
    /// caller owns: set it to `true` from any thread and the current
    /// create / append / extract / read / repair operation returns
    /// [`crate::RarError::Cancelled`] at its next per-member or per-chunk
    /// check point (at most one chunk or member later). Pass `None` to
    /// disable cancellation.
    ///
    /// The binding layer uses this to honor an `AbortSignal`: wrap the
    /// signal in a shared flag before starting the `AsyncTask`.
    pub fn set_cancel_flag(&mut self, flag: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>) {
        self.cancel = flag;
    }

    /// Set the compression thread count for this archive (like `-mt<N>`),
    /// overriding the process-global default. `Some(0)` requests automatic
    /// sizing for this archive; `None` restores the global default. The pool
    /// is chosen per thread count, so concurrent archives with different
    /// settings each run on their own pool and never interfere. Requires the
    /// `parallel` feature; without it compression stays sequential.
    pub fn set_compression_threads(&mut self, threads: Option<usize>) -> RarResult<()> {
        if self.mode == Mode::Read {
            return Err(RarError::invalid_state(
                "compression threads can only be set while writing or appending",
            ));
        }
        let write = self
            .write
            .as_mut()
            .ok_or_else(|| RarError::invalid_state("write context is not available"))?;
        write.compression.threads = threads;
        Ok(())
    }

    /// Forget the archive-level encryption state, so a re-read starts from
    /// the plaintext leading encryption header.
    pub(crate) fn clear_archive_encryption(&mut self) {
        self.header_encryption = false;
        self.archive_encr = None;
        self.archive_keys = None;
    }

    /// The header-encryption AES key: the cached derivation when present,
    /// otherwise derived from the archive parameters and password and cached
    /// for the following block headers.
    pub(crate) fn archive_header_key(&mut self) -> RarResult<[u8; 32]> {
        if let Some(keys) = self.archive_keys.as_ref() {
            return Ok(keys.key);
        }
        let encr = self
            .archive_encr
            .as_ref()
            .ok_or_else(|| RarError::format("no archive encryption params"))?;
        let password = self
            .password
            .as_deref()
            .ok_or_else(|| RarError::encrypted("no password set"))?;
        let keys = encr.derive_keys(password)?;
        let key = keys.key;
        self.archive_keys = Some(keys);
        Ok(key)
    }

    /// The encryption session for a service block's data area (the "CMT"
    /// archive comment), or `None` when the archive is not header-encrypted.
    ///
    /// WinRAR encrypts that payload too: a plaintext comment inside a `-hp`
    /// archive leaks its text, and it is not what the official tools write.
    /// The record carries its own salt/IV (the archive salt in practice) and
    /// only the password-check flag, because the stored CRC32 stays a
    /// plaintext checksum.
    pub(crate) fn service_block_encryption(&self) -> RarResult<Option<crypto::MemberEncryption>> {
        if !self.header_encryption {
            return Ok(None);
        }
        let password = self
            .password
            .as_deref()
            .ok_or_else(|| RarError::encrypted("header encryption requires a password"))?;
        Ok(Some(crypto::MemberEncryption::generate_with_flags(
            password,
            self.kdf_strength,
            crate::crypto::ENCR_FLAG_CHECKSUM,
        )))
    }

    // ── Read/Write context accessors ─────────────────────────────────────

    /// Immutable access to the read-side state. Panics if not opened for reading.
    pub(crate) fn read_ctx(&self) -> &ReadState {
        self.read.as_ref().expect("read context not available")
    }

    /// Mutable access to the read-side state. Panics if not opened for reading.
    pub(crate) fn read_ctx_mut(&mut self) -> &mut ReadState {
        self.read.as_mut().expect("read context not available")
    }

    /// Identity token of the current entry catalog (`0` until a catalog has
    /// been built). [`EntryId`]s embed this token; see
    /// [`ReadState::catalog_token`].
    pub(crate) fn catalog_token(&self) -> u64 {
        self.read_ctx().catalog_token
    }

    /// Immutable access to the write-side state. Panics if not opened for writing.
    pub(crate) fn write_ctx(&self) -> &WriteState {
        self.write.as_ref().expect("write context not available")
    }

    /// Mutable access to the write-side state. Panics if not opened for writing.
    pub(crate) fn write_ctx_mut(&mut self) -> &mut WriteState {
        self.write.as_mut().expect("write context not available")
    }

    /// Abort an in-progress staged write and disarm the legacy auto-commit
    /// behavior in [`Drop`]. Typed writer transactions use this seam for
    /// explicit abort-on-drop and poison-on-error semantics.
    ///
    /// [`Drop`] still runs [`Self::close`], so abort must also clear the
    /// recovery triggers: `close` regenerates `.rev` recovery volumes after
    /// the data volumes are committed, and an aborted transaction must never
    /// reach that step again (its volume set may not exist at all, or may
    /// have been only partially committed before an error).
    pub(crate) fn abort(&mut self) {
        self.stream = None;
        self.mode = Mode::Read;
        // This is an explicit abort of the operation, not a finalization
        // attempt: a later close may finalize (and, after an abort's cleanup,
        // find nothing to commit).
        self.finalize_started = false;
        self.recovery_volumes_percent = None;
        self.recovery_volumes_count = None;
        self.recovery_percent = None;
        if let Some(write) = self.write.as_mut() {
            write.output.recovery_ratio = None;
            // A deferred solid append must not repack on the abort path.
            write.rar4.solid_append = false;
            write.rar4.multivolume_append = false;
            write.rar4.solid_append_entries.clear();
        }
        if let Some(pending) = self
            .write
            .as_mut()
            .and_then(|write| write.output.pending.take())
        {
            pending.cleanup(self.volume_paths.len());
        }
    }

    /// Lock the archive (like `rar k`): sets the `LOCKED` flag in the main
    /// archive header, making the archive read-only. Locking is
    /// irreversible.
    ///
    /// The patched prefix is staged in a temporary sibling and installed over
    /// the archive only when it is complete and flushed, so a crash or a
    /// failed install leaves the original archive untouched instead of a
    /// header with a stale CRC. The in-place stream is not touched: the read
    /// side opens it lazily per operation.
    pub(crate) fn lock(&mut self) -> RarResult<()> {
        if self.mode != Mode::Read {
            return Err(RarError::format(
                "lock requires an archive opened for reading",
            ));
        }
        if self.volume_paths.len() > 1 {
            return Err(RarError::unsupported(
                "locking multi-volume archives is not supported (lock the first volume instead)",
            ));
        }
        if self.main_header_is_locked()? {
            return Ok(());
        }
        let path = self.path.clone();
        let mut reader = File::open(&path)?;
        let main_meta =
            crate::format::rar5::extract::open::read_main_header(self, &mut reader)?.meta;

        // Patch the archive-level flags in the plaintext header and
        // recompute the CRC. The flags field lives in the header body at
        // `offset`; the on-disk header is `[crc 4][size vint][body]` (or an
        // IV + ciphertext when header-encrypted, rebuilt below).
        let data = &main_meta.raw.header_data;
        let mut offset = 0usize;
        let (_, n) = vint::decode_from_slice(data, offset)
            .map_err(|e| RarError::format(format!("block type: {e}")))?;
        offset += n;
        let (flags, n) = vint::decode_from_slice(data, offset)
            .map_err(|e| RarError::format(format!("block flags: {e}")))?;
        offset += n;
        if flags & BLOCK_FLAG_EXTRA_DATA != 0 {
            let (_, n) = vint::decode_from_slice(data, offset)
                .map_err(|e| RarError::format(format!("extra size: {e}")))?;
            offset += n;
        }
        let (arch_flags, vint_len) = vint::decode_from_slice(data, offset)
            .map_err(|e| RarError::format(format!("archive flags: {e}")))?;
        let new_flags = arch_flags | ARCHIVE_FLAG_LOCKED;
        let new_vint = vint::encode(new_flags);
        if new_vint.len() != vint_len {
            return Err(RarError::unsupported(
                "cannot lock: the archive flags field grows when locked",
            ));
        }
        let mut body = main_meta.raw.header_data.clone();
        body[offset..offset + vint_len].copy_from_slice(&new_vint);
        let plain = crate::format::rar5::headers::frame_block(&body);

        // Stage the archive start up to the main header, the re-encoded main
        // header, and the untouched tail into a temporary sibling; streaming
        // keeps memory bounded for multi-GB archives and the original is
        // untouched until the flushed stage replaces it. Header-encrypted
        // archives get a fresh IV (the on-disk header is `[IV][ciphertext]`);
        // the key is derived once and cached.
        let main_start = main_meta.block_start;
        let main_end = main_meta.data_offset;
        let header_key = if self.header_encryption {
            Some(self.archive_header_key()?)
        } else {
            None
        };
        stage_file(
            &path,
            |out| {
                let mut reader = File::open(&path)?;
                copy_prefix(&mut reader, out, main_start)?;
                if let Some(key) = header_key.as_ref() {
                    let mut iv = [0u8; ENCR_IV_SIZE];
                    rand::fill(&mut iv);
                    out.write_all(&iv)?;
                    out.write_all(&crypto::encrypt_data(&plain, key, &iv))?;
                } else {
                    out.write_all(&plain)?;
                }
                let file_len = reader.metadata().map_err(RarError::Io)?.len();
                if file_len < main_end {
                    return Err(RarError::format(
                        "archive tail lies past the end of the archive",
                    ));
                }
                reader.seek(SeekFrom::Start(main_end))?;
                copy_prefix(&mut reader, out, file_len - main_end)?;
                Ok(())
            },
            install_durable,
        )
    }

    /// Set an optional progress callback for archive creation.
    ///
    /// The callback receives `(bytes_committed, bytes_total)` where
    /// `bytes_total` is the total input byte count of the whole write
    /// operation (a single member, or the full batch passed to
    /// `RarArchive::add_batch`) and `bytes_committed` is the monotonic,
    /// operation-global number of input bytes processed so far. Events are
    /// delivered serially even when members compress concurrently on the
    /// Rayon pool, and `bytes_committed` never moves backwards.
    ///
    /// Callers no longer need to stitch per-file deltas together: the
    /// reported percentage is `bytes_committed / bytes_total` directly.
    pub fn set_progress_callback(&mut self, callback: Option<Box<dyn FnMut(u64, u64) + Send>>) {
        // Replacing the aggregate callback must not silently drop a display
        // callback installed earlier; the two hooks are independent.
        let member = self
            .progress
            .as_ref()
            .and_then(|progress| progress.lock().ok())
            .and_then(|mut tracker| tracker.take_member_callback());
        self.progress = callback
            .map(|cb| std::sync::Arc::new(std::sync::Mutex::new(ProgressTracker::new(Some(cb)))));
        if let (Some(member), Some(progress)) = (member, &self.progress)
            && let Ok(mut tracker) = progress.lock()
        {
            tracker.set_member_callback(Some(member));
        }
        self.progress_member = 0;
    }

    /// Install the `-vp` hook: called with the 1-based number of the next
    /// volume right before a multi-volume write starts it.
    pub(crate) fn set_volume_start_callback(
        &mut self,
        callback: Option<Box<dyn FnMut(u64) -> bool + Send>>,
    ) {
        self.volume_start = callback;
    }

    /// Invoke the `-vp` hook for `number`, if one is installed. A `false`
    /// answer cancels the set the way an interactive `n` does in WinRAR.
    pub(crate) fn notify_volume_start(&mut self, number: u64) -> RarResult<()> {
        if let Some(callback) = self.volume_start.as_mut()
            && !callback(number)
        {
            return Err(RarError::invalid_state("volume creation cancelled"));
        }
        Ok(())
    }

    /// Install a per-member progress callback for archive creation.
    ///
    /// Receives `(member_index, bytes_done, member_total)` where
    /// `member_index` is the member's position in the batch passed to
    /// [`Self::add_batch`]. The callback fires from the compression workers
    /// when parallel compression is enabled, may observe members out of
    /// order, and also fires for zero-byte members (unlike the aggregate
    /// callback, it is a display hook rather than a monotonic total).
    pub fn set_member_progress_callback(
        &mut self,
        callback: Option<crate::write_progress::WriteMemberProgressCallback>,
    ) {
        let progress = self.progress.get_or_insert_with(|| {
            std::sync::Arc::new(std::sync::Mutex::new(ProgressTracker::new(None)))
        });
        progress
            .lock()
            .expect("progress lock")
            .set_member_callback(callback);
    }

    /// Override the progress denominator. `add_batch` sets this automatically
    /// to the sum of its members' sizes; single-member `add_*` calls fall back
    /// to the member's own size when this is left unset.
    pub fn set_progress_total(&mut self, total: u64) {
        if let Some(progress) = &self.progress {
            progress.lock().expect("progress lock").set_total(total);
        }
    }
}
