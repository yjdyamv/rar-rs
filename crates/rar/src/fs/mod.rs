//! Filesystem policy shared across archive roles: atomic staging and
//! replacement, volume naming/discovery helpers, and safe-path handling
//! for extraction. Format modules consume these policies instead of
//! defining their own.

pub(crate) mod atomic;
pub(crate) mod evidence;
pub(crate) mod safe_path;
#[cfg(unix)]
pub(crate) mod unix;
pub(crate) mod volume;
#[cfg(windows)]
pub(crate) mod windows;
