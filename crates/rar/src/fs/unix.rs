//! Unix-specific filesystem FFI: the effective-uid check used when restoring
//! stored set-ID bits during extraction.

/// Whether the extracting process runs with effective uid 0. This is the
/// same `geteuid() != 0` test UnRAR uses before it strips stored set-ID bits.
pub(crate) fn effective_uid_is_root() -> bool {
    // SAFETY: `geteuid` takes no arguments, has no side effects and cannot
    // fail; it only reads the process's effective uid.
    unsafe { libc::geteuid() == 0 }
}
