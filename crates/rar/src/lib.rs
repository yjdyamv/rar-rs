#![warn(missing_docs)]

//! # rar-rs
//!
//! Pure-Rust RAR archive library. Creates, reads, and extracts legacy RAR
//! 1.3–4.x and modern RAR5/RAR7 archives with native compression — no
//! external binaries required. Creation covers RAR 1.3/1.4 (`RE~^`,
//! `ArchiveVersion::V14`), RAR 1.5/2.x/4.x and RAR5/RAR7.
//!
//! ## Quick Start
//!
//! ```no_run
//! use rar_rs::{ArchiveReader, ArchiveWriter, CompressionLevel, EntryWriteOptions};
//!
//! // Create an archive
//! let mut writer = ArchiveWriter::create("backup.rar").unwrap();
//! writer.add_path("src/").unwrap();
//! writer.add_bytes("notes.txt", b"Some notes").unwrap();
//! let stored = EntryWriteOptions::new().compression_level(CompressionLevel::STORE);
//! writer.add_bytes_with("stored.bin", b"payload", stored).unwrap();
//! writer.finish().unwrap();
//!
//! // Extract an archive
//! let mut reader = ArchiveReader::open("backup.rar").unwrap();
//! reader.extract_all("/tmp/output/").unwrap();
//! ```
//!
//! See `docs/USAGE.md` for the full option and recovery recipes, and
//! `docs/MIGRATION.md` for the 0.23 old-to-new API table.
//!
//! ## What stays stable
//!
//! Three tiers, in the order to reach for them (ADR `docs/adr/0006`):
//!
//! 1. **Role facades** — [`ArchiveReader`], [`ArchiveWriter`] and
//!    [`ArchiveEditor`], with the entry types, options and reports they take
//!    and return. This is the supported surface; semver promises cover it.
//! 2. **Named low-level entry points** — `codec` (pack/unpack one member) and
//!    `wire` (container fields, crypto, recovery builders). Supported, but a
//!    name is there because a documented use case needs it, and only that
//!    name: the module docs say which.
//! 3. **Not public** — the rest, including everything behind
//!    `#[doc(hidden)] mod internal`. Internal API: it may change in a patch
//!    release, and `internal` exists only so the CLI, the addon, the examples
//!    and the tests can share code with the library.
//!
//! `crates/rar/tests/public_api.rs` pins the reachable names in
//! `docs/public-api.txt`, so a new public name is a deliberate, reviewed
//! change rather than a side effect of writing `pub`.
//!
//! ## License
//!
//! The project's own contributions are BSD-2-Clause (see LICENSE). Portions
//! ported from other projects keep their own terms; see NOTICE and
//! THIRD_PARTY_LICENSES.md.

// Role facades ([`ArchiveReader`] / [`ArchiveWriter`] / [`ArchiveEditor`]) and
// the crate-internal `RarArchive` engine behind them (ADR 0006: the engine is
// not part of the public surface). The facades are re-exported at the crate
// root; nothing else in here is reachable from outside.
pub(crate) mod archive;
pub mod codec;
pub(crate) mod crc32;

// Codec-independent AES-256-CBC / PBKDF2 primitives. The archive layer is
// the only in-crate caller; the public entry points are re-exported through
// [`wire`].
pub(crate) mod crypto;

pub mod detect;
pub mod error;
// State, entry types and limits shared by the engine (`archive`) and the
// per-family container code (`format`). Kept below both so neither has to
// depend on the other.
mod engine;
mod fs;
// Cancellation, panic-isolated callback slots and progress tracking shared by
// every option surface and operation.
mod hooks;
// Generic `std::io` helpers owned by no single layer, so that the public
// `codec` never has to reach into `fs` for one loop.
mod io_util;
mod model;
// Internal home of the `rar4` / `rar5` module trees. Every in-crate path
// goes through `crate::format::…`; the wire-level helpers that external
// tools need are re-exported through [`wire`].
pub(crate) mod format;

pub mod options;
mod parallel;
// Frozen process-environment snapshot behind every `RAR_RS_*` knob.
mod tuning;
// The running platform's RAR5 metadata style (host marker, attribute bits,
// time form). A leaf named by both `engine` and `format`, like `time`.
pub(crate) mod platform;

// Legacy civil-time primitives (DOS/local-wall-clock conversions). Public
// because the CLI's `-ts` handling needs the same math; see `time.rs`.
#[doc(hidden)]
pub mod time;

// Unit tests that need an archive written by official software use the same
// generator the integration suites use (`tests/support/generate.rs`), so no
// archive binary is vendored anywhere in the tree.
#[cfg(test)]
#[path = "../tests/support/generate.rs"]
pub(crate) mod test_winrar;

// Recovery-record and recovery-volume support. The supported entry points
// are re-exported at the crate root and through [`wire`].
pub(crate) mod recovery;

pub mod version;
// Varint coding is a wire-level primitive shared by the RAR5 container, the
// legacy edit paths and the crypto layer, so it lives at the crate root rather
// than under any one family: crypto and format must not depend on `wire`. The
// supported path is `wire::vint`; this root module is only the implementation.
#[doc(hidden)]
pub mod vint;
pub mod wire;
// Shared input value types (`CompressionLevel`, `SolidMode`), defined below
// `archive` so `format`/`engine` can name them without raw primitives.
mod values;

pub use archive::{
    AppendOptions, ArchiveEditor, ArchiveHealth, ArchiveInfo, ArchiveOrigin, ArchiveReader,
    ArchiveWriter, Checksum, CompressionLevel, EditOp, EditOptions, EditPlan, EditReport, Entries,
    Entry, EntryId, EntryKind, EntryMatches, EntryMetadata, EntryWriteOptions, ExtractionFailure,
    ExtractionReport, OpenOptions, RawTimes, ReconstructReport, RecoveryRecord, Redirect,
    RedirectMember, RedirectType, SalvageOptions, ScanStrategy, SolidMode, StreamInfo, ThreadCount,
    VerificationFailure, VerificationReport, WriteEntry, WriteReport, WriterOptions,
    discover_volumes, reconstruct_archive, reconstruct_archive_with,
};
// Root re-exports of the supported codec surface: pack one member, unpack one
// member, the options that choose how, and the two format limits callers plan
// around. `codec` and `codec::lzss_huff` expose the same names and nothing
// else; the parallel entry points reach the benchmark examples only through
// [`internal`].
/// Highest RAR5 key-derivation strength the format allows (`2^24` chained
/// HMAC-SHA256 iterations), and therefore the largest value
/// `WriterOptions::kdf_strength` accepts; also the default of
/// [`ExtractOptions::max_kdf_strength`].
pub use crate::crypto::MAX_KDF_COUNT_LOG as MAX_KDF_STRENGTH;
pub use archive::{set_volume_comment, set_volume_comment_with_password};
pub use codec::lzss_huff::{
    DecodeOptions, DecoderState, EncodeOptions, decode, encode, encode_chunked,
};
pub use detect::sfx_offset_of;
pub use error::{ErrorCode, RarError, RarResult};
pub use options::{
    CancelToken, DictionarySize, ExistingFilePolicy, ExtractErrorPolicy, ExtractOptions,
    FilterMode, FilterOptions, MarkOfTheWeb, OverwriteChoice, OverwritePrompt, Password,
    PathLayout, ReadOptions, TimePrecision, parse_dict_bytes, parse_dict_size,
    parse_dict_size_rar4,
};
pub use parallel::{set_compression_threads, set_extraction_threads};
pub use recovery::rev50::plan_recovery_volume_count;
pub use recovery::{
    DamagedSector, RecoveryOptions, RepairOutcome, RepairReport, rebuild_missing_volumes,
    rebuild_missing_volumes_with, repair_archive, repair_archive_bytes, repair_archive_with,
};
pub use version::{ArchiveFamily, ArchiveVersion, Codec};

/// Cross-crate plumbing for this repository's own front ends.
///
/// The CLI, the benchmarks and the integration tests need a few things the
/// published facades do not expose: transactional staging of an archive copy,
/// seeding a parallel encoder between calls, and filtering the library's
/// staging files out of test directories. They are public only because Rust
/// has no `pub(workspace)`.
///
/// This is **not** an API. External code must use the facades, `codec`, `wire`
/// or `options`; paths and signatures here may change in any release and are
/// outside the compatibility promise. The recovery operations (`-rr` builders,
/// inline RR insertion) are format-level work and live in [`wire`] instead.
#[doc(hidden)]
pub mod internal {
    /// Benchmark/analysis-only codec seams.
    pub mod codec_bench {
        /// The `analyze_stream` example walks one member's block tables.
        pub use crate::codec::modern::lzss_huff::decode::{
            BlockStat, StreamAnalysis, TraceSymbol, analyze_stream,
        };
        /// The five benchmark examples continue a parallel encode across calls.
        #[cfg(feature = "parallel")]
        pub use crate::codec::modern::lzss_huff::encode::EncoderState;
        /// The no-options packer the codec's own tests and timing examples use.
        pub use crate::codec::modern::lzss_huff::encode::encode_raw;
        /// The entry points the timing examples drive directly, and the
        /// filter-probe vocabulary their signatures name.
        pub use crate::codec::modern::lzss_huff::encode::{
            FilterSpec, encode_chunked_mt, encode_with_auto_delta_filter,
            encode_with_auto_x86_filter, encode_with_filters_continue, encode_with_filters_mt,
        };
    }

    /// Transactional replacement handles used by the CLI and tests.
    pub mod staging {
        /// Replacement of a single archive.
        pub use crate::archive::staging::StagedVolumeSet;
        /// Replacement of a single archive file.
        pub use crate::fs::atomic::StagedCopy;
    }

    /// Recovery-volume set queries used by CLI diagnostics.
    pub mod recovery {
        /// `.rev` recovery volumes present next to the set containing `first`.
        pub use crate::recovery::rev3::recovery_volumes_of;
    }

    /// Test helpers for filtering the library's staging files out of scanned
    /// directories.
    pub mod testing {
        /// Whether `path` is a library staging/journal file name.
        pub use crate::fs::atomic::is_staging_name;
    }

    /// The CLI's `-ts`/`-tl` handling converts between DOS time, local civil
    /// seconds and `SystemTime` with exactly these primitives.
    pub use crate::time;
}
