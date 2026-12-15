//! Test helpers for filtering the library's staging files out of scanned
//! directories.

/// Whether `path` is a library staging/journal file name.
pub use crate::fs::atomic::is_staging_name;
