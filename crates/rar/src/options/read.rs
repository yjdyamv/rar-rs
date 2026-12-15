//! Read-side options and the internal projection shared with
//! [`ExtractOptions`]: bounded memory limits and progress/cancel hooks.

use super::*;

/// Internal progress sink for one whole-archive extraction.
///
/// Cloning the owning options shares the sink, so the run that consumes it and
/// the value it came from report to the same callback. Installed with
/// `with_progress`; callers never name this type.
pub(crate) type ExtractionProgress = std::sync::Arc<std::sync::Mutex<Option<ExtractionCallback>>>;

pub(crate) type ExtractionCallback = Box<dyn FnMut(u64, u64) + Send>;

/// Internal in-flight per-member byte sink.
pub(crate) type ExtractionMemberBytes =
    std::sync::Arc<std::sync::Mutex<Option<ExtractionMemberBytesCallback>>>;

pub(crate) type ExtractionMemberBytesCallback = Box<dyn FnMut(usize, u64, u64) + Send>;

/// Read-side limits shared by [`ReadOptions`] and [`ExtractOptions`].
///
/// One projection owns the defaults and validation so the two public option
/// builders cannot drift apart. Fields stay crate-private; callers configure
/// them through either option's builder methods.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReadLimits {
    /// Maximum uncompressed bytes for one member (`None` = unlimited).
    pub(crate) max_unpacked_bytes: Option<u64>,
    /// Maximum total uncompressed bytes for one operation (`None` = unlimited).
    pub(crate) max_total_unpacked_bytes: Option<u64>,
    /// Maximum dictionary size accepted while decoding (`None` = unlimited).
    pub(crate) max_dict_size: Option<u64>,
    /// Maximum KDF strength accepted from archive headers.
    pub(crate) max_kdf_strength: u8,
    /// Ceiling on buffered service payloads such as comments and streams.
    pub(crate) max_metadata_bytes: Option<u64>,
}

impl Default for ReadLimits {
    fn default() -> Self {
        Self {
            max_unpacked_bytes: Some(4 * 1024 * 1024 * 1024),
            max_total_unpacked_bytes: Some(32 * 1024 * 1024 * 1024),
            max_dict_size: Some(4 * 1024 * 1024 * 1024),
            max_kdf_strength: MAX_KDF_COUNT_LOG,
            max_metadata_bytes: Some(MAX_METADATA_BYTES),
        }
    }
}

impl ReadLimits {
    /// The effective service-payload ceiling; `None` means unbounded.
    pub(crate) fn metadata_limit(&self) -> u64 {
        self.max_metadata_bytes.unwrap_or(u64::MAX)
    }

    /// Reject limits that cannot mean what the caller asked for: a zero cap
    /// silently rejects every member.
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

    /// Apply the shared read-limit builders to `self`.
    pub(crate) fn set_max_unpacked_bytes(&mut self, limit: Option<u64>) {
        self.max_unpacked_bytes = limit;
    }

    pub(crate) fn set_max_total_unpacked_bytes(&mut self, limit: Option<u64>) {
        self.max_total_unpacked_bytes = limit;
    }

    pub(crate) fn set_unlimited_unpacked_bytes(&mut self) {
        self.max_unpacked_bytes = None;
        self.max_total_unpacked_bytes = None;
    }

    pub(crate) fn set_max_dict_size(&mut self, limit: Option<u64>) {
        self.max_dict_size = limit;
    }

    pub(crate) fn set_max_kdf_strength(&mut self, max: u8) {
        self.max_kdf_strength = max;
    }

    pub(crate) fn set_max_metadata_bytes(&mut self, limit: Option<u64>) {
        self.max_metadata_bytes = limit;
    }
}

/// Progress/cancel hooks shared by read and extract option types.
///
/// Cloning copies the callback handles, not the closures: a clone made after
/// installing a callback observes the same sink.
#[derive(Clone, Default)]
pub(crate) struct ProgressHooks {
    pub(crate) on_progress: Option<ExtractionProgress>,
    pub(crate) on_member_bytes: Option<ExtractionMemberBytes>,
    pub(crate) cancel: Option<CancelToken>,
}

impl ProgressHooks {
    pub(crate) fn with_progress_closure(
        &mut self,
        progress: impl FnMut(u64, u64) + Send + 'static,
    ) {
        self.on_progress = Some(std::sync::Arc::new(std::sync::Mutex::new(Some(Box::new(
            progress,
        )))));
    }

    pub(crate) fn with_member_progress_closure(
        &mut self,
        progress: impl FnMut(usize, u64, u64) + Send + 'static,
    ) {
        self.on_member_bytes = Some(std::sync::Arc::new(std::sync::Mutex::new(Some(Box::new(
            progress,
        )))));
    }

    pub(crate) fn with_cancel_token(&mut self, cancel: impl Into<CancelToken>) {
        self.cancel = Some(cancel.into());
    }

    /// Borrow the run's cancellation flag in the crate's internal `Arc` form.
    pub(crate) fn cancel_arc(&self) -> Option<Arc<AtomicBool>> {
        self.cancel.as_ref().map(|token| token.clone().into_arc())
    }
}

/// Options controlling single-member reads, streaming copies and verification.
///
/// Build with [`ReadOptions::new`] or `Default` and chain the setters. Fields
/// are private so future additions do not break callers. The defaults are the
/// same safe bounds as [`ExtractOptions`]: 4 GiB per member, 32 GiB total,
/// 4 GiB dictionary, and 64 MiB service payloads.
///
/// [`ExtractOptions`] carries the same read limits plus extraction-only
/// policies (destination layout, overwrite policy, timestamp restoration,
/// links, file-version suffixes and error policy).
///
/// # Equality
///
/// [`PartialEq`] compares the limit and thread policy fields but deliberately
/// ignores progress callbacks and cancellation. Use [`same_policy_as`](Self::same_policy_as)
/// when that intent should be explicit.
#[derive(Clone, Default)]
pub struct ReadOptions {
    pub(crate) limits: ReadLimits,
    pub(crate) threads: Option<ThreadCount>,
    pub(crate) allow_truncated: bool,
    pub(crate) hooks: ProgressHooks,
}

impl ReadOptions {
    /// Default dictionary cap (`Some(4 GiB)`).
    pub const DEFAULT_MAX_DICT_SIZE: u64 = 4 * 1024 * 1024 * 1024;

    /// Default service-payload ceiling (64 MiB).
    pub const DEFAULT_MAX_METADATA_BYTES: u64 = MAX_METADATA_BYTES;

    /// Create options with the safe defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Maximum uncompressed bytes for one member (`None` = unlimited).
    #[must_use]
    pub fn max_unpacked_bytes(mut self, limit: Option<u64>) -> Self {
        self.limits.set_max_unpacked_bytes(limit);
        self
    }

    /// Maximum total uncompressed bytes for one operation (`None` = unlimited).
    #[must_use]
    pub fn max_total_unpacked_bytes(mut self, limit: Option<u64>) -> Self {
        self.limits.set_max_total_unpacked_bytes(limit);
        self
    }

    /// Remove both unpacked-size caps.
    #[must_use]
    pub fn unlimited_unpacked_bytes(mut self) -> Self {
        self.limits.set_unlimited_unpacked_bytes();
        self
    }

    /// Maximum dictionary size accepted while decoding (`None` = unlimited).
    #[must_use]
    pub fn max_dict_size(mut self, limit: Option<u64>) -> Self {
        self.limits.set_max_dict_size(limit);
        self
    }

    /// Maximum KDF strength accepted from archive headers.
    #[must_use]
    pub fn max_kdf_strength(mut self, max: u8) -> Self {
        self.limits.set_max_kdf_strength(max);
        self
    }

    /// Ceiling on buffered service payloads such as comments and streams.
    #[must_use]
    pub fn max_metadata_bytes(mut self, limit: Option<u64>) -> Self {
        self.limits.set_max_metadata_bytes(limit);
        self
    }

    /// Set the verification/extraction worker-thread budget.
    #[must_use]
    pub fn thread_count(mut self, count: ThreadCount) -> Self {
        self.threads = Some(count);
        self
    }

    /// Fall back to the process-global thread setting.
    #[must_use]
    pub fn without_thread_count(mut self) -> Self {
        self.threads = None;
        self
    }

    /// Return the readable prefix of a member whose stored payload is cut
    /// short by a truncated/missing volume instead of failing the decode.
    /// Used by streaming print paths; disk extraction uses
    /// [`ExtractOptions::keep_broken`] for the same decode relaxation.
    #[must_use]
    pub fn allow_truncated(mut self, enabled: bool) -> Self {
        self.allow_truncated = enabled;
        self
    }

    /// Install a whole-run progress callback: `(bytes_done, bytes_total)`.
    #[must_use]
    pub fn with_progress(mut self, progress: impl FnMut(u64, u64) + Send + 'static) -> Self {
        self.hooks.with_progress_closure(progress);
        self
    }

    /// Install the in-flight per-member byte counter:
    /// `(catalog_index, bytes_done, member_size)`.
    #[must_use]
    pub fn with_member_progress(
        mut self,
        progress: impl FnMut(usize, u64, u64) + Send + 'static,
    ) -> Self {
        self.hooks.with_member_progress_closure(progress);
        self
    }

    /// Cancel this run when `cancel` is signalled.
    #[must_use]
    pub fn with_cancel(mut self, cancel: impl Into<CancelToken>) -> Self {
        self.hooks.with_cancel_token(cancel);
        self
    }

    /// Borrow the run's cancellation flag in the crate's internal `Arc` form.
    pub(crate) fn cancel_arc(&self) -> Option<Arc<AtomicBool>> {
        self.hooks.cancel_arc()
    }

    pub(crate) fn validate(&self) -> RarResult<()> {
        self.limits.validate()
    }

    /// Whether `other` carries the same read policy as `self`.
    pub fn same_policy_as(&self, other: &Self) -> bool {
        self == other
    }

    /// Project into the internal extraction-options shape for decode paths.
    pub(crate) fn into_extract_options(self) -> ExtractOptions {
        ExtractOptions::from_read_options(self)
    }
}

impl PartialEq for ReadOptions {
    fn eq(&self, other: &Self) -> bool {
        self.limits == other.limits
            && self.threads == other.threads
            && self.allow_truncated == other.allow_truncated
    }
}

impl Eq for ReadOptions {}

impl std::fmt::Debug for ReadOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadOptions")
            .field("max_unpacked_bytes", &self.limits.max_unpacked_bytes)
            .field(
                "max_total_unpacked_bytes",
                &self.limits.max_total_unpacked_bytes,
            )
            .field("max_dict_size", &self.limits.max_dict_size)
            .field("max_kdf_strength", &self.limits.max_kdf_strength)
            .field("max_metadata_bytes", &self.limits.max_metadata_bytes)
            .field("threads", &self.threads)
            .field("allow_truncated", &self.allow_truncated)
            .field(
                "on_progress",
                &if self.hooks.on_progress.is_some() {
                    "Some(callback)"
                } else {
                    "None"
                },
            )
            .field(
                "on_member_bytes",
                &if self.hooks.on_member_bytes.is_some() {
                    "Some(callback)"
                } else {
                    "None"
                },
            )
            .field(
                "cancel",
                &if self.hooks.cancel.is_some() {
                    "Some(flag)"
                } else {
                    "None"
                },
            )
            .finish()
    }
}
