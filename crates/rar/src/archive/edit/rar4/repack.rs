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
use super::volumes::{VolumeEdit, VolumeStage};
use super::{RecoveryChange, ResolvedEdit, edit_plan};
use crate::archive::RarArchive;
use crate::archive::edit::EditMode;
use crate::engine::SolidAppendEntry;
use crate::error::{RarError, RarResult};
use crate::format::dispatch::read::lookup::read_entry_at;
use crate::fs::atomic::StagedFile;
use crate::options::RecoveryRecordChoice;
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
    Ok(target
        .unwrap_or_else(|| archive.legacy_write_codec())
        .writable_version())
}

/// A validated deletion mask and expanded renames, or a deferred append.
pub(crate) struct RepackPlan {
    pub(super) deleted: Vec<bool>,
    pub(super) rename_map: HashMap<usize, String>,
    pub(super) comment: Option<Vec<u8>>,
    pub(super) recovery: Option<RecoveryChange>,
    pub(super) member_comments: Vec<(usize, Option<Vec<u8>>)>,
    pub(super) additions: Vec<SolidAppendEntry>,
}

pub(crate) struct VolumeRepackPlan {
    pub(crate) members: RepackPlan,
    pub(crate) solid: bool,
    pub(crate) old_numbering: bool,
    pub(crate) volume_sizes: Vec<u64>,
}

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

impl RepackPlan {
    pub(super) fn emit_survivors(
        &self,
        source: &mut RarArchive,
        output: &mut RarArchive,
    ) -> RarResult<()> {
        repack_password(source, output.header_encryption)?;
        write_members(source, output, self.kept_members(source), Vec::new())
    }
    pub(crate) fn append(
        entry_count: usize,
        additions: Vec<SolidAppendEntry>,
        comment: Option<Vec<u8>>,
    ) -> Self {
        Self {
            deleted: vec![false; entry_count],
            rename_map: HashMap::new(),
            comment,
            recovery: None,
            member_comments: Vec::new(),
            additions,
        }
    }

    fn final_comment(&self, archive: &RarArchive) -> RarResult<Option<Vec<u8>>> {
        match self.comment.as_deref() {
            Some([]) => Ok(None),
            Some(bytes) => Ok(Some(bytes.to_vec())),
            None => read_comment(archive),
        }
    }

    fn kept_members(&self, archive: &RarArchive) -> Vec<KeptMember> {
        let mut kept: Vec<KeptMember> = Vec::new();
        for (i, entry) in archive.entries.iter().enumerate() {
            if self.deleted[i] {
                continue;
            }
            let name = self
                .rename_map
                .get(&i)
                .cloned()
                .unwrap_or_else(|| entry.header.name.clone());
            let comment = self
                .member_comments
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

        kept
    }
}

/// Repacking must not spread a password to plain survivors, or lose it on
/// deferred additions. `-hp` also needs it while writing the main header.
fn repack_password(archive: &RarArchive, hp: bool) -> RarResult<Option<crate::Password>> {
    let password = archive.password.clone().filter(|pw| !pw.is_empty());
    if password.is_none() && (hp || archive.entries.iter().any(|e| e.is_encrypted())) {
        let kind = if hp {
            "header-encrypted (-hp)"
        } else {
            "member-encrypted (-p)"
        };
        return Err(RarError::encrypted(format!(
            "repacking a {kind} RAR4 archive requires its password"
        )));
    }
    Ok(password)
}

/// The same member policy applies to single-volume solid chains and to
/// volume sets. Decode in order with CRC verification before re-encoding.
fn write_members(
    archive: &mut RarArchive,
    writer: &mut RarArchive,
    mut kept: Vec<KeptMember>,
    additions: Vec<SolidAppendEntry>,
) -> RarResult<()> {
    use crate::format::rar4::write::add::{self, Rar4PreparedMember, add_rar4_data};
    let password = writer.password.clone();
    // A later RR rewrite must not undo a dictionary cap already applied
    // to an appended member. Preserve each independent window, or choose
    // one common cap before the first compressed file of a solid run.
    let requested = if additions.is_empty() {
        writer.write_ctx().solid.rar4_dict_bits_cap
    } else {
        archive.write_ctx().solid.rar4_dict_bits_cap
    };
    let solid = writer.write_ctx().solid.mode;
    // A RAR 1.5 Solid chain is position-based. When removing its head
    // promotes a STORE fallback to first file, re-encode that survivor as
    // the new head. This never changes an explicit STORE on a new input.
    if solid
        && writer.write_ctx().solid.rar4_unp_ver == 15
        && let Some(first) = kept.iter_mut().find(|m| !archive.entries[m.index].is_dir())
        && first.level == 0
        && let Some(head) = archive.entries.iter().find(|e| !e.is_dir())
        && (head.header.comp_method != 0 || !archive.archive_solid)
    {
        first.level = head.header.comp_method.max(1);
    }
    let chain_cap = solid
        .then(|| {
            kept.iter()
                .filter(|m| m.level != 0)
                .map(|m| archive.entries[m.index].header.comp_dict_size)
                .chain(requested)
                .min()
        })
        .flatten();
    for member in kept {
        archive.check_cancel()?;
        let index = member.index;
        writer.password = if writer.header_encryption || archive.entries[index].is_encrypted() {
            password.clone()
        } else {
            None
        };
        if archive.entries[index].is_dir() {
            // A catalog name need not end with '/'. Carry the actual
            // directory marker and never run this header through a codec.
            add::emit_pending_rar4_comment(writer)?;
            let method = crate::format::rar4::RAR4_METHOD_STORE;
            let solid_continuation = add::track_rar4_solid_member(writer, method, 0);
            let header = &archive.entries[index].header;
            add::emit_rar4_member(
                writer,
                Rar4PreparedMember {
                    name: member.name,
                    mtime: member.mtime,
                    mtime_ns: member.mtime_ns,
                    ctime: header.ctime.map(|(secs, ns)| (secs as u32, ns)),
                    atime: header.atime.map(|(secs, ns)| (secs as u32, ns)),
                    file_size: 0,
                    file_crc: 0,
                    packed: Vec::new(),
                    method,
                    attr: member.attr,
                    level: 0,
                    solid_continuation,
                    comment: member.comment,
                    is_dir: true,
                },
            )?;
            continue;
        }
        let data = read_entry_at(archive, index, &crate::options::DecodeSpec::default())?;
        let header = &archive.entries[index].header;
        writer.write_ctx_mut().solid.rar4_dict_bits_cap = if solid {
            chain_cap
        } else {
            Some(header.comp_dict_size)
        };
        add_rar4_data(
            writer,
            member.name,
            data,
            member.level,
            member.mtime,
            member.mtime_ns,
            member.comment,
            Some(member.attr),
            header.ctime.map(|(secs, ns)| (secs as u32, ns)),
            header.atime.map(|(secs, ns)| (secs as u32, ns)),
        )?;
    }
    writer.password = password;
    writer.write_ctx_mut().solid.rar4_dict_bits_cap = chain_cap.or(requested);
    for entry in additions {
        archive.check_cancel()?;
        add_rar4_data(
            writer,
            entry.name,
            entry.data,
            entry.level,
            entry.mtime,
            entry.mtime_ns,
            None,
            Some(entry.attr),
            entry.ctime,
            entry.atime,
        )?;
    }
    Ok(())
}

/// Repack a solid RAR4 archive (ADR 0005 stage C): every member is decoded
/// in chain order and re-encoded into a fresh solid archive, then the
/// comment and recovery record are applied structurally and the result
/// replaces the original atomically. Mirrors WinRAR 7.21+'s full-archive
/// repacking. Deferred additions follow all surviving members.
pub(crate) fn repack_solid_archive(archive: &mut RarArchive, plan: RepackPlan) -> RarResult<()> {
    // The fresh archive is written with the source's member generation so
    // the matching legacy encoder reproduces the chain (RAR 1.5 adaptive
    // Huffman, RAR 2.x LZSS+Huffman, RAR 3.x+). A solid chain cannot mix
    // codecs, so a mixed archive keeps the clear refusal.
    let target_version = solid_repack_version(archive)?;

    let final_comment = plan.final_comment(archive)?;
    let hp = archive_is_header_encrypted(archive)? || archive.header_encryption;
    let password = repack_password(archive, hp)?;
    // Only inherited strength scales with the repacked prefix. An explicit
    // sector count must reach the staged structural edit unchanged.
    let recovery = match plan.recovery {
        Some(RecoveryChange::Percent(0)) => None,
        Some(change) => Some(change),
        None => {
            let hp_bytes = if hp {
                header_password(archive).map(str::as_bytes)
            } else {
                None
            };
            scan_protect_file(&archive.path, hp_bytes)?
                .protect
                .map(|protect| {
                    let prefix_len = protect.block_offset.max(1) as u64;
                    let percent =
                        ((u64::from(protect.rec_sectors) * 51_200) / prefix_len).clamp(1, 100);
                    RecoveryChange::Percent(percent as u8)
                })
        }
    };

    let (output, _) = StagedFile::create(&archive.path)?;
    {
        let kept = plan.kept_members(archive);
        // Decode every member in chain order (deleted ones included — their
        // compressed data references the shared window) and re-encode the
        // kept members into a fresh solid archive.
        {
            let prefix = if archive.sfx_offset == 0 {
                None
            } else {
                Some((fs::File::open(&archive.path)?, archive.sfx_offset))
            };
            let mut writer = crate::archive::RarArchive::create_prefixed(
                output.path(),
                crate::options::CreateOptions {
                    compression: target_version,
                    solid: crate::options::compression::SolidMode::Continuous,
                    password: password.clone(),
                    encrypt_headers: hp,
                    ..Default::default()
                },
                prefix,
            )
            .map_err(|e| RarError::format(format!("repack: create staged archive: {e:?}")))?;
            // The comment is emitted by the writer (it must precede every
            // member and has to be header-encrypted on a `-hp` archive).
            crate::format::rar4::write::add::set_rar4_writer_comment(&mut writer, final_comment);
            write_members(archive, &mut writer, kept, plan.additions)?;
            writer.close()?;
        }
        // The recovery record lands on the staged archive through the same
        // structural engine (it is header-level; the solid members are
        // untouched by it). The comment already came from the writer, so the
        // staged rewrite is only needed when a record has to be built.
        if let Some(recovery) = recovery {
            let mut staged = match password.as_deref() {
                Some(pw) => RarArchive::open_with_password(output.path(), pw),
                None => RarArchive::open(output.path()),
            }
            .map_err(|e| RarError::format(format!("repack: reopen staged archive: {e:?}")))?;
            edit_plan(
                &mut staged,
                ResolvedEdit {
                    recovery: Some(recovery),
                    ..Default::default()
                },
                EditMode::Apply,
            )?;
        }
    }
    archive
        .edit_commit
        .install(&archive.path, || output.commit())?;
    crate::format::dispatch::read::open::open_read(archive)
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
    Ok(target
        .unwrap_or_else(|| archive.legacy_write_codec())
        .writable_version())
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
pub(crate) fn repack_multivolume_archive(
    archive: &mut RarArchive,
    plan: VolumeRepackPlan,
) -> RarResult<()> {
    let VolumeRepackPlan {
        members,
        solid,
        old_numbering,
        mut volume_sizes,
    } = plan;
    if archive.sfx_offset != 0 {
        return Err(RarError::unsupported(
            "repacking a multi-volume self-extracting RAR4 set is not supported",
        ));
    }
    let target_version = set_repack_version(archive)?;
    let hp = archive_is_header_encrypted(archive)? || archive.header_encryption;
    let password = repack_password(archive, hp)?;
    let final_comment = members.final_comment(archive)?;
    let first = first_volume(archive).to_path_buf();

    // An append may retain the schedule from before a deletion shrank the
    // staged set. Otherwise infer it from all parts except the short tail.
    if volume_sizes.is_empty() {
        volume_sizes = crate::archive::edit::volumes::inherited_limits(&archive.volume_paths)?;
    }
    let volume_size = volume_sizes.first().copied();

    // Recovery shape: an explicit request wins, otherwise each volume keeps a
    // record of the first volume's strength (WinRAR writes one per volume).
    let recovery = match members.recovery {
        Some(RecoveryChange::Percent(0)) => RecoveryRecordChoice::None,
        Some(RecoveryChange::Percent(percent)) => RecoveryRecordChoice::Percent(percent),
        Some(RecoveryChange::Sectors(count)) => RecoveryRecordChoice::Sectors(count),
        None => {
            let hp_bytes = if hp {
                header_password(archive).map(str::as_bytes)
            } else {
                None
            };
            match scan_protect_file(&first, hp_bytes)?.protect {
                Some(protect) => RecoveryRecordChoice::Sectors(protect.rec_sectors),
                None => RecoveryRecordChoice::None,
            }
        }
    };

    let kept = members.kept_members(archive);
    let staging = VolumeStage::new(&first)?;
    {
        let staged_path = staging.writer_path();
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
                    password: password.clone(),
                    encrypt_headers: hp,
                    volume_size,
                    volume_sizes,
                    old_numbering: old_numbering && volume_size.is_some(),
                    // Keep the set's `.partNN.rar` shape even if the edit
                    // shrinks it to one volume: this is an edit of an existing
                    // set, not a fresh `-v` create (matching the RAR5 edit
                    // path, which installs its own names).
                    demote_single_volume: false,
                    recovery,
                    ..Default::default()
                },
            )?;
            crate::format::rar4::write::add::set_rar4_writer_comment(&mut writer, final_comment);
            write_members(archive, &mut writer, kept, members.additions)?;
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
                read_entry_at(&mut staged, index, &crate::options::DecodeSpec::default())?;
            }
        }

        let finals = staging.commit(archive, staged_volumes, VolumeEdit::Repack)?;
        archive.path = finals[0].clone();
        archive.volume_paths = finals;
    }
    crate::format::dispatch::read::open::open_read(archive)
}
