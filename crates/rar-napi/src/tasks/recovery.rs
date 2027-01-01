//! Node tasks for archive repair and reconstruction of missing data volumes.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use napi::bindgen_prelude::{AbortSignal, AsyncTask, Env, Result, Task};
use napi::threadsafe_function::ThreadsafeFunction;
use napi_derive::napi;

use super::{abort_signal_flag, progress_callback};
use crate::ProgressData;
use crate::error::to_napi_error;
use crate::guard::run_guarded;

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
