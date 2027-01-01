//! Node tasks for listing entries, verifying payloads and reading members into buffers.

use napi::bindgen_prelude::{AsyncTask, Buffer, Env, Result, Task};
use napi_derive::napi;

use super::{count_to_u32, open_reader};
use crate::error::to_napi_error;
use crate::guard::run_guarded;
use crate::{EntryInfo, VerificationFailure, VerificationReport};

fn verify_members(
  archive_path: &str,
  password: Option<&str>,
) -> Result<(rar_rs::ArchiveReader, rar_rs::VerificationReport)> {
  let mut archive = open_reader(archive_path, password, rar_rs::OpenOptions::new())?;
  let report = archive.verify().map_err(to_napi_error)?;
  Ok((archive, report))
}

/// Verify non-directory members and return only `[checked, failed]` counts.
/// `checked` includes failures. The counts do not identify failed members.
/// Archive-level errors reject the call.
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
      let (_, report) = verify_members(&self.archive_path, self.password.as_deref())?;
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

/// Verify non-directory members and identify failures in archive order.
/// Archive-level errors reject the call.
#[napi(ts_return_type = "Promise<VerificationReport>")]
pub fn verify_archive(
  archive_path: String,
  password: Option<String>,
) -> AsyncTask<VerifyArchiveTask> {
  AsyncTask::new(VerifyArchiveTask {
    archive_path,
    password: password.map(rar_rs::Password::from),
  })
}

pub struct VerifyArchiveTask {
  archive_path: String,
  password: Option<rar_rs::Password>,
}

#[napi]
impl Task for VerifyArchiveTask {
  type Output = VerificationReport;
  type JsValue = VerificationReport;

  fn compute(&mut self) -> Result<Self::Output> {
    run_guarded(|| {
      let (archive, report) = verify_members(&self.archive_path, self.password.as_deref())?;
      // Failures are in catalog order. Walk it once, matching opaque IDs
      // rather than names so duplicate members retain their own positions.
      let mut entries = archive.entries().enumerate();
      let mut failures = Vec::with_capacity(report.failed());
      for failure in report.failures() {
        let (index, entry) = entries
          .find(|(_, entry)| entry.id() == failure.entry_id())
          .ok_or_else(|| to_napi_error(rar_rs::RarError::StaleEntryId))?;
        failures.push(VerificationFailure {
          index: index as f64,
          name: entry.name().to_string(),
          code: failure.error().code().as_str().to_string(),
        });
      }
      Ok(VerificationReport {
        checked: count_to_u32(report.checked(), "checked")?,
        passed: count_to_u32(report.passed(), "passed")?,
        failed: count_to_u32(report.failed(), "failed")?,
        failures,
      })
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
