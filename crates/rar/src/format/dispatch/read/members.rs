//! Whole-archive and single-member extraction.
//!
//! [`extract_all`] picks the parallel path for large archives
//! when the memory budget allows, otherwise streams member by member;
//! [`extract_entry`] is the shared per-member body.

mod report;
mod target;

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::engine::ReadEngine;
use crate::engine::{EntryMetadata, MAX_DICT_SIZE_LOG};
use crate::error::{RarError, RarResult};
use crate::fs::atomic::{create_temp, replace_file};
#[cfg(feature = "parallel")]
use crate::fs::evidence::HashSink;
use crate::fs::evidence::WriteReceipt;
use crate::hooks::{MemberByteCounter, ProgressHandle};
use crate::options::{
    DecodeSpec, DiskWriteBudget, ExtractErrorPolicy, ExtractPlan, UnpackedLimitPhase,
    UnpackedSizeBudget,
};

use report::MemberOutcome;
pub use report::{ExtractionFailure, ExtractionReport};
pub(crate) use target::strip_prefix_shape;
use target::{MemberTarget, resolve_member_target};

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
fn materialize_member_file(
    dest_path: &Path,
    plan: &ExtractPlan,
    produce: impl FnOnce(&mut dyn Write) -> RarResult<()>,
) -> RarResult<Option<WriteReceipt>> {
    let keep_broken = plan.keep_broken();
    let write = |file: &mut File| -> RarResult<_> {
        let receipt = if plan.track_outputs {
            Some(WriteReceipt::record(file, produce)?)
        } else {
            produce(file)?;
            None
        };
        file.flush()?;
        Ok(receipt)
    };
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
                let result = write(&mut file);
                drop(file);
                if result.is_err() && !keep_broken {
                    let _ = fs::remove_file(dest_path);
                }
                return result;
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
    let result = write(&mut file);
    // Release the handle before installing: on Windows the replacement fails
    // while another handle still has the staged file open.
    drop(file);
    match result {
        Ok(receipt) => install_member_file(&tmp_path, dest_path).map(|()| receipt),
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

/// The decoding window allocated for a member, in bytes.
///
/// RAR5 uses `128 KiB << comp_dict_size`; RAR7 carries the byte count
/// directly, rounded up by the codec. Legacy RAR 1.5–4.x store
/// `log2(window/64 KiB)` in the same bits
/// (RAR 1.3/1.4 leave it at zero, the fixed 64 KiB window).
fn member_dictionary_bytes(hdr: &crate::model::FileHeader) -> RarResult<u64> {
    if hdr.format_version >= 5 {
        crate::codec::lzss_huff::checked_window_bytes(hdr.comp_dict_size, hdr.dict_size_bytes)
    } else {
        Ok((64u64 * 1024) << hdr.comp_dict_size.min(6))
    }
}

/// Reject a member whose declared limits the current options cannot serve.
///
/// The dictionary-size log, the unpacked size and WinRAR's `-limm` memory
/// usage limit are checked here once for every extract path: the serial
/// validation, both parallel decode phases and the reuse of a cached member.
/// Keeping the rules together is what stops one path admitting a member
/// another rejects — the parallel phases call this with the same `opts` the
/// serial path validated with.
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
    if let Some(limit) = spec.limits.max_memory_bytes
        && !hdr.is_directory
        && hdr.comp_method != 0
    {
        let current = member_dictionary_bytes(hdr)?;
        if current > limit {
            return Err(RarError::memory_usage_limit_exceeded(limit, current));
        }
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
                receipt,
                corrected,
                create_corrected,
            } => {
                self.record_corrections(corrected, create_corrected);
                if self.plan.track_outputs {
                    self.report.track_output(index, &path, receipt);
                }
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
            MemberOutcome::Directory(path) if self.plan.track_outputs => {
                self.report.track_output(index, &path, None);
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
                        self.report.record_failure(ExtractionFailure::new(
                            entry.name().to_string(),
                            index,
                            error,
                        ));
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

    let bytes = plan.decode.hooks.member_progress.clone();
    let member_total = entry.header.unpacked_size;
    let materialized = materialize_member_file(&dest_path, plan, |file| {
        let mut counted = MemberByteCounter::new(file, bytes, idx, member_total);
        crate::format::dispatch::read::decode_entry_to(cx, idx, &mut counted, &plan.decode)
            .map(|_| ())
    });
    Ok(
        match materialized.and_then(|receipt| {
            post_process_member(cx, idx, entry, &dest_path, plan)?;
            Ok(receipt)
        }) {
            Ok(receipt) => MemberOutcome::Written {
                path: dest_path,
                receipt,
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
/// A digest exists only for explicitly requested, successfully verified slots.
pub(crate) type VerifyBatch = Vec<(usize, RarResult<Option<[u8; 32]>>)>;
/// Where a parallel worker gets a member's payload from.
#[cfg(feature = "parallel")]
enum ParallelPayload {
    /// RAR5: pre-read and decrypted through the single engine cursor.
    Modern(RarResult<DecryptedPayload>),
    /// A modern STORE member verified directly through the input cursor.
    /// Unlike extraction, verification needs no bytes for replay.
    VerifiedStore(RarResult<Option<[u8; 32]>>),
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

#[cfg(feature = "parallel")]
#[derive(Clone, Copy)]
enum ParallelPass<'a> {
    Extract,
    /// Digest requests in pass order, not catalog order.
    Verify(&'a [bool]),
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
    pass: ParallelPass<'_>,
) -> RarResult<ParallelInputs> {
    let legacy_ctx = legacy_parallel_context(cx, spec);
    let mut payloads = Vec::with_capacity(order.len());
    for (slot, &idx) in order.iter().enumerate() {
        cx.check_cancel()?;
        let payload = if legacy_ctx.is_some() {
            ParallelPayload::Legacy
        } else if let ParallelPass::Verify(digests) = pass
            && cx.entries()[idx].header.comp_method == crate::format::rar5::COMP_METHOD_STORE
        {
            // There is no codec work to delegate. Keep only this slot's
            // outcome, not the entire STORE payload until the pool starts.
            let result = HashSink::optional(digests[slot], |sink| {
                crate::format::rar5::read::decode::decode_file_to(cx, idx, sink, spec, None)
            });
            if matches!(result, Err(RarError::Cancelled)) {
                return Err(RarError::Cancelled);
            }
            ParallelPayload::VerifiedStore(result)
        } else {
            // Verification reports read/decryption failures in the same slots
            // as decode failures. Extraction must still abort before writing.
            let result = crate::format::rar5::read::decode::read_packed_data(cx, idx, spec);
            match result {
                Err(error)
                    if matches!(pass, ParallelPass::Extract)
                        || matches!(error, RarError::Cancelled) =>
                {
                    return Err(error);
                }
                result => ParallelPayload::Modern(result),
            }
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

/// Decode one member inside a pool worker and verify it. `data` holds
/// decoded output for extraction. Only legacy workers open their own volumes.
#[cfg(feature = "parallel")]
fn decode_parallel_member(
    hdr: &FileHeader,
    payload: ParallelPayload,
    chunks: &[crate::model::DataChunk],
    legacy_ctx: Option<&LegacyParallelContext>,
    spec: &DecodeSpec,
    data: &mut Vec<u8>,
) -> RarResult<()> {
    check_member_limits(hdr, spec)?;
    match payload {
        ParallelPayload::VerifiedStore(_) => Err(RarError::invalid_state(
            "verification result cannot supply extracted data",
        )),
        ParallelPayload::Modern(payload) => {
            let _ = capped_dict_bytes(hdr, spec.limits.max_dict_size)?;
            let payload = payload?;
            if hdr.packed_size != 0 || hdr.unpacked_size != 0 {
                crate::format::rar5::read::payload::decode_member(hdr, &payload, None, data)?;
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
        } = read_parallel_inputs(cx, &order, spec, ParallelPass::Extract)?;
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
                let staged = materialize_member_file(&dest_path, plan, |file| {
                    file.write_all(&member.data)?;
                    Err(err)
                });
                let error = match staged {
                    Err(error) => error,
                    // Unreachable: the closure above never reports success.
                    Ok(_) => RarError::invalid_state("failed member staged as complete"),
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
            let written = materialize_member_file(&dest_path, plan, |file| {
                file.write_all(&member.data)?;
                Ok(())
            });
            let outcome = match written.and_then(|receipt| {
                post_process_member(cx, idx, &entry, &dest_path, plan)?;
                Ok(receipt)
            }) {
                Ok(receipt) => MemberOutcome::Written {
                    path: dest_path,
                    receipt,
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
                            payload,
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
    digests: &[bool],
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
        } = read_parallel_inputs(cx, indices, spec, ParallelPass::Verify(digests))?;
        // Phase 2: decode + integrity-check in parallel. Every worker owns its
        // header/payload and drops the decoded bytes as soon as the hashes are
        // computed.
        let results = extraction_pool(Some(live)).install(|| {
            payloads
                .into_par_iter()
                .enumerate()
                .map(|(slot, (idx, payload))| {
                    if let ParallelPayload::VerifiedStore(result) = payload {
                        return (idx, result);
                    }
                    let hdr = &headers[slot];
                    let chunks = legacy_chunks
                        .get(slot)
                        .map(|chunks| chunks.as_slice())
                        .unwrap_or(&[]);
                    let mut data = Vec::new();
                    let outcome = decode_parallel_member(
                        hdr,
                        payload,
                        chunks,
                        legacy_ctx.as_ref(),
                        spec,
                        &mut data,
                    );
                    (
                        idx,
                        outcome.map(|()| digests[slot].then(|| HashSink::digest(&data))),
                    )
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::FileHeader;

    #[cfg(feature = "parallel")]
    #[test]
    fn verify_pre_read_keeps_only_store_results_in_catalog_order() {
        use crate::archive::RarArchive;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mixed.rar");
        let mut writer = RarArchive::create_with_options(&path, Default::default()).unwrap();
        writer.add_bytes("good", b"intact", 0).unwrap();
        writer.add_bytes("packed", &[7; 32 * 1024], 3).unwrap();
        writer
            .add_bytes("broken", b"damage this payload", 0)
            .unwrap();
        writer.close().unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        let offset = bytes.windows(11).position(|w| w == b"damage this").unwrap();
        bytes[offset] ^= 1;
        std::fs::write(&path, bytes).unwrap();
        let mut reader = RarArchive::open(path).unwrap();
        let inputs = read_parallel_inputs(
            &mut reader,
            &[2, 1, 0],
            &DecodeSpec::default(),
            ParallelPass::Verify(&[true, false, true]),
        )
        .unwrap();
        assert!(matches!(
            inputs.payloads.as_slice(),
            [
                (2, ParallelPayload::VerifiedStore(Err(_))),
                (1, ParallelPayload::Modern(Ok(_))),
                (0, ParallelPayload::VerifiedStore(Ok(Some(digest)))),
            ] if *digest == HashSink::digest(b"intact")
        ));
    }

    #[test]
    fn memory_limit_precedes_host_window_conversion() {
        // Both windows exceed usize on i686, but only the RAR5 declaration does.
        let limit = 3u64 << 30;
        let window = 4u64 << 30;
        let mut spec = DecodeSpec::default();
        spec.limits.max_memory_bytes = Some(limit);
        for (log, bytes) in [(15, None), (14, Some(limit))] {
            let hdr = FileHeader {
                format_version: 5,
                comp_method: 3,
                comp_dict_size: log,
                dict_size_bytes: bytes,
                ..Default::default()
            };
            let error = check_member_limits(&hdr, &spec).unwrap_err();
            assert_eq!(error.memory_usage_limit(), Some((limit, window)));
        }
    }
}
