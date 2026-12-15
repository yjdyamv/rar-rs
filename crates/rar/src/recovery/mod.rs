//! Recovery-record and recovery-volume support.
//!
//! RAR5 uses the 16-bit inline `RR` records (`rar50`) and the REV5 `.rev`
//! container (`rev50`); the legacy RAR 1.5–4.x family uses NEWSUB `RR`
//! records (`legacy`) and the GF(2^8) parity `.rev` files (`rev3`).

// Same rule as `format`: the tree is `pub(crate)` (ADR 0007 retired the
// `raw` feature); a few wire-level helpers have no in-tree caller.

pub mod inline;
mod legacy;
pub use legacy::DamagedSector;
#[cfg(test)]
pub(crate) use legacy::{repair_legacy_archive_path, repair_legacy_archive_path_with_password};

/// Legacy recovery-record helpers (crate-internal): the RAR4 creation
/// path (`archive/create.rs`) builds NEWSUB blocks through here, and the
/// RAR4 edit path (`archive/rar4_edit/`) scans for an existing record
/// to strip and rebuild.
pub(crate) mod legacy_rr {
    pub(crate) use super::legacy::{
        build_legacy_recovery_block, build_legacy_recovery_block_with_time, recovery_sector_count,
        scan_protect_file,
    };
    // The slice scanners have no production caller left (the edit path always
    // goes through the password-aware file variant); the RAR4 edit tests
    // still use them to assert a record is present.
    #[cfg(test)]
    pub(crate) use super::legacy::{
        build_legacy_protect_head_block, scan_protect, scan_protect_with_password,
    };
}
pub(crate) mod parity;
pub mod rar50;
pub(crate) mod rev3;
pub mod rev50;

use std::io::Read;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use crate::detect::{ArchiveFamily, SFX_SCAN_LIMIT, find_archive_start};
use crate::error::{RarError, RarResult};
use crate::options::{CancelToken, Password, ProgressHooks};

impl From<rar50::Error> for RarError {
    fn from(e: rar50::Error) -> Self {
        match e {
            rar50::Error::Cancelled => RarError::Cancelled,
            rar50::Error::NoRecoveryRecord => RarError::no_recovery_record(e.to_string()),
            other => RarError::Format(other.to_string()),
        }
    }
}

/// Options for recovery, repair and rebuild operations.
///
/// The builder is cloneable; cloning copies callback handles rather than the
/// closures. An empty [`password`](Self::password) is normalized to no
/// password. `password` applies to `repair_archive` and `reconstruct_archive`
/// (including header-encrypted archives); `rebuild_missing_volumes_with`
/// rejects a password with [`RarError::InvalidOption`] because `.rev`
/// recovery volumes are not decrypted from a password.
#[derive(Clone, Default)]
pub struct RecoveryOptions {
    pub(crate) password: Option<Password>,
    pub(crate) hooks: ProgressHooks,
}

impl RecoveryOptions {
    /// Create recovery options with no password, cancellation or progress.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the password used to read encrypted archive headers. An empty
    /// password clears the password (same as no password).
    #[must_use]
    pub fn password(mut self, password: impl Into<Password>) -> Self {
        let password = password.into();
        self.password = (!password.is_empty()).then_some(password);
        self
    }

    /// Remove a previously configured password.
    #[must_use]
    pub fn without_password(mut self) -> Self {
        self.password = None;
        self
    }

    /// Cancel the operation when `cancel` is signalled.
    #[must_use]
    pub fn with_cancel(mut self, cancel: impl Into<CancelToken>) -> Self {
        self.hooks.with_cancel_token(cancel);
        self
    }

    /// Install a progress callback: `(done, total)`, non-decreasing and
    /// reaching `total` on success where the operation reports a total.
    #[must_use]
    pub fn with_progress(mut self, progress: impl FnMut(u64, u64) + Send + 'static) -> Self {
        self.hooks.with_progress_closure(progress);
        self
    }

    pub(crate) fn password_str(&self) -> Option<&str> {
        self.password.as_deref()
    }

    pub(crate) fn cancel_token(&self) -> Option<CancelToken> {
        self.hooks.cancel.clone()
    }

    pub(crate) fn cancel_flag(&self) -> Option<&AtomicBool> {
        self.hooks.cancel.as_ref().map(CancelToken::as_atomic)
    }

    pub(crate) fn progress_callback(&self) -> impl FnMut(u64, u64) {
        let sink = self.hooks.on_progress.clone();
        move |done, total| {
            let Some(sink) = &sink else {
                return;
            };
            let mut guard = sink.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(callback) = guard.as_mut() {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    callback(done, total);
                }));
            }
        }
    }
}

impl std::fmt::Debug for RecoveryOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryOptions")
            .field("password", &self.password)
            .field("cancel", &self.hooks.cancel.is_some())
            .field("progress", &self.hooks.on_progress.is_some())
            .finish()
    }
}

impl RecoveryOptions {
    /// Whether `other` carries the same recovery policy as `self`.
    pub fn same_policy_as(&self, other: &Self) -> bool {
        self == other
    }
}

impl PartialEq for RecoveryOptions {
    fn eq(&self, other: &Self) -> bool {
        self.password == other.password
    }
}

impl Eq for RecoveryOptions {}

/// What a repair run found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RepairOutcome {
    /// Nothing needed repairing: the archive data and any recovery record are
    /// intact.
    Intact,
    /// Damage was found and the repaired archive was written to `dst`.
    Repaired,
    /// The members are intact but the recovery record itself is damaged (a
    /// truncated archive usually takes the record's tail with it), so the
    /// archive kept its data and lost its protection. `rar r` reports this as
    /// a warning, not as a healthy archive.
    RecordDamaged,
    /// Damage was found where the recovery record cannot rebuild it; no
    /// repaired archive was written. `damaged_sectors` names the affected
    /// sectors when the container reports them.
    Unrecoverable,
}

/// Result of [`repair_archive`] / [`repair_archive_with`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RepairReport {
    /// Overall outcome of the repair.
    pub outcome: RepairOutcome,
    /// Damaged legacy 512-byte sectors in index order; empty for RAR5 and for
    /// an intact archive.
    pub damaged_sectors: Vec<DamagedSector>,
}

impl RepairReport {
    /// Whether the archive was already intact (nothing was rewritten).
    pub fn is_intact(&self) -> bool {
        self.outcome == RepairOutcome::Intact
    }

    /// Whether the repaired archive was written to the destination.
    pub fn is_repaired(&self) -> bool {
        self.outcome == RepairOutcome::Repaired
    }

    /// The damaged sectors parity could not rebuild.
    pub fn unrecovered(&self) -> Vec<DamagedSector> {
        self.damaged_sectors
            .iter()
            .copied()
            .filter(|sector| !sector.recovered)
            .collect()
    }
}

/// Repair an archive repaired *in memory* using its RAR5 inline recovery
/// record (like `rar r`). Returns the repaired bytes; an undamaged archive is
/// returned unchanged. Only RAR5 bytes are handled — use [`repair_archive`]
/// for a path so RAR4/RAR5 can be dispatched automatically.
pub fn repair_archive_bytes(input: &[u8]) -> RarResult<Vec<u8>> {
    rar50::repair_inline_recovery_archive(input).map_err(RarError::from)
}

/// Repair a damaged archive on disk (like `rar r`), automatically dispatching
/// legacy RAR 1.5–4.x and RAR5/RAR7 archives.
///
/// Reads `src` and writes the repaired archive to `dst` only when damage was
/// repaired (`dst` must not alias `src`). The returned [`RepairReport`] carries
/// the overall outcome and, for legacy archives, every damaged 512-byte
/// sector. An error with [`crate::ErrorCode::NoRecoveryRecord`] means the
/// archive has no usable recovery record; call [`crate::reconstruct_archive`]
/// to rebuild from readable members instead.
pub fn repair_archive(src: impl AsRef<Path>, dst: impl AsRef<Path>) -> RarResult<RepairReport> {
    repair_archive_with(src, dst, RecoveryOptions::new())
}

/// [`repair_archive`] with a password, cancellation and progress reporting.
pub fn repair_archive_with(
    src: impl AsRef<Path>,
    dst: impl AsRef<Path>,
    options: RecoveryOptions,
) -> RarResult<RepairReport> {
    let src = src.as_ref();
    let dst = dst.as_ref();
    let family = archive_family_of(src)?;
    let cancel = options.cancel_flag();
    let mut progress = options.progress_callback();
    match family {
        ArchiveFamily::Rar15To40 => {
            let legacy = legacy::repair_legacy_archive_path_with_control(
                src,
                dst,
                options.password_str(),
                cancel,
                Some(&mut progress),
            )?;
            let outcome = if legacy.sectors.is_empty() {
                RepairOutcome::Intact
            } else if legacy.repaired {
                RepairOutcome::Repaired
            } else {
                RepairOutcome::Unrecoverable
            };
            Ok(RepairReport {
                outcome,
                damaged_sectors: legacy.sectors,
            })
        }
        ArchiveFamily::Rar5Plus => {
            let mut input =
                std::fs::File::open(src).map_err(|e| RarError::io_context_with("open", src, e))?;
            let (mut staged, mut output) =
                crate::fs::atomic::StagedFile::create(dst).map_err(|e| {
                    if e.io_error().is_some() {
                        RarError::context(format!("create {}", dst.display()), e)
                    } else {
                        e
                    }
                })?;
            let (repaired, record_truncated) = rar50::repair_inline_recovery_archive_path(
                &mut input,
                &mut output,
                cancel,
                Some(&mut progress),
            )
            .map_err(RarError::from)?;
            if !repaired {
                return Ok(RepairReport {
                    outcome: if record_truncated {
                        RepairOutcome::RecordDamaged
                    } else {
                        RepairOutcome::Intact
                    },
                    damaged_sectors: Vec::new(),
                });
            }
            drop(output);
            staged.commit()?;
            Ok(RepairReport {
                outcome: RepairOutcome::Repaired,
                damaged_sectors: Vec::new(),
            })
        }
        ArchiveFamily::Rar13To14 => Err(RarError::unsupported(
            "repairing RAR 1.3/1.4 archives is not supported: the format has no recovery record",
        )),
    }
}

/// Rebuild missing volumes of a multi-volume set from its `.rev` recovery
/// volumes (like `rar rc`).
pub fn rebuild_missing_volumes(
    first_volume: impl AsRef<Path>,
) -> RarResult<Vec<std::path::PathBuf>> {
    rebuild_missing_volumes_with(first_volume, RecoveryOptions::new())
}

/// [`rebuild_missing_volumes`] with cancellation and progress reporting
/// (`rebuilt_bytes, total_bytes`, non-decreasing). A password in `options` is
/// rejected with [`RarError::InvalidOption`] rather than silently ignored.
pub fn rebuild_missing_volumes_with(
    first_volume: impl AsRef<Path>,
    options: RecoveryOptions,
) -> RarResult<Vec<std::path::PathBuf>> {
    if options.password.is_some() {
        return Err(RarError::invalid_option(
            "rebuild_missing_volumes_with does not accept a password: .rev recovery volumes are not encrypted with the archive password",
        ));
    }
    let cancel = options.cancel_flag();
    let mut progress = options.progress_callback();
    rev50::rebuild_missing_volumes_with(first_volume.as_ref(), cancel, Some(&mut progress))
}

/// Read just enough of `path` to identify its container family.
fn archive_family_of(path: &Path) -> RarResult<ArchiveFamily> {
    let mut file =
        std::fs::File::open(path).map_err(|e| RarError::io_context_with("open", path, e))?;
    let mut buf = vec![0u8; SFX_SCAN_LIMIT];
    let n = file
        .read(&mut buf)
        .map_err(|e| RarError::io_context_with("read", path, e))?;
    buf.truncate(n);
    find_archive_start(&buf, SFX_SCAN_LIMIT)
        .map(|start| start.family)
        .ok_or_else(|| RarError::format("not a RAR archive (signature not found)"))
}
