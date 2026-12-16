//! WinRAR-compatible command-line tools.
//!
//! This crate ships `rar`, `unrar` and `rar-sfx` binaries. The library target
//! is only the internal shared layer used by those binaries (see [`cli`]); it
//! is `#[doc(hidden)]` and carries no compatibility promise.
//!
//! - `rar` — create, update and edit archives (`a`, `u`, `f`, `d`, `m`, `t`,
//!   `x`, `e`, `l`, `rn`, `rr`, …).
//! - `unrar` — extract and test (`x`, `e`, `t`, `l`, `p`, `lt`).
//!
//! Both take the WinRAR switch vocabulary (`-inul`, `-o+`, `-p<pw>`, `-rr`,
//! `-v<size>`, …) and reproduce WinRAR's behaviour on the cases the test suite
//! covers. The switch-by-switch reference is `docs/CLI.md` in the repository:
//! <https://github.com/yjdyamv/rar-rs/blob/main/docs/CLI.md>.
//!
//! The archive format itself, and the reader/writer API both binaries are
//! built on, is the `rar-rs` crate: <https://docs.rs/rar-rs>.

/// Internal shared implementation of the command-line binaries. Not an API.
#[doc(hidden)]
pub mod cli;
