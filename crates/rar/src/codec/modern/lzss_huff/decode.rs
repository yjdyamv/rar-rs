//! RAR5/RAR7 (v70) decoding entry point.
//!
//! Re-exports the decoder implementation ([`super::decoder`]) and provides
//! the high-level `decode` dispatch function, which normalizes the
//! WinRAR compression-method byte (STORE/FASTEST..=BEST) into a call on the
//! underlying raw `decode_raw` machinery.

pub(crate) use super::decoder::decode_standalone;
pub use super::decoder::{
    BlockStat, DecodeOptions, DecoderState, StreamAnalysis, TraceSymbol, analyze_stream,
    decode_raw, decode_to_writer,
};

use super::{COMP_METHOD_BEST, COMP_METHOD_FASTEST, COMP_METHOD_STORE};
use crate::error::{RarError, RarResult};

/// Decode one RAR5/RAR7 member using [`DecodeOptions`].
pub fn decode(data: &[u8], opts: DecodeOptions<'_>) -> RarResult<Vec<u8>> {
    let DecodeOptions {
        method,
        unpacked_size,
        dict_size_log,
        dict_size_bytes,
        variant,
        state,
    } = opts;
    if method == COMP_METHOD_STORE {
        return Ok(data.to_vec());
    }
    if (COMP_METHOD_FASTEST..=COMP_METHOD_BEST).contains(&method) {
        let result = decode_raw(
            data,
            unpacked_size,
            DecodeOptions {
                method,
                unpacked_size,
                dict_size_log,
                dict_size_bytes,
                variant,
                state,
            },
        )?;
        if result.len() != unpacked_size as usize {
            return Err(RarError::format(format!(
                "decoded size mismatch: expected {unpacked_size}, got {}",
                result.len()
            )));
        }
        return Ok(result);
    }
    Err(RarError::unsupported(format!(
        "unknown compression method: {method}"
    )))
}
