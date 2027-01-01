//! Checksums shared by the legacy families.
//!
//! RAR 1.3/1.4 stamps every file header with a 16-bit rolling checksum, and
//! RAR 1.5–4.x repeats it for a split member's intermediate fragments. Both
//! families therefore need it, and neither should own it: it lives here so
//! `rar4` does not reach into `rar13` (or the reverse) for one loop.
//!
//! The RAR 1.5–4.x header CRC (standard CRC-32 truncated to 16 bits) is the
//! other legacy checksum both the `rar4` writer and the legacy editor need;
//! it lives here too so the two cannot drift.

/// The legacy 16-bit rolling checksum (`sum + rotate-left 1` per byte).
pub(crate) fn rolling_sum_u16(data: &[u8]) -> u16 {
    let mut value = 0u16;
    for &byte in data {
        value = value.wrapping_add(u16::from(byte)).rotate_left(1);
    }
    value
}

/// Compute the RAR4 header CRC: standard CRC-32 truncated to 16 bits.
pub(crate) fn header_crc16(body: &[u8]) -> u16 {
    (crate::crc32::crc32(body) & 0xffff) as u16
}

/// CRC of exactly the bytes covered by a legacy volume's ENDARC.
pub(crate) fn volume_crc32(path: &std::path::Path, len: u64) -> std::io::Result<u32> {
    use std::io::Read;
    let mut reader = std::fs::File::open(path)?;
    let mut hasher = crc32fast::Hasher::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut remaining = len;
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        reader.read_exact(&mut buf[..want])?;
        hasher.update(&buf[..want]);
        remaining -= want as u64;
    }
    Ok(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::rolling_sum_u16;

    #[test]
    fn rolling_sum_matches_the_legacy_definition() {
        // Empty input has no contributions; a single 0x01 rotates to 0x02.
        assert_eq!(rolling_sum_u16(&[]), 0);
        assert_eq!(rolling_sum_u16(&[0x01]), 0x0002);
        assert_eq!(rolling_sum_u16(&[0x01, 0x02]), 0x0008);
        assert_eq!(rolling_sum_u16(&[0x40, 0x40, 0x40]), 0x0380);
    }
}
