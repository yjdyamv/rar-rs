//! Archive signature detection and SFX stub scanning.
//!
//! Mirrors the reference layout's `detect` module: locating the archive
//! start (plain or self-extracting) lives here, not in the format modules.

use std::io::{self, Read, Seek, SeekFrom};

/// The RAR5/RAR7 container signature (8 bytes, `Rar!\x1a\x07\x01\x00`).
///
/// The signature table's single owner: every other layer (including the
/// RAR5 family modules and the recovery scanners) imports it from here, so
/// the leaf never has to reach up into `format` for one constant.
pub const RAR5_SIGNATURE: &[u8; 8] = b"Rar!\x1a\x07\x01\x00";

/// The RAR 1.5–4.x container family signature (7 bytes, distinct from
/// RAR5's 8-byte `Rar!\x1a\x07\x01\x00`).
pub const RAR4_SIGNATURE: &[u8; 7] = b"Rar!\x1a\x07\x00";

/// The RAR 1.3/1.4 container signature (`RE~^`, 4 bytes). Weak enough that
/// the scanner only trusts it when no RAR4/RAR5 signature exists nearby.
pub const RAR13_SIGNATURE: &[u8; 4] = b"RE~^";

pub use crate::version::ArchiveFamily;

/// Where an archive starts and which container family it belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ArchiveStart {
    /// The container family.
    pub family: ArchiveFamily,
    /// Byte offset of the archive signature inside the input (end of the SFX
    /// stub, or `0` for a plain archive).
    pub offset: usize,
}

/// Locate the archive start (plain or after an SFX stub).
///
/// The strong RAR4/RAR5 signatures win over an earlier `RE~^`, and a
/// signature must actually begin an archive: a stub that embeds the signature
/// bytes (our own `rar-sfx` links this crate, so its rodata contains them) is
/// skipped for the next candidate. Four-byte `RE~^` is only trusted when no
/// strong signature begins a valid archive.
///
/// This is the single owner of "which archive, and where": the readers open
/// through it, and callers that only need the family (for example to pick a
/// repair path) call it rather than re-scanning for the magic bytes.
pub fn find_archive_start(input: &[u8], max_scan: usize) -> Option<ArchiveStart> {
    if let Some(found) = first_plausible_strong(input, max_scan) {
        return Some(found);
    }
    // A strong signature with no parseable header (a truncated or
    // signature-only file) still points the family parser at the right offset,
    // so its specific "missing the main header" error surfaces.
    if let Some(found) = earliest_strong(input, max_scan) {
        return Some(found);
    }
    let limit = input
        .len()
        .min(max_scan.saturating_add(RAR5_SIGNATURE.len()));
    find_bytes(input, RAR13_SIGNATURE, limit)
        .filter(|offset| *offset <= max_scan)
        .map(|offset| ArchiveStart {
            family: ArchiveFamily::Rar13To14,
            offset,
        })
}

/// Earliest strong signature in the scan window, regardless of what follows.
fn earliest_strong(input: &[u8], max_scan: usize) -> Option<ArchiveStart> {
    let limit = input
        .len()
        .min(max_scan.saturating_add(RAR5_SIGNATURE.len()));
    [
        (ArchiveFamily::Rar5Plus, &RAR5_SIGNATURE[..]),
        (ArchiveFamily::Rar15To40, &RAR4_SIGNATURE[..]),
    ]
    .into_iter()
    .filter_map(|(family, signature)| {
        find_bytes(input, signature, limit)
            .filter(|offset| *offset <= max_scan)
            .map(|offset| ArchiveStart { family, offset })
    })
    .min_by_key(|start| start.offset)
}

/// Earliest strong signature whose following bytes begin a valid main header.
fn first_plausible_strong(input: &[u8], max_scan: usize) -> Option<ArchiveStart> {
    let limit = input
        .len()
        .min(max_scan.saturating_add(RAR5_SIGNATURE.len()));
    let window = &input[..limit];
    let candidate_limit = max_scan.saturating_add(1).min(window.len());
    for offset in SignatureCandidates::new(window, candidate_limit) {
        let Some(family) = strong_signature_family(&window[offset..]) else {
            continue;
        };
        if plausible_archive_start(input, family, offset) {
            return Some(ArchiveStart { family, offset });
        }
    }
    None
}

/// Whether the bytes at `offset` (a strong signature) begin a parseable main
/// header: a CRC-valid RAR5 block of type main/encryption, or a RAR4 main
/// header (`HEAD_TYPE 0x73`) whose declared size fits.
fn plausible_archive_start(input: &[u8], family: ArchiveFamily, offset: usize) -> bool {
    match family {
        ArchiveFamily::Rar5Plus => rar5_main_header_starts(input, offset),
        ArchiveFamily::Rar15To40 => rar4_main_header_starts(input, offset),
        ArchiveFamily::Rar13To14 => true,
    }
}

fn rar5_main_header_starts(input: &[u8], offset: usize) -> bool {
    let Some(rest) = input.get(offset + RAR5_SIGNATURE.len()..) else {
        return false;
    };
    if rest.len() < 5 {
        return false;
    }
    let stored_crc = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]);
    let Some((header_size, vint_len)) = read_vint(rest, 4) else {
        return false;
    };
    let Ok(header_size) = usize::try_from(header_size) else {
        return false;
    };
    let body_start = 4 + vint_len;
    let Some(body_end) = body_start.checked_add(header_size) else {
        return false;
    };
    if body_end > rest.len() {
        return false;
    }
    // The stored CRC covers the size vint and the body (see `read_block`).
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&rest[4..body_start]);
    hasher.update(&rest[body_start..body_end]);
    if hasher.finalize() != stored_crc {
        return false;
    }
    // Block type 1 is the main header; 4 is a plaintext encryption header.
    rar5_is_main_or_encryption_header(&rest[body_start..body_end])
}

fn rar5_is_main_or_encryption_header(body: &[u8]) -> bool {
    matches!(read_vint(body, 0), Some((1, _)) | Some((4, _)))
}

/// Decode a RAR5 varint at `offset`; `None` when truncated or over 10 bytes.
/// Kept local (rather than `crate::vint`) so `detect` adds no cross-layer edge.
fn read_vint(data: &[u8], offset: usize) -> Option<(u64, usize)> {
    let mut result = 0u64;
    let mut shift = 0u32;
    for index in 0..10 {
        let byte = *data.get(offset + index)?;
        if shift < 64 {
            result |= u64::from(byte & 0x7f) << shift;
        }
        shift += 7;
        if byte & 0x80 == 0 {
            return Some((result, index + 1));
        }
    }
    None
}

/// The fixed RAR4 main header: `HEAD_CRC(2) HEAD_TYPE(1) HEAD_FLAGS(2)
/// HEAD_SIZE(2)` plus the six reserved bytes. Also the only bytes `HEAD_CRC`
/// covers when `MHD_COMMENT` is set — the coverage rule owned by
/// `format::rar4::headers::envelope::header_crc_end`.
const RAR4_MAIN_HEADER_SIZE: usize = 13;

/// `MHD_COMMENT`: a main header whose embedded comment follows the fixed
/// header, so its `HEAD_CRC` stops at [`RAR4_MAIN_HEADER_SIZE`] bytes.
const RAR4_MHD_COMMENT: u16 = 0x0002;

fn rar4_main_header_crc_end(head_size: usize, flags: u16) -> usize {
    if flags & RAR4_MHD_COMMENT != 0 {
        RAR4_MAIN_HEADER_SIZE.min(head_size)
    } else {
        head_size
    }
}

fn rar4_main_header_starts(input: &[u8], offset: usize) -> bool {
    let Some(rest) = input.get(offset + RAR4_SIGNATURE.len()..) else {
        return false;
    };
    // HEAD_CRC(2) HEAD_TYPE(1)=0x73 HEAD_FLAGS(2) HEAD_SIZE(2).
    if rest.len() < RAR4_MAIN_HEADER_SIZE || rest[2] != 0x73 {
        return false;
    }
    let head_size = u16::from_le_bytes([rest[5], rest[6]]) as usize;
    if !(RAR4_MAIN_HEADER_SIZE..=rest.len()).contains(&head_size) {
        return false;
    }
    // A type + size match is not enough inside an SFX stub: the release
    // `rar-sfx` links this crate, so its rodata embeds the RAR4 signature,
    // and the ppc64le build had one followed by bytes that looked like a
    // 13-byte main header — the reader then parsed that bogus offset and
    // failed its HEAD_CRC. Validate the 16-bit CRC like the RAR5 probe above
    // and the envelope parser (`read_envelope`'s `check_header_crc`), so an
    // embedded signature is skipped for the real archive.
    let head_crc = u16::from_le_bytes([rest[0], rest[1]]);
    if head_crc == 0xFFFF {
        // RAR 1.5.4-era "no CRC" sentinel: `read_envelope` skips the check.
        return true;
    }
    let flags = u16::from_le_bytes([rest[3], rest[4]]);
    // A main header with an embedded comment covers only the fixed header.
    let crc_end = rar4_main_header_crc_end(head_size, flags);
    let actual = (crc32fast::hash(&rest[2..crc_end]) & 0xffff) as u16;
    actual == head_crc
}

/// Scan bound for in-memory callers that pass an explicit `max_scan`.
///
/// File-backed readers use [`find_archive_start_reader`] and scan the whole
/// stream without a fixed SFX size limit.
pub const SFX_SCAN_LIMIT: usize = 8 * 1024 * 1024;

/// Byte offset where the RAR archive begins inside an SFX file (the end of the
/// embedded stub). Returns `None` when no signature begins a valid archive.
///
/// Both strong signatures are searched and the earliest that starts a valid
/// main header wins (a stub that embeds the signature bytes is skipped), so
/// `rar s-` can strip a RAR 1.5-4.x SFX as well as a RAR5 one (the `RE~^`
/// signature is too weak to scan for here).
pub fn sfx_offset_of(input: &[u8]) -> Option<usize> {
    first_plausible_strong(input, input.len()).map(|start| start.offset)
}

const STREAM_SCAN_CHUNK: usize = 1024 * 1024;
const STREAM_SCAN_LOOKAHEAD: usize = RAR5_SIGNATURE.len() - 1;

fn strong_signature_family(rest: &[u8]) -> Option<ArchiveFamily> {
    if rest.starts_with(RAR5_SIGNATURE) {
        Some(ArchiveFamily::Rar5Plus)
    } else if rest.starts_with(RAR4_SIGNATURE) {
        Some(ArchiveFamily::Rar15To40)
    } else {
        None
    }
}

fn plausible_archive_start_reader<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    family: ArchiveFamily,
    offset: u64,
) -> io::Result<bool> {
    match family {
        ArchiveFamily::Rar5Plus => rar5_main_header_starts_reader(reader, file_len, offset),
        ArchiveFamily::Rar15To40 => rar4_main_header_starts_reader(reader, file_len, offset),
        ArchiveFamily::Rar13To14 => Ok(true),
    }
}

/// Walk signature candidates in bounded chunks, invoking `visit` for each. The
/// visitor returns `Some` to stop scanning early.
fn scan_stream_candidates<R, T, F>(reader: &mut R, mut visit: F) -> io::Result<Option<T>>
where
    R: Read + Seek,
    F: FnMut(&mut R, u64, &[u8]) -> io::Result<Option<T>>,
{
    let file_len = reader.seek(SeekFrom::End(0))?;
    let mut pos = 0u64;
    let mut buf = vec![0u8; STREAM_SCAN_CHUNK + STREAM_SCAN_LOOKAHEAD];
    while pos < file_len {
        let remaining = file_len - pos;
        let search_limit = remaining.min(STREAM_SCAN_CHUNK as u64) as usize;
        let want = remaining.min(buf.len() as u64) as usize;
        reader.seek(SeekFrom::Start(pos))?;
        let n = read_up_to(reader, &mut buf[..want])?;
        if n == 0 {
            break;
        }
        let search_limit = search_limit.min(n);
        for i in SignatureCandidates::new(&buf[..n], search_limit) {
            let abs = pos + i as u64;
            if let Some(found) = visit(reader, abs, &buf[i..n])? {
                return Ok(Some(found));
            }
        }
        pos += search_limit as u64;
    }
    Ok(None)
}

/// Streaming counterpart of [`find_archive_start`] for a seekable reader.
///
/// Scans the entire stream in bounded chunks and applies the same precedence
/// as the slice scanner: the earliest plausible strong signature wins, then
/// the earliest strong signature, then the earliest weak `RE~^` signature.
/// The reader's position is unspecified on return.
pub fn find_archive_start_reader<R: Read + Seek>(
    reader: &mut R,
) -> io::Result<Option<ArchiveStart>> {
    let file_len = reader.seek(SeekFrom::End(0))?;
    let mut earliest_strong: Option<(ArchiveFamily, u64)> = None;
    let mut earliest_rar13: Option<u64> = None;
    if let Some(start) = scan_stream_candidates(reader, |reader, abs, rest| {
        if let Some(family) = strong_signature_family(rest) {
            if earliest_strong.is_none() {
                earliest_strong = Some((family, abs));
            }
            if plausible_archive_start_reader(reader, file_len, family, abs)? {
                return archive_start_from_u64(family, abs).map(Some);
            }
        } else if earliest_rar13.is_none() && rest.starts_with(RAR13_SIGNATURE) {
            earliest_rar13 = Some(abs);
        }
        Ok(None)
    })? {
        return Ok(Some(start));
    }
    if let Some((family, offset)) = earliest_strong {
        return archive_start_from_u64(family, offset).map(Some);
    }
    if let Some(offset) = earliest_rar13 {
        return archive_start_from_u64(ArchiveFamily::Rar13To14, offset).map(Some);
    }
    Ok(None)
}

fn archive_start_from_u64(family: ArchiveFamily, offset: u64) -> io::Result<ArchiveStart> {
    let offset = usize::try_from(offset).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "archive offset exceeds host address space",
        )
    })?;
    Ok(ArchiveStart { family, offset })
}

/// Streaming counterpart of [`sfx_offset_of`] for a seekable reader.
///
/// Scans in bounded chunks instead of requiring the whole input in memory and
/// returns the same earliest plausible strong-signature offset. The reader's
/// position is unspecified on return.
pub fn sfx_offset_of_reader<R: Read + Seek>(reader: &mut R) -> io::Result<Option<u64>> {
    let file_len = reader.seek(SeekFrom::End(0))?;
    scan_stream_candidates(reader, |reader, abs, rest| -> io::Result<Option<u64>> {
        let Some(family) = strong_signature_family(rest) else {
            return Ok(None);
        };
        if plausible_archive_start_reader(reader, file_len, family, abs)? {
            Ok(Some(abs))
        } else {
            Ok(None)
        }
    })
}

/// Iterates over full RAR signature prefixes below `limit` in increasing
/// order. `hay` may include lookahead bytes past `limit`.
///
/// Strong signatures share the four-byte `Rar!` prefix; the RAR 1.3-1.4
/// signature is `RE~^`. Matching the full four-byte prefixes avoids treating
/// every `Ra`/`RE` pair in adversarial data as a candidate.
struct SignatureCandidates<'a> {
    hay: &'a [u8],
    limit: usize,
    next_strong: Option<usize>,
    next_rar13: Option<usize>,
}

impl<'a> SignatureCandidates<'a> {
    const STRONG_PREFIX: &'static [u8] = b"Rar!";

    fn new(hay: &'a [u8], limit: usize) -> Self {
        let mut candidates = Self {
            hay,
            limit,
            next_strong: None,
            next_rar13: None,
        };
        candidates.next_strong = candidates.find_after(Self::STRONG_PREFIX, 0);
        candidates.next_rar13 = candidates.find_after(RAR13_SIGNATURE, 0);
        candidates
    }

    fn find_after(&self, needle: &[u8], from: usize) -> Option<usize> {
        if from >= self.limit {
            return None;
        }
        memchr::memmem::find(&self.hay[from..], needle)
            .map(|offset| from + offset)
            .filter(|&pos| pos < self.limit)
    }
}

impl Iterator for SignatureCandidates<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        let pos = match (self.next_strong, self.next_rar13) {
            (Some(strong), Some(rar13)) => strong.min(rar13),
            (Some(pos), None) | (None, Some(pos)) => pos,
            (None, None) => return None,
        };
        if self.next_strong == Some(pos) {
            self.next_strong = self.find_after(Self::STRONG_PREFIX, pos + 1);
        }
        if self.next_rar13 == Some(pos) {
            self.next_rar13 = self.find_after(RAR13_SIGNATURE, pos + 1);
        }
        Some(pos)
    }
}

fn read_up_to<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

fn read_fully<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    Ok(read_up_to(reader, buf)? == buf.len())
}

fn rar5_main_header_starts_reader<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    offset: u64,
) -> io::Result<bool> {
    let Some(rest_start) = offset.checked_add(RAR5_SIGNATURE.len() as u64) else {
        return Ok(false);
    };
    if rest_start > file_len {
        return Ok(false);
    }
    let rest_len = file_len - rest_start;
    if rest_len < 5 {
        return Ok(false);
    }
    reader.seek(SeekFrom::Start(rest_start))?;
    let mut crc = [0u8; 4];
    if !read_fully(reader, &mut crc)? {
        return Ok(false);
    }
    let stored_crc = u32::from_le_bytes(crc);
    let mut size_bytes = [0u8; 10];
    let mut size_len = 0usize;
    let mut header_size = 0u64;
    let mut shift = 0u32;
    loop {
        if size_len >= size_bytes.len() {
            return Ok(false);
        }
        let mut byte = [0u8; 1];
        if !read_fully(reader, &mut byte)? {
            return Ok(false);
        }
        let b = byte[0];
        size_bytes[size_len] = b;
        size_len += 1;
        if shift < 64 {
            header_size |= u64::from(b & 0x7f) << shift;
        }
        shift += 7;
        if b & 0x80 == 0 {
            break;
        }
    }
    let body_start_rel = 4u64 + size_len as u64;
    let Some(body_end_rel) = body_start_rel.checked_add(header_size) else {
        return Ok(false);
    };
    if body_end_rel > rest_len {
        return Ok(false);
    }
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&size_bytes[..size_len]);
    let mut remaining = header_size;
    let mut body_head = [0u8; 10];
    let mut body_head_len = 0usize;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let want = usize::try_from(remaining.min(buf.len() as u64)).unwrap_or(buf.len());
        if !read_fully(reader, &mut buf[..want])? {
            return Ok(false);
        }
        if body_head_len < body_head.len() {
            let copy = (body_head.len() - body_head_len).min(want);
            body_head[body_head_len..body_head_len + copy].copy_from_slice(&buf[..copy]);
            body_head_len += copy;
        }
        hasher.update(&buf[..want]);
        remaining -= want as u64;
    }
    if hasher.finalize() != stored_crc {
        return Ok(false);
    }
    Ok(rar5_is_main_or_encryption_header(
        &body_head[..body_head_len],
    ))
}

fn rar4_main_header_starts_reader<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    offset: u64,
) -> io::Result<bool> {
    let Some(rest_start) = offset.checked_add(RAR4_SIGNATURE.len() as u64) else {
        return Ok(false);
    };
    if rest_start > file_len {
        return Ok(false);
    }
    let rest_len = file_len - rest_start;
    if rest_len < RAR4_MAIN_HEADER_SIZE as u64 {
        return Ok(false);
    }
    reader.seek(SeekFrom::Start(rest_start))?;
    let mut fixed = [0u8; RAR4_MAIN_HEADER_SIZE];
    if !read_fully(reader, &mut fixed)? {
        return Ok(false);
    }
    if fixed[2] != 0x73 {
        return Ok(false);
    }
    let head_size = u16::from_le_bytes([fixed[5], fixed[6]]) as usize;
    if head_size < RAR4_MAIN_HEADER_SIZE || head_size as u64 > rest_len {
        return Ok(false);
    }
    let head_crc = u16::from_le_bytes([fixed[0], fixed[1]]);
    if head_crc == 0xFFFF {
        return Ok(true);
    }
    let flags = u16::from_le_bytes([fixed[3], fixed[4]]);
    let crc_end = rar4_main_header_crc_end(head_size, flags);
    let actual = if crc_end <= fixed.len() {
        (crc32fast::hash(&fixed[2..crc_end]) & 0xffff) as u16
    } else {
        reader.seek(SeekFrom::Start(rest_start + 2))?;
        let mut data = vec![0u8; crc_end - 2];
        if !read_fully(reader, &mut data)? {
            return Ok(false);
        }
        (crc32fast::hash(&data) & 0xffff) as u16
    };
    Ok(actual == head_crc)
}

/// Find the first occurrence of `needle` within the first `limit` bytes of
/// `haystack`. The single owner of the bounded byte search: a signature can
/// sit behind an SFX stub, so callers search a prefix rather than the whole
/// input, and `legacy`'s recovery scanner shares this instead of its own copy.
pub(crate) fn find_bytes(haystack: &[u8], needle: &[u8], limit: usize) -> Option<usize> {
    let window = &haystack[..haystack.len().min(limit)];
    if needle.is_empty() || window.len() < needle.len() {
        return None;
    }
    memchr::memmem::find(window, needle)
}

#[cfg(test)]
mod tests {
    use super::{
        ArchiveFamily, ArchiveStart, RAR13_SIGNATURE, find_archive_start,
        find_archive_start_reader, sfx_offset_of, sfx_offset_of_reader,
    };

    /// A minimal valid RAR4 main header (13 bytes): `HEAD_CRC(2) HEAD_TYPE(1)
    /// HEAD_FLAGS(2) HEAD_SIZE(2) …`, with a correct 16-bit HEAD_CRC so the
    /// detection probe accepts it.
    fn rar4_main_header() -> [u8; 13] {
        let mut header = [0u8; 13];
        header[2] = 0x73;
        header[5] = 0x0d;
        let crc = (crc32fast::hash(&header[2..]) & 0xffff) as u16;
        header[..2].copy_from_slice(&crc.to_le_bytes());
        header
    }

    /// A minimal valid RAR5 main-header block: CRC32, size vint, body (type 1,
    /// flags 0). The CRC covers the size vint and the body.
    fn rar5_main_header() -> Vec<u8> {
        let body = [0x01u8, 0x00];
        let size_vint = [0x02u8];
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(&size_vint);
        hasher.update(&body);
        let mut out = Vec::new();
        out.extend_from_slice(&hasher.finalize().to_le_bytes());
        out.extend_from_slice(&size_vint);
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn finds_a_bare_rar13_signature() {
        let found = find_archive_start(b"RE~^payload", 128).unwrap();
        assert_eq!(found.family, ArchiveFamily::Rar13To14);
        assert_eq!(found.offset, 0);
    }

    #[test]
    fn finds_sfx_prefixed_rar13_archive() {
        let found = find_archive_start(b"stub bytes RE~^payload", 128).unwrap();
        assert_eq!(found.family, ArchiveFamily::Rar13To14);
        assert_eq!(found.offset, 11);
    }

    #[test]
    fn strong_signature_wins_over_an_earlier_rar13_match() {
        let mut input = b"stub RE~^ bytes ".to_vec();
        input.extend_from_slice(super::RAR4_SIGNATURE);
        input.extend_from_slice(&rar4_main_header());
        let found = find_archive_start(&input, 128).unwrap();
        assert_eq!(found.family, ArchiveFamily::Rar15To40);
        assert_eq!(found.offset, 16);
    }

    /// A stub that embeds the signature bytes — our own `rar-sfx` links this
    /// crate, so its rodata contains them — must not be mistaken for the
    /// archive start; detection skips it for the real header that follows.
    #[test]
    fn skips_an_embedded_signature_that_does_not_start_an_archive() {
        let mut input = b"stub".to_vec();
        input.extend_from_slice(super::RAR5_SIGNATURE);
        input.extend_from_slice(b"garbage, not a block header");
        let real = input.len();
        input.extend_from_slice(super::RAR5_SIGNATURE);
        input.extend_from_slice(&rar5_main_header());
        let found = find_archive_start(&input, 128).unwrap();
        assert_eq!(found.family, ArchiveFamily::Rar5Plus);
        assert_eq!(found.offset, real);
    }

    /// The RAR4 counterpart of the check above: an embedded signature whose
    /// following bytes merely *look* like a main header (type 0x73, plausible
    /// size) but have a wrong HEAD_CRC must be skipped. The ppc64le `rar-sfx`
    /// release stub hit exactly this — the reader used to accept the bogus
    /// offset and `unrar t`/the stub then failed with a "RAR4 block type 0x73
    /// header" CRC mismatch.
    #[test]
    fn skips_an_embedded_rar4_signature_with_a_bogus_plausible_header() {
        let mut input = b"stub".to_vec();
        input.extend_from_slice(super::RAR4_SIGNATURE);
        // A fake "main header" that only passes a type + size heuristic: type
        // 0x73, size 13, but a HEAD_CRC that does not cover these bytes.
        let fake = [0x00u8, 0x00, 0x73, 0x00, 0x00, 0x0d, 0x00, 0, 0, 0, 0, 0, 0];
        input.extend_from_slice(&fake);
        let real = input.len();
        input.extend_from_slice(super::RAR4_SIGNATURE);
        input.extend_from_slice(&rar4_main_header());
        let found = find_archive_start(&input, 128).unwrap();
        assert_eq!(found.family, ArchiveFamily::Rar15To40);
        assert_eq!(found.offset, real);
    }

    /// A stub's rodata holds both strong signatures (the crate's constants sit
    /// next to each other), so detection must skip a bogus *RAR5* one for the
    /// real RAR4 archive behind it — not only a bogus RAR4 one. This is the
    /// family a caller like the CLI's `is_rar4_file` must see.
    #[test]
    fn skips_an_embedded_rar5_signature_before_a_real_rar4_archive() {
        let mut input = b"stub".to_vec();
        input.extend_from_slice(super::RAR5_SIGNATURE);
        input.extend_from_slice(&[0x41u8; 16]);
        let real = input.len();
        input.extend_from_slice(super::RAR4_SIGNATURE);
        input.extend_from_slice(&rar4_main_header());
        let found = find_archive_start(&input, 128).unwrap();
        assert_eq!(
            found,
            ArchiveStart {
                family: ArchiveFamily::Rar15To40,
                offset: real
            }
        );
    }

    /// `MHD_COMMENT` widens `HEAD_SIZE` to span the embedded comment, but the
    /// probe must still compute `HEAD_CRC` over only the fixed header — the
    /// coverage rule `envelope::header_crc_end` owns.
    #[test]
    fn accepts_a_comment_carrying_rar4_main_header_with_a_13_byte_crc() {
        let mut header = [0u8; 20];
        header[2] = 0x73;
        header[3..5].copy_from_slice(&super::RAR4_MHD_COMMENT.to_le_bytes());
        header[5..7].copy_from_slice(&20u16.to_le_bytes());
        let crc = (crc32fast::hash(&header[2..super::RAR4_MAIN_HEADER_SIZE]) & 0xffff) as u16;
        header[..2].copy_from_slice(&crc.to_le_bytes());
        let mut input = super::RAR4_SIGNATURE.to_vec();
        input.extend_from_slice(&header);
        assert!(super::rar4_main_header_starts(&input, 0));
    }

    /// The RAR 1.5.4-era `0xFFFF` "no CRC" sentinel is accepted, matching
    /// `read_envelope`, which skips the check for it.
    #[test]
    fn accepts_the_no_crc_sentinel_on_a_rar4_main_header() {
        let mut header = rar4_main_header();
        header[..2].copy_from_slice(&0xFFFFu16.to_le_bytes());
        let mut input = super::RAR4_SIGNATURE.to_vec();
        input.extend_from_slice(&header);
        assert!(super::rar4_main_header_starts(&input, 0));
    }

    #[test]
    fn scan_limit_bounds_sfx_detection() {
        let input = b"stub bytes RE~^payload";
        assert_eq!(find_archive_start(input, 10), None);
        let found = find_archive_start(input, 11).unwrap();
        assert_eq!(found.family, ArchiveFamily::Rar13To14);
        assert_eq!(found.offset, RAR13_SIGNATURE.len() + 7);
    }

    #[test]
    fn rejects_unknown_data() {
        assert_eq!(find_archive_start(b"not an archive", 128), None);
        assert_eq!(find_archive_start(b"", 128), None);
    }

    #[test]
    fn ignores_partial_signature_prefixes() {
        let mut input = b"RaRaRE~xRE~yRar!not-a-header".to_vec();
        let start = input.len();
        input.extend_from_slice(super::RAR5_SIGNATURE);
        input.extend_from_slice(&rar5_main_header());
        let expected = ArchiveStart {
            family: ArchiveFamily::Rar5Plus,
            offset: start,
        };
        assert_eq!(find_archive_start(&input, input.len()), Some(expected));
        assert_eq!(sfx_offset_of(&input), Some(start));
        assert_eq!(
            sfx_offset_of_reader(&mut std::io::Cursor::new(input.as_slice())).unwrap(),
            Some(start as u64)
        );
        assert_eq!(
            find_archive_start_reader(&mut std::io::Cursor::new(input.as_slice())).unwrap(),
            Some(expected)
        );
    }

    #[test]
    fn streaming_offset_matches_slice_scan() {
        let mut cases: Vec<(&str, Vec<u8>)> = Vec::new();
        let mut rar5 = super::RAR5_SIGNATURE.to_vec();
        rar5.extend_from_slice(&rar5_main_header());
        cases.push(("plain rar5", rar5));

        let mut boundary = vec![0u8; 1024 * 1024];
        boundary.extend_from_slice(super::RAR5_SIGNATURE);
        boundary.extend_from_slice(&rar5_main_header());
        cases.push(("rar5 on a chunk boundary", boundary));

        let mut comment_header = [0u8; 20];
        comment_header[2] = 0x73;
        comment_header[3..5].copy_from_slice(&super::RAR4_MHD_COMMENT.to_le_bytes());
        comment_header[5..7].copy_from_slice(&20u16.to_le_bytes());
        let crc =
            (crc32fast::hash(&comment_header[2..super::RAR4_MAIN_HEADER_SIZE]) & 0xffff) as u16;
        comment_header[..2].copy_from_slice(&crc.to_le_bytes());
        let mut rar4 = super::RAR4_SIGNATURE.to_vec();
        rar4.extend_from_slice(&comment_header);
        cases.push(("rar4 comment header", rar4));

        for (name, input) in cases {
            let expected = sfx_offset_of(&input).map(|offset| offset as u64);
            let actual = sfx_offset_of_reader(&mut std::io::Cursor::new(input.as_slice())).unwrap();
            assert_eq!(actual, expected, "{name}");
        }
    }

    #[test]
    fn streaming_start_scans_past_eight_mib() {
        let stub_len = super::SFX_SCAN_LIMIT + 4096;
        let mut input = vec![0u8; stub_len];
        input.extend_from_slice(super::RAR5_SIGNATURE);
        input.extend_from_slice(&rar5_main_header());
        let found = find_archive_start_reader(&mut std::io::Cursor::new(input.as_slice()))
            .unwrap()
            .unwrap();
        assert_eq!(found.family, ArchiveFamily::Rar5Plus);
        assert_eq!(found.offset, stub_len);
    }

    #[test]
    fn streaming_start_matches_slice_scan_fallbacks() {
        let mut invalid_strong = b"stub ".to_vec();
        invalid_strong.extend_from_slice(super::RAR4_SIGNATURE);
        invalid_strong.extend_from_slice(&[0u8; 4]);
        let cases = vec![
            b"RE~^payload".to_vec(),
            b"stub RE~^payload".to_vec(),
            invalid_strong,
            b"not an archive".to_vec(),
        ];
        for input in cases {
            let expected = find_archive_start(&input, input.len());
            let actual =
                find_archive_start_reader(&mut std::io::Cursor::new(input.as_slice())).unwrap();
            assert_eq!(actual, expected);
        }
    }
}
