//! RAR5/RAR7 (v70) encoding entry points.
//!
//! Re-exports the encoder implementation ([`super::encoder`]) and provides
//! the high-level `encode*` dispatch functions, which normalize the WinRAR
//! compression-method byte (STORE/FASTEST..=BEST) into a call on the
//! underlying raw `encode*_raw` machinery.

pub(crate) use super::encoder::EncodeSpec;
#[cfg(feature = "parallel")]
pub(crate) use super::encoder::encode_chunked_mt_with_progress;
pub(crate) use super::encoder::encode_chunked_raw_with_lead;
#[cfg(test)]
pub(crate) use super::encoder::set_fast_path_enabled;
pub(crate) use super::encoder::solid_filter_specs;
pub use super::encoder::{
    DEFAULT_CHUNK_SIZE, FILTER_PROBE_LEN, FilterProbe, FilterSpec, MAX_FILTER_BLOCK_LENGTH,
    MT_MIN_MEMBER_SIZE, encode_chunked_raw, encode_raw, encode_with_auto_delta_filter,
    encode_with_auto_x86_filter, encode_with_filters, encode_with_filters_continue,
    encode_with_filters_mt, encode_with_progress_raw, filter_transform_wins,
    member_filter_probes, mt_min_len, pick_delta_channel,
};
// Reachable by name because `crate::internal` hands them to the benchmark
// examples, hidden because they are not supported API: the snapshot type and
// the pooled entry point change whenever the parallel encoder does.
#[doc(hidden)]
pub use super::encoder::{EncoderState, encode_chunked_mt};

use super::{COMP_METHOD_BEST, COMP_METHOD_FASTEST, COMP_METHOD_NORMAL, COMP_METHOD_STORE};
use crate::error::{RarError, RarResult};
use crate::version::ArchiveVersion;

/// Options controlling compression of one member.
///
/// All fields are optional except [`method`](EncodeOptions::method) and
/// [`dict_size_log`](EncodeOptions::dict_size_log); the rest carry the
/// streaming/solid configuration that `encode_chunked` needs. Construct with
/// [`EncodeOptions::new`], then set extra fields for streaming members.
pub struct EncodeOptions<'a> {
    /// WinRAR compression method byte: 0 = store, 1..=5 = fastest..best.
    pub method: u8,
    /// Dictionary size as log2(size/128KB), 0 = 128KB.
    pub dict_size_log: u8,
    /// Maximum input bytes processed per chunk. Defaults to
    /// [`DEFAULT_CHUNK_SIZE`]; the symbol table and match finder stay
    /// proportional to this instead of the whole file.
    pub chunk_size: usize,
    /// Shared encoder state for solid-chain continuity (`None` for
    /// standalone members).
    pub state: Option<&'a mut EncoderState>,
    /// Whether this call is the last chunk of one member: only the final
    /// chunk's last emitted block carries the end-of-stream flag.
    pub is_final: bool,
    /// Codec variant (`ArchiveVersion::V70` selects the RAR7 80-entry
    /// distance table instead of the RAR5 64-entry one).
    pub variant: ArchiveVersion,
    /// Progress callback, called as `(bytes_processed, total_bytes)`.
    pub progress: Option<&'a mut dyn FnMut(u64, u64)>,
    /// Skip the incompressible-input probe (see
    /// [`encode_chunked`]). Callers
    /// that already probed the member themselves set this to avoid paying
    /// for the sample encodes twice.
    pub skip_incompressible_probe: bool,
}

impl<'a> EncodeOptions<'a> {
    /// A single-chunk, standalone, no-progress encode of one member at
    /// `method`/`dict_size_log`. Callers needing streaming or solid state
    /// set the corresponding fields after construction.
    pub fn new(method: u8, dict_size_log: u8) -> Self {
        EncodeOptions {
            method,
            dict_size_log,
            chunk_size: DEFAULT_CHUNK_SIZE,
            state: None,
            is_final: true,
            variant: ArchiveVersion::default(),
            progress: None,
            skip_incompressible_probe: false,
        }
    }
}

impl Default for EncodeOptions<'_> {
    fn default() -> Self {
        EncodeOptions::new(COMP_METHOD_NORMAL, 0)
    }
}

/// Encode `data` into RAR5/RAR7 compressed bytes using `opts`.
pub fn encode(data: &[u8], opts: EncodeOptions<'_>) -> RarResult<Vec<u8>> {
    encode_chunked(data, opts)
}

/// Encode `data` in bounded chunks, optionally carrying encoder state across
/// files (solid archives). Callers fall back to STORE when the result is not
/// smaller than the input.
///
/// Large inputs that sample as incompressible short-circuit to a verbatim
/// copy of the input — identical to what `method == STORE` produces — so
/// callers that would otherwise pay for full match finding plus literal
/// entropy coding only to STORE the member anyway get it for the price of
/// four small sample encodes. The probe runs only when nothing precedes
/// `data`: with a live window ([`EncoderState`]) skipping the encode would
/// discard members that could have matched into it, and mid-member chunks
/// are excluded for the same reason. Callers that already probed the member
/// (the archive write path does, on the file rather than in memory) set
/// [`EncodeOptions::skip_incompressible_probe`] to avoid paying twice.
pub fn encode_chunked(data: &[u8], opts: EncodeOptions<'_>) -> RarResult<Vec<u8>> {
    let EncodeOptions {
        method,
        dict_size_log,
        chunk_size,
        state,
        is_final,
        variant,
        progress,
        skip_incompressible_probe,
    } = opts;
    if method == COMP_METHOD_STORE {
        if let Some(cb) = progress {
            cb(data.len() as u64, data.len() as u64);
        }
        return Ok(data.to_vec());
    }
    if is_final
        && !skip_incompressible_probe
        && data.len() >= crate::codec::common::incompressible::SAMPLE_PROBE_MIN_INPUT
        && state.as_ref().is_none_or(|s| s.is_fresh())
        && crate::codec::common::incompressible::sample_is_incompressible(data, method)
    {
        if let Some(cb) = progress {
            cb(data.len() as u64, data.len() as u64);
        }
        // Nothing upstream can match into this member either way; callers
        // treat a STORE result as "break the solid chain", which `reset`
        // already expresses.
        if let Some(s) = state {
            s.reset();
        }
        return Ok(data.to_vec());
    }
    if (COMP_METHOD_FASTEST..=COMP_METHOD_BEST).contains(&method) {
        return encode_chunked_raw(
            data,
            method,
            dict_size_log,
            chunk_size,
            state,
            is_final,
            progress,
            variant,
        );
    }
    Err(RarError::unsupported(format!(
        "unknown compression method: {method}"
    )))
}

#[cfg(test)]
mod golden {
    use super::*;

    /// Deterministic, and varied enough to exercise literals, runs, short
    /// offsets and long matches, so a change to the shared match finder shows up
    /// here rather than silently inside an archive.
    fn corpus() -> Vec<u8> {
        let mut out = b"the quick brown fox jumps over the lazy dog. ".repeat(96);
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        for i in 0..32 * 1024 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            out.push(match (i / 256) % 3 {
                0 => (state >> 24) as u8,
                1 => b'A',
                _ => b"0123456789abcdef"[i % 16],
            });
        }
        out
    }

    fn fnv(bytes: &[u8]) -> u64 {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for &byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
        hash
    }

    /// The RAR5 encoder's output per method. RAR4 and RAR2.0 each pin theirs;
    /// this is the format whose encoder shares `MatchFinder` with them, so
    /// without it a change to the finder could shift RAR5 output undetected.
    #[test]
    fn packed_bytes_are_stable_across_refactors() {
        let data = corpus();
        for (method, len, hash) in [
            (1u8, 11495usize, 0x3ded_51b1_fe5d_20cfu64),
            (2, 11226, 0xb1f0_2abc_e7a1_5016),
            (3, 11226, 0xb1f0_2abc_e7a1_5016),
            (4, 11199, 0x0a9a_87b9_1149_0ba0),
            (5, 11199, 0x0a9a_87b9_1149_0ba0),
        ] {
            let packed = encode(&data, EncodeOptions::new(method, 0)).expect("encode");
            assert_eq!(packed.len(), len, "method {method} packed length");
            assert_eq!(fnv(&packed), hash, "method {method} packed bytes");
        }
    }
}
