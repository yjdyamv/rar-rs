//! Shared implementation behind the `rar`, `unrar` and `rar-sfx` binaries.
//!
//! This module is `#[doc(hidden)]`: it is compiled once into the crate's
//! internal library target so all binaries share the same implementation and
//! the modules can be unit-tested directly. It is not a public API.

#[macro_use]
pub mod conout;
pub mod archive_ops;
pub mod attrs;
pub mod bootstrap;
pub mod charset;
pub mod cleanup;
pub mod error;
pub mod help;
pub mod input;
pub mod listfile;
pub mod name_policy;
pub mod output;
pub mod parse;
pub mod password;
pub mod priority;
pub mod progress;
pub mod recycle;
pub mod runtime;
pub mod secret;
pub mod selector;
pub mod signal;
pub mod temp;
pub mod time;
