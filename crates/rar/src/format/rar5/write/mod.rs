//! RAR5 write pipeline: member addition, emission, volume splitting and the
//! parallel batch. The entry points take `cx: &mut dyn Engine` (see
//! [`crate::engine`]); the archive engine owns the state.
//!
//! The format-neutral member dispatchers live in
//! `crate::format::dispatch::write_ops`. This module tree is RAR5-only:
//! [`add`] holds the member entry points and extra-record builders, [`emit`]
//! the block headers and split writers, `stream.rs` the bounded-memory
//! payload writers, `batch.rs` the parallel wave preparation, `engine.rs`
//! the AES-256 range emitter and `layout.rs` the sizing helpers. Windows
//! filesystem FFI lives in `crate::fs::windows`, not here.

pub(crate) mod add;
#[cfg(feature = "parallel")]
pub(crate) mod batch;
pub(crate) mod emit;
pub(crate) mod engine;
mod filter_policy;
pub(crate) mod layout;
pub(crate) mod stream;
