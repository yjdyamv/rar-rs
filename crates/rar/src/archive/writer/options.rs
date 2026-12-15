//! Writer option types: [`WriterOptions`], [`AppendOptions`] and the
//! compression/solid/thread value types they use. Progress hooks are owned by
//! [`WriterHooks`] so the two option surfaces cannot drift apart.

use std::fmt;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use crate::archive::RarArchive;
use crate::error::{RarError, RarResult};
use crate::options::{CreateOptions, DictionarySize, FilterOptions, Password, SolidReset};
use crate::version::ArchiveVersion;

/// Shared progress slot so a [`WriterOptions`] value stays reusable and
/// cloneable; the engine consumes a plain `FnMut`.
type ProgressSlot = Arc<Mutex<Option<Box<dyn FnMut(u64, u64) + Send>>>>;
type MemberProgressSlot = Arc<Mutex<Option<crate::WriteMemberProgressCallback>>>;
type VolumeStartSlot = Arc<Mutex<Option<Box<dyn FnMut(u64) -> bool + Send>>>>;

/// Display/cancel hooks shared by [`WriterOptions`] and [`AppendOptions`],
/// lifted out of the options before option projection, then installed on the
/// engine once it exists.
#[derive(Clone, Default)]
pub(crate) struct WriterHooks {
    progress: Option<ProgressSlot>,
    member_progress: Option<MemberProgressSlot>,
    volume_start: Option<VolumeStartSlot>,
    cancel: Option<Arc<AtomicBool>>,
    progress_total: Option<u64>,
}

impl WriterHooks {
    pub(crate) fn take(&mut self) -> Self {
        std::mem::take(self)
    }

    pub(crate) fn install(self, archive: &mut RarArchive) {
        if let Some(flag) = self.cancel {
            archive.set_cancel_flag(Some(flag));
        }
        if let Some(slot) = self.progress {
            archive.set_progress_callback(Some(Box::new(move |done, total| {
                if let Ok(mut guard) = slot.lock()
                    && let Some(callback) = guard.as_mut()
                {
                    callback(done, total);
                }
            })));
        }
        if let Some(slot) = self.member_progress {
            archive.set_member_progress_callback(Some(Box::new(move |index, done, total| {
                if let Ok(mut guard) = slot.lock()
                    && let Some(callback) = guard.as_mut()
                {
                    callback(index, done, total);
                }
            })));
        }
        // The total lives on the progress tracker, so it can only be
        // installed once a tracker exists; setting it before the callbacks
        // above would be dropped on the floor.
        if let Some(total) = self.progress_total {
            archive.set_progress_total(total);
        }
        if let Some(slot) = self.volume_start {
            archive.set_volume_start_callback(Some(Box::new(move |number| {
                slot.lock()
                    .ok()
                    .and_then(|mut guard| guard.as_mut().map(|callback| callback(number)))
                    .unwrap_or(true)
            })));
        }
    }
}

/// A validated archive-member compression level in the range `0..=5`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CompressionLevel(u8);

impl CompressionLevel {
    /// Store input without compression.
    pub const STORE: Self = Self(0);
    /// Fastest compression.
    pub const FASTEST: Self = Self(1);
    /// Fast compression.
    pub const FAST: Self = Self(2);
    /// Normal compression, used by default.
    pub const NORMAL: Self = Self(3);
    /// Good compression.
    pub const GOOD: Self = Self(4);
    /// Best compression.
    pub const BEST: Self = Self(5);

    /// Return the numeric compression level.
    pub const fn get(self) -> u8 {
        self.0
    }
}

impl Default for CompressionLevel {
    fn default() -> Self {
        Self::NORMAL
    }
}

impl TryFrom<u8> for CompressionLevel {
    type Error = RarError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        if value <= Self::BEST.get() {
            Ok(Self(value))
        } else {
            Err(RarError::invalid_option(format!(
                "compression level must be in 0..=5, got {value}"
            )))
        }
    }
}

impl From<CompressionLevel> for u8 {
    fn from(level: CompressionLevel) -> Self {
        level.get()
    }
}

/// A per-archive compression thread count (`0` means automatic).
///
/// There is no fixed upper cap: the worker pool clamps to the host's
/// available parallelism.
///
/// Only consulted when the `parallel` feature is enabled; without it
/// compression stays sequential regardless of this value.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ThreadCount(usize);

impl ThreadCount {
    /// Select automatic worker-pool sizing.
    pub const AUTOMATIC: Self = Self(0);

    /// Return the configured thread count (`0` means automatic).
    pub const fn get(self) -> usize {
        self.0
    }
}

impl From<usize> for ThreadCount {
    fn from(value: usize) -> Self {
        // No upper cap: the worker pool clamps to the host's available
        // parallelism (see `parallel::build_pool`), so a count above the core
        // count is harmless rather than invalid.
        Self(value)
    }
}

impl From<ThreadCount> for usize {
    fn from(count: ThreadCount) -> Self {
        count.get()
    }
}

/// Controls whether and where solid compression chains are reset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SolidMode {
    /// Do not share compression state between members.
    #[default]
    Disabled,
    /// Keep one solid chain across the archive, including volume boundaries.
    Continuous,
    /// Reset the solid chain at every volume boundary.
    PerVolume,
    /// Reset the solid chain when the next member's extension changes.
    PerExtension,
}

/// Options used by [`ArchiveWriter::create_with`](crate::ArchiveWriter::create_with).
///
/// Fields are private to keep this additive API extensible. Builder calls do
/// not perform I/O; all cross-field validation runs before staging is opened,
/// and no validated combination is silently downgraded by the writer.
///
/// # Cloning
///
/// [`Clone`] copies the callback *handles*, not the closures: a clone made
/// after [`with_progress`](Self::with_progress),
/// [`with_member_progress`](Self::with_member_progress) or
/// [`with_volume_start`](Self::with_volume_start) observes the same sink.
/// Callbacks are `FnMut`, so they cannot be duplicated; clone before
/// installing callbacks when two writers need independent sinks.
#[derive(Clone)]
pub struct WriterOptions {
    pub(crate) compression: ArchiveVersion,
    pub(crate) solid_mode: SolidMode,
    // The format-validated subset is read by `archive::create`'s
    // `WriteOptionFlags`, which is the single seam both write surfaces use.
    pub(crate) quick_open: bool,
    pub(crate) quick_open_auto: bool,
    pub(crate) estimated_size: Option<u64>,
    pub(crate) blake2: bool,
    pub(crate) password: Option<Password>,
    pub(crate) encrypt_headers: bool,
    /// RAR5 KDF strength exponent for member/header encryption records.
    pub(crate) kdf_strength: u8,
    pub(crate) recovery_percent: Option<u8>,
    pub(crate) recovery_sectors: Option<u32>,
    pub(crate) recovery_volumes_percent: Option<u8>,
    pub(crate) recovery_volume_count: Option<u32>,
    pub(crate) volume_size: Option<u64>,
    pub(crate) volume_sizes: Vec<u64>,
    pub(crate) old_numbering: bool,
    pub(crate) dictionary_size: Option<DictionarySize>,
    /// RAR4 `-md` window as FHD bits (0 = 64 KiB … 6 = 4 MiB); `None` keeps the
    /// member-size default. Capped at the default and only valid for `-ma4`.
    pub(crate) rar4_dict_bits: Option<u8>,
    pub(crate) save_ctime: bool,
    pub(crate) save_atime: bool,
    pub(crate) time_precision_seconds: bool,
    pub(crate) save_mtime: bool,
    pub(crate) save_owner: bool,
    pub(crate) save_streams: bool,
    /// Store predefined attributes instead of the filesystem's (`-ai`).
    pub(crate) ignore_attributes: bool,
    /// Save the original archive name and creation time (`-ams`).
    pub(crate) save_archive_metadata: bool,
    /// Time to store in that record; `None` means "now".
    pub(crate) archive_metadata_time: Option<std::time::SystemTime>,
    pub(crate) archive_metadata_base: Option<String>,
    pub(crate) thread_count: Option<ThreadCount>,
    pub(crate) filters: FilterOptions,
    pub(crate) hooks: WriterHooks,
}

impl Default for WriterOptions {
    fn default() -> Self {
        Self {
            compression: ArchiveVersion::V50,
            solid_mode: SolidMode::Disabled,
            quick_open: false,
            quick_open_auto: false,
            estimated_size: None,
            blake2: false,
            password: None,
            encrypt_headers: false,
            kdf_strength: crate::options::DEFAULT_KDF_STRENGTH,
            recovery_percent: None,
            recovery_sectors: None,
            recovery_volumes_percent: None,
            recovery_volume_count: None,
            volume_size: None,
            volume_sizes: Vec::new(),
            old_numbering: false,
            dictionary_size: None,
            rar4_dict_bits: None,
            save_ctime: false,
            save_atime: false,
            time_precision_seconds: false,
            save_mtime: true,
            save_owner: false,
            save_streams: false,
            ignore_attributes: false,
            save_archive_metadata: false,
            archive_metadata_time: None,
            archive_metadata_base: None,
            thread_count: None,
            filters: FilterOptions::default(),
            hooks: WriterHooks::default(),
        }
    }
}

impl WriterOptions {
    /// Create default RAR5 writer options.
    pub fn new() -> Self {
        Self::default()
    }

    /// Select the member compression version. The container family follows
    /// the version: `v50`/`v70` write the RAR5 container, `v14` the DOS-era
    /// RAR 1.3/1.4 `RE~^` container (STORE/Unpack15, solid chains, comments,
    /// `-p` and old-style `.rar`/`.rNN` volumes), and `v15`/`v20`/`v29`
    /// write the legacy RAR 1.5–4.x container with per-member `unp_ver 15`/
    /// `20`/`29` (`-ma15` / `-ma2` / `-ma4`); none of the legacy formats
    /// take a configurable dictionary. Only writable versions are accepted —
    /// `v26` and `v36` are read-only and rejected at validation, never
    /// silently downgraded (see [`ArchiveVersion::is_writable`]).
    /// The owning v50/v70 policy lives in the private `format::rar5::create`
    /// module.
    #[must_use]
    pub fn compression(mut self, version: ArchiveVersion) -> Self {
        self.compression = version;
        self
    }

    /// Select solid compression behavior.
    #[must_use]
    pub fn solid_mode(mut self, mode: SolidMode) -> Self {
        self.solid_mode = mode;
        self
    }

    /// Enable or disable the RAR5 quick-open record.
    ///
    /// `true` writes the record for every volume. See
    /// [`Self::quick_open_automatic`] for WinRAR's default, which writes it
    /// only for volumes that carry a long data run.
    #[must_use]
    pub fn quick_open(mut self, enabled: bool) -> Self {
        self.quick_open = enabled;
        self
    }

    /// Write the quick-open record only when the volume earns it — WinRAR's
    /// default behaviour: a record appears iff one member's data run inside
    /// the volume is longer than 4096 bytes.
    ///
    /// The main header reserves the locator either way, so a volume that
    /// earns nothing keeps the zeroed quick-open offset WinRAR writes.
    /// Automatic mode wins over [`Self::quick_open`] (it decides per volume),
    /// so a caller that wants no record at all must leave both off or use
    /// `-qo-`'s spelling, which clears this flag too.
    #[must_use]
    pub fn quick_open_automatic(mut self, enabled: bool) -> Self {
        self.quick_open_auto = enabled;
        self
    }

    /// Supply the expected final archive size, so the main header's locator
    /// reserves its quick-open and recovery offset fields at the width WinRAR
    /// uses for an archive that size (3 / 4 / 5 / 6 bytes for estimates below
    /// 512 / 2^16 / 2^23). WinRAR derives that estimate from the planned
    /// member set before it writes the main header; without it rar-rs keeps
    /// its default preallocated 5-byte fields. RAR5 only; the value must be
    /// greater than zero. This changes bytes only (the offsets are patched in
    /// at close time either way).
    #[must_use]
    pub fn estimated_size(mut self, bytes: u64) -> Self {
        self.estimated_size = Some(bytes);
        self
    }

    /// Drop a previously configured size estimate (see [`Self::estimated_size`]).
    #[must_use]
    pub fn without_estimated_size(mut self) -> Self {
        self.estimated_size = None;
        self
    }

    /// Enable or disable BLAKE2sp member hashes.
    #[must_use]
    pub fn blake2(mut self, enabled: bool) -> Self {
        self.blake2 = enabled;
        self
    }

    /// Set the password used for member and optional header encryption.
    /// An empty password clears the password (same as no password).
    #[must_use]
    pub fn password(mut self, password: impl Into<Password>) -> Self {
        let password = password.into();
        self.password = (!password.is_empty()).then_some(password);
        self
    }

    /// Remove a previously configured password.
    #[must_use]
    pub fn without_password(mut self) -> Self {
        self.password = None;
        self
    }

    /// Enable or disable archive-header encryption.
    #[must_use]
    pub fn encrypt_headers(mut self, enabled: bool) -> Self {
        self.encrypt_headers = enabled;
        self
    }

    /// Set the RAR5 key-derivation strength: the KDF runs `2^strength`
    /// chained HMAC-SHA256 iterations per password guess, so every step doubles
    /// both the cost of a brute-force attack and the cost of opening the
    /// archive. Range `0..=24`; out-of-range values are rejected at
    /// validation.
    ///
    /// WinRAR writes 15 (32768 iterations) and offers no switch for it, which
    /// stays the default. The strength is a stored field, so a higher value
    /// stays readable by every RAR5 reader — WinRAR included. Only the RAR5
    /// container has the field; the legacy writers ignore it.
    #[must_use]
    pub fn kdf_strength(mut self, strength: u8) -> Self {
        self.kdf_strength = strength;
        self
    }

    /// Add an inline recovery record using the given percentage.
    ///
    /// With [`Self::volume_size`] every data volume carries its own record
    /// protecting that volume (WinRAR's `-rr` with `-v`), so it can be
    /// combined with `.rev` recovery volumes. Validation still rejects formats
    /// without recovery records (`v14`, and the RAR5-only fields on legacy
    /// writers) with `InvalidOption`.
    ///
    /// A `percent` of 0 asks for no record at all and stores nothing, matching
    /// WinRAR's `-rr0%` (it prints "Adjusting rr0% value to 0" and writes no
    /// record). Both records have a floor of one shard / two sectors, so
    /// storing 0 would otherwise produce a record the caller never asked for —
    /// or, for RAR5, fail the close with an invalid shard count.
    #[must_use]
    pub fn recovery_percent(mut self, percent: u8) -> Self {
        self.recovery_percent = (percent > 0).then_some(percent);
        self
    }

    /// Add an inline recovery record of exactly `sectors` parity sectors
    /// (WinRAR RAR4 `-rr<N>`; the RAR4 record's native unit). Mutually
    /// exclusive with [`Self::recovery_percent`]. RAR5 records are sized by
    /// percent only, so validation rejects this for a RAR5 writer. With
    /// [`Self::volume_size`] each volume gets its own `sectors`-sector record.
    #[must_use]
    pub fn recovery_sectors(mut self, sectors: u32) -> Self {
        self.recovery_sectors = Some(sectors);
        self
    }

    /// Create recovery volumes using a percentage of the data-volume count.
    #[must_use]
    pub fn recovery_volumes_percent(mut self, percent: u8) -> Self {
        self.recovery_volumes_percent = Some(percent);
        self
    }

    /// Create an exact number of recovery volumes.
    ///
    /// Requires [`Self::volume_size`] and cannot be combined with a
    /// recovery-volume percentage; refused for RAR 1.3/1.4 with
    /// `InvalidOption`.
    #[must_use]
    pub fn recovery_volume_count(mut self, count: u32) -> Self {
        self.recovery_volume_count = Some(count);
        self
    }

    /// Split output into data volumes of at most `bytes` bytes.
    #[must_use]
    pub fn volume_size(mut self, bytes: u64) -> Self {
        self.volume_size = Some(bytes);
        self
    }

    /// WinRAR's repeated `-v`: size volume 1 by the first entry, volume 2 by
    /// the second, and repeat the last entry for every later volume.
    #[must_use]
    pub fn volume_sizes(mut self, sizes: impl IntoIterator<Item = u64>) -> Self {
        self.volume_sizes = sizes.into_iter().collect();
        if let Some(first) = self.volume_sizes.first() {
            self.volume_size = Some(*first);
        }
        self
    }

    /// Request a RAR4 dictionary window, like WinRAR's `-md` on a `-ma4`
    /// archive, given as the fixed-width `FHD` window bits (`0` = 64 KiB …
    /// `6` = 4 MiB). The writer caps it at the window the largest member needs
    /// (so a larger request is a no-op) and bounds the encoder to it. Only
    /// meaningful for the legacy RAR4 container (`-ma4`).
    #[must_use]
    pub fn rar4_dictionary_bits(mut self, bits: u8) -> Self {
        self.rar4_dict_bits = Some(bits);
        self
    }

    /// Name a RAR4 volume set the old way (WinRAR `-vn`): `{base}.rar`,
    /// `{base}.r00`, … and no `MHD_NEWNUMBERING`, instead of the default
    /// zero-padded `{base}.partNN.rar` naming. Ignored by RAR 1.3/1.4 (always
    /// old naming) and RAR5 (single new naming).
    #[must_use]
    pub fn old_numbering(mut self, enabled: bool) -> Self {
        self.old_numbering = enabled;
        self
    }

    /// Set the requested compression dictionary size. On v50 compression a
    /// size above 4 GiB keeps the auto v50/v70 semantics (see
    /// [`DictionarySize`]); on v70 every member is v70 with this size
    /// (32 MiB when unset).
    #[must_use]
    pub fn dictionary_size(mut self, size: DictionarySize) -> Self {
        self.dictionary_size = Some(size);
        self
    }

    /// Save creation/change timestamps in member metadata.
    #[must_use]
    pub fn save_ctime(mut self, enabled: bool) -> Self {
        self.save_ctime = enabled;
        self
    }

    /// Save access timestamps in member metadata.
    #[must_use]
    pub fn save_atime(mut self, enabled: bool) -> Self {
        self.save_atime = enabled;
        self
    }

    /// Store timestamps at one-second precision when enabled.
    #[must_use]
    pub fn time_precision_seconds(mut self, enabled: bool) -> Self {
        self.time_precision_seconds = enabled;
        self
    }

    /// Save modification timestamps in member metadata.
    #[must_use]
    pub fn save_mtime(mut self, enabled: bool) -> Self {
        self.save_mtime = enabled;
        self
    }

    /// Save Unix owner/group metadata when supported.
    #[must_use]
    pub fn save_owner(mut self, enabled: bool) -> Self {
        self.save_owner = enabled;
        self
    }

    /// Store predefined attributes instead of the filesystem's (`-ai`).
    #[must_use]
    pub fn ignore_attributes(mut self, enabled: bool) -> Self {
        self.ignore_attributes = enabled;
        self
    }

    /// Save the archive's original name and creation time (`-ams`).
    #[must_use]
    pub fn save_archive_metadata(mut self, enabled: bool) -> Self {
        self.save_archive_metadata = enabled;
        self
    }

    /// Store `time` in the archive metadata record instead of "now".
    #[must_use]
    pub fn archive_metadata_time(mut self, time: Option<std::time::SystemTime>) -> Self {
        self.archive_metadata_time = time;
        self
    }

    /// Name recorded by `-ams` when it differs from the writer's path, as it
    /// does for a staged volume set that is rebuilt under a temporary name.
    pub fn archive_metadata_base(mut self, name: Option<String>) -> Self {
        self.archive_metadata_base = name;
        self
    }

    /// Save NTFS alternate data streams when supported.
    #[must_use]
    pub fn save_streams(mut self, enabled: bool) -> Self {
        self.save_streams = enabled;
        self
    }

    /// Set the compression filter policy (WinRAR's `-mc`): automatic,
    /// disabled or forced delta / x86 filters.
    #[must_use]
    pub fn filters(mut self, filters: FilterOptions) -> Self {
        self.filters = filters;
        self
    }

    /// Set a per-archive compression thread count (requires the `parallel`
    /// feature; otherwise compression stays sequential). The count bounds the
    /// whole archive: the batch wave that runs independent members and the
    /// slices a single member fans out into share one pool, so a member never
    /// adds workers beyond this budget.
    #[must_use]
    pub fn thread_count(mut self, count: ThreadCount) -> Self {
        self.thread_count = Some(count);
        self
    }

    /// Install an aggregate write-progress callback, mirroring
    /// [`crate::ExtractOptions::with_progress`]. With the `parallel` feature
    /// the callback fires from compression workers, so it must be cheap and
    /// must not block on the writer.
    #[must_use]
    pub fn with_progress(mut self, progress: impl FnMut(u64, u64) + Send + 'static) -> Self {
        self.hooks.progress = Some(Arc::new(Mutex::new(Some(Box::new(progress)))));
        self
    }

    /// Install a per-member progress callback: `(batch_index, done, total)`,
    /// mirroring [`crate::ExtractOptions::with_member_progress`]. Fires out of
    /// order for parallel compression and for zero-byte members.
    #[must_use]
    pub fn with_member_progress(
        mut self,
        progress: impl FnMut(usize, u64, u64) + Send + 'static,
    ) -> Self {
        self.hooks.member_progress = Some(Arc::new(Mutex::new(Some(Box::new(progress)))));
        self
    }

    /// Install a cooperative cancel flag, mirroring
    /// [`crate::ExtractOptions::with_cancel`]. The writer checks it between
    /// compression chunks.
    #[must_use]
    pub fn with_cancel(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.hooks.cancel = Some(cancel);
        self
    }

    /// Install the `-vp` hook: called with the 1-based number of the next
    /// volume before it is written; returning `false` cancels the volume set.
    #[must_use]
    pub fn with_volume_start(mut self, prompt: impl FnMut(u64) -> bool + Send + 'static) -> Self {
        self.hooks.volume_start = Some(Arc::new(Mutex::new(Some(Box::new(prompt)))));
        self
    }

    /// Override the progress denominator. By default it is the sum of the
    /// batch's member sizes; an explicit override always wins over that
    /// automatic sum.
    #[must_use]
    pub fn with_progress_total(mut self, total: u64) -> Self {
        self.hooks.progress_total = Some(total);
        self
    }

    pub(crate) fn validate(&self) -> RarResult<()> {
        if let Some(channels) = self.filters.delta_channels
            && !(1..=31).contains(&channels)
        {
            return Err(RarError::invalid_option(format!(
                "delta filter channels must be in 1..=31, got {channels}"
            )));
        }
        if let Some(bits) = self.rar4_dict_bits
            && bits > 6
        {
            return Err(RarError::invalid_option(format!(
                "RAR4 dictionary bits must be in 0..=6, got {bits}"
            )));
        }
        // The combination rules live in `options` so the plain
        // `CreateOptions` struct rejects exactly the same set: a validated
        // typed option must never be silently dropped or clamped.
        crate::options::validate_combinations(crate::options::CombinationRules {
            encrypt_headers: self.encrypt_headers,
            password: self.password.as_deref(),
            kdf_strength: self.kdf_strength,
            recovery_percent: self.recovery_percent,
            recovery_sectors: self.recovery_sectors,
            recovery_volumes_percent: self.recovery_volumes_percent,
            recovery_volume_count: self.recovery_volume_count,
            volume_size: self.volume_size,
        })?;
        crate::options::require_writable_version(self.compression)?;
        crate::options::validate_locator_estimate(self.estimated_size, self.compression)?;
        let solid_reset = match self.solid_mode {
            SolidMode::PerVolume => SolidReset::PerVolume,
            SolidMode::PerExtension => SolidReset::PerExtension,
            SolidMode::Disabled | SolidMode::Continuous => SolidReset::Continuous,
        };
        crate::options::validate_solid_reset(self.compression, solid_reset)?;
        if self.compression.is_rar13_to40() {
            crate::archive::create::validate_write_options(
                self.compression,
                &crate::archive::create::WriteOptionFlags::from_writer(self),
            )?;
        }
        // A v50 archive accepts every dictionary size; sizes above 4 GiB
        // keep WinRAR's auto semantics (see [`Self::into_legacy`]) instead of
        // being downgraded or rejected.
        Ok(())
    }

    pub(crate) fn into_legacy(self) -> RarResult<CreateOptions> {
        self.validate()?;
        let (solid, solid_reset) = match self.solid_mode {
            SolidMode::Disabled => (false, SolidReset::Continuous),
            SolidMode::Continuous => (true, SolidReset::Continuous),
            SolidMode::PerVolume => (true, SolidReset::PerVolume),
            SolidMode::PerExtension => (true, SolidReset::PerExtension),
        };
        // Dictionary mapping is owned by the RAR5 format module (the legacy
        // v29 pipeline takes no dictionary; validation above refuses one).
        let v70 = self.compression == ArchiveVersion::V70;
        let (dictionary_log, dictionary_bytes) = if self.compression.is_rar13_to40() {
            (None, None)
        } else {
            crate::archive::create::rar5_dictionary_fields(v70, self.dictionary_size)
        };

        Ok(CreateOptions {
            compression: self.compression,
            solid,
            solid_reset,
            quick_open: self.quick_open,
            quick_open_auto: self.quick_open_auto,
            estimated_size: self.estimated_size,
            blake2: self.blake2,
            password: self.password,
            encrypt_headers: self.encrypt_headers,
            kdf_strength: self.kdf_strength,
            recovery_percent: self.recovery_percent,
            recovery_sectors: self.recovery_sectors,
            recovery_volumes_percent: self.recovery_volumes_percent,
            recovery_volume_count: self.recovery_volume_count,
            volume_size: self.volume_size,
            volume_sizes: self.volume_sizes.clone(),
            old_numbering: self.old_numbering,
            demote_single_volume: true,
            dict_size_log: dictionary_log,
            dict_size_bytes: dictionary_bytes,
            rar4_dict_bits: self.rar4_dict_bits,
            force_v70: self.compression == ArchiveVersion::V70,
            filters: self.filters,
            save_ctime: self.save_ctime,
            save_atime: self.save_atime,
            time_precision_seconds: self.time_precision_seconds,
            save_mtime: self.save_mtime,
            save_owner: self.save_owner,
            save_streams: self.save_streams,
            ignore_attributes: self.ignore_attributes,
            save_archive_metadata: self.save_archive_metadata,
            archive_metadata_time: self.archive_metadata_time,
            archive_metadata_base: self.archive_metadata_base,
            threads: self.thread_count.map(ThreadCount::get),
        })
    }
}

impl fmt::Debug for WriterOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WriterOptions")
            .field("compression", &self.compression)
            .field("solid_mode", &self.solid_mode)
            .field("quick_open", &self.quick_open)
            .field("quick_open_auto", &self.quick_open_auto)
            .field("blake2", &self.blake2)
            .field("password", &self.password)
            .field("encrypt_headers", &self.encrypt_headers)
            .field("kdf_strength", &self.kdf_strength)
            .field("recovery_percent", &self.recovery_percent)
            .field("recovery_volumes_percent", &self.recovery_volumes_percent)
            .field("recovery_volume_count", &self.recovery_volume_count)
            .field("volume_size", &self.volume_size)
            .field("volume_sizes", &self.volume_sizes)
            .field("old_numbering", &self.old_numbering)
            .field("dictionary_size", &self.dictionary_size)
            .field("save_ctime", &self.save_ctime)
            .field("save_atime", &self.save_atime)
            .field("time_precision_seconds", &self.time_precision_seconds)
            .field("save_mtime", &self.save_mtime)
            .field("save_owner", &self.save_owner)
            .field("save_streams", &self.save_streams)
            .field("thread_count", &self.thread_count)
            .finish()
    }
}

/// Options used by [`ArchiveWriter::append_with`](crate::ArchiveWriter::append_with).
///
/// Like [`WriterOptions`], cloning copies callback handles rather than the
/// closures; clone before installing callbacks when two appends need
/// independent sinks.
#[derive(Clone)]
pub struct AppendOptions {
    pub(crate) password: Option<Password>,
    pub(crate) dictionary_size: Option<DictionarySize>,
    pub(crate) thread_count: Option<ThreadCount>,
    pub(crate) volume_size: Option<u64>,
    pub(crate) save_archive_metadata: bool,
    pub(crate) save_ctime: bool,
    pub(crate) save_atime: bool,
    pub(crate) save_mtime: bool,
    pub(crate) time_precision_seconds: bool,
    pub(crate) hooks: WriterHooks,
}

impl Default for AppendOptions {
    fn default() -> Self {
        Self {
            password: None,
            dictionary_size: None,
            thread_count: None,
            volume_size: None,
            save_archive_metadata: false,
            save_ctime: false,
            save_atime: false,
            save_mtime: true,
            time_precision_seconds: false,
            hooks: WriterHooks::default(),
        }
    }
}

impl AppendOptions {
    /// Create append options without a password or per-archive overrides.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the password used to open and append encrypted archives.
    /// An empty password clears the password (same as no password).
    #[must_use]
    pub fn password(mut self, password: impl Into<Password>) -> Self {
        let password = password.into();
        self.password = (!password.is_empty()).then_some(password);
        self
    }

    /// Remove a previously configured password.
    #[must_use]
    pub fn without_password(mut self) -> Self {
        self.password = None;
        self
    }

    /// Set the requested dictionary size for newly appended members.
    #[must_use]
    pub fn dictionary_size(mut self, size: DictionarySize) -> Self {
        self.dictionary_size = Some(size);
        self
    }

    /// Set a per-archive compression thread count (requires the `parallel`
    /// feature; otherwise compression stays sequential). The count bounds the
    /// whole archive, including the slices one member fans out into.
    #[must_use]
    pub fn thread_count(mut self, count: ThreadCount) -> Self {
        self.thread_count = Some(count);
        self
    }

    /// Install an aggregate write-progress callback; see
    /// [`WriterOptions::with_progress`].
    #[must_use]
    pub fn with_progress(mut self, progress: impl FnMut(u64, u64) + Send + 'static) -> Self {
        self.hooks.progress = Some(Arc::new(Mutex::new(Some(Box::new(progress)))));
        self
    }

    /// Install a per-member progress callback; see
    /// [`WriterOptions::with_member_progress`].
    #[must_use]
    pub fn with_member_progress(
        mut self,
        progress: impl FnMut(usize, u64, u64) + Send + 'static,
    ) -> Self {
        self.hooks.member_progress = Some(Arc::new(Mutex::new(Some(Box::new(progress)))));
        self
    }

    /// Install a cooperative cancel flag; see [`WriterOptions::with_cancel`].
    #[must_use]
    pub fn with_cancel(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.hooks.cancel = Some(cancel);
        self
    }

    /// Install the `-vp` volume-start hook; see
    /// [`WriterOptions::with_volume_start`].
    #[must_use]
    pub fn with_volume_start(mut self, prompt: impl FnMut(u64) -> bool + Send + 'static) -> Self {
        self.hooks.volume_start = Some(Arc::new(Mutex::new(Some(Box::new(prompt)))));
        self
    }

    /// Override the progress denominator; see
    /// [`WriterOptions::with_progress_total`].
    #[must_use]
    pub fn with_progress_total(mut self, total: u64) -> Self {
        self.hooks.progress_total = Some(total);
        self
    }

    /// Save the archive name and creation time (`-ams`) in every volume's
    /// main header while the append rewrites the set.
    #[must_use]
    pub fn save_archive_metadata(mut self, enabled: bool) -> Self {
        self.save_archive_metadata = enabled;
        self
    }

    /// Save the creation time (`-tsc`) in the appended members' headers.
    #[must_use]
    pub fn save_ctime(mut self, enabled: bool) -> Self {
        self.save_ctime = enabled;
        self
    }

    /// Save the last access time (`-tsa`) in the appended members' headers.
    #[must_use]
    pub fn save_atime(mut self, enabled: bool) -> Self {
        self.save_atime = enabled;
        self
    }

    /// Save the modification time (`-tsm`). Defaults to enabled, matching
    /// [`WriterOptions`].
    #[must_use]
    pub fn save_mtime(mut self, enabled: bool) -> Self {
        self.save_mtime = enabled;
        self
    }

    /// Store timestamps at whole-second precision (`-ts...1`).
    #[must_use]
    pub fn time_precision_seconds(mut self, enabled: bool) -> Self {
        self.time_precision_seconds = enabled;
        self
    }

    /// Reshape the archive into a multi-volume set of `bytes` bytes (WinRAR
    /// `-v` on an existing archive, which the official tools refuse). A
    /// single-volume archive becomes a set; an existing set is rebuilt at the
    /// new size. `None` (the default) keeps the archive's own shape.
    #[must_use]
    pub fn volume_size(mut self, bytes: u64) -> Self {
        self.volume_size = Some(bytes);
        self
    }
}

impl fmt::Debug for AppendOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppendOptions")
            .field("password", &self.password)
            .field("dictionary_size", &self.dictionary_size)
            .field("thread_count", &self.thread_count)
            .field("volume_size", &self.volume_size)
            .field("save_archive_metadata", &self.save_archive_metadata)
            .field("save_ctime", &self.save_ctime)
            .field("save_atime", &self.save_atime)
            .field("save_mtime", &self.save_mtime)
            .field("time_precision_seconds", &self.time_precision_seconds)
            .finish()
    }
}
