//! Setting the archive comment on one volume of a set without rebuilding it.
//!
//! WinRAR's `ch -z` (and `cw`) rewrites only the volume it was given: the
//! comment is a `CMT` service block, so no member payload is recompressed and
//! the set is never re-split. That also means a set with a missing part is
//! still editable — exactly the case [`crate::ArchiveEditor`] refuses, because its
//! rewrite paths need every volume.
//!
//! RAR5 splices the block in place (see [`crate::format::rar5::splice`]); RAR4
//! reuses the per-volume header edit engine, which already copies every block
//! of every present volume verbatim and inserts the `CMT` block right after
//! the first volume's main header.

use std::path::Path;

use crate::archive::RarArchive;
use crate::error::{RarError, RarResult};
use crate::format::rar5::RAR5_SIGNATURE;

/// Replace (or, with an empty slice, remove) the archive comment of the volume
/// at `path`, leaving the set's other volumes untouched.
///
/// `comment` is the encoded comment payload — the CLI applies WinRAR's charset
/// conversion before calling in. The volume must belong to a RAR 4.x/5.x
/// archive; header-encrypted RAR5 volumes are refused (the caller rebuilds
/// those instead).
pub fn set_volume_comment(path: impl AsRef<Path>, comment: &[u8]) -> RarResult<()> {
    set_volume_comment_impl(path.as_ref(), comment, None)
}

/// [`set_volume_comment`] for a password-protected archive (an empty password
/// is treated as no password).
pub fn set_volume_comment_with_password(
    path: impl AsRef<Path>,
    comment: &[u8],
    password: impl Into<crate::Password>,
) -> RarResult<()> {
    let password = password.into();
    set_volume_comment_impl(
        path.as_ref(),
        comment,
        (!password.is_empty()).then_some(password.expose()),
    )
}

fn set_volume_comment_impl(path: &Path, comment: &[u8], password: Option<&str>) -> RarResult<()> {
    let head = std::fs::read(path).map_err(|e| RarError::io_context_with("read", path, e))?;
    let sfx =
        crate::detect::sfx_offset_of(&head).ok_or_else(|| RarError::format("not a RAR archive"))?;
    let after = &head[sfx.min(head.len())..];
    if after.starts_with(RAR5_SIGNATURE) {
        return crate::format::rar5::splice::insert_volume_comment(path, comment);
    }
    if !after.starts_with(crate::detect::RAR4_SIGNATURE) {
        return Err(RarError::unsupported(
            "changing the archive comment is only supported for RAR 4.x/5.x volumes",
        ));
    }
    // A salvage scan tolerates the missing parts: the catalog then holds the
    // members the present volumes carry, which is all the per-volume header
    // edit needs (it copies block streams, it never decodes a member). The
    // post-commit re-scan is skipped: it would decode the set and fail on the
    // missing part after the volumes were already written.
    let mut archive = RarArchive::open_salvage(path, password)?;
    // Discovery stops at the missing part, but the volumes after the gap are
    // still part of the set: the per-volume rewrite uses the list both to
    // rewrite and to tell siblings from stale leftovers, so hand it every
    // volume that is on disk.
    let present = crate::fs::volume::present_volume_paths(path);
    if present.len() > archive.volume_paths.len() {
        archive.volume_paths = present;
    }
    crate::archive::edit::rar4::apply_multivolume_edits(
        &mut archive,
        &std::collections::HashMap::new(),
        Some(comment),
        false,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A missing archive keeps the library's `NotFound` category so the CLI
    /// can answer with its own exit code.
    #[test]
    fn missing_volume_is_an_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent.rar");
        let error = set_volume_comment(&path, b"x").unwrap_err();
        assert_eq!(error.code(), crate::ErrorCode::Io);
        assert_eq!(
            error.io_error().map(std::io::Error::kind),
            Some(std::io::ErrorKind::NotFound)
        );
        assert!(
            error.to_string().contains("absent.rar"),
            "the error must name the path: {error}"
        );
    }

    #[test]
    fn password_comment_update_roundtrips() {
        use crate::version::ArchiveVersion;
        use crate::{
            ArchiveReader, ArchiveWriter, CompressionLevel, EntryWriteOptions, WriterOptions,
        };

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("enc.rar");
        let mut writer = ArchiveWriter::create_with(
            &path,
            WriterOptions::new()
                .compression(ArchiveVersion::V29)
                .password("pw")
                .encrypt_headers(true),
        )
        .unwrap();
        writer
            .add_bytes_with(
                "a.txt",
                b"data",
                EntryWriteOptions::new().compression_level(CompressionLevel::STORE),
            )
            .unwrap();
        writer.finish().unwrap();

        set_volume_comment_with_password(&path, b"hello", "pw").unwrap();
        let mut reader = ArchiveReader::open_with_password(&path, "pw").unwrap();
        assert_eq!(reader.comment().unwrap().as_deref(), Some(&b"hello"[..]));
    }
}
