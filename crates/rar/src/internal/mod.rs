//! Cross-crate plumbing for this repository's own front ends.
//!
//! The CLI, the benchmarks and the integration tests need a few things the
//! published facades do not expose: transactional staging of an archive copy,
//! seeding a parallel encoder between calls, and filtering the library's
//! staging files out of test directories. They are public only because Rust
//! has no `pub(workspace)`.
//!
//! This is **not** an API. External code must use the facades, `codec`, `wire`
//! or `options`; paths and signatures here may change in any release and are
//! outside the compatibility promise. The recovery operations (`-rr` builders,
//! inline RR insertion) are format-level work and live in [`crate::wire`]
//! instead. The exported reachable names are pinned by `docs/internal-api.txt`.

/// Benchmark/analysis-only codec seams.
pub mod codec_bench;
/// Recovery-volume set queries used by CLI diagnostics.
pub mod recovery;
/// Transactional replacement handles used by the CLI and tests.
pub mod staging;
/// Test helpers for filtering the library's staging files out of scanned
/// directories.
pub mod testing;

/// The CLI's `-ts`/`-tl` handling converts between DOS time, local civil
/// seconds and `SystemTime` with exactly these primitives.
pub use crate::civil_time as time;
