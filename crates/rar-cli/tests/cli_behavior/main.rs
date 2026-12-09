//! CLI behavior tests: drive the built `rar`/`unrar` binaries through
//! WinRAR-compatible switches. Lives in this crate because the
//! `CARGO_BIN_EXE_*` env vars are only defined for the package that builds
//! the binaries (moved here from the library's interop.rs).
//!
//! [`support`] holds the shared fixtures; the
//! other modules group the tests by area.

mod argv;
mod basics;
mod compression;
mod config;
mod edits;
mod fixes;
mod formats;
mod gap_volume_edit;
mod input;
mod legacy;
mod operations;
mod ordering;
mod parity;
mod parity2;
mod recovery;
mod regressions;
mod support;
mod switches;
mod timestamps;
mod update;
mod volume_base_name;
mod volumes;
mod wildcard_separators;
