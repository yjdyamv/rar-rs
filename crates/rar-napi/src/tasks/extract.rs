//! Node tasks for extracting a whole archive or a selected member to disk.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use napi::bindgen_prelude::{AbortSignal, AsyncTask, Env, Error, Result, Status, Task};
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi_derive::napi;

use super::{abort_signal_flag, emit_progress, open_reader};
use crate::error::to_napi_error;
use crate::guard::run_guarded;
use crate::{ExtractArchiveOptions, ExtractMemberOptions, ExtractionResult, ProgressData};

pub struct ExtractArchiveTask {
  archive_path: String,
  opts: ExtractArchiveOptions,
  /// Taken out of `opts` at construction so the task holds the password in a
  /// self-wiping buffer.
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
