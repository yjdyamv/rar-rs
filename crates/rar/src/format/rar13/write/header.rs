//! Main and member header serialization, including comment extensions.

use std::io::{SeekFrom, Write};

use crate::engine::WriteEngine;
use crate::error::{RarError, RarResult};
use crate::format::rar13::{
    DEFAULT_UNP_VER, FILE_HEAD_BASE_SIZE, MAIN_HEAD_SIZE, MHD_ALWAYS_SET, MHD_COMMENT,
    MHD_PACK_COMMENT, MHD_SOLID, MHD_VOLUME, policy,
};

/// Encode the archive-comment extension: `Unpack15`-compressed, encrypted
/// with the fixed comment key, prefixed by the packed and unpacked lengths.
fn build_archive_comment(comment: Option<&[u8]>) -> RarResult<Vec<u8>> {
    let Some(comment) = comment else {
        return Ok(Vec::new());
    };
    if comment.len() > u16::MAX as usize {
        return Err(RarError::invalid_option(
            "RAR 1.3/1.4 archive comment is longer than 65535 bytes",
        ));
    }
    let mut packed = crate::codec::legacy::rar15::encoder::unpack15_encode(comment)?;
    crate::crypto::Rar13Cipher::new_comment().encrypt_in_place(&mut packed);
    let packed_field_len = packed
        .len()
        .checked_add(2)
        .ok_or_else(|| RarError::invalid_option("RAR 1.3/1.4 comment size overflows"))?;
    if packed_field_len > u16::MAX as usize {
        return Err(RarError::invalid_option(
            "RAR 1.3/1.4 packed archive comment is longer than 65535 bytes",
        ));
    }
    let mut out = Vec::with_capacity(4 + packed.len());
    out.extend_from_slice(&(packed_field_len as u16).to_le_bytes());
    out.extend_from_slice(&(comment.len() as u16).to_le_bytes());
    out.extend_from_slice(&packed);
    Ok(out)
}

/// Build the 7-byte main header plus its comment extension. `volume` marks
/// every main header of a multi-volume set (only the first volume carries
/// the comment extension).
pub(crate) fn build_main_header(
    solid: bool,
    archive_comment: Option<&[u8]>,
    volume: bool,
) -> RarResult<Vec<u8>> {
    let comment_extra = build_archive_comment(archive_comment)?;
    let mut flags = MHD_ALWAYS_SET;
    if volume {
        flags |= MHD_VOLUME;
    }
    if archive_comment.is_some() {
        flags |= MHD_COMMENT | MHD_PACK_COMMENT;
    }
    if solid {
        flags |= MHD_SOLID;
    }
    let head_size = MAIN_HEAD_SIZE + comment_extra.len();
    if head_size > u16::MAX as usize {
        return Err(RarError::invalid_option(
            "RAR 1.3/1.4 main header is longer than 65535 bytes",
        ));
    }
    let mut out = Vec::with_capacity(head_size);
    out.extend_from_slice(crate::detect::RAR13_SIGNATURE);
    out.extend_from_slice(&(head_size as u16).to_le_bytes());
    out.push(flags);
    out.extend_from_slice(&comment_extra);
    Ok(out)
}

/// Build the member-comment header extension: a 16-bit length + the raw
/// comment bytes.
pub(super) fn build_file_comment(comment: Option<&[u8]>) -> RarResult<Vec<u8>> {
    let Some(comment) = comment else {
        return Ok(Vec::new());
    };
    if comment.len() > u16::MAX as usize {
        return Err(RarError::invalid_option(
            "RAR 1.3/1.4 member comment is longer than 65535 bytes",
        ));
    }
    let mut out = Vec::with_capacity(2 + comment.len());
    out.extend_from_slice(&(comment.len() as u16).to_le_bytes());
    out.extend_from_slice(comment);
    Ok(out)
}

/// Everything a RAR 1.3/1.4 file header carries; bundled so the header
/// builder and the catalog writer do not repeat the same field clump.
pub(super) struct MemberHeader<'a> {
    pub(super) name: &'a str,
    pub(super) packed_size: u64,
    pub(super) unpacked_size: u64,
    pub(super) file_crc: u16,
    pub(super) file_time: u32,
    pub(super) file_attr: u8,
    pub(super) flags: u8,
    pub(super) method: u8,
    pub(super) extra: &'a [u8],
}

/// Build a 21-byte-base file header plus its name and header extension.
pub(super) fn build_file_header(header: &MemberHeader<'_>) -> RarResult<Vec<u8>> {
    policy::ensure_member_size(header.packed_size)?;
    let name_bytes = header.name.as_bytes();
    if name_bytes.len() > u8::MAX as usize {
        return Err(RarError::invalid_option(format!(
            "RAR 1.3/1.4 member names are limited to 255 bytes (got {})",
            name_bytes.len()
        )));
    }
    let head_size = FILE_HEAD_BASE_SIZE + name_bytes.len() + header.extra.len();
    if head_size > u16::MAX as usize {
        return Err(RarError::invalid_option(
            "RAR 1.3/1.4 file header is longer than 65535 bytes",
        ));
    }
    let mut out = Vec::with_capacity(head_size);
    out.extend_from_slice(&(header.packed_size as u32).to_le_bytes());
    out.extend_from_slice(&(header.unpacked_size as u32).to_le_bytes());
    out.extend_from_slice(&header.file_crc.to_le_bytes());
    out.extend_from_slice(&(head_size as u16).to_le_bytes());
    out.extend_from_slice(&header.file_time.to_le_bytes());
    out.push(header.file_attr);
    out.push(header.flags);
    out.push(DEFAULT_UNP_VER);
    out.push(name_bytes.len() as u8);
    out.push(header.method);
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(header.extra);
    Ok(out)
}

/// Emit the deferred main header before the first member (or for an
/// empty archive at close). The archive comment must be known here; the
/// RAR4 writer-comment queue (`set_rar4_writer_comment`) feeds it.
pub(crate) fn emit_rar13_main_header(cx: &mut dyn WriteEngine) -> RarResult<()> {
    if !cx.write_ctx().output.rar13_header_pending {
        if cx.write_ctx().rar4.writer_comment.is_some() {
            return Err(RarError::invalid_option(
                "RAR 1.3/1.4 archive comments must be set before the first member",
            ));
        }
        return Ok(());
    }
    let comment = cx.write_ctx_mut().rar4.writer_comment.take();
    let volume_size = cx.write_ctx().output.volume_size;
    let header = build_main_header(
        cx.write_ctx().solid.mode,
        comment.as_deref(),
        volume_size.is_some(),
    )?;
    if volume_size.is_some_and(|limit| header.len() as u64 > limit) {
        return Err(RarError::invalid_option(
            "RAR 1.3/1.4 main header exceeds the first volume size",
        ));
    }
    {
        let stream = cx.stream_mut()?;
        stream.seek(SeekFrom::Start(0))?;
        stream.write_all(&header)?;
    }
    let ctx = cx.write_ctx_mut();
    ctx.output.rar13_header_pending = false;
    cx.add_bytes_written(header.len() as u64);
    Ok(())
}
