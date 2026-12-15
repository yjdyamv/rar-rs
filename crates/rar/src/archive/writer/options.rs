//! Writer option types: [`WriterOptions`], [`AppendOptions`] and the
//! compression/solid/thread value types they use. Callback/cancellation hooks
//! are owned by the shared `hooks` module so every option surface cannot drift
//! apart.

use std::fmt;

use crate::archive::RarArchive;
use crate::error::{RarError, RarResult};
use crate::hooks::Hooks;
pub use crate::options::ThreadCount;
use crate::options::{
    AppendSettings, CancelToken, CreateOptions, DictionarySize, FilterOptions, Password,
    QuickOpenPolicy, RecoveryRecordChoice, RecoveryVolumesChoice, TimePrecision,
};
pub use crate::values::{CompressionLevel, SolidMode};
use crate::version::ArchiveVersion;

/// Install a writer's callback/cancellation hooks on the archive shell once.
pub(crate) fn install_writer_hooks(hooks: Hooks, archive: &mut RarArchive) {
    if let Some(token) = hooks.cancel.clone() {
        archive.set_cancel_token(Some(token));
    }
    if hooks.has_progress() {
        let slot = hooks.progress.clone();
        archive.set_progress_callback(Some(Box::new(move |done, total| {
            slot.with(|callback| callback(done, total));
        })));
    }
    if hooks.has_member_progress() {
        let slot = hooks.member_progress.clone();
        archive.set_member_progress_callback(Some(Box::new(move |index, done, total| {
            slot.with(|callback| callback(index, done, total));
        })));
    }
    // The total lives on the progress tracker, so it can only be installed
    // once a tracker exists; setting it before the callbacks above would be
    // dropped on the floor.
    if let Some(total) = hooks.progress_total {
        archive.set_progress_total(total);
    }
    if hooks.has_volume_start() {
        let slot = hooks.volume_start.clone();
        archive.set_volume_start_callback(Some(Box::new(move |number| {
            slot.with(|callback| callback(number)).unwrap_or(true)
        })));
    }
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
    /// The canonical internal write policy; the public builder setters mutate
    /// this value directly instead of mirroring it in a second struct.
    pub(crate) policy: CreateOptions,
    /// Kept until projection because v70/v50 dictionary mapping depends on the
    /// final compression version.
    pub(crate) dictionary_size: Option<DictionarySize>,
    /// Deferred validation error for conflicting builder calls whose policy is
    /// represented by a single enum variant (mutually exclusive recovery
    /// choices). The public builder methods are infallible, so the conflict is
    /// reported together with every other validation error at create time.
    pub(crate) deferred_error: Option<&'static str>,
    pub(crate) hooks: Hooks,
}

impl Default for WriterOptions {
    fn default() -> Self {
        Self {
            policy: CreateOptions::default(),
            dictionary_size: None,
            deferred_error: None,
            hooks: Hooks::default(),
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
        self.policy.compression = version;
        self
    }

    /// Select solid compression behavior.
    #[must_use]
    pub fn solid_mode(mut self, mode: SolidMode) -> Self {
        self.policy.solid = mode;
        self
    }

    /// Enable or disable the RAR5 quick-open record.
    ///
    /// `true` writes the record for every volume. See
    /// [`Self::quick_open_automatic`] for WinRAR's default, which writes it
    /// only for volumes that carry a long data run.
    #[must_use]
    pub fn quick_open(mut self, enabled: bool) -> Self {
        self.policy.quick_open = if enabled {
            QuickOpenPolicy::Always
        } else if self.policy.quick_open.is_automatic() {
            QuickOpenPolicy::Automatic
        } else {
            QuickOpenPolicy::Off
        };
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
        self.policy.quick_open = if enabled {
            QuickOpenPolicy::Automatic
        } else if self.policy.quick_open.is_automatic() {
            QuickOpenPolicy::Off
        } else {
            self.policy.quick_open
        };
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
        self.policy.estimated_size = Some(bytes);
        self
    }

    /// Drop a previously configured size estimate (see [`Self::estimated_size`]).
    #[must_use]
    pub fn without_estimated_size(mut self) -> Self {
        self.policy.estimated_size = None;
        self
    }

    /// Enable or disable BLAKE2sp member hashes.
    #[must_use]
    pub fn blake2(mut self, enabled: bool) -> Self {
        self.policy.blake2 = enabled;
        self
    }

    /// Set the password used for member and optional header encryption.
    /// An empty password clears the password (same as no password).
    #[must_use]
    pub fn password(mut self, password: impl Into<Password>) -> Self {
        let password = password.into();
        self.policy.password = (!password.is_empty()).then_some(password);
        self
    }

    /// Remove a previously configured password.
    #[must_use]
    pub fn without_password(mut self) -> Self {
        self.policy.password = None;
        self
    }

    /// Enable or disable archive-header encryption.
    #[must_use]
    pub fn encrypt_headers(mut self, enabled: bool) -> Self {
        self.policy.encrypt_headers = enabled;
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
        self.policy.kdf_strength = strength;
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
        let next = if percent > 0 {
            RecoveryRecordChoice::Percent(percent)
        } else {
            RecoveryRecordChoice::None
        };
        if matches!(self.policy.recovery, RecoveryRecordChoice::Sectors(_)) {
            self.deferred_error =
                Some("recovery percent and an exact recovery-sector count are mutually exclusive");
        }
        self.policy.recovery = next;
        self
    }

    /// Add an inline recovery record of exactly `sectors` parity sectors
    /// (WinRAR RAR4 `-rr<N>`; the RAR4 record's native unit). Mutually
    /// exclusive with [`Self::recovery_percent`]. RAR5 records are sized by
    /// percent only, so validation rejects this for a RAR5 writer. With
    /// [`Self::volume_size`] each volume gets its own `sectors`-sector record.
    #[must_use]
    pub fn recovery_sectors(mut self, sectors: u32) -> Self {
        if matches!(self.policy.recovery, RecoveryRecordChoice::Percent(_)) {
            self.deferred_error =
                Some("recovery percent and an exact recovery-sector count are mutually exclusive");
        }
        self.policy.recovery = RecoveryRecordChoice::Sectors(sectors);
        self
    }

    /// Create recovery volumes using a percentage of the data-volume count.
    #[must_use]
    pub fn recovery_volumes_percent(mut self, percent: u8) -> Self {
        if matches!(
            self.policy.recovery_volumes,
            RecoveryVolumesChoice::Count(_)
        ) {
            self.deferred_error =
                Some("recovery-volume percent and exact count are mutually exclusive");
        }
        self.policy.recovery_volumes = RecoveryVolumesChoice::Percent(percent);
        self
    }

    /// Create an exact number of recovery volumes.
    ///
    /// Requires [`Self::volume_size`] and cannot be combined with a
    /// recovery-volume percentage; refused for RAR 1.3/1.4 with
    /// `InvalidOption`.
    #[must_use]
    pub fn recovery_volume_count(mut self, count: u32) -> Self {
        if matches!(
            self.policy.recovery_volumes,
            RecoveryVolumesChoice::Percent(_)
        ) {
            self.deferred_error =
                Some("recovery-volume percent and exact count are mutually exclusive");
        }
        self.policy.recovery_volumes = RecoveryVolumesChoice::Count(count);
        self
    }

    /// Split output into data volumes of at most `bytes` bytes.
    #[must_use]
    pub fn volume_size(mut self, bytes: u64) -> Self {
        self.policy.volume_size = Some(bytes);
        self
    }

    /// WinRAR's repeated `-v`: size volume 1 by the first entry, volume 2 by
    /// the second, and repeat the last entry for every later volume.
    #[must_use]
    pub fn volume_sizes(mut self, sizes: impl IntoIterator<Item = u64>) -> Self {
        self.policy.volume_sizes = sizes.into_iter().collect();
        if let Some(first) = self.policy.volume_sizes.first() {
            self.policy.volume_size = Some(*first);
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
        self.policy.rar4_dict_bits = Some(bits);
        self
    }

    /// Name a RAR4 volume set the old way (WinRAR `-vn`): `{base}.rar`,
    /// `{base}.r00`, … and no `MHD_NEWNUMBERING`, instead of the default
    /// zero-padded `{base}.partNN.rar` naming. Ignored by RAR 1.3/1.4 (always
    /// old naming) and RAR5 (single new naming).
    #[must_use]
    pub fn old_numbering(mut self, enabled: bool) -> Self {
        self.policy.old_numbering = enabled;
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
        self.policy.save_ctime = enabled;
        self
    }

    /// Save access timestamps in member metadata.
    #[must_use]
    pub fn save_atime(mut self, enabled: bool) -> Self {
        self.policy.save_atime = enabled;
        self
    }

    /// Select timestamp precision (default: full nanoseconds).
    #[must_use]
    pub fn time_precision(mut self, precision: TimePrecision) -> Self {
        self.policy.time_precision = precision;
        self
    }

    /// Save modification timestamps in member metadata.
    #[must_use]
    pub fn save_mtime(mut self, enabled: bool) -> Self {
        self.policy.save_mtime = enabled;
        self
    }

    /// Save Unix owner/group metadata when supported.
    #[must_use]
    pub fn save_owner(mut self, enabled: bool) -> Self {
        self.policy.save_owner = enabled;
        self
    }

    /// Store predefined attributes instead of the filesystem's (`-ai`).
    #[must_use]
    pub fn ignore_attributes(mut self, enabled: bool) -> Self {
        self.policy.ignore_attributes = enabled;
        self
    }

    /// Save the archive's original name and creation time (`-ams`).
    #[must_use]
    pub fn save_archive_origin(mut self, enabled: bool) -> Self {
        self.policy.save_archive_metadata = enabled;
        self
    }

    /// Store `time` in the archive metadata record instead of "now".
    #[must_use]
    pub fn archive_origin_time(mut self, time: Option<std::time::SystemTime>) -> Self {
        self.policy.archive_metadata_time = time;
        self
    }

    /// Name recorded by `-ams` when it differs from the writer's path, as it
    /// does for a staged volume set that is rebuilt under a temporary name.
    pub fn archive_origin_base(mut self, name: Option<String>) -> Self {
        self.policy.archive_metadata_base = name;
        self
    }

    /// Save NTFS alternate data streams when supported.
    #[must_use]
    pub fn save_streams(mut self, enabled: bool) -> Self {
        self.policy.save_streams = enabled;
        self
    }

    /// Set the compression filter policy (WinRAR's `-mc`): automatic,
    /// disabled or forced delta / x86 filters.
    #[must_use]
    pub fn filters(mut self, filters: FilterOptions) -> Self {
        self.policy.filters = filters;
        self
    }

    /// Set a per-archive compression thread count (requires the `parallel`
    /// feature; otherwise compression stays sequential). The count bounds the
    /// whole archive: the batch wave that runs independent members and the
    /// slices a single member fans out into share one pool, so a member never
    /// adds workers beyond this budget.
    #[must_use]
    pub fn thread_count(mut self, count: ThreadCount) -> Self {
        self.policy.threads = Some(count.get());
        self
    }

    /// Install an aggregate write-progress callback, mirroring
    /// [`crate::ExtractOptions::with_progress`]. With the `parallel` feature
    /// the callback fires from compression workers, so it must be cheap and
    /// must not block on the writer.
    #[must_use]
    pub fn with_progress(mut self, progress: impl FnMut(u64, u64) + Send + 'static) -> Self {
        self.hooks.with_progress_closure(progress);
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
        self.hooks.with_member_progress_closure(progress);
        self
    }

    /// Install a cooperative cancel flag, mirroring
    /// [`crate::ExtractOptions::with_cancel`]. The writer checks it between
    /// compression chunks.
    #[must_use]
    pub fn with_cancel(mut self, cancel: impl Into<CancelToken>) -> Self {
        self.hooks.with_cancel_token(cancel);
        self
    }

    /// Install the `-vp` hook: called with the 1-based number of the next
    /// volume before it is written; returning `false` cancels the volume set.
    #[must_use]
    pub fn with_volume_start(mut self, prompt: impl FnMut(u64) -> bool + Send + 'static) -> Self {
        self.hooks.with_volume_start_closure(prompt);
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

    fn validated_policy(&self) -> RarResult<CreateOptions> {
        if let Some(message) = self.deferred_error {
            return Err(RarError::invalid_option(message));
        }
        if let Some(channels) = self.policy.filters.delta_channels
            && !(1..=31).contains(&channels)
        {
            return Err(RarError::invalid_option(format!(
                "delta filter channels must be in 1..=31, got {channels}"
            )));
        }
        if let Some(bits) = self.policy.rar4_dict_bits
            && bits > 6
        {
            return Err(RarError::invalid_option(format!(
                "RAR4 dictionary bits must be in 0..=6, got {bits}"
            )));
        }
        let mut policy = self.policy.clone();
        let legacy = policy.compression.is_rar13_to40();
        let v70 = policy.compression == ArchiveVersion::V70;
        // Dictionary mapping is owned by the RAR5 format module. For legacy
        // versions a requested dictionary is carried into validation only so
        // the family validator can reject it, then cleared from the policy.
        let (dictionary_log, dictionary_bytes) = if legacy {
            (
                None,
                self.dictionary_size
                    .map(crate::options::DictionarySize::bytes),
            )
        } else {
            crate::archive::create::rar5_dictionary_fields(v70, self.dictionary_size)
        };
        policy.dict_size_log = dictionary_log;
        policy.dict_size_bytes = dictionary_bytes;
        policy.force_v70 = v70;
        policy.demote_single_volume = true;
        // The plain `CreateOptions` validator owns the shared combination
        // rules; the family validator owns what each container can express.
        policy.validate()?;
        crate::archive::create::validate_write_options(
            policy.compression,
            &crate::archive::create::WriteOptionFlags::from_create(&policy),
        )?;
        if legacy {
            policy.dict_size_bytes = None;
        }
        Ok(policy)
    }

    pub(crate) fn into_policy(self) -> RarResult<(CreateOptions, Hooks)> {
        let policy = self.validated_policy()?;
        Ok((policy, self.hooks))
    }
}

impl WriterOptions {
    /// Whether `other` carries the same writer policy as `self`; callback and
    /// cancellation handles are not part of the comparison.
    pub fn same_policy_as(&self, other: &Self) -> bool {
        self == other
    }
}

impl PartialEq for WriterOptions {
    fn eq(&self, other: &Self) -> bool {
        self.policy == other.policy
            && self.dictionary_size == other.dictionary_size
            && self.deferred_error == other.deferred_error
    }
}

impl Eq for WriterOptions {}

impl fmt::Debug for WriterOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let policy = &self.policy;
        f.debug_struct("WriterOptions")
            .field("compression", &policy.compression)
            .field("solid", &policy.solid)
            .field("quick_open", &policy.quick_open)
            .field("blake2", &policy.blake2)
            .field("password", &policy.password)
            .field("encrypt_headers", &policy.encrypt_headers)
            .field("kdf_strength", &policy.kdf_strength)
            .field("recovery", &policy.recovery)
            .field("recovery_volumes", &policy.recovery_volumes)
            .field("volume_size", &policy.volume_size)
            .field("volume_sizes", &policy.volume_sizes)
            .field("old_numbering", &policy.old_numbering)
            .field("dictionary_size", &self.dictionary_size)
            .field("save_ctime", &policy.save_ctime)
            .field("save_atime", &policy.save_atime)
            .field("time_precision", &policy.time_precision)
            .field("save_mtime", &policy.save_mtime)
            .field("save_owner", &policy.save_owner)
            .field("save_streams", &policy.save_streams)
            .field("thread_count", &policy.threads)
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
    pub(crate) policy: AppendSettings,
    pub(crate) thread_count: Option<ThreadCount>,
    pub(crate) hooks: Hooks,
}

impl Default for AppendOptions {
    fn default() -> Self {
        let mut policy = AppendSettings::default();
        // `save_mtime` defaults to on for both create and append.
        policy.save_mtime = true;
        Self {
            policy,
            thread_count: None,
            hooks: Hooks::default(),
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
        self.policy.password = (!password.is_empty()).then_some(password);
        self
    }

    /// Remove a previously configured password.
    #[must_use]
    pub fn without_password(mut self) -> Self {
        self.policy.password = None;
        self
    }

    /// Set the requested dictionary size for newly appended members.
    #[must_use]
    pub fn dictionary_size(mut self, size: DictionarySize) -> Self {
        self.policy.dictionary_size = Some(size);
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
        self.hooks.with_progress_closure(progress);
        self
    }

    /// Install a per-member progress callback; see
    /// [`WriterOptions::with_member_progress`].
    #[must_use]
    pub fn with_member_progress(
        mut self,
        progress: impl FnMut(usize, u64, u64) + Send + 'static,
    ) -> Self {
        self.hooks.with_member_progress_closure(progress);
        self
    }

    /// Install a cooperative cancel flag; see [`WriterOptions::with_cancel`].
    #[must_use]
    pub fn with_cancel(mut self, cancel: impl Into<CancelToken>) -> Self {
        self.hooks.with_cancel_token(cancel);
        self
    }

    /// Install the `-vp` volume-start hook; see
    /// [`WriterOptions::with_volume_start`].
    #[must_use]
    pub fn with_volume_start(mut self, prompt: impl FnMut(u64) -> bool + Send + 'static) -> Self {
        self.hooks.with_volume_start_closure(prompt);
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
    pub fn save_archive_origin(mut self, enabled: bool) -> Self {
        self.policy.save_archive_metadata = enabled;
        self
    }

    /// Store `time` in the archive metadata record instead of "now".
    #[must_use]
    pub fn archive_origin_time(mut self, time: Option<std::time::SystemTime>) -> Self {
        self.policy.archive_metadata_time = time;
        self
    }

    /// Name recorded by `-ams` when it differs from the writer's path.
    #[must_use]
    pub fn archive_origin_base(mut self, name: Option<String>) -> Self {
        self.policy.archive_metadata_base = name;
        self
    }

    /// Save the creation time (`-tsc`) in the appended members' headers.
    #[must_use]
    pub fn save_ctime(mut self, enabled: bool) -> Self {
        self.policy.save_ctime = enabled;
        self
    }

    /// Save the last access time (`-tsa`) in the appended members' headers.
    #[must_use]
    pub fn save_atime(mut self, enabled: bool) -> Self {
        self.policy.save_atime = enabled;
        self
    }

    /// Save the modification time (`-tsm`). Defaults to enabled, matching
    /// [`WriterOptions`].
    #[must_use]
    pub fn save_mtime(mut self, enabled: bool) -> Self {
        self.policy.save_mtime = enabled;
        self
    }

    /// Select timestamp precision for appended members (default: nanoseconds).
    #[must_use]
    pub fn time_precision(mut self, precision: TimePrecision) -> Self {
        self.policy.time_precision = precision;
        self
    }

    /// Save owner/group metadata on Unix (`-ow`) for appended members.
    #[must_use]
    pub fn save_owner(mut self, enabled: bool) -> Self {
        self.policy.save_owner = enabled;
        self
    }

    /// Save NTFS alternate data streams (`-os`) for appended members.
    #[must_use]
    pub fn save_streams(mut self, enabled: bool) -> Self {
        self.policy.save_streams = enabled;
        self
    }

    /// Store predefined attributes instead of the filesystem's (`-ai`).
    #[must_use]
    pub fn ignore_attributes(mut self, enabled: bool) -> Self {
        self.policy.ignore_attributes = enabled;
        self
    }

    /// Write BLAKE2sp hash records for appended members (`-htb`).
    #[must_use]
    pub fn blake2(mut self, enabled: bool) -> Self {
        self.policy.blake2 = enabled;
        self
    }

    /// Set the compression filter policy (`-mc`) for appended members.
    #[must_use]
    pub fn filters(mut self, filters: FilterOptions) -> Self {
        self.policy.filters = filters;
        self
    }

    /// Reshape the archive into a multi-volume set of `bytes` bytes (WinRAR
    /// `-v` on an existing archive, which the official tools refuse). A
    /// single-volume archive becomes a set; an existing set is rebuilt at the
    /// new size. `None` (the default) keeps the archive's own shape.
    #[must_use]
    pub fn volume_size(mut self, bytes: u64) -> Self {
        self.policy.volume_size = Some(bytes);
        self
    }
}

impl AppendOptions {
    /// Whether `other` carries the same append policy as `self`; callback
    /// and cancellation handles are not part of the comparison.
    pub fn same_policy_as(&self, other: &Self) -> bool {
        self == other
    }
}

impl PartialEq for AppendOptions {
    fn eq(&self, other: &Self) -> bool {
        self.policy == other.policy && self.thread_count == other.thread_count
    }
}

impl Eq for AppendOptions {}

impl fmt::Debug for AppendOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let policy = &self.policy;
        f.debug_struct("AppendOptions")
            .field("password", &policy.password)
            .field("dictionary_size", &policy.dictionary_size)
            .field("thread_count", &self.thread_count)
            .field("volume_size", &policy.volume_size)
            .field("save_archive_origin", &policy.save_archive_metadata)
            .field("save_ctime", &policy.save_ctime)
            .field("save_atime", &policy.save_atime)
            .field("save_mtime", &policy.save_mtime)
            .field("time_precision", &policy.time_precision)
            .field("save_owner", &policy.save_owner)
            .field("save_streams", &policy.save_streams)
            .field("ignore_attributes", &policy.ignore_attributes)
            .field("blake2", &policy.blake2)
            .field("filters", &policy.filters)
            .finish()
    }
}
