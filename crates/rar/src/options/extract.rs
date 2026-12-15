use super::*;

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
/// tests and examples stay untouched. For that reason this type (like every
/// other input option and input enum the caller builds) must stay free of
/// `#[non_exhaustive]`: the attribute forbids `..Default::default()` from
/// another crate (E0639). Sealing belongs on data the library returns and on
/// error enums; `crates/rar/tests/option_literals.rs` pins the rule.
///
/// # Equality
///
/// [`PartialEq`] compares every policy field but deliberately ignores the
/// execution hooks — [`on_progress`](Self::on_progress),
/// [`on_member_bytes`](Self::on_member_bytes) and [`cancel`](Self::cancel):
/// closures and cancellation flags are not part of the extraction policy, and
/// two runs configured identically except for their sinks are the same policy.
/// Use [`same_policy_as`](Self::same_policy_as) when the intent needs to be
/// explicit in a test.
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
    /// [`WriterOptions::thread_count`](crate::WriterOptions::thread_count). `None` falls back to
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

impl ExtractOptions {
    /// Create options with the safe defaults.
    pub fn new() -> Self {
        Self::default()
    }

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
    /// Equivalent to `==`: the progress, member-bytes and cancellation hooks
    /// are not part of the policy comparison (see the type's notes on
    /// equality). This alias exists so that intent reads explicitly at the
    /// call site.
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
