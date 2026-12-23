//! Per-member time and owner metadata: Unix/Win32 conversion, the `FT`/`OW`
//! extra records and the time fields the file header carries.

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::engine::Engine;
use crate::format::rar5::FILE_FLAG_TIME_UNIX;
#[cfg(unix)]
use crate::format::rar5::headers::build_owner_extra_record;
use crate::format::rar5::headers::{file_time_extra_record, file_time_extra_record_windows};

#[cfg(windows)]
use crate::fs::windows;

/// A `SystemTime`'s Unix seconds as the RAR5 4-byte time field: saturated
/// past 2106 (the field's ceiling) rather than wrapped, so the header mtime
/// and the FILE_TIME record agree on what an out-of-range time becomes.
pub(crate) fn unix_time_secs_u32(t: SystemTime) -> u32 {
    u32::try_from(t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()).unwrap_or(u32::MAX)
}

/// Build the FILE_TIME extra record per explicit `-ts` settings (the
/// off-thread parallel batch path has no engine); `None` when no
/// time needs the extra record. On Windows the access/creation times are
/// read through `GetFileTime` (std exposes no access-time API).
#[allow(clippy::too_many_arguments)]
pub(crate) fn time_extra_cfg(
    save_ctime: bool,
    save_atime: bool,
    save_mtime: bool,
    precision_seconds: bool,
    meta: &fs::Metadata,
    _path: &Path,
    mtime: u32,
    mtime_ns: u32,
) -> Option<Vec<u8>> {
    // `-ts1` drops the fractional second everywhere it is read — the header's
    // mtime below as well as the unix/windows ctime/atime reads — so this
    // normalizer must exist on every target, wasm included.
    let ns = |v: u32| if precision_seconds { 0 } else { v };
    let ctime = if save_ctime {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some((meta.ctime(), ns(meta.ctime_nsec() as u32)))
        }
        #[cfg(windows)]
        {
            let _ = meta;
            windows::file_time(_path, false).map(|(s, n)| (s, ns(n)))
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = meta;
            let _ = _path;
            None
        }
    } else {
        None
    };
    let atime = if save_atime {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some((meta.atime(), ns(meta.atime_nsec() as u32)))
        }
        #[cfg(windows)]
        {
            let _ = meta;
            windows::file_time(_path, true).map(|(s, n)| (s, ns(n)))
        }
        #[cfg(not(any(unix, windows)))]
        {
            None
        }
    } else {
        None
    };
    // Keep the signed value here: on Windows a pre-1970 FILETIME is valid
    // and is stored in the FILE_TIME record as-is. The 4-byte Unix form and
    // the legacy header clamp when serialized.
    let mtime = save_mtime.then(|| {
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
    // against WinRAR 7.23).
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
/// off-Unix or when disabled. Off-thread variant of `owner_extra_for`.
pub(crate) fn owner_extra_cfg(save_owner: bool, meta: &fs::Metadata) -> Option<Vec<u8>> {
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

/// Build the FILE_TIME extra record for `meta`, per the current
/// `-ts` settings; `None` when no time needs the extra record.
pub(crate) fn time_extra_for(
    cx: &dyn Engine,
    meta: &fs::Metadata,
    path: &Path,
    mtime: u32,
    mtime_ns: u32,
) -> Option<Vec<u8>> {
    time_extra_cfg(
        cx.write_ctx().meta.ctime,
        cx.write_ctx().meta.atime,
        cx.write_ctx().meta.mtime,
        cx.write_ctx().meta.time_precision_seconds,
        meta,
        path,
        mtime,
        mtime_ns,
    )
}

/// The FILE_TIME record for a member whose only time is `mtime` seconds (a
/// raw-bytes / `-si` member, which has no filesystem metadata), in the
/// running platform's form. `None` when the platform stores the time in the
/// header itself (Unix) or when times are switched off — on Windows the
/// header carries no mtime, so the record is the only carrier.
pub(crate) fn mtime_record(cx: &dyn Engine, mtime: u32) -> Option<Vec<u8>> {
    if !crate::platform::file_time_is_windows() || !cx.write_ctx().meta.mtime || mtime == 0 {
        return None;
    }
    Some(if cx.write_ctx().meta.time_precision_seconds {
        file_time_extra_record(Some((u64::from(mtime), 0u32)), None, None)
    } else {
        file_time_extra_record_windows(Some((i64::from(mtime), 0u32)), None, None)
    })
}

/// Build the OWNER extra record (numeric uid/gid) when `-ow` is on;
/// `None` off-Unix or when disabled.
pub(crate) fn owner_extra_for(cx: &dyn Engine, meta: &fs::Metadata) -> Option<Vec<u8>> {
    owner_extra_cfg(cx.write_ctx().meta.owner, meta)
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
/// `time_extra_cfg`). This mirrors WinRAR 7.23 byte-for-byte.
pub(crate) fn rar5_time_fields(
    cx: &dyn Engine,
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
    use super::time_extra_cfg;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn pre_epoch_mtime_keeps_its_fraction_in_the_windows_record() {
        let path = std::env::temp_dir().join(format!(
            "rar-rs-htime-{}-{:?}.tmp",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, b"x").unwrap();
        let old = UNIX_EPOCH - Duration::new(315_619_200, 123_456_700);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(old))
            .unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        let record = time_extra_cfg(false, false, true, false, &meta, &path, 0, 0)
            .expect("Windows always carries the mtime in FILE_TIME");
        let parsed = crate::format::rar5::headers::signed_file_times(&record).expect("HTIME");
        assert_eq!(
            parsed.mtime,
            crate::civil_time::system_time_to_unix_signed(old)
        );
        let _ = std::fs::remove_file(&path);
    }
}
