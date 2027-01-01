//! Node tasks for creating archives and appending entries to existing archives.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use napi::bindgen_prelude::{AbortSignal, AsyncTask, Env, Error, Result, Status, Task};
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi_derive::napi;

use super::{abort_signal_flag, emit_progress, progress_callback_arc};
use crate::error::to_napi_error;
use crate::guard::run_guarded;
use crate::options::{
  checked_js_integer, checked_optional_js_usize, dictionary_from_parsed, parse_dict_size,
};
use crate::{AppendArchiveOptions, CreateArchiveOptions, CreateResult, EntryInput, ProgressData};

/// Maximum per-file size read into memory by the rar-rs library (4 GiB).
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Maximum total input size across all entries (32 GiB).
const MAX_TOTAL_BYTES: u64 = 32 * 1024 * 1024 * 1024;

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
