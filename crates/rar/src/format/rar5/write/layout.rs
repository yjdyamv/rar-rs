//! Dictionary sizing (write-side layout policy): WinRAR-compatible `-md`
//! semantics. The STORE fallback probe itself lives in
//! [`crate::codec::primitives::incompressible`] so that the codec entry points
//! can apply it to bare `encode` calls too.
#![deny(clippy::cast_possible_truncation)] // the `-md` dictionary caps are u64; a 32-bit `usize` must not truncate them

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

use crate::error::{RarError, RarResult};

pub(crate) use crate::codec::primitives::incompressible::{
    SAMPLE_PROBE_HEAD, sample_is_incompressible, sample_is_incompressible_stream,
};

/// The 128 KiB floor a member dictionary selection is clamped to (RAR5 log 0),
/// WinRAR's smallest representable dictionary.
pub(crate) const DICT_BASE_FLOOR: u64 = 128 * 1024;

/// WinRAR floors a **solid** run's dictionary *cap* at 1 MiB: a 40 KiB run
/// still declares 1 MiB (measured on 6.23). The floor applies to the cap, not
/// the final value, so an explicit `-md` below 1 MiB is still honoured
/// (`min(requested, max(1 MiB, cap))`): `-md128k/256k/512k` keep their value
/// while `-md2m/4m` cap at 1 MiB for a small member.
pub(crate) const SOLID_DICT_FLOOR: u64 = 1 << 20;

/// WinRAR 7.23 dictionary selection for a non-solid member: the requested
/// dictionary (`-md`, or the default 32 MiB at every compression level) is
/// capped at twice the file size rounded down to a power of two, floored at
/// `cap_floor`, and clamped to the RAR5 range (128 KiB .. 4 GiB, log 0..15).
fn dict_log_for(data_size: usize, requested: Option<u8>, _level: u8, cap_floor: u64) -> u8 {
    // Sizes and caps are computed in `u64`: on 32-bit hosts a multi-GiB
    // `data_size` would overflow `usize` in the 2x cap.
    let base = DICT_BASE_FLOOR;
    let file_pow2 = 1u64 << (u64::BITS - 1 - (data_size as u64).max(1).leading_zeros());
    let auto_cap = file_pow2.saturating_mul(2).max(cap_floor);
    let requested_bytes = requested.map_or(32 * 1024 * 1024, |log| base << log);
    let target = auto_cap.min(requested_bytes);
    let mut log = 0u8;
    while (base << log) < target && log < 15 {
        log += 1;
    }
    log
}

/// WinRAR 7.23 dictionary selection for one member, covering both RAR5
/// (v50) and RAR7 (v70) creation. Returns `(encoder_window_log,
/// header_dict_bytes)`:
///
/// - `header_dict_bytes = None`: a plain RAR5 member; the log drives both
///   the header `comp_dict_size` field and the encoder window.
/// - `header_dict_bytes = Some(b)`: a RAR7 member whose header declares an
///   actual dictionary of `b` bytes (possibly not a power of two, WinRAR's
///   `-md` above 4 GiB). The encoder window stays bounded — match
///   distances are chunk-limited anyway — only the header declares the
///   large dictionary.
///
/// Like WinRAR, a > 4 GiB request is still capped at twice the file size
/// rounded down to a power of two; when the cap lands in the RAR5 range
/// the member is written as plain v50 with the capped log. `force_v70`
/// overrides that downgrade (the format allows v70 with any dictionary;
/// it is the test seam that runs the v70 paths at small scale).
pub(crate) fn dict_params_for(
    data_size: usize,
    requested_log: Option<u8>,
    requested_bytes: Option<u64>,
    level: u8,
    force_v70: bool,
    cap_floor: u64,
) -> (u8, Option<u64>) {
    let Some(requested) = requested_bytes else {
        return (
            dict_log_for(data_size, requested_log, level, cap_floor),
            None,
        );
    };
    let base = DICT_BASE_FLOOR;
    let file_pow2 = 1u64 << (u64::BITS - 1 - (data_size as u64).max(1).leading_zeros());
    let auto_cap = file_pow2.saturating_mul(2).max(cap_floor);
    let capped = requested.min(auto_cap);
    if force_v70 || capped > 4 * 1024 * 1024 * 1024u64 {
        // RAR7 (v70): the header declares the (capped) dictionary — floored
        // at 128 KiB, the smallest the 5+5-bit encoding can represent. The
        // encoder window follows the plain RAR5 selection rules but is
        // clamped to the declared dictionary: the decoder window IS the
        // declared dict, so emitting a longer distance would be
        // undecodable. (The > 4 GiB path never tripped this because the
        // RAR5 log ceiling of 4 GiB is already below any v70 dict; the
        // clamp matters for force_v70's small dicts.)
        let declared = capped.max(cap_floor);
        // `declared >= base`, so the implied log is 0..=63 and fits `u8`.
        #[allow(clippy::cast_possible_truncation)]
        let declared_log = (63 - (declared / base).leading_zeros()) as u8;
        let window_log = dict_log_for(data_size, requested_log, level, cap_floor).min(declared_log);
        (window_log, Some(declared))
    } else {
        // The 2x-file-size cap fell into the RAR5 range: plain v50 member
        // with the capped dictionary.
        let mut log = 0u8;
        while (base << log) < capped && log < 15 {
            log += 1;
        }
        (log, None)
    }
}

/// Copy `source` to `dest` while computing its plaintext CRC32 (and optional
/// BLAKE2sp) in one streaming pass. Used when a STORE member must be
/// snapshotted (the multi-volume `-htb` case): the stored bytes and the header
/// hash both come from the same immutable copy, so a concurrent in-place
/// rewrite of the source cannot leave the archive with a stale checksum.
pub(crate) fn copy_file_with_hash(
    source: &Path,
    size: u64,
    want_blake: bool,
    cancel: Option<&std::sync::atomic::AtomicBool>,
    dest: &mut File,
) -> RarResult<(u32, Option<[u8; 32]>)> {
    let mut crc = crc32fast::Hasher::new();
    let mut blake = want_blake.then(crate::format::rar5::blake2sp::Hasher::new);
    let mut f = File::open(source)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        if cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            return Err(RarError::Cancelled);
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        crc.update(&buf[..n]);
        if let Some(h) = blake.as_mut() {
            h.update(&buf[..n]);
        }
        dest.write_all(&buf[..n])?;
    }
    if total != size {
        return Err(RarError::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("file changed size while being hashed: expected {size} bytes, read {total}"),
        )));
    }
    Ok((crc.finalize(), blake.map(|h| h.finalize())))
}

#[cfg(test)]
mod tests {
    use super::{DICT_BASE_FLOOR, dict_params_for};

    /// A multi-GiB `-md` must not be truncated to the host word size: for a
    /// 32 MiB member the 2x-file-size cap always lands at log 9 (64 MiB),
    /// also on 32-bit targets where `requested as usize` would wrap.
    #[test]
    fn multi_gib_requests_are_capped_at_twice_the_member_size() {
        let member = 32 * 1024 * 1024;
        for requested in [
            6 * 1024 * 1024 * 1024u64,
            8 * 1024 * 1024 * 1024,
            65 * 1024 * 1024 * 1024,
        ] {
            assert_eq!(
                dict_params_for(member, None, Some(requested), 5, false, DICT_BASE_FLOOR),
                (9, None),
                "requested {requested}"
            );
        }
    }
}
