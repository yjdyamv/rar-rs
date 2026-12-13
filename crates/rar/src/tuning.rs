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
//!   as when it read `std::env` directly. Boolean knobs do not each invent a
//!   reading: they share [`switch`], where an empty value means "as if unset",
//!   `0` means off and anything else means on.
//! - Presence checks keep their `std::env` meaning: an exported variable with
//!   an empty value counts as set.
//!
//! Callers inside the crate use [`var`] and [`var_os`]; nothing here is
//! public API.

use std::collections::HashMap;
use std::env::VarError;
use std::ffi::{OsStr, OsString};
use std::sync::OnceLock;

/// Every `RAR_RS_*` knob the library reads, sorted.
///
/// This is the inventory, not a parser: each call site still owns the value
/// rules and the default. The unit test below scans `crates/rar/src` and fails
/// when a literal is missing here or a listed name is no longer read, so the
/// list cannot drift silently.
pub(crate) const KNOBS: &[&str] = &[
    "RAR_RS_BLOCK",
    "RAR_RS_CAP",
    "RAR_RS_CHAIN",
    "RAR_RS_CHAIN_FIRST",
    "RAR_RS_CHAIN_SPAN",
    "RAR_RS_COMMIT",
    "RAR_RS_CUT",
    "RAR_RS_DP_SKIP",
    "RAR_RS_DUMP_SPECS",
    "RAR_RS_EMIT_BLOCK",
    "RAR_RS_FILTER_COMBINED",
    "RAR_RS_FILTER_HEUR",
    "RAR_RS_FILTER_SCAN",
    "RAR_RS_FILTER_STATS",
    "RAR_RS_FILTER_TRIAL",
    "RAR_RS_FORCE_SEED",
    "RAR_RS_FUSED_CHAIN",
    "RAR_RS_FUSED_CUT",
    "RAR_RS_GREEDY",
    "RAR_RS_HASH4",
    "RAR_RS_HASH4_TAPER",
    "RAR_RS_HEUR_DELTA_MARGIN",
    "RAR_RS_HEUR_MARGIN",
    "RAR_RS_HEUR_NO_DELTA",
    "RAR_RS_HEUR_SAMPLE",
    "RAR_RS_HEUR_X86",
    "RAR_RS_INTERLEAVE",
    "RAR_RS_LAZY",
    "RAR_RS_LAZY2",
    "RAR_RS_LAZY_NEAR",
    "RAR_RS_LENGATE",
    "RAR_RS_LEN_BONUS",
    "RAR_RS_MINMATCH",
    "RAR_RS_MTTIME",
    "RAR_RS_MT_DEPTH",
    "RAR_RS_MT_DP",
    "RAR_RS_MT_DP_BLOCK",
    "RAR_RS_MT_MAX_SLICE",
    "RAR_RS_MT_MIN",
    "RAR_RS_MT_MIN_LEN",
    "RAR_RS_MT_MIN_SLICE",
    "RAR_RS_MT_SPW",
    "RAR_RS_MT_TWO_PHASE",
    "RAR_RS_MT_WALK",
    "RAR_RS_NEAR",
    "RAR_RS_NOINDEX",
    "RAR_RS_NOREP",
    "RAR_RS_NOTABLES",
    "RAR_RS_NOTREE",
    "RAR_RS_PICKLONG",
    "RAR_RS_PREV4",
    "RAR_RS_PREV4_CMP_FILE",
    "RAR_RS_PRICE_COEF",
    "RAR_RS_PROFILE",
    "RAR_RS_PT",
    "RAR_RS_RI_BITS",
    "RAR_RS_SEQ_PRICE_TIER",
    "RAR_RS_SKIP_PCT",
    "RAR_RS_STALL",
    "RAR_RS_STALL_CUT",
    "RAR_RS_STOP",
    "RAR_RS_TRIAL_DELTA_CH",
    "RAR_RS_TRIAL_DUMP",
    "RAR_RS_TRIAL_METHOD",
    "RAR_RS_TRIAL_NO_PLAIN",
    "RAR_RS_TRIAL_SAMPLE",
    "RAR_RS_TRIAL_X86",
    "RAR_RS_VMFILTER",
    "RAR_RS_WALK_GATES",
    "RAR_RS_WALK_LAZY",
    "RAR_RS_WALK_NEAR",
    "RAR_RS_WALK_PEND",
    "RAR_RS_WALK_PRICED",
    "RAR_RS_WALK_REACH",
    "RAR_RS_WALK_SHORT",
];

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
    debug_assert!(KNOBS.contains(&name), "unlisted RAR_RS_* knob: {name}");
    snapshot().get(OsStr::new(name)).cloned()
}

/// Read one on/off knob through this module's single spelling of "off".
///
/// An unset knob and an empty value keep `default`; `0` turns the knob off;
/// any other value turns it on. Every boolean knob reads through here so a new
/// switch cannot invent a different meaning for "set to zero" — the call sites
/// used to disagree on whether an empty value meant on or off.
///
/// The other shape is [`present`]: a probe where the signal is that the knob
/// was exported at all (`RAR_RS_PROFILE`, `RAR_RS_MTTIME`), not its text. A
/// call site uses one of these two and nothing else, so "on" cannot mean three
/// different things depending on which file you are in.
pub(crate) fn switch(cell: &'static OnceLock<bool>, name: &str, default: bool) -> bool {
    *cell.get_or_init(|| match var_os(name) {
        None => default,
        Some(text) => {
            let text = text.to_string_lossy();
            let text = text.trim();
            if text.is_empty() {
                default
            } else {
                text != "0"
            }
        }
    })
}

/// Whether the knob was exported at all, whatever its text.
///
/// For probes that only need to know if somebody asked for the extra output —
/// an empty value counts as set, unlike [`switch`]. `switch` is still the right
/// call for anything a user is meant to turn off with `0`.
pub(crate) fn present(name: &str) -> bool {
    var_os(name).is_some()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::KNOBS;

    fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).expect("read src dir") {
            let path = entry.expect("src entry").path();
            if path.is_dir() {
                rust_sources(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs")
                && path.file_name().is_some_and(|name| name != "tuning.rs")
            {
                out.push(path);
            }
        }
    }

    #[test]
    fn the_knob_inventory_matches_the_literals_read_by_the_crate() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rust_sources(&src, &mut files);
        let mut found = Vec::new();
        for file in files {
            let text = fs::read_to_string(&file).expect("read source");
            for line in text.lines() {
                let mut rest = line;
                while let Some(start) = rest.find("\"RAR_RS_") {
                    let tail = &rest[start + 1..];
                    let end = tail.find('"').expect("unterminated knob literal");
                    found.push(tail[..end].to_owned());
                    rest = &tail[end..];
                }
            }
        }
        found.sort();
        found.dedup();
        let listed: Vec<String> = KNOBS.iter().map(|name| (*name).to_owned()).collect();
        assert_eq!(
            found, listed,
            "update tuning::KNOBS when adding or removing a RAR_RS_* knob"
        );
        assert!(
            KNOBS.windows(2).all(|pair| pair[0] < pair[1]),
            "KNOBS must stay sorted and deduplicated"
        );
    }
}
