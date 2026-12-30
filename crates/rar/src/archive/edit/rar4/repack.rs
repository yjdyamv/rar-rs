//! Whole-archive repack of a solid RAR4 archive (ADR 0005 stage C).
//!
//! Every member is decoded in chain order through the shared window and
//! re-encoded into a fresh solid archive — same order, minus the deleted
//! members, with renames and each member's original compression level and
//! timestamps — then the comment and recovery record are applied
//! structurally and the result replaces the original atomically. Mirrors
//! WinRAR 7.21+'s full-archive repacking for solid RAR4 edits (the surgical
//! partial reprocess of 7.20 is not reproduced).

use std::collections::HashMap;
use std::fs;

use super::comment::read_comment;
use super::layout::{archive_is_header_encrypted, first_volume, header_password};
use super::transaction::edit_rar4;
use crate::archive::RarArchive;
use crate::archive::edit::rar5::EditSummary;
use crate::engine::SolidAppendEntry;
use crate::error::{RarError, RarResult};
use crate::fs::atomic::{create_temp, install_durable};
use crate::recovery::legacy_rr::scan_protect_file;

/// Member generation the repacked archive is written with, derived from the
/// compressed members: RAR 1.5, RAR 2.x (the `26` alias folds onto the same
/// codec) or RAR 3.x/4.x (likewise `36`). Stored members always declare
/// `unp_ver 20` (`-m0`), so they say nothing about the chain's codec and a
/// normal solid archive with a stored member must not look "mixed"; only two
/// different *compressed* generations are refused.
fn solid_repack_version(archive: &RarArchive) -> RarResult<crate::version::ArchiveVersion> {
    use crate::version::LegacyCodec;

    let mut target: Option<LegacyCodec> = None;
    for entry in archive.entries.iter().filter(|entry| {
        !entry.is_dir() && !crate::format::rar4::is_stored(entry.header.comp_method)
    }) {
        let codec = LegacyCodec::from_unp_ver(entry.header.unp_ver).ok_or_else(|| {
            RarError::unsupported(format!(
                "repacking solid archives with unp_ver {} members is not supported",
                entry.header.unp_ver
            ))
        })?;
        match target {
            None => target = Some(codec),
            Some(existing) if existing == codec => {}
            Some(_) => {
                return Err(RarError::unsupported(
                    "repacking solid archives with mixed member generations is not supported",
                ));
            }
        }
    }
    Ok(target.unwrap_or(LegacyCodec::Rar29).writable_version())
}
/// Whole-archive repack of a solid RAR4 archive (ADR 0005 stage C): every
/// member is decoded in chain order through the shared window and
/// re-encoded into a fresh solid archive — same order, minus the deleted
/// members, with renames and each member's original compression level and
/// timestamp — then the comment and recovery record are applied
/// structurally and the result replaces the original atomically. Mirrors
/// WinRAR 7.21+'s full-archive repacking for solid RAR4 edits (the surgical
/// partial reprocess of 7.20 is not reproduced).
/// One surviving member of a solid repack: the metadata needed to re-emit it
/// (name, level, timestamps, comment), captured before the decode loop borrows
/// the archive mutably.
struct KeptMember {
    /// Index into the original catalog.
    index: usize,
    name: String,
    level: u8,
    mtime: u32,
    mtime_ns: u32,
    comment: Option<Vec<u8>>,
    /// Original host OS and raw attributes to re-emit with the member.
    attr: crate::platform::Rar4Attributes,
}

/// Repack a solid RAR4 archive (ADR 0005 stage C): every member is decoded
/// in chain order and re-encoded into a fresh solid archive, then the
/// comment and recovery record are applied structurally and the result
/// replaces the original atomically. Mirrors WinRAR 7.21+'s full-archive
/// repacking. `additions` (used by the deferred solid-append path) are
/// emitted after the surviving members; `deleted`/`rename_map`/`comment`/
/// `force_rr` carry the editor transaction.
// One parameter per edit dimension the repack has to honour (deletes,
// renames, archive comment, recovery, additions, member comments).
#[allow(clippy::too_many_arguments)]
// The repack drives the legacy create facade on purpose: it needs the RAR4
// member writer (`add_rar4_data`) and the RAR4 comment queue
// (`set_rar4_writer_comment`), neither of which the typed `ArchiveWriter`
// exposes. Routing RAR4 writing through its own module is the breaking-release
// boundary work (audit P1), not a deprecation fix.
pub(crate) fn repack_solid_archive(
    archive: &mut RarArchive,
    deleted: &[bool],
    rename_map: &HashMap<usize, String>,
    comment: Option<&[u8]>,
    force_rr: Option<u8>,
    force_sectors: Option<u32>,
    renamed: usize,
    additions: &[SolidAppendEntry],
    member_comments: &[(usize, Option<Vec<u8>>)],
) -> RarResult<EditSummary> {
    for idx in rename_map.keys() {
        if deleted[*idx] {
            return Err(RarError::invalid_option(
                "cannot rename a member that the same edit deletes",
            ));
        }
    }
    let deleted_count = deleted.iter().filter(|d| **d).count();
    // The fresh archive is written with the source's member generation so
    // the matching legacy encoder reproduces the chain (RAR 1.5 adaptive
    // Huffman, RAR 2.x LZSS+Huffman, RAR 3.x+). A solid chain cannot mix
    // codecs, so a mixed archive keeps the clear refusal.
    let target_version = solid_repack_version(archive)?;

    // The final comment text: the plan's value (empty removes), or the
    // archive's original comment preserved by the repack.
    let final_comment: Option<Vec<u8>> = match comment {
        Some([]) => None,
        Some(bytes) => Some(bytes.to_vec()),
        None => read_comment(archive)?,
    };
    // `-hp`: the fresh archive carries the same protection — the members are
    // re-encoded from their decrypted bytes, so both the data and the
    // headers are re-encrypted with the archive password. `-p` (without
    // `-hp`) must survive the repack too: the members are re-encoded from
    // decrypted bytes into an archive written with the same member password,
    // and a repack without the password would strip the encryption.
    let hp = archive_is_header_encrypted(archive)? || archive.header_encryption;
    let member_encrypted = archive
        .entries
        .iter()
        .any(|entry| entry.header.flags & crate::format::rar4::FHD_PASSWORD as u64 != 0);
    let password = if hp || member_encrypted {
        Some(
            header_password(archive)
                .ok_or_else(|| {
                    RarError::Encrypted(if hp {
                        "repacking a header-encrypted (-hp) RAR4 archive requires its password"
                            .into()
                    } else {
                        "repacking a member-encrypted (-p) RAR4 archive requires its password"
                            .into()
                    })
                })?
                .to_string(),
        )
    } else {
        None
    };
    // Recovery record strength: the explicit count or percent, or an
    // approximation of the original record's strength (the archive is a fresh
    // whole, so the record is rebuilt over it).
    let rr_percent: Option<u8> = if force_rr.is_some() {
        force_rr.filter(|percent| *percent > 0)
    } else {
        let hp_bytes = if hp {
            header_password(archive).map(str::as_bytes)
        } else {
            None
        };
        match scan_protect_file(&archive.path, hp_bytes)?.protect {
            // Either record shape (NEWSUB `Protect+` or the RAR 2.5
            // PROTECT_HEAD) is dropped by the repack; its strength is
            // translated back into a percent for the fresh whole.
            Some(protect) => {
                let prefix_len = protect.block_offset.max(1) as u64;
                let percent =
                    ((u64::from(protect.rec_sectors) * 51_200) / prefix_len).clamp(1, 100);
                Some(percent as u8)
            }
            None => None,
        }
    };

    // Keep-list with the emit metadata captured up front (name, level,
    // mtime, mtime_ns, comment) so the decode loop below can borrow the
    // archive mutably without aliasing its catalog.
    let mut kept: Vec<KeptMember> = Vec::new();
    for (i, entry) in archive.entries.iter().enumerate() {
        if !deleted[i] {
            let name = rename_map
                .get(&i)
                .cloned()
                .unwrap_or_else(|| entry.header.name.clone());
            // A queued SetMemberComment overrides the stored comment for the
            // solid repack (the non-solid path applies the same override in its
            // own rebuild loop below).
            let comment = member_comments
                .iter()
                .find(|(idx, _)| *idx == i)
                .map(|(_, c)| c.clone())
                .unwrap_or_else(|| entry.header.comment.clone());
            // The catalog stores legacy DOS times as local-civil seconds;
            // the writer re-packs from a Unix instant.
            let mtime = if entry.header.format_version == 4 {
                crate::format::dispatch::dos_time::local_civil_to_epoch(entry.header.mtime)
            } else {
                entry.header.mtime
            };
            kept.push(KeptMember {
                index: i,
                name,
                level: entry.header.comp_method,
                mtime,
                mtime_ns: entry.header.mtime_ns.unwrap_or(0),
                comment,
                attr: crate::platform::Rar4Attributes {
                    host_os: entry.header.host_os as u8,
                    value: entry.header.attributes as u32,
                },
            });
        }
    }

    let (tmp_path, _) = create_temp(&archive.path)?;
    let repack = (|| -> RarResult<EditSummary> {
        // Decode every member in chain order (deleted ones included — their
        // compressed data references the shared window) and re-encode the
        // kept members into a fresh solid archive.
        {
            let mut writer = crate::archive::RarArchive::create_with_options(
                &tmp_path,
                crate::options::CreateOptions {
                    compression: target_version,
                    solid: crate::options::compression::SolidMode::Continuous,
                    password: password.as_deref().map(crate::options::Password::from),
                    encrypt_headers: hp,
                    ..Default::default()
                },
            )
            .map_err(|e| RarError::format(format!("repack: create staged archive: {e:?}")))?;
            // The comment is emitted by the writer (it must precede every
            // member and has to be header-encrypted on a `-hp` archive).
            crate::format::rar4::write::add::set_rar4_writer_comment(
                &mut writer,
                final_comment.clone(),
            );
            for kept_member in &kept {
                archive.check_cancel()?;
                // Directory members are zero-byte placeholders: they contribute
                // nothing to the solid window (the decoder skips them), so they
                // are re-emitted with empty data rather than the decoded run.
                let data = if archive.entries[kept_member.index].is_dir() {
                    Vec::new()
                } else {
                    crate::format::rar4::read::rar4_decode_solid_through(
                        archive,
                        kept_member.index,
                        &crate::options::DecodeSpec::default(),
                    )?
                };
                crate::format::rar4::write::add::add_rar4_data(
                    &mut writer,
                    kept_member.name.clone(),
                    data,
                    kept_member.level,
                    kept_member.mtime,
                    kept_member.mtime_ns,
                    kept_member.comment.clone(),
                    Some(kept_member.attr),
                    // Keep the ctime/atime the source archive carried.
                    archive.entries[kept_member.index]
                        .header
                        .ctime
                        .map(|(secs, ns)| (secs as u32, ns)),
                    archive.entries[kept_member.index]
                        .header
                        .atime
                        .map(|(secs, ns)| (secs as u32, ns)),
                )?;
            }
            // Deferred solid-append additions continue the same fresh chain.
            for entry in additions {
                archive.check_cancel()?;
                crate::format::rar4::write::add::add_rar4_data(
                    &mut writer,
                    entry.name.clone(),
                    entry.data.clone(),
                    entry.level,
                    entry.mtime,
                    entry.mtime_ns,
                    None,
                    Some(entry.attr),
                    entry.ctime,
                    entry.atime,
                )?;
            }
            writer.close()?;
        }
        // The recovery record lands on the staged archive through the same
        // structural engine (it is header-level; the solid members are
        // untouched by it). The comment already came from the writer, so the
        // staged rewrite is only needed when a record has to be built.
        let summary = match rr_percent {
            Some(percent) => {
                let mut staged = match password.as_deref() {
                    Some(pw) => crate::archive::RarArchive::open_with_password(&tmp_path, pw),
                    None => crate::archive::RarArchive::open(&tmp_path),
                }
                .map_err(|e| RarError::format(format!("repack: reopen staged archive: {e:?}")))?;
                edit_rar4(&mut staged, &[], &[], None, Some(percent), None, &[])?
            }
            None => match force_sectors {
                Some(count) => {
                    let mut staged = match password.as_deref() {
                        Some(pw) => crate::archive::RarArchive::open_with_password(&tmp_path, pw),
                        None => crate::archive::RarArchive::open(&tmp_path),
                    }
                    .map_err(|e| {
                        RarError::format(format!("repack: reopen staged archive: {e:?}"))
                    })?;
                    edit_rar4(&mut staged, &[], &[], None, None, Some(count), &[])?
                }
                None => EditSummary {
                    deleted: 0,
                    renamed: 0,
                },
            },
        };
        Ok(summary)
    })();

    match repack {
        Ok(mut summary) => {
            install_durable(&tmp_path, &archive.path)?;
            summary.deleted = deleted_count;
            summary.renamed = renamed;
            crate::format::dispatch::read::open::open_read(archive)?;
            Ok(summary)
        }
        Err(error) => {
            let _ = fs::remove_file(&tmp_path);
            Err(error)
        }
    }
}

/// Output generation for a whole-set repack: the newest compressed codec
/// present (Rar29 > Rar20 > Rar15). Unlike a solid chain, a non-solid set may
/// legitimately mix generations; re-encoding the whole set uniformly with the
/// newest one keeps every member readable and avoids the solid-only refusal.
fn set_repack_version(archive: &RarArchive) -> RarResult<crate::version::ArchiveVersion> {
    use crate::version::LegacyCodec;

    fn rank(codec: LegacyCodec) -> u8 {
        match codec {
            LegacyCodec::Rar15 => 0,
            LegacyCodec::Rar20 => 1,
            LegacyCodec::Rar29 => 2,
        }
    }

    let mut target: Option<LegacyCodec> = None;
    for entry in archive.entries.iter().filter(|entry| {
        !entry.is_dir() && !crate::format::rar4::is_stored(entry.header.comp_method)
    }) {
        let codec = LegacyCodec::from_unp_ver(entry.header.unp_ver).ok_or_else(|| {
            RarError::unsupported(format!(
                "repacking multi-volume archives with unp_ver {} members is not supported",
                entry.header.unp_ver
            ))
        })?;
        if target.is_none_or(|existing| rank(codec) > rank(existing)) {
            target = Some(codec);
        }
    }
    Ok(target.unwrap_or(LegacyCodec::Rar29).writable_version())
}

/// Delete members from a multi-volume RAR4 set (and optionally rename the
/// survivors, replace the comment, change the recovery record or rewrite a
/// member comment) by repacking the whole set: every kept member is decoded
/// and re-encoded into a fresh set with the same volume size, numbering
/// policy, solid flag, encryption and parity shape, then the staged volumes
/// replace the old ones atomically (a longer old set and its `.rev` files are
/// retired). Official `rar` refuses `d` on a volume set outright
/// ("Cannot modify volume"); whole-set repacking is the only correct answer
/// because removing bytes from one volume shifts every later member and the
/// parity grid.
#[allow(clippy::too_many_arguments)]
pub(crate) fn repack_multivolume_archive(
    archive: &mut RarArchive,
    deleted: &[bool],
    rename_map: &HashMap<usize, String>,
    comment: Option<&[u8]>,
    force_rr: Option<u8>,
    force_sectors: Option<u32>,
    renamed: usize,
    additions: &[SolidAppendEntry],
    member_comments: &[(usize, Option<Vec<u8>>)],
    solid: bool,
    old_numbering: bool,
    volume_size_override: Option<u64>,
) -> RarResult<EditSummary> {
    for idx in rename_map.keys() {
        if deleted[*idx] {
            return Err(RarError::invalid_option(
                "cannot rename a member that the same edit deletes",
            ));
        }
    }
    if archive.sfx_offset != 0 {
        return Err(RarError::unsupported(
            "repacking a multi-volume self-extracting RAR4 set is not supported",
        ));
    }
    let deleted_count = deleted.iter().filter(|deleted| **deleted).count();
    let target_version = set_repack_version(archive)?;
    let hp = archive_is_header_encrypted(archive)? || archive.header_encryption;
    let member_encrypted = archive
        .entries
        .iter()
        .any(|entry| entry.header.flags & crate::format::rar4::FHD_PASSWORD as u64 != 0);
    let password = if hp || member_encrypted {
        Some(
            header_password(archive)
                .ok_or_else(|| {
                    RarError::Encrypted(if hp {
                        "repacking a header-encrypted (-hp) RAR4 set requires its password".into()
                    } else {
                        "repacking a member-encrypted (-p) RAR4 set requires its password".into()
                    })
                })?
                .to_string(),
        )
    } else {
        None
    };
    let final_comment: Option<Vec<u8>> = match comment {
        Some([]) => None,
        Some(bytes) => Some(bytes.to_vec()),
        None => read_comment(archive)?,
    };
    let first = first_volume(archive).to_path_buf();
    let parent = crate::fs::atomic::parent_dir(&first);
    let base = crate::fs::volume::volume_base_of(&first);

    // Same volume ceiling as the original set (the largest existing volume),
    // unless a size was requested (WinRAR `-v` on an existing archive, which
    // deliberately changes the set's shape then).
    let volume_size = match volume_size_override {
        Some(requested) => requested,
        None => archive
            .volume_paths
            .iter()
            .filter_map(|path| fs::metadata(path).ok())
            .map(|metadata| metadata.len())
            .max()
            .ok_or_else(|| RarError::format("repacking: cannot stat the set's volumes"))?,
    };

    // Recovery shape: an explicit request wins, otherwise each volume keeps a
    // record of the first volume's strength (WinRAR writes one per volume).
    let (rr_percent, rr_sectors) = match (force_rr, force_sectors) {
        (Some(0), _) | (_, Some(0)) => (None, None),
        (Some(percent), _) => (Some(percent), None),
        (_, Some(count)) => (None, Some(count)),
        _ => {
            let hp_bytes = if hp {
                header_password(archive).map(str::as_bytes)
            } else {
                None
            };
            match scan_protect_file(&first, hp_bytes)?.protect {
                Some(protect) => (None, Some(protect.rec_sectors)),
                None => (None, None),
            }
        }
    };

    let mut kept: Vec<KeptMember> = Vec::new();
    for (i, entry) in archive.entries.iter().enumerate() {
        if deleted[i] {
            continue;
        }
        let name = rename_map
            .get(&i)
            .cloned()
            .unwrap_or_else(|| entry.header.name.clone());
        let comment = member_comments
            .iter()
            .find(|(idx, _)| *idx == i)
            .map(|(_, comment)| comment.clone())
            .unwrap_or_else(|| entry.header.comment.clone());
        let mtime = if entry.header.format_version == 4 {
            crate::format::dispatch::dos_time::local_civil_to_epoch(entry.header.mtime)
        } else {
            entry.header.mtime
        };
        kept.push(KeptMember {
            index: i,
            name,
            level: entry.header.comp_method,
            mtime,
            mtime_ns: entry.header.mtime_ns.unwrap_or(0),
            comment,
            attr: crate::platform::Rar4Attributes {
                host_os: entry.header.host_os as u8,
                value: entry.header.attributes as u32,
            },
        });
    }

    let staging = crate::fs::atomic::create_dir_temp(&parent, &base).map_err(RarError::Io)?;
    let staged_path = staging.join(format!("{base}.rar"));
    let result = (|| -> RarResult<EditSummary> {
        {
            let mut writer = crate::archive::RarArchive::create_with_options(
                &staged_path,
                crate::options::CreateOptions {
                    compression: target_version,
                    solid: if solid {
                        crate::options::compression::SolidMode::Continuous
                    } else {
                        crate::options::compression::SolidMode::Disabled
                    },
                    password: password.as_deref().map(crate::options::Password::from),
                    encrypt_headers: hp,
                    volume_size: Some(volume_size),
                    old_numbering,
                    // Keep the set's `.partNN.rar` shape even if the edit
                    // shrinks it to one volume: this is an edit of an existing
                    // set, not a fresh `-v` create (matching the RAR5 edit
                    // path, which installs its own names).
                    demote_single_volume: false,
                    recovery: match (rr_percent, rr_sectors) {
                        (Some(percent), _) => {
                            crate::options::RecoveryRecordChoice::Percent(percent)
                        }
                        (None, Some(sectors)) => {
                            crate::options::RecoveryRecordChoice::Sectors(sectors)
                        }
                        (None, None) => crate::options::RecoveryRecordChoice::None,
                    },
                    ..Default::default()
                },
            )?;
            crate::format::rar4::write::add::set_rar4_writer_comment(
                &mut writer,
                final_comment.clone(),
            );
            for member in &kept {
                archive.check_cancel()?;
                let data = if archive.entries[member.index].is_dir() {
                    Vec::new()
                } else if solid {
                    crate::format::rar4::read::rar4_decode_solid_through(
                        archive,
                        member.index,
                        &crate::options::DecodeSpec::default(),
                    )?
                } else {
                    crate::format::dispatch::read::lookup::read_entry_at(
                        archive,
                        member.index,
                        &crate::options::DecodeSpec::default(),
                    )?
                };
                crate::format::rar4::write::add::add_rar4_data(
                    &mut writer,
                    member.name.clone(),
                    data,
                    member.level,
                    member.mtime,
                    member.mtime_ns,
                    member.comment.clone(),
                    Some(member.attr),
                    // Keep the ctime/atime the source archive carried.
                    archive.entries[member.index]
                        .header
                        .ctime
                        .map(|(secs, ns)| (secs as u32, ns)),
                    archive.entries[member.index]
                        .header
                        .atime
                        .map(|(secs, ns)| (secs as u32, ns)),
                )?;
            }
            for addition in additions {
                archive.check_cancel()?;
                crate::format::rar4::write::add::add_rar4_data(
                    &mut writer,
                    addition.name.clone(),
                    addition.data.clone(),
                    addition.level,
                    addition.mtime,
                    addition.mtime_ns,
                    None,
                    Some(addition.attr),
                    addition.ctime,
                    addition.atime,
                )?;
            }
            writer.close()?;
        }

        let staged_volumes = crate::discover_volumes(&staged_path);
        if staged_volumes.is_empty() {
            return Err(RarError::format("repacking: the staged set has no volumes"));
        }
        // Every member must read back from the staged set before the old
        // volumes are touched (the reader checks size and CRC).
        {
            let mut staged = match password.as_deref() {
                Some(password) => {
                    crate::archive::RarArchive::open_with_password(&staged_volumes[0], password)?
                }
                None => crate::archive::RarArchive::open(&staged_volumes[0])?,
            };
            for index in 0..staged.entries.len() {
                if staged.entries[index].is_dir() {
                    continue;
                }
                crate::format::dispatch::read::lookup::read_entry_at(
                    &mut staged,
                    index,
                    &crate::options::DecodeSpec::default(),
                )?;
            }
        }

        let finals: Vec<std::path::PathBuf> = staged_volumes
            .iter()
            .map(|path| {
                parent.join(
                    path.file_name()
                        .expect("a discovered volume always has a file name"),
                )
            })
            .collect();
        let install: Vec<(std::path::PathBuf, std::path::PathBuf)> = staged_volumes
            .iter()
            .cloned()
            .zip(finals.iter().cloned())
            .collect();
        let old_volume_count = archive.volume_paths.len();
        let existing_revs = crate::fs::volume::stale_volume_paths(
            &parent,
            &base,
            true,
            &archive.volume_paths,
            &crate::recovery::volumes::rar4::rev_name_belongs_to_set,
        );
        // Keep the set's recovery *ratio*: a set with one `.rev` per data
        // volume stays fully protected after the repack, while a sparser set
        // scales its redundancy with the new volume count. Reusing the old
        // count would leave the extra volumes of a grown set unprotected.
        let recovery_count = if existing_revs.is_empty() {
            0
        } else if existing_revs.len() >= old_volume_count.max(1) {
            finals.len()
        } else {
            (existing_revs.len() * finals.len())
                .div_ceil(old_volume_count.max(1))
                .max(1)
        };
        let retire = crate::fs::volume::stale_volume_paths(
            &parent,
            &base,
            true,
            &finals,
            &crate::recovery::volumes::rar4::rev_name_belongs_to_set,
        );
        crate::fs::atomic::commit_files(&parent, &base, &install, &retire)?;
        if !existing_revs.is_empty() {
            match crate::recovery::volumes::rar4::build_recovery_volumes_for_set(
                &finals,
                recovery_count,
            ) {
                Ok(written) => {
                    let retire: Vec<std::path::PathBuf> = existing_revs
                        .iter()
                        .filter(|path| {
                            !written
                                .iter()
                                .any(|new| new.file_name() == path.file_name())
                        })
                        .cloned()
                        .collect();
                    if !retire.is_empty() {
                        crate::fs::atomic::commit_files(&parent, &base, &[], &retire)?;
                    }
                }
                Err(error) => {
                    for path in &existing_revs {
                        let _ = fs::remove_file(path);
                    }
                    return Err(error);
                }
            }
        }
        archive.path = finals[0].clone();
        archive.volume_paths = finals;
        crate::format::dispatch::read::open::open_read(archive)?;
        Ok(EditSummary {
            deleted: deleted_count,
            renamed,
        })
    })();
    let _ = fs::remove_dir_all(&staging);
    result
}
