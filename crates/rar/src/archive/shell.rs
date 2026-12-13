//! The archive engine's state, entry points and drop-time cleanup.
//!
//! Kept out of `mod.rs` so the module root stays a thin re-export seam.

use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::crypto;
use crate::crypto::ENCR_IV_SIZE;
use crate::error::{RarError, RarResult};
use crate::format::rar5::headers::{
    BlockCursor, main_header_locator_fields, parse_service_block_name,
    parse_service_recovery_percent, split_main_extra,
};
use crate::format::rar5::{
    ARCHIVE_FLAG_LOCKED, BLOCK_FLAG_EXTRA_DATA, BLOCK_TYPE_END_ARCHIVE, BLOCK_TYPE_FILE_HEADER,
    BLOCK_TYPE_SERVICE_HEADER,
};
use crate::fs::atomic::{copy_prefix, create_temp, install_durable};
use crate::options::Password;
use crate::vint;
use crate::write_progress::ProgressTracker;

use super::*;
use crate::engine::{
    CompressionSettings, LocatorState, MetadataSettings, OutputState, Rar4Append, ReadState,
    SolidChain, WriteState,
};

/// Legacy RAR archive engine: the shared implementation behind
/// [`ArchiveReader`], [`ArchiveWriter`] and [`ArchiveEditor`].
///
/// Crate-internal (ADR 0006): the public surface is the typed role facades
/// only. This module is private, so the type is unreachable from outside even
/// though it stays `pub` for in-crate tests and the facade delegation.
/// Prefix an I/O failure with the archive path. Semantic errors (wrong
/// password, locked archive, …) keep their variant so callers can still
/// match on them.
fn with_io_path(label: &str, path: &Path, error: RarError) -> RarError {
    match error {
        RarError::Io(io) => {
            RarError::context(format!("{label} {}", path.display()), RarError::Io(io))
        }
        other => other,
    }
}

pub struct RarArchive {
    pub(crate) path: PathBuf,
    pub(crate) mode: Mode,
    /// Set before the first trailing write of `RarArchive::finish_writing`.
    /// Once finalization has been attempted, a failed/partial result must
    /// never be finalized again (a retry could append a second quick-open /
    /// recovery record or patch the wrong offset): `RarArchive::close` and
    /// [`Drop`] both refuse to re-enter it.
    pub(crate) finalize_started: bool,
    pub(crate) entries: Vec<ArchiveEntry>,
    /// The archive stream: a file, or any caller-provided seekable
    /// read/write sink (in-memory `Cursor` in tests, stdin/stdout for
    /// future `-si` support).
    pub(crate) stream: Option<Box<dyn ArchiveStream>>,
    /// Byte offset where the RAR5 signature begins (0 for plain archives,
    /// >0 for SFX archives whose stub precedes the archive).
    pub(crate) sfx_offset: u64,
    /// The container family the archive belongs to (read) or is being
    /// written as (write).
    pub(crate) family: crate::detect::ArchiveFamily,
    /// The archive is solid at the container level: legacy `MHD_SOLID`
    /// (pre-RAR3 codecs chain by that flag + position, since they never
    /// write the per-file FHD_SOLID bit), RAR13 `MHD_SOLID`, or RAR5's
    /// `ARCHIVE_FLAG_SOLID`.
    pub(crate) archive_solid: bool,
    /// Password for encrypted archives.
    pub(crate) password: Option<Password>,
    /// Encrypt archive headers (file names/structure hidden) — RAR5
    /// archive-level encryption header + AES-256-CBC per-block headers.
    pub(crate) header_encryption: bool,
    /// RAR5 KDF strength exponent (`2^strength` iterations) for every
    /// encryption record this archive writes. Defaults to WinRAR's 15 and is
    /// only meaningful for the RAR5 container.
    pub(crate) kdf_strength: u8,
    /// Archive-level encryption parameters when header encryption is on.
    pub(crate) archive_encr: Option<crypto::EncryptionParams>,
    /// The header-encryption AES key, derived once and reused for every
    /// block header of the archive (and each of its volumes).
    pub(crate) archive_keys: Option<crypto::DerivedKeys>,
    /// Recovery record: recovery percent (0-100) when the archive is created
    /// with an inline RAR5 recovery record ("RR" service header).
    pub(crate) recovery_percent: Option<u8>,
    /// Recovery record: exact parity-sector count (WinRAR RAR4 `-rr<N>`).
    pub(crate) recovery_sectors: Option<u32>,
    /// Recovery volumes: percent (0-100) of `.rev` files created alongside
    /// a multi-volume archive (WinRAR `-rv`).
    pub(crate) recovery_volumes_percent: Option<u8>,
    /// Recovery volumes: exact `.rev` file count (auto-capped at the data
    /// volume count).
    pub(crate) recovery_volumes_count: Option<u32>,
    /// All volume file paths (multi-volume archives).
    pub(crate) volume_paths: Vec<PathBuf>,
    /// Optional progress callback invoked during compression. Since the
    /// `parallel` feature compresses waves of members concurrently, the
    /// tracker behind this field aggregates every member's deltas into one
    /// monotonic stream; the callback observes `(committed, total)` where
    /// `total` is the whole write operation's input byte count. See
    /// [`crate::write_progress::ProgressTracker`].
    pub(crate) progress:
        Option<std::sync::Arc<std::sync::Mutex<crate::write_progress::ProgressTracker>>>,
    /// Index (into the current batch) of the member being written. Set by
    /// `add_batch` before each sequential member so its per-member progress
    /// is routed to the right tracker slot.
    pub(crate) progress_member: usize,
    /// Optional callback invoked with the 1-based number of the next volume
    /// right before a multi-volume write starts it (`-vp` pause hook). Only
    /// the `rar` CLI installs one.
    pub(crate) volume_start: Option<Box<dyn FnMut(u64) -> bool + Send>>,
    /// Caller-owned cancellation flag: when set to true, long-running
    /// create/extract/repair operations abort at their next check point
    /// with [`crate::RarError::Cancelled`]. Installed with
    /// [`Self::set_cancel_flag`]; `None` = never cancelled.
    pub(crate) cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Read-side state (solid decode, extract options, NTFS streams).
    /// Present when the archive is opened for reading or appending.
    /// Boxed: it inlines the decoder's Huffman tables (~19 KiB), and a
    /// `RarArchive` is passed by value throughout the open/write paths — left
    /// unboxed, an unoptimized build's many by-value copies overflow the
    /// ~1 MiB main-thread stack (STATUS_STACK_OVERFLOW) on `rar a`'s append.
    pub(crate) read: Option<Box<ReadState>>,
    /// Write-side state (solid mode, compression, quick-open, recovery).
    /// Present when the archive is opened for writing or appending.
    pub(crate) write: Option<WriteState>,
}

/// A seekable read/write sink for archive streams: `File` in production,
/// `Cursor<Vec<u8>>` for in-memory archives (tests, future `-si` support).
impl RarArchive {
    // ── Constructors ───────────────────────────────────────────────────────

    /// Build a default `RarArchive` shell for a given mode and password.
    /// Every field is at its zero/default; the caller must call the
    /// appropriate open/prepare method afterward.
    fn new_for_mode(path: PathBuf, mode: Mode, password: Option<Password>) -> Self {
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
            family: crate::detect::ArchiveFamily::Rar50Plus,
            archive_solid: false,
            stream: None,
            password,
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

    /// Open an existing RAR archive for reading.
    pub fn open(path: impl AsRef<Path>) -> RarResult<Self> {
        let path = path.as_ref();
        let mut archive = Self::new_for_mode(path.to_path_buf(), Mode::Read, None);
        crate::format::shared::extract::open::open_read(&mut archive)
            .map_err(|error| with_io_path("open", path, error))?;
        Ok(archive)
    }

    /// Open an existing RAR archive with a password for encrypted content.
    pub fn open_with_password(path: impl AsRef<Path>, password: &str) -> RarResult<Self> {
        let path = path.as_ref();
        let mut archive = Self::new_for_mode(
            path.to_path_buf(),
            Mode::Read,
            Some(Password::from(password)),
        );
        crate::format::shared::extract::open::open_read(&mut archive)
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
        strategy: crate::archive::open_options::ScanStrategy,
        max_kdf_strength: u8,
    ) -> RarResult<Self> {
        let path = path.as_ref();
        let mut archive =
            Self::new_for_mode(path.to_path_buf(), Mode::Read, password.map(Password::from));
        archive.read_ctx_mut().extract_options.max_kdf_strength = max_kdf_strength;
        let opened = match strategy {
            crate::archive::open_options::ScanStrategy::Full => {
                crate::format::shared::extract::open::open_read(&mut archive)
            }
            crate::archive::open_options::ScanStrategy::PreferQuickOpen => {
                crate::format::shared::extract::open::open_read_quick(&mut archive)
            }
            crate::archive::open_options::ScanStrategy::QuickOpenComplete => {
                crate::format::shared::extract::open::open_read_complete(&mut archive)
            }
        };
        opened.map_err(|error| with_io_path("open", path, error))?;
        Ok(archive)
    }

    /// Open a damaged RAR5 archive for reading, tolerating corrupt block
    /// headers: the scan resyncs past them and the catalog keeps the members
    /// that still parse. Used by `rar r`'s reconstruct fallback; other
    /// families are rejected (see `open_read_salvage`).
    pub(crate) fn open_salvage(path: impl AsRef<Path>, password: Option<&str>) -> RarResult<Self> {
        Self::open_salvage_with(path, password, crate::MAX_KDF_STRENGTH)
    }

    /// [`Self::open_salvage`] with the header-key derivation ceiling installed
    /// before the scan, like [`Self::open_capped`].
    pub(crate) fn open_salvage_with(
        path: impl AsRef<Path>,
        password: Option<&str>,
        max_kdf_strength: u8,
    ) -> RarResult<Self> {
        let path = path.as_ref();
        let mut archive =
            Self::new_for_mode(path.to_path_buf(), Mode::Read, password.map(Password::from));
        archive.read_ctx_mut().extract_options.max_kdf_strength = max_kdf_strength;
        crate::format::shared::extract::open::open_read_salvage(&mut archive)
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
        if self.mode == Mode::Read {
            return Err(RarError::invalid_state(
                "dictionary can only be set while writing or appending",
            ));
        }
        crate::options::validate_dictionary(dict_size_log, dict_size_bytes)?;
        if self.is_rar4() && dict_size_bytes.is_some() {
            return Err(RarError::invalid_option(
                "RAR4 does not support byte-sized RAR7 dictionaries",
            ));
        }
        let write = self
            .write
            .as_mut()
            .ok_or_else(|| RarError::invalid_state("write context is not available"))?;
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
        Self::open_append_options(
            path,
            password,
            volume_size,
            false,
            false,
            false,
            true,
            false,
        )
    }

    /// Like [`Self::open_append_rewrite`], also carrying the `-ams` flag into
    /// the write context before the append prepares its staged rewrite (a
    /// volume set is rebuilt inside `prepare_append`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_append_options(
        path: impl AsRef<Path>,
        password: &str,
        volume_size: Option<u64>,
        save_archive_metadata: bool,
        save_ctime: bool,
        save_atime: bool,
        save_mtime: bool,
        time_precision_seconds: bool,
    ) -> RarResult<Self> {
        if volume_size == Some(0) {
            return Err(RarError::invalid_option(
                "volume size must be greater than zero",
            ));
        }
        let pw = if password.is_empty() {
            None
        } else {
            Some(Password::from(password))
        };
        let mut archive = Self::new_for_mode(path.as_ref().to_path_buf(), Mode::Append, pw);
        archive.write_ctx_mut().meta.save_archive_metadata = save_archive_metadata;
        archive.write_ctx_mut().meta.ctime = save_ctime;
        archive.write_ctx_mut().meta.atime = save_atime;
        archive.write_ctx_mut().meta.mtime = save_mtime;
        archive.write_ctx_mut().meta.time_precision_seconds = time_precision_seconds;
        archive.write_ctx_mut().append_volume_size = volume_size;
        let appended = crate::format::shared::extract::open::open_read(&mut archive)
            .and_then(|()| archive.prepare_append());
        if let Err(error) = appended {
            archive.abort();
            return Err(with_io_path("append", &archive.path, error));
        }
        // The write context is built from the caller's `CreateOptions`, whose
        // version defaults to RAR5. An append to a legacy container must emit
        // members with the archive's own `unp_ver` (otherwise they are stamped
        // as RAR 2.0 headers and the ENDARC block is skipped).
        if archive.is_rar4() && archive.write_ctx().solid.rar4_unp_ver == 0 {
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

    /// The writer version that reproduces this archive's container when its
    /// members are re-emitted ("plain `a` never changes the format").
    ///
    /// The member `unp_ver` alone is not enough: RAR 3.0+ containers store
    /// STORE members as `unp_ver 20`, while a genuine RAR 2.0 archive has no
    /// `ENDARC_HEAD` block. The end block (or a member already at 29+) marks
    /// the modern container; anything else is the oldest member's era.
    pub(crate) fn container_version(&self) -> crate::version::ArchiveVersion {
        use crate::version::ArchiveVersion;
        if !self.is_rar4() {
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
            .read
            .as_ref()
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

    /// Original archive name and creation time saved by `-ams`, if the
    /// archive carries the main-header metadata record.
    ///
    /// Header-encrypted archives are read with the password already set on
    /// this handle (the main header sits behind the encryption block). RAR
    /// 1.3–4 archives have no such record and return `Ok(None)`.
    pub fn archive_metadata(&mut self) -> RarResult<Option<(String, std::time::SystemTime)>> {
        if self.is_rar13() || self.is_legacy() {
            return Ok(None);
        }
        let mut reader = File::open(&self.path).map_err(RarError::Io)?;
        let main = crate::format::rar5::extract::open::read_main_header(self, &mut reader)?;
        let Some((secs, ns)) = main.parsed.original_time else {
            return Ok(None);
        };
        let name = main.parsed.original_name.unwrap_or_default();
        let time = std::time::UNIX_EPOCH + std::time::Duration::new(secs, ns);
        Ok((!name.is_empty()).then_some((name, time)))
    }

    /// Inline recovery-record strength of the opened archive, for the
    /// recreate paths that rebuild an archive from scratch (`rar a` replacing
    /// its last member). The scan reads block headers only.
    pub(crate) fn inline_recovery_record(&mut self) -> RarResult<Option<RecoveryRecord>> {
        if self.is_rar13() {
            return Ok(None);
        }
        if self.is_legacy() {
            let password = self.password.as_deref().filter(|pw| !pw.is_empty());
            let scan = crate::recovery::legacy_rr::scan_protect_file(
                &self.path,
                password.map(str::as_bytes),
            )?;
            return Ok(scan
                .protect
                .map(|protect| RecoveryRecord::Sectors(protect.rec_sectors)));
        }
        let mut reader = File::open(&self.path).map_err(RarError::Io)?;
        let file_len = reader.metadata().map_err(RarError::Io)?.len();
        crate::format::rar5::extract::open::read_main_header(self, &mut reader)?;
        let mut blocks = BlockCursor::new(
            file_len,
            crate::format::rar5::extract::verify::archive_block_key(self)?,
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

    /// Prepare an archive for appending: verify it is modifiable, capture
    /// the main header locator state, cache the existing file headers for
    /// the rebuilt quick-open record, and truncate the trailing end /
    /// quick-open / recovery blocks.
    fn prepare_append(&mut self) -> RarResult<()> {
        if self.is_rar13() {
            return Err(RarError::unsupported(
                "appending to RAR 1.3/1.4 archives is not supported",
            ));
        }
        // Recover a multi-volume commit another process was killed in the
        // middle of before touching this archive.
        let parent = self.path.parent().unwrap_or(Path::new(".")).to_path_buf();
        crate::fs::atomic::recover_interrupted_commit(
            &parent,
            &crate::fs::volume::volume_base_of(&self.path),
        )?;
        // The RAR5 path stages a rewrite: re-parse RAR5 block headers,
        // rebuild the quick-open record and patch the RAR5 main-header
        // locator. The RAR4 path (ADR 0005 stage B) has its own prelude
        // below instead of misparsing fixed-width headers.
        if self.is_rar4() {
            // RAR4 append (ADR 0005 stage B): gate on the main-header
            // flags, drop the trailing NEWSUB record / end-of-archive block
            // (rebuilding the record at close when the archive had one),
            // and stage the surviving prefix into a temporary sibling.
            let prelude = crate::archive::rar4_edit::append_prelude(self)?;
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

        let main = crate::format::rar5::extract::open::read_main_header(self, &mut reader)?;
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
            crate::format::rar5::extract::verify::archive_block_key(self)?,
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

    /// Create a new RAR archive with explicit options (overwrites an
    /// existing file).
    ///
    /// This is the full-featured constructor: `solid`, `quick_open` and
    /// `blake2` options can be combined with passwords, header encryption,
    /// recovery records and volume sizes.
    ///
    /// The archive data is staged in a temporary sibling file and moved to
    /// `path` only when [`Self::close`] succeeds, so an aborted or failed
    /// write never leaves a partial archive at `path`.
    pub(crate) fn create_with_options(
        path: impl AsRef<Path>,
        opts: crate::options::CreateOptions,
    ) -> RarResult<Self> {
        let path = path.as_ref().to_path_buf();
        let mut archive = Self::new_with_options(path.clone(), opts)?;
        if let Err(error) = archive.open_write() {
            archive.abort();
            return Err(with_io_path("create", &path, error));
        }
        Ok(archive)
    }

    /// Create an archive writing into a caller-provided seekable sink
    /// (test seam; `Cursor<Vec<u8>>` gives an in-memory archive). The sink
    /// can be recovered with [`Self::finish_into_sink`] after closing.
    #[cfg(test)]
    pub(crate) fn create_with_sink(
        path: PathBuf,
        opts: crate::options::CreateOptions,
        sink: Box<dyn ArchiveStream>,
    ) -> RarResult<Self> {
        if opts.volume_size.is_some() {
            return Err(RarError::unsupported(
                "in-memory sinks are single-volume only",
            ));
        }
        if opts.compression.is_rar13() {
            return Err(RarError::unsupported(
                "in-memory sinks are not supported for RAR 1.3/1.4 archives",
            ));
        }
        if opts.recovery_volumes_percent.is_some() || opts.recovery_volume_count.is_some() {
            return Err(RarError::unsupported(
                "recovery volumes require files on disk",
            ));
        }
        let mut archive = Self::new_with_options(path, opts)?;
        archive.stream = Some(sink);
        archive.write_signature()?;
        archive.write_archive_encryption_header_if_needed()?;
        archive.write_archive_header()?;
        Ok(archive)
    }

    /// Validate options and build the archive state (without opening the
    /// stream).
    fn new_with_options(path: PathBuf, mut opts: crate::options::CreateOptions) -> RarResult<Self> {
        // Zero asks for no record at all: WinRAR prints "Adjusting rr0% value
        // to 0" and stores nothing, while both records have a floor (one RAR5
        // shard, two RAR4 sectors), so a stored 0 would otherwise write a
        // record nobody asked for — or fail the RAR5 close on a zero shard
        // count. Normalized once here so every read of these fields below
        // (option validation, the record itself, the volume budget) agrees.
        opts.recovery_percent = opts.recovery_percent.filter(|percent| *percent > 0);
        opts.recovery_sectors = opts.recovery_sectors.filter(|sectors| *sectors > 0);
        opts.validate()?;
        let is_rar4 = opts.compression.is_legacy();
        let is_rar13 = opts.compression.is_rar13();
        // Family-specific policy (options a container cannot express) is
        // validated through the one seam both write surfaces share, so this
        // layer carries no duplicated rule set and reports the same
        // `InvalidOption` the typed `WriterOptions` surface does.
        create::validate_write_options(
            opts.compression,
            &create::WriteOptionFlags::from_create(&opts),
        )?;
        // Header encryption is supported for multi-volume archives: every
        // volume starts with the plaintext encryption header and all
        // subsequent blocks are `[IV][AES-256-CBC header]` (WinRAR -hp
        // convention). `validate` still rejects header encryption without a
        // password, a zero volume size, and recovery volumes without a volume
        // size. Quick-open combines with both volumes and header encryption:
        // each volume's QO record is sealed under the archive key.
        // Automatic mode still reserves the locator, so it turns the "quick
        // open is on" switch on too and only gates the record itself.
        let quick_open = opts.quick_open || opts.quick_open_auto;
        let quick_open_auto = opts.quick_open_auto;
        // WinRAR sizes the locator's offset fields from an estimate of the
        // archive's input size — the sum of the member sizes, measured against
        // 6.23: a 600-byte input still gets 4-byte fields when it compresses to
        // 103 bytes, a 100 000-byte input gets 5 when it compresses to 161, and
        // a 200 000-byte input split into 20 KiB volumes still gets 5 (the
        // volume size, which would say 4, plays no part). Callers hand the
        // total over as [`CreateOptions::estimated_size`].
        let offset_width = opts
            .estimated_size
            .map(crate::format::rar5::headers::locator::locator_offset_width);

        let archive = RarArchive {
            path,
            mode: Mode::Write,
            finalize_started: false,
            entries: Vec::new(),
            sfx_offset: 0,
            family: if is_rar13 {
                crate::detect::ArchiveFamily::Rar13
            } else if is_rar4 {
                crate::detect::ArchiveFamily::Rar15To40
            } else {
                crate::detect::ArchiveFamily::Rar50Plus
            },
            archive_solid: false,
            stream: None,
            password: opts.password,
            header_encryption: opts.encrypt_headers,
            kdf_strength: opts.kdf_strength,
            archive_encr: None,
            archive_keys: None,
            recovery_percent: opts.recovery_percent,
            recovery_sectors: opts.recovery_sectors,
            recovery_volumes_percent: opts.recovery_volumes_percent,
            recovery_volumes_count: opts.recovery_volume_count,
            cancel: None,
            volume_paths: Vec::new(),
            progress: None,
            progress_member: 0,
            volume_start: None,
            read: None,
            write: Some(WriteState {
                solid: SolidChain {
                    mode: opts.solid,
                    reset: opts.solid_reset,
                    last_ext: None,
                    encoder_state: None,
                    chain_dict: None,
                    rar4_encoder: None,
                    legacy_encoder: None,
                    rar4_unp_ver: if is_rar4 {
                        opts.compression.to_unp_ver().unwrap_or(29)
                    } else {
                        0
                    },
                    rar4_run_has_member: false,
                    rar4_dict_bits: None,
                    rar4_dict_bits_cap: opts.rar4_dict_bits,
                },
                rar4: Rar4Append::default(),
                compression: CompressionSettings {
                    threads: opts.threads,
                    dict_size_log: opts.dict_size_log,
                    dict_size_bytes: opts.dict_size_bytes,
                    force_v70: opts.force_v70,
                    dict_basis: None,
                    filters: opts.filters,
                },
                meta: MetadataSettings {
                    ctime: opts.save_ctime,
                    atime: opts.save_atime,
                    mtime: opts.save_mtime,
                    owner: opts.save_owner,
                    streams: opts.save_streams,
                    ignore_attributes: opts.ignore_attributes,
                    save_archive_metadata: opts.save_archive_metadata,
                    archive_metadata_time: opts.archive_metadata_time,
                    archive_metadata_base: opts.archive_metadata_base,
                    time_precision_seconds: opts.time_precision_seconds,
                    blake2: opts.blake2,
                },
                locator: LocatorState {
                    quick_open,
                    quick_open_auto,
                    quick_open_hit: false,
                    volume_data_run: 0,
                    offset_width,
                    quick_open_entries: Vec::new(),
                    qo_offset_field_pos: None,
                    main_header_start: None,
                    rr_offset_field_pos: None,
                },
                output: OutputState {
                    pending: None,
                    volume_size: opts.volume_sizes.first().copied().or(opts.volume_size),
                    volume_sizes: opts.volume_sizes.clone(),
                    recovery_ratio: None,
                    old_numbering: opts.old_numbering,
                    demote_single_volume: opts.demote_single_volume,
                    current_volume: 0,
                    bytes_written: 0,
                    rar13_header_pending: false,
                },
                append_volume_size: None,
            }),
        };
        Ok(archive)
    }

    // ── Progress ──────────────────────────────────────────────────────────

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

    /// Save (\(-ams\)) or drop the archive metadata record while appending.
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
        callback: Option<crate::write_progress::MemberProgressCallback>,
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

/// Replace `dest` with the contents of a temporary sibling filled by
/// `write_staged`: the bytes are flushed before the install, and a failed
/// install (or a failed fill) removes the temporary file, leaving `dest`
/// untouched. Used by the archive lock path, which must never leave a header
/// with a stale CRC at the archive path.
pub(crate) fn stage_file(
    dest: &Path,
    write_staged: impl FnOnce(&mut File) -> RarResult<()>,
    install: impl FnOnce(&Path, &Path) -> RarResult<()>,
) -> RarResult<()> {
    let (tmp_path, mut file) = create_temp(dest)?;
    let staged = (|| -> RarResult<()> {
        write_staged(&mut file)?;
        file.sync_all().map_err(RarError::Io)
    })();
    // Release the handle before installing: on Windows the replacement fails
    // while another handle still has the staged file open.
    drop(file);
    let installed = staged.and_then(|()| install(&tmp_path, dest));
    if installed.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    installed
}

/// Project the plain [`crate::options::CreateOptions`] struct onto the
impl Drop for RarArchive {
    fn drop(&mut self) {
        // Once finalization has been attempted, never re-enter it: a failed
        // or partial finalize may have left the stream mid-write, and a
        // retry would corrupt the archive. The caller already saw the error.
        if !self.finalize_started {
            let _ = self.close();
        }
        // `close` may have failed (or never been reached); remove any
        // staged files that were not committed so a failed or interrupted
        // write leaves no garbage behind and never a partial archive at
        // the final path. A read-only archive has no write context.
        if let Some(pending) = self.write.as_mut().and_then(|w| w.output.pending.take()) {
            pending.cleanup(self.volume_paths.len());
        }
    }
}
