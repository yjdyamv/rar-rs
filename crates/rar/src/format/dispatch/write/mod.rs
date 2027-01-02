//! Format-neutral write operations shared by the RAR13, RAR4 and RAR5
//! pipelines: the member-addition dispatchers, batch progress/sequential
//! fallback and solid-chain state resets.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::engine::{BatchEntry, WriteEngine};
use crate::error::{RarError, RarResult};

/// Whether a *whole-member* legacy RAR 1.5–4.x payload should be stored
/// instead of encoded.
///
/// Those encoders build an `O(input)` token vector before emitting anything, so
/// a random-data member (media, archives, encrypted files) would allocate
/// hundreds of MiB for a guaranteed-losing encode. The shared stride probe —
/// the same gate the RAR5 path uses — routes such members straight to STORE.
/// Level 0 already stores, and a member with distant byte-identical copies is
/// still compressible (the probe's repeat escape hatch keeps it).
pub(crate) fn whole_member_is_incompressible(data: &[u8], level: u8) -> bool {
    level != 0 && crate::codec::primitives::incompressible::sample_is_incompressible(data, level)
}

/// Derive an archive member name from a filesystem path when the caller did
/// not supply one. Root paths (`/`, `C:\`) have no final component; that is
/// a caller error rather than an internal invariant, so it maps to
/// `InvalidOption` instead of panicking on `file_name().unwrap()`.
pub(crate) fn archive_name_from_path(path: &Path) -> RarResult<String> {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| {
            RarError::invalid_option(format!(
                "cannot derive an archive name from {}; pass an explicit name",
                path.display()
            ))
        })
}

/// Reject a missing input path with the same `NotFound` error the add
/// pipelines have always reported.
fn require_existing_path(path: &Path) -> RarResult<()> {
    if path.exists() {
        return Ok(());
    }
    Err(RarError::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        format!("path not found: {}", path.display()),
    )))
}

/// Optional creation/change and access times, before format-specific
/// clamping. Reading the selected path for a digest may have changed atime.
pub(crate) type ExtraTimes = (Option<(i64, u32)>, Option<(i64, u32)>);

pub(crate) fn extra_times(
    settings: &crate::engine::MetadataSettings,
    meta: &fs::Metadata,
    path: &Path,
) -> ExtraTimes {
    let ctime = settings
        .ctime
        .then(|| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                Some((meta.ctime(), meta.ctime_nsec() as u32))
            }
            #[cfg(not(unix))]
            meta.created()
                .ok()
                .and_then(crate::civil_time::system_time_to_unix_signed)
        })
        .flatten();
    let atime = settings
        .atime
        .then(|| {
            settings
                .original_atimes
                .get(path)
                .copied()
                .or_else(|| meta.accessed().ok())
                .and_then(crate::civil_time::system_time_to_unix_signed)
        })
        .flatten();
    let precision = |(s, n)| {
        (
            s,
            if settings.time_precision_seconds {
                0
            } else {
                n
            },
        )
    };
    (ctime.map(precision), atime.map(precision))
}

/// Split a filesystem timestamp into the `(seconds, nanoseconds)` fields
/// the archive writers take. A failed `modified()` call falls back to the
/// current time; pre-epoch instants clamp to `(0, 0)` and later seconds
/// saturate at `u32::MAX` instead of wrapping on the 32-bit DOS/RAR4 time
/// field.
pub(crate) fn mtime_secs_nanos(meta: &fs::Metadata) -> (u32, u32) {
    let time = meta.modified().unwrap_or_else(|_| SystemTime::now());
    let (secs, ns) = crate::civil_time::system_time_to_unix_signed(time).unwrap_or((0, 0));
    if secs < 0 {
        (0, 0)
    } else {
        (crate::civil_time::clamp_unix_secs_u32(secs), ns)
    }
}

/// The current Unix time as the `(seconds, nanoseconds)` pair used by the
/// `add_bytes` pipelines.
fn now_unix_secs_nanos() -> (u32, u32) {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (
        crate::civil_time::clamp_unix_secs_u32(duration.as_secs() as i64),
        duration.subsec_nanos(),
    )
}

/// Add a file from the filesystem to the archive.
pub(crate) fn add_path(
    cx: &mut dyn WriteEngine,
    path: impl AsRef<Path>,
    compression_level: u8,
) -> RarResult<()> {
    cx.check_cancel()?;
    let path = path.as_ref();
    require_existing_path(path)?;

    if path.is_dir() {
        add_directory_recursive(cx, path, None, true, compression_level)
    } else {
        add_file(cx, path, None, compression_level)
    }
}

/// Add a file or directory to the archive under a custom archive name.
///
/// `arcname` overrides the entry name in the archive. For directories the
/// children keep the same relative layout beneath `arcname`.
pub(crate) fn add_path_as(
    cx: &mut dyn WriteEngine,
    path: impl AsRef<Path>,
    arcname: &str,
    compression_level: u8,
) -> RarResult<()> {
    cx.check_cancel()?;
    let path = path.as_ref();
    require_existing_path(path)?;

    let arcname = arcname.replace('\\', "/");
    let arcname = arcname.trim_start_matches('/').to_string();

    if path.is_dir() {
        add_directory_recursive(cx, path, Some(&arcname), true, compression_level)
    } else {
        add_file(cx, path, Some(&arcname), compression_level)
    }
}

/// The container-neutral file dispatcher: RAR 1.3/1.4 uses its own
/// DOS-era pipeline, RAR4 the legacy one, RAR5 the modern one.
pub(crate) fn add_file(
    cx: &mut dyn WriteEngine,
    path: &Path,
    arcname: Option<&str>,
    level: u8,
) -> RarResult<()> {
    if cx.family().is_rar13() {
        crate::format::rar13::write::add_file_rar13(cx, path, arcname, level)
    } else if cx.family().is_rar15_to40() {
        crate::format::rar4::write::add::add_file_rar4(cx, path, arcname, level)
    } else {
        crate::format::rar5::write::add::add_file_rar5(cx, path, arcname, level)
    }
}

/// Add raw bytes as a named file in the archive.
pub(crate) fn add_bytes(
    cx: &mut dyn WriteEngine,
    arcname: &str,
    data: &[u8],
    compression_level: u8,
) -> RarResult<()> {
    cx.check_cancel()?;
    if cx.family().is_rar13() {
        let name = arcname.replace('\\', "/");
        let (mtime, mtime_ns) = now_unix_secs_nanos();
        return crate::format::rar13::write::add_rar13_data(
            cx,
            name,
            data.to_vec(),
            compression_level,
            mtime,
            mtime_ns,
            None,
        );
    }
    if cx.family().is_rar15_to40() {
        // RAR4 members are encoded through the same pipeline as
        // `add_file_rar4` (CRC, LZ/PPMd/filter/STORE candidates,
        // per-member encryption, volume splitting) with the current
        // time as the timestamp.
        let name = arcname.replace('\\', "/");
        let (mtime, mtime_ns) = now_unix_secs_nanos();
        return crate::format::rar4::write::add::add_rar4_data(
            cx,
            name,
            data.to_vec(),
            compression_level,
            mtime,
            mtime_ns,
            None,
            None,
            None,
            None,
        );
    }
    crate::format::rar5::write::add::add_bytes_rar5(cx, arcname, data, compression_level)
}

/// Whether a directory keeps the RAR29 solid chain instead of resetting it:
/// WinRAR flags a `-ma4 -s` directory `FHD_SOLID` like any later member (it
/// stores nothing, so the window is untouched), and resetting here would drop
/// the flag and split a chain that has an unsorted middle directory.
fn rar4_solid_dir_keeps_chain(cx: &dyn WriteEngine) -> bool {
    cx.write_ctx().solid.mode
        && crate::version::LegacyCodec::from_unp_ver(cx.write_ctx().solid.rar4_unp_ver)
            == Some(crate::version::LegacyCodec::Rar29)
}

/// Add a directory entry only (no recursion).
///
/// Writes the directory header without traversing children. Callers that
/// enumerate files themselves (e.g. with exclusion filtering) use this to
/// keep empty directories and the directory structure in the archive.
pub(crate) fn add_directory(
    cx: &mut dyn WriteEngine,
    path: impl AsRef<Path>,
    arcname: &str,
) -> RarResult<()> {
    cx.check_cancel()?;
    let path = path.as_ref();
    if !solid_chain_is_position_derived(cx) && !rar4_solid_dir_keeps_chain(cx) {
        reset_solid_chain(cx);
    }
    let name = arcname.replace('\\', "/").trim_end_matches('/').to_string();

    let meta = fs::metadata(path)?;
    let (mtime, mtime_ns) = mtime_secs_nanos(&meta);

    if cx.family().is_rar13() {
        return crate::format::rar13::write::write_rar13_dir_entry(cx, &name, mtime, mtime_ns);
    }
    if cx.family().is_rar15_to40() {
        return crate::format::rar4::write::add::write_rar4_dir_entry(
            cx, &name, &meta, mtime, mtime_ns, path,
        );
    }
    crate::format::rar5::write::add::write_rar5_dir_entry(cx, &name, &meta, mtime, mtime_ns, path)
}

/// Add a directory, optionally recursing into its children.
fn add_directory_recursive(
    cx: &mut dyn WriteEngine,
    path: &Path,
    arcname: Option<&str>,
    recursive: bool,
    level: u8,
) -> RarResult<()> {
    let mut ancestors = HashSet::new();
    add_directory_inner(cx, path, arcname, recursive, level, &mut ancestors)
}

/// [`add_directory`] carrying the canonical identities of the
/// directory chain currently being walked. A symlink or junction loop
/// (`root/loop -> root`) resolved by `is_dir()` would otherwise recurse
/// until the path-length limit and fail mid-add; the loop edge is
/// skipped instead. Only the ancestor chain is recorded: `canonicalize`
/// maps a junction/symlink to its target, so an identity is on the set
/// exactly while one of its aliases is being walked and two sibling
/// links to the same directory are both traversed. Keeping every
/// identity in one whole-tree set instead dropped the second alias (and
/// its whole subtree) as if it were a cycle.
///
/// An identity is removed when its subtree finishes; an error aborts the
/// whole add (every caller propagates), so no stale entry can survive
/// into a sibling.
fn add_directory_inner(
    cx: &mut dyn WriteEngine,
    path: &Path,
    arcname: Option<&str>,
    recursive: bool,
    level: u8,
    ancestors: &mut HashSet<PathBuf>,
) -> RarResult<()> {
    let identity = canonical_directory_id(path);
    if ancestors.contains(&identity) {
        return Ok(());
    }
    ancestors.insert(identity.clone());
    // A RAR29 directory just continues the solid chain — WinRAR flags it
    // `FHD_SOLID` like any later member — so resetting here would drop the
    // flag and (with an unsorted chain) split the run. RAR 1.5 is
    // position-derived (no reset either); the other families keep the reset.
    if !solid_chain_is_position_derived(cx) && !rar4_solid_dir_keeps_chain(cx) {
        reset_solid_chain(cx);
    }
    let name = match arcname {
        Some(s) => s.to_string(),
        None => archive_name_from_path(path)?,
    };
    let name = name.replace('\\', "/").trim_end_matches('/').to_string();

    let meta = fs::metadata(path)?;
    let (mtime, mtime_ns) = mtime_secs_nanos(&meta);
    if cx.family().is_rar13() {
        crate::format::rar13::write::write_rar13_dir_entry(cx, &name, mtime, mtime_ns)?;
    } else if cx.family().is_rar15_to40() {
        crate::format::rar4::write::add::write_rar4_dir_entry(
            cx, &name, &meta, mtime, mtime_ns, path,
        )?;
    } else {
        crate::format::rar5::write::add::write_rar5_dir_entry(
            cx, &name, &meta, mtime, mtime_ns, path,
        )?;
    }

    if recursive {
        let mut children: Vec<_> = fs::read_dir(path)?.filter_map(|e| e.ok()).collect();
        children.sort_by_key(|e| e.file_name());

        for child in children {
            cx.check_cancel()?;
            let child_path = child.path();
            let child_name = if name.is_empty() {
                child.file_name().to_string_lossy().into_owned()
            } else {
                format!("{name}/{}", child.file_name().to_string_lossy())
            };
            if child_path.is_dir() {
                add_directory_inner(cx, &child_path, Some(&child_name), true, level, ancestors)?;
            } else {
                add_file(cx, &child_path, Some(&child_name), level)?;
            }
        }
    }

    ancestors.remove(&identity);
    Ok(())
}

/// Run the container's parallel batch path when it is eligible.
///
/// `Some` means the wave wrote every member; `None` sends the caller to the
/// serial loop below. Only `parallel` builds have a pool, so the serial loop is
/// the whole path otherwise and this fn does not exist there.
#[cfg(feature = "parallel")]
fn add_batch_parallel(
    cx: &mut dyn WriteEngine,
    entries: &[BatchEntry<'_>],
) -> RarResult<Option<()>> {
    if cx.family().is_rar5_plus()
        && !cx.write_ctx().solid.mode
        && !cx.write_ctx().meta.streams
        && !entries.is_empty()
    {
        return crate::format::rar5::write::batch::add_batch_parallel_rar5(cx, entries).map(Some);
    }
    // RAR4: independent non-solid file members compress in parallel waves too
    // (solid runs stay sequential - shared window; a deferred solid append
    // buffers its additions for the close-time repack and must never
    // stream-write).
    if cx.family().is_rar15_to40()
        && !cx.write_ctx().solid.mode
        && !cx.write_ctx().rar4.solid_append
        && !entries.is_empty()
    {
        // The parallel path writes member headers directly, so the queued
        // archive comment has to go out first (a legacy archive splices it
        // into the main header).
        crate::format::rar4::write::add::emit_pending_rar4_comment(cx)?;
        return crate::format::rar4::write::batch::add_batch_parallel_rar4(cx, entries).map(Some);
    }
    Ok(None)
}

/// One batch through the container's parallel path when eligible,
/// otherwise the sequential fallback; archive order is always preserved.
pub(crate) fn add_batch(cx: &mut dyn WriteEngine, entries: &[BatchEntry<'_>]) -> RarResult<()> {
    cx.check_cancel()?;
    set_rar4_dict_bits(cx, entries)?;
    set_rar5_solid_dict_basis(cx, entries)?;
    #[cfg(feature = "parallel")]
    if add_batch_parallel(cx, entries)?.is_some() {
        return Ok(());
    }
    progress_set_batch_total(cx, entries)?;
    for (i, entry) in entries.iter().enumerate() {
        cx.set_progress_member(i);
        add_batch_entry_sequential(cx, entry)?;
    }
    Ok(())
}

/// Compute the archive-wide RAR4 dictionary/window bits WinRAR declares (the
/// largest member, or the whole run when solid) from the batch, so every
/// member header carries the same value. Single-add streaming has no known
/// member set; emission then falls back to a per-member safe value.
fn set_rar4_dict_bits(cx: &mut dyn WriteEngine, entries: &[BatchEntry<'_>]) -> RarResult<()> {
    if !cx.family().is_rar15_to40() {
        return Ok(());
    }
    let solid = cx.write_ctx().solid.mode;
    let mut max = 0u64;
    let mut sum = 0u64;
    let mut all_store = true;
    for e in entries {
        match e {
            BatchEntry::Bytes { data, level, .. } => {
                max = max.max(data.len() as u64);
                sum = sum.saturating_add(data.len() as u64);
                all_store &= *level == 0;
            }
            BatchEntry::File { path, level, .. } => {
                let len = fs::metadata(path)?.len();
                max = max.max(len);
                sum = sum.saturating_add(len);
                all_store &= *level == 0;
            }
            BatchEntry::Directory { .. } => {}
        }
    }
    let size = if solid { sum } else { max };
    let unp_ver = cx.write_ctx().solid.rar4_unp_ver;
    // A store-only batch is a `-m0` archive, which WinRAR 5.00+ writes with
    // the minimum window even for large members.
    let bits = if all_store && !solid {
        if unp_ver < 29 { 4 } else { 1 }
    } else {
        crate::format::rar4::write::archive_dict_bits(unp_ver, size, solid)
    };
    // A caller `-md` request caps the archive-wide window (never raises it).
    let bits = match cx.write_ctx().solid.rar4_dict_bits_cap {
        Some(cap) => bits.min(cap),
        None => bits,
    };
    cx.write_ctx_mut().solid.rar4_dict_bits = Some(bits);
    Ok(())
}

/// Record the largest compressed member of the batch so a RAR5 solid chain
/// sizes its shared dictionary from the whole set, not from the first member
/// written (see `CompressionSettings::dict_basis` and `solid_dict_params`).
///
/// WinRAR caps a solid dictionary at twice the largest member; the run's one
/// window is built from the chain head's declared dictionary, so a head sized
/// to itself (the previous behaviour) starves every later, larger member. No-op
/// for the legacy families (they have their own dictionary rules) and for
/// non-solid archives.
fn set_rar5_solid_dict_basis(
    cx: &mut dyn WriteEngine,
    entries: &[BatchEntry<'_>],
) -> RarResult<()> {
    if cx.family().is_rar13_to40() || !cx.write_ctx().solid.mode || entries.is_empty() {
        return Ok(());
    }
    let mut max = 0u64;
    for e in entries {
        match e {
            // Only compressed members join the chain; a `-m0` member breaks it.
            BatchEntry::Bytes { data, level, .. } if *level > 0 => {
                max = max.max(data.len() as u64);
            }
            BatchEntry::File { path, level, .. } if *level > 0 => {
                max = max.max(fs::metadata(path)?.len());
            }
            _ => {}
        }
    }
    if max > 0 {
        cx.write_ctx_mut().compression.dict_basis = Some(max);
    }
    Ok(())
}

/// Sum every member's input size so the progress denominator covers the
/// whole batch (parallel waves and sequential members alike).
pub(crate) fn progress_set_batch_total(
    cx: &dyn WriteEngine,
    entries: &[BatchEntry<'_>],
) -> RarResult<()> {
    let mut total = 0u64;
    for e in entries {
        let size = match e {
            BatchEntry::Bytes { data, .. } => data.len() as u64,
            BatchEntry::File { path, .. } => fs::metadata(path)?.len(),
            BatchEntry::Directory { .. } => 0,
        };
        total = total.saturating_add(size);
    }
    if let Some(progress) = cx.progress_handle() {
        progress.set_batch_total(total);
    }
    Ok(())
}

/// Route one batch entry through the format-neutral add* entry points.
pub(crate) fn add_batch_entry_sequential(
    cx: &mut dyn WriteEngine,
    entry: &BatchEntry<'_>,
) -> RarResult<()> {
    cx.check_cancel()?;
    match *entry {
        BatchEntry::Bytes { name, data, level } => add_bytes(cx, name, data, level),
        BatchEntry::File { path, name, level } => match name {
            Some(name) => add_path_as(cx, path, name, level),
            None => add_path(cx, path, level),
        },
        BatchEntry::Directory { path, name } => {
            let name = match name {
                Some(name) => name.to_string(),
                None => path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            };
            add_directory(cx, path, &name)
        }
    }
}

/// Pre-RAR3 (and RAR 1.3/1.4) solid chains are derived from the
/// archive-level `MHD_SOLID` flag and member position: the reader keeps
/// one window across STORE members and directories, so the writer must
/// not drop the carried encoder for them (doing so desynchronises every
/// later member of the run).
pub(crate) fn solid_chain_is_position_derived(cx: &dyn WriteEngine) -> bool {
    cx.family().is_rar13()
        || (cx.family().is_rar15_to40()
            && crate::version::LegacyCodec::from_unp_ver(cx.write_ctx().solid.rar4_unp_ver)
                != Some(crate::version::LegacyCodec::Rar29))
}

/// Drop the solid-chain encoder state (call after any member that does
/// not participate in the LZ window: directories, STORE files, empty
/// files, or when compression fell back to STORE). Position-derived
/// chains call this only when the container can flag the break
/// (`v29` FHD_SOLID, RAR5): see [`solid_chain_is_position_derived`].
pub(crate) fn reset_solid_chain(cx: &mut dyn WriteEngine) {
    clear_solid_chain_state(cx);
    cx.write_ctx_mut().solid.last_ext = None;
}

/// Drop every carried encoder/chain field without touching `last_ext`, for
/// callers that are about to record a new extension.
fn clear_solid_chain_state(cx: &mut dyn WriteEngine) {
    let solid = &mut cx.write_ctx_mut().solid;
    solid.encoder_state = None;
    solid.chain_dict = None;
    solid.rar4_encoder = None;
    solid.legacy_encoder = None;
    solid.rar4_run_has_member = false;
}

/// Reset the solid chain when the next member's file extension differs
/// from the previous one (WinRAR `-se`). No-op unless solid mode is on
/// and `solid_reset` is `PerExtension`. Directories and STORE members
/// break the chain through `reset_solid_chain`, which also clears
/// `last_solid_ext`, so this only needs to run for compressed members.
pub(crate) fn reset_solid_chain_on_extension_change(cx: &mut dyn WriteEngine, name: &str) {
    if !cx.write_ctx().solid.mode
        || cx.write_ctx().solid.reset != crate::options::SolidReset::PerExtension
    {
        return;
    }
    let base = name.trim_end_matches('/');
    let ext = base.rsplit('.').next().unwrap_or("");
    match &cx.write_ctx().solid.last_ext {
        Some(prev) if prev == ext => {}
        _ => {
            clear_solid_chain_state(cx);
            cx.write_ctx_mut().solid.last_ext = Some(ext.to_string());
        }
    }
}

/// Canonical filesystem identity of a directory for recursive-add cycle
/// detection. `canonicalize` resolves symlinks and junctions; when it fails
/// (e.g. overlong paths) the path as given is used as a best effort, so
/// traversal still terminates on identical lexical paths.
fn canonical_directory_id(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::{archive_name_from_path, mtime_secs_nanos};
    use std::path::Path;

    #[test]
    fn mtime_secs_nanos_clamps_pre_epoch_instead_of_wrapping() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mtime.tmp");
        std::fs::write(&path, b"x").unwrap();
        let old = std::time::UNIX_EPOCH - std::time::Duration::from_secs(315_619_200);
        let set = std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(old));
        if set.is_ok() {
            let meta = std::fs::metadata(&path).unwrap();
            assert_eq!(mtime_secs_nanos(&meta).0, 0);
        }
    }

    #[test]
    fn paths_without_a_file_name_are_rejected() {
        for path in [Path::new(".."), Path::new("/")] {
            let err = archive_name_from_path(path).unwrap_err();
            assert!(
                matches!(err, crate::error::RarError::InvalidOption(_)),
                "{path:?}: expected InvalidOption, got {err}"
            );
        }
        assert_eq!(
            archive_name_from_path(Path::new("dir/file.txt")).unwrap(),
            "file.txt"
        );
    }
}
