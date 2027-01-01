//! Unpack15 policy, standalone verification and solid-chain encoding.

use crate::codec::legacy::rar15::encoder::{EncodeOptions, Unpack15Encoder};
use crate::engine::{LegacySolidEncoder, WriteEngine};
use crate::error::{RarError, RarResult};
use crate::format::rar13::{METHOD_BEST, METHOD_STORE};

/// The RAR 1.4 encoder policy for a compression level, mirroring the
/// reference writer: old-distance tokens are always in play, lazy matching
/// only at level 5, and levels 1–4 bound the long-match distance.
pub(super) fn rar13_encode_options(level: u8) -> EncodeOptions {
    match level {
        0 => EncodeOptions::new()
            .with_lazy_matching(false)
            .with_stmode_literal_runs(false)
            .with_max_long_match_distance(0),
        1 => EncodeOptions::new()
            .with_lazy_matching(false)
            .with_stmode_literal_runs(false)
            .with_max_long_match_distance(4 * 1024),
        2 => EncodeOptions::new()
            .with_lazy_matching(false)
            .with_stmode_literal_runs(false)
            .with_max_long_match_distance(8 * 1024),
        3 => EncodeOptions::new()
            .with_lazy_matching(false)
            .with_max_long_match_distance(16 * 1024),
        4 => EncodeOptions::new()
            .with_lazy_matching(false)
            .with_max_long_match_distance(24 * 1024),
        _ => EncodeOptions::new(),
    }
}

/// Encode one standalone member, falling back through the reference
/// writer's option candidates. Returns `None` when no candidate both
/// encodes and round-trips.
fn encode_standalone_member(data: &[u8], level: u8) -> RarResult<Option<Vec<u8>>> {
    let options = rar13_encode_options(level);
    let mut candidates = vec![options, options.with_max_long_match_distance(24 * 1024)];
    let conservative = options
        .with_lazy_matching(false)
        .with_stmode_literal_runs(false)
        .with_max_long_match_distance(8 * 1024);
    if !candidates.contains(&conservative) {
        candidates.push(conservative);
    }
    for candidate in candidates {
        let packed =
            crate::codec::legacy::rar15::encoder::unpack15_encode_with_options(data, candidate)?;
        let decoded = crate::codec::legacy::rar15::Rar15Decoder::new().decode_member(
            &packed,
            data.len() as u64,
            false,
        );
        if decoded.is_ok_and(|decoded| decoded == data) {
            return Ok(Some(packed));
        }
    }
    Ok(None)
}

pub(super) fn encode_member(
    cx: &mut dyn WriteEngine,
    data: Vec<u8>,
    level: u8,
) -> RarResult<(Vec<u8>, u8)> {
    let store_incompressible = !cx.write_ctx().solid.mode
        && crate::format::dispatch::write::whole_member_is_incompressible(&data, level);
    let (payload, method) = if level == 0 || data.is_empty() || store_incompressible {
        (data, METHOD_STORE)
    } else if cx.write_ctx().solid.mode {
        // One shared encoder per chain; a solid run never stores (the
        // reference writer keeps the compressed output even when it
        // grows slightly, so the decoder's window stays in sync).
        let encoder = cx
            .write_ctx_mut()
            .solid
            .legacy_encoder
            .get_or_insert_with(|| {
                LegacySolidEncoder::Rar15(Box::new(Unpack15Encoder::with_options(
                    rar13_encode_options(level),
                )))
            });
        let packed = match encoder {
            LegacySolidEncoder::Rar15(encoder) => encoder.encode_member(&data)?,
            LegacySolidEncoder::Rar20(_) => {
                return Err(RarError::invalid_state(
                    "RAR 1.3/1.4 solid chain uses the Unpack15 encoder",
                ));
            }
        };
        (packed, METHOD_BEST)
    } else {
        match encode_standalone_member(&data, level)? {
            Some(packed) if packed.len() < data.len() => (packed, METHOD_BEST),
            _ => (data, METHOD_STORE),
        }
    };
    Ok((payload, method))
}
