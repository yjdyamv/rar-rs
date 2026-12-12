//! Public option structs for archive creation and extraction.

use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use zeroize::Zeroizing;

use crate::crypto::{ENCR_PBKDF2_ITER_LOG, MAX_KDF_COUNT_LOG};

/// A password that wipes its own storage, prints as a placeholder, and cannot
/// be read back by accident.
///
/// `String` is the wrong type for a secret: it is `Clone` for free, prints in
/// full under `{:?}`/`{}`, and leaves its bytes behind when it is dropped
/// (the allocator reuses the block, and core dumps, swap and crash reporters
/// read what is still in it). This wrapper keeps the same ergonomics —
/// `From<&str>`/`From<String>` so builders still take literals, [`Deref`] to
/// `str` so `options.password.as_deref()` keeps working — while making the
/// two dangerous operations explicit:
///
/// * [`Debug`](std::fmt::Debug) prints `<redacted>` and the crate does not
///   implement `Display`, so a password cannot reach a log by accident;
/// * the buffer is zeroized on drop ([`Zeroizing`]), including every clone.
///
/// A copy that leaves the process is out of reach: `-p<value>` on the command
/// line is visible in the process list, and passing a `String` in means the
/// caller's own buffer is the caller's to wipe. What this type guarantees is
/// the copy *this crate* holds.
///
/// Equality is constant-time (`crypto::constant_time_eq`), so comparing options
/// does not leak where two passwords first differ.
///
/// There is no `Default`: an empty password is `None` everywhere in this
/// crate, so a password value is only ever created from something a caller
/// actually supplied.
#[derive(Clone)]
pub struct Password(Zeroizing<String>);

impl Password {
    /// Borrow the plaintext. Use it only where the bytes are genuinely
    /// needed (deriving keys, handing them to a foreign API) — anything that
    /// stores the returned `&str` in a `String` recreates the copy this type
    /// exists to avoid.
    #[must_use]
    pub fn expose(&self) -> &str {
        self.0.as_str()
    }
}

impl Deref for Password {
    type Target = str;

    fn deref(&self) -> &str {
        self.0.as_str()
    }
}

impl AsRef<str> for Password {
    fn as_ref(&self) -> &str {
        self.0.as_str()
    }
}

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

impl PartialEq for Password {
    fn eq(&self, other: &Self) -> bool {
        crate::crypto::constant_time_eq(self.0.as_bytes(), other.0.as_bytes())
    }
}

impl Eq for Password {}

impl From<&str> for Password {
    fn from(password: &str) -> Self {
        Self(Zeroizing::new(password.to_owned()))
    }
}

impl From<String> for Password {
    fn from(password: String) -> Self {
        Self(Zeroizing::new(password))
    }
}

impl From<&String> for Password {
    fn from(password: &String) -> Self {
        Self::from(password.as_str())
    }
}

impl From<Zeroizing<String>> for Password {
    fn from(password: Zeroizing<String>) -> Self {
        Self(password)
    }
}

impl From<&Password> for Password {
    fn from(password: &Password) -> Self {
        password.clone()
    }
}

/// The RAR5 key-derivation strength WinRAR writes (`2^15` chained HMAC-SHA256
/// iterations): the default for `CreateOptions::kdf_strength` and for
/// [`WriterOptions::kdf_strength`](crate::WriterOptions::kdf_strength).
///
/// WinRAR exposes no switch to change it, so a different value trades
/// compatibility-neutral cost (every RAR5 reader honours the stored field) for
/// resistance to offline password guessing. The format ceiling is
/// [`MAX_KDF_STRENGTH`](crate::MAX_KDF_STRENGTH).
pub const DEFAULT_KDF_STRENGTH: u8 = ENCR_PBKDF2_ITER_LOG;
use crate::error::{RarError, RarResult};
use crate::version::ArchiveVersion;

const MIN_DICTIONARY_BYTES: u64 = 128 * 1024;
const MAX_RAR5_DICTIONARY_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub(crate) const DEFAULT_RAR7_DICTIONARY_BYTES: u64 = 32 * 1024 * 1024;
pub(crate) const MAX_RAR7_DICTIONARY_BYTES: u64 = 126 * 1024 * 1024 * 1024;

/// Upper bound on a block's *declared* data size when the payload has to be
/// buffered in memory to be interpreted (archive comment "CMT", NTFS stream
/// "STM", quick-open "QO").
///
/// The RAR5 block reader only validates the header CRC, so a hand-made
/// archive can declare an arbitrarily large data area — a buffer sized
/// straight from that field would abort the process on allocation instead of
/// returning an error. Service payloads are metadata, not member data (member
/// data goes through the caller-configurable [`ExtractOptions`] limits), so
/// one fixed ceiling covers all of them. Owned here because it is also the
/// default of [`ExtractOptions::DEFAULT_MAX_METADATA_BYTES`]; the RAR5 parser
/// imports it from this leaf rather than the other way round.
pub(crate) const MAX_METADATA_BYTES: u64 = 64 * 1024 * 1024;

/// A validated dictionary size accepted by the RAR5 and RAR7 writers.
///
/// Sizes from 128 KiB through 4 GiB may be powers of two (with a RAR5
/// dictionary log) or arbitrary byte counts (RAR7-only, declared with the
/// 5-bit base plus 1/32 increment encoding). Any byte count through
/// 126 GiB is supported.
///
/// A size above 4 GiB selects RAR7 (v70) members. Under the default
/// compression version [`ArchiveVersion::V50`] that selection is
/// automatic, like WinRAR's `-md`: the request is capped at twice the
/// member size, so small members stay plain v50 and only members whose
/// effective dictionary exceeds 4 GiB are written as v70. Use
/// [`ArchiveVersion::V70`] to force v70 members for every member — this
/// is the only way to get a non-power-of-two dictionary through 4 GiB,
/// since a plain v50 member's `comp_dict_size` field is a log.
///
/// Lives in the option layer rather than with the writer facade: the RAR5
/// create policy names it too, and `format` must not depend on `archive`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DictionarySize(u64);

impl DictionarySize {
    /// Smallest supported dictionary size (128 KiB).
    pub const MIN: Self = Self(MIN_DICTIONARY_BYTES);
    /// Default dictionary requested for RAR5 and RAR7 creation (32 MiB).
    pub const DEFAULT: Self = Self(DEFAULT_RAR7_DICTIONARY_BYTES);
    /// Largest supported dictionary size (126 GiB).
    pub const MAX: Self = Self(MAX_RAR7_DICTIONARY_BYTES);

    /// Construct a dictionary size from a RAR5 log (`128 KiB << log`).
    pub fn from_rar5_log(log: u8) -> RarResult<Self> {
        if log > 15 {
            return Err(RarError::invalid_option(format!(
                "RAR5 dictionary log must be in 0..=15, got {log}"
            )));
        }
        Ok(Self(MIN_DICTIONARY_BYTES << log))
    }

    /// Return the dictionary size in bytes.
    pub const fn bytes(self) -> u64 {
        self.0
    }

    /// Return the RAR5 dictionary log, or `None` for a RAR7-only size
    /// (any request above 4 GiB or a non-power-of-two byte count, which
    /// only a v70 header can declare exactly).
    pub const fn rar5_log(self) -> Option<u8> {
        if self.0 <= MAX_RAR5_DICTIONARY_BYTES && self.0.is_power_of_two() {
            Some((self.0.trailing_zeros() - MIN_DICTIONARY_BYTES.trailing_zeros()) as u8)
        } else {
            None
        }
    }
}

impl TryFrom<u64> for DictionarySize {
    type Error = RarError;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        if !(MIN_DICTIONARY_BYTES..=MAX_RAR7_DICTIONARY_BYTES).contains(&value) {
            return Err(RarError::invalid_option(format!(
                "dictionary size must be in {MIN_DICTIONARY_BYTES}..={MAX_RAR7_DICTIONARY_BYTES} bytes, got {value}"
            )));
        }
        Ok(Self(value))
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
#[non_exhaustive]
pub enum SolidReset {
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
    /// never interfere. This field is only consulted when the `parallel`
    /// feature is enabled; without it compression is sequential regardless.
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
    if compression.is_legacy() && solid_reset == SolidReset::PerVolume {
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
    if version.is_legacy() || version.is_rar13() {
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

/// Options controlling extraction and buffered reads.
///
/// The defaults are deliberately safe: unsafe member names are rejected,
/// and per-file / total output sizes are bounded. Relax them only for
/// trusted archives.
///
/// Note: extraction to disk (`extract` / `extract_all`) is fully
/// streaming, so arbitrarily large members (multi-GiB) only need
/// `max_unpacked_bytes: None`. The 4 GiB default primarily guards the
/// in-memory `read` API, which materializes whole members in a `Vec`.
///
/// The type is `Clone` but deliberately not `Copy` (like
/// [`WriterOptions`](crate::WriterOptions)): it carries owned per-run policies
/// such as [`mark_web`](Self::mark_web).
///
/// Cloning copies the callback *handles*, not the closures: a clone made after
/// [`with_progress`](Self::with_progress) or
/// [`with_member_progress`](Self::with_member_progress) observes the same sink, while
/// replacing a callback on one value leaves the other's handle untouched.
/// Callbacks are `FnMut`, so they cannot be duplicated; clone before installing
/// callbacks when two operations need independent sinks.
///
/// # Stability
///
/// The field set is **additive**: a new policy field is a minor breaking
/// change for a caller that builds the struct with a full literal. Construct
/// it as `ExtractOptions { ..Default::default() }` so a new field only needs a
/// decision where it actually matters — the CLI's `ExtractRequest::options`
/// and the Node binding's option mapping list every field on purpose, while
/// tests and examples stay untouched.
///
/// # Equality
///
/// [`PartialEq`] compares every policy field but deliberately ignores
/// [`on_progress`](Self::on_progress): closures are not comparable, and two
/// runs configured identically except for their progress sink are the same
/// policy. Use [`same_policy_as`](Self::same_policy_as) when the intent needs
/// to be explicit in a test.
#[derive(Clone)]
pub struct ExtractOptions {
    /// Reject member names that could escape the destination directory
    /// (absolute paths, `..`, Windows drive components, NUL bytes) and
    /// verify resolved paths stay inside the destination.
    pub safe_paths: bool,
    /// Keep Windows-hostile member names as written (WinRAR's `-oni`): a
    /// reserved device name such as `aux` is extracted literally instead of
    /// becoming `_aux`, and a trailing dot/space is left alone (the OS may
    /// still normalize it, which is why WinRAR refuses that case). A no-op on
    /// POSIX and when [`safe_paths`](Self::safe_paths) is false. `:` still
    /// becomes `_`, because it names a drive or an alternate data stream.
    pub allow_incompatible_names: bool,
    /// Maximum uncompressed bytes allowed for a single member
    /// (`None` = unlimited).
    pub max_unpacked_bytes: Option<u64>,
    /// Maximum total uncompressed bytes allowed across one extraction
    /// (`None` = unlimited).
    pub max_total_unpacked_bytes: Option<u64>,
    /// Extraction worker threads for this run (like `-mt<N>`), mirroring
    /// [`WriterOptions::threads`](crate::WriterOptions). `None` falls back to
    /// [`set_extraction_threads`](crate::set_extraction_threads) and then to
    /// automatic sizing; `Some(0)` selects automatic sizing without consulting
    /// the global setting. Scoped to the run, so concurrent extractions with
    /// different counts do not configure each other. Like the writer's, the
    /// field is only consulted when the `parallel` feature is enabled;
    /// without it extraction is sequential regardless.
    pub threads: Option<usize>,
    /// Propagate the archive file's Mark of the Web onto every extracted file
    /// (WinRAR's `-om`); `None` disables it. See [`MarkOfTheWeb`]. A no-op on
    /// non-Windows platforms.
    pub mark_web: Option<MarkOfTheWeb>,
    /// Extract members flat: each member is written to the destination
    /// directory under its basename (no directory tree), like `rar e` /
    /// `unrar e`. The safe-path policy still applies — the member name is
    /// sanitized and contained before its basename is used.
    pub flat_paths: bool,
    /// Skip members whose destination already exists (like `-o-`): no
    /// overwrites, and existing files are left untouched.
    pub skip_existing: bool,
    /// Rename the destination automatically when it already exists
    /// (like `-or`): `name.ext` becomes `name(1).ext`, `name(2).ext`, ...
    pub auto_rename: bool,
    /// Ask the installed overwrite prompt about every existing destination,
    /// like WinRAR's interactive console mode. The prompt is installed with
    /// [`ArchiveReader::set_overwrite_prompt`](crate::ArchiveReader::set_overwrite_prompt);
    /// with none installed this falls back to skipping, so setting the flag
    /// alone never overwrites. `-y` / `-o+` / `-o-` / `-or` take precedence
    /// (the CLI does not set the flag in those cases).
    pub prompt_overwrite: bool,
    /// Freshen (`-f`): extract a member only when its destination exists and
    /// the archived modification time is newer; a missing destination is
    /// skipped.
    pub freshen: bool,
    /// Update (`-u`): like [`freshen`](Self::freshen), but a missing
    /// destination is extracted. Takes precedence when both are set.
    pub update: bool,
    /// Keep partially extracted files when a member fails to decode
    /// (like `-kb`): the incomplete output is left on disk.
    pub keep_broken: bool,
    /// Restore the modification time from the member header on extraction
    /// (WinRAR's default; `-ts-`/`-tsm-` clear it). Defaults to true.
    pub set_mtime: bool,
    /// Also restore the creation time (Windows) from the FILE_TIME extra
    /// record (like WinRAR's `-tsc` on extraction). Ignored on Unix,
    /// where the change time cannot be set.
    pub set_creation_time: bool,
    /// Also restore the last access time from the FILE_TIME extra record
    /// (like WinRAR's `-tsa` on extraction).
    pub set_access_time: bool,
    /// Maximum dictionary size accepted when decoding a member
    /// (`None` = unlimited). Defaults to 4 GiB, like WinRAR, which
    /// refuses archives whose dictionary exceeds 4 GiB (RAR7) unless
    /// `-mdx<size>` raises the cap.
    pub max_dict_size: Option<u64>,
    /// Maximum RAR5 key-derivation strength accepted from an archive: the KDF
    /// runs `2^strength` chained HMAC-SHA256 iterations, and the strength is
    /// just a header byte, so an archive can ask for up to 24 (16M
    /// iterations, several seconds of CPU per password attempt). WinRAR's own
    /// default is 15.
    ///
    /// The default here is the format maximum (24), so ordinary archives are
    /// untouched. Lower it when reading untrusted archives in bulk: a member
    /// or header encrypted at a higher strength is then rejected with a clear
    /// error instead of burning that CPU. Raising it above 24 has no effect —
    /// the format does not allow more.
    pub max_kdf_strength: u8,
    /// Ceiling on the *declared* size of a service payload that has to be
    /// buffered whole to be interpreted: the archive comment (`CMT`) and NTFS
    /// alternate data streams (`STM`).
    ///
    /// Those sizes come from the block header and only the header CRC is
    /// checked — which a hand-made archive can compute for any value — so
    /// without a ceiling a hostile block makes the reader allocate the
    /// declared size and abort instead of failing. Defaults to
    /// [`Self::DEFAULT_MAX_METADATA_BYTES`] (64 MiB); raise it for archives
    /// with genuinely large alternate data streams, or pass `None` to remove
    /// the bound entirely for archives you trust.
    ///
    /// The quick-open record is not covered: it is consumed while the archive
    /// is being opened, before any caller options apply, so it always uses
    /// the default ceiling.
    pub max_metadata_bytes: Option<u64>,
    /// Skip link/copy redirect members during extraction (`-ol-`: WinRAR
    /// skips symbolic links when this switch is present).
    pub skip_links: bool,
    /// Extract links with dangerous targets as-is (`-ola`): the link safety
    /// checks (`safe_paths` for link bodies) are disabled. Placing links
    /// outside the destination is a security risk; only use this for
    /// trusted archives.
    pub allow_unsafe_links: bool,
    /// Write a member that carries a VERSION extra record (WinRAR `-ver`) as
    /// `name;N` instead of `name`. Off by default, which is WinRAR's default
    /// extraction (the old versions are not selected at all); the CLI turns
    /// it on for `-ver` without a number, where WinRAR extracts every version
    /// keeping the version in the file name.
    pub file_version_suffix: bool,
    /// Remove this archive-internal path prefix from member names when
    /// deriving destination paths (WinRAR's `-ap<path>` on extraction: "path
    /// is removed from file names"). A member that does not carry the prefix
    /// keeps its full name; one named exactly the prefix is skipped. The
    /// command-line member masks are matched against the *unstripped* names,
    /// and with the prefix set official UnRAR/Rar match no command-line mask
    /// at all — the CLI enforces that part.
    pub strip_path_prefix: Option<String>,
    /// What a whole-archive extraction does when one member fails to decode,
    /// verify, or install.
    ///
    /// [`ExtractErrorPolicy::Abort`] (the default) propagates the first
    /// failure out of the run, matching WinRAR. [`Collect`](ExtractErrorPolicy::Collect)
    /// keeps going and records every failure in
    /// [`ExtractionReport::failures`](crate::ExtractionReport::failures), so a
    /// front end can report which members it could not extract instead of
    /// losing the whole run to the first bad one. A cancellation is never
    /// collected: it always aborts.
    pub error_policy: ExtractErrorPolicy,
    /// Progress callback for a whole-archive extraction, invoked as
    /// `(bytes_written, bytes_total)` where `bytes_total` is the summed
    /// uncompressed size of the catalog.
    ///
    /// **Granularity:** `bytes_written` advances once per member, after that
    /// member has been fully written and installed. Members are staged through
    /// a temporary sibling and installed, so there is no meaningful
    /// intermediate byte count to publish — but a run dominated by one very
    /// large member therefore reports little until it lands.
    ///
    /// Like [`Self::threads`] the sink is scoped to one run, so concurrent
    /// extractions do not observe each other's progress. It is a per-run
    /// policy rather than a reader setting because two extractions through one
    /// reader must be able to report to different callers. The callback runs
    /// on the extracting thread and a panic inside it is swallowed, so it
    /// cannot abort the extraction.
    pub on_progress: Option<ExtractionProgress>,
    /// Display-only in-flight byte counter for one member.
    ///
    /// Invoked as `(catalog_index, bytes_written_so_far, member_unpacked_size)`
    /// while a member's decoded bytes are being written to its temporary
    /// staging file. Unlike [`Self::on_progress`] this does **not** promise
    /// that the bytes have landed: the staging file is installed atomically
    /// afterwards, so a failing run has reported bytes it then discarded. It
    /// exists for progress displays that need a percentage before the member
    /// finishes (a single multi-gigabyte member otherwise sits at 0% until it
    /// lands). Also driven for `t`: the serial verification loop wraps its
    /// sink in the same counter.
    ///
    /// A run that installs this sink still takes the serial extraction and
    /// verification paths, because the whole-catalog sink is shared.
    pub on_member_bytes: Option<ExtractionMemberBytes>,
    /// Cooperative cancellation flag for just this run.
    ///
    /// Set it with [`ExtractOptions::with_cancel`]; the extraction returns
    /// [`RarError::Cancelled`] at its next check point after the flag is
    /// raised. The flag is installed on the reader for the duration of the
    /// call and the reader's previous flag is restored afterwards, so two
    /// runs through one reader can be cancelled independently. `None` keeps
    /// whatever [`ArchiveReader::set_cancel_flag`](crate::ArchiveReader::set_cancel_flag)
    /// installed.
    pub cancel: Option<Arc<AtomicBool>>,
    /// Restore stored attributes on extracted members (`-ai` clears this:
    /// WinRAR's "ignore attributes" leaves the filesystem defaults in place).
    pub ignore_attributes: bool,
}

impl ExtractOptions {
    /// Default dictionary cap (`Some(4 GiB)`), like WinRAR, which refuses
    /// archives whose dictionary exceeds 4 GiB (RAR7) unless `-mdx<size>`
    /// raises the cap.
    pub const DEFAULT_MAX_DICT_SIZE: u64 = 4 * 1024 * 1024 * 1024;

    /// Default service-payload ceiling (64 MiB): generous enough for real
    /// comments and alternate data streams, small enough that a forged size
    /// cannot drive an enormous allocation.
    pub const DEFAULT_MAX_METADATA_BYTES: u64 = MAX_METADATA_BYTES;

    /// The effective service-payload ceiling; `None` means unbounded.
    pub(crate) fn metadata_limit(&self) -> u64 {
        self.max_metadata_bytes.unwrap_or(u64::MAX)
    }

    /// Reject limits that cannot mean what the caller asked for: a zero cap
    /// silently rejects every member. (The per-member ≤ total cross-check lives
    /// in the CLI, where both caps are `Option`s from flags; the library's
    /// defaults make `max_unpacked_bytes` a large `Some`, so the same
    /// comparison here would wrongly reject a caller who only lowers the total
    /// cap.)
    pub(crate) fn validate(&self) -> RarResult<()> {
        for (name, value) in [
            ("max_unpacked_bytes", self.max_unpacked_bytes),
            ("max_total_unpacked_bytes", self.max_total_unpacked_bytes),
            ("max_dict_size", self.max_dict_size),
            ("max_metadata_bytes", self.max_metadata_bytes),
        ] {
            if value == Some(0) {
                return Err(RarError::invalid_option(format!(
                    "{name} must be greater than zero"
                )));
            }
        }
        Ok(())
    }

    /// Install a whole-run progress callback: `(bytes_written, bytes_total)`,
    /// where total is the summed unpacked size of the extracted members.
    ///
    /// ```no_run
    /// # use rar_rs::{ArchiveReader, ExtractOptions};
    /// # fn main() -> rar_rs::RarResult<()> {
    /// let mut reader = ArchiveReader::open("archive.rar")?;
    /// let options = ExtractOptions::default().with_progress(|done, total| {
    ///     eprintln!("{done}/{total}");
    /// });
    /// reader.extract_all_with_options("out", options)?;
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn with_progress(mut self, progress: impl FnMut(u64, u64) + Send + 'static) -> Self {
        self.on_progress = Some(Arc::new(std::sync::Mutex::new(Some(Box::new(progress)))));
        self
    }

    /// Install the in-flight per-member byte counter; see
    /// [`Self::on_member_bytes`].
    #[must_use]
    pub fn with_member_progress(
        mut self,
        progress: impl FnMut(usize, u64, u64) + Send + 'static,
    ) -> Self {
        self.on_member_bytes = Some(Arc::new(std::sync::Mutex::new(Some(Box::new(progress)))));
        self
    }

    /// Cancel this run when `flag` is raised; see [`Self::cancel`].
    #[must_use]
    pub fn with_cancel(mut self, flag: Arc<AtomicBool>) -> Self {
        self.cancel = Some(flag);
        self
    }

    /// Whether `other` carries the same extraction policy as `self`.
    ///
    /// Equivalent to `==` except that it says out loud that the progress
    /// callback is not part of the comparison (see the type's notes on
    /// equality).
    pub fn same_policy_as(&self, other: &Self) -> bool {
        self == other
    }
}

impl PartialEq for ExtractOptions {
    /// Compares every policy field; [`Self::on_progress`] is ignored because
    /// closures are not comparable.
    fn eq(&self, other: &Self) -> bool {
        let Self {
            safe_paths,
            allow_incompatible_names,
            max_unpacked_bytes,
            max_total_unpacked_bytes,
            threads,
            mark_web,
            flat_paths,
            skip_existing,
            auto_rename,
            prompt_overwrite,
            freshen,
            update,
            keep_broken,
            set_mtime,
            set_creation_time,
            set_access_time,
            max_dict_size,
            max_kdf_strength,
            max_metadata_bytes,
            skip_links,
            allow_unsafe_links,
            file_version_suffix,
            strip_path_prefix,
            error_policy,
            ignore_attributes,
            // Not comparable by design.
            on_progress: _,
            on_member_bytes: _,
            cancel: _,
        } = self;
        *safe_paths == other.safe_paths
            && *allow_incompatible_names == other.allow_incompatible_names
            && *max_unpacked_bytes == other.max_unpacked_bytes
            && *max_total_unpacked_bytes == other.max_total_unpacked_bytes
            && *threads == other.threads
            && *mark_web == other.mark_web
            && *flat_paths == other.flat_paths
            && *skip_existing == other.skip_existing
            && *auto_rename == other.auto_rename
            && *prompt_overwrite == other.prompt_overwrite
            && *freshen == other.freshen
            && *update == other.update
            && *keep_broken == other.keep_broken
            && *set_mtime == other.set_mtime
            && *set_creation_time == other.set_creation_time
            && *set_access_time == other.set_access_time
            && *max_dict_size == other.max_dict_size
            && *max_kdf_strength == other.max_kdf_strength
            && *max_metadata_bytes == other.max_metadata_bytes
            && *skip_links == other.skip_links
            && *allow_unsafe_links == other.allow_unsafe_links
            && *file_version_suffix == other.file_version_suffix
            && *strip_path_prefix == other.strip_path_prefix
            && *ignore_attributes == other.ignore_attributes
            && *error_policy == other.error_policy
    }
}

impl Eq for ExtractOptions {}

impl std::fmt::Debug for ExtractOptions {
    /// Renders every policy field; the progress sink is shown as installed or
    /// not, since a closure has no meaningful representation.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtractOptions")
            .field("safe_paths", &self.safe_paths)
            .field("allow_incompatible_names", &self.allow_incompatible_names)
            .field("max_unpacked_bytes", &self.max_unpacked_bytes)
            .field("max_total_unpacked_bytes", &self.max_total_unpacked_bytes)
            .field("threads", &self.threads)
            .field("mark_web", &self.mark_web)
            .field("flat_paths", &self.flat_paths)
            .field("skip_existing", &self.skip_existing)
            .field("auto_rename", &self.auto_rename)
            .field("prompt_overwrite", &self.prompt_overwrite)
            .field("freshen", &self.freshen)
            .field("update", &self.update)
            .field("keep_broken", &self.keep_broken)
            .field("set_mtime", &self.set_mtime)
            .field("set_creation_time", &self.set_creation_time)
            .field("set_access_time", &self.set_access_time)
            .field("max_dict_size", &self.max_dict_size)
            .field("max_kdf_strength", &self.max_kdf_strength)
            .field("max_metadata_bytes", &self.max_metadata_bytes)
            .field("skip_links", &self.skip_links)
            .field("allow_unsafe_links", &self.allow_unsafe_links)
            .field("file_version_suffix", &self.file_version_suffix)
            .field("strip_path_prefix", &self.strip_path_prefix)
            .field("error_policy", &self.error_policy)
            .field(
                "on_progress",
                &if self.on_progress.is_some() {
                    "Some(callback)"
                } else {
                    "None"
                },
            )
            .field(
                "on_member_bytes",
                &if self.on_member_bytes.is_some() {
                    "Some(callback)"
                } else {
                    "None"
                },
            )
            .field(
                "cancel",
                &if self.cancel.is_some() {
                    "Some(flag)"
                } else {
                    "None"
                },
            )
            .finish()
    }
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            safe_paths: true,
            allow_incompatible_names: false,
            max_unpacked_bytes: Some(4 * 1024 * 1024 * 1024),
            max_total_unpacked_bytes: Some(32 * 1024 * 1024 * 1024),
            threads: None,
            mark_web: None,
            flat_paths: false,
            skip_existing: false,
            auto_rename: false,
            prompt_overwrite: false,
            freshen: false,
            update: false,
            keep_broken: false,
            set_mtime: true,
            set_creation_time: false,
            set_access_time: false,
            max_dict_size: Some(Self::DEFAULT_MAX_DICT_SIZE),
            max_kdf_strength: MAX_KDF_COUNT_LOG,
            max_metadata_bytes: Some(Self::DEFAULT_MAX_METADATA_BYTES),
            skip_links: false,
            allow_unsafe_links: false,
            file_version_suffix: false,
            strip_path_prefix: None,
            error_policy: ExtractErrorPolicy::Abort,
            on_progress: None,
            on_member_bytes: None,
            cancel: None,
            ignore_attributes: false,
        }
    }
}

/// What a whole-archive extraction does when one member fails.
///
/// The default keeps WinRAR's behaviour: the first failing member ends the
/// run. A front end that wants to report per-member progress and outcome
/// (an editor, a backup tool) usually wants
/// [`Collect`](Self::Collect) instead, so one unreadable member does not hide
/// the rest of the archive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ExtractErrorPolicy {
    /// Stop at the first failing member and return its error. The default.
    #[default]
    Abort,
    /// Record a failing member in the report and continue with the next one.
    ///
    /// The run still succeeds (returning a report whose
    /// [`failures`](crate::ExtractionReport::failures) is non-empty), so a
    /// caller that wants a non-zero outcome must check
    /// [`failed_count`](crate::ExtractionReport::failed_count) itself — this
    /// layer does not guess whether a partial result is acceptable.
    /// Cancellation always aborts regardless of this setting.
    Collect,
}

/// Progress sink for one whole-archive extraction.
///
/// Cloning [`ExtractOptions`] shares the sink, so the run that consumes it and
/// the options value it came from report to the same callback. It is a trait
/// object behind an `Arc<Mutex<..>>` rather than a bare `Box<dyn FnMut>` on
/// purpose: `ExtractOptions` must stay `Clone` (the reader stores a copy per
/// call) and `Send` (one extraction may run its writes on pool threads).
///
/// Reach it through [`ExtractOptions::on_progress`]; the callback is invoked
/// as `(bytes_written, bytes_total)`.
pub type ExtractionProgress = std::sync::Arc<std::sync::Mutex<Option<ExtractionCallback>>>;

/// The bare callback an [`ExtractionProgress`] sink carries.
///
/// The extraction run takes the closure out of the sink and moves it into its
/// own tracker, so the sink never allocates a second wrapper around it.
pub type ExtractionCallback = Box<dyn FnMut(u64, u64) + Send>;

/// In-flight per-member byte sink: `(catalog_index, bytes_written, member_size)`.
pub type ExtractionMemberBytes =
    std::sync::Arc<std::sync::Mutex<Option<ExtractionMemberBytesCallback>>>;

/// The bare callback an [`ExtractionMemberBytes`] sink carries.
pub type ExtractionMemberBytesCallback = Box<dyn FnMut(usize, u64, u64) + Send>;

/// The answer the interactive overwrite prompt gave for one destination
/// (WinRAR's `Y`/`N`/`A`/`R`/`Q` on an existing file).
///
/// [`ExtractOptions::prompt_overwrite`] makes the extraction loop ask the
/// installed [`OverwritePrompt`] for one of these before replacing a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverwriteChoice {
    /// Yes: overwrite this destination.
    Overwrite,
    /// No: leave this destination untouched.
    Skip,
    /// All: overwrite this and every later existing destination. The prompt
    /// callback is responsible for remembering this and answering the later
    /// calls without asking again.
    OverwriteAll,
    /// Rename: write to the next free `name(N).ext` instead.
    Rename,
    /// Quit: abort the extraction with [`RarError::Cancelled`].
    Quit,
}

/// Callback asked for each existing destination when
/// [`ExtractOptions::prompt_overwrite`] is set.
///
/// Installed with
/// [`ArchiveReader::set_overwrite_prompt`](crate::ArchiveReader::set_overwrite_prompt).
/// The library never reads the terminal itself, so a front end supplies the
/// prompt (and any "all" state) here.
pub type OverwritePrompt = dyn Fn(&std::path::Path) -> OverwriteChoice + Send + Sync;

/// Mark of the Web propagation for extraction (WinRAR's `-om`).
///
/// Browsers tag downloaded files with a `Zone.Identifier` alternate data
/// stream; when set as [`ExtractOptions::mark_web`], the archive file's
/// own stream is copied onto every extracted file. Windows only: the
/// setting is ignored on other platforms, where the concept does not exist.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MarkOfTheWeb {
    /// Copy every field; when `false` only the security zone value
    /// (`ZoneId=`) is propagated, matching `-om` without the `1` modifier.
    pub all_fields: bool,
    /// Restrict propagation to these file extensions (lowercase, no
    /// leading dot); `None` propagates to every extracted file.
    pub extensions: Option<Vec<String>>,
}

/// Parse a WinRAR `-md<size>[k|m|g]` dictionary size into the
/// `(dict_size_log, dict_size_bytes)` pair used by the internal
/// `CreateOptions`. No unit means MiB.
///
/// Sizes in the RAR5 range (128 KiB ..= 4 GiB) must be a power of two and
/// map to a dict log (WinRAR rejects e.g. `-md3m` with "Unknown option");
/// WinRAR also accepts the power-of-two values down to RAR4's 64 KiB window
/// (`-md64k`) and clamps them up to the 128 KiB RAR5 floor (log 0). Anything
/// above 4 GiB is accepted as-is (RAR7 v70 members), capped at the exactly
/// encodable maximum of 126 GiB (a 64 GiB base plus 31/32).
///
/// Non-power-of-two sizes through 4 GiB are rejected here (`None`): a plain
/// v50 header has no way to carry them, matching WinRAR. Callers that
/// force v70 members (the `-ma7` extension, `format: "rar7"`) should fall
/// back to [`parse_dict_bytes`], which accepts any byte count in the
/// supported range for the v70 byte-dictionary header field.
///
/// Returns `None` for empty, unparsable or out-of-range values.
pub fn parse_dict_size(s: &str) -> Option<(Option<u8>, Option<u64>)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (num, mult) = match s.chars().last() {
        Some('k') | Some('K') => (&s[..s.len() - 1], 1024u64),
        Some('m') | Some('M') => (&s[..s.len() - 1], 1024 * 1024),
        Some('g') | Some('G') => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1024 * 1024),
    };
    let bytes = num
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(mult))
        // WinRAR takes a power-of-two request down to RAR4's 64 KiB window
        // (`-md64k`); anything lower is "Unknown option".
        .filter(|b| *b >= 64 * 1024)?;
    if bytes <= 4 * 1024 * 1024 * 1024 {
        if !bytes.is_power_of_two() {
            return None;
        }
        // The RAR5 dictionary floor is 128 KiB, so WinRAR clamps a 64 KiB
        // request up to it. 128 KiB = 2^17, so log = trailing_zeros - 17.
        let bytes = bytes.max(128 * 1024);
        return Some((Some((bytes.trailing_zeros() - 17) as u8), None));
    }
    if bytes > MAX_RAR7_DICTIONARY_BYTES {
        return None;
    }
    Some((None, Some(bytes)))
}

/// Parse a WinRAR-style dictionary size into a raw byte count without the
/// RAR5 power-of-two gate: the escape hatch for forces v70 (`-ma7` /
/// `format: "rar7"`) that need a small non-power-of-two dictionary such as
/// 6 MiB. Any supported range passes; returns `None` for empty, unparsable
/// or out-of-range values.
pub fn parse_dict_bytes(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (num, mult) = match s.chars().last() {
        Some('k') | Some('K') => (&s[..s.len() - 1], 1024u64),
        Some('m') | Some('M') => (&s[..s.len() - 1], 1024 * 1024),
        Some('g') | Some('G') => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1024 * 1024),
    };
    parse_dict_bytes_with_floor(num, mult, MIN_DICTIONARY_BYTES)
}

/// Parse a WinRAR-style `-md<size>[k|m|g]` with RAR4's 64 KiB dictionary
/// floor — below the RAR5 minimum [`parse_dict_bytes`] enforces, but a
/// `-ma4` `-md` may request it (WinRAR 6.23 accepts `-md64k`). Returns
/// `None` outside 64 KiB ..= 126 GiB.
pub fn parse_dict_size_rar4(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (num, mult) = match s.chars().last() {
        Some('k') | Some('K') => (&s[..s.len() - 1], 1024u64),
        Some('m') | Some('M') => (&s[..s.len() - 1], 1024 * 1024),
        Some('g') | Some('G') => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1024 * 1024),
    };
    parse_dict_bytes_with_floor(num, mult, 64 * 1024)
}

/// Shared tail of the raw dictionary parsers: `num` scaled by `mult`, bounded
/// to `floor ..= ` the RAR7-encodable maximum.
fn parse_dict_bytes_with_floor(num: &str, mult: u64, floor: u64) -> Option<u64> {
    let bytes = num
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(mult))
        .filter(|b| (floor..=MAX_RAR7_DICTIONARY_BYTES).contains(b))?;
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::{MAX_RAR7_DICTIONARY_BYTES, parse_dict_bytes, parse_dict_size};

    #[test]
    fn extract_options_validate_accepts_huge_caps() {
        let opts = super::ExtractOptions {
            max_unpacked_bytes: Some(u64::MAX),
            max_total_unpacked_bytes: Some(u64::MAX),
            max_dict_size: Some(u64::MAX),
            max_metadata_bytes: Some(u64::MAX),
            threads: Some(usize::MAX),
            ..super::ExtractOptions::default()
        };
        assert!(opts.validate().is_ok());
    }

    #[test]
    fn extract_options_validate_rejects_zero_caps() {
        let base = super::ExtractOptions::default();
        assert!(base.validate().is_ok());
        for zero in [
            super::ExtractOptions {
                max_unpacked_bytes: Some(0),
                ..base.clone()
            },
            super::ExtractOptions {
                max_total_unpacked_bytes: Some(0),
                ..base.clone()
            },
            super::ExtractOptions {
                max_dict_size: Some(0),
                ..base.clone()
            },
            super::ExtractOptions {
                max_metadata_bytes: Some(0),
                ..base.clone()
            },
        ] {
            assert!(zero.validate().is_err());
        }
    }

    #[test]
    fn dict_size_parses_rar5_range() {
        assert_eq!(parse_dict_size("128k"), Some((Some(0), None)));
        // A 64 KiB request is accepted and clamped up to the 128 KiB floor.
        assert_eq!(parse_dict_size("64k"), Some((Some(0), None)));
        assert_eq!(parse_dict_size("1m"), Some((Some(3), None)));
        assert_eq!(parse_dict_size("32m"), Some((Some(8), None)));
        assert_eq!(parse_dict_size("4g"), Some((Some(15), None)));
        // No unit means MiB.
        assert_eq!(parse_dict_size("64"), Some((Some(9), None)));
        // Case-insensitive suffix.
        assert_eq!(parse_dict_size("128K"), Some((Some(0), None)));
    }

    #[test]
    fn dict_size_rejects_invalid_rar5_values() {
        // Below the 128 KiB floor, non-power-of-two, unparsable, empty.
        assert_eq!(parse_dict_size("1k"), None);
        assert_eq!(parse_dict_size("3m"), None);
        assert_eq!(parse_dict_size("abc"), None);
        assert_eq!(parse_dict_size(""), None);
    }

    #[test]
    fn dict_size_parses_v70_range() {
        assert_eq!(
            parse_dict_size("5g"),
            Some((None, Some(5 * 1024 * 1024 * 1024)))
        );
        assert_eq!(
            parse_dict_size("64g"),
            Some((None, Some(64 * 1024 * 1024 * 1024)))
        );
        assert_eq!(
            parse_dict_size("126g"),
            Some((None, Some(MAX_RAR7_DICTIONARY_BYTES)))
        );
        assert_eq!(parse_dict_size("127g"), None);
        assert_eq!(parse_dict_size("128g"), None);
    }

    #[test]
    fn dict_bytes_parses_non_power_of_two_for_v70() {
        // The v70 escape hatch accepts the sizes parse_dict_size rejects.
        assert_eq!(parse_dict_bytes("6m"), Some(6 * 1024 * 1024));
        assert_eq!(parse_dict_bytes("6M"), Some(6 * 1024 * 1024));
        assert_eq!(parse_dict_bytes("3g"), Some(3 * 1024 * 1024 * 1024));
        assert_eq!(parse_dict_bytes("128k"), Some(128 * 1024));
        assert_eq!(parse_dict_bytes("32m"), Some(32 * 1024 * 1024));
        assert_eq!(parse_dict_bytes("126g"), Some(MAX_RAR7_DICTIONARY_BYTES));
        // Out of range / unparsable still rejected.
        assert_eq!(parse_dict_bytes("1k"), None);
        assert_eq!(parse_dict_bytes("127g"), None);
        assert_eq!(parse_dict_bytes("abc"), None);
        assert_eq!(parse_dict_bytes(""), None);
    }
}

#[cfg(test)]
mod password_tests {
    use super::Password;
    use zeroize::Zeroizing;

    #[test]
    fn debug_never_prints_the_secret() {
        let password = Password::from("hunter2");
        assert_eq!(format!("{password:?}"), "<redacted>");
        let carrier = Some(password.clone());
        assert!(!format!("{carrier:?}").contains("hunter2"));
    }

    #[test]
    fn every_source_keeps_the_bytes() {
        for password in [
            Password::from("hunter2"),
            Password::from(String::from("hunter2")),
            Password::from(&String::from("hunter2")),
            Password::from(Zeroizing::new(String::from("hunter2"))),
            Password::from(&Password::from("hunter2")),
        ] {
            assert_eq!(password.expose(), "hunter2");
            assert_eq!(password.as_ref(), "hunter2");
            assert_eq!(&*password, "hunter2");
        }
    }

    #[test]
    fn equality_compares_the_whole_secret() {
        assert_eq!(Password::from("same"), Password::from(String::from("same")));
        assert_ne!(Password::from("same"), Password::from("same "));
        assert_ne!(Password::from("same"), Password::from("diff"));
    }

    #[test]
    fn empty_is_a_value_not_a_default() {
        assert_eq!(Password::from("").expose(), "");
        assert_ne!(Password::from(""), Password::from("x"));
    }
}
