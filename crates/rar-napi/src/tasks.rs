//! Async task factories and shared helpers for the napi worker threads.

mod edit;
mod extract;
mod read;
mod recovery;
mod write;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use napi::bindgen_prelude::{AbortSignal, Error, Result, Status};
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};

use crate::ProgressData;
use crate::error::to_napi_error;

pub use edit::{
  delete_entries, lock_archive, rename_entries, set_comment, set_member_comment, set_recovery,
};
pub use extract::{extract_archive, extract_member};
pub use read::{
  list_entries, list_entries_detailed, list_entries_quick, read_member, test_archive,
  verify_archive,
};
pub use recovery::{rebuild_missing_volumes, repair_archive};
pub use write::{append_entries, create_archive};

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

#[cfg(test)]
mod tests {
  #[test]
  fn every_task_compute_body_runs_guarded() {
    for (module, source) in [
      ("edit", include_str!("tasks/edit.rs")),
      ("extract", include_str!("tasks/extract.rs")),
      ("read", include_str!("tasks/read.rs")),
      ("recovery", include_str!("tasks/recovery.rs")),
      ("write", include_str!("tasks/write.rs")),
    ] {
      let mut bodies = source
        .split("fn compute(&mut self) -> Result<Self::Output> {")
        .skip(1)
        .peekable();
      assert!(
        bodies.peek().is_some(),
        "no Task::compute found in {module}"
      );
      for body in bodies {
        assert!(
          body.trim_start().starts_with("run_guarded(|| {"),
          "every Task::compute in {module} must run through run_guarded"
        );
      }
    }
  }
}
