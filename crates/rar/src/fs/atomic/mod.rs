//! Atomic, durable file staging and replacement: temp siblings, the commit
//! journal and its recovery path, `fsync` ordering and platform-specific
//! `replace_file`.
//!
//! Role split:
//! - [`primitives`] — temp naming, `create_new` staging, the platform
//!   `replace_file` variants and the fsync ordering,
//! - [`staged`] — the [`StagedFile`]/[`StagedCopy`] single-file values,
//! - [`journal`] — the on-disk commit journal and its field escaping,
//! - [`lock`] — cross-process exclusion for a journal namespace,
//! - [`workspace`] — registered private directories,
//! - [`set`] — [`StagedSet`], commit phases and the recovery entry point,
//! - [`replay`] — interrupted-commit preflight and recovery actions.

#[cfg(test)]
mod crash_tests;
mod journal;
mod lock;
mod primitives;
mod replay;
mod set;
mod staged;
#[cfg(test)]
#[allow(unused_imports)] // the suite reaches into `primitives` for the constants
mod tests;
mod workspace;

pub(crate) use lock::ArchiveLock;
#[cfg(unix)]
pub(crate) use primitives::inherit_mode;
pub use primitives::is_staging_name;
pub(crate) use primitives::{
    VOLUME_TAIL, copy_prefix, create_staged_volume, create_temp, install_durable, parent_dir,
    read_write_create, replace_file, scratch_file, temp_name,
};
pub(crate) use set::{StagedSet, commit_files_locked, recover_interrupted_commit};
pub(crate) use set::{
    acquire_archive_lock, recover_and_lock, with_archive_lock as with_commit_lock,
};
pub use staged::StagedCopy;
pub(crate) use staged::StagedFile;
pub(crate) use workspace::PrivateDirectory;
pub use workspace::is_private_stage;

// Helpers the unit tests drive directly (same-file private before the split).
#[cfg(test)]
pub(crate) use journal::write_commit_journal;
#[cfg(test)]
use journal::{commit_done_path, journal_path, plain_journal_name};
// The name escaping is byte-level on Unix and field-level elsewhere, and each
// spelling has its own test: import each where its test compiles.
#[cfg(all(test, unix))]
use journal::unescape_journal_name;
#[cfg(all(test, not(unix)))]
use journal::{escape_journal_field, unescape_journal_field};
