//! Archive comment lookup inside an open archive.
//!
//! Both wire formats live in [`crate::format::rar4::comment`]; what stays
//! here is the part that needs the engine: which volume holds the block, how
//! a `-hp` header is decrypted, and the metadata limit the payload size is
//! checked against. Two envelopes are supported: the RAR 3.0+ `CMT` NEWSUB
//! block and the RAR 1.5/2.x comment nested inside the main header.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use crate::archive::RarArchive;
use crate::error::{RarError, RarResult};
use crate::format::rar4::comment::{
    comment_block_is_member, comment_block_name_is_cmt, decode_comment_payload,
    decode_comment_stream, decode_legacy_comment, parse_legacy_comment, trim_comment_terminator,
};
use crate::format::rar4::{
    ENDARC_HEAD, EnvelopePolicy, FHD_SALT, MAIN_HEAD, MHD_COMMENT, MHD_PASSWORD, NEWSUB_HEAD,
    RAR4_METHOD_STORE, read_block,
};

use super::layout::{first_volume, first_volume_signature_offset, header_password, main_flags};

/// Read the archive comment (`rar cw`): locate the NEWSUB `CMT` block in
/// the set's first volume and decode its payload. Returns `None` when the
/// archive has no comment. On a `-hp` archive both layers are encrypted: the
/// block header (with the archive password) and the payload, which is its own
/// AES-128-CBC stream whose salt sits in the header tail and whose `FHD_SALT`
/// flag says so. Plain `-p` archives keep the comment in the clear.
pub(crate) fn read_comment(archive: &RarArchive) -> RarResult<Option<Vec<u8>>> {
    // The comment sits in the first volume (WinRAR's placement), which is
    // not necessarily the part that was opened.
    let path = first_volume(archive);
    let sfx_offset = first_volume_signature_offset(archive)?;
    let mut file = File::open(path).map_err(RarError::Io)?;
    let file_len = file.metadata().map_err(RarError::Io)?.len();
    let mut pos = file.seek(SeekFrom::Start(sfx_offset as u64 + 7))?;
    let mut saw_main = false;
    let mut hp: Option<&[u8]> = None;
    while pos < file_len {
        let Some(view) = read_block(&mut file, hp.is_some(), hp, EnvelopePolicy::PLAN)? else {
            break;
        };
        if view.head_type == MAIN_HEAD && !saw_main {
            saw_main = true;
            let flags = main_flags(&view.header)?;
            if flags & MHD_PASSWORD != 0 {
                let password = header_password(archive).ok_or_else(|| {
                    RarError::encrypted("reading the comment of a header-encrypted (-hp) RAR4 archive requires its password",
                    )
                })?;
                hp = Some(password.as_bytes());
            } else if flags & MHD_COMMENT != 0 {
                // RAR 1.5/2.x stores the comment inside the main header; there
                // is no NEWSUB block to find, and the block ends the archive's
                // header rather than being followed by members' comments.
                if let Some(comment) = parse_legacy_comment(&view.header) {
                    let limit = archive.read_ctx().read_limits.metadata_limit();
                    if comment.unpacked_size as u64 > limit {
                        return Err(RarError::limit_exceeded(
                            limit,
                            format!(
                                "legacy RAR4 archive comment declares {} bytes",
                                comment.unpacked_size
                            ),
                        ));
                    }
                    return Ok(Some(decode_legacy_comment(&comment)?));
                }
            }
        } else if view.head_type == NEWSUB_HEAD
            && view.header.len() >= 32
            && comment_block_name_is_cmt(&view.header)
            // A member comment (`rar cf`) is the same block shape with the
            // member bit in `attr`; it sits after its member, not after the
            // main header, and is not the archive comment.
            && !comment_block_is_member(&view.header)
        {
            let method = view.header[25];
            let unp = u32::from_le_bytes(view.header[11..15].try_into().unwrap());
            let unicode = u32::from_le_bytes(view.header[28..32].try_into().unwrap()) & 1 != 0;
            let limit = archive.read_ctx().read_limits.metadata_limit();
            // Preview the payload size before it can drive an allocation: the
            // declared size comes from the header alone (a hand-made archive
            // can pass the header CRC with any size), so cap it first, like
            // the RAR5 comment reader does.
            if view.add_size > limit {
                return Err(RarError::limit_exceeded(
                    limit,
                    format!("RAR4 archive comment declares {} bytes", view.add_size),
                ));
            }
            let data_len = usize::try_from(view.add_size).map_err(|_| {
                RarError::limit_exceeded(limit, "RAR4: comment size does not fit in usize")
            })?;
            let payload = if view.flags & FHD_SALT != 0 {
                // `-hp` comment: decrypt the data area with the 8-byte salt
                // stored at the end of the header, then run the normal
                // STORE / compressed decode over the plaintext.
                let password = hp.ok_or_else(|| {
                    RarError::encrypted(
                        "reading the comment of a header-encrypted (-hp) RAR4 archive requires its password",
                    )
                })?;
                let head_size = u16::from_le_bytes([view.header[5], view.header[6]]) as usize;
                let salt_bytes = head_size
                    .checked_sub(8)
                    .and_then(|start| view.header.get(start..head_size))
                    .ok_or_else(|| {
                        RarError::format("RAR4: encrypted comment block is missing its salt")
                    })?;
                let salt: [u8; 8] = salt_bytes.try_into().expect("8-byte slice");
                let mut data = vec![0u8; data_len];
                file.seek(SeekFrom::Start(view.data_offset()))
                    .map_err(RarError::Io)?;
                file.read_exact(&mut data).map_err(RarError::Io)?;
                let mut cipher = crate::crypto::Rar30Cipher::new(password, Some(salt))
                    .map_err(|e| RarError::format(format!("RAR4 comment key setup: {e:?}")))?;
                cipher
                    .decrypt_in_place(&mut data)
                    .map_err(|e| RarError::format(format!("RAR4 comment decrypt: {e:?}")))?;
                if method == RAR4_METHOD_STORE {
                    data.truncate(usize::try_from(unp).unwrap_or(data.len()).min(data.len()));
                    data
                } else {
                    decode_comment_stream(
                        &mut std::io::Cursor::new(data.as_slice()),
                        0,
                        data.len() as u64,
                        method,
                        29,
                        unp as usize,
                    )?
                }
            } else if method == RAR4_METHOD_STORE {
                let mut data = vec![0u8; data_len];
                file.seek(SeekFrom::Start(view.data_offset()))
                    .map_err(RarError::Io)?;
                file.read_exact(&mut data).map_err(RarError::Io)?;
                data
            } else {
                decode_comment_stream(
                    &mut file,
                    view.data_offset(),
                    view.add_size,
                    method,
                    29,
                    unp as usize,
                )?
            };
            let comment = decode_comment_payload(&payload, unicode);
            return Ok(Some(trim_comment_terminator(&comment)));
        }
        if view.head_type == ENDARC_HEAD {
            break;
        }
        pos = view.end();
    }
    Ok(None)
}
