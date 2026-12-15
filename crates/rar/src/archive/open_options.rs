//! Open and scan options: [`OpenOptions`], [`SalvageOptions`], [`ScanStrategy`]
//! and [`RecoveryRecord`]. Split out of `reader.rs`; the [`ArchiveReader`](crate::ArchiveReader)
//! facade stays there.

use std::fmt;

use crate::options::{CancelToken, Password};

/// Strength of an archive's inline recovery record.
///
/// RAR5 records are sized as a percentage of the protected prefix; legacy
/// (RAR 1.5–4.x) records are sized in 512-byte parity sectors. The variants
/// match the units [`ArchiveEditor`](crate::ArchiveEditor)'s recovery edits
/// take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryRecord {
    /// RAR5: percentage of the protected prefix covered by parity.
    Percent(u8),
    /// RAR 1.5–4.x: number of 512-byte parity sectors.
    Sectors(u32),
}

/// Controls how an [`ArchiveReader`](crate::ArchiveReader) discovers archive entries while opening.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScanStrategy {
    /// Scan the archive's blocks to build the complete entry catalog.
    #[default]
    Full,
    /// Prefer the RAR5 quick-open record and transparently fall back to a full
    /// scan when the record is unavailable or unusable.
    ///
    /// The record is not the whole member list: WinRAR caches a file header
    /// only for members whose packed data run exceeds 4 KiB, so directories,
    /// zero-byte and small members are missing from it. Use this only when
    /// the catalog is a stepping stone to reading named members (whose
    /// headers are cached by construction); a lister must use
    /// [`ScanStrategy::QuickOpenComplete`] instead.
    PreferQuickOpen,
    /// Prefer the quick-open record, then complete it with a header-only scan
    /// when the record may be partial.
    ///
    /// Cost is still O(record + headers) with no payload reads, and the
    /// catalog is guaranteed to match [`ScanStrategy::Full`] whenever the
    /// archive is intact (a scan that never reaches the end-of-archive block,
    /// e.g. a truncated archive, is not retried).
    QuickOpenComplete,
}

/// Options used by [`ArchiveReader::open_with`](crate::ArchiveReader::open_with).
///
/// Fields are private so new options can be added without breaking struct
/// literals. Configure values through the builder methods.
///
/// # Equality
///
/// [`PartialEq`] compares the opening policy (password, scan strategy and KDF
/// ceiling) and deliberately ignores the cancellation token. Use
/// [`same_policy_as`](Self::same_policy_as) when that intent should be
/// explicit.
#[derive(Clone, Default)]
pub struct OpenOptions {
    pub(crate) password: Option<Password>,
    pub(crate) scan_strategy: ScanStrategy,
    pub(crate) max_kdf_strength: Option<u8>,
    pub(crate) cancel: Option<CancelToken>,
}

impl OpenOptions {
    /// Create options using a full scan and no password.
    pub fn new() -> Self {
        Self::default()
    }

    /// Split into the values the archive shell installs before the scan.
    pub(crate) fn into_parts(
        self,
    ) -> (
        Option<Password>,
        ScanStrategy,
        Option<u8>,
        Option<CancelToken>,
    ) {
        (
            self.password,
            self.scan_strategy,
            self.max_kdf_strength,
            self.cancel,
        )
    }

    /// Install a cancellation token for the open scan and later default
    /// operations through this handle. Per-run options may override it.
    #[must_use]
    pub fn with_cancel(mut self, cancel: impl Into<CancelToken>) -> Self {
        self.cancel = Some(cancel.into());
        self
    }

    /// Supply the password used to decrypt archive headers or member data.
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

    /// Select how the entry catalog is discovered.
    #[must_use]
    pub fn scan_strategy(mut self, strategy: ScanStrategy) -> Self {
        self.scan_strategy = strategy;
        self
    }

    /// Refuse an archive whose key-derivation strength exceeds `max` (see
    /// [`ExtractOptions::max_kdf_strength`](crate::options::ExtractOptions::max_kdf_strength)).
    ///
    /// Unset keeps the format maximum, so ordinary archives are unaffected.
    /// Lower it before opening archives from an untrusted source: the
    /// strength is a plain header byte, and at 24 the derivation is roughly
    /// 16M chained HMAC-SHA256 passes — seconds of CPU that would otherwise be
    /// spent before the caller can look at the archive.
    #[must_use]
    pub fn max_kdf_strength(mut self, max: u8) -> Self {
        self.max_kdf_strength = Some(max);
        self
    }

    /// Whether `other` carries the same open policy as `self`.
    pub fn same_policy_as(&self, other: &Self) -> bool {
        self == other
    }
}

impl PartialEq for OpenOptions {
    fn eq(&self, other: &Self) -> bool {
        self.password == other.password
            && self.scan_strategy == other.scan_strategy
            && self.max_kdf_strength == other.max_kdf_strength
    }
}

impl Eq for OpenOptions {}

/// Options used by [`ArchiveReader::open_salvage_with`](crate::ArchiveReader::open_salvage_with).
///
/// A salvage scan always reads the full block stream, so there is no
/// [`ScanStrategy`] here: the only knobs are the password and the ceiling on
/// the archive's header key-derivation strength. Equality ignores the
/// cancellation token.
#[derive(Clone, Debug)]
pub struct SalvageOptions {
    pub(crate) password: Option<Password>,
    pub(crate) max_kdf_strength: u8,
    pub(crate) cancel: Option<CancelToken>,
}

impl Default for SalvageOptions {
    fn default() -> Self {
        Self {
            password: None,
            max_kdf_strength: crate::MAX_KDF_STRENGTH,
            cancel: None,
        }
    }
}

impl SalvageOptions {
    /// Create options with no password and the format's maximum KDF strength.
    pub fn new() -> Self {
        Self::default()
    }

    /// Supply the password used to decrypt archive headers or member data.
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

    /// Refuse an archive whose header key-derivation strength exceeds `max`.
    /// The ceiling is installed before the first header is decrypted, exactly
    /// like [`ArchiveReader::open_with`](crate::ArchiveReader::open_with).
    #[must_use]
    pub fn max_kdf_strength(mut self, max: u8) -> Self {
        self.max_kdf_strength = max;
        self
    }

    /// Install a cancellation token for the salvage scan and later default
    /// operations through this handle.
    #[must_use]
    pub fn with_cancel(mut self, cancel: impl Into<CancelToken>) -> Self {
        self.cancel = Some(cancel.into());
        self
    }

    /// Whether `other` carries the same salvage policy as `self`.
    pub fn same_policy_as(&self, other: &Self) -> bool {
        self == other
    }
}

impl PartialEq for SalvageOptions {
    fn eq(&self, other: &Self) -> bool {
        self.password == other.password && self.max_kdf_strength == other.max_kdf_strength
    }
}

impl Eq for SalvageOptions {}

impl fmt::Debug for OpenOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenOptions")
            .field("password", &self.password)
            .field("scan_strategy", &self.scan_strategy)
            .field("max_kdf_strength", &self.max_kdf_strength)
            .field("cancel", &self.cancel.is_some())
            .finish()
    }
}
