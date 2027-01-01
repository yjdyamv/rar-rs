use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use napi::bindgen_prelude::{AbortSignal, AsyncTask, Env, Result, Task};
use napi::threadsafe_function::ThreadsafeFunction;
use napi_derive::napi;

use super::{abort_signal_flag, count_to_u32, progress_callback};
use crate::error::to_napi_error;
use crate::guard::run_guarded;
use crate::options::checked_js_integer;
use crate::{ProgressData, RenameEntry};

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
