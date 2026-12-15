use super::*;

/// Precision used when storing member timestamps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TimePrecision {
    /// Store the full available timestamp resolution (default).
    #[default]
    Nanoseconds,
    /// Truncate timestamps to whole seconds (`-ts...1`).
    Seconds,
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

/// How the solid compression chain is split (WinRAR `-s` modifiers).
///
/// A solid archive packs several consecutive members as one continuous LZ
/// stream. Resetting the statistics (clearing the shared window / Huffman
/// tables) between groups typically lowers compression but speeds access to
/// individual members and improves damage resistance. `Continuous` matches
/// this implementation's default (and WinRAR's `-sd`): the statistics are
/// kept across the whole archive, including volume boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SolidReset {
    /// Keep the solid statistics across the whole archive (WinRAR `-sd`).
    #[default]
    Continuous,
    /// Always reset the solid statistics at the start of each new volume
    /// (WinRAR `-sv`). Single-volume archives are unaffected.
    PerVolume,
    /// Reset the solid statistics whenever the file extension of the next
    /// member changes (WinRAR `-se`); members sharing an extension stay in
    /// one group.
    PerExtension,
}

/// How a compression filter participates in encoding (WinRAR `-mc`).
///
/// The variant set is closed by the format: `-mc<mode>`, `-mc<mode>-` and
/// `-mc<mode>+` are the only three states, so this enum stays exhaustive on
/// purpose; a fourth variant would be a breaking, documented change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilterMode {
    /// Apply the filter only when it beats plain compression (the default).
    #[default]
    Auto,
    /// Never apply this filter (`-mc<mode>-`).
    Disabled,
    /// Apply this filter to all data, whether or not it helps
    /// (`-mc<mode>+`).
    Forced,
}

/// Compression filter policy from WinRAR's `-mc` switch.
///
/// The long-range (`-mcl`) and exhaustive (`-mcx`) modes have no
/// configuration here: long-range matching is always enabled for methods
/// 2–5, and the exhaustive parser is not implemented.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FilterOptions {
    /// Delta (multimedia) filter mode (`-mcd`).
    pub delta: FilterMode,
    /// x86 E8/E8E9 filter mode (`-mce`).
    pub x86: FilterMode,
    /// Channel count for a forced delta filter (`-mcd<N>+`, 1–31); `None`
    /// auto-selects among the supported channel counts.
    pub delta_channels: Option<u8>,
}

impl FilterOptions {
    /// Create the default policy: both filters in automatic mode.
    pub fn new() -> Self {
        Self::default()
    }
}

/// Options controlling RAR archive creation.
///
/// All fields default to the plain unencrypted single-volume create
/// behavior; enable only the features you need.
///
/// Internal create-options struct consumed by `archive/create.rs`, the RAR4
/// repack pipeline and the in-tree tests. The supported public builder is
/// [`crate::WriterOptions`], which validates the full combination of format,
/// dictionary, threads, recovery and encryption options before the archive is
/// opened; this struct is not part of the public API (ADR 0006).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CreateOptions {
    /// Target member compression version. [`ArchiveVersion::V50`]
    /// (default) selects the modern RAR5 container; combine with
    /// `force_v70` (and `dict_size_bytes`) to request v70. The legacy
    /// RAR 1.5–4.x container pipeline (`Rar!\x1a\x07\x00`, fixed-width
    /// headers, 16-bit CRC) is selected by [`ArchiveVersion::V29`]
    /// (per-member `unp_ver 29`), [`ArchiveVersion::V20`] (`unp_ver 20`)
    /// or [`ArchiveVersion::V15`] (`unp_ver 15`), and the DOS-era
    /// RAR 1.3/1.4 container (`RE~^`, 4-byte signature) by
    /// [`ArchiveVersion::V14`] (members report `unp_ver 2`).
    ///
    /// Only writable versions are accepted: `v14`, `v15`, `v20`, `v29`,
    /// `v50` and `v70` (see [`ArchiveVersion::is_writable`]). `v26` and
    /// `v36` are read-only — their codecs are identical to `v20`/`v29` and
    /// writers emit the upstream base version instead, so they are rejected
    /// rather than silently downgraded.
    pub compression: ArchiveVersion,
    /// Create a solid archive: consecutive compressed members share one
    /// LZ window (better ratio, slower random access). Solid state can remain
    /// continuous across volumes or reset according to [`SolidReset`].
    pub solid: bool,
    /// How the solid chain is split (WinRAR `-s` modifiers `-sd`/`-sv`/`-se`).
    /// `Continuous` keeps the statistics across the whole archive (the
    /// default); `PerVolume` resets at every volume boundary; `PerExtension`
    /// resets when the member's file extension changes. Non-solid archives
    /// ignore this.
    pub solid_reset: SolidReset,
    /// Add a RAR5 quick-open ("QO") service record containing a copy of
    /// every file header. A volume set carries one record per volume (each
    /// caching that volume's own copies of the headers), the way WinRAR
    /// does. With header encryption the record's header and data area are
    /// sealed under the archive key.
    pub quick_open: bool,
    /// Write that record only when the volume earns it, WinRAR's default:
    /// a record appears iff some member's data run in the volume is longer
    /// than 4096 bytes. The main header still reserves the locator either
    /// way, so a volume without a record keeps the zeroed offsets WinRAR
    /// writes. `false` pairs with `quick_open` as "always write it".
    pub quick_open_auto: bool,
    /// Expected final archive size, used to reserve the locator's QO/RR
    /// offset fields at the width WinRAR would use for an archive that size
    /// (see [`WriterOptions::estimated_size`](crate::WriterOptions::estimated_size)).
    /// `None` keeps the default preallocated 5-byte fields. RAR5 only.
    pub estimated_size: Option<u64>,
    /// Write a BLAKE2sp hash record for every member, replacing the regular
    /// CRC32 field, matching WinRAR's `-htb` behavior.
    pub blake2: bool,
    /// Optional AES-256 password for file-level encryption.
    pub password: Option<Password>,
    /// Encrypt archive headers (file names and structure). Requires
    /// `password`; in multi-volume archives each volume carries the required
    /// encryption setup.
    pub encrypt_headers: bool,
    /// Key-derivation strength for RAR5 encryption: the KDF runs
    /// `2^strength` chained HMAC-SHA256 iterations per password guess, so
    /// each step doubles the cost of a brute-force attack (and of opening
    /// the archive). Range `0..=24`.
    ///
    /// The default is [`crate::crypto::ENCR_PBKDF2_ITER_LOG`] (15, i.e. 32768
    /// iterations) — what WinRAR writes, and it exposes no switch to change
    /// it. Raising it produces an archive every RAR5 reader accepts, because
    /// the strength is a stored field; readers refuse anything above 24 so a
    /// crafted archive cannot pin a CPU (see
    /// [`ExtractOptions::max_kdf_strength`]). Ignored by the legacy
    /// containers, which have no such field.
    pub kdf_strength: u8,
    /// Add an inline recovery record protecting this percent (0-100) of the
    /// archive (WinRAR `-rr<N>%`). Combined with `volume_size`, every data
    /// volume carries its own record protecting that volume (WinRAR `-rr`
    /// with `-v`), and it may be combined with `.rev` recovery volumes.
    pub recovery_percent: Option<u8>,
    /// Add an inline recovery record with exactly this many parity sectors
    /// (WinRAR RAR4 `-rr<N>`). Mutually exclusive with `recovery_percent`.
    pub recovery_sectors: Option<u32>,
    /// Create this many `.rev` recovery volumes as a percentage of the
    /// data volume count (WinRAR `-rvN%`). Requires `volume_size`.
    pub recovery_volumes_percent: Option<u8>,
    /// Create exactly this many `.rev` recovery volumes, auto-capped at
    /// the data volume count. Requires `volume_size`.
    pub recovery_volume_count: Option<u32>,
    /// Volume size in bytes; when set, produces a multi-volume archive.
    pub volume_size: Option<u64>,
    /// WinRAR's repeated `-v`: the first entry sizes volume 1, the second
    /// volume 2, and the last entry repeats for every later volume. When
    /// non-empty it takes precedence over [`Self::volume_size`].
    pub volume_sizes: Vec<u64>,
    /// RAR4 only (WinRAR `-vn`): name the volume set the old way —
    /// `{base}.rar`, `{base}.r00`, … — and leave `MHD_NEWNUMBERING` clear,
    /// instead of the default zero-padded `{base}.partNN.rar` naming with the
    /// flag set. RAR 1.3/1.4 always use the old names; RAR5 has no old
    /// naming, so the flag is ignored there.
    pub old_numbering: bool,
    /// Internal: demote a `-v` set that turns out to hold a single volume to
    /// the plain `{base}.rar` archive WinRAR produces without `-v` (no volume
    /// flag, short single-volume `ENDARC`). `true` for a user create; the RAR4
    /// multi-volume edit/append repack sets it `false` so an existing set keeps
    /// its `.partNN.rar` shape even when the edit shrinks it to one volume
    /// (matching the RAR5 edit path, which installs its own names). No effect
    /// without [`Self::volume_size`].
    pub demote_single_volume: bool,
    /// Dictionary size as a RAR5 log (`128 KiB << log`), like WinRAR's
    /// `-md`; `None` = WinRAR's default (32 MiB, capped at 2x the file
    /// size rounded down to a power of two). Valid logs: 0..=15
    /// (128 KiB .. 4 GiB).
    pub dict_size_log: Option<u8>,
    /// Actual dictionary size in bytes for RAR7 (v70) members (WinRAR's
    /// `-md` above 4 GiB). Values need not be powers of two; the header uses
    /// a 5-bit power-of-two base plus a 1/32 increment and can represent up
    /// to 126 GiB. Mutually exclusive with `dict_size_log` in practice (one
    /// `-md` switch only).
    pub dict_size_bytes: Option<u64>,
    /// RAR4 `-md` window as FHD bits (0 = 64 KiB … 6 = 4 MiB); `None` keeps
    /// the member-size default. RAR4-only (see
    /// `WriterOptions::rar4_dictionary_bits`).
    pub rar4_dict_bits: Option<u8>,
    /// Write RAR7 (v70) members (`comp_version` 1, DCX distance table)
    /// even when `dict_size_bytes` is at or below the 4 GiB threshold
    /// that normally selects v70 (WinRAR's `-md` semantics). The header
    /// is legal v70 — the format does not require a > 4 GiB dictionary —
    /// but WinRAR compatibility at this scale is not part of the
    /// validated surface, so this is mainly a test seam that runs the
    /// v70 code paths at small scale. Requires `dict_size_bytes`; no-op
    /// without it.
    pub force_v70: bool,
    /// Compression filter policy (WinRAR's `-mc`): automatic, disabled or
    /// forced delta / x86 filters.
    pub filters: FilterOptions,
    /// Save the creation time (Windows) / ctime (Unix inode change time)
    /// in the FILE_TIME extra record, like WinRAR's `-tsc`.
    pub save_ctime: bool,
    /// Save the last access time in the FILE_TIME extra record, like
    /// WinRAR's `-tsa`.
    pub save_atime: bool,
    /// Store timestamps at 1-second precision instead of nanoseconds,
    /// like WinRAR's `-ts...1` (all times of a member share one precision).
    pub time_precision_seconds: bool,
    /// Save the modification time (like WinRAR's `-tsm`; always on unless
    /// `-tsm-` / `-ts-` is given).
    pub save_mtime: bool,
    /// Save the owner and group (numeric ids) in an OWNER extra record on
    /// Unix (like WinRAR's `-ow`); no-op elsewhere.
    pub save_owner: bool,
    /// Save NTFS alternate data streams as "STM" service records (like
    /// WinRAR's `-os`); no-op off Windows.
    pub save_streams: bool,
    /// Store predefined attributes instead of the filesystem's (`-ai`).
    pub ignore_attributes: bool,
    /// Save the archive's original name and creation time in a main-header
    /// metadata record (like WinRAR's `-am[s]`).
    pub save_archive_metadata: bool,
    /// Time to store in that record; `None` stores the moment the header is
    /// written. Ignored unless [`save_archive_metadata`](Self::save_archive_metadata)
    /// is set.
    pub archive_metadata_time: Option<std::time::SystemTime>,
    /// Base archive name recorded by `-ams`; a rebuild writes the staged set
    /// under a temporary name, so the CLI supplies the original one.
    pub archive_metadata_base: Option<String>,
    /// Compression threads for this archive (like `-mt<N>`). `Some(0)` requests
    /// automatic sizing for this archive regardless
    /// of the process-global setting; `None` uses the process-global
    /// [`crate::parallel::set_compression_threads`] setting. Scoped to the archive: concurrent
    /// archives with different thread counts each run on their own pool and
    /// never interfere, and every member-level MT path resolves that same pool
    /// (the batch wave and the slices inside one member share it), so the count
    /// is a bound on the archive's total compression workers. This field is
    /// only consulted when the `parallel` feature is enabled; without it
    /// compression is sequential regardless.
    pub threads: Option<usize>,
}

impl CreateOptions {
    pub(crate) fn validate(&self) -> RarResult<()> {
        require_writable_version(self.compression)?;
        validate_locator_estimate(self.estimated_size, self.compression)?;
        validate_solid_reset(self.compression, self.solid_reset)?;
        validate_dictionary(self.dict_size_log, self.dict_size_bytes)?;
        validate_combinations(CombinationRules {
            encrypt_headers: self.encrypt_headers,
            password: self.password.as_deref(),
            kdf_strength: self.kdf_strength,
            recovery_percent: self.recovery_percent,
            recovery_sectors: self.recovery_sectors,
            recovery_volumes_percent: self.recovery_volumes_percent,
            recovery_volume_count: self.recovery_volume_count,
            volume_size: self.volume_size,
        })
    }
}

/// Refuse archive versions the writer cannot produce. `v26` and `v36` are
/// read-only (their codecs match `v20`/`v29` and writers emit the base
/// version); shared by `CreateOptions` and `WriterOptions` so both surfaces
/// report the same error text.
pub(crate) fn require_writable_version(version: ArchiveVersion) -> RarResult<()> {
    if !version.is_writable() {
        return Err(RarError::invalid_option(format!(
            "only versions v14, v15, v20, v29, v50 and v70 are writable, got {version}"
        )));
    }
    Ok(())
}

/// Solid-chain resets the legacy writers cannot express: pre-RAR3 chains
/// are position-derived (`MHD_SOLID`) with no per-member reset flag, and the
/// RAR4 writer implements `-se` only for `v29` (no `-sv`).
pub(crate) fn validate_solid_reset(
    compression: ArchiveVersion,
    solid_reset: SolidReset,
) -> RarResult<()> {
    if solid_reset == SolidReset::Continuous {
        return Ok(());
    }
    if compression.is_rar13() || matches!(compression, ArchiveVersion::V15 | ArchiveVersion::V20) {
        return Err(RarError::invalid_option(
            "solid-chain resets (-se/-sv) are not supported for RAR 1.3/1.4/1.5/2.x archives",
        ));
    }
    if compression.is_rar15_to40() && solid_reset == SolidReset::PerVolume {
        return Err(RarError::invalid_option(
            "per-volume solid resets (-sv) are not supported for RAR4 archives",
        ));
    }
    Ok(())
}

pub(crate) fn validate_dictionary(
    dict_size_log: Option<u8>,
    dict_size_bytes: Option<u64>,
) -> RarResult<()> {
    if let Some(log) = dict_size_log
        && log > 15
    {
        return Err(RarError::invalid_option(format!(
            "dictionary size log {log} exceeds the supported maximum 15"
        )));
    }
    if dict_size_log.is_some() && dict_size_bytes.is_some() {
        return Err(RarError::invalid_option(
            "dict_size_log and dict_size_bytes are mutually exclusive",
        ));
    }
    if let Some(bytes) = dict_size_bytes
        && !(MIN_DICTIONARY_BYTES..=MAX_RAR7_DICTIONARY_BYTES).contains(&bytes)
    {
        return Err(RarError::invalid_option(format!(
            "dictionary size {bytes} bytes is outside the supported range {MIN_DICTIONARY_BYTES}..={MAX_RAR7_DICTIONARY_BYTES}"
        )));
    }
    Ok(())
}

/// The locator size estimate only shapes the RAR5 main header's offset fields;
/// the legacy writers have no locator, so a set estimate would otherwise be
/// dropped silently.
pub(crate) fn validate_locator_estimate(
    estimate: Option<u64>,
    version: ArchiveVersion,
) -> RarResult<()> {
    let Some(estimate) = estimate else {
        return Ok(());
    };
    if estimate == 0 {
        return Err(RarError::invalid_option(
            "the locator size estimate must be greater than zero",
        ));
    }
    if version.is_rar13_to40() {
        return Err(RarError::invalid_option(
            "the locator size estimate is a RAR5 option",
        ));
    }
    Ok(())
}

/// The create-time combination rules shared by the plain [`CreateOptions`]
/// struct and the typed [`WriterOptions`](crate::WriterOptions) builder.
///
/// The typed builder refuses combinations the writer would otherwise silently
/// drop; validating the plain struct with the same rules keeps the two public
/// surfaces from disagreeing about what is legal.
pub(crate) struct CombinationRules<'a> {
    pub encrypt_headers: bool,
    pub password: Option<&'a str>,
    pub kdf_strength: u8,
    pub recovery_percent: Option<u8>,
    pub recovery_sectors: Option<u32>,
    pub recovery_volumes_percent: Option<u8>,
    pub recovery_volume_count: Option<u32>,
    pub volume_size: Option<u64>,
}

pub(crate) fn validate_combinations(rules: CombinationRules<'_>) -> RarResult<()> {
    if rules.kdf_strength > MAX_KDF_COUNT_LOG {
        return Err(RarError::invalid_option(format!(
            "kdf strength {} exceeds maximum {MAX_KDF_COUNT_LOG}",
            rules.kdf_strength
        )));
    }
    if rules.volume_size == Some(0) {
        return Err(RarError::invalid_option(
            "volume size must be greater than zero",
        ));
    }
    if rules.encrypt_headers && rules.password.is_none_or(str::is_empty) {
        return Err(RarError::invalid_option(
            "header encryption requires a non-empty password",
        ));
    }
    if rules.recovery_percent.is_some() && rules.recovery_sectors.is_some() {
        return Err(RarError::invalid_option(
            "recovery percent and an exact recovery-sector count are mutually exclusive",
        ));
    }
    if rules.recovery_volumes_percent.is_some() && rules.recovery_volume_count.is_some() {
        return Err(RarError::invalid_option(
            "recovery-volume percent and exact count are mutually exclusive",
        ));
    }
    // A zero percent is defined by the format as the minimum (`max(1, …)`) and
    // a zero count asks for no recovery volumes, so neither is rejected.
    if (rules.recovery_volumes_percent.is_some() || rules.recovery_volume_count.is_some())
        && rules.volume_size.is_none()
    {
        return Err(RarError::invalid_option(
            "recovery volumes require a data-volume size",
        ));
    }
    Ok(())
}

/// Internal metadata-policy projection shared by
/// [`WriterOptions`](crate::WriterOptions) and
/// [`AppendOptions`](crate::AppendOptions). One owner of the defaults and
/// policy fields keeps create and append from drifting apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WriteMetadataSettings {
    pub save_ctime: bool,
    pub save_atime: bool,
    pub save_mtime: bool,
    pub time_precision: TimePrecision,
    pub save_owner: bool,
    pub save_streams: bool,
    pub ignore_attributes: bool,
    pub blake2: bool,
    pub filters: FilterOptions,
    pub save_archive_metadata: bool,
    pub archive_metadata_time: Option<std::time::SystemTime>,
    pub archive_metadata_base: Option<String>,
}

impl Default for WriteMetadataSettings {
    fn default() -> Self {
        Self {
            save_ctime: false,
            save_atime: false,
            save_mtime: true,
            time_precision: TimePrecision::Nanoseconds,
            save_owner: false,
            save_streams: false,
            ignore_attributes: false,
            blake2: false,
            filters: FilterOptions::default(),
            save_archive_metadata: false,
            archive_metadata_time: None,
            archive_metadata_base: None,
        }
    }
}

/// Internal projection of `AppendOptions` into the write state, shared so new
/// member metadata options are applied by the same path create and append use.
#[derive(Default)]
pub(crate) struct AppendSettings {
    pub password: Option<Password>,
    pub volume_size: Option<u64>,
    pub dictionary_size: Option<DictionarySize>,
    pub save_archive_metadata: bool,
    pub archive_metadata_time: Option<std::time::SystemTime>,
    pub archive_metadata_base: Option<String>,
    pub save_ctime: bool,
    pub save_atime: bool,
    pub save_mtime: bool,
    pub time_precision_seconds: bool,
    pub save_owner: bool,
    pub save_streams: bool,
    pub ignore_attributes: bool,
    pub blake2: bool,
    pub filters: FilterOptions,
}

impl Default for CreateOptions {
    fn default() -> Self {
        Self {
            compression: ArchiveVersion::V50,
            solid: false,
            solid_reset: SolidReset::Continuous,
            quick_open: false,
            quick_open_auto: false,
            estimated_size: None,
            blake2: false,
            password: None,
            encrypt_headers: false,
            kdf_strength: DEFAULT_KDF_STRENGTH,
            recovery_percent: None,
            recovery_sectors: None,
            volume_sizes: Vec::new(),
            recovery_volumes_percent: None,
            recovery_volume_count: None,
            volume_size: None,
            old_numbering: false,
            demote_single_volume: true,
            dict_size_log: None,
            dict_size_bytes: None,
            rar4_dict_bits: None,
            force_v70: false,
            filters: FilterOptions::default(),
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
            threads: None,
        }
    }
}
