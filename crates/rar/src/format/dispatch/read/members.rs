//! Whole-archive and single-member extraction.
//!
//! [`extract_all`] picks the parallel path for large archives
//! when the memory budget allows, otherwise streams member by member;
//! [`extract_entry`] is the shared per-member body.

use super::dest;

use std::fs::{self, File};
use std::io::Write;

use crate::hooks::{MemberByteCounter, ProgressHandle};
use std::path::{Path, PathBuf};

use crate::engine::ReadEngine;
use crate::engine::{EntryMetadata, MAX_DICT_SIZE_LOG};
use crate::error::{RarError, RarResult};
use crate::fs::atomic::{create_temp, replace_file};
use crate::fs::safe_path::sanitize_archive_path_corrected;
use crate::options::{
    DecodeSpec, DiskWriteBudget, ExtractErrorPolicy, ExtractPlan, UnpackedLimitPhase,
    UnpackedSizeBudget,
};

/// Destination resolution outcome for one member; the serial and parallel
/// extraction paths share it so `-e`, `-o-` and `-or` behave identically.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Destination {
    /// Extract the member to this path. `corrected` records that a Windows
    /// reserved device name was rewritten (WinRAR warns about that case);
    /// `create_corrected` records that the literal name was rejected by the
    /// host (invalid characters) and every invalid character became `_` —
    /// official counts that as a create error (exit 9 through the CLI).
    Extract {
        /// Where the member is written.
        path: PathBuf,
        /// Whether a device name was corrected during sanitization.
        corrected: bool,
        /// The literal member name when the host rejected it, else `None`.
        create_corrected: Option<String>,
    },
    /// `-o-`: the destination already exists and must be left untouched.
    Skip(PathBuf),
    /// The destination name is occupied by a directory, so the member cannot
    /// be created (`-o+` / `-y` plain-overwrite mode). Official Rar/UnRAR
    /// print "Cannot create `<name>`" and keep going with the remaining
    /// members, ending the run with the create-error code (9) — measured
    /// against 7.23.
    CreateRefused(PathBuf),
}

/// Whether an outcome for `entry` belongs in an [`ExtractionReport`]:
/// directories (their creation is silent) and `-ol-`-skipped links do not.
fn reports_outcome(entry: &EntryMetadata, plan: &ExtractPlan) -> bool {
    !is_directory_entry(entry) && !(plan.skip_links && entry.is_redirect())
}

/// Named result of one member for [`ExtractRun::finish_member`].
///
/// The variant decides the report bucket and whether the per-member progress
/// counter advances, so callers never infer a write from comparing paths.
pub(crate) enum MemberOutcome {
    /// A file or link was produced at `path`.
    Written {
        path: PathBuf,
        corrected: Option<String>,
        create_corrected: Option<String>,
    },
    /// Existing destination left untouched (`-o-`, `-f`, `-u`).
    Skipped(PathBuf),
    /// An unsafe link target was refused.
    Refused(PathBuf),
    /// The destination name was occupied by a directory.
    CreateRefused(PathBuf),
    /// A directory member was created.
    Directory(PathBuf),
    /// A member intentionally omitted without a report entry (`-ol-`).
    Ignored(PathBuf),
    /// The member failed; `error_policy` decides abort vs collect.
    Failed {
        error: RarError,
        corrected: Option<String>,
        create_corrected: Option<String>,
    },
}

impl MemberOutcome {
    pub(crate) fn path(&self) -> Option<&Path> {
        match self {
            Self::Written { path, .. }
            | Self::Skipped(path)
            | Self::Refused(path)
            | Self::CreateRefused(path)
            | Self::Directory(path)
            | Self::Ignored(path) => Some(path),
            Self::Failed { .. } => None,
        }
    }
}

/// Whether the member is a real directory, not a redirect that merely carries
/// WinRAR's DIRECTORY flag. WinRAR sets that flag on a junction (a directory
/// reparse point), but the member is still materialized as a link, so it must
/// never take the directory path — not in destination resolution (flat mode
/// folds directories into the destination root) and not in extraction.
fn is_directory_entry(entry: &EntryMetadata) -> bool {
    entry.is_dir() && !entry.is_redirect()
}

/// Clear the read-only attribute of a destination being overwritten.
///
/// `ReplaceFileW` refuses a read-only destination with
/// `ERROR_ACCESS_DENIED`, while official Rar/UnRAR overwrite it once the
/// overwrite policy allowed the write (the file keeps no read-only flag
/// afterwards — the attribute belongs to the entry that was replaced). On Unix
/// `rename(2)` already replaces a read-only file when the directory is
/// writable, and clearing the bit there would mean `chmod`, which is a
/// different promise, so this is Windows-only.
///
/// Only the extraction install path calls it: rewriting a read-only *archive*
/// stays an error, the way official `rar a` answers 9 for it.
#[cfg(windows)]
fn clear_readonly(path: &Path) {
    if let Ok(metadata) = fs::metadata(path) {
        let mut permissions = metadata.permissions();
        if permissions.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            let _ = fs::set_permissions(path, permissions);
        }
    }
}

#[cfg(not(windows))]
fn clear_readonly(_path: &Path) {}

/// Install a staged member temp over its destination.
///
/// Regular files take the atomic [`replace_file`] path. A directory in the
/// way is handled the way WinRAR 7.30 does: an *empty* directory carrying the
/// member's name is replaced by the file once the overwrite policy allowed the
/// write (WhatsNew 7.30 beta 1: "If empty folder with the same name as
/// unpacking file exists and overwrite has been confirmed by a user, such
/// folder is replaced by the file"; older WinRAR failed with "Access is
/// denied"), while a non-empty directory is a create error. The directory
/// case has to be explicit on Windows, where `ReplaceFileW` cannot replace a
/// directory — and a failed install removes the staged temp rather than
/// leaving a stray `.name.tmp` sibling behind.
fn install_member_file(tmp_path: &Path, dest_path: &Path) -> RarResult<()> {
    let result = if dest_path.is_dir() {
        match fs::remove_dir(dest_path) {
            Ok(()) => replace_file(tmp_path, dest_path),
            // A non-empty directory is a create error (WinRAR reports exit 9),
            // matching its `Cannot create ...: Directory with such name
            // already exists`.
            Err(_) => Err(RarError::create(
                dest_path,
                "directory with such name already exists",
            )),
        }
    } else {
        clear_readonly(dest_path);
        replace_file(tmp_path, dest_path)
    };
    if result.is_err() {
        let _ = fs::remove_file(tmp_path);
    }
    result
}

/// Create a directory member's destination, replacing a non-directory in the
/// way.
///
/// WinRAR replaces a file with a directory member once the overwrite policy
/// allowed the write (the mirror of the file-over-empty-directory case in
/// [`install_member_file`]). `create_dir_all` alone fails with `EEXIST`/
/// `ERROR_ALREADY_EXISTS` and would abort the run, so a plain file at the
/// destination is removed first.
fn materialize_directory(dest_path: &Path) -> RarResult<()> {
    match fs::symlink_metadata(dest_path) {
        // A junction or symlink standing in for the directory is replaced the
        // way WinRAR does it: the link goes, a real directory takes its
        // place, and nothing is written through it.
        Ok(_) if dest::is_directory_link(dest_path) => dest::remove_directory_link(dest_path)
            .map_err(|error| RarError::create(dest_path, error.to_string()))?,
        // Removing the file in the way is part of creating the directory, so
        // its failure is a create error (exit 9), the way official reports
        // `Cannot create <name>: Access denied` for a read-only file and for a
        // locked one. Raw I/O would end the run as a fatal error (2).
        Ok(meta) if !meta.is_dir() => fs::remove_file(dest_path)
            .map_err(|error| RarError::create(dest_path, error.to_string()))?,
        _ => {}
    }
    fs::create_dir_all(dest_path)
        .map_err(|error| RarError::create(dest_path, error.to_string()))?;
    Ok(())
}

/// Materialize one member file through a temp sibling of `dest_path`.
///
/// `produce` writes the member's bytes and reports the member's outcome:
/// `Ok(())` installs the temp over the destination; `Err(e)` means the
/// member failed (decode, integrity check, or the write itself) — with `-kb`
/// (`keep_broken`) the partial temp is installed anyway, otherwise it is
/// removed, and `e` is returned unchanged. Reporting a member failure
/// through this closure is what applies the `-kb` policy, so a caller holding
/// already-failed bytes must return `Err`, never `Ok`.
///
/// The streaming serial path and the buffered parallel path share this
/// policy so `-kb` cannot drift apart. It is deliberately not a
/// [`crate::fs::atomic::StagedFile`]: extraction never fsyncs a member, and
/// the failure path needs install-on-error rather than unconditional
/// cleanup.
///
/// A destination that does not exist yet is created in place instead of
/// through the temp sibling. The rename that installs a staged file is not
/// free: on Windows a filter driver (Defender) re-reads the file under its
/// new name, measured at ~1.7 ms/MiB, which for a 13 MiB member is the whole
/// gap between this crate and official UnRAR. Writing the destination
/// directly keeps the observable outcome for a fresh path — a failed member
/// still leaves no file — and the staged sibling stays for the case that
/// actually needs an atomic replace: a destination that already exists.
fn materialize_member_file<F>(dest_path: &Path, keep_broken: bool, produce: F) -> RarResult<()>
where
    F: FnOnce(&mut File) -> RarResult<()>,
{
    // A directory where the file belongs cannot be opened at all: Windows
    // answers `ERROR_ACCESS_DENIED` (not `ERROR_ALREADY_EXISTS`) for
    // `CREATE_NEW` on an existing directory, so probing unconditionally
    // turned the empty-directory-in-the-way case into a fatal I/O error and
    // skipped the staging path that swaps it for the file. Directories go
    // straight to staging.
    if !dest_path.is_dir() {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dest_path)
        {
            Ok(mut file) => {
                let result = (|| -> RarResult<()> {
                    produce(&mut file)?;
                    file.flush()?;
                    Ok(())
                })();
                drop(file);
                if let Err(e) = result {
                    if !keep_broken {
                        let _ = fs::remove_file(dest_path);
                    }
                    return Err(e);
                }
                return Ok(());
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            // The destination cannot be created (a directory that denies
            // writes, a read-only parent): official names the member and
            // exits 9, not the raw I/O error (exit 6) this used to be.
            Err(error) => return Err(RarError::create(dest_path, error.to_string())),
        }
    }
    // A destination we cannot create the staging name in is a create
    // failure (exit 9) with the member named, the way official reports
    // `Cannot create <name>` for a directory that denies writes — not a raw
    // I/O error (exit 6, the code for a failed open).
    let (tmp_path, mut file) =
        create_temp(dest_path).map_err(|error| RarError::create(dest_path, error.to_string()))?;
    let result = (|| -> RarResult<()> {
        produce(&mut file)?;
        file.flush()?;
        Ok(())
    })();
    // Release the handle before installing: on Windows the replacement fails
    // while another handle still has the staged file open.
    drop(file);
    match result {
        Ok(()) => install_member_file(&tmp_path, dest_path),
        Err(e) => {
            if keep_broken {
                // `-kb`: keep the partially extracted file.
                let _ = install_member_file(&tmp_path, dest_path);
            } else {
                let _ = fs::remove_file(&tmp_path);
            }
            Err(e)
        }
    }
}

/// What one extraction operation wrote and which members it left alone, each
/// in archive order.
///
/// Directory entries are neither: they carry no file data, so their creation
/// is silent. Members skipped by `-ol-` (`skip_links`) are not recorded
/// either. `skipped` covers the members the skip-existing policy left
/// untouched (`-o-`); a link refused because its target escapes the extraction
/// root (WinRAR's "Skipping the potentially unsafe ... link") is recorded
/// separately in `refused`. The report is the writer's own account — it cannot
/// disagree with what landed on disk, unlike a caller-side prediction.
///
/// `failures` is populated only under
/// [`ExtractErrorPolicy::Collect`]; with
/// the default `Abort` policy the first failing member ends the run and is
/// returned as the error instead, leaving no report to inspect.
///
/// Not `PartialEq`: the errors it can carry hold I/O sources, so two reports
/// of the same extraction are not comparable in general. Compare
/// [`written`](Self::written) and friends individually. Not `Clone` either:
/// a report owns its failures, and a failure cannot be duplicated.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct ExtractionReport {
    written: Vec<PathBuf>,
    skipped: Vec<PathBuf>,
    refused: Vec<PathBuf>,
    corrected: Vec<String>,
    create_refused: Vec<PathBuf>,
    create_corrected: Vec<String>,
    failures: Vec<ExtractionFailure>,
}

/// One member an extraction could not produce, under
/// [`ExtractErrorPolicy::Collect`].
///
/// Not `Clone`: an error can hold a non-clonable I/O source. Keep the failure
/// in the report and borrow from it, or take it out with
/// [`into_parts`](Self::into_parts).
#[derive(Debug)]
#[non_exhaustive]
pub struct ExtractionFailure {
    /// The member's stored name, so a front end can name it without
    /// resolving an id against a reader that may already be gone.
    name: String,
    /// Archive-order catalog index of the member.
    index: usize,
    /// The failure itself: decode, integrity check, or install.
    error: RarError,
}

impl ExtractionFailure {
    /// The stored name of the member that failed.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The member's archive-order position in the catalog.
    pub const fn index(&self) -> usize {
        self.index
    }

    /// The error that stopped this member.
    pub const fn error(&self) -> &RarError {
        &self.error
    }

    /// Consume the failure, yielding the member name and its error.
    pub fn into_parts(self) -> (String, RarError) {
        (self.name, self.error)
    }
}

impl ExtractionReport {
    /// Destination paths of the members written by this run (files and
    /// created links), in archive order.
    pub fn written(&self) -> &[PathBuf] {
        &self.written
    }

    /// Number of members written.
    pub fn written_count(&self) -> usize {
        self.written.len()
    }

    /// Destination paths of the members the skip-existing policy left
    /// untouched (`-o-`), in archive order.
    pub fn skipped(&self) -> &[PathBuf] {
        &self.skipped
    }

    /// Number of members left untouched by the skip-existing policy.
    pub fn skipped_count(&self) -> usize {
        self.skipped.len()
    }

    /// Destination paths of the links refused because their target escapes
    /// the extraction root, in archive order. Kept apart from [`Self::skipped`]
    /// so a caller can treat a refused link as a warning (WinRAR exits 1)
    /// rather than as an ordinary skip.
    pub fn refused(&self) -> &[PathBuf] {
        &self.refused
    }

    /// Number of links refused for an unsafe target.
    pub fn refused_count(&self) -> usize {
        self.refused.len()
    }

    /// Destination paths of the members a plain-overwrite run could not
    /// create because a directory occupies the name (WinRAR prints
    /// `Cannot create <name>` for each and ends the run with the
    /// create-error code 9), in archive order.
    pub fn create_refused(&self) -> &[PathBuf] {
        &self.create_refused
    }

    /// Number of members whose destination name was occupied by a directory.
    pub fn create_refused_count(&self) -> usize {
        self.create_refused.len()
    }

    /// Stored names extracted under a corrected name because the literal
    /// name was rejected by the host (invalid characters like `*` on
    /// Windows). Official Rar/UnRAR print `Cannot create <name>`, correct
    /// every invalid character to `_` and end the run with the
    /// create-error code 9 — the member itself IS extracted.
    pub fn create_corrected(&self) -> &[String] {
        &self.create_corrected
    }

    /// Number of members extracted under an invalid-character correction.
    pub fn create_corrected_count(&self) -> usize {
        self.create_corrected.len()
    }

    /// Stored names whose Windows reserved device name was corrected during
    /// extraction (WinRAR prints `WARNING: Attempting to correct the invalid
    /// file or directory name` for each). Empty on POSIX.
    pub fn corrected(&self) -> &[String] {
        &self.corrected
    }

    /// Number of members extracted under a Windows reserved-device-name
    /// correction.
    pub fn corrected_count(&self) -> usize {
        self.corrected.len()
    }

    /// Members this run could not extract, in archive order.
    ///
    /// Populated only under
    /// [`ExtractErrorPolicy::Collect`];
    /// the default `Abort` policy returns the first failure as an error
    /// instead, so a caller never sees a report that silently hid a failure.
    pub fn failures(&self) -> &[ExtractionFailure] {
        &self.failures
    }

    /// Number of members that could not be extracted.
    pub fn failed_count(&self) -> usize {
        self.failures.len()
    }

    /// Take the collected failures, consuming the report.
    pub fn into_failures(self) -> Vec<ExtractionFailure> {
        self.failures
    }

    /// Whether no member failed and none was refused for a create error.
    pub fn is_ok(&self) -> bool {
        self.failures.is_empty() && self.create_refused.is_empty()
    }

    /// Whether this run extracted nothing at all.
    ///
    /// True for a genuinely empty archive and for a run whose every member
    /// was skipped or refused; a caller that must not report "extracted" for a
    /// wholly failed run should check [`Self::failed_count`] as well.
    pub fn is_empty(&self) -> bool {
        self.written.is_empty() && self.skipped.is_empty() && self.refused.is_empty()
    }

    pub(crate) fn record_written(&mut self, path: PathBuf) {
        self.written.push(path);
    }

    pub(crate) fn record_skipped(&mut self, path: PathBuf) {
        self.skipped.push(path);
    }

    pub(crate) fn record_refused(&mut self, path: PathBuf) {
        self.refused.push(path);
    }

    pub(crate) fn record_create_refused(&mut self, path: PathBuf) {
        self.create_refused.push(path);
    }

    pub(crate) fn record_create_corrected(&mut self, name: String) {
        self.create_corrected.push(name);
    }

    pub(crate) fn record_corrected(&mut self, name: String) {
        self.corrected.push(name);
    }

    pub(crate) fn record_failure(&mut self, failure: ExtractionFailure) {
        self.failures.push(failure);
    }
}

/// Reject a member whose declared limits the current options cannot serve.
///
/// The dictionary-size log and the unpacked size are checked here once for
/// every extract path: the serial validation, both parallel decode phases and
/// the reuse of a cached member. Keeping the two rules together is what stops
/// one path admitting a member another rejects — the parallel phases call this
/// with the same `opts` the serial path validated with.
fn check_member_limits(hdr: &crate::model::FileHeader, spec: &DecodeSpec) -> RarResult<()> {
    if hdr.comp_dict_size > MAX_DICT_SIZE_LOG {
        return Err(RarError::limit_exceeded(
            MAX_DICT_SIZE_LOG as u64,
            format!(
                "{}: dictionary size log {} exceeds supported maximum {}",
                hdr.name, hdr.comp_dict_size, MAX_DICT_SIZE_LOG
            ),
        ));
    }
    if let Some(limit) = spec.limits.max_unpacked_bytes
        && hdr.unpacked_size > limit
    {
        return Err(RarError::limit_exceeded(
            limit,
            format!(
                "{}: unpacked size {} exceeds limit",
                hdr.name, hdr.unpacked_size
            ),
        ));
    }
    Ok(())
}

/// Validate per-entry header limits against the active decode policy.
pub(crate) fn validate_entry_limits(
    cx: &dyn ReadEngine,
    idx: usize,
    spec: &DecodeSpec,
) -> RarResult<()> {
    check_member_limits(&cx.entries()[idx].header, spec)
}

/// Start the per-run progress tracker for `on_progress`, reporting against
/// `total` (the summed uncompressed size of the members this run will write).
///
/// The caller's closure is **borrowed through a clone of the shared sink, not
/// taken out of it**. `ExtractOptions` is `Clone` and documents that a clone
/// reports to the same callback, so consuming the closure here would silence
/// every later run that reuses the value — silently, since the sink is an
/// `Option` and an emptied one just looks like "no callback". The per-member
/// baseline lives in the fresh tracker, so two runs sharing one sink each
/// count from their own zero and both reach their own total.
///
/// Returns `None` when the caller installed no sink, and reports nothing when
/// the sink is poisoned (an earlier callback panicked on a build where the
/// guard was not held), matching the writer's "a bad callback cannot break the
/// operation" policy.
pub(crate) fn start_progress(
    on_progress: crate::hooks::CallbackSlot<crate::hooks::ProgressFn>,
    total: u64,
) -> Option<ProgressHandle> {
    if !on_progress.is_installed() {
        return None;
    }
    let callback: Box<crate::hooks::ProgressFn> = Box::new(move |committed, total| {
        on_progress.with(|callback| callback(committed, total));
    });
    let handle = ProgressHandle::new(Some(callback));
    handle.set_total(total);
    Some(handle)
}

/// Call-local extraction state: one plan, running budget, progress tracker and
/// report shared by all members of a run.
pub(crate) struct ExtractRun<'a> {
    plan: &'a ExtractPlan,
    budget: UnpackedSizeBudget,
    disk_budget: DiskWriteBudget,
    progress: Option<ProgressHandle>,
    report: ExtractionReport,
}

impl<'a> ExtractRun<'a> {
    fn new(plan: &'a ExtractPlan, budget: UnpackedSizeBudget, total: u64) -> Self {
        let progress = start_progress(plan.decode.hooks.progress.clone(), total);
        Self {
            plan,
            budget,
            disk_budget: DiskWriteBudget::new(plan.max_disk_write_bytes),
            progress,
            report: ExtractionReport::default(),
        }
    }

    fn for_all(plan: &'a ExtractPlan, total: u64) -> Self {
        let budget = UnpackedSizeBudget::new(plan.decode.limits.max_total_unpacked_bytes);
        Self::new(plan, budget, total)
    }

    fn from_budget(plan: &'a ExtractPlan, budget: UnpackedSizeBudget) -> Self {
        let total = budget.total();
        Self::new(plan, budget, total)
    }

    pub(crate) fn into_report(self) -> ExtractionReport {
        self.report
    }

    pub(crate) fn charge(
        &mut self,
        entry: &EntryMetadata,
        phase: UnpackedLimitPhase,
    ) -> RarResult<()> {
        self.budget
            .charge(entry.header.unpacked_size, entry.name(), phase)
    }

    /// The one place a member's outcome decides report bucket, progress and
    /// error policy. Cancellation always aborts; `Collect` records a failing
    /// member and lets the run continue.
    pub(crate) fn finish_member(
        &mut self,
        index: usize,
        entry: &EntryMetadata,
        outcome: MemberOutcome,
    ) -> RarResult<()> {
        match outcome {
            MemberOutcome::Written {
                path,
                corrected,
                create_corrected,
            } => {
                self.record_corrections(corrected, create_corrected);
                self.report.record_written(path);
                if let Some(progress) = &self.progress {
                    let size = entry.header.unpacked_size;
                    progress.report(index, size, size);
                }
                Ok(())
            }
            MemberOutcome::Skipped(path) => {
                self.report.record_skipped(path);
                Ok(())
            }
            MemberOutcome::Refused(path) => {
                self.report.record_refused(path);
                Ok(())
            }
            MemberOutcome::CreateRefused(path) => {
                self.report.record_create_refused(path);
                Ok(())
            }
            MemberOutcome::Directory(_) | MemberOutcome::Ignored(_) => Ok(()),
            MemberOutcome::Failed {
                error,
                corrected,
                create_corrected,
            } => {
                self.record_corrections(corrected, create_corrected);
                if error.code() == crate::ErrorCode::Cancelled {
                    return Err(error);
                }
                match self.plan.error_policy {
                    ExtractErrorPolicy::Abort => Err(error),
                    ExtractErrorPolicy::Collect => {
                        self.report.record_failure(ExtractionFailure {
                            name: entry.name().to_string(),
                            index,
                            error,
                        });
                        Ok(())
                    }
                }
            }
        }
    }

    fn record_corrections(&mut self, corrected: Option<String>, create_corrected: Option<String>) {
        if let Some(name) = corrected {
            self.report.record_corrected(name);
        }
        if let Some(name) = create_corrected {
            self.report.record_create_corrected(name);
        }
    }
}

/// Extract all archive contents with explicit options, returning what was
/// written and what the skip-existing policy left untouched.
pub(crate) fn extract_all(
    cx: &mut dyn ReadEngine,
    dest_dir: impl AsRef<Path>,
    opts: crate::options::ExtractOptions,
) -> RarResult<ExtractionReport> {
    let plan = ExtractPlan::new(&opts);
    let dest = dest_dir.as_ref();
    fs::create_dir_all(dest)?;
    prepare_extraction(cx)?;

    // The progress total is the whole catalog's uncompressed size, known only
    // after the full catalog exists.
    let total: u64 = cx
        .entries()
        .iter()
        .map(|entry| entry.header.unpacked_size)
        .fold(0u64, u64::saturating_add);
    let mut run = ExtractRun::for_all(&plan, total);

    // Parallel extraction commits members out of archive order, so a
    // cumulative disk-write limit needs the serial path for deterministic
    // WinRAR-compatible accounting.
    if plan.max_disk_write_bytes.is_none() && extract_all_parallel(cx, dest, &mut run)? {
        return Ok(run.into_report());
    }

    let entries: Vec<_> = cx.entries().to_vec();
    for (index, entry) in entries.iter().enumerate() {
        cx.check_cancel()?;
        run.charge(entry, UnpackedLimitPhase::Extracting)?;
        let outcome = extract_entry(cx, index, entry, dest, &plan, &mut run.disk_budget)?;
        run.finish_member(index, entry, outcome)?;
    }
    // Under `Collect` the report is the outcome even when nothing landed:
    // `failed_count()` and `is_empty()` let the caller decide whether an
    // all-failed run is an error, instead of this layer guessing.
    Ok(run.into_report())
}

/// Extract the listed archive-order indices while sharing one [`ExtractRun`].
pub(crate) fn extract_indices(
    cx: &mut dyn ReadEngine,
    indices: &[usize],
    dest_dir: impl AsRef<Path>,
    plan: &ExtractPlan,
) -> RarResult<ExtractionReport> {
    let dest = dest_dir.as_ref();
    fs::create_dir_all(dest)?;
    prepare_extraction(cx)?;
    let mut budget = UnpackedSizeBudget::new(plan.decode.limits.max_total_unpacked_bytes);
    for &idx in indices {
        let entry = cx
            .entries()
            .get(idx)
            .ok_or_else(|| RarError::invalid_state("entry index is outside the current catalog"))?;
        budget.charge(
            entry.header.unpacked_size,
            entry.name(),
            UnpackedLimitPhase::Extracting,
        )?;
    }
    let mut run = ExtractRun::from_budget(plan, budget);
    for &idx in indices {
        cx.check_cancel()?;
        let entry =
            cx.entries().get(idx).cloned().ok_or_else(|| {
                RarError::invalid_state("entry index is outside the current catalog")
            })?;
        let outcome = extract_entry(cx, idx, &entry, dest, plan, &mut run.disk_budget)?;
        run.finish_member(idx, &entry, outcome)?;
    }
    Ok(run.into_report())
}

/// Make the catalog extractable from by replacing a quick-open catalog with
/// the fully scanned one (which also carries the STM service records).
fn prepare_extraction(cx: &mut dyn ReadEngine) -> RarResult<()> {
    crate::format::dispatch::read::ensure_full_catalog(cx)
}

/// Extract one entry by its archive-order catalog index and return the path.
pub(crate) fn extract_entry_at(
    cx: &mut dyn ReadEngine,
    idx: usize,
    dest_dir: impl AsRef<Path>,
    plan: &ExtractPlan,
) -> RarResult<PathBuf> {
    if idx >= cx.entries().len() {
        return Err(RarError::invalid_state(
            "entry index is outside the current catalog",
        ));
    }
    // Capture the member's payload position before the catalog can be
    // rebuilt. A quick-open catalog can order entries differently from
    // the full scan, so the index alone is not stable across the rescan
    // while the payload offset identifies the same member in both.
    let data_offset = cx.entries()[idx].chunks.first().map(|c| c.data_offset);
    let rebuilt = cx.read_ctx().quick_open_catalog;
    let dest = dest_dir.as_ref();
    fs::create_dir_all(dest)?;
    prepare_extraction(cx)?;
    let idx = if rebuilt {
        data_offset
            .and_then(|offset| {
                cx.entries().iter().position(|entry| {
                    entry
                        .chunks
                        .first()
                        .is_some_and(|chunk| chunk.data_offset == offset)
                })
            })
            .ok_or(RarError::StaleEntryId)?
    } else {
        idx
    };
    if idx >= cx.entries().len() {
        return Err(RarError::invalid_state(
            "entry index is outside the scanned catalog",
        ));
    }
    let entry = cx.entries()[idx].clone();
    let mut disk_budget = DiskWriteBudget::new(plan.max_disk_write_bytes);
    let outcome = extract_entry(cx, idx, &entry, dest, plan, &mut disk_budget)?;
    match outcome {
        MemberOutcome::Failed { error, .. } => Err(error),
        other => other
            .path()
            .map(Path::to_path_buf)
            .ok_or_else(|| RarError::invalid_state("extraction produced no destination")),
    }
}

/// Resolve the destination path for one member, applying the shared
/// extraction policies: flat extraction (`-e`), `-o-` (skip existing)
/// and `-or` (auto rename).
///
/// Flat extraction (`rar e` / `unrar e`) lands members in the
/// destination directory under their basename. The safe-path policy
/// always applies — the full member name is sanitized (which rejects
/// `..`/absolute/drive names) before its basename is used, so
/// traversal-shaped names cannot escape the destination. A directory
/// in flat mode resolves to the destination directory itself.
///
/// `Skip` means the destination exists and `skip_existing` is set, so
/// the caller must leave it untouched. Both the serial ([`extract_entry`])
/// and parallel (phase 3) paths call this, so they stay identical.
///
/// Normalize a `-ap<prefix>` value into a slash-separated prefix without
/// trailing separators, so it can be compared against stored member names.
pub(crate) fn strip_prefix_shape(prefix: &str) -> String {
    prefix.replace('\\', "/").trim_matches('/').to_string()
}

/// The characters Windows file-name components reject outright (the create
/// fails with `ERROR_INVALID_NAME` even through `\\?\` paths): quote, the
/// two wildcards, and the angle/pipe trio. The colon is handled by the
/// safe-path policy's own rule.
#[cfg(windows)]
const HOST_INVALID_NAME_CHARS: &[char] = &['*', '?', '"', '<', '>', '|'];

/// The member name with every host-invalid character replaced by `_`
/// (official 7.23's correction: `*.txt` → `_.txt`, `f?.rar` → `f_.rar`),
/// or `None` when the name is acceptable as-is. Unix hosts accept every
/// one of these characters, so this is a no-op there.
#[cfg(not(windows))]
fn correct_host_invalid_name(name: &str) -> Option<String> {
    let _ = name;
    None
}

#[cfg(windows)]
fn correct_host_invalid_name(name: &str) -> Option<String> {
    if !name.contains(HOST_INVALID_NAME_CHARS) {
        return None;
    }
    Some(
        name.chars()
            .map(|c| {
                if HOST_INVALID_NAME_CHARS.contains(&c) {
                    '_'
                } else {
                    c
                }
            })
            .collect(),
    )
}

/// Resolve one member's destination under an explicit extraction plan.
pub(crate) fn resolve_dest_path_with(
    entry: &EntryMetadata,
    dest_dir: &Path,
    options: &ExtractPlan,
) -> RarResult<Destination> {
    // `-ver` without a number extracts every version and keeps the version in
    // the file name (`name;N`), like WinRAR.
    let mut member_name = entry.header.name.clone();
    if options.file_version_suffix
        && let Some(version) = entry.file_version()
        && version > 0
    {
        member_name = format!("{member_name};{version}");
    }
    // `-ap<prefix>`: the prefix is removed from member names when extracting
    // (measured against 7.23: `x -apsrc` stores `src\f1.txt` as `f1.txt`; a
    // member that does not carry the prefix keeps its full name, and one
    // named exactly the prefix contributes nothing — the destination root is
    // already there). Directory members collapse the same way, so an
    // archive's `src` entry creates no `src` directory in the destination.
    if let Some(prefix) = options
        .strip_path_prefix
        .as_deref()
        .map(strip_prefix_shape)
        .filter(|prefix| !prefix.is_empty())
    {
        if member_name == prefix {
            return Ok(Destination::Skip(dest_dir.to_path_buf()));
        }
        let with_slash = format!("{prefix}/");
        if let Some(rest) = member_name.strip_prefix(&with_slash) {
            member_name = rest.to_string();
        }
    }
    // Members whose name carries characters the host filesystem rejects
    // (`* ? " < > |` on Windows): official attempts the literal name (fails),
    // prints "Cannot create <name>", corrects every invalid character to `_`
    // and extracts under the corrected name (measured against 7.23). The
    // substitution is a pure name transform applied before everything else,
    // so the corrected name flows through the same safe-path policy, the
    // overwrite modes and the collision handling as any other member. Unix
    // hosts accept these names verbatim. The literal name is threaded to the
    // report ("Cannot create <literal>"); the extraction outcome decides
    // whether the correction is reported at all.
    let mut create_corrected = None;
    if let Some(corrected) = correct_host_invalid_name(&member_name) {
        let literal = std::mem::take(&mut member_name);
        member_name = corrected;
        create_corrected = Some(literal);
    }
    let (dest_path, corrected) = if options.path_layout == crate::options::PathLayout::Flat {
        if is_directory_entry(entry) {
            return Ok(Destination::Extract {
                path: dest_dir.to_path_buf(),
                corrected: false,
                create_corrected: None,
            });
        }
        let (safe_name, corrected) =
            sanitize_archive_path_corrected(&member_name, options.allow_incompatible_names)?;
        let base = safe_name.rsplit('/').next().unwrap_or(&safe_name);
        (dest_dir.join(base), corrected)
    } else {
        crate::format::dispatch::read::dest::safe_dest_path_with_correction(
            dest_dir,
            &member_name,
            options.safe_paths,
            options.allow_incompatible_names,
        )?
    };

    // `-o-` (skip existing): members whose destination already exists
    // are left untouched.
    if options.existing_files == crate::options::ExistingFilePolicy::Skip && dest_path.exists() {
        return Ok(Destination::Skip(dest_path));
    }

    // Interactive overwrite prompt (WinRAR's console mode): ask about each
    // existing file. Directories never prompt (an existing directory is a
    // no-op). Without answering overwrite, the destination is left alone.
    if let crate::options::ExistingFilePolicy::Ask(prompt) = &options.existing_files
        && !is_directory_entry(entry)
        && dest_path.exists()
    {
        match prompt(&dest_path) {
            crate::options::OverwriteChoice::Overwrite
            | crate::options::OverwriteChoice::OverwriteAll => {}
            crate::options::OverwriteChoice::Skip => {
                return Ok(Destination::Skip(dest_path));
            }
            crate::options::OverwriteChoice::Rename => {
                return Ok(Destination::Extract {
                    path: next_free_name(&dest_path),
                    corrected,
                    create_corrected: create_corrected.clone(),
                });
            }
            crate::options::OverwriteChoice::Quit => return Err(RarError::Cancelled),
        }
    }

    // `-f` / `-u` (freshen/update): only replace a destination that is
    // older than the archived member. A missing destination is skipped
    // by freshen and extracted by update.
    let freshen = matches!(
        options.existing_files,
        crate::options::ExistingFilePolicy::Freshen
    );
    let update = matches!(
        options.existing_files,
        crate::options::ExistingFilePolicy::Update
    );
    if !is_directory_entry(entry) && (freshen || update) {
        match fs::metadata(&dest_path) {
            Ok(meta) => {
                let newer = match (
                    crate::format::dispatch::entry_view::file_header_modified_time(&entry.header),
                    meta.modified().ok(),
                ) {
                    (Some(archived), Some(dest_time)) => archived > dest_time,
                    _ => false,
                };
                if !newer {
                    return Ok(Destination::Skip(dest_path));
                }
            }
            Err(_) => {
                if freshen && !update {
                    return Ok(Destination::Skip(dest_path));
                }
            }
        }
    }

    // `-or` (auto rename): when the destination exists, insert `(N)`
    // before the extension (like WinRAR: a.txt -> a(1).txt).
    // Before that: a plain-overwrite run (`-o+` / `-y`) whose destination
    // name is occupied by a *non-empty* directory cannot create the member.
    // Official Rar/UnRAR report it per member ("Cannot create <name>") and
    // keep going with the rest, ending the run with the create-error code
    // (9); aborting there would lose every remaining member to one
    // collision. An *empty* directory keeps the replace-on-install behavior
    // (WinRAR swaps it for the file), which is why the emptiness matters.
    let occupied_by_directory = dest_path.is_dir()
        && std::fs::read_dir(&dest_path)
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(false);
    if !is_directory_entry(entry)
        && !entry.is_redirect()
        && occupied_by_directory
        && options.existing_files == crate::options::ExistingFilePolicy::Overwrite
    {
        return Ok(Destination::CreateRefused(dest_path));
    }
    let mut dest_path = dest_path;
    if options.existing_files == crate::options::ExistingFilePolicy::Rename
        && !is_directory_entry(entry)
    {
        dest_path = next_free_name(&dest_path);
    }
    Ok(Destination::Extract {
        path: dest_path,
        corrected,
        create_corrected,
    })
}

/// The first free sibling of `path` in the `name(N).ext` numbering WinRAR
/// uses for `-or` and the interactive "Rename" answer (`a.txt` ->
/// `a(1).txt`, then `a(2).txt`, ...).
fn next_free_name(path: &Path) -> PathBuf {
    // The stem and extension come from the *original* name: re-deriving them
    // from each renamed candidate would nest the suffix (`a(1)(2).txt`
    // instead of `a(2).txt`).
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (stem, ext) = match file_name.rfind('.') {
        Some(dot) if dot > 0 => (&file_name[..dot], &file_name[dot..]),
        _ => (file_name.as_str(), ""),
    };
    let mut dest = path.to_path_buf();
    let mut n = 1;
    while dest.exists() {
        dest = path.with_file_name(format!("{stem}({n}){ext}"));
        n += 1;
    }
    dest
}

/// The pre-write outcome for one member: either it is fully handled (a
/// directory created, a redirect written, a skipped/refused member) or there
/// is a file destination left to write.
enum MemberTarget {
    /// Nothing left to write; the outcome carries its report bucket.
    Done(MemberOutcome),
    /// A regular file destination to materialize, with any name corrections.
    File {
        path: PathBuf,
        corrected: Option<String>,
        create_corrected: Option<String>,
    },
}

/// Resolve one member's destination and handle the cases that carry no file
/// payload: a directory entry, a redirect member, and the skip/refuse
/// policies. Shared by the serial ([`extract_entry`]) and parallel replay
/// paths so the directory/redirect/`-ol-` policy cannot drift between them.
fn resolve_member_target(
    entry: &EntryMetadata,
    dest_dir: &Path,
    plan: &ExtractPlan,
) -> RarResult<MemberTarget> {
    // One read of the policy: all branches below must agree on whether a
    // member reports its outcome, so the guard is computed once here instead
    // of once per branch, where one could drift.
    let reports = reports_outcome(entry, plan);
    let (dest_path, corrected, create_corrected) =
        match resolve_dest_path_with(entry, dest_dir, plan)? {
            Destination::Extract {
                path,
                corrected,
                create_corrected,
            } => {
                let corrected = (reports && corrected).then(|| entry.name().to_string());
                let create_corrected = if reports { create_corrected } else { None };
                (path, corrected, create_corrected)
            }
            Destination::Skip(path) => {
                let outcome = if reports {
                    MemberOutcome::Skipped(path)
                } else {
                    MemberOutcome::Ignored(path)
                };
                return Ok(MemberTarget::Done(outcome));
            }
            Destination::CreateRefused(path) => {
                let outcome = if reports {
                    MemberOutcome::CreateRefused(path)
                } else {
                    MemberOutcome::Ignored(path)
                };
                return Ok(MemberTarget::Done(outcome));
            }
        };

    if is_directory_entry(entry) {
        materialize_directory(&dest_path)?;
        // Flat extraction resolves directories to the destination root
        // itself; the archived mode must not be applied to the caller's
        // directory.
        if dest_path.as_path() != dest_dir {
            crate::format::dispatch::read::dest::apply_member_attributes(
                &entry.header,
                &dest_path,
                plan,
            );
        }
        return Ok(MemberTarget::Done(MemberOutcome::Directory(dest_path)));
    }

    // RAR5 redirect records (symlinks, hardlinks, file copies): the entry
    // carries no data, only the target reference. `-ol-` skips them entirely.
    if let Some(redir) = crate::format::dispatch::entry_view::redirect_of(entry) {
        if plan.skip_links {
            return Ok(MemberTarget::Done(MemberOutcome::Ignored(dest_path)));
        }
        return match crate::format::dispatch::read::dest::extract_redirection(
            dest_dir, &dest_path, &redir, plan,
        )? {
            Some(path) => Ok(MemberTarget::Done(MemberOutcome::Written {
                path,
                corrected,
                create_corrected,
            })),
            // Refused link target: skip just this member, like WinRAR.
            None => Ok(MemberTarget::Done(MemberOutcome::Refused(dest_path))),
        };
    }

    if let Some(parent) = dest_path.parent() {
        // The member cannot be created when its parent path is held by a
        // file (or is otherwise unusable); official reports that per member
        // as `Cannot create <name>` and ends with exit 9, not as a fatal
        // I/O error.
        fs::create_dir_all(parent)
            .map_err(|error| RarError::create(&dest_path, error.to_string()))?;
    }
    Ok(MemberTarget::File {
        path: dest_path,
        corrected,
        create_corrected,
    })
}

/// Extract one entry's payload to disk and report its named outcome. File
/// contents are decoded to a temporary file and renamed over the destination
/// only after integrity checks pass, so a failure leaves no output behind —
/// unless `-kb` asked for the partial file
/// ([`materialize_member_file`]).
fn extract_entry(
    cx: &mut dyn ReadEngine,
    idx: usize,
    entry: &EntryMetadata,
    dest_dir: &Path,
    plan: &ExtractPlan,
    disk_budget: &mut DiskWriteBudget,
) -> RarResult<MemberOutcome> {
    if let Err(error) = validate_entry_limits(cx, idx, &plan.decode) {
        return Ok(MemberOutcome::Failed {
            error,
            corrected: None,
            create_corrected: None,
        });
    }

    let (dest_path, corrected, create_corrected) =
        match resolve_member_target(entry, dest_dir, plan) {
            Ok(MemberTarget::Done(outcome)) => return Ok(outcome),
            Ok(MemberTarget::File {
                path,
                corrected,
                create_corrected,
            }) => {
                // Charge only after the target resolved to an actual file:
                // skipped existing members, directories, refused links and
                // redirects never reach the disk and must not consume budget.
                disk_budget.charge(entry.header.unpacked_size)?;
                (path, corrected, create_corrected)
            }
            Err(error) => {
                return Ok(MemberOutcome::Failed {
                    error,
                    corrected: None,
                    create_corrected: None,
                });
            }
        };

    let keep_broken = plan.keep_broken();
    let bytes = plan.decode.hooks.member_progress.clone();
    let member_total = entry.header.unpacked_size;
    let materialized = materialize_member_file(&dest_path, keep_broken, |file| {
        let mut counted = MemberByteCounter::new(file, bytes, idx, member_total);
        crate::format::dispatch::read::decode_entry_to(cx, idx, &mut counted, &plan.decode)
            .map(|_| ())
    });
    if let Err(error) = materialized {
        return Ok(MemberOutcome::Failed {
            error,
            corrected,
            create_corrected,
        });
    }
    Ok(
        match post_process_member(cx, idx, entry, &dest_path, plan) {
            Ok(()) => MemberOutcome::Written {
                path: dest_path,
                corrected,
                create_corrected,
            },
            Err(error) => MemberOutcome::Failed {
                error,
                corrected,
                create_corrected,
            },
        },
    )
}

/// Post-write steps for one extracted file, shared by the serial and
/// parallel paths: restore mtime and attributes, attach NTFS streams, and
/// carry the mark of the web over.
fn post_process_member(
    cx: &mut dyn ReadEngine,
    idx: usize,
    entry: &EntryMetadata,
    dest_path: &Path,
    plan: &ExtractPlan,
) -> RarResult<()> {
    // Restore mtime (best-effort), including the nanosecond fraction
    // from the FILE_TIME extra record when present.
    if crate::format::dispatch::entry_view::file_header_has_mtime(&entry.header) {
        crate::format::dispatch::read::dest::apply_member_times(&entry.header, dest_path, plan);
    }
    // Restore NTFS alternate data streams attached to this member
    // (no-op on non-Windows, like the reference extractor).
    crate::format::dispatch::read::dest::extract_member_streams(cx, idx, dest_path, &plan.decode)?;
    crate::format::dispatch::read::dest::propagate_member_mark_of_the_web(cx, dest_path, plan);
    crate::format::dispatch::read::dest::apply_member_attributes(&entry.header, dest_path, plan);
    Ok(())
}

#[cfg(all(test, feature = "parallel"))]
mod parallel_budget_tests {
    use super::live_workers_for;

    /// Budget 100, packed 10: 90 + 10 fits one member, 45 + 10 fits two,
    /// and the largest are admitted first (worst case for the pool).
    #[test]
    fn concurrency_is_throttled_by_the_resident_budget() {
        assert_eq!(live_workers_for(10, &[90, 45, 45], 8, 100), 1);
        assert_eq!(live_workers_for(10, &[45, 45, 45, 45], 8, 100), 2);
        assert_eq!(live_workers_for(10, &[10, 10, 10, 10], 3, 100), 3);
        // Nothing fits: the caller must fall back to the serial path.
        assert_eq!(live_workers_for(100, &[90], 8, 150), 0);
        // Fewer members than workers: everything may run at once.
        assert_eq!(live_workers_for(0, &[1, 2, 3], 24, 8), 3);
    }
}

#[cfg(feature = "parallel")]
use crate::engine::DecryptedPayload;
#[cfg(feature = "parallel")]
use crate::format::rar5::read::{capped_dict_bytes, verify_integrity_for};
#[cfg(feature = "parallel")]
use crate::model::FileHeader;
#[cfg(feature = "parallel")]
use crate::parallel::extraction_pool;
/// Memory budget for the optional parallel path: pre-read packed payloads
/// plus the decoded buffers of the members that decode at the same time.
/// Archives whose estimated peak exceeds it stream sequentially.
#[cfg(feature = "parallel")]
const PARALLEL_PEAK_BUDGET: u64 = 512 * 1024 * 1024;
/// Worker count the pool would use if the budget allowed it.
#[cfg(feature = "parallel")]
fn parallel_workers(spec: &DecodeSpec) -> usize {
    extraction_pool(spec.threads.map(crate::options::ThreadCount::get))
        .current_num_threads()
        .max(1)
}
/// How many members may decode at once without exceeding the budget: the
/// pre-read payloads stay resident for the whole run, so the remaining
/// budget is filled with the largest decoded buffers first (the worst case
/// for a pool that picks up members in arbitrary order). Returns `0` when
/// not even one member fits.
#[cfg(feature = "parallel")]
pub(super) fn live_workers_for(
    packed_total: u64,
    sizes: &[u64],
    workers: usize,
    budget: u64,
) -> usize {
    let mut largest: Vec<u64> = sizes.to_vec();
    largest.sort_unstable_by(|a, b| b.cmp(a));
    let mut resident = packed_total;
    let mut live = 0usize;
    for size in largest {
        if live == workers {
            break;
        }
        let next = resident.saturating_add(size);
        if next > budget {
            break;
        }
        resident = next;
        live += 1;
    }
    live
}
/// Per-member verify outcome keyed by catalog index.
pub(crate) type VerifyBatch = Vec<(usize, RarResult<()>)>;
/// Where a parallel worker gets a member's payload from.
#[cfg(feature = "parallel")]
enum ParallelPayload {
    /// RAR5: pre-read and decrypted through the single engine cursor.
    Modern(DecryptedPayload),
    /// Legacy: the worker opens volume 0 itself and the reader pulls the
    /// split chunks (and later volumes) it needs.
    Legacy,
}
/// State shared by the legacy parallel workers.
#[cfg(feature = "parallel")]
struct LegacyParallelContext {
    volume_paths: Vec<PathBuf>,
    password: Option<String>,
    max_packed_bytes: u64,
}
/// Whether `idx` belongs to a solid run in either family. Solid chains
/// share decoder state and must stay on the sequential path.
#[cfg(feature = "parallel")]
fn parallel_solid_member(cx: &dyn ReadEngine, idx: usize) -> bool {
    if cx.family().is_rar13_to40() {
        crate::format::rar4::read::is_rar4_solid_member(cx, idx)
    } else {
        crate::format::rar5::read::solid::is_solid_chain_member(cx, idx)
    }
}
#[cfg(feature = "parallel")]
fn legacy_parallel_context(
    cx: &mut dyn ReadEngine,
    spec: &DecodeSpec,
) -> Option<LegacyParallelContext> {
    if cx.family().is_rar5_plus() {
        return None;
    }
    let (volume_paths, password) = {
        let p = cx.parts();
        (p.volume_paths.to_vec(), p.password.map(str::to_owned))
    };
    Some(LegacyParallelContext {
        volume_paths,
        password,
        max_packed_bytes: spec.max_packed_bytes(),
    })
}
/// Decode one non-solid legacy member from its own volume handle: reads
/// and decrypts the packed chunks (later volumes on demand), decodes, and
/// verifies the header CRC32.
#[cfg(feature = "parallel")]
fn decode_legacy_parallel(
    ctx: &LegacyParallelContext,
    hdr: &FileHeader,
    chunks: &[crate::model::DataChunk],
    spec: &DecodeSpec,
) -> RarResult<Vec<u8>> {
    check_member_limits(hdr, spec)?;
    let mut file = File::open(&ctx.volume_paths[0])?;
    let data = crate::format::rar4::decode_member_bytes(
        &mut file,
        &ctx.volume_paths,
        chunks,
        hdr,
        crate::format::rar4::MemberDecodeOptions {
            password: ctx.password.as_deref(),
            decoder: None,
            max_alloc_packed_bytes: ctx.max_packed_bytes,
            max_stream_packed_bytes: ctx.max_packed_bytes,
        },
    )?;
    crate::format::rar4::read::verify_member_crc(hdr, crc32fast::hash(&data))?;
    Ok(data)
}

/// Decode one member inside a pool worker and verify it — the per-member body
/// both parallel extract phases run.
///
/// `data` receives the decoded bytes, because a member that fails mid-decode is
/// still written under `keep_broken`; the caller decides whether to keep it.
/// `chunks` is the member's split-chunk list (legacy workers open the volume
/// What one parallel pass decodes, in the order the pass wants it.
///
/// A legacy archive reads nothing up front — each worker opens the volume
/// itself — so its payloads are placeholders and `legacy_chunks` carries the
/// members' data chunks instead. RAR5 reads every member's packed bytes once,
/// through the single engine cursor, before any worker starts.
#[cfg(feature = "parallel")]
struct ParallelInputs {
    legacy_ctx: Option<LegacyParallelContext>,
    payloads: Vec<(usize, ParallelPayload)>,
    headers: Vec<FileHeader>,
    legacy_chunks: Vec<Vec<crate::model::DataChunk>>,
}

/// Read what one parallel pass decodes, for the members in `order`.
///
/// Extraction walks the whole archive, verification only the requested
/// indices; both build their inputs here, so the two passes read the same bytes
/// through the same cursor in the same order.
#[cfg(feature = "parallel")]
fn read_parallel_inputs(
    cx: &mut dyn ReadEngine,
    order: &[usize],
    spec: &DecodeSpec,
) -> RarResult<ParallelInputs> {
    let legacy_ctx = legacy_parallel_context(cx, spec);
    let mut payloads = Vec::with_capacity(order.len());
    for &idx in order {
        cx.check_cancel()?;
        let payload = if legacy_ctx.is_some() {
            ParallelPayload::Legacy
        } else {
            ParallelPayload::Modern(crate::format::rar5::read::decode::read_packed_data(
                cx, idx, spec,
            )?)
        };
        payloads.push((idx, payload));
    }
    let headers: Vec<FileHeader> = payloads
        .iter()
        .map(|(idx, _)| cx.entries()[*idx].header.clone())
        .collect();
    let legacy_chunks: Vec<Vec<crate::model::DataChunk>> = if legacy_ctx.is_some() {
        payloads
            .iter()
            .map(|(idx, _)| cx.entries()[*idx].chunks.clone())
            .collect()
    } else {
        Vec::new()
    };
    Ok(ParallelInputs {
        legacy_ctx,
        payloads,
        headers,
        legacy_chunks,
    })
}

/// themselves) and is unused for RAR5 payloads. `legacy_ctx` and a
/// [`ParallelPayload::Legacy`] are built in the same phase, so a legacy payload
/// without a context is an internal error, not a user-facing failure.
#[cfg(feature = "parallel")]
fn decode_parallel_member(
    hdr: &FileHeader,
    payload: &ParallelPayload,
    chunks: &[crate::model::DataChunk],
    legacy_ctx: Option<&LegacyParallelContext>,
    spec: &DecodeSpec,
    data: &mut Vec<u8>,
) -> RarResult<()> {
    check_member_limits(hdr, spec)?;
    match payload {
        ParallelPayload::Modern(payload) => {
            let _ = capped_dict_bytes(hdr, spec.limits.max_dict_size)?;
            if hdr.packed_size != 0 || hdr.unpacked_size != 0 {
                crate::format::rar5::read::payload::decode_member(hdr, payload, None, data)?;
            }
            let crc = crc32fast::hash(data);
            let blake = hdr
                .hash_value
                .map(|_| crate::format::rar5::blake2sp::hash(data));
            verify_integrity_for(
                hdr,
                crc,
                blake,
                payload.params.as_ref(),
                payload.keys.as_ref(),
            )
        }
        ParallelPayload::Legacy => {
            let ctx = legacy_ctx
                .ok_or_else(|| RarError::invalid_state("legacy parallel context missing"))?;
            *data = decode_legacy_parallel(ctx, hdr, chunks, spec)?;
            Ok(())
        }
    }
}
/// Parallel extraction only engages for at least this many members...
#[cfg(feature = "parallel")]
const PARALLEL_MIN_MEMBERS: usize = 4;
/// ...and at least this much total unpacked data (Rayon overhead amortized).
#[cfg(feature = "parallel")]
const PARALLEL_MIN_UNPACKED: u64 = 8 * 1024 * 1024;

/// What a pooled run needs to know before it starts.
#[cfg(feature = "parallel")]
struct PoolPlan {
    /// Unpacked bytes across the batch, for the caller's
    /// `max_total_unpacked_bytes` check.
    unpacked: u64,
    /// Workers the memory budget allows; at least 2 whenever a plan exists.
    live: usize,
}

/// Whether the pool pays for this batch, and how wide it may run.
///
/// Both pooled paths — extraction and verification — decide this the same way,
/// so the gates live here instead of being restated per path: the format
/// supports pooled work, the batch has at least [`PARALLEL_MIN_MEMBERS`]
/// members, progress is off (it is ordered and per-member), no overwrite prompt
/// is pending (interactive and order-sensitive), no member continues a solid
/// chain, the batch reaches [`PARALLEL_MIN_UNPACKED`], and the memory budget
/// leaves at least two workers.
///
/// `members` yields `(catalog index, header)` in processing order. `None` means
/// "stay sequential", which is what every gate amounts to.
#[cfg(feature = "parallel")]
fn pool_plan<'a>(
    cx: &dyn ReadEngine,
    spec: &DecodeSpec,
    overwrite_prompt: bool,
    count: usize,
    members: impl Iterator<Item = (usize, &'a crate::model::FileHeader)>,
) -> Option<PoolPlan> {
    if !crate::format::dispatch::read::supports_parallel_extract(cx)
        || count < PARALLEL_MIN_MEMBERS
        || cx.progress_handle().is_some()
        || spec.hooks.has_progress()
        || spec.hooks.has_member_progress()
        || overwrite_prompt
    {
        return None;
    }
    let rar5 = cx.family().is_rar5_plus();
    let mut total_packed = 0u64;
    let mut total_unpacked = 0u64;
    let mut sizes = Vec::with_capacity(count);
    for (idx, hdr) in members {
        if parallel_solid_member(cx, idx) {
            return None;
        }
        total_packed = total_packed.saturating_add(hdr.packed_size);
        total_unpacked = total_unpacked.saturating_add(hdr.unpacked_size);
        sizes.push(hdr.unpacked_size);
    }
    if total_unpacked < PARALLEL_MIN_UNPACKED {
        return None;
    }
    let packed_budget = if rar5 { total_packed } else { 0 };
    // Throttle concurrency to the memory budget instead of sending the whole
    // archive to the serial path: 8x90 MB members with 200 MB of pre-read
    // payloads run three at a time instead of one after another.
    let live = live_workers_for(
        packed_budget,
        &sizes,
        parallel_workers(spec),
        PARALLEL_PEAK_BUDGET,
    );
    (live >= 2).then_some(PoolPlan {
        unpacked: total_unpacked,
        live,
    })
}
/// Parallel extraction for eligible archives (optional `parallel`
/// feature).
///
/// Eligible when [`pool_plan`] says so (member count, no solid chains, no
/// progress callback, a bounded memory budget), and on this path only for an
/// aborting error policy without `-kb` — see the gates below. RAR5 payloads are
/// read and decrypted sequentially (one engine cursor); legacy workers open
/// their own volume handle, so split and multi-volume members parallelize too.
/// Decoded members are integrity-checked on Rayon workers and the writes are
/// replayed in archive order, overlapping I/O with the decode of later
/// members. Ineligible archives fall back to the sequential path unchanged.
#[cfg_attr(not(feature = "parallel"), allow(unused_variables, dead_code))]
pub(crate) fn extract_all_parallel(
    cx: &mut dyn ReadEngine,
    dest: &Path,
    run: &mut ExtractRun<'_>,
) -> RarResult<bool> {
    #[cfg(feature = "parallel")]
    let out = {
        use rayon::prelude::*;
        let spec = &run.plan.decode;
        // Per-member outcomes need archive order and a decision per member: the
        // parallel path decodes every member up front, so `Abort` could not stop
        // at the first failure and `Collect` would report a failure the serial
        // ordering had already passed. Both go to the serial path.
        if run.plan.error_policy != ExtractErrorPolicy::Abort {
            return Ok(false);
        }
        // `-kb` must install the bytes that did decode before the failure is
        // reported; the parallel path buffers whole members and would drop them.
        if run.plan.keep_broken() {
            return Ok(false);
        }
        let entries = cx.entries();
        let Some(batch) = pool_plan(
            cx,
            spec,
            matches!(
                run.plan.existing_files,
                crate::options::ExistingFilePolicy::Ask(_)
            ),
            entries.len(),
            entries.iter().enumerate().map(|(i, e)| (i, &e.header)),
        ) else {
            return Ok(false);
        };
        let total_unpacked = batch.unpacked;
        if let Some(limit) = spec.limits.max_total_unpacked_bytes
            && total_unpacked > limit
        {
            return Err(RarError::limit_exceeded(
                limit,
                "total unpacked size exceeds limit",
            ));
        }
        // Phase 1 (RAR5 only): read + decrypt all payloads sequentially. A
        // legacy worker needs no such pass: it opens volume 0 itself.
        let order: Vec<usize> = (0..cx.entries().len()).collect();
        let ParallelInputs {
            legacy_ctx,
            payloads,
            headers,
            legacy_chunks,
        } = read_parallel_inputs(cx, &order, spec)?;
        /// One member decoded in phase 2: `error` carries the failure that
        /// interrupted the decode, with `data` holding the bytes produced so
        /// far so the replay can honor `-kb`.
        struct DecodedMember {
            idx: usize,
            data: Vec<u8>,
            error: Option<RarError>,
        }
        // Phase 2+3: decode and integrity-check on the Rayon pool while this
        // thread replays the finished members in archive order. Writes stay
        // single-threaded (all `-o-`/`-kb`/overwrite semantics live here), but
        // they overlap with the decode of later members instead of starting
        // after a full parallel pass — on write-bound runs the wall time is
        // then roughly the write time, not decode + write. Results arrive out
        // of order; `pending` re-orders them and holds at most a small window
        // because the workers block on the bounded channel.
        let plan = run.plan;
        let keep_broken = plan.keep_broken();
        let payload_count = payloads.len();
        let window = crate::parallel::pool_threads(4).max(1) * 2;
        let (tx, rx) = std::sync::mpsc::sync_channel::<DecodedMember>(window);
        let mut pending: std::collections::BTreeMap<usize, DecodedMember> =
            std::collections::BTreeMap::new();
        let mut next = 0usize;
        let replay = |cx: &mut dyn ReadEngine,
                      run: &mut ExtractRun<'_>,
                      member: DecodedMember|
         -> RarResult<()> {
            let idx = member.idx;
            // `resolve_member_target` and `finish_member` need the archive, so
            // the entry is cloned out of the catalog first (the serial loop
            // keeps a whole-catalog snapshot for the same reason).
            let entry = cx.entries()[idx].clone();
            // The directory/redirect/skip prelude is shared with the serial path.
            let (dest_path, corrected, create_corrected) =
                match resolve_member_target(&entry, dest, plan)? {
                    MemberTarget::Done(outcome) => {
                        run.finish_member(idx, &entry, outcome)?;
                        return Ok(());
                    }
                    MemberTarget::File {
                        path,
                        corrected,
                        create_corrected,
                    } => (path, corrected, create_corrected),
                };
            if let Some(err) = member.error {
                // Report the failure through the closure: that is what makes
                // `materialize_member_file` apply the `-kb` policy to the
                // decoded bytes (returning `Ok` here would install them even
                // without `-kb`). A staging I/O error would win over `err`.
                let staged = materialize_member_file(&dest_path, keep_broken, |file| {
                    file.write_all(&member.data)?;
                    Err(err)
                });
                let error = match staged {
                    Err(error) => error,
                    // Unreachable: the closure above never reports success.
                    Ok(()) => RarError::invalid_state("failed member staged as complete"),
                };
                run.finish_member(
                    idx,
                    &entry,
                    MemberOutcome::Failed {
                        error,
                        corrected,
                        create_corrected,
                    },
                )?;
                return Ok(());
            }
            let written = materialize_member_file(&dest_path, keep_broken, |file| {
                file.write_all(&member.data)?;
                Ok(())
            });
            if let Err(error) = written {
                run.finish_member(
                    idx,
                    &entry,
                    MemberOutcome::Failed {
                        error,
                        corrected,
                        create_corrected,
                    },
                )?;
                return Ok(());
            }
            let outcome = match post_process_member(cx, idx, &entry, &dest_path, plan) {
                Ok(()) => MemberOutcome::Written {
                    path: dest_path,
                    corrected,
                    create_corrected,
                },
                Err(error) => MemberOutcome::Failed {
                    error,
                    corrected,
                    create_corrected,
                },
            };
            run.finish_member(idx, &entry, outcome)?;
            Ok(())
        };
        let outcome: RarResult<()> = std::thread::scope(|scope| {
            scope.spawn(|| {
                payloads.into_par_iter().enumerate().for_each_with(
                    tx,
                    |tx, (slot, (idx, payload))| {
                        // `headers` and `legacy_chunks` are in payload order, so the
                        // slot — not the entry index — is what indexes them; the
                        // replay needs the entry index (`idx`) to look the entry up
                        // in the catalog.
                        let hdr = &headers[slot];
                        let mut data = Vec::new();
                        let chunks = legacy_chunks
                            .get(slot)
                            .map(|chunks| chunks.as_slice())
                            .unwrap_or(&[]);
                        let error = decode_parallel_member(
                            hdr,
                            &payload,
                            chunks,
                            legacy_ctx.as_ref(),
                            spec,
                            &mut data,
                        )
                        .err();
                        // A closed receiver means the run already failed; dropping
                        // the member and stopping is correct.
                        let _ = tx.send(DecodedMember { idx, data, error });
                    },
                )
            });
            for member in rx.iter() {
                pending.insert(member.idx, member);
                while let Some(member) = pending.remove(&next) {
                    replay(cx, run, member)?;
                    next += 1;
                }
            }
            Ok(())
        });
        outcome?;
        if !pending.is_empty() || next != payload_count {
            return Err(RarError::invalid_state(
                "parallel extraction lost a member result",
            ));
        }
        Ok(true)
    };
    #[cfg(not(feature = "parallel"))]
    // No parallel path exists in this build; the caller streams.
    let out = Ok(false);
    out
}

/// Verify the listed catalog indices in parallel, or `None` when the
/// archive is not eligible (callers then take the serial path).
///
/// The gates are [`pool_plan`]'s — the same ones [`extract_all_parallel`]
/// applies: enough members, no solid chains, no progress callback (progress is
/// per-member and ordered), and a bounded in-memory budget. Packed payloads are
/// read sequentially because a single `ReadEngine` cursor cannot be shared across
/// workers; decoding and integrity checking — the CPU-bound part — then runs on
/// the Rayon pool.
///
/// Results are returned in the caller's index order with the decoded bytes
/// discarded, so a `t` run holds at most the packed payloads plus the
/// largest member buffer per worker.
#[cfg_attr(not(feature = "parallel"), allow(unused_variables, dead_code))]
pub(crate) fn verify_members_parallel(
    cx: &mut dyn ReadEngine,
    indices: &[usize],
    spec: &DecodeSpec,
) -> RarResult<Option<VerifyBatch>> {
    #[cfg(feature = "parallel")]
    let out = {
        use rayon::prelude::*;
        if indices.iter().any(|&idx| idx >= cx.entries().len()) {
            return Ok(None);
        }
        let entries = cx.entries();
        let Some(batch) = pool_plan(
            cx,
            spec,
            false,
            indices.len(),
            indices.iter().map(|&idx| (idx, &entries[idx].header)),
        ) else {
            return Ok(None);
        };
        let live = batch.live;
        let total_unpacked = batch.unpacked;
        if let Some(limit) = spec.limits.max_total_unpacked_bytes
            && total_unpacked > limit
        {
            return Err(RarError::limit_exceeded(
                limit,
                "total unpacked size exceeds limit",
            ));
        }
        // Phase 1 (RAR5 only): read + decrypt payloads through the single
        // engine cursor. Legacy workers read their own volume instead.
        let ParallelInputs {
            legacy_ctx,
            payloads,
            headers,
            legacy_chunks,
        } = read_parallel_inputs(cx, indices, spec)?;
        // Phase 2: decode + integrity-check in parallel. Every worker owns its
        // header/payload and drops the decoded bytes as soon as the hashes are
        // computed.
        let results = extraction_pool(Some(live)).install(|| {
            payloads
                .into_par_iter()
                .enumerate()
                .map(|(slot, (idx, payload))| {
                    let hdr = &headers[slot];
                    let chunks = legacy_chunks
                        .get(slot)
                        .map(|chunks| chunks.as_slice())
                        .unwrap_or(&[]);
                    let mut data = Vec::new();
                    let outcome = decode_parallel_member(
                        hdr,
                        &payload,
                        chunks,
                        legacy_ctx.as_ref(),
                        spec,
                        &mut data,
                    );
                    (idx, outcome)
                })
                .collect()
        });
        cx.check_cancel()?;
        Ok(Some(results))
    };
    #[cfg(not(feature = "parallel"))]
    // No parallel path exists in this build; the caller checks inline.
    let out = Ok(None);
    out
}
