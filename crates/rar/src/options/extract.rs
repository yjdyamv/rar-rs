//! Extraction options and limit validation.

use std::sync::Arc;

use super::*;

/// How extracted members are placed under the destination directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PathLayout {
    /// Keep the archive directory tree under the destination.
    #[default]
    Preserve,
    /// Write every member directly under the destination directory, using its
    /// basename (`rar e` / `unrar e`). Safe-path checks still apply.
    Flat,
}

/// What extraction does when a destination already exists.
#[derive(Clone, Default)]
pub enum ExistingFilePolicy {
    /// Replace existing files (the default, WinRAR's plain overwrite).
    #[default]
    Overwrite,
    /// Leave existing destinations untouched (`-o-`).
    Skip,
    /// Write to the next free `name(N).ext` sibling (`-or`).
    Rename,
    /// Extract only when the destination exists and the archived modification
    /// time is newer; a missing destination is skipped (`-f`).
    Freshen,
    /// Like [`Freshen`](Self::Freshen), but extract missing destinations too
    /// (`-u`).
    Update,
    /// Ask the supplied interactive prompt for each existing destination.
    /// Without answering `Overwrite`/`OverwriteAll`, the destination is left
    /// alone; `Quit` aborts with [`RarError::Cancelled`].
    Ask(Arc<OverwritePrompt>),
}

impl std::fmt::Debug for ExistingFilePolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Overwrite => f.write_str("Overwrite"),
            Self::Skip => f.write_str("Skip"),
            Self::Rename => f.write_str("Rename"),
            Self::Freshen => f.write_str("Freshen"),
            Self::Update => f.write_str("Update"),
            Self::Ask(_) => f.write_str("Ask(..)"),
        }
    }
}

impl PartialEq for ExistingFilePolicy {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Overwrite, Self::Overwrite)
            | (Self::Skip, Self::Skip)
            | (Self::Rename, Self::Rename)
            | (Self::Freshen, Self::Freshen)
            | (Self::Update, Self::Update) => true,
            (Self::Ask(left), Self::Ask(right)) => Arc::ptr_eq(left, right),
            _ => false,
        }
    }
}

impl Eq for ExistingFilePolicy {}

/// Options controlling extraction and buffered reads.
///
/// Build with [`ExtractOptions::new`] or `Default` and chain the setters. Fields
/// are private so future policy additions do not break callers.
///
/// The defaults are deliberately safe: unsafe member names are rejected, and
/// per-file / total output sizes are bounded (4 GiB / 32 GiB). Relax limits
/// only for trusted archives or streaming workflows that explicitly opt out.
///
/// The type is `Clone` but deliberately not `Copy`: it carries per-run policies
/// and callback handles. Cloning copies callback *handles*, not the closures: a
/// clone made after [`with_progress`](Self::with_progress) or
/// [`with_member_progress`](Self::with_member_progress) observes the same sink,
/// while replacing a callback on one value leaves the other's handle untouched.
///
/// # Equality
///
/// [`PartialEq`] compares every policy field but deliberately ignores the
/// execution hooks — progress callbacks and cancellation. Use
/// [`same_policy_as`](Self::same_policy_as) when the intent needs to be
/// explicit in a test.
#[derive(Clone)]
pub struct ExtractOptions {
    /// Shared read limits (member/total output caps, dictionary, KDF,
    /// metadata) — the same projection [`ReadOptions`] exposes.
    pub(crate) limits: ReadLimits,
    pub(crate) safe_paths: bool,
    pub(crate) allow_incompatible_names: bool,
    pub(crate) threads: Option<ThreadCount>,
    pub(crate) mark_web: Option<MarkOfTheWeb>,
    pub(crate) path_layout: PathLayout,
    pub(crate) existing_files: ExistingFilePolicy,
    pub(crate) keep_broken: bool,
    pub(crate) set_mtime: bool,
    pub(crate) set_creation_time: bool,
    pub(crate) set_access_time: bool,
    pub(crate) skip_links: bool,
    pub(crate) allow_unsafe_links: bool,
    pub(crate) file_version_suffix: bool,
    pub(crate) strip_path_prefix: Option<String>,
    pub(crate) error_policy: ExtractErrorPolicy,
    pub(crate) hooks: Hooks,
    pub(crate) ignore_attributes: bool,
    /// WinRAR `-limd`: cumulative bytes allowed to be written to disk.
    /// `None` means unlimited (no default cap).
    pub(crate) max_disk_write_bytes: Option<u64>,
    pub(crate) track_outputs: bool,
}

/// Which operation is charging the total-unpacked budget, for error text.
#[derive(Clone, Copy)]
pub(crate) enum UnpackedLimitPhase {
    /// Verification (`t` / `verify`).
    Verifying,
    /// Extraction (`x` / `e` / single-member extract).
    Extracting,
}

impl UnpackedLimitPhase {
    fn verb(self) -> &'static str {
        match self {
            Self::Verifying => "verifying",
            Self::Extracting => "extracting",
        }
    }

    fn overflow_message(self) -> &'static str {
        match self {
            Self::Verifying => "total unpacked size overflow while verifying archive",
            Self::Extracting => "total unpacked size overflow",
        }
    }
}

/// Running sum of declared member sizes checked against
/// [`ExtractOptions::max_total_unpacked_bytes`].
///
/// Every path that walks selected members before writing — whole-archive
/// extraction, id-filtered extraction and verification — charges this one
/// accumulator, so overflow and cap semantics stay identical.
pub(crate) struct UnpackedSizeBudget {
    total: u64,
    limit: Option<u64>,
}

impl UnpackedSizeBudget {
    pub(crate) fn new(limit: Option<u64>) -> Self {
        Self { total: 0, limit }
    }

    pub(crate) fn charge(
        &mut self,
        size: u64,
        member: &str,
        phase: UnpackedLimitPhase,
    ) -> RarResult<()> {
        self.total = self.total.checked_add(size).ok_or_else(|| {
            RarError::limit_exceeded(self.limit.unwrap_or(u64::MAX), phase.overflow_message())
        })?;
        if let Some(limit) = self.limit
            && self.total > limit
        {
            return Err(RarError::limit_exceeded(
                limit,
                format!(
                    "total unpacked size {} exceeds limit while {} {member}",
                    self.total,
                    phase.verb()
                ),
            ));
        }
        Ok(())
    }

    pub(crate) fn total(&self) -> u64 {
        self.total
    }
}

/// Running sum of bytes written to disk during one extraction, checked
/// against WinRAR's `-limd` cumulative disk-write limit.
pub(crate) struct DiskWriteBudget {
    written: u64,
    limit: Option<u64>,
}

impl DiskWriteBudget {
    pub(crate) fn new(limit: Option<u64>) -> Self {
        Self { written: 0, limit }
    }

    pub(crate) fn charge(&mut self, size: u64) -> RarResult<()> {
        let current = self.written.saturating_add(size);
        if let Some(limit) = self.limit
            && current > limit
        {
            return Err(RarError::disk_write_limit_exceeded(limit, current));
        }
        self.written = current;
        Ok(())
    }
}

impl ExtractOptions {
    /// Create options with the safe defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Default dictionary cap (`Some(4 GiB)`), like WinRAR, which refuses
    /// archives whose dictionary exceeds 4 GiB (RAR7) unless `-mdx<size>`
    /// raises the cap.
    pub const DEFAULT_MAX_DICT_SIZE: u64 = 4 * 1024 * 1024 * 1024;

    /// Default per-member uncompressed-size cap (4 GiB).
    pub const DEFAULT_MAX_UNPACKED_BYTES: u64 = super::DEFAULT_MAX_UNPACKED_BYTES;

    /// Default per-operation total-uncompressed cap (32 GiB).
    pub const DEFAULT_MAX_TOTAL_UNPACKED_BYTES: u64 = super::DEFAULT_MAX_TOTAL_UNPACKED_BYTES;

    /// Default service-payload ceiling (64 MiB): generous enough for real
    /// comments and alternate data streams, small enough that a forged size
    /// cannot drive an enormous allocation.
    pub const DEFAULT_MAX_METADATA_BYTES: u64 = MAX_METADATA_BYTES;

    /// Reject limits that cannot mean what the caller asked for: a zero cap
    /// silently rejects every member. (The per-member ≤ total cross-check lives
    /// in the CLI, where both caps are `Option`s from flags; the library's
    /// defaults make `max_unpacked_bytes` a large `Some`, so the same
    /// comparison here would wrongly reject a caller who only lowers the total
    /// cap.)
    pub(crate) fn validate(&self) -> RarResult<()> {
        if self.max_disk_write_bytes == Some(0) {
            return Err(RarError::invalid_option(
                "max_disk_write_bytes must be greater than zero",
            ));
        }
        self.limits.validate()
    }

    /// Enable or disable path-traversal safety checks (enabled by default).
    #[must_use]
    pub fn safe_paths(mut self, enabled: bool) -> Self {
        self.safe_paths = enabled;
        self
    }

    /// Keep Windows-hostile member names as written (WinRAR `-oni`).
    #[must_use]
    pub fn allow_incompatible_names(mut self, enabled: bool) -> Self {
        self.allow_incompatible_names = enabled;
        self
    }

    /// Maximum uncompressed bytes for one member (`None` = unlimited).
    #[must_use]
    pub fn max_unpacked_bytes(mut self, limit: Option<u64>) -> Self {
        self.limits.set_max_unpacked_bytes(limit);
        self
    }

    /// Maximum total uncompressed bytes for one extraction (`None` = unlimited).
    #[must_use]
    pub fn max_total_unpacked_bytes(mut self, limit: Option<u64>) -> Self {
        self.limits.set_max_total_unpacked_bytes(limit);
        self
    }

    /// Remove both unpacked-size caps (for trusted archives or streaming workflows).
    #[must_use]
    pub fn unlimited_unpacked_bytes(mut self) -> Self {
        self.limits.set_unlimited_unpacked_bytes();
        self
    }

    /// Maximum cumulative bytes written to disk during extraction (`None` =
    /// unlimited). Mirrors WinRAR's `-limd<size>`.
    #[must_use]
    pub fn max_disk_write_bytes(mut self, limit: Option<u64>) -> Self {
        self.max_disk_write_bytes = limit;
        self
    }

    /// Set the extraction worker-thread budget; `ThreadCount::AUTOMATIC` asks
    /// for automatic sizing without consulting the process-global setting.
    #[must_use]
    pub fn thread_count(mut self, count: ThreadCount) -> Self {
        self.threads = Some(count);
        self
    }

    /// Fall back to the process-global extraction thread setting.
    #[must_use]
    pub fn without_thread_count(mut self) -> Self {
        self.threads = None;
        self
    }

    /// Propagate the archive file's Mark of the Web (`-om`); `None` disables it.
    #[must_use]
    pub fn mark_web(mut self, policy: Option<MarkOfTheWeb>) -> Self {
        self.mark_web = policy;
        self
    }

    /// Choose whether members keep the archive directory tree or are flattened.
    #[must_use]
    pub fn path_layout(mut self, layout: PathLayout) -> Self {
        self.path_layout = layout;
        self
    }

    /// Choose what happens when a destination already exists.
    #[must_use]
    pub fn existing_files(mut self, policy: ExistingFilePolicy) -> Self {
        self.existing_files = policy;
        self
    }

    /// Keep partially extracted files after a member failure (`-kb`).
    #[must_use]
    pub fn keep_broken(mut self, enabled: bool) -> Self {
        self.keep_broken = enabled;
        self
    }

    /// Restore modification times from headers (default `true`).
    #[must_use]
    pub fn set_mtime(mut self, enabled: bool) -> Self {
        self.set_mtime = enabled;
        self
    }

    /// Restore creation times where the host supports it (`-tsc`).
    #[must_use]
    pub fn set_creation_time(mut self, enabled: bool) -> Self {
        self.set_creation_time = enabled;
        self
    }

    /// Restore access times from the FILE_TIME record (`-tsa`).
    #[must_use]
    pub fn set_access_time(mut self, enabled: bool) -> Self {
        self.set_access_time = enabled;
        self
    }

    /// Maximum dictionary size accepted while decoding (`None` = unlimited).
    #[must_use]
    pub fn max_dict_size(mut self, limit: Option<u64>) -> Self {
        self.limits.set_max_dict_size(limit);
        self
    }

    /// Maximum memory a compressed member's decoding dictionary may use
    /// (`None` = unlimited). Mirrors WinRAR's `-limm<size>`.
    #[must_use]
    pub fn max_memory_bytes(mut self, limit: Option<u64>) -> Self {
        self.limits.set_max_memory_bytes(limit);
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

    /// Skip link/copy redirect members (`-ol-`).
    #[must_use]
    pub fn skip_links(mut self, enabled: bool) -> Self {
        self.skip_links = enabled;
        self
    }

    /// Extract links with dangerous targets as-is (`-ola`); trusted archives only.
    #[must_use]
    pub fn allow_unsafe_links(mut self, enabled: bool) -> Self {
        self.allow_unsafe_links = enabled;
        self
    }

    /// Write versioned members as `name;N` instead of `name`.
    #[must_use]
    pub fn file_version_suffix(mut self, enabled: bool) -> Self {
        self.file_version_suffix = enabled;
        self
    }

    /// Remove an archive-internal path prefix when deriving destinations (`-ap`).
    #[must_use]
    pub fn strip_path_prefix(mut self, prefix: Option<String>) -> Self {
        self.strip_path_prefix = prefix;
        self
    }

    /// Choose whether a failing member aborts or is collected in the report.
    #[must_use]
    pub fn error_policy(mut self, policy: ExtractErrorPolicy) -> Self {
        self.error_policy = policy;
        self
    }

    /// Ignore stored attributes on extraction (`-ai` clears restoration).
    #[must_use]
    pub fn ignore_attributes(mut self, enabled: bool) -> Self {
        self.ignore_attributes = enabled;
        self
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
    /// reader.extract_all_with("out", options)?;
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn with_progress(mut self, progress: impl FnMut(u64, u64) + Send + 'static) -> Self {
        self.hooks.with_progress_closure(progress);
        self
    }

    /// Install the in-flight per-member byte counter:
    /// `(catalog_index, bytes_written, member_size)`.
    #[must_use]
    pub fn with_member_progress(
        mut self,
        progress: impl FnMut(usize, u64, u64) + Send + 'static,
    ) -> Self {
        self.hooks.with_member_progress_closure(progress);
        self
    }

    /// Cancel this run when `flag` is raised.
    #[must_use]
    pub fn with_cancel(mut self, flag: impl Into<CancelToken>) -> Self {
        self.hooks.with_cancel_token(flag);
        self
    }

    /// The run's cancellation token, when one was installed.
    pub(crate) fn cancel_token(&self) -> Option<CancelToken> {
        self.hooks.cancel_token()
    }

    /// Whether `other` carries the same extraction policy as `self`.
    ///
    /// Equivalent to `==`: the progress, member-bytes and cancellation hooks
    /// are not part of the policy comparison (see the type's notes on
    /// equality). This alias exists so that intent reads explicitly at the
    /// call site.
    pub fn same_policy_as(&self, other: &Self) -> bool {
        self == other
    }
}

impl PartialEq for ExtractOptions {
    /// Compares every policy field (including the shared read limits);
    /// progress hooks and cancellation are ignored because closures are not
    /// comparable.
    fn eq(&self, other: &Self) -> bool {
        let Self {
            limits,
            safe_paths,
            allow_incompatible_names,
            threads,
            mark_web,
            path_layout,
            existing_files,
            keep_broken,
            set_mtime,
            set_creation_time,
            set_access_time,
            skip_links,
            allow_unsafe_links,
            file_version_suffix,
            strip_path_prefix,
            error_policy,
            ignore_attributes,
            max_disk_write_bytes,
            track_outputs,
            // Not comparable by design.
            hooks: _,
        } = self;
        *limits == other.limits
            && *safe_paths == other.safe_paths
            && *allow_incompatible_names == other.allow_incompatible_names
            && *threads == other.threads
            && *mark_web == other.mark_web
            && *path_layout == other.path_layout
            && *existing_files == other.existing_files
            && *keep_broken == other.keep_broken
            && *set_mtime == other.set_mtime
            && *set_creation_time == other.set_creation_time
            && *set_access_time == other.set_access_time
            && *skip_links == other.skip_links
            && *allow_unsafe_links == other.allow_unsafe_links
            && *file_version_suffix == other.file_version_suffix
            && *strip_path_prefix == other.strip_path_prefix
            && *ignore_attributes == other.ignore_attributes
            && *max_disk_write_bytes == other.max_disk_write_bytes
            && *track_outputs == other.track_outputs
            && *error_policy == other.error_policy
    }
}

impl Eq for ExtractOptions {}

impl std::fmt::Debug for ExtractOptions {
    /// Renders every policy field; the progress sink is shown as installed or
    /// not, since a closure has no meaningful representation.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtractOptions")
            .field("max_unpacked_bytes", &self.limits.max_unpacked_bytes)
            .field(
                "max_total_unpacked_bytes",
                &self.limits.max_total_unpacked_bytes,
            )
            .field("max_dict_size", &self.limits.max_dict_size)
            .field("max_memory_bytes", &self.limits.max_memory_bytes)
            .field("max_kdf_strength", &self.limits.max_kdf_strength)
            .field("max_metadata_bytes", &self.limits.max_metadata_bytes)
            .field("safe_paths", &self.safe_paths)
            .field("allow_incompatible_names", &self.allow_incompatible_names)
            .field("threads", &self.threads)
            .field("mark_web", &self.mark_web)
            .field("path_layout", &self.path_layout)
            .field("existing_files", &self.existing_files)
            .field("keep_broken", &self.keep_broken)
            .field("set_mtime", &self.set_mtime)
            .field("set_creation_time", &self.set_creation_time)
            .field("set_access_time", &self.set_access_time)
            .field("skip_links", &self.skip_links)
            .field("allow_unsafe_links", &self.allow_unsafe_links)
            .field("file_version_suffix", &self.file_version_suffix)
            .field("strip_path_prefix", &self.strip_path_prefix)
            .field("error_policy", &self.error_policy)
            .field("ignore_attributes", &self.ignore_attributes)
            .field("max_disk_write_bytes", &self.max_disk_write_bytes)
            .field(
                "on_progress",
                &if self.hooks.has_progress() {
                    "Some(callback)"
                } else {
                    "None"
                },
            )
            .field(
                "on_member_bytes",
                &if self.hooks.has_member_progress() {
                    "Some(callback)"
                } else {
                    "None"
                },
            )
            .field(
                "cancel",
                &if self.hooks.has_cancel() {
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
            limits: ReadLimits::default(),
            safe_paths: true,
            allow_incompatible_names: false,
            threads: None,
            mark_web: None,
            path_layout: PathLayout::Preserve,
            existing_files: ExistingFilePolicy::Overwrite,
            keep_broken: false,
            set_mtime: true,
            set_creation_time: false,
            set_access_time: false,
            skip_links: false,
            allow_unsafe_links: false,
            file_version_suffix: false,
            strip_path_prefix: None,
            error_policy: ExtractErrorPolicy::Abort,
            hooks: Hooks::default(),
            ignore_attributes: false,
            max_disk_write_bytes: None,
            track_outputs: false,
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

/// The answer the interactive overwrite prompt gave for one destination
/// (WinRAR's `Y`/`N`/`A`/`R`/`Q` on an existing file).
///
/// [`ExistingFilePolicy::Ask`] makes the extraction loop ask the supplied
/// [`OverwritePrompt`] for one of these before replacing a file.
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

/// Callback asked for each existing destination under
/// [`ExistingFilePolicy::Ask`].
///
/// The library never reads the terminal itself, so a front end supplies the
/// prompt (and any "all" state) here.
pub type OverwritePrompt = dyn Fn(&std::path::Path) -> OverwriteChoice + Send + Sync;

/// Mark of the Web propagation for extraction (WinRAR's `-om`).
///
/// Browsers tag downloaded files with a `Zone.Identifier` alternate data
/// stream; set through [`ExtractOptions::mark_web`], the archive file's own
/// stream is copied onto every extracted file. Windows only: the setting is
/// ignored on other platforms, where the concept does not exist.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MarkOfTheWeb {
    /// Copy every field; when `false` only the security zone value
    /// (`ZoneId=`) is propagated, matching `-om` without the `1` modifier.
    pub all_fields: bool,
    /// Restrict propagation to these file extensions (lowercase, no
    /// leading dot); `None` propagates to every extracted file. Prefer
    /// [`MarkOfTheWeb::extensions`], which normalizes names.
    pub extensions: Option<Vec<String>>,
}

impl MarkOfTheWeb {
    /// Create the default policy: propagate only the security zone value to
    /// every extracted file.
    pub fn new() -> Self {
        Self::default()
    }

    /// Select whether every Mark-of-the-Web field is copied.
    #[must_use]
    pub fn all_fields(mut self, all_fields: bool) -> Self {
        self.all_fields = all_fields;
        self
    }

    /// Restrict propagation to `extensions`, normalizing each entry by
    /// trimming whitespace, stripping leading dots and lowercasing. Empty
    /// entries are ignored.
    #[must_use]
    pub fn extensions<I, S>(mut self, extensions: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.extensions = Some(
            extensions
                .into_iter()
                .map(|extension| {
                    extension
                        .as_ref()
                        .trim()
                        .trim_start_matches('.')
                        .to_ascii_lowercase()
                })
                .filter(|extension| !extension.is_empty())
                .collect(),
        );
        self
    }
}
