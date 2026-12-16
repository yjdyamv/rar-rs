//! CLI behavior tests: drive the built `rar`/`unrar` binaries through
//! WinRAR-compatible switches. Lives in this crate because the
//! `CARGO_BIN_EXE_*` env vars are only defined for the package that builds
//! the binaries (moved here from the library's interop.rs).
//!
//! [`support`] holds the shared fixtures; `commands/` and `switches/` group
//! the tests by the command or switch family they cover.

mod archive_mask;
mod commands;
mod legacy;
mod ordering;
mod parity;
mod parity_extended;
mod regressions;
mod support;
mod switches;
mod volume_base_name;
mod volumes;
