//! Async task glue: napi `Task` implementations and the factory functions
//! that build them, plus the entry-planning and progress helpers.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use napi::bindgen_prelude::*;
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi_derive::napi;

use crate::error::to_napi_error;
use crate::guard::run_guarded;
use crate::options::{
  checked_js_integer, checked_optional_js_usize, dictionary_from_parsed, parse_dict_size,
};
use crate::{
  AppendArchiveOptions, CreateArchiveOptions, CreateResult, EntryInfo, EntryInput,
  ExtractArchiveOptions, ExtractMemberOptions, ExtractionResult, ProgressData, RenameEntry,
};

/// Maximum per-file size read into memory by the rar-rs library (4 GiB).
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Maximum total input size across all entries (32 GiB).
const MAX_TOTAL_BYTES: u64 = 32 * 1024 * 1024 * 1024;

/// Convert an item count to the `u32` the JS surface reports. Counts are
/// bounded by the archive/plan size in practice, but never truncate silently.
fn count_to_u32(value: usize, what: &str) -> Result<u32> {
  u32::try_from(value).map_err(|_| {
    Error::new(
      Status::GenericFailure,
      format!("{what} count {value} exceeds the u32 limit"),
    )
  })
}

/// Open a reader for a read task: seed `options` (e.g. the scan strategy), then
/// attach the task's password unless it is empty. The one place the empty
/// password rule lives; every read path goes through here.
fn open_reader(
  archive_path: &str,
  password: Option<&str>,
  options: rar_rs::OpenOptions,
) -> Result<rar_rs::ArchiveReader> {
  let mut options = options;
  if let Some(password) = password.filter(|pw| !pw.is_empty()) {
    options = options.password(password);
  }
  rar_rs::ArchiveReader::open_with(archive_path, options).map_err(to_napi_error)
}

/// One validated entry from the JS `EntryInput` list.
///
/// The JS boundary is stringly typed by necessity, but that stops here:
/// downstream passes match on variants instead of re-checking whether an
/// optional `path`, `data` or `target` is present for a given `kind` string.
enum PlannedEntry {
  File {
    path: PathBuf,
    name: String,
  },
  Directory {
    path: PathBuf,
    name: String,
  },
  Bytes {
    name: String,
    data: Vec<u8>,
  },
  Redirect {
    name: String,
    kind: rar_rs::RedirectType,
    target: String,
  },
}

impl PlannedEntry {
  fn input_size(&self) -> Result<u64> {
    match self {
      PlannedEntry::File { path, .. } => fs::metadata(path).map(|meta| meta.len()).map_err(|err| {
        Error::new(
          Status::GenericFailure,
          format!("stat {}: {err}", path.display()),
        )
      }),
      PlannedEntry::Bytes { data, .. } => Ok(data.len() as u64),
      // Directories write only a header — their children arrive as explicit
      // file entries, so counting the tree again would double-count the
      // progress denominator (and the 32 GiB budget).
      PlannedEntry::Directory { .. } => Ok(0),
      // Redirect entries write no payload, only the redirect extra record.
      PlannedEntry::Redirect { .. } => Ok(0),
    }
  }
}

/// A validated entry list plus the archive-wide input total computed once.
struct PreparedEntries {
  entries: Vec<PlannedEntry>,
  total_bytes: u64,
}

/// One redirect entry ready for `ArchiveWriter::add_redirect_member`.
struct PlannedRedirect {
  name: String,
  kind: rar_rs::RedirectType,
  target: String,
}

impl PreparedEntries {
  fn from_entry_inputs(inputs: &[EntryInput], max_total_bytes: Option<u64>) -> Result<Self> {
    let entries = plan_entries(inputs)?;
    let mut total_bytes = 0u64;
    for entry in &entries {
      total_bytes = total_bytes.saturating_add(entry.input_size()?);
      if total_bytes > MAX_TOTAL_BYTES {
        return Err(Error::new(
          Status::InvalidArg,
          "total input size exceeds 32 GiB limit",
        ));
      }
    }
    if let Some(limit) = max_total_bytes
      && total_bytes > limit
    {
      return Err(Error::new(
        Status::InvalidArg,
        format!(
          "total input size {:.1} MiB exceeds limit {:.1} MiB",
          total_bytes as f64 / 1048576.0,
          limit as f64 / 1048576.0
        ),
      ));
    }
    Ok(Self {
      entries,
      total_bytes,
    })
  }

  fn total_bytes(&self) -> u64 {
    self.total_bytes
  }

  /// Build the borrowed data batch. Redirect entries are written after the
  /// batch by the caller (they carry no payload, mirroring CLI `-ol`/`-oh`
  /// ordering).
  fn build_write_batch(&self, level: u8) -> Result<Vec<rar_rs::WriteEntry<'_>>> {
    let compression = rar_rs::CompressionLevel::try_from(level)
      .map_err(|err| Error::new(Status::InvalidArg, format!("level: {err}")))?;
    let options = rar_rs::EntryWriteOptions::new().compression_level(compression);
    let mut batch: Vec<rar_rs::WriteEntry<'_>> = Vec::with_capacity(self.entries.len());
    for entry in &self.entries {
      match entry {
        PlannedEntry::File { path, name } => {
          batch.push(rar_rs::WriteEntry::Path {
            path,
            name: if name.is_empty() { None } else { Some(name) },
            options,
          });
        }
        PlannedEntry::Directory { path, name } => {
          batch.push(rar_rs::WriteEntry::Directory {
            path,
            name: Some(name),
          });
        }
        PlannedEntry::Bytes { name, data } => {
          batch.push(rar_rs::WriteEntry::Bytes {
            name,
            data,
            options,
          });
        }
        PlannedEntry::Redirect { .. } => {}
      }
    }
    Ok(batch)
  }

  /// Redirect entries in input order, so the caller can add them after the
  /// data batch.
  fn redirects(&self) -> Vec<PlannedRedirect> {
    self
      .entries
      .iter()
      .filter_map(|entry| match entry {
        PlannedEntry::Redirect { name, kind, target } => Some(PlannedRedirect {
          name: name.clone(),
          kind: *kind,
          target: target.clone(),
        }),
        _ => None,
      })
      .collect()
  }
}

pub struct CreateArchiveTask {
  opts: CreateArchiveOptions,
  /// Taken out of `opts` at construction so the task holds the password in a
  /// buffer that is wiped when it finishes, not in the JS-facing struct.
  password: Option<rar_rs::Password>,
  progress: Option<ThreadsafeFunction<ProgressData, ()>>,
  /// Send-safe cancellation flag wired to the JS AbortSignal in the
  /// factory function (the signal itself is `!Send` and cannot live in
  /// the task).
  cancel: Option<Arc<AtomicBool>>,
}

fn plan_entries(entries: &[EntryInput]) -> Result<Vec<PlannedEntry>> {
  let mut planned = Vec::with_capacity(entries.len());
  for e in entries {
    match e.kind.as_str() {
      "file" => {
        let path = e
          .path
          .as_ref()
          .ok_or_else(|| Error::new(Status::InvalidArg, "file entry missing `path`"))?;
        let path = PathBuf::from(path);
        let meta = fs::metadata(&path).map_err(|err| {
          Error::new(
            Status::InvalidArg,
            format!("cannot stat {}: {err}", path.display()),
          )
        })?;
        if !meta.is_file() {
          return Err(Error::new(
            Status::InvalidArg,
            format!("{} is not a file", path.display()),
          ));
        }
        if meta.len() > MAX_FILE_BYTES {
          return Err(Error::new(
            Status::InvalidArg,
            format!(
              "{} is {:.1} GiB, the binding supports inputs up to 4 GiB",
              path.display(),
              meta.len() as f64 / (1 << 30) as f64
            ),
          ));
        }
        planned.push(PlannedEntry::File {
          name: e.name.clone().unwrap_or_else(|| basename(&path)),
          path,
        });
      }
      "dir" => {
        let path = e
          .path
          .as_ref()
          .ok_or_else(|| Error::new(Status::InvalidArg, "dir entry missing `path`"))?;
        let path = PathBuf::from(path);
        if !path.is_dir() {
          return Err(Error::new(
            Status::InvalidArg,
            format!("{} is not a directory", path.display()),
          ));
        }
        planned.push(PlannedEntry::Directory {
          name: e.name.clone().unwrap_or_else(|| basename(&path)),
          path,
        });
      }
      "bytes" => {
        let data = e
          .data
          .as_ref()
          .ok_or_else(|| Error::new(Status::InvalidArg, "bytes entry missing `data`"))?
          .as_ref()
          .to_vec();
        if data.len() as u64 > MAX_FILE_BYTES {
          return Err(Error::new(Status::InvalidArg, "bytes entry exceeds 4 GiB"));
        }
        let name = e
          .name
          .clone()
          .ok_or_else(|| Error::new(Status::InvalidArg, "bytes entry missing `name`"))?;
        planned.push(PlannedEntry::Bytes { name, data });
      }
      "redirect" => {
        let redir_type = checked_js_integer(e.redir_type.unwrap_or(f64::NAN), "redir_type", 1, 5)?;
        let kind = rar_rs::RedirectType::try_from(redir_type).map_err(to_napi_error)?;
        let name = e
          .name
          .clone()
          .ok_or_else(|| Error::new(Status::InvalidArg, "redirect entry missing `name`"))?;
        let target = e
          .target
          .clone()
          .ok_or_else(|| Error::new(Status::InvalidArg, "redirect entry missing `target`"))?;
        if name.is_empty() || target.is_empty() {
          return Err(Error::new(
            Status::InvalidArg,
            "redirect entry `name` and `target` must be non-empty",
          ));
        }
        planned.push(PlannedEntry::Redirect { name, kind, target });
      }
      other => {
        return Err(Error::new(
          Status::InvalidArg,
          format!("unknown entry kind: {other}"),
        ));
      }
    }
  }
  if planned.is_empty() {
    return Err(Error::new(Status::InvalidArg, "no entries to archive"));
  }
  Ok(planned)
}

fn basename(path: &Path) -> String {
  path
    .file_name()
    .map(|n| n.to_string_lossy().into_owned())
    .unwrap_or_default()
}

/// Build a cancellation flag from the JS `AbortSignal`: when the signal
/// fires, the flag is set and the rar-rs operation returns `Cancelled` at
/// its next per-member/per-chunk check point. Returns `None` when no
/// signal was passed (never cancelled). The signal itself is kept alive
/// by the task for the duration of the operation.
fn abort_signal_flag(signal: Option<&AbortSignal>) -> Option<Arc<AtomicBool>> {
  signal.map(|signal| {
    let flag = Arc::new(AtomicBool::new(false));
    let setter = flag.clone();
    signal.on_abort(move || setter.store(true, Ordering::Relaxed));
    flag
  })
}

/// Forward a progress tick to the JS callback, clamping `done` to `total`.
fn emit_progress(
  callback: &ThreadsafeFunction<ProgressData, ()>,
  done: u64,
  total: u64,
  mode: ThreadsafeFunctionCallMode,
) {
  let _ = callback.call(
    Ok(ProgressData {
      done: done.min(total) as f64,
      total: total as f64,
    }),
    mode,
  );
}

/// Build a `(done, total)` callback that forwards to the optional JS sink.
fn progress_callback(
  progress: Option<ThreadsafeFunction<ProgressData, ()>>,
) -> impl FnMut(u64, u64) + Send {
  progress_callback_arc(progress.map(Arc::new))
}

fn progress_callback_arc(
  progress: Option<Arc<ThreadsafeFunction<ProgressData, ()>>>,
) -> impl FnMut(u64, u64) + Send {
  move |done, total| {
    if let Some(tsfn) = progress.as_ref() {
      emit_progress(tsfn, done, total, ThreadsafeFunctionCallMode::NonBlocking);
    }
  }
}

/// Add the members through the typed writer and commit with `finish()`,
/// forwarding `(committed, total)` progress and delivering a terminal 100%
/// event only after the archive is fully closed (including recovery
/// records and volume finalization). Returns the committed volume paths
/// from the write report — no filesystem rediscovery needed.
fn add_entries_and_finish(
  mut writer: rar_rs::ArchiveWriter,
  batch: &[rar_rs::WriteEntry<'_>],
  redirects: &[PlannedRedirect],
  total_bytes: u64,
  terminal: Option<Arc<ThreadsafeFunction<ProgressData, ()>>>,
) -> Result<rar_rs::WriteReport> {
  writer.add_batch(batch).map_err(to_napi_error)?;
  // Redirect members are recorded after their data members (the reference
  // target name is what matters, not the archive order).
  for redirect in redirects {
    writer
      .add_redirect(rar_rs::RedirectMember::new(
        &redirect.name,
        redirect.kind,
        &redirect.target,
      ))
      .map_err(to_napi_error)?;
  }
  let report = writer.finish().map_err(to_napi_error)?;
  if let Some(tsfn) = terminal {
    // Terminal 100% event after the archive is fully closed (including
    // recovery records and volume finalization). Delivery is asynchronous,
    // so the JS side may still observe it a tick after the promise
    // resolves.
    emit_progress(
      &tsfn,
      total_bytes,
      total_bytes,
      ThreadsafeFunctionCallMode::Blocking,
    );
  }
  Ok(report)
}

fn volume_path_strings(report: rar_rs::WriteReport) -> Vec<String> {
  report
    .into_volume_paths()
    .into_iter()
    .map(|path| path.to_string_lossy().into_owned())
    .collect()
}

#[napi]
impl Task for CreateArchiveTask {
  type Output = CreateResult;
  type JsValue = CreateResult;

  fn compute(&mut self) -> Result<Self::Output> {
    run_guarded(|| {
      let prepared =
        PreparedEntries::from_entry_inputs(&self.opts.entries, self.opts.max_total_bytes()?)?;
      let total_bytes = prepared.total_bytes();
      let level = self.opts.level()?;
      let redirects = prepared.redirects();
      let batch = prepared.build_write_batch(level)?;
      let out = Path::new(&self.opts.out_path);
      if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)
          .map_err(|err| Error::new(Status::GenericFailure, format!("mkdir: {err}")))?;
      }

      // The typed writer stages everything and commits only in `finish()`:
      // a failed or cancelled add aborts the transaction and leaves nothing
      // at the output path.
      let mut writer_opts = self.opts.to_writer_options(self.password.as_ref())?;
      if let Some(flag) = self.cancel.take() {
        writer_opts = writer_opts.with_cancel(flag);
      }
      let terminal = self.progress.take().map(Arc::new);
      if let Some(tsfn) = terminal.as_ref() {
        writer_opts = writer_opts.with_progress(progress_callback_arc(Some(tsfn.clone())));
      }
      let writer = rar_rs::ArchiveWriter::create_with(out, writer_opts).map_err(to_napi_error)?;

      let report = add_entries_and_finish(writer, &batch, &redirects, total_bytes, terminal)?;

      Ok(CreateResult {
        files: volume_path_strings(report),
      })
    })
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output)
  }
}

/// Repair a damaged archive using its inline recovery record.
///
/// Reads `input_path`, rebuilds any damaged data shards from the `{RB}`
/// parity shards and writes the repaired archive to `output_path`.
/// Streaming: memory stays bounded (only the recovery data + damaged
/// shards are held), so archives far larger than RAM can be repaired.
/// Returns `false` when the archive was already intact (no output file
/// is written in that case, like `rar r`'s "All OK").
#[napi(ts_return_type = "Promise<boolean>")]
pub fn repair_archive(
  input_path: String,
  output_path: String,
  on_progress: Option<ThreadsafeFunction<ProgressData, ()>>,
  signal: Option<AbortSignal>,
) -> AsyncTask<RepairArchiveTask> {
  AsyncTask::with_optional_signal(
    RepairArchiveTask {
      input_path,
      output_path,
      progress: on_progress,
      cancel: abort_signal_flag(signal.as_ref()),
    },
    signal,
  )
}

pub struct RepairArchiveTask {
  input_path: String,
  output_path: String,
  progress: Option<ThreadsafeFunction<ProgressData, ()>>,
  cancel: Option<Arc<AtomicBool>>,
}

#[napi]
impl Task for RepairArchiveTask {
  type Output = bool;
  type JsValue = bool;

  fn compute(&mut self) -> Result<Self::Output> {
    run_guarded(|| {
      let mut options =
        rar_rs::RecoveryOptions::new().with_progress(progress_callback(self.progress.take()));
      if let Some(cancel) = self.cancel.take() {
        options = options.with_cancel(cancel);
      }
      let report = rar_rs::repair_archive_with(
        Path::new(&self.input_path),
        Path::new(&self.output_path),
        options,
      )
      .map_err(to_napi_error)?;
      Ok(report.is_repaired())
    })
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output)
  }
}

/// Rebuild missing volumes of a multi-volume set from its `.rev` recovery
/// volumes (like WinRAR `rc`).
///
/// `first_volume` is the path of `name.part1.rar`; every missing volume is
/// reconstructed from the `.rev` parity volumes into the same directory.
/// Returns the paths of all volumes produced.
#[napi(ts_return_type = "Promise<Array<string>>")]
pub fn rebuild_missing_volumes(
  first_volume: String,
  on_progress: Option<ThreadsafeFunction<ProgressData, ()>>,
  signal: Option<AbortSignal>,
) -> AsyncTask<RebuildVolumesTask> {
  AsyncTask::with_optional_signal(
    RebuildVolumesTask {
      first_volume,
      progress: on_progress,
      cancel: abort_signal_flag(signal.as_ref()),
    },
    signal,
  )
}

pub struct RebuildVolumesTask {
  first_volume: String,
  progress: Option<ThreadsafeFunction<ProgressData, ()>>,
  cancel: Option<Arc<AtomicBool>>,
}

#[napi]
impl Task for RebuildVolumesTask {
  type Output = Vec<String>;
  type JsValue = Vec<String>;

  fn compute(&mut self) -> Result<Self::Output> {
    run_guarded(|| {
      let mut options =
        rar_rs::RecoveryOptions::new().with_progress(progress_callback(self.progress.take()));
      if let Some(cancel) = self.cancel.take() {
        options = options.with_cancel(cancel);
      }
      let paths = rar_rs::rebuild_missing_volumes_with(Path::new(&self.first_volume), options)
        .map_err(to_napi_error)?;
      Ok(
        paths
          .into_iter()
          .map(|p| p.to_string_lossy().into_owned())
          .collect(),
      )
    })
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output)
  }
}

pub struct AppendArchiveTask {
  opts: AppendArchiveOptions,
  /// Taken out of `opts` at construction, like [`CreateArchiveTask::password`].
  password: Option<rar_rs::Password>,
  progress: Option<ThreadsafeFunction<ProgressData, ()>>,
  cancel: Option<Arc<AtomicBool>>,
}

#[napi]
impl Task for AppendArchiveTask {
  type Output = CreateResult;
  type JsValue = CreateResult;

  fn compute(&mut self) -> Result<Self::Output> {
    run_guarded(|| {
      let prepared = PreparedEntries::from_entry_inputs(&self.opts.entries, None)?;
      let total_bytes = prepared.total_bytes();
      let level = self.opts.level()?;
      let redirects = prepared.redirects();
      let batch = prepared.build_write_batch(level)?;
      let mut append_opts = rar_rs::AppendOptions::new();
      if let Some(pw) = self.password.as_deref().filter(|pw| !pw.is_empty()) {
        append_opts = append_opts.password(pw);
      }
      if let Some(spec) = self.opts.dict_size.as_deref() {
        append_opts = append_opts.dictionary_size(dictionary_from_parsed(parse_dict_size(spec)?)?);
      }
      if let Some(threads) = self.opts.thread_count {
        let threads = checked_optional_js_usize(Some(threads), "threadCount")?
          .expect("a present value stays present");
        append_opts = append_opts.thread_count(rar_rs::ThreadCount::from(threads));
      }
      if let Some(flag) = self.cancel.take() {
        append_opts = append_opts.with_cancel(flag);
      }
      let terminal = self.progress.take().map(Arc::new);
      if let Some(tsfn) = terminal.as_ref() {
        append_opts = append_opts.with_progress(progress_callback_arc(Some(tsfn.clone())));
      }
      let writer = rar_rs::ArchiveWriter::append_with(&self.opts.archive_path, append_opts)
        .map_err(to_napi_error)?;

      let report = add_entries_and_finish(writer, &batch, &redirects, total_bytes, terminal)?;

      Ok(CreateResult {
        files: volume_path_strings(report),
      })
    })
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output)
  }
}

/// Append entries to an existing archive without rebuilding it.
///
/// Existing members are preserved verbatim (never recompressed); only the
/// trailing quick-open/recovery/end blocks are truncated and rewritten.
/// Recovery records are regenerated over the whole archive. Multi-volume
/// archives are not supported (matching the official `rar` CLI).
#[napi]
pub fn append_entries(
  opts: AppendArchiveOptions,
  on_progress: Option<ThreadsafeFunction<ProgressData, ()>>,
  signal: Option<AbortSignal>,
) -> AsyncTask<AppendArchiveTask> {
  let mut opts = opts;
  let password = opts.password.take().map(rar_rs::Password::from);
  AsyncTask::with_optional_signal(
    AppendArchiveTask {
      opts,
      password,
      progress: on_progress,
      cancel: abort_signal_flag(signal.as_ref()),
    },
    signal,
  )
}

/// Delete members from an archive without rebuilding it.
///
/// Non-solid archives are rewritten surgically: kept members are copied
/// verbatim, never recompressed (like the official `rar d`). Solid chains
/// that lose a member are recompressed from the chain start only. For
/// multi-volume archives, kept payloads are re-split at the volume size
/// limit and `.rev` recovery volumes are regenerated.
///
/// Fails when any requested name is not present, or when the archive is
/// locked. Returns the number of deleted members.
#[napi(ts_return_type = "Promise<number>")]
pub fn delete_entries(
  archive_path: String,
  names: Vec<String>,
  password: Option<String>,
  on_progress: Option<ThreadsafeFunction<ProgressData, ()>>,
  signal: Option<AbortSignal>,
) -> AsyncTask<DeleteEntriesTask> {
  AsyncTask::with_optional_signal(
    DeleteEntriesTask {
      archive_path,
      names,
      password: password.map(rar_rs::Password::from),
      progress: on_progress,
      cancel: abort_signal_flag(signal.as_ref()),
    },
    signal,
  )
}

pub struct DeleteEntriesTask {
  archive_path: String,
  names: Vec<String>,
  password: Option<rar_rs::Password>,
  progress: Option<ThreadsafeFunction<ProgressData, ()>>,
  cancel: Option<Arc<AtomicBool>>,
}

#[napi]
impl Task for DeleteEntriesTask {
  type Output = u32;
  type JsValue = u32;

  fn compute(&mut self) -> Result<Self::Output> {
    run_guarded(|| {
      let mut editor = open_editor_with_cancel(
        &self.archive_path,
        self.password.as_deref(),
        self.cancel.take(),
      )?;
      // Preserve the legacy name semantics: every name deletes the first
      // matching member not already selected, so repeated names delete
      // successive duplicates, and a missing name fails the whole plan
      // before any rewrite starts.
      let mut ids: Vec<rar_rs::EntryId> = Vec::with_capacity(self.names.len());
      for name in &self.names {
        let id = editor
          .entries_named(name)
          .map(|entry| entry.id())
          .find(|id| !ids.contains(id))
          .ok_or_else(|| to_napi_error(rar_rs::RarError::member_not_found(name.clone())))?;
        ids.push(id);
      }
      let mut plan = rar_rs::EditPlan::new();
      for id in ids {
        plan = plan.delete(id);
      }
      let progress = self.progress.take();
      let options = rar_rs::EditOptions::new().with_progress(progress_callback(progress));
      let report = editor.apply_with(plan, options).map_err(to_napi_error)?;
      count_to_u32(report.deleted(), "deleted")
    })
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output)
  }
}

/// Test the integrity of every member (like `rar t`); returns the
/// `(checked, failed)` counts. A damaged member is reported, never
/// thrown.
#[napi(ts_return_type = "Promise<Array<number>>")]
pub fn test_archive(archive_path: String, password: Option<String>) -> AsyncTask<TestArchiveTask> {
  AsyncTask::new(TestArchiveTask {
    archive_path,
    password: password.map(rar_rs::Password::from),
  })
}

pub struct TestArchiveTask {
  archive_path: String,
  password: Option<rar_rs::Password>,
}

#[napi]
impl Task for TestArchiveTask {
  type Output = Vec<u32>;
  type JsValue = Vec<u32>;

  fn compute(&mut self) -> Result<Self::Output> {
    run_guarded(|| {
      let mut archive = open_reader(
        &self.archive_path,
        self.password.as_deref(),
        rar_rs::OpenOptions::new(),
      )?;
      let report = archive.verify().map_err(to_napi_error)?;
      Ok(vec![
        count_to_u32(report.checked(), "checked")?,
        count_to_u32(report.failed(), "failed")?,
      ])
    })
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output)
  }
}

/// List the member names of an archive without blocking the JS thread.
#[napi(ts_return_type = "Promise<Array<string>>")]
pub fn list_entries(archive_path: String, password: Option<String>) -> AsyncTask<ListEntriesTask> {
  AsyncTask::new(ListEntriesTask {
    archive_path,
    password: password.map(rar_rs::Password::from),
  })
}

pub struct ListEntriesTask {
  archive_path: String,
  password: Option<rar_rs::Password>,
}

#[napi]
impl Task for ListEntriesTask {
  type Output = Vec<String>;
  type JsValue = Vec<String>;

  fn compute(&mut self) -> Result<Self::Output> {
    run_guarded(|| {
      let archive = open_reader(
        &self.archive_path,
        self.password.as_deref(),
        rar_rs::OpenOptions::new(),
      )?;
      Ok(
        archive
          .entries()
          .map(|entry| entry.name().to_string())
          .collect(),
      )
    })
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output)
  }
}

/// Create an archive from the given entries.
#[napi]
pub fn create_archive(
  opts: CreateArchiveOptions,
  on_progress: Option<ThreadsafeFunction<ProgressData, ()>>,
  signal: Option<AbortSignal>,
) -> AsyncTask<CreateArchiveTask> {
  let mut opts = opts;
  let password = opts.password.take().map(rar_rs::Password::from);
  AsyncTask::with_optional_signal(
    CreateArchiveTask {
      opts,
      password,
      progress: on_progress,
      cancel: abort_signal_flag(signal.as_ref()),
    },
    signal,
  )
}

/// List archive members with sizes and methods without blocking the JS thread.
#[napi(ts_return_type = "Promise<Array<EntryInfo>>")]
pub fn list_entries_detailed(
  archive_path: String,
  password: Option<String>,
) -> AsyncTask<ListEntriesDetailedTask> {
  AsyncTask::new(ListEntriesDetailedTask {
    archive_path,
    password: password.map(rar_rs::Password::from),
    quick: false,
  })
}

/// List the members of an archive through its quick-open record — the fast
/// path for archives created with `quickOpen`. Archives without a usable
/// record transparently fall back to a full scan on a worker thread.
#[napi(ts_return_type = "Promise<Array<EntryInfo>>")]
pub fn list_entries_quick(
  archive_path: String,
  password: Option<String>,
) -> AsyncTask<ListEntriesDetailedTask> {
  AsyncTask::new(ListEntriesDetailedTask {
    archive_path,
    password: password.map(rar_rs::Password::from),
    quick: true,
  })
}

pub struct ListEntriesDetailedTask {
  archive_path: String,
  password: Option<rar_rs::Password>,
  quick: bool,
}

#[napi]
impl Task for ListEntriesDetailedTask {
  type Output = Vec<EntryInfo>;
  type JsValue = Vec<EntryInfo>;

  fn compute(&mut self) -> Result<Self::Output> {
    run_guarded(|| {
      let options = rar_rs::OpenOptions::new().scan_strategy(if self.quick {
        rar_rs::ScanStrategy::PreferQuickOpen
      } else {
        rar_rs::ScanStrategy::Full
      });
      let archive = open_reader(&self.archive_path, self.password.as_deref(), options)?;
      Ok(entry_infos(&archive))
    })
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output)
  }
}

fn entry_infos(archive: &rar_rs::ArchiveReader) -> Vec<EntryInfo> {
  archive
    .entries()
    .map(|e| {
      let ctime = e.raw_ctime();
      let atime = e.raw_atime();
      EntryInfo {
        name: e.name().to_string(),
        size: e.unpacked_size() as f64,
        packed_size: e.packed_size() as f64,
        method: e.method(),
        is_dir: e.is_dir(),
        mtime: e.raw_mtime() as f64,
        mtime_ns: e.raw_mtime_ns(),
        crc32: e.crc32(),
        ctime: ctime.map(|(secs, _)| secs as f64),
        ctime_ns: ctime.map(|(_, ns)| ns),
        atime: atime.map(|(secs, _)| secs as f64),
        atime_ns: atime.map(|(_, ns)| ns),
        host_os: e.host_os() as f64,
        attributes: e.attributes() as f64,
        comp_version: e.comp_version(),
        version: e.version().as_str().to_string(),
        dict_size_bytes: e.dict_size_bytes().map(|bytes| bytes as f64),
        comment: e.comment().map(|bytes| bytes.to_vec().into()),
        solid: e.comp_solid(),
      }
    })
    .collect()
}

/// Open an [`rar_rs::ArchiveEditor`] with the given password, mirroring the
/// other edit entry points (empty/absent password opens unencrypted).
fn open_editor(archive_path: &str, password: Option<&str>) -> Result<rar_rs::ArchiveEditor> {
  open_editor_with_cancel(archive_path, password, None)
}

fn open_editor_with_cancel(
  archive_path: &str,
  password: Option<&str>,
  cancel: Option<Arc<AtomicBool>>,
) -> Result<rar_rs::ArchiveEditor> {
  let mut options = rar_rs::OpenOptions::new();
  if let Some(pw) = password.filter(|pw| !pw.is_empty()) {
    options = options.password(pw);
  }
  if let Some(flag) = cancel {
    options = options.with_cancel(flag);
  }
  rar_rs::ArchiveEditor::open_with(archive_path, options).map_err(to_napi_error)
}

/// Rename members of an archive (like `rar rn`). Each `RenameEntry`
/// targets the first member whose stored name matches `from` (directory
/// names expand to their descendants, exactly like the CLI). Returns the
/// number of members renamed.
#[napi(ts_return_type = "Promise<number>")]
pub fn rename_entries(
  archive_path: String,
  renames: Vec<RenameEntry>,
  password: Option<String>,
  signal: Option<AbortSignal>,
) -> AsyncTask<RenameEntriesTask> {
  AsyncTask::with_optional_signal(
    RenameEntriesTask {
      archive_path,
      renames,
      password: password.map(rar_rs::Password::from),
      cancel: abort_signal_flag(signal.as_ref()),
    },
    signal,
  )
}

pub struct RenameEntriesTask {
  archive_path: String,
  renames: Vec<RenameEntry>,
  password: Option<rar_rs::Password>,
  cancel: Option<Arc<AtomicBool>>,
}

#[napi]
impl Task for RenameEntriesTask {
  type Output = u32;
  type JsValue = u32;

  fn compute(&mut self) -> Result<Self::Output> {
    run_guarded(|| {
      let mut editor = open_editor_with_cancel(
        &self.archive_path,
        self.password.as_deref(),
        self.cancel.take(),
      )?;
      // Mirror the CLI `rar rn` name resolution: the first member matching
      // each `from`, with repeated names skipping already-chosen matches.
      let mut chosen: Vec<rar_rs::EntryId> = Vec::with_capacity(self.renames.len());
      let mut ids: Vec<(rar_rs::EntryId, String)> = Vec::with_capacity(self.renames.len());
      for pair in &self.renames {
        let from_norm = pair.from.trim_end_matches('/');
        let id = editor
          .entries()
          .find(|entry| {
            entry.name().trim_end_matches('/') == from_norm && !chosen.contains(&entry.id())
          })
          .map(|entry| entry.id())
          .ok_or_else(|| to_napi_error(rar_rs::RarError::member_not_found(pair.from.clone())))?;
        chosen.push(id);
        ids.push((id, pair.to.clone()));
      }
      let renamed = count_to_u32(
        editor.rename_entries(&ids).map_err(to_napi_error)?,
        "renamed",
      )?;
      Ok(renamed)
    })
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output)
  }
}

/// Replace the archive comment (`None`/empty removes it, like `rar c`).
#[napi(ts_return_type = "Promise<void>")]
pub fn set_comment(
  archive_path: String,
  comment: Option<String>,
  password: Option<String>,
) -> AsyncTask<SetCommentTask> {
  AsyncTask::new(SetCommentTask {
    archive_path,
    comment,
    password: password.map(rar_rs::Password::from),
  })
}

pub struct SetCommentTask {
  archive_path: String,
  comment: Option<String>,
  password: Option<rar_rs::Password>,
}

#[napi]
impl Task for SetCommentTask {
  type Output = ();
  type JsValue = ();

  fn compute(&mut self) -> Result<Self::Output> {
    run_guarded(|| {
      let mut editor = open_editor(&self.archive_path, self.password.as_deref())?;
      let plan =
        rar_rs::EditPlan::new().set_comment(self.comment.clone().unwrap_or_default().into_bytes());
      editor.apply(plan).map_err(to_napi_error)?;
      Ok(())
    })
  }

  fn resolve(&mut self, _env: Env, _output: Self::Output) -> Result<Self::JsValue> {
    Ok(())
  }
}

/// Set or remove a member's file comment (RAR 1.5–4.x only; an empty
/// comment removes it). Mirrors the CLI `cf`.
#[napi(ts_return_type = "Promise<void>")]
pub fn set_member_comment(
  archive_path: String,
  member: String,
  comment: Option<String>,
  password: Option<String>,
) -> AsyncTask<SetMemberCommentTask> {
  AsyncTask::new(SetMemberCommentTask {
    archive_path,
    member,
    comment,
    password: password.map(rar_rs::Password::from),
  })
}

pub struct SetMemberCommentTask {
  archive_path: String,
  member: String,
  comment: Option<String>,
  password: Option<rar_rs::Password>,
}

#[napi]
impl Task for SetMemberCommentTask {
  type Output = ();
  type JsValue = ();

  fn compute(&mut self) -> Result<Self::Output> {
    run_guarded(|| {
      let mut editor = open_editor(&self.archive_path, self.password.as_deref())?;
      let id = editor.unique_entry(&self.member).map_err(to_napi_error)?;
      let plan = rar_rs::EditPlan::new()
        .set_member_comment(id, self.comment.clone().unwrap_or_default().into_bytes());
      editor.apply(plan).map_err(to_napi_error)?;
      Ok(())
    })
  }

  fn resolve(&mut self, _env: Env, _output: Self::Output) -> Result<Self::JsValue> {
    Ok(())
  }
}

/// Rebuild the inline recovery record at `percent` (0..=100, like
/// `rar rr`).
#[napi(ts_return_type = "Promise<void>")]
pub fn set_recovery(
  archive_path: String,
  percent: f64,
  password: Option<String>,
) -> AsyncTask<SetRecoveryTask> {
  AsyncTask::new(SetRecoveryTask {
    archive_path,
    percent,
    password: password.map(rar_rs::Password::from),
  })
}

pub struct SetRecoveryTask {
  archive_path: String,
  percent: f64,
  password: Option<rar_rs::Password>,
}

#[napi]
impl Task for SetRecoveryTask {
  type Output = ();
  type JsValue = ();

  fn compute(&mut self) -> Result<Self::Output> {
    run_guarded(|| {
      let percent = checked_js_integer(self.percent, "percent", 0, 100)? as u8;
      let mut editor = open_editor(&self.archive_path, self.password.as_deref())?;
      let plan = rar_rs::EditPlan::new().set_recovery(percent);
      editor.apply(plan).map_err(to_napi_error)?;
      Ok(())
    })
  }

  fn resolve(&mut self, _env: Env, _output: Self::Output) -> Result<Self::JsValue> {
    Ok(())
  }
}

/// Lock the archive read-only (like `rar k`). Irreversible.
#[napi(ts_return_type = "Promise<void>")]
pub fn lock_archive(archive_path: String, password: Option<String>) -> AsyncTask<LockArchiveTask> {
  AsyncTask::new(LockArchiveTask {
    archive_path,
    password: password.map(rar_rs::Password::from),
  })
}

pub struct LockArchiveTask {
  archive_path: String,
  password: Option<rar_rs::Password>,
}

#[napi]
impl Task for LockArchiveTask {
  type Output = ();
  type JsValue = ();

  fn compute(&mut self) -> Result<Self::Output> {
    run_guarded(|| {
      let mut editor = open_editor(&self.archive_path, self.password.as_deref())?;
      editor.lock().map_err(to_napi_error)?;
      Ok(())
    })
  }

  fn resolve(&mut self, _env: Env, _output: Self::Output) -> Result<Self::JsValue> {
    Ok(())
  }
}

pub struct ExtractArchiveTask {
  archive_path: String,
  opts: ExtractArchiveOptions,
  /// Taken out of `opts` at construction so the task holds the password in a
  /// self-wiping buffer, like [`CreateArchiveTask::password`].
  password: Option<rar_rs::Password>,
  cancel: Option<Arc<AtomicBool>>,
  progress: Option<ThreadsafeFunction<ProgressData, ()>>,
}

#[napi]
impl Task for ExtractArchiveTask {
  type Output = ExtractionResult;
  type JsValue = ExtractionResult;

  fn compute(&mut self) -> Result<Self::Output> {
    run_guarded(|| {
      let mut archive = open_reader(
        &self.archive_path,
        self.password.as_deref(),
        rar_rs::OpenOptions::new(),
      )?;
      let dest = Path::new(&self.opts.dest_path);
      fs::create_dir_all(dest)
        .map_err(|err| Error::new(Status::GenericFailure, format!("mkdir: {err}")))?;
      let mut extract_options = self.opts.to_extract_options()?;
      if let Some(cancel) = self.cancel.take() {
        extract_options = extract_options.with_cancel(cancel);
      }
      // The library's per-member events may not land on the final byte, so the
      // task also has to emit an exact terminal event. Remember the last
      // `(done, total)` the library reported and re-send it once the run is
      // over, so the stream ends at 100% instead of jumping backwards.
      let terminal_reading: Arc<std::sync::Mutex<(u64, u64)>> =
        Arc::new(std::sync::Mutex::new((0, 0)));
      let terminal = self.progress.take().map(Arc::new);
      if let Some(tsfn) = terminal.as_ref() {
        let cb_tsfn = tsfn.clone();
        let reading = terminal_reading.clone();
        // The library reports `(bytes written, catalog unpacked total)` for
        // the whole run, so this side only forwards the pair.
        extract_options = extract_options.with_progress(move |done: u64, total: u64| {
          if let Ok(mut last) = reading.lock() {
            *last = (done, total);
          }
          emit_progress(
            &cb_tsfn,
            done,
            total,
            ThreadsafeFunctionCallMode::NonBlocking,
          );
        });
      }
      let report = archive
        .extract_all_with(dest, extract_options)
        .map_err(to_napi_error)?;
      if let Some(tsfn) = terminal {
        let total = terminal_reading.lock().map(|last| last.1).unwrap_or(0);
        // Only when the library actually reported a total: emitting `1/1` for a
        // run that reported nothing would look like a byte count.
        if total > 0 {
          emit_progress(&tsfn, total, total, ThreadsafeFunctionCallMode::Blocking);
        }
      }
      Ok(ExtractionResult::from_report(report))
    })
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output)
  }
}

/// Extract an archive into a directory (streaming, so memory stays bounded).
/// Limits default to 4 GiB per member and 32 GiB per run; pass
/// `maxUnpackedBytes` / `maxTotalUnpackedBytes` as 0 to remove a cap for a
/// trusted archive.
///
/// Resolves with what the run did member by member. With `collectErrors` unset
/// a failing member rejects the whole call (WinRAR's behaviour); with it set
/// the call resolves and names each failure in `failures`.
#[napi]
pub fn extract_archive(
  archive_path: String,
  opts: ExtractArchiveOptions,
  on_progress: Option<ThreadsafeFunction<ProgressData, ()>>,
  signal: Option<AbortSignal>,
) -> AsyncTask<ExtractArchiveTask> {
  let mut opts = opts;
  let password = opts.password.take().map(rar_rs::Password::from);
  AsyncTask::with_optional_signal(
    ExtractArchiveTask {
      archive_path,
      opts,
      password,
      cancel: abort_signal_flag(signal.as_ref()),
      progress: on_progress,
    },
    signal,
  )
}

/// Extract one member into `dest_dir` by its archive name, streaming to
/// disk (bounded memory). Limits default to 4 GiB for the member and 32 GiB
/// for the run; pass `options.maxUnpackedBytes` / `options.maxTotalUnpackedBytes`
/// as 0 to remove a cap for a trusted archive. The name must identify the
/// member uniquely. Returns the resolved output path inside `dest_dir`.
#[napi(ts_return_type = "Promise<string>")]
pub fn extract_member(
  archive_path: String,
  name: String,
  dest_dir: String,
  password: Option<String>,
  signal: Option<AbortSignal>,
  options: Option<ExtractMemberOptions>,
) -> AsyncTask<ExtractMemberTask> {
  AsyncTask::with_optional_signal(
    ExtractMemberTask {
      archive_path,
      name,
      dest_dir,
      password: password.map(rar_rs::Password::from),
      options,
      cancel: abort_signal_flag(signal.as_ref()),
    },
    signal,
  )
}

pub struct ExtractMemberTask {
  archive_path: String,
  name: String,
  dest_dir: String,
  password: Option<rar_rs::Password>,
  options: Option<ExtractMemberOptions>,
  cancel: Option<Arc<AtomicBool>>,
}

#[napi]
impl Task for ExtractMemberTask {
  type Output = String;
  type JsValue = String;

  fn compute(&mut self) -> Result<Self::Output> {
    run_guarded(|| {
      let mut archive = open_reader(
        &self.archive_path,
        self.password.as_deref(),
        rar_rs::OpenOptions::new(),
      )?;
      let id = archive.unique_entry(&self.name).map_err(to_napi_error)?;
      let dest = Path::new(&self.dest_dir);
      if !dest.is_dir() {
        fs::create_dir_all(dest)
          .map_err(|err| Error::new(Status::GenericFailure, format!("mkdir: {err}")))?;
      }
      // Streaming extract with the library's safe defaults (4 GiB per
      // member, 32 GiB per run, 4 GiB dictionary). Callers can raise or
      // remove the size caps through `options` for trusted archives.
      let mut extract_opts = match &self.options {
        Some(options) => options.to_extract_options()?,
        None => rar_rs::ExtractOptions::new(),
      };
      if let Some(cancel) = self.cancel.take() {
        extract_opts = extract_opts.with_cancel(cancel);
      }
      let path = archive
        .extract_entry_with(id, dest, extract_opts)
        .map_err(to_napi_error)?;
      Ok(path.to_string_lossy().into_owned())
    })
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output)
  }
}

/// Read one member's uncompressed content into memory (like previewing a
/// file inside the archive). Bounded by the library's default 4 GiB
/// per-member read limit; use `extractArchive` for arbitrarily large
/// members.
#[napi(ts_return_type = "Promise<Buffer>")]
pub fn read_member(
  archive_path: String,
  name: String,
  password: Option<String>,
) -> AsyncTask<ReadMemberTask> {
  AsyncTask::new(ReadMemberTask {
    archive_path,
    name,
    password: password.map(rar_rs::Password::from),
  })
}

pub struct ReadMemberTask {
  archive_path: String,
  name: String,
  password: Option<rar_rs::Password>,
}

#[napi]
impl Task for ReadMemberTask {
  type Output = Vec<u8>;
  type JsValue = Buffer;

  fn compute(&mut self) -> Result<Self::Output> {
    run_guarded(|| {
      let mut archive = open_reader(
        &self.archive_path,
        self.password.as_deref(),
        rar_rs::OpenOptions::new(),
      )?;
      let id = archive.unique_entry(&self.name).map_err(to_napi_error)?;
      archive.read_entry(id).map_err(to_napi_error)
    })
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
    Ok(output.into())
  }
}

#[cfg(test)]
mod tests {
  use super::TestArchiveTask;
  use crate::guard::test_lock;
  use napi::bindgen_prelude::Task;

  #[test]
  fn every_task_compute_body_runs_guarded() {
    let source = include_str!("tasks.rs");
    let computes = source
      .matches("fn compute(&mut self) -> Result<Self::Output>")
      .count();
    let guarded = source.matches("run_guarded(|| {").count();
    assert!(computes > 0);
    assert_eq!(
      computes, guarded,
      "every Task::compute body must run through run_guarded"
    );
  }

  #[test]
  fn task_compute_maps_an_injected_panic_to_a_binding_error() {
    let _lock = test_lock();
    // SAFETY: the test-only lock serializes every test that runs a guarded
    // entry point, and the variable is removed before the lock is released.
    unsafe { std::env::set_var("RAR_RS_NAPI_TEST_PANIC", "seam panic") };
    let mut task = TestArchiveTask {
      archive_path: "does-not-exist.rar".into(),
      password: None,
    };
    let result = task.compute();
    unsafe { std::env::remove_var("RAR_RS_NAPI_TEST_PANIC") };

    let error = result.expect_err("injected panic must become a binding error");
    assert_eq!(error.status, napi::Status::GenericFailure);
    assert!(error.reason.contains("internal panic"), "{}", error.reason);
    assert!(error.reason.contains("seam panic"), "{}", error.reason);
  }
}
