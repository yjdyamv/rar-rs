//! Read-side parsing of RAR5 block/header envelopes and fields.

use std::io::{self, Read, Seek};

use crate::error::{RarError, RarResult};
use crate::format::dispatch::entry_view::RedirectSpec;
use crate::format::rar5::headers::locator::{LocatorField, parse_locator_record};
use crate::format::rar5::headers::{
    ArchiveHeader, BlockMeta, EndOfArchiveHeader, FileHeader, MAX_HEADER_SIZE, RawBlock, RawHeader,
};
use crate::format::rar5::{
    ARCHIVE_FLAG_VOLUME_NUM, BLOCK_FLAG_DATA_AREA, BLOCK_FLAG_EXTRA_DATA,
    BLOCK_TYPE_ARCHIVE_HEADER, BLOCK_TYPE_END_ARCHIVE, COMP_INFO_DICT_MASK, COMP_INFO_DICT_SHIFT,
    COMP_INFO_METHOD_MASK, COMP_INFO_METHOD_SHIFT, COMP_INFO_SOLID_BIT, COMP_INFO_VERSION_MASK,
    EXTRA_FILE_HASH, EXTRA_FILE_OWNER, EXTRA_FILE_REDIRECT, EXTRA_FILE_TIME, EXTRA_FILE_VERSION,
    EXTRA_SERVICE_SUBDATA, FILE_FLAG_CRC32, FILE_FLAG_DIRECTORY, FILE_FLAG_TIME_UNIX,
    FILE_FLAG_UNKNOWN_UNPACKED_SIZE, UNKNOWN_UNPACKED_SIZE,
};
#[cfg(test)]
use crate::format::rar5::{BLOCK_TYPE_FILE_HEADER, BLOCK_TYPE_SERVICE_HEADER};
use crate::vint;

/// Read one block header and verify its CRC32.
///
/// A block whose header CRC32 does not match is an error, even when its body
/// is readable: callers that must keep such a block (a salvage scan reporting
/// damage) use `read_block_tolerant` instead.
pub fn read_block<R: Read + Seek>(
    reader: &mut R,
    key: Option<&[u8; 32]>,
) -> RarResult<Option<BlockMeta>> {
    match read_block_inner(reader, key)? {
        Some((meta, None)) => Ok(Some(meta)),
        Some((meta, Some(computed))) => {
            Err(RarError::crc(meta.raw.header_crc, computed, "block header"))
        }
        None => Ok(None),
    }
}

/// Read one block header, preferring structure over checksums: a header whose
/// CRC32 does not match but whose body still parses comes back with
/// [`BlockMeta::damaged`] set instead of failing.
///
/// This is the salvage path. RAR5 headers are small, self-describing and
/// contiguous, so a single flipped bit in a file header (`name`, `CRC32`
/// field, sizes) is far more likely to be corruption than a lost member:
/// WinRAR reports it (`<name> - the file header is corrupt`, exit 3) and keeps
/// listing/extracting the members on both sides, and the member's data area
/// usually still reads back intact. Dropping the block instead would silently
/// lose the member. A header whose body does not parse is still an error (or,
/// for the walker, a resync point).
pub(crate) fn read_block_tolerant<R: Read + Seek>(
    reader: &mut R,
    key: Option<&[u8; 32]>,
) -> RarResult<Option<BlockMeta>> {
    Ok(read_block_inner(reader, key)?.map(|(meta, _)| meta))
}

/// The one block reader: returns the parsed block plus the CRC32 that was
/// computed for it when that differs from the stored one (`None` when they
/// match), so the strict wrapper can still report a CRC error.
fn read_block_inner<R: Read + Seek>(
    reader: &mut R,
    key: Option<&[u8; 32]>,
) -> RarResult<Option<(BlockMeta, Option<u32>)>> {
    let block_start = reader.stream_position()?;
    let header = match key {
        Some(key) => match read_encrypted_header(reader, key)? {
            Some(h) => h,
            None => return Ok(None),
        },
        None => match read_plain_header(reader)? {
            Some(h) => h,
            None => return Ok(None),
        },
    };

    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&header.vint_bytes);
    hasher.update(&header.body);
    let computed = hasher.finalize();
    let mismatch = (computed != header.stored_crc).then_some(computed);

    let (block_type, flags, data_size) = match parse_block_fields(&header.body) {
        Ok(fields) => fields,
        Err(error) => {
            // A body that does not parse cannot be salvaged; when the CRC
            // failed too, that is the more useful diagnosis.
            return match mismatch {
                Some(computed) => Err(RarError::crc(header.stored_crc, computed, "block header")),
                None => Err(error),
            };
        }
    };
    let data_offset = reader.stream_position()?;
    let data_end = data_offset
        .checked_add(data_size)
        .ok_or_else(|| RarError::format("block data offset overflows u64"))?;
    let raw = RawBlock {
        header_crc: header.stored_crc,
        header_data: header.body,
        data_size,
        data_offset,
        block_type,
        flags,
    };
    Ok(Some((
        BlockMeta {
            block_type,
            flags,
            block_start,
            data_offset,
            data_end,
            header_bytes: header.on_disk,
            hsize_vint_len: header.vint_bytes.len(),
            damaged: mismatch.is_some(),
            raw,
        },
        mismatch,
    )))
}

/// Scan forward from `start` for the next structurally valid *plaintext* block
/// header. Salvage uses this to resync past a corrupt block: each offset is
/// cheaply pre-filtered (plausible size vint, known block type, header fits
/// the file) before the full header is read and its CRC verified, so a corrupt
/// region costs a few bytes of reads per offset instead of a full (up to
/// 2 MiB) body read. Returns `Ok(None)` at EOF; on success the reader is left
/// just past the header, like [`read_block`].
pub(crate) fn resync_plain_block<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    file_len: u64,
) -> RarResult<Option<BlockMeta>> {
    let mut pos = start;
    while pos < file_len {
        reader.seek(io::SeekFrom::Start(pos))?;
        if plain_block_candidate(reader, pos, file_len)? {
            match read_block(reader, None) {
                Ok(Some(meta)) => return Ok(Some(meta)),
                Ok(None) => return Ok(None),
                Err(RarError::Io(e)) => return Err(RarError::Io(e)),
                // Structurally plausible but not a real block (CRC failed):
                // keep scanning.
                Err(_) => {}
            }
        }
        pos += 1;
    }
    Ok(None)
}

/// Cheap pre-filter for [`resync_plain_block`]: the bytes at `pos` could start
/// a plaintext block. Reads a few bytes and restores the position, so the
/// authoritative [`read_block`] still begins at `pos`.
fn plain_block_candidate<R: Read + Seek>(
    reader: &mut R,
    pos: u64,
    file_len: u64,
) -> RarResult<bool> {
    /// A vint plus how many bytes it took, or `None` if malformed/truncated.
    fn read_vint<R: Read>(reader: &mut R) -> Option<(u64, u64)> {
        let mut bytes = Vec::with_capacity(2);
        loop {
            let mut b = [0u8; 1];
            reader.read_exact(&mut b).ok()?;
            bytes.push(b[0]);
            if b[0] & 0x80 == 0 {
                let (value, _) = vint::decode_from_slice(&bytes, 0).ok()?;
                return Some((value, bytes.len() as u64));
            }
            if bytes.len() == 10 {
                return None;
            }
        }
    }

    let plausible = (|| {
        let mut crc = [0u8; 4];
        reader.read_exact(&mut crc).ok()?;
        let (hsize, vint_len) = read_vint(reader)?;
        if hsize == 0 || hsize > MAX_HEADER_SIZE {
            return Some(false);
        }
        let (block_type, _) = read_vint(reader)?;
        // Known RAR5 block types: 1 main, 2 file, 3 service, 4 encryption, 5 end.
        let known = (BLOCK_TYPE_ARCHIVE_HEADER..=BLOCK_TYPE_END_ARCHIVE).contains(&block_type);
        // The size vint counts the body (`hsize`), which holds the type vint.
        let total = 4u64.checked_add(vint_len)?.checked_add(hsize)?;
        Some(known && pos.checked_add(total).is_some_and(|end| end <= file_len))
    })();
    reader.seek(io::SeekFrom::Start(pos))?;
    Ok(plausible.unwrap_or(false))
}

/// Walks a RAR5 block sequence within one file, advancing past each block's
/// data area and stopping at the end block or a declared area that runs past
/// the file. The key is fixed for the walk: single-file walks read one
/// header-encrypted stream, never a mix.
pub(crate) struct BlockCursor {
    file_len: u64,
    key: Option<[u8; 32]>,
    done: bool,
}

impl BlockCursor {
    pub(crate) fn new(file_len: u64, key: Option<[u8; 32]>) -> Self {
        Self {
            file_len,
            key,
            done: false,
        }
    }

    /// Next block, or `None` after the end block (returned once), a data area
    /// that runs past `file_len`, or EOF. On `Some`, `reader` is left past
    /// the block's data area, at the next block.
    pub(crate) fn next<R: Read + Seek>(&mut self, reader: &mut R) -> RarResult<Option<BlockMeta>> {
        if self.done {
            return Ok(None);
        }
        let Some(meta) = read_block(reader, self.key.as_ref())? else {
            self.done = true;
            return Ok(None);
        };
        if meta.block_type == BLOCK_TYPE_END_ARCHIVE {
            self.done = true;
            return Ok(Some(meta));
        }
        if meta.raw.data_size > 0
            && !crate::format::dispatch::seek_past_data_area(reader, meta.data_end, self.file_len)?
        {
            self.done = true;
        }
        Ok(Some(meta))
    }
}

fn read_plain_header<R: Read>(reader: &mut R) -> RarResult<Option<RawHeader>> {
    let mut crc_buf = [0u8; 4];
    match reader.read_exact(&mut crc_buf[..1]) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    reader.read_exact(&mut crc_buf[1..]).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            RarError::format("truncated plaintext header CRC")
        } else {
            e.into()
        }
    })?;
    let stored_crc = u32::from_le_bytes(crc_buf);

    let mut vint_bytes = Vec::with_capacity(2);
    let hsize = loop {
        let mut b = [0u8; 1];
        reader.read_exact(&mut b).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                RarError::format("truncated plaintext header size vint")
            } else {
                e.into()
            }
        })?;
        vint_bytes.push(b[0]);
        if b[0] & 0x80 == 0 {
            break vint::decode_from_slice(&vint_bytes, 0)
                .map_err(|e| RarError::format(format!("bad vint: {e}")))?
                .0;
        }
        if vint_bytes.len() == 10 {
            return Err(RarError::format(
                "plaintext header size vint exceeds 10 bytes",
            ));
        }
    };
    if hsize == 0 || hsize > MAX_HEADER_SIZE {
        return Err(RarError::format(format!(
            "implausible header size: {hsize}"
        )));
    }

    let hsize = usize::try_from(hsize)
        .map_err(|_| RarError::format("header size overflows host address space"))?;
    let mut body = vec![0u8; hsize];
    reader.read_exact(&mut body).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            RarError::format("truncated plaintext header body")
        } else {
            e.into()
        }
    })?;

    let capacity = 4usize
        .checked_add(vint_bytes.len())
        .and_then(|n| n.checked_add(body.len()))
        .ok_or_else(|| RarError::format("plaintext header size overflows usize"))?;
    let mut on_disk = Vec::with_capacity(capacity);
    on_disk.extend_from_slice(&crc_buf);
    on_disk.extend_from_slice(&vint_bytes);
    on_disk.extend_from_slice(&body);
    Ok(Some(RawHeader {
        stored_crc,
        vint_bytes,
        body,
        on_disk,
    }))
}

fn read_encrypted_header<R: Read>(reader: &mut R, key: &[u8; 32]) -> RarResult<Option<RawHeader>> {
    let mut iv = [0u8; crate::crypto::ENCR_IV_SIZE];
    match reader.read_exact(&mut iv[..1]) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    reader.read_exact(&mut iv[1..]).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            RarError::format("truncated encrypted header IV")
        } else {
            e.into()
        }
    })?;

    let mut first_ct = [0u8; 16];
    reader.read_exact(&mut first_ct)?;
    let first_pt = crate::crypto::decrypt_data(&first_ct, key, &iv)?;
    let (stored_crc, vint_len, hsize) = {
        let stored_crc = u32::from_le_bytes(first_pt[..4].try_into().unwrap());
        let (hsize, vint_len) = vint::decode_from_slice(&first_pt, 4)
            .map_err(|e| RarError::format(format!("encrypted block vint: {e}")))?;
        (stored_crc, vint_len, hsize)
    };
    if hsize == 0 || hsize > MAX_HEADER_SIZE {
        return Err(RarError::format(format!(
            "implausible encrypted header size: {hsize}"
        )));
    }

    // Total raw bytes = CRC(4) + vint + body, padded to 16 bytes.
    let hsize = usize::try_from(hsize)
        .map_err(|_| RarError::format("encrypted header size overflows host address space"))?;
    let total_raw = 4usize
        .checked_add(vint_len)
        .and_then(|n| n.checked_add(hsize))
        .ok_or_else(|| RarError::format("encrypted header size overflows usize"))?;
    let enc_size = total_raw
        .checked_add(15)
        .map(|n| n / 16 * 16)
        .ok_or_else(|| RarError::format("encrypted header padding overflows usize"))?;
    let mut full_ct = vec![0u8; enc_size];
    full_ct[..16].copy_from_slice(&first_ct);
    if enc_size > 16 {
        reader.read_exact(&mut full_ct[16..])?;
    }
    let full_pt = crate::crypto::decrypt_data(&full_ct, key, &iv)?;

    let body_start = 4usize
        .checked_add(vint_len)
        .ok_or_else(|| RarError::format("encrypted header offset overflows usize"))?;
    if total_raw > full_pt.len() || body_start > total_raw {
        return Err(RarError::format("truncated encrypted header plaintext"));
    }
    let vint_bytes = full_pt[4..body_start].to_vec();
    let body = full_pt[body_start..total_raw].to_vec();
    let on_disk_capacity = 16usize
        .checked_add(enc_size)
        .ok_or_else(|| RarError::format("encrypted header size overflows usize"))?;
    let mut on_disk = Vec::with_capacity(on_disk_capacity);
    on_disk.extend_from_slice(&iv);
    on_disk.extend_from_slice(&full_ct);
    Ok(Some(RawHeader {
        stored_crc,
        vint_bytes,
        body,
        on_disk,
    }))
}

/// The fields every block header starts with, in order: type, flags, and the
/// optional extra-area and data-area sizes.
struct BlockFieldHeader {
    block_type: u64,
    flags: u64,
    /// Size of the data area; zero when the block has none.
    data_size: u64,
    /// Where the per-type fields start.
    body_offset: usize,
}

/// Read the header fields shared by every block type (the fields after the
/// header size vint).
///
/// `label` only prefixes the error message ("block", "service block") — the
/// layout is the same for all of them, which is the point of doing it once.
fn read_block_field_header(body: &[u8], label: &str) -> RarResult<BlockFieldHeader> {
    let mut offset = 0usize;
    let (block_type, n) = vint::decode_from_slice(body, offset)
        .map_err(|e| RarError::format(format!("{label} type: {e}")))?;
    offset += n;
    let (flags, n) = vint::decode_from_slice(body, offset)
        .map_err(|e| RarError::format(format!("{label} flags: {e}")))?;
    offset += n;
    if flags & BLOCK_FLAG_EXTRA_DATA != 0 {
        let (_, n) = vint::decode_from_slice(body, offset)
            .map_err(|e| RarError::format(format!("{label} extra size: {e}")))?;
        offset += n;
    }
    let mut data_size = 0u64;
    if flags & BLOCK_FLAG_DATA_AREA != 0 {
        let (v, n) = vint::decode_from_slice(body, offset)
            .map_err(|e| RarError::format(format!("{label} data size: {e}")))?;
        data_size = v;
        offset += n;
    }
    Ok(BlockFieldHeader {
        block_type,
        flags,
        data_size,
        body_offset: offset,
    })
}

/// Parse block type, flags and data size out of a plaintext header body.
fn parse_block_fields(body: &[u8]) -> RarResult<(u64, u64, u64)> {
    let fields = read_block_field_header(body, "block")?;
    Ok((fields.block_type, fields.flags, fields.data_size))
}

impl ArchiveHeader {
    /// Parse from a [`RawBlock`].
    pub fn from_raw(raw: &RawBlock) -> RarResult<Self> {
        let data = &raw.header_data;
        let mut offset = 0;

        let (_, n) =
            vint::decode_from_slice(data, offset).map_err(|e| RarError::Format(e.to_string()))?;
        offset += n;
        let (block_flags, n) =
            vint::decode_from_slice(data, offset).map_err(|e| RarError::Format(e.to_string()))?;
        offset += n;

        let mut extra_size = 0u64;
        if block_flags & BLOCK_FLAG_EXTRA_DATA != 0 {
            let (v, n) = vint::decode_from_slice(data, offset)
                .map_err(|e| RarError::Format(e.to_string()))?;
            extra_size = v;
            offset += n;
        }

        let (arch_flags, n) =
            vint::decode_from_slice(data, offset).map_err(|e| RarError::Format(e.to_string()))?;
        offset += n;

        // Volume number follows arch_flags when ARCHIVE_FLAG_VOLUME_NUM is set
        let volume_number = if arch_flags & ARCHIVE_FLAG_VOLUME_NUM != 0 {
            let (v, n) = vint::decode_from_slice(data, offset)
                .map_err(|e| RarError::Format(e.to_string()))?;
            offset += n;
            Some(v)
        } else {
            None
        };

        let extra_data = if extra_size > 0 {
            let extra_size = usize::try_from(extra_size)
                .map_err(|_| RarError::format("archive extra size overflows host address space"))?;
            let end = offset
                .checked_add(extra_size)
                .ok_or_else(|| RarError::format("archive extra size overflows usize"))?;
            if end > data.len() {
                return Err(RarError::format("truncated archive extra area"));
            }
            data[offset..end].to_vec()
        } else {
            Vec::new()
        };

        let (original_name, original_time) =
            crate::format::rar5::headers::parse_archive_metadata(&extra_data);

        Ok(ArchiveHeader {
            flags: arch_flags,
            extra_data,
            volume_number,
            original_name,
            original_time,
        })
    }
}

impl FileHeader {
    /// Parse from a [`RawBlock`] with the given stream position.
    pub fn from_raw(raw: &RawBlock, stream_pos: u64) -> RarResult<Self> {
        let data = &raw.header_data;
        let mut offset = 0;

        let (_, n) =
            vint::decode_from_slice(data, offset).map_err(|e| RarError::Format(e.to_string()))?;
        offset += n;
        let (block_flags, n) =
            vint::decode_from_slice(data, offset).map_err(|e| RarError::Format(e.to_string()))?;
        offset += n;

        let mut extra_size = 0u64;
        let mut data_size = 0u64;
        if block_flags & BLOCK_FLAG_EXTRA_DATA != 0 {
            let (v, n) = vint::decode_from_slice(data, offset)
                .map_err(|e| RarError::Format(e.to_string()))?;
            extra_size = v;
            offset += n;
        }
        if block_flags & BLOCK_FLAG_DATA_AREA != 0 {
            let (v, n) = vint::decode_from_slice(data, offset)
                .map_err(|e| RarError::Format(e.to_string()))?;
            data_size = v;
            offset += n;
        }

        let (file_flags, n) =
            vint::decode_from_slice(data, offset).map_err(|e| RarError::Format(e.to_string()))?;
        offset += n;
        let (unpacked_size, n) =
            vint::decode_from_slice(data, offset).map_err(|e| RarError::Format(e.to_string()))?;
        offset += n;
        let (attributes, n) =
            vint::decode_from_slice(data, offset).map_err(|e| RarError::Format(e.to_string()))?;
        offset += n;

        let mut mtime = 0u32;
        if file_flags & FILE_FLAG_TIME_UNIX != 0 {
            let end = offset
                .checked_add(4)
                .ok_or_else(|| RarError::format("mtime offset overflows usize"))?;
            if end > data.len() {
                return Err(RarError::format("truncated mtime"));
            }
            mtime = u32::from_le_bytes(data[offset..end].try_into().unwrap());
            offset = end;
        }

        let mut crc32_val = None;
        if file_flags & FILE_FLAG_CRC32 != 0 {
            let end = offset
                .checked_add(4)
                .ok_or_else(|| RarError::format("CRC32 offset overflows usize"))?;
            if end > data.len() {
                return Err(RarError::format("truncated CRC32"));
            }
            crc32_val = Some(u32::from_le_bytes(data[offset..end].try_into().unwrap()));
            offset = end;
        }

        let (comp_info, n) =
            vint::decode_from_slice(data, offset).map_err(|e| RarError::Format(e.to_string()))?;
        offset += n;
        let comp_version = (comp_info & COMP_INFO_VERSION_MASK) as u8;
        let comp_solid = comp_info & COMP_INFO_SOLID_BIT != 0;
        let comp_method = ((comp_info & COMP_INFO_METHOD_MASK) >> COMP_INFO_METHOD_SHIFT) as u8;
        let comp_dict_size = ((comp_info & COMP_INFO_DICT_MASK) >> COMP_INFO_DICT_SHIFT) as u8;
        // RAR7 (compression version 1): dictionary = 128 KiB << (5-bit
        // field at bits 10-14), plus a 1/32 increment from bits 15-19
        // (up to 126 GiB, non-power-of-two allowed).
        let dict_size_bytes = if comp_version == 1 {
            let base = 0x20000u64 << ((comp_info >> 10) & 0x1F);
            let inc = (comp_info >> 15) & 0x1F;
            Some(base + base / 32 * inc)
        } else {
            None
        };

        let (host_os, n) =
            vint::decode_from_slice(data, offset).map_err(|e| RarError::Format(e.to_string()))?;
        offset += n;
        let (name_len, n) =
            vint::decode_from_slice(data, offset).map_err(|e| RarError::Format(e.to_string()))?;
        offset += n;

        let name_len = usize::try_from(name_len)
            .map_err(|_| RarError::format("file name length overflows host address space"))?;
        let name_end = offset
            .checked_add(name_len)
            .ok_or_else(|| RarError::format("file name length overflows usize"))?;
        if name_end > data.len() {
            return Err(RarError::format("truncated file name"));
        }
        let name = String::from_utf8_lossy(&data[offset..name_end]).into_owned();
        offset = name_end;

        let extra_data = if extra_size > 0 {
            let extra_size = usize::try_from(extra_size)
                .map_err(|_| RarError::format("file extra size overflows host address space"))?;
            let end = offset
                .checked_add(extra_size)
                .ok_or_else(|| RarError::format("file extra size overflows usize"))?;
            if end > data.len() {
                return Err(RarError::format("truncated file extra area"));
            }
            data[offset..end].to_vec()
        } else {
            Vec::new()
        };

        let is_directory = file_flags & FILE_FLAG_DIRECTORY != 0;
        let (hash_type, hash_value) = parse_hash_record(&extra_data)?;
        let (mtime_override, mtime_ns, ctime, atime, owner, group, version) =
            parse_extra_records(&extra_data);

        Ok(FileHeader {
            name,
            unpacked_size: if file_flags & FILE_FLAG_UNKNOWN_UNPACKED_SIZE != 0 {
                UNKNOWN_UNPACKED_SIZE
            } else {
                unpacked_size
            },
            packed_size: data_size,
            attributes,
            mtime: mtime_override
                .map(|s| u32::try_from(s).unwrap_or(u32::MAX))
                .unwrap_or(mtime),
            crc32_val,
            hash_type,
            hash_value,
            comp_method,
            comp_version,
            comp_solid,
            comp_dict_size,
            host_os,
            flags: block_flags,
            file_flags,
            extra_data,
            is_directory,
            data_offset: stream_pos,
            format_version: 5,
            dict_size_bytes,
            mtime_ns,
            ctime,
            atime,
            owner,
            group,
            version,
            unp_ver: 0,
            salt: None,
            legacy_head_crc: None,
            comment: None,
        })
    }
}

/// Parse the extra-area records that carry member metadata: nanosecond
/// modification time (`EXTRA_FILE_TIME`), owner/group names
/// (`EXTRA_FILE_OWNER`) and the file version (`EXTRA_FILE_VERSION`).
#[allow(clippy::type_complexity)]
fn parse_extra_records(
    extra_data: &[u8],
) -> (
    Option<u64>,
    Option<u32>,
    Option<(i64, u32)>,
    Option<(i64, u32)>,
    Option<String>,
    Option<String>,
    Option<u64>,
) {
    let mut mtime_override = None;
    let mut mtime_ns = None;
    let mut ctime = None;
    let mut atime = None;
    let mut owner = None;
    let mut group = None;
    let mut version = None;
    let mut offset = 0usize;
    while offset < extra_data.len() {
        let (rec_size, n) = match vint::decode_from_slice(extra_data, offset) {
            Ok(v) => v,
            Err(_) => break,
        };
        offset += n;
        let rec_size = match usize::try_from(rec_size) {
            Ok(size) => size,
            Err(_) => break,
        };
        let rec_end = match offset.checked_add(rec_size) {
            Some(end) if end <= extra_data.len() => end,
            _ => break,
        };
        let (rec_type, tn) = match vint::decode_from_slice(extra_data, offset) {
            Ok(v) => v,
            Err(_) => break,
        };
        let body_start = match offset.checked_add(tn) {
            Some(start) if start <= rec_end => start,
            _ => break,
        };
        match rec_type {
            EXTRA_FILE_TIME => {
                // FILE_TIME (HTIME): [flags vint][per present time: 4-byte
                // unix seconds or 8-byte FILETIME][if UNIX_NS: same order,
                // 4-byte nanosecond fields]. Flag bits: 0x01 unix format,
                // 0x02 mtime, 0x04 ctime, 0x08 atime, 0x10 unix ns.
                let mut p = body_start;
                let (flags, fl) = match vint::decode_from_slice(extra_data, p) {
                    Ok(v) => v,
                    Err(_) => break,
                };
                p += fl;
                let unix_format = flags & 0x0001 != 0;
                let have = [
                    flags & 0x0002 != 0, // mtime
                    flags & 0x0004 != 0, // ctime
                    flags & 0x0008 != 0, // atime
                ];
                let mut secs = [0i64; 3];
                let mut nss = [0u32; 3];
                for (i, present) in have.iter().enumerate() {
                    if !*present {
                        continue;
                    }
                    if unix_format {
                        if p + 4 > rec_end {
                            break;
                        }
                        secs[i] =
                            i64::from(u32::from_le_bytes(extra_data[p..p + 4].try_into().unwrap()));
                        p += 4;
                    } else {
                        if p + 8 > rec_end {
                            break;
                        }
                        // FILETIME: 100 ns units since 1601-01-01; the
                        // sub-second remainder becomes the nanosecond field.
                        let ft = u64::from_le_bytes(extra_data[p..p + 8].try_into().unwrap());
                        (secs[i], nss[i]) = filetime_to_unix_parts(ft);
                        p += 8;
                    }
                }
                if unix_format && flags & 0x0010 != 0 {
                    for (i, present) in have.iter().enumerate() {
                        if !*present {
                            continue;
                        }
                        if p + 4 > rec_end {
                            break;
                        }
                        let ns = u32::from_le_bytes(extra_data[p..p + 4].try_into().unwrap())
                            & 0x3fff_ffff;
                        nss[i] = if ns < 1_000_000_000 { ns } else { 0 };
                        p += 4;
                    }
                }
                if have[0] {
                    // The 4-byte header field stays unsigned; the signed
                    // pre-1970 RAR5 mtime is carried by `SignedFileTimes`.
                    mtime_override = Some(u64::try_from(secs[0]).unwrap_or(0));
                    if secs[0] > 0 || nss[0] > 0 {
                        mtime_ns = Some(nss[0]);
                    }
                }
                if have[1] {
                    ctime = Some((secs[1], nss[1]));
                }
                if have[2] {
                    atime = Some((secs[2], nss[2]));
                }
            }
            EXTRA_FILE_OWNER => {
                // [flags][owner len][owner][group len][group]
                let mut p = body_start;
                let (flags, fl) = match vint::decode_from_slice(extra_data, p) {
                    Ok(v) => v,
                    Err(_) => break,
                };
                p += fl;
                if flags & 0x0001 != 0 {
                    if let Some((name, np)) = read_extra_name(extra_data, p, rec_end) {
                        owner = Some(name);
                        p = np;
                    } else {
                        break;
                    }
                }
                if flags & 0x0002 != 0
                    && let Some((name, _)) = read_extra_name(extra_data, p, rec_end)
                {
                    group = Some(name);
                }
            }
            EXTRA_FILE_VERSION => {
                // `[flags vint][version vint]`: the flags are reserved and
                // ignored (libarchive's `parse_file_extra_version` reads and
                // discards them the same way). Reading the first vint as the
                // version silently reported every old version as 0.
                if let Ok((_, fl)) = vint::decode_from_slice(extra_data, body_start)
                    && let Ok((v, _)) = vint::decode_from_slice(extra_data, body_start + fl)
                {
                    version = Some(v);
                }
            }
            _ => {}
        }
        offset = rec_end;
    }
    (
        mtime_override,
        mtime_ns,
        ctime,
        atime,
        owner,
        group,
        version,
    )
}

/// Signed view of the RAR5 `EXTRA_FILE_TIME` record. RAR5's Windows form
/// stores FILETIME values since 1601, so a pre-1970 timestamp is a valid
/// negative Unix second count. `FileHeader.mtime` stays unsigned, so the
/// accessors use this view for the mtime; ctime/atime are stored signed in
/// `FileHeader` directly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SignedFileTimes {
    pub mtime: Option<(i64, u32)>,
    pub ctime: Option<(i64, u32)>,
    pub atime: Option<(i64, u32)>,
}

/// Convert Windows FILETIME ticks (100 ns since 1601-01-01) to signed Unix
/// seconds and nanoseconds.
fn filetime_to_unix_parts(ft: u64) -> (i64, u32) {
    const EPOCH_DELTA_SECS: i64 = 11_644_473_600;
    let secs = i64::try_from(ft / 10_000_000).unwrap_or(i64::MAX) - EPOCH_DELTA_SECS;
    #[allow(clippy::cast_possible_truncation)]
    let ns = ((ft % 10_000_000) * 100) as u32;
    (secs, ns)
}

/// Parse the RAR5 FILE_TIME record with signed seconds. Returns `None` when
/// the member has no FILE_TIME record or the record is malformed.
pub(crate) fn signed_file_times(extra_data: &[u8]) -> Option<SignedFileTimes> {
    let record = extra_records(extra_data).find(|record| record.record_type == EXTRA_FILE_TIME)?;
    let body = record.body;
    let mut p = 0usize;
    let (flags, fl) = vint::decode_from_slice(body, p).ok()?;
    p += fl;
    let unix_format = flags & 0x0001 != 0;
    let have = [
        flags & 0x0002 != 0,
        flags & 0x0004 != 0,
        flags & 0x0008 != 0,
    ];
    let mut secs = [0i64; 3];
    let mut nss = [0u32; 3];
    for (i, present) in have.iter().enumerate() {
        if !*present {
            continue;
        }
        if unix_format {
            if p + 4 > body.len() {
                return None;
            }
            secs[i] = i64::from(u32::from_le_bytes(body[p..p + 4].try_into().unwrap()));
            p += 4;
        } else {
            if p + 8 > body.len() {
                return None;
            }
            let ft = u64::from_le_bytes(body[p..p + 8].try_into().unwrap());
            (secs[i], nss[i]) = filetime_to_unix_parts(ft);
            p += 8;
        }
    }
    if unix_format && flags & 0x0010 != 0 {
        for (i, present) in have.iter().enumerate() {
            if !*present {
                continue;
            }
            if p + 4 > body.len() {
                return None;
            }
            let ns = u32::from_le_bytes(body[p..p + 4].try_into().unwrap()) & 0x3fff_ffff;
            nss[i] = if ns < 1_000_000_000 { ns } else { 0 };
            p += 4;
        }
    }
    Some(SignedFileTimes {
        mtime: have[0].then_some((secs[0], nss[0])),
        ctime: have[1].then_some((secs[1], nss[1])),
        atime: have[2].then_some((secs[2], nss[2])),
    })
}

/// One well-formed record from a RAR5 extra area.
pub(crate) struct ExtraRecord<'a> {
    pub record_type: u64,
    /// Exact record bytes: size vint + type vint + body.
    pub raw: &'a [u8],
    /// Payload after the type vint, up to the record end.
    pub body: &'a [u8],
}

/// Iterator over the well-formed records in an extra area.
///
/// The walk is forgiving like the reference reader: a malformed or truncated
/// trailing record stops the iterator. `record_size` counts the type vint and
/// everything after it.
pub(crate) struct ExtraRecordIter<'a> {
    extra: &'a [u8],
    offset: usize,
}

impl<'a> Iterator for ExtraRecordIter<'a> {
    type Item = ExtraRecord<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.offset >= self.extra.len() {
            return None;
        }
        let record_start = self.offset;
        let (rec_size, size_len) = vint::decode_from_slice(self.extra, record_start).ok()?;
        let type_start = record_start.checked_add(size_len)?;
        let rec_size = usize::try_from(rec_size).ok()?;
        let rec_end = type_start.checked_add(rec_size)?;
        if rec_end > self.extra.len() {
            return None;
        }
        let (record_type, type_len) =
            vint::decode_from_slice(&self.extra[..rec_end], type_start).ok()?;
        let body_start = type_start.checked_add(type_len)?;
        if body_start > rec_end {
            return None;
        }
        self.offset = rec_end;
        Some(ExtraRecord {
            record_type,
            raw: &self.extra[record_start..rec_end],
            body: &self.extra[body_start..rec_end],
        })
    }
}

/// Walk the well-formed extra records in `extra`.
pub(crate) fn extra_records(extra: &[u8]) -> ExtraRecordIter<'_> {
    ExtraRecordIter { extra, offset: 0 }
}

/// Copy the extra-area records whose type is not in `skip`, preserving the
/// original record bytes and order. The walk is the same forgiving one
/// [`parse_extra_records`] uses: malformed trailing bytes are dropped, so a
/// record the parser would not have seen is not copied either.
pub(crate) fn retain_extra_records(extra_data: &[u8], skip: &[u64]) -> Vec<u8> {
    let mut kept = Vec::new();
    for record in extra_records(extra_data) {
        if !skip.contains(&record.record_type) {
            kept.extend_from_slice(record.raw);
        }
    }
    kept
}

/// Extract the extra area of a block body (`[type][flags][extra_size?]
/// [data_size?][...][name][extra at end]`): the last `extra_size` bytes,
/// like the reference reader does.
pub(crate) fn block_extra_area(body: &[u8]) -> RarResult<Vec<u8>> {
    let mut offset = 0usize;
    let (_, n) = vint::decode_from_slice(body, offset)
        .map_err(|e| RarError::format(format!("block type: {e}")))?;
    offset += n;
    let (flags, n) = vint::decode_from_slice(body, offset)
        .map_err(|e| RarError::format(format!("block flags: {e}")))?;
    offset += n;
    let mut extra_size = 0usize;
    if flags & BLOCK_FLAG_EXTRA_DATA != 0 {
        let (value, _) = vint::decode_from_slice(body, offset)
            .map_err(|e| RarError::format(format!("block extra size: {e}")))?;
        extra_size = usize::try_from(value)
            .map_err(|_| RarError::format("block extra size overflows host address space"))?;
    }
    let start = body
        .len()
        .checked_sub(extra_size)
        .ok_or_else(|| RarError::format("truncated block extra area"))?;
    Ok(body[start..].to_vec())
}

/// Extract the service-data (SUBDATA) record payload from a service
/// block's extra area: the payload of the record whose type is
/// `EXTRA_SERVICE_SUBDATA` (recovery percent for "RR", NTFS stream name
/// for "STM"). `extra_data` is the block's extra area.
pub(crate) fn parse_service_subdata(extra_data: &[u8]) -> Option<Vec<u8>> {
    extra_records(extra_data)
        .find(|record| record.record_type == EXTRA_SERVICE_SUBDATA)
        .map(|record| record.body.to_vec())
}

/// Recovery percentage carried by an "RR" service block's header body: the
/// service-data record (type 0x07) payload, a single byte.
pub(crate) fn parse_service_recovery_percent(body: &[u8]) -> Option<u8> {
    let extra = block_extra_area(body).ok()?;
    parse_service_subdata(&extra)?.first().copied()
}

/// Name of a service block (type 3) from its header body, or `None` when
/// the body ends before the name. The fields before the name follow the
/// service-block shape: file flags, unpacked size, attributes, the
/// optional Unix-time and CRC32 payloads, compression info and host OS.
pub(crate) fn parse_service_block_name(body: &[u8]) -> RarResult<Option<String>> {
    let fields = read_block_field_header(body, "service block")?;
    let mut offset = fields.body_offset;
    let (file_flags, n) = vint::decode_from_slice(body, offset)
        .map_err(|e| RarError::format(format!("service block file flags: {e}")))?;
    offset += n;
    // unpacked size, attributes
    for _ in 0..2 {
        let (_, n) = vint::decode_from_slice(body, offset)
            .map_err(|e| RarError::format(format!("service block field: {e}")))?;
        offset += n;
    }
    for flag in [FILE_FLAG_TIME_UNIX, FILE_FLAG_CRC32] {
        if file_flags & flag == 0 {
            continue;
        }
        match offset.checked_add(4).filter(|end| *end <= body.len()) {
            Some(end) => offset = end,
            None => return Ok(None),
        }
    }
    // compression info, host OS
    for _ in 0..2 {
        let (_, n) = vint::decode_from_slice(body, offset)
            .map_err(|e| RarError::format(format!("service block field: {e}")))?;
        offset += n;
    }
    let (name_len, n) = vint::decode_from_slice(body, offset)
        .map_err(|e| RarError::format(format!("service block name: {e}")))?;
    offset += n;
    let Ok(name_len) = usize::try_from(name_len) else {
        return Ok(None);
    };
    let Some(end) = offset
        .checked_add(name_len)
        .filter(|end| *end <= body.len())
    else {
        return Ok(None);
    };
    Ok(Some(
        String::from_utf8_lossy(&body[offset..end]).into_owned(),
    ))
}

/// Parse the compression parameters of a service block ("STM" stream
/// records carry a compressed payload): `(unpacked_size, method, dict_log,
/// crc32)`.
pub(crate) fn parse_stream_params(body: &[u8]) -> Option<(u64, u8, u8, Option<u32>)> {
    let mut offset = 0usize;
    let (_, n) = vint::decode_from_slice(body, offset).ok()?;
    offset += n;
    let (flags, n) = vint::decode_from_slice(body, offset).ok()?;
    offset += n;
    if flags & BLOCK_FLAG_EXTRA_DATA != 0 {
        let (_, n) = vint::decode_from_slice(body, offset).ok()?;
        offset += n;
    }
    if flags & BLOCK_FLAG_DATA_AREA != 0 {
        let (_, n) = vint::decode_from_slice(body, offset).ok()?;
        offset += n;
    }
    let (file_flags, n) = vint::decode_from_slice(body, offset).ok()?;
    offset += n;
    let (unpacked_size, n) = vint::decode_from_slice(body, offset).ok()?;
    offset += n;
    let (_, n) = vint::decode_from_slice(body, offset).ok()?; // attributes
    offset += n;
    if file_flags & FILE_FLAG_TIME_UNIX != 0 {
        offset = offset.checked_add(4)?;
    }
    let mut crc32_val = None;
    if file_flags & FILE_FLAG_CRC32 != 0 {
        let end = offset.checked_add(4)?;
        if end > body.len() {
            return None;
        }
        crc32_val = Some(u32::from_le_bytes(body[offset..end].try_into().ok()?));
        offset = end;
    }
    if offset > body.len() {
        return None;
    }
    let (comp_info, n) = vint::decode_from_slice(body, offset).ok()?;
    let method = ((comp_info >> 7) & 7) as u8;
    let dict_log = ((comp_info >> 10) & 0x0F) as u8;
    let _ = n;
    Some((unpacked_size, method, dict_log, crc32_val))
}

/// Read a length-prefixed name from an extra record body.
fn read_extra_name(data: &[u8], mut p: usize, end: usize) -> Option<(String, usize)> {
    let (len, n) = vint::decode_from_slice(data, p).ok()?;
    p = p.checked_add(n)?;
    let len = usize::try_from(len).ok()?;
    let name_end = p.checked_add(len)?;
    if name_end > end {
        return None;
    }
    let name = String::from_utf8_lossy(&data[p..name_end]).into_owned();
    Some((name, name_end))
}

/// Parse the extra-area hash record (`EXTRA_FILE_HASH`).
///
/// Record format: `[rec_size vint][rec_type vint=0x02][hash_type vint]
/// [hash bytes]`. Hash type `0` is BLAKE2sp (32 bytes). A record that
/// declares BLAKE2sp but is malformed is a hard error: treating it as "no
/// hash" would silently disable integrity verification for the member.
pub(in crate::format::rar5) fn parse_hash_record(
    extra_data: &[u8],
) -> RarResult<(u8, Option<[u8; 32]>)> {
    let mut offset = 0usize;
    while offset < extra_data.len() {
        let (rec_size, n) = match vint::decode_from_slice(extra_data, offset) {
            Ok(v) => v,
            Err(_) => break,
        };
        offset += n;
        let rec_size = match usize::try_from(rec_size) {
            Ok(size) => size,
            Err(_) => break,
        };
        let rec_end = match offset.checked_add(rec_size) {
            Some(end) if end <= extra_data.len() => end,
            _ => break,
        };
        let (rec_type, tn) = match vint::decode_from_slice(extra_data, offset) {
            Ok(v) => v,
            Err(_) => break,
        };
        let body_start = match offset.checked_add(tn) {
            Some(start) if start <= rec_end => start,
            _ => break,
        };
        if rec_type == EXTRA_FILE_HASH {
            let malformed =
                |what: &str| RarError::format(format!("malformed file hash extra record: {what}"));
            let (hash_type, hn) = vint::decode_from_slice(extra_data, body_start)
                .map_err(|_| malformed("hash type"))?;
            let data_start = body_start
                .checked_add(hn)
                .filter(|start| *start <= rec_end)
                .ok_or_else(|| malformed("hash body"))?;
            if hash_type != 0 {
                // Unknown algorithm: nothing this build can verify, but the
                // declared type is still reported to the caller. Saturate
                // rather than truncate — `hash_type as u8` would alias a vint
                // like 0x100 onto BLAKE2sp (type 0) and silently disable
                // verification.
                return Ok((u8::try_from(hash_type).unwrap_or(u8::MAX), None));
            }
            if rec_end - data_start != 32 {
                return Err(malformed("BLAKE2sp hash is not 32 bytes"));
            }
            let mut value = [0u8; 32];
            value.copy_from_slice(&extra_data[data_start..rec_end]);
            return Ok((0, Some(value)));
        }
        offset = rec_end;
    }
    Ok((u8::MAX, None))
}

impl EndOfArchiveHeader {
    /// Parse from a [`RawBlock`].
    pub fn from_raw(raw: &RawBlock) -> RarResult<Self> {
        let data = &raw.header_data;
        let mut offset = 0;

        let (_, n) =
            vint::decode_from_slice(data, offset).map_err(|e| RarError::Format(e.to_string()))?;
        offset += n;
        let (_, n) =
            vint::decode_from_slice(data, offset).map_err(|e| RarError::Format(e.to_string()))?;
        offset += n;

        let end_flags = if offset < data.len() {
            let (v, _) = vint::decode_from_slice(data, offset)
                .map_err(|e| RarError::Format(e.to_string()))?;
            v
        } else {
            0
        };

        Ok(EndOfArchiveHeader { flags: end_flags })
    }
}

/// Locate the quick-open and recovery offset fields inside an existing
/// main archive header (plaintext-relative offsets, used to patch the
/// locator in place when appending).
pub(crate) fn main_header_locator_fields(
    meta: &BlockMeta,
) -> RarResult<(Option<usize>, Option<usize>)> {
    let data = &meta.raw.header_data;
    let mut offset = 0usize;
    let (_, n) = vint::decode_from_slice(data, offset)
        .map_err(|e| RarError::format(format!("block type: {e}")))?;
    offset += n;
    let (flags, n) = vint::decode_from_slice(data, offset)
        .map_err(|e| RarError::format(format!("block flags: {e}")))?;
    offset += n;
    let mut extra_size = 0usize;
    if flags & BLOCK_FLAG_EXTRA_DATA != 0 {
        let (v, n) = vint::decode_from_slice(data, offset)
            .map_err(|e| RarError::format(format!("extra size: {e}")))?;
        extra_size = usize::try_from(v)
            .map_err(|_| RarError::format("main header extra size overflows host address space"))?;
        offset += n;
    }
    if flags & BLOCK_FLAG_DATA_AREA != 0 {
        let (_, n) = vint::decode_from_slice(data, offset)
            .map_err(|e| RarError::format(format!("data size: {e}")))?;
        offset += n;
    }
    let (_, n) = vint::decode_from_slice(data, offset)
        .map_err(|e| RarError::format(format!("archive flags: {e}")))?;
    offset += n;
    let extra_end = offset
        .checked_add(extra_size)
        .ok_or_else(|| RarError::format("main header extra size overflows usize"))?;
    if extra_end > data.len() {
        return Err(RarError::format("truncated main header extra area"));
    }
    let extra = &data[offset..extra_end];
    // Header layout: [crc 4][size vint][body ...][extra area].
    let extra_base = 4usize
        .checked_add(meta.hsize_vint_len)
        .and_then(|n| n.checked_add(offset))
        .ok_or_else(|| RarError::format("main header locator offset overflows usize"))?;

    let Some(record) = parse_locator_record(extra)? else {
        return Ok((None, None));
    };
    let field_offset = |field: LocatorField| -> RarResult<usize> {
        extra_base
            .checked_add(field.span.start)
            .ok_or_else(|| RarError::format("main header locator offset overflows usize"))
    };
    Ok((
        record.quick_open.map(field_offset).transpose()?,
        record.recovery.map(field_offset).transpose()?,
    ))
}

/// Read the quick-open offset out of a main archive header's extra area
/// (locator record type 0x01, flag 0x0001). The value is relative to the
/// archive start (after the 8-byte signature), matching how the writer
/// patches the field at close time.
pub(crate) fn locator_quick_open_offset(extra: &[u8]) -> Option<u64> {
    locator_offsets(extra).0
}

/// Read both locator offsets from a main archive header's extra area. The
/// fields are present only when their flag bit is set, and a record may carry
/// either or both of them.
pub(crate) fn locator_offsets(extra: &[u8]) -> (Option<u64>, Option<u64>) {
    locator_offsets_inner(extra).unwrap_or((None, None))
}

fn locator_offsets_inner(extra: &[u8]) -> Option<(Option<u64>, Option<u64>)> {
    let record = parse_locator_record(extra).ok().flatten()?;
    Some((
        record.quick_open.map(|field| field.value),
        record.recovery.map(|field| field.value),
    ))
}

/// Parse the block envelope out of a complete in-memory block
/// (`[CRC32][size vint][body]`), verifying the header CRC over the stored
/// size vint bytes plus the body (non-canonical vints included).
pub(crate) fn parse_block_bytes(data: &[u8]) -> RarResult<RawBlock> {
    if data.len() < 5 {
        return Err(RarError::format("truncated block envelope"));
    }
    let stored_crc = u32::from_le_bytes(data[..4].try_into().unwrap());
    let (hsize, vint_len) =
        vint::decode_from_slice(data, 4).map_err(|e| RarError::Format(e.to_string()))?;
    let body_start = 4usize
        .checked_add(vint_len)
        .ok_or_else(|| RarError::format("header body offset overflows usize"))?;
    let hsize = usize::try_from(hsize)
        .map_err(|_| RarError::format("header size overflows host address space"))?;
    let body_end = body_start
        .checked_add(hsize)
        .ok_or_else(|| RarError::format("header size overflow"))?;
    if body_end > data.len() {
        return Err(RarError::format("truncated block body"));
    }
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&data[4..body_end]);
    let computed = hasher.finalize();
    if computed != stored_crc {
        return Err(RarError::crc(stored_crc, computed, "block header"));
    }
    let (block_type, flags, data_size) = parse_block_fields(&data[body_start..body_end])?;
    Ok(RawBlock {
        header_crc: stored_crc,
        header_data: data[body_start..body_end].to_vec(),
        data_size,
        data_offset: body_end as u64,
        block_type,
        flags,
    })
}

/// Split a main archive header's extra area into the locator record
/// contents (`had_qo`, `had_rr`) and the remaining records verbatim.
pub(crate) fn split_main_extra(extra: &[u8]) -> RarResult<(bool, bool, Vec<u8>)> {
    let Some(record) = parse_locator_record(extra)? else {
        return Ok((false, false, extra.to_vec()));
    };
    // A 0 offset means "no record": WinRAR always sets the quick-open flag but
    // leaves the field 0 when it wrote no record (its console `a` writes one
    // only for larger archives), and the quick-open fast path already treats 0
    // as unusable — so a rewrite must not invent a record from the placeholder.
    let had_quick_open = record.quick_open.is_some_and(|field| field.value != 0);
    let had_recovery = record.recovery.is_some_and(|field| field.value != 0);
    let mut rest = extra[..record.span.start].to_vec();
    rest.extend_from_slice(&extra[record.span.end..]);
    Ok((had_quick_open, had_recovery, rest))
}

/// Parse the file redirection record out of an entry's extra area.
pub(crate) fn parse_redirect_record(extra: &[u8]) -> Option<RedirectSpec> {
    let record = extra_records(extra).find(|record| record.record_type == EXTRA_FILE_REDIRECT)?;
    let body = record.body;
    let mut p = 0usize;
    let (redir_type, rn) = vint::decode_from_slice(body, p).ok()?;
    p = p.checked_add(rn)?;
    let (flags, fn_len) = vint::decode_from_slice(body, p).ok()?;
    p = p.checked_add(fn_len)?;
    let (name_len, nn) = vint::decode_from_slice(body, p).ok()?;
    p = p.checked_add(nn)?;
    let name_start = p;
    let name_len = usize::try_from(name_len).ok()?;
    let name_end = name_start.checked_add(name_len)?;
    if name_end != body.len() {
        return None;
    }
    let _ = flags;
    Some(RedirectSpec {
        redir_type,
        target: String::from_utf8_lossy(&body[name_start..name_end]).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn expect_error<T>(result: RarResult<T>) -> RarError {
        match result {
            Err(error) => error,
            Ok(_) => panic!("expected parsing to fail"),
        }
    }

    fn raw_block(header_data: Vec<u8>) -> RawBlock {
        RawBlock {
            header_crc: 0,
            header_data,
            data_size: 0,
            data_offset: 0,
            block_type: 0,
            flags: 0,
        }
    }

    #[test]
    fn extra_file_time_keeps_signed_ctime_and_atime() {
        let secs = -315_619_200i64; // 1960-01-01
        let record = crate::format::rar5::headers::serialize::file_time_extra_record_windows(
            Some((secs, 100)),
            Some((secs, 200)),
            Some((secs, 300)),
        );
        let (mtime, mtime_ns, ctime, atime, _, _, _) = parse_extra_records(&record);
        assert_eq!(mtime, Some(0), "unsigned mtime header field clamps");
        assert_eq!(mtime_ns, Some(100));
        assert_eq!(ctime, Some((secs, 200)));
        assert_eq!(atime, Some((secs, 300)));
    }

    #[test]
    fn main_locator_accepts_legacy_size_without_type_vint() {
        let (body, _, _) =
            crate::format::rar5::headers::locator::build_locator_body(true, false, 5);
        let mut extra = vint::encode(body.len() as u64);
        extra.extend(vint::encode(
            crate::format::rar5::headers::locator::LOCATOR_TYPE,
        ));
        extra.extend(body);

        let mut header_data = Vec::new();
        header_data.extend(vint::encode(BLOCK_TYPE_ARCHIVE_HEADER));
        header_data.extend(vint::encode(BLOCK_FLAG_EXTRA_DATA));
        header_data.extend(vint::encode(extra.len() as u64));
        header_data.extend(vint::encode(0));
        header_data.extend(extra);
        let meta = BlockMeta {
            block_type: BLOCK_TYPE_ARCHIVE_HEADER,
            flags: BLOCK_FLAG_EXTRA_DATA,
            block_start: 0,
            data_offset: 0,
            data_end: 0,
            header_bytes: Vec::new(),
            hsize_vint_len: 1,
            damaged: false,
            raw: raw_block(header_data),
        };

        let (quick_open, recovery) = main_header_locator_fields(&meta).unwrap();
        assert!(quick_open.is_some());
        assert_eq!(recovery, None);
    }

    #[test]
    fn plaintext_header_size_vint_rejects_more_than_ten_bytes() {
        let mut bytes = vec![0u8; 4];
        bytes.extend([0x80; 10]);
        let error = expect_error(read_plain_header(&mut Cursor::new(bytes)));
        assert!(error.to_string().contains("exceeds 10 bytes"), "{error}");
    }

    #[test]
    fn plaintext_header_size_vint_accepts_ten_bytes() {
        let mut bytes = vec![0u8; 4];
        bytes.push(0x81);
        bytes.extend([0x80; 8]);
        bytes.push(0);
        bytes.push(0);

        match read_plain_header(&mut Cursor::new(bytes)) {
            Ok(Some(header)) => {
                assert_eq!(header.vint_bytes.len(), 10);
                assert_eq!(header.body, [0]);
            }
            Ok(None) => panic!("expected a header"),
            Err(error) => panic!("expected a valid ten-byte vint: {error}"),
        }
    }

    #[test]
    fn plaintext_header_rejects_partial_crc() {
        let error = expect_error(read_plain_header(&mut Cursor::new(vec![0u8; 3])));
        assert!(error.to_string().contains("truncated plaintext header CRC"));
    }

    #[test]
    fn block_data_offset_overflow_is_rejected() {
        let mut body = Vec::new();
        body.extend(vint::encode(BLOCK_TYPE_FILE_HEADER));
        body.extend(vint::encode(BLOCK_FLAG_DATA_AREA));
        body.extend(vint::encode(u64::MAX));
        let hsize = vint::encode(body.len() as u64);
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(&hsize);
        hasher.update(&body);
        let mut bytes = hasher.finalize().to_le_bytes().to_vec();
        bytes.extend(hsize);
        bytes.extend(body);

        let error = expect_error(read_block(&mut Cursor::new(bytes), None));
        assert!(error.to_string().contains("offset overflows"), "{error}");
    }

    #[test]
    fn file_header_rejects_truncated_name() {
        let mut body = Vec::new();
        for value in [BLOCK_TYPE_FILE_HEADER, 0, 0, 0, 0, 0, 0, 5] {
            body.extend(vint::encode(value));
        }
        body.extend_from_slice(b"ab");

        let error = FileHeader::from_raw(&raw_block(body), 0).unwrap_err();
        assert!(error.to_string().contains("truncated file name"), "{error}");
    }

    #[test]
    fn archive_header_rejects_truncated_extra_area() {
        let mut body = Vec::new();
        for value in [BLOCK_TYPE_ARCHIVE_HEADER, BLOCK_FLAG_EXTRA_DATA, 5, 0] {
            body.extend(vint::encode(value));
        }
        body.extend_from_slice(&[1, 2]);

        let error = expect_error(ArchiveHeader::from_raw(&raw_block(body)));
        assert!(error.to_string().contains("truncated archive extra area"));
    }

    /// Build an extra-area hash record: `[rec_size][rec_type][hash_type][hash]`.
    fn hash_record(hash_type: u64, hash_bytes: &[u8]) -> Vec<u8> {
        let mut body = vint::encode(hash_type);
        body.extend_from_slice(hash_bytes);
        let mut record = vint::encode(body.len() as u64 + 1);
        record.extend(vint::encode(EXTRA_FILE_HASH));
        record.extend(body);
        record
    }

    #[test]
    fn well_formed_blake2sp_hash_record_is_parsed() {
        let expected = [0xABu8; 32];
        let (hash_type, value) = parse_hash_record(&hash_record(0, &expected)).unwrap();
        assert_eq!(hash_type, 0);
        assert_eq!(value, Some(expected));
    }

    #[test]
    fn unknown_hash_algorithm_is_reported_without_a_value() {
        let (hash_type, value) = parse_hash_record(&hash_record(5, &[0u8; 16])).unwrap();
        assert_eq!(hash_type, 5);
        assert_eq!(value, None);
    }

    /// A record that declares BLAKE2sp but carries the wrong number of bytes
    /// used to parse as "no hash", silently disabling verification.
    #[test]
    fn malformed_blake2sp_hash_record_is_rejected() {
        let error = expect_error(parse_hash_record(&hash_record(0, &[0u8; 31])));
        assert!(error.to_string().contains("not 32 bytes"), "{error}");
    }

    /// An unknown hash type wider than a byte used to truncate (`0x100 as u8`
    /// -> 0) and alias BLAKE2sp, silently disabling verification.
    #[test]
    fn out_of_range_hash_type_saturates_instead_of_aliasing_blake2sp() {
        let (hash_type, value) = parse_hash_record(&hash_record(0x100, &[0u8; 16])).unwrap();
        assert_eq!(hash_type, u8::MAX);
        assert_eq!(value, None);
    }

    /// Extra-area FILE_TIME record with explicit flags and 8-byte FILETIME
    /// values (UNIX flag clear).
    fn file_time_record(flags: u64, filetimes: &[u64]) -> Vec<u8> {
        let mut body = vint::encode(flags);
        for ft in filetimes {
            body.extend_from_slice(&ft.to_le_bytes());
        }
        let mut record = vint::encode(body.len() as u64 + 1);
        record.extend(vint::encode(EXTRA_FILE_TIME));
        record.extend(body);
        record
    }

    /// A minimal file-header body carrying `extra` as its extra area.
    fn file_header_with_extra(extra: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend(vint::encode(BLOCK_TYPE_FILE_HEADER));
        body.extend(vint::encode(BLOCK_FLAG_EXTRA_DATA));
        body.extend(vint::encode(extra.len() as u64));
        // file_flags, unpacked_size, attributes, comp_info, host_os
        for value in [0u64, 8, 0, 0, 0] {
            body.extend(vint::encode(value));
        }
        body.extend(vint::encode(4u64)); // name length
        body.extend_from_slice(b"test");
        body.extend_from_slice(extra);
        body
    }

    /// A FILETIME past 2106 converts to a Unix second count wider than
    /// `u32`; storing it with `as u32` wrapped it to a bogus time instead of
    /// saturating.
    #[test]
    fn far_future_filetime_seconds_saturate_instead_of_wrapping() {
        let extra = file_time_record(0x0002, &[u64::MAX]);
        let header = FileHeader::from_raw(&raw_block(file_header_with_extra(&extra)), 0).unwrap();
        assert_eq!(header.mtime, u32::MAX);
    }

    /// The VERSION extra record body is `[flags vint][version vint]`
    /// (libarchive's `parse_file_extra_version` reads and discards the
    /// flags). Reading the first vint as the version reported every old
    /// version as 0.
    #[test]
    fn file_version_record_skips_the_flags_field() {
        let mut body = Vec::new();
        body.extend(vint::encode(0u64)); // flags (reserved, ignored)
        body.extend(vint::encode(3u64)); // version
        let mut record = vint::encode(body.len() as u64 + 1);
        record.extend(vint::encode(EXTRA_FILE_VERSION));
        record.extend(body);

        let header = FileHeader::from_raw(&raw_block(file_header_with_extra(&record)), 0).unwrap();
        assert_eq!(header.version, Some(3));
    }

    #[test]
    fn service_block_name_reads_the_written_name() {
        let hdr = crate::format::rar5::headers::build_service_block("QO", &[1, 0x07], 0, 0);
        let raw = parse_block_bytes(&hdr).unwrap();
        assert_eq!(
            parse_service_block_name(&raw.header_data)
                .unwrap()
                .as_deref(),
            Some("QO")
        );
    }

    #[test]
    fn service_recovery_percent_reads_the_subdata_byte() {
        let mut subdata = Vec::new();
        subdata.extend(vint::encode(2u64)); // record size: type + payload
        subdata.extend(vint::encode(0x07u64)); // service data record type
        subdata.push(15);
        let hdr = crate::format::rar5::headers::build_service_block("RR", &subdata, 0, 0);
        let raw = parse_block_bytes(&hdr).unwrap();

        assert_eq!(parse_service_recovery_percent(&raw.header_data), Some(15));
        // A non-RR service block carries no percent payload.
        let qo = crate::format::rar5::headers::build_service_block("QO", &[1, 0x07], 0, 0);
        let qo_raw = parse_block_bytes(&qo).unwrap();
        assert_eq!(parse_service_recovery_percent(&qo_raw.header_data), None);
    }

    /// A name (or a fixed time/CRC32 payload) that runs past the body used
    /// to be clamped — or panic on arithmetic overflow — instead of being
    /// reported as unparseable.
    #[test]
    fn truncated_service_names_are_none_instead_of_panicking() {
        let mut body = Vec::new();
        body.extend(vint::encode(BLOCK_TYPE_SERVICE_HEADER));
        body.extend(vint::encode(0u64)); // block flags: no extra/data area
        for value in [0u64, 0, 0, 0, 0] {
            body.extend(vint::encode(value));
        }
        body.extend(vint::encode(10u64)); // name length
        body.extend_from_slice(b"ab");
        assert_eq!(parse_service_block_name(&body).unwrap(), None);

        let mut body = Vec::new();
        body.extend(vint::encode(BLOCK_TYPE_SERVICE_HEADER));
        body.extend(vint::encode(0u64));
        body.extend(vint::encode(FILE_FLAG_TIME_UNIX));
        body.extend(vint::encode(0u64)); // unpacked size
        body.extend(vint::encode(0u64)); // attributes
        // The 4-byte Unix time field is missing.
        assert_eq!(parse_service_block_name(&body).unwrap(), None);
    }

    /// WinRAR's non-final `-si` volume headers set `FHFL_UNPUNKNOWN` and a
    /// placeholder size; the parser marks it unknown until `open` merges the
    /// final chunk header.
    #[test]
    fn unknown_unpacked_size_flag_marks_the_size_as_pending() {
        let mut body = Vec::new();
        body.extend(vint::encode(BLOCK_TYPE_FILE_HEADER));
        body.extend(vint::encode(0u64)); // block flags: no extra/data area
        body.extend(vint::encode(FILE_FLAG_UNKNOWN_UNPACKED_SIZE));
        body.extend(vint::encode(0x7fff_ffff_7fff_ffffu64));
        for _ in 0..3 {
            body.extend(vint::encode(0u64)); // attributes, comp_info, host_os
        }
        body.extend(vint::encode(4u64)); // name length
        body.extend_from_slice(b"test");
        let header = FileHeader::from_raw(&raw_block(body), 0).unwrap();
        assert_eq!(header.unpacked_size, UNKNOWN_UNPACKED_SIZE);
    }

    #[test]
    fn block_cursor_walks_one_file_and_stops_at_the_end_block() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(
            &FileHeader {
                name: "a.bin".into(),
                packed_size: 4,
                unpacked_size: 4,
                ..Default::default()
            }
            .to_bytes(),
        );
        bytes.extend_from_slice(&[1, 2, 3, 4]);
        bytes.extend_from_slice(&EndOfArchiveHeader { flags: 0 }.to_bytes());

        let mut cursor = BlockCursor::new(bytes.len() as u64, None);
        let mut reader = Cursor::new(&bytes);
        let first = cursor.next(&mut reader).unwrap().expect("file header");
        assert_eq!(first.block_type, BLOCK_TYPE_FILE_HEADER);
        let end = cursor.next(&mut reader).unwrap().expect("end block");
        assert_eq!(end.block_type, BLOCK_TYPE_END_ARCHIVE);
        assert!(
            cursor.next(&mut reader).unwrap().is_none(),
            "the end block is returned once"
        );
    }

    #[test]
    fn block_cursor_stops_at_a_data_area_past_the_file() {
        let mut block = FileHeader {
            name: "a.bin".into(),
            packed_size: 64,
            unpacked_size: 64,
            ..Default::default()
        }
        .to_bytes();
        block.extend_from_slice(&[0u8; 8]);

        // The declared data area (64 bytes) runs past the declared file
        // length, so the walk stops after returning the block.
        let mut cursor = BlockCursor::new(16, None);
        let mut reader = Cursor::new(&block);
        let meta = cursor.next(&mut reader).unwrap().expect("file header");
        assert_eq!(meta.block_type, BLOCK_TYPE_FILE_HEADER);
        assert!(
            cursor.next(&mut reader).unwrap().is_none(),
            "a data area past the file must end the walk"
        );
    }
}
