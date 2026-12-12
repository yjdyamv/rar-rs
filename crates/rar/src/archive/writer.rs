//! Typed, transactional archive writer built on the legacy `RarArchive`
//! implementation.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use super::{BatchEntry, RarArchive};
use crate::error::{RarError, RarResult};
use crate::options::{CreateOptions, DictionarySize, FilterOptions, Password, SolidReset};
use crate::version::ArchiveVersion;

/// Shared progress slot so a [`WriterOptions`] value stays reusable and
/// cloneable; the engine consumes a plain `FnMut`.
type ProgressSlot = Arc<Mutex<Option<Box<dyn FnMut(u64, u64) + Send>>>>;
type MemberProgressSlot = Arc<Mutex<Option<crate::write_progress::MemberProgressCallback>>>;
type VolumeStartSlot = Arc<Mutex<Option<Box<dyn FnMut(u64) -> bool + Send>>>>;

/// Display/cancel hooks lifted out of the options before they are consumed by
/// option projection, then installed on the engine once it exists.
struct WriterHooks {
    progress: Option<ProgressSlot>,
    member_progress: Option<MemberProgressSlot>,
    volume_start: Option<VolumeStartSlot>,
    cancel: Option<Arc<AtomicBool>>,
    progress_total: Option<u64>,
}

impl WriterHooks {
    fn take(options: &mut WriterOptions) -> Self {
        Self {
            progress: options.progress.take(),
            member_progress: options.member_progress.take(),
            volume_start: options.volume_start.take(),
            cancel: options.cancel.take(),
            progress_total: options.progress_total.take(),
        }
    }

    fn take_append(options: &mut AppendOptions) -> Self {
        Self {
            progress: options.progress.take(),
            member_progress: options.member_progress.take(),
            volume_start: options.volume_start.take(),
            cancel: options.cancel.take(),
            progress_total: options.progress_total.take(),
        }
    }

    fn install(self, archive: &mut RarArchive) {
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

impl TryFrom<usize> for ThreadCount {
    type Error = RarError;

    fn try_from(value: usize) -> Result<Self, Self::Error> {
        // No upper cap: the worker pool clamps to the host's available
        // parallelism (see `parallel::build_pool`), so a count above the core
        // count is harmless rather than invalid.
        Ok(Self(value))
    }
}

/// Controls whether and where solid compression chains are reset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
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

/// Options used by [`ArchiveWriter::create_with`].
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
    compression: ArchiveVersion,
    solid_mode: SolidMode,
    // The format-validated subset is read by `archive::create`'s
    // `WriteOptionFlags`, which is the single seam both write surfaces use.
    pub(super) quick_open: bool,
    pub(super) quick_open_auto: bool,
    pub(super) estimated_size: Option<u64>,
    pub(super) blake2: bool,
    password: Option<Password>,
    pub(super) encrypt_headers: bool,
    /// RAR5 KDF strength exponent for member/header encryption records.
    kdf_strength: u8,
    pub(super) recovery_percent: Option<u8>,
    pub(super) recovery_sectors: Option<u32>,
    pub(super) recovery_volumes_percent: Option<u8>,
    pub(super) recovery_volume_count: Option<u32>,
    volume_size: Option<u64>,
    volume_sizes: Vec<u64>,
    pub(super) old_numbering: bool,
    pub(super) dictionary_size: Option<DictionarySize>,
    /// RAR4 `-md` window as FHD bits (0 = 64 KiB … 6 = 4 MiB); `None` keeps the
    /// member-size default. Capped at the default and only valid for `-ma4`.
    pub(super) rar4_dict_bits: Option<u8>,
    save_ctime: bool,
    save_atime: bool,
    time_precision_seconds: bool,
    save_mtime: bool,
    pub(super) save_owner: bool,
    pub(super) save_streams: bool,
    /// Store predefined attributes instead of the filesystem's (`-ai`).
    pub(super) ignore_attributes: bool,
    /// Save the original archive name and creation time (`-ams`).
    pub(super) save_archive_metadata: bool,
    /// Time to store in that record; `None` means "now".
    pub(super) archive_metadata_time: Option<std::time::SystemTime>,
    pub(super) archive_metadata_base: Option<String>,
    thread_count: Option<ThreadCount>,
    filters: FilterOptions,
    progress: Option<ProgressSlot>,
    member_progress: Option<MemberProgressSlot>,
    volume_start: Option<VolumeStartSlot>,
    cancel: Option<Arc<AtomicBool>>,
    progress_total: Option<u64>,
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
            progress: None,
            member_progress: None,
            volume_start: None,
            cancel: None,
            progress_total: None,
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
    #[must_use]
    pub fn password(mut self, password: impl Into<Password>) -> Self {
        self.password = Some(password.into());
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
    /// feature; otherwise compression stays sequential).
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
        self.progress = Some(Arc::new(Mutex::new(Some(Box::new(progress)))));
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
        self.member_progress = Some(Arc::new(Mutex::new(Some(Box::new(progress)))));
        self
    }

    /// Install a cooperative cancel flag, mirroring
    /// [`crate::ExtractOptions::with_cancel`]. The writer checks it between
    /// compression chunks.
    #[must_use]
    pub fn with_cancel(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = Some(cancel);
        self
    }

    /// Install the `-vp` hook: called with the 1-based number of the next
    /// volume before it is written; returning `false` cancels the volume set.
    #[must_use]
    pub fn with_volume_start(mut self, prompt: impl FnMut(u64) -> bool + Send + 'static) -> Self {
        self.volume_start = Some(Arc::new(Mutex::new(Some(Box::new(prompt)))));
        self
    }

    /// Override the progress denominator. By default it is the sum of the
    /// batch's member sizes; an explicit override always wins over that
    /// automatic sum.
    #[must_use]
    pub fn with_progress_total(mut self, total: u64) -> Self {
        self.progress_total = Some(total);
        self
    }

    fn validate(&self) -> RarResult<()> {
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
        if self.compression.is_legacy() || self.compression.is_rar13() {
            super::create::validate_write_options(
                self.compression,
                &super::create::WriteOptionFlags::from_writer(self),
            )?;
        }
        // A v50 archive accepts every dictionary size; sizes above 4 GiB
        // keep WinRAR's auto semantics (see [`Self::into_legacy`]) instead of
        // being downgraded or rejected.
        Ok(())
    }

    fn into_legacy(self) -> RarResult<CreateOptions> {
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
        let (dictionary_log, dictionary_bytes) = if self.compression.is_legacy() {
            (None, None)
        } else {
            super::create::rar5_dictionary_fields(v70, self.dictionary_size)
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

/// Options used by [`ArchiveWriter::append_with`].
///
/// Like [`WriterOptions`], cloning copies callback handles rather than the
/// closures; clone before installing callbacks when two appends need
/// independent sinks.
#[derive(Clone)]
pub struct AppendOptions {
    password: Option<Password>,
    dictionary_size: Option<DictionarySize>,
    thread_count: Option<ThreadCount>,
    volume_size: Option<u64>,
    save_archive_metadata: bool,
    save_ctime: bool,
    save_atime: bool,
    save_mtime: bool,
    time_precision_seconds: bool,
    progress: Option<ProgressSlot>,
    member_progress: Option<MemberProgressSlot>,
    volume_start: Option<VolumeStartSlot>,
    cancel: Option<Arc<AtomicBool>>,
    progress_total: Option<u64>,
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
            progress: None,
            member_progress: None,
            volume_start: None,
            cancel: None,
            progress_total: None,
        }
    }
}

impl AppendOptions {
    /// Create append options without a password or per-archive overrides.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the password used to open and append encrypted archives.
    #[must_use]
    pub fn password(mut self, password: impl Into<Password>) -> Self {
        self.password = Some(password.into());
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
    /// feature; otherwise compression stays sequential).
    #[must_use]
    pub fn thread_count(mut self, count: ThreadCount) -> Self {
        self.thread_count = Some(count);
        self
    }

    /// Install an aggregate write-progress callback; see
    /// [`WriterOptions::with_progress`].
    #[must_use]
    pub fn with_progress(mut self, progress: impl FnMut(u64, u64) + Send + 'static) -> Self {
        self.progress = Some(Arc::new(Mutex::new(Some(Box::new(progress)))));
        self
    }

    /// Install a per-member progress callback; see
    /// [`WriterOptions::with_member_progress`].
    #[must_use]
    pub fn with_member_progress(
        mut self,
        progress: impl FnMut(usize, u64, u64) + Send + 'static,
    ) -> Self {
        self.member_progress = Some(Arc::new(Mutex::new(Some(Box::new(progress)))));
        self
    }

    /// Install a cooperative cancel flag; see [`WriterOptions::with_cancel`].
    #[must_use]
    pub fn with_cancel(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = Some(cancel);
        self
    }

    /// Install the `-vp` volume-start hook; see
    /// [`WriterOptions::with_volume_start`].
    #[must_use]
    pub fn with_volume_start(mut self, prompt: impl FnMut(u64) -> bool + Send + 'static) -> Self {
        self.volume_start = Some(Arc::new(Mutex::new(Some(Box::new(prompt)))));
        self
    }

    /// Override the progress denominator; see
    /// [`WriterOptions::with_progress_total`].
    #[must_use]
    pub fn with_progress_total(mut self, total: u64) -> Self {
        self.progress_total = Some(total);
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

/// Per-entry options used by typed writer add methods.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EntryWriteOptions {
    compression_level: CompressionLevel,
}

impl EntryWriteOptions {
    /// Create options using [`CompressionLevel::NORMAL`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Select the member's compression level.
    #[must_use]
    pub fn compression_level(mut self, level: CompressionLevel) -> Self {
        self.compression_level = level;
        self
    }

    /// Return the configured compression level.
    pub const fn level(self) -> CompressionLevel {
        self.compression_level
    }
}

/// One borrowed entry to add with [`ArchiveWriter::add_batch`].
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum WriteEntry<'a> {
    /// In-memory bytes stored under `name`.
    Bytes {
        /// Archive member name.
        name: &'a str,
        /// Raw member data.
        data: &'a [u8],
        /// Per-entry write options.
        options: EntryWriteOptions,
    },
    /// A file or recursively traversed directory from disk.
    File {
        /// Source filesystem path.
        path: &'a Path,
        /// Optional archive member name override.
        name: Option<&'a str>,
        /// Per-entry write options.
        options: EntryWriteOptions,
    },
    /// A directory header without recursive traversal.
    Directory {
        /// Source filesystem directory used for metadata.
        path: &'a Path,
        /// Optional archive name override; the basename is used when omitted.
        name: Option<&'a str>,
    },
}

/// Paths produced by a successfully committed writer transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriteReport {
    volume_paths: Vec<PathBuf>,
}

impl WriteReport {
    /// Return every final data-volume path in volume order.
    pub fn volume_paths(&self) -> &[PathBuf] {
        &self.volume_paths
    }

    /// Consume the report and return every final data-volume path.
    pub fn into_volume_paths(self) -> Vec<PathBuf> {
        self.volume_paths
    }

    /// Return the primary archive path (the first data volume).
    pub fn primary_path(&self) -> &Path {
        self.volume_paths
            .first()
            .expect("a completed archive always has a data-volume path")
    }
}

/// A role-specific archive writer with explicit transactional commit.
///
/// Dropping this type aborts the transaction and removes staging files. Any
/// failed add operation also aborts and poisons the writer; only [`Self::finish`]
/// can commit output to final paths.
pub struct ArchiveWriter {
    archive: Option<RarArchive>,
}

impl std::fmt::Debug for ArchiveWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArchiveWriter")
            .field(
                "path",
                &self.archive.as_ref().map(|archive| archive.path.as_path()),
            )
            .field(
                "entries",
                &self.archive.as_ref().map(|archive| archive.entries.len()),
            )
            .finish_non_exhaustive()
    }
}

// The typed writer role delegates to the legacy `RarArchive` engine
// (create, add*, close). The engine is doc-hidden compat surface (ADR 0006);
// the delegation seam and this module are the supported API.
impl ArchiveWriter {
    /// Begin creating an archive with default [`WriterOptions`].
    pub fn create(path: impl AsRef<Path>) -> RarResult<Self> {
        Self::create_with(path, WriterOptions::default())
    }

    /// Validate options and begin creating an archive.
    pub fn create_with(path: impl AsRef<Path>, mut options: WriterOptions) -> RarResult<Self> {
        let hooks = WriterHooks::take(&mut options);
        let legacy = options.into_legacy()?;
        let mut archive = RarArchive::create_with_options(path, legacy)?;
        hooks.install(&mut archive);
        Ok(Self {
            archive: Some(archive),
        })
    }

    /// Begin appending to an existing single-volume archive (RAR5, or the
    /// legacy RAR 1.5–4.x container through its append path) with default
    /// [`AppendOptions`]. A multi-volume set is rebuilt whole; see
    /// [`Self::append_with`].
    pub fn append(path: impl AsRef<Path>) -> RarResult<Self> {
        Self::append_with(path, AppendOptions::default())
    }

    /// Validate options and begin appending to an existing archive. Works for
    /// single-volume RAR5 and legacy RAR4 containers; a multi-volume set is
    /// rebuilt as a whole set (every member copied verbatim into fresh
    /// volumes). [`AppendOptions::volume_size`] reshapes the archive into a set
    /// of the requested size.
    pub fn append_with(path: impl AsRef<Path>, mut options: AppendOptions) -> RarResult<Self> {
        let hooks = WriterHooks::take_append(&mut options);
        let mut archive = RarArchive::open_append_options(
            path,
            options.password.as_deref().unwrap_or(""),
            options.volume_size,
            options.save_archive_metadata,
            options.save_ctime,
            options.save_atime,
            options.save_mtime,
            options.time_precision_seconds,
        )?;
        let configure = (|| {
            if let Some(size) = options.dictionary_size {
                archive.set_dictionary(
                    size.rar5_log(),
                    size.rar5_log().is_none().then_some(size.bytes()),
                )?;
            }
            if let Some(count) = options.thread_count {
                archive.set_compression_threads(Some(count.get()))?;
            }
            Ok(())
        })();
        if let Err(error) = configure {
            archive.abort();
            return Err(error);
        }
        hooks.install(&mut archive);
        Ok(Self {
            archive: Some(archive),
        })
    }

    /// Add a filesystem path, recursively traversing directories.
    pub fn add_path(
        &mut self,
        path: impl AsRef<Path>,
        options: EntryWriteOptions,
    ) -> RarResult<()> {
        self.apply(|archive| archive.add(path, options.level().get()))
    }

    /// Add a filesystem path under a custom archive name.
    pub fn add_path_as(
        &mut self,
        path: impl AsRef<Path>,
        name: &str,
        options: EntryWriteOptions,
    ) -> RarResult<()> {
        self.apply(|archive| archive.add_as(path, name, options.level().get()))
    }

    /// Add in-memory bytes under an archive member name.
    pub fn add_bytes(
        &mut self,
        name: &str,
        data: &[u8],
        options: EntryWriteOptions,
    ) -> RarResult<()> {
        self.apply(|archive| archive.add_bytes(name, data, options.level().get()))
    }

    /// Add a directory header without recursively adding its children.
    pub fn add_directory(&mut self, path: impl AsRef<Path>, name: &str) -> RarResult<()> {
        self.apply(|archive| archive.add_directory_only(path, name))
    }

    /// Add a link/copy redirect member (Unix or Windows symlink, junction,
    /// hardlink, or file copy) whose payload is a reference to another
    /// member. Mirrors the legacy `RarArchive::add_redirect`; callers add
    /// redirects after their data members, preserving archive order.
    pub fn add_redirect(&mut self, name: &str, redir_type: u64, target: &str) -> RarResult<()> {
        self.apply(|archive| archive.add_redirect(name, redir_type, target))
    }

    /// Add a redirect member carrying the link's modification time (WinRAR
    /// stores it like a regular member's; `mtime_ns` adds the high-precision
    /// FILE_TIME extra record when non-zero).
    pub fn add_redirect_with_time(
        &mut self,
        name: &str,
        redir_type: u64,
        target: &str,
        mtime: u32,
        mtime_ns: Option<u32>,
    ) -> RarResult<()> {
        self.apply(|archive| {
            archive.add_redirect_with_time(name, redir_type, target, 0, mtime, mtime_ns)
        })
    }

    /// [`Self::add_redirect_with_time`] with an explicit declared size: WinRAR
    /// records a hard-link member's unpacked size as the target file's size
    /// (symlinks/junctions keep 0).
    pub fn add_redirect_with_time_and_size(
        &mut self,
        name: &str,
        redir_type: u64,
        target: &str,
        size: u64,
        mtime: u32,
        mtime_ns: Option<u32>,
    ) -> RarResult<()> {
        self.apply(|archive| {
            archive.add_redirect_with_time(name, redir_type, target, size, mtime, mtime_ns)
        })
    }

    /// Queue the archive comment written ahead of every member. Supported by
    /// the legacy RAR4 and RAR 1.3/1.4 create paths (their comment precedes
    /// the first member header); RAR5 comments are attached after creation
    /// through the editor role.
    pub fn set_archive_comment(&mut self, comment: Option<Vec<u8>>) -> RarResult<()> {
        self.apply(|archive| {
            if !archive.is_legacy() {
                return Err(RarError::unsupported(
                    "archive comments must be queued before creation for RAR4/RAR 1.3/1.4; \
                     use the editor for RAR5",
                ));
            }
            archive.set_rar4_writer_comment(comment);
            Ok(())
        })
    }

    /// Add borrowed entries in order, preserving duplicate names.
    pub fn add_batch(&mut self, entries: &[WriteEntry<'_>]) -> RarResult<()> {
        let legacy: Vec<_> = entries
            .iter()
            .map(|entry| match *entry {
                WriteEntry::Bytes {
                    name,
                    data,
                    options,
                } => BatchEntry::Bytes {
                    name,
                    data,
                    level: options.level().get(),
                },
                WriteEntry::File {
                    path,
                    name,
                    options,
                } => BatchEntry::File {
                    path,
                    name,
                    level: options.level().get(),
                },
                WriteEntry::Directory { path, name } => BatchEntry::Directory { path, name },
            })
            .collect();
        self.apply(|archive| archive.add_batch(&legacy))
    }

    /// Install or clear a caller-owned cancellation flag.
    pub fn set_cancel_flag(&mut self, flag: Option<Arc<AtomicBool>>) -> RarResult<()> {
        self.with_archive(|archive| archive.set_cancel_flag(flag))
    }

    /// Install or clear the write-progress callback.
    pub fn set_progress_callback(
        &mut self,
        callback: Option<Box<dyn FnMut(u64, u64) + Send>>,
    ) -> RarResult<()> {
        self.with_archive(|archive| archive.set_progress_callback(callback))
    }

    /// Install the `-vp` hook: called with the 1-based number of the next
    /// volume right before a multi-volume write starts it.
    pub fn set_volume_start_callback(
        &mut self,
        callback: Option<Box<dyn FnMut(u64) -> bool + Send>>,
    ) -> RarResult<()> {
        self.with_archive(|archive| archive.set_volume_start_callback(callback))
    }

    /// Override the progress callback's total input-byte denominator.
    pub fn set_progress_total(&mut self, total: u64) -> RarResult<()> {
        self.with_archive(|archive| archive.set_progress_total(total))
    }

    /// Install or clear the per-member write-progress callback.
    ///
    /// See [`rar_rs::ArchiveWriter::set_member_progress_callback`](crate::ArchiveWriter::set_member_progress_callback).
    pub fn set_member_progress_callback(
        &mut self,
        callback: Option<crate::write_progress::MemberProgressCallback>,
    ) -> RarResult<()> {
        self.with_archive(|archive| archive.set_member_progress_callback(callback))
    }

    /// Finalize the transaction and commit the staged output to its final
    /// path(s), returning the final data paths in volume order.
    ///
    /// Commit granularity: a single-volume archive appears at its final path
    /// atomically (the whole file is moved into place). A multi-volume set is
    /// committed as one transaction: pre-existing volumes are parked, the
    /// staged set is installed, and any error restores the previous set, so a
    /// failed commit never leaves a mix of old and new parts. A shorter
    /// overwrite retires the leftovers of a longer previous set, and the
    /// stale `.rev` files of an overwritten set go with it. The commit is
    /// journaled, so a process killed between the renames is rolled back or
    /// completed the next time the archive is written. `.rev` recovery
    /// volumes, when requested, are generated from the staged volumes and
    /// installed by that same transaction, so a committed set always carries
    /// its parity and a failed recovery build aborts the whole commit (the
    /// previous set stays intact).
    pub fn finish(mut self) -> RarResult<WriteReport> {
        let mut archive = self.archive.take().ok_or_else(Self::poisoned_error)?;
        if let Err(error) = archive.close() {
            archive.abort();
            return Err(error);
        }
        let volume_paths = archive.volume_paths.clone();
        debug_assert!(!volume_paths.is_empty());
        Ok(WriteReport { volume_paths })
    }

    fn apply(&mut self, operation: impl FnOnce(&mut RarArchive) -> RarResult<()>) -> RarResult<()> {
        let result = match self.archive.as_mut() {
            Some(archive) => operation(archive),
            None => return Err(Self::poisoned_error()),
        };
        if let Err(error) = result {
            if let Some(mut archive) = self.archive.take() {
                archive.abort();
            }
            return Err(error);
        }
        Ok(())
    }

    fn with_archive(&mut self, operation: impl FnOnce(&mut RarArchive)) -> RarResult<()> {
        let archive = self.archive.as_mut().ok_or_else(Self::poisoned_error)?;
        operation(archive);
        Ok(())
    }

    fn poisoned_error() -> RarError {
        RarError::invalid_state("archive writer transaction has been aborted")
    }
}

impl Drop for ArchiveWriter {
    fn drop(&mut self) {
        if let Some(mut archive) = self.archive.take() {
            archive.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::WriterOptions;
    use crate::options::{DEFAULT_RAR7_DICTIONARY_BYTES, DictionarySize};
    use crate::version::ArchiveVersion;

    #[test]
    fn debug_redacts_the_password_and_keeps_it_usable() {
        let options = WriterOptions::new().password("hunter2");
        let rendered = format!("{options:?}");
        assert!(!rendered.contains("hunter2"), "{rendered}");
        assert!(rendered.contains("<redacted>"), "{rendered}");
        assert_eq!(
            options.into_legacy().unwrap().password.as_deref(),
            Some("hunter2")
        );
    }

    #[test]
    fn v70_compression_forces_byte_sized_default_dictionary() {
        let options = WriterOptions::new()
            .compression(ArchiveVersion::V70)
            .into_legacy()
            .unwrap();
        assert!(options.force_v70);
        assert_eq!(options.dict_size_log, None);
        assert_eq!(options.dict_size_bytes, Some(DEFAULT_RAR7_DICTIONARY_BYTES));
    }

    #[test]
    fn v50_dictionary_mapping_keeps_legacy_auto_semantics() {
        // A RAR5 log dictionary up to 4 GiB maps to the log field.
        let small = WriterOptions::new()
            .dictionary_size(DictionarySize::try_from(64 * 1024 * 1024u64).unwrap())
            .into_legacy()
            .unwrap();
        assert_eq!(small.compression, ArchiveVersion::V50);
        assert_eq!(small.dict_size_log, Some(9)); // 64 MiB = 128 KiB << 9
        assert_eq!(small.dict_size_bytes, None);
        assert!(!small.force_v70);

        // A > 4 GiB request keeps the legacy byte-size field (auto v70:
        // only members whose effective dictionary exceeds 4 GiB become
        // v70; small members stay v50 with the capped log).
        let big = WriterOptions::new()
            .dictionary_size(DictionarySize::try_from(6 * 1024 * 1024 * 1024u64).unwrap())
            .into_legacy()
            .unwrap();
        assert_eq!(big.compression, ArchiveVersion::V50);
        assert_eq!(big.dict_size_log, None);
        assert_eq!(big.dict_size_bytes, Some(6 * 1024 * 1024 * 1024));
        assert!(!big.force_v70, "v50 never forces v70");
    }

    #[test]
    fn v29_selects_the_legacy_container_without_dictionary() {
        let options = WriterOptions::new()
            .compression(ArchiveVersion::V29)
            .into_legacy()
            .unwrap();
        assert_eq!(options.compression, ArchiveVersion::V29);
        assert!(options.compression.is_legacy());
        assert_eq!(options.dict_size_log, None);
        assert_eq!(options.dict_size_bytes, None);
        assert!(!options.force_v70);
    }

    #[test]
    fn rar4_dictionary_bits_above_six_is_rejected() {
        let err = WriterOptions::new()
            .compression(ArchiveVersion::V29)
            .rar4_dictionary_bits(7)
            .validate()
            .unwrap_err();
        assert!(err.to_string().contains("dictionary bits"), "{err}");
    }

    #[test]
    fn append_rejects_a_zero_volume_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.rar");
        let err = match crate::ArchiveWriter::append_with(
            &path,
            crate::AppendOptions::new().volume_size(0),
        ) {
            Ok(_) => panic!("a zero volume size must be rejected"),
            Err(err) => err,
        };
        assert!(
            matches!(err, crate::error::RarError::InvalidOption(_)),
            "{err:?}"
        );
    }

    #[test]
    fn recovery_percent_above_a_hundred_is_accepted() {
        WriterOptions::new()
            .recovery_percent(150)
            .validate()
            .unwrap();
    }

    #[test]
    fn read_only_versions_are_rejected_on_the_writer() {
        for version in [ArchiveVersion::V26, ArchiveVersion::V36] {
            assert!(
                WriterOptions::new()
                    .compression(version)
                    .validate()
                    .is_err(),
                "{version} must not be writable"
            );
        }
        // Writable versions pass validation with default options.
        for version in [
            ArchiveVersion::V15,
            ArchiveVersion::V20,
            ArchiveVersion::V29,
            ArchiveVersion::V50,
            ArchiveVersion::V70,
        ] {
            WriterOptions::new()
                .compression(version)
                .validate()
                .unwrap();
        }
    }

    #[test]
    fn default_writer_is_v50() {
        let options = WriterOptions::new().into_legacy().unwrap();
        assert_eq!(options.compression, ArchiveVersion::V50);
        assert!(!options.compression.is_legacy());
    }
}
