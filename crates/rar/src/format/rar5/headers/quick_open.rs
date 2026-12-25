//! The quick-open ("QO") catalog codec: the payload layout is owned here
//! once, so the writer (`archive/create.rs`) and the reader
//! (`format/rar5/read/open.rs`) cannot drift apart.
//!
//! Payload layout (repeated per member):
//! ```text
//! [entry CRC32] 4 bytes LE, over [body size][body]
//! [body size] vint
//! [body] = [flags vint] [relative offset vint] [header size vint]
//!          [complete file-header block bytes]
//! ```
//! The checksum covers the size field as well, which is what official
//! writers stamp; covering only the body marks the record as corrupt for
//! them.
//! The relative offset points back from the QO record to the cached file
//! header; the flags field is always 0 (a file-header entry).

use crate::error::{RarError, RarResult};
use crate::format::dispatch::read::check_entry_cap;
use crate::vint;

/// Convert a declared quick-open size to `usize`, rejecting lengths that do
/// not fit the host address space: on 32-bit targets `as usize` would
/// truncate `2^32 + N` to `N`, so the entry CRC would be verified over — and
/// the embedded header parsed from — a range other than the declared one.
fn size_to_usize(size: u64, what: &str) -> RarResult<usize> {
    usize::try_from(size).map_err(|_| {
        RarError::limit_exceeded(
            size,
            format!("quick-open: {what} overflows host address space"),
        )
    })
}

/// Encode one catalog entry from the cached file-header block bytes and
/// their distance back from the QO record.
pub(crate) fn encode_entry(rel: u64, header: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(2 + header.len());
    body.extend(vint::encode(0u64)); // entry flags: file header
    body.extend(vint::encode(rel));
    body.extend(vint::encode(header.len() as u64));
    body.extend_from_slice(header);

    let mut tail = Vec::with_capacity(2 + body.len());
    tail.extend(vint::encode(body.len() as u64));
    tail.extend(body);

    let mut entry = Vec::with_capacity(4 + tail.len());
    entry.extend(crc32fast::hash(&tail).to_le_bytes());
    entry.extend(tail);
    entry
}

/// Upper bound on one quick-open catalog entry caching a `header_len`-byte
/// header whose distance from the record fits in `rel_width` bytes. WinRAR
/// estimates a *pending* (not yet cached) header with a fixed 3-byte distance;
/// an already-cached header reserves `header_len + 16` instead (see
/// `quick_open_volume_reserve`).
pub(crate) fn entry_len_upper(rel_width: u64, header_len: u64) -> u64 {
    let body = 1 + rel_width + crate::vint::encoded_size(header_len) as u64 + header_len;
    4 + crate::vint::encoded_size(body) as u64 + body
}

/// Decode a quick-open payload into `(relative offset, header block bytes)`
/// pairs. Every entry CRC is verified and every declared size must fit the
/// host address space; structural violations are errors (the caller falls
/// back to a full scan). `max_entries` bounds the decode: the payload limit
/// alone still admits millions of tiny entries, so the ceiling is enforced
/// before each entry is materialized.
///
/// The header-encrypted form of the record stores the catalog under the
/// archive key, wrapped in zero-filled AES-CBC block padding, so the
/// decrypted plaintext can end in NUL bytes that are *not* entry data. NUL
/// bytes can never open an entry — an all-NUL entry fails its own CRC — so
/// an all-NUL remainder after the last entry is the padding and ends the
/// decode instead of failing it.
pub(crate) fn decode_payload(payload: &[u8], max_entries: usize) -> RarResult<Vec<(u64, Vec<u8>)>> {
    let mut entries = Vec::new();
    let mut off = 0usize;
    while off < payload.len() {
        match decode_entry(payload, off, entries.len(), max_entries) {
            Ok((rel, header, next)) => {
                entries.push((rel, header));
                off = next;
            }
            Err(e) => {
                // Zero-filled AES-CBC block padding (header-encrypted
                // records) leaves an all-NUL tail that parses as a truncated
                // entry. Treated as the end, not an error. Scanned only on
                // this failure path, so the common walk never re-reads the
                // tail once per entry.
                if payload[off..].iter().all(|&b| b == 0) {
                    break;
                }
                return Err(e);
            }
        }
    }
    Ok(entries)
}

/// Decode one catalog entry at `off`, returning `(relative offset, header
/// block bytes, next offset)`. `entry_index` is the running entry count,
/// checked against `max_entries` before the entry is materialized.
fn decode_entry(
    payload: &[u8],
    off: usize,
    entry_index: usize,
    max_entries: usize,
) -> RarResult<(u64, Vec<u8>, usize)> {
    check_entry_cap(entry_index, max_entries)?;
    if off + 4 > payload.len() {
        return Err(RarError::format("quick-open: truncated entry CRC"));
    }
    let stored_crc = u32::from_le_bytes(payload[off..off + 4].try_into().unwrap());
    let mut off = off + 4;
    let size_field = off;
    let (body_size, n) = vint::decode_from_slice(payload, off)
        .map_err(|e| RarError::format(format!("quick-open: {e}")))?;
    off += n;
    let body_len = size_to_usize(body_size, "entry body size")?;
    let body_end = off
        .checked_add(body_len)
        .ok_or_else(|| RarError::format("quick-open: body size overflow"))?;
    if body_end > payload.len() {
        return Err(RarError::format("quick-open: truncated entry body"));
    }
    let actual = crc32fast::hash(&payload[size_field..body_end]);
    if actual != stored_crc {
        return Err(RarError::crc(stored_crc, actual, "quick-open entry"));
    }

    let mut p = off;
    // flags vint (writer always emits 0 = file header)
    let (_, fn_) = vint::decode_from_slice(payload, p)
        .map_err(|e| RarError::format(format!("quick-open: {e}")))?;
    p += fn_;
    let (rel, rn) = vint::decode_from_slice(payload, p)
        .map_err(|e| RarError::format(format!("quick-open: {e}")))?;
    p += rn;
    let (hdr_size, hn) = vint::decode_from_slice(payload, p)
        .map_err(|e| RarError::format(format!("quick-open: {e}")))?;
    p += hn;
    let hdr_len = size_to_usize(hdr_size, "file header size")?;
    let hdr_end = p
        .checked_add(hdr_len)
        .ok_or_else(|| RarError::format("quick-open: header size overflow"))?;
    if hdr_end > body_end {
        return Err(RarError::format("quick-open: truncated file header"));
    }

    Ok((rel, payload[p..hdr_end].to_vec(), body_end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::rar5::headers::FileHeader;

    fn header(name: &str) -> Vec<u8> {
        FileHeader {
            name: name.into(),
            ..Default::default()
        }
        .to_bytes()
    }

    #[test]
    fn entries_round_trip_through_encode_and_decode() {
        let a = header("a.txt");
        let b = header("nested/b.bin");
        let mut payload = encode_entry(0, &a);
        payload.extend(encode_entry(4096, &b));

        let decoded = decode_payload(&payload, usize::MAX).unwrap();
        assert_eq!(decoded, vec![(0, a), (4096, b)]);
    }

    #[test]
    fn all_nul_tail_is_block_padding_not_an_entry() {
        // The header-encrypted form of the record seals the catalog under
        // zero-filled AES-CBC block padding, so the plaintext handed to the
        // decode can end in NUL bytes after the last entry. They are the
        // padding, not a truncated entry, and the decode must not cut into a
        // real trailing NUL of the last cached header either.
        let a = header("a.txt");
        let b = header("b.bin");
        let mut payload = encode_entry(7, &a);
        payload.extend(encode_entry(4096, &b));
        payload.resize((payload.len() + 15) & !15, 0); // block padding

        assert_eq!(
            decode_payload(&payload, usize::MAX).unwrap(),
            vec![(7, a), (4096, b)]
        );

        // A real 0x00 at the very end of the last header (a random byte of
        // the cached member's encryption record, say) must survive: the
        // padding only ever follows it.
        let mut z = header("z.bin");
        assert_ne!(
            *z.last().unwrap(),
            0,
            "fixture should not already end in NUL"
        );
        z.push(0x00);
        let mut with_real_nul = encode_entry(300, &z);
        with_real_nul.resize((with_real_nul.len() + 15) & !15, 0);
        assert_eq!(
            decode_payload(&with_real_nul, usize::MAX).unwrap(),
            vec![(300, z)]
        );
    }

    #[test]
    fn nonzero_tail_is_still_rejected() {
        // Only the zero-fill padding is tolerated after the last entry: any
        // other trailing byte stays a structural error, exactly as before.
        let mut payload = encode_entry(7, &header("a.txt"));
        payload.push(0x01);
        let err = decode_payload(&payload, usize::MAX).unwrap_err();
        assert!(
            matches!(err, RarError::Format(_)) || matches!(err, RarError::Crc { .. }),
            "unexpected: {err:?}"
        );
    }

    #[test]
    fn entry_cap_bounds_the_decode() {
        let a = header("a.txt");
        let mut payload = encode_entry(0, &a);
        payload.extend(encode_entry(1, &a));

        assert_eq!(decode_payload(&payload, 2).unwrap().len(), 2);
        let err = decode_payload(&payload, 1).unwrap_err();
        assert!(matches!(err, RarError::Format(_)), "unexpected: {err:?}");
    }

    #[test]
    fn corrupt_entry_crc_is_rejected() {
        let mut payload = encode_entry(7, &header("a.txt"));
        payload[0] ^= 0xFF;
        let err = decode_payload(&payload, usize::MAX).unwrap_err();
        assert!(matches!(err, RarError::Crc { .. }), "unexpected: {err:?}");
    }

    #[test]
    fn oversized_declared_sizes_are_rejected() {
        assert_eq!(size_to_usize(4096, "entry body size").unwrap(), 4096);
        let over_32_bit = u64::from(u32::MAX) + 1;
        if cfg!(target_pointer_width = "64") {
            // 64-bit hosts can represent the value; only 32-bit targets can
            // execute the rejection arm below.
            assert_eq!(
                size_to_usize(over_32_bit, "entry body size").unwrap(),
                usize::try_from(over_32_bit).unwrap()
            );
        } else {
            let err = size_to_usize(over_32_bit, "entry body size").unwrap_err();
            assert!(matches!(err, RarError::LimitExceeded { .. }), "got {err}");
        }
    }
}
