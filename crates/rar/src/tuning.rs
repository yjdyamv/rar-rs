//! Frozen snapshot of the process environment for tuning knobs.
//!
//! The encoder and format layers expose a number of `RAR_RS_*` switches used
//! for benchmarking, bisecting and experiments. Reading `std::env` at each
//! call site means the same archive can compress to different bytes depending
//! on when (or whether) the embedder exported a variable, and a value read on
//! a hot path can change halfway through an archive. This module reads the
//! whole environment once, on the first knob lookup, and answers every later
//! lookup from that snapshot.
//!
//! Contract:
//!
//! - Knobs are read once per process; set them before the first archive
//!   operation (in practice: before starting the process, or immediately in
//!   `main` before any call into this crate).
//! - Each call site still owns the parsing rules for its value and falls back
//!   to its built-in default when the value is absent or unparsable, exactly
//!   as when it read `std::env` directly.
//! - Presence checks keep their `std::env` meaning: an exported variable with
//!   an empty value counts as set.
//!
//! Callers inside the crate use [`var`] and [`var_os`]; nothing here is
//! public API.

use std::collections::HashMap;
use std::env::VarError;
use std::ffi::{OsStr, OsString};
use std::sync::OnceLock;

static SNAPSHOT: OnceLock<HashMap<OsString, OsString>> = OnceLock::new();

fn snapshot() -> &'static HashMap<OsString, OsString> {
    SNAPSHOT.get_or_init(|| std::env::vars_os().collect())
}

/// [`std::env::var`] against the frozen snapshot.
pub(crate) fn var(name: &str) -> Result<String, VarError> {
    match var_os(name) {
        Some(value) => value.into_string().map_err(VarError::NotUnicode),
        None => Err(VarError::NotPresent),
    }
}

/// [`std::env::var_os`] against the frozen snapshot.
pub(crate) fn var_os(name: &str) -> Option<OsString> {
    snapshot().get(OsStr::new(name)).cloned()
}
