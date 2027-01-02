//! Per-member time and owner metadata: Unix/Win32 conversion, the `FT`/`OW`
//! extra records and the time fields the file header carries.

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::engine::{MetadataSettings, WriteEngine};
use crate::format::rar5::FILE_FLAG_TIME_UNIX;
#[cfg(unix)]
use crate::format::rar5::headers::build_owner_extra_record;
use crate::format::rar5::headers::{file_time_extra_record, file_time_extra_record_windows};

/// A `SystemTime`'s Unix seconds as the RAR5 4-byte time field: saturated
/// past 2106 (the field's ceiling) rather than wrapped, so the header mtime
/// and the FILE_TIME record agree on what an out-of-range time becomes.
pub(crate) fn unix_time_secs_u32(t: SystemTime) -> u32 {
    u32::try_from(t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()).unwrap_or(u32::MAX)
}

/// A path member's header fields, captured before reading the payload.
/// Serial writes, parallel preparation and in-place replacements must apply
/// identical omission, precision and platform rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileMetadata {
    pub attrs: u64,
    pub mtime: u32,
    pub time_extra: Option<Vec<u8>>,
    pub owner_extra: Option<Vec<u8>>,
}

impl FileMetadata {
    pub(crate) fn capture(settings: &MetadataSettings, meta: &fs::Metadata, path: &Path) -> Self {
        let (mtime, ns) = crate::format::dispatch::write::mtime_secs_nanos(meta);
        Self {
            attrs: crate::platform::file_attributes(meta, settings.ignore_attributes),
            mtime: if settings.mtime { mtime } else { 0 },
            time_extra: time_extra_for(settings, meta, path, mtime, ns),
            owner_extra: owner_extra_cfg(settings.owner, meta),
        }
    }
}

/// Build FILE_TIME from a single metadata snapshot. Never reopen a path
/// for individual fields: it may already refer to a different file.
pub(super) fn time_extra_for(
    settings: &MetadataSettings,
    meta: &fs::Metadata,
    path: &Path,
    mtime: u32,
    mtime_ns: u32,
) -> Option<Vec<u8>> {
    let precision_seconds = settings.time_precision_seconds;
    let ns = |v: u32| if precision_seconds { 0 } else { v };
    let (ctime, atime) = crate::format::dispatch::write::extra_times(settings, meta, path);
    // Keep the signed value here: on Windows a pre-1970 FILETIME is valid
    // and is stored in the FILE_TIME record as-is. The 4-byte Unix form and
    // the legacy header clamp when serialized.
    let mtime = settings.mtime.then(|| {
        meta.modified()
            .ok()
            .and_then(crate::civil_time::system_time_to_unix_signed)
            .map_or((i64::from(mtime), ns(mtime_ns)), |(secs, n)| (secs, ns(n)))
    });
    let present = mtime.is_some() || ctime.is_some() || atime.is_some();
    // Windows keeps its times in the FILETIME form unless the caller asked for
    // whole seconds (`-ts1`), which WinRAR stores in the Unix form.
    let windows_form = crate::platform::file_time_is_windows() && !precision_seconds;
    let clamp = |t: Option<(i64, u32)>| {
        t.map(|(secs, n)| {
            if secs < 0 {
                (0, 0)
            } else {
                (u64::from(crate::civil_time::clamp_unix_secs_u32(secs)), n)
            }
        })
    };
    let (record_mtime, record_ctime, record_atime) = (clamp(mtime), clamp(ctime), clamp(atime));
    // On Windows the record is always the time carrier. On Unix the header's
    // 4-byte mtime already holds a whole-second modification time, so WinRAR
    // writes no record for it and only adds one to carry what the header
    // cannot: a fractional second, or the creation/access times (measured
    // against WinRAR 7.30).
    let needs_record = crate::platform::file_time_is_windows()
        || record_ctime.is_some()
        || record_atime.is_some()
        || record_mtime.is_some_and(|(_, sub)| sub != 0);
    (present && needs_record).then(|| {
        if windows_form {
            file_time_extra_record_windows(mtime, ctime, atime)
        } else {
            file_time_extra_record(record_mtime, record_ctime, record_atime)
        }
    })
}

/// Build the OWNER extra record (numeric uid/gid) per `-ow`; `None`
/// off-Unix or when disabled.
fn owner_extra_cfg(save_owner: bool, meta: &fs::Metadata) -> Option<Vec<u8>> {
    if !save_owner {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(build_owner_extra_record(
            &meta.uid().to_string(),
            &meta.gid().to_string(),
        ))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

/// The FILE_TIME record for a member whose only time is `mtime` seconds (a
/// raw-bytes / `-si` member, which has no filesystem metadata), in the
/// running platform's form. `None` when the platform stores the time in the
/// header itself (Unix) or when times are switched off — on Windows the
/// header carries no mtime, so the record is the only carrier.
pub(crate) fn mtime_record(cx: &dyn WriteEngine, mtime: u32) -> Option<Vec<u8>> {
    if !crate::platform::file_time_is_windows() || !cx.write_ctx().meta.mtime || mtime == 0 {
        return None;
    }
    Some(if cx.write_ctx().meta.time_precision_seconds {
        file_time_extra_record(Some((u64::from(mtime), 0u32)), None, None)
    } else {
        file_time_extra_record_windows(Some((i64::from(mtime), 0u32)), None, None)
    })
}

/// Effective header time and file flags for a RAR5 member: `-tsm-`
/// (`save_mtime == false`) omits the time field entirely, like WinRAR, and so
/// does an all-zero time — the "unknown" sentinel the reader renders as
/// `????-??-??` (e.g. a redirect created without one).
///
/// The 4-byte Unix mtime field and the FILE_TIME record are never both
/// present. Windows never uses the header field — WinRAR clears
/// `FILE_FLAG_TIME_UNIX` and keeps the times in the FILE_TIME record (as
/// FILETIME, unless `-ts1` asks for whole seconds) — and on Unix the header
/// field is used only when there is no record, i.e. a whole-second
/// modification time with no creation/access time (`has_time_record`; see
/// `time_extra_for`). This mirrors WinRAR 7.30 byte-for-byte.
pub(crate) fn rar5_time_fields(
    cx: &dyn WriteEngine,
    mtime: u32,
    flags: u64,
    has_time_record: bool,
) -> (u32, u64) {
    if cx.write_ctx().meta.mtime
        && mtime != 0
        && !crate::platform::file_time_is_windows()
        && !has_time_record
    {
        (mtime, flags)
    } else {
        (0, flags & !FILE_FLAG_TIME_UNIX)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::{MetadataSettings, time_extra_for};
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn pre_epoch_mtime_keeps_its_fraction_in_the_windows_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("htime.tmp");
        std::fs::write(&path, b"x").unwrap();
        let old = UNIX_EPOCH - Duration::new(315_619_200, 123_456_700);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        let record = time_extra_for(&MetadataSettings::default(), &meta, &path, 0, 0)
            .expect("Windows always carries the mtime in FILE_TIME");
        let parsed = crate::format::rar5::headers::signed_file_times(&record).expect("HTIME");
        assert_eq!(
            parsed.mtime,
            crate::civil_time::system_time_to_unix_signed(old)
        );
    }
}
