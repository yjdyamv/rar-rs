//! Archive comment wire format: the RAR 3.0+ `CMT` NEWSUB block *and* the
//! legacy (`unp_ver < 29`) comment that lives inside the main header.
//!
//! WinRAR 6.23 places the NEWSUB block right after the first volume's main
//! header; the payload is either STORE bytes or a RAR29-LZSS stream (`method`
//! 0x31-0x35) and carries UTF-16LE (no BOM) when it holds characters
//! outside the single-byte range. The comment is read from the set's first
//! volume regardless of which part was opened.
//!
//! RAR 1.5/2.x had no NEWSUB block: the main header itself is longer
//! (`head_size` = 13 + comment block) and carries a nested `0x75` block whose
//! `method` is STORE or a RAR15 stream. Same content, different envelope.
//!
//! The *codec* lives here because it is RAR4 block serialization; locating
//! and decrypting the block inside an open archive is an engine operation
//! and stays in `archive::rar4_edit::comment`.

use std::io::{Read, Seek};

use crate::error::{RarError, RarResult};
use crate::format::dispatch::legacy_checksum::header_crc16;
use crate::format::rar4::{COMM_HEAD, LONG_BLOCK, NEWSUB_HEAD};

/// Header byte count of the legacy comment block (RAR 1.5/2.x): a nested
/// `0x75` header with no name, whose payload follows immediately. It sits
/// *inside* the main header, so the main header's `head_size` covers it.
pub(crate) const LEGACY_COMMENT_HEAD_SIZE: usize = 13;

/// Byte count of the fixed part of a main header, before any comment block.
pub(crate) const MAIN_HEAD_SIZE: usize = 13;

/// A legacy comment block parsed out of a (plaintext) main header.
pub(crate) struct LegacyComment<'a> {
    pub unp_ver: u8,
    pub method: u8,
    pub unpacked_size: usize,
    pub packed: &'a [u8],
}

/// Parse the comment block nested in `main_header` (`MHD_COMMENT` archives).
/// The slice must start at the main header's own first byte (the CRC) and may
/// extend past the header; `None` means "no comment block there".
///
/// Layout: `crc16, head_type 0x75, flags, head_size, unp_size, unp_ver,
/// method, comm_crc16` — 13 bytes, then the payload.
pub(crate) fn parse_legacy_comment(main_header: &[u8]) -> Option<LegacyComment<'_>> {
    let block = main_header.get(MAIN_HEAD_SIZE..)?;
    if block.len() < LEGACY_COMMENT_HEAD_SIZE || block[2] != COMM_HEAD {
        return None;
    }
    let head_size = usize::from(u16::from_le_bytes([block[5], block[6]]));
    if head_size < LEGACY_COMMENT_HEAD_SIZE || block.len() < head_size {
        return None;
    }
    Some(LegacyComment {
        unpacked_size: usize::from(u16::from_le_bytes([block[7], block[8]])),
        unp_ver: block[9],
        method: block[10],
        packed: &block[LEGACY_COMMENT_HEAD_SIZE..head_size],
    })
}

/// Build the legacy comment block for `text`. The caller appends it to the
/// main header and grows that header's `head_size`.
///
/// Both official pre-3.0 writers compress the comment with the container's
/// own codec and declare it as method 4 — WinRAR 1.5 Beta stores an
/// Unpack15 stream, WinRAR 2.00/2.90 an Unpack20 one, even when the packed
/// form ends up *longer* than the text. The shape matters: UnRAR 2.00 reads
/// a stored comment declared `unp_ver 15` as "Comment header broken", so the
/// payload has to follow the declared generation.
pub(crate) fn build_legacy_comment_block(text: &[u8], unp_ver: u8) -> RarResult<Vec<u8>> {
    if text.len() > usize::from(u16::MAX) {
        return Err(RarError::invalid_option(
            "comment too long for a legacy (unp_ver < 29) RAR4 archive",
        ));
    }
    let unp_ver = unp_ver.min(20);
    let packed = if unp_ver < 20 {
        crate::codec::legacy::rar15::encoder::unpack15_encode(text)?
    } else {
        crate::codec::legacy::rar20::encoder::unpack20_encode_auto(text)?
    };
    let head_size = LEGACY_COMMENT_HEAD_SIZE + packed.len();
    let head_size = u16::try_from(head_size).map_err(|_| {
        RarError::invalid_option("comment too long for a legacy (unp_ver < 29) RAR4 archive")
    })?;
    let unp_size = u16::try_from(text.len()).map_err(|_| {
        RarError::invalid_option("comment too long for a legacy (unp_ver < 29) RAR4 archive")
    })?;
    let mut block = Vec::with_capacity(usize::from(head_size));
    block.extend_from_slice(&[0u8, 0]); // header CRC, filled last
    block.push(COMM_HEAD);
    block.extend_from_slice(&0u16.to_le_bytes()); // flags: no LONG_BLOCK
    block.extend_from_slice(&head_size.to_le_bytes());
    block.extend_from_slice(&unp_size.to_le_bytes());
    block.push(unp_ver);
    block.push(crate::format::rar4::RAR4_METHOD_STORE + 4);
    block.extend_from_slice(&(crate::crc32::crc32(text) as u16).to_le_bytes());
    block.extend_from_slice(&packed);
    // The CRC covers only the fixed 11-byte block header (measured against
    // WinRAR 2.90: the payload is not part of it, unlike a FILE_HEAD).
    let crc = header_crc16(&block[2..LEGACY_COMMENT_HEAD_SIZE]);
    block[..2].copy_from_slice(&crc.to_le_bytes());
    Ok(block)
}

/// Decode a legacy comment block's payload to the stored comment bytes.
pub(crate) fn decode_legacy_comment(comment: &LegacyComment<'_>) -> RarResult<Vec<u8>> {
    use crate::format::rar4::RAR4_METHOD_STORE;
    if comment.method == RAR4_METHOD_STORE {
        return Ok(comment.packed.to_vec());
    }
    let mut cursor = std::io::Cursor::new(comment.packed);
    decode_comment_stream(
        &mut cursor,
        0,
        comment.packed.len() as u64,
        comment.method,
        comment.unp_ver,
        comment.unpacked_size,
    )
}

/// Encode comment text for storage, mirroring WinRAR 6.23's convention:
/// the CMT block's `attr` bit 0 marks a UTF-16LE payload (no BOM); pure
/// ASCII comments are stored as raw bytes with the bit clear.
/// Returns `(payload, is_utf16)`.
pub(crate) fn encode_comment_text(bytes: &[u8]) -> (Vec<u8>, bool) {
    if bytes.is_ascii() {
        return (bytes.to_vec(), false);
    }
    let text = String::from_utf8_lossy(bytes);
    let mut out = Vec::with_capacity(text.len() * 2);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    (out, true)
}

/// Trim the terminator WinRAR appends to every archive comment.
///
/// Both writers store the comment as a NUL-terminated string and declare the
/// padded length, so everything from the first NUL on is terminator plus
/// cipher/alignment padding. Dropping it is what makes `rar cw` print the
/// same bytes the official tool prints (it stops at the terminator), and it
/// keeps the AES data-area padding from leaking into the comment.
pub(crate) fn trim_comment_terminator(data: &[u8]) -> Vec<u8> {
    let end = data.iter().position(|&b| b == 0).unwrap_or(data.len());
    data[..end].to_vec()
}

/// Decode a comment payload back to UTF-8 bytes. The block's `attr` bit 0
/// (WinRAR's unicode marker) selects UTF-16LE decoding; otherwise valid
/// UTF-8 is kept as-is and an even-length non-UTF-8 payload falls back to
/// the UTF-16 heuristic (for writers that omit the marker).
pub(crate) fn decode_comment_payload(payload: &[u8], unicode: bool) -> Vec<u8> {
    if unicode {
        let (units, _) = payload.as_chunks::<2>();
        let units: Vec<u16> = units
            .iter()
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units).into_bytes();
    }
    if std::str::from_utf8(payload).is_ok() || !payload.len().is_multiple_of(2) {
        return payload.to_vec();
    }
    let (units, _) = payload.as_chunks::<2>();
    let units: Vec<u16> = units
        .iter()
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    if units.iter().any(|u| (0xD800..=0xDFFF).contains(u)) {
        return payload.to_vec();
    }
    String::from_utf16_lossy(&units).into_bytes()
}

/// `attr` bit marking a `CMT` block as a *member* comment: WinRAR (3.x/4.x)
/// writes `cf` comments as a `NEWSUB` `CMT` block placed right after the
/// member's data, with this bit set and `FHD_SOLID` in its flags. The
/// archive comment's block carries neither.
pub(crate) const MEMBER_COMMENT_ATTR: u32 = 0x8000_0000;

/// Whether a `CMT` header (as matched by [`comment_block_name_is_cmt`])
/// belongs to a member rather than to the archive.
pub(crate) fn comment_block_is_member(header: &[u8]) -> bool {
    header.len() >= 32
        && u32::from_le_bytes(header[28..32].try_into().unwrap()) & MEMBER_COMMENT_ATTR != 0
}

/// Build a `CMT` block for a *member* comment (`rar cf`), the official
/// RAR 3.x/4.x layout: the caller emits it right after the member's data.
/// Same envelope as the archive comment, plus the `FHD_SOLID` flag and
/// [`MEMBER_COMMENT_ATTR`] in `attr`, which is how WinRAR tells the two
/// apart (verified against 4.20). The payload is stored (method `0x30`),
/// which 3.93, 4.20 and 6.23 all display.
pub(crate) fn build_member_comment_block(
    payload: &[u8],
    unicode: bool,
    password: Option<&str>,
) -> RarResult<(Vec<u8>, Vec<u8>)> {
    build_cmt_block(payload, unicode, password, true)
}

/// Build a NEWSUB `CMT` block carrying `payload` uncompressed (method
/// STORE), shaped like WinRAR's comment block: a FILE_HEAD-form header
/// (32 fixed bytes + the 3-byte name `CMT`) followed by the payload.
/// `unicode` sets the comment's bit 0 of the attr field (WinRAR's marker
/// for a UTF-16LE payload). The header's `host_os` byte follows the writer's
/// platform, like a member header's: official rar on Linux stamps `3` there
/// and WinRAR on Windows `2`, and a Unix reader takes the attr word as a
/// mode through it.
///
/// `password` is `Some` for a header-encrypted (`-hp`) archive: WinRAR then
/// stores the comment data area as its own AES-128-CBC stream with a fresh
/// 8-byte salt written into the header tail and flagged with `FHD_SALT`
/// (the same shape as a `-p` member payload). Writing it in the clear leaks
/// the comment's text inside an archive whose point is hiding it.
///
/// Returns `(header, data_area)`: the caller header-encrypts the former when
/// the archive is `-hp` and appends the latter verbatim.
pub(crate) fn build_comment_block(
    payload: &[u8],
    unicode: bool,
    password: Option<&str>,
) -> RarResult<(Vec<u8>, Vec<u8>)> {
    build_cmt_block(payload, unicode, password, false)
}

/// Shared builder for the archive comment ([`build_comment_block`]) and the
/// member comment ([`build_member_comment_block`]): a `member` block adds
/// `FHD_SOLID` to its flags and [`MEMBER_COMMENT_ATTR`] to its attributes.
fn build_cmt_block(
    payload: &[u8],
    unicode: bool,
    password: Option<&str>,
    member: bool,
) -> RarResult<(Vec<u8>, Vec<u8>)> {
    use crate::format::rar4::{FHD_PASSWORD, FHD_SALT, FHD_SOLID};

    let mut salt = None;
    let mut data = payload.to_vec();
    if let Some(password) = password {
        let mut fresh = [0u8; 8];
        rand::fill(&mut fresh);
        // Zero-fill to the 16-byte block boundary, like an encrypted member.
        data.resize(
            crate::crypto::zero_padded_len(data.len() as u64) as usize,
            0,
        );
        let mut cipher = crate::crypto::Rar30Cipher::new(password.as_bytes(), Some(fresh))
            .map_err(|e| RarError::format(format!("RAR4 comment key setup: {e:?}")))?;
        cipher
            .encrypt_in_place(&mut data)
            .map_err(|e| RarError::format(format!("RAR4 comment encrypt: {e:?}")))?;
        salt = Some(fresh);
    }

    let head_size = 32u16 + 3 + if salt.is_some() { 8 } else { 0 };
    let mut block = Vec::with_capacity(head_size as usize);
    block.extend_from_slice(&[0u8, 0]); // header CRC, filled last
    block.push(NEWSUB_HEAD);
    let mut flags = LONG_BLOCK;
    if member {
        flags |= FHD_SOLID;
    }
    if salt.is_some() {
        flags |= FHD_PASSWORD | FHD_SALT;
    }
    block.extend_from_slice(&flags.to_le_bytes());
    block.extend_from_slice(&head_size.to_le_bytes());
    // PACKED covers the (padded) ciphertext; UNPACKED and FILE_CRC stay the
    // plaintext ones, exactly like an encrypted member header.
    block.extend_from_slice(&(data.len() as u32).to_le_bytes()); // packed
    block.extend_from_slice(&(payload.len() as u32).to_le_bytes()); // unpacked
    block.push(crate::platform::rar4_host_os()); // host_os: the writer's host
    block.extend_from_slice(&crate::crc32::crc32(payload).to_le_bytes()); // file_crc
    block.extend_from_slice(&0u32.to_le_bytes()); // file_time
    block.push(29); // unp_ver
    block.push(crate::format::rar4::RAR4_METHOD_STORE); // method
    block.extend_from_slice(&3u16.to_le_bytes()); // name_size
    let mut attr = u32::from(unicode); // bit 0 = UTF-16 payload
    if member {
        attr |= MEMBER_COMMENT_ATTR;
    }
    block.extend_from_slice(&attr.to_le_bytes());
    block.extend_from_slice(b"CMT");
    if let Some(salt) = salt {
        block.extend_from_slice(&salt);
    }
    // Header CRC16 covers the whole header body, salt included, like
    // WinRAR's block (whose payload follows the covered region).
    let crc = header_crc16(&block[2..head_size as usize]);
    block[..2].copy_from_slice(&crc.to_le_bytes());
    Ok((block, data))
}

/// Whether a (plaintext) NEWSUB header names the archive-comment block.
pub(crate) fn comment_block_name_is_cmt(header: &[u8]) -> bool {
    let ns = u16::from_le_bytes([header[26], header[27]]) as usize;
    header.get(32..32 + ns) == Some(b"CMT")
}

/// Decode a compressed comment payload through the shared RAR29 member
/// decoder (the payload is a plain single-chunk member stream). The packed
/// bytes are read straight from `stream` (which is left where the decoder
/// finished), so the surrounding archive is never buffered.
pub(crate) fn decode_comment_stream(
    stream: &mut (impl Read + Seek),
    data_start: u64,
    packed_size: u64,
    method: u8,
    unp_ver: u8,
    unpacked_size: usize,
) -> RarResult<Vec<u8>> {
    use crate::format::rar4::{MemberDecodeOptions, decode_member_bytes};
    use crate::model::{DataChunk, FileHeader};
    if !(0x31..=0x35).contains(&method) {
        return Err(RarError::format(
            "RAR4: unsupported comment compression method",
        ));
    }
    let hdr = FileHeader {
        unpacked_size: unpacked_size as u64,
        packed_size,
        comp_method: method.wrapping_sub(crate::format::rar4::RAR4_METHOD_STORE),
        data_offset: data_start,
        format_version: 4,
        unp_ver,
        ..Default::default()
    };
    let chunk = DataChunk {
        volume_index: 0,
        data_offset: data_start,
        packed_size,
        crc32_val: None,
        is_final: true,
        extra_data: Vec::new(),
    };
    decode_member_bytes(
        stream,
        &[],
        &[chunk],
        &hdr,
        MemberDecodeOptions {
            password: None,
            decoder: None,
            max_alloc_packed_bytes: 64 << 20,
            max_stream_packed_bytes: 64 << 20,
        },
    )
}
