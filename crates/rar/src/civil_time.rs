//! Legacy civil-time primitives.
//!
//! RAR 1.3–4.x store local wall-clock time in DOS/`u32` header fields. The
//! catalog carries it as "local civil" seconds (a platform-neutral civil
//! encoding, i.e. the local wall clock reinterpreted as UTC), and the same
//! helpers convert it back to an instant when an extracted file's timestamp
//! is restored.
//!
//! These primitives exist so the CLI's `-ts`/`-tl` handling and the legacy
//! format code share one conversion: before this module existed the offset and
//! civil-day math was duplicated on both sides and could drift. The module is
//! `#[doc(hidden)]` and reached as [`crate::internal::time`] — it is plumbing
//! for this repository's front end, not part of the supported API, even though
//! the functions themselves are ordinary value transforms.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Days since 1970-01-01 for a proleptic Gregorian civil date (Howard
/// Hinnant's `days_from_civil`).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = ((m + 9) % 12) as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Inverse of [`days_from_civil`]: the civil date for days since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Real time zones are whole minutes. Snap a raw `local - utc` sample to the
/// nearest minute so a platform clock that lags the high-resolution UTC sample
/// — Windows' `GetLocalTime` only advances on the ~15.6 ms system tick — cannot
/// yield an offset off by a second. A one-second wobble would flip the legacy
/// DOS field's `ADD_SECOND` parity (2-second resolution) and make the encoded
/// timestamp depend on *when* it was read.
#[cfg(any(unix, windows))]
fn snap_to_minute(secs: i64) -> i64 {
    let rem = secs.rem_euclid(60);
    if rem >= 30 {
        secs + (60 - rem)
    } else {
        secs - rem
    }
}

/// Convert Unix seconds (which may be negative for pre-1970 instants) and
/// nanoseconds to a [`SystemTime`]. Returns `None` when the value is outside
/// `SystemTime`'s range or the nanosecond component is not normalized.
pub fn system_time_from_unix(secs: i64, nsec: i64) -> Option<SystemTime> {
    if !(0..1_000_000_000).contains(&nsec) {
        return None;
    }
    let seconds = Duration::from_secs(secs.unsigned_abs());
    let nanos = Duration::from_nanos(nsec as u64);
    if secs >= 0 {
        UNIX_EPOCH.checked_add(seconds.checked_add(nanos)?)
    } else {
        UNIX_EPOCH.checked_sub(seconds)?.checked_add(nanos)
    }
}

/// Convert a [`SystemTime`] to signed Unix seconds and nanoseconds. Unlike
/// `duration_since(UNIX_EPOCH)`, this keeps pre-1970 instants negative.
pub fn system_time_to_unix_signed(time: SystemTime) -> Option<(i64, u32)> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => Some((i64::try_from(d.as_secs()).ok()?, d.subsec_nanos())),
        Err(e) => {
            let d = e.duration();
            let secs = i64::try_from(d.as_secs()).ok()?;
            if d.subsec_nanos() == 0 {
                Some((-secs, 0))
            } else {
                Some((
                    secs.checked_neg()?.checked_sub(1)?,
                    1_000_000_000 - d.subsec_nanos(),
                ))
            }
        }
    }
}

/// Clamp signed Unix seconds to the 4-byte timestamp fields used by RAR4/RAR5
/// Unix headers: pre-epoch becomes 0, post-2106 becomes `u32::MAX`.
pub fn clamp_unix_secs_u32(secs: i64) -> u32 {
    u32::try_from(secs).unwrap_or(if secs < 0 { 0 } else { u32::MAX })
}

/// Current local civil time as `(year, month, day, hour, minute, second)`.
pub fn local_civil_now() -> (i64, u32, u32, u32, u32, u32) {
    #[cfg(windows)]
    {
        let mut st: windows_sys::Win32::Foundation::SYSTEMTIME = unsafe { std::mem::zeroed() };
        unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut st) };
        (
            i64::from(st.wYear),
            u32::from(st.wMonth),
            u32::from(st.wDay),
            u32::from(st.wHour),
            u32::from(st.wMinute),
            u32::from(st.wSecond),
        )
    }
    #[cfg(unix)]
    {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        // `libc::time_t` is a *deprecated alias* on musl >= 1.2 (it moved from
        // 32 to 64 bits) but `localtime_r`'s parameter type is not, and naming
        // the alias is what triggers the warning. `as _` casts to whatever the
        // signature declares — `i64` on musl and on every 64-bit glibc, `i32`
        // on 32-bit glibc — so the conversion stays right on all three without
        // touching the deprecated name. Clamping keeps a bogus pre-1970 clock
        // from wrapping the cast.
        let secs = secs.min(i64::MAX as u64);
        unsafe { libc::localtime_r(&(secs as _), &mut tm) };
        (
            i64::from(tm.tm_year) + 1900,
            (tm.tm_mon + 1) as u32,
            tm.tm_mday as u32,
            tm.tm_hour as u32,
            tm.tm_min as u32,
            tm.tm_sec as u32,
        )
    }
    #[cfg(not(any(windows, unix)))]
    {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let days = (secs / 86_400) as i64;
        let (y, mo, d) = civil_from_days(days);
        let tod = secs % 86_400;
        (
            y,
            mo,
            d,
            (tod / 3600) as u32,
            ((tod % 3600) / 60) as u32,
            (tod % 60) as u32,
        )
    }
}

/// Seconds east of UTC for the local time zone, at "now" (minute precision;
/// targets without a local-time API report UTC).
fn local_offset_secs() -> i64 {
    let utc = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    #[cfg(any(unix, windows))]
    {
        // `local_civil_now` samples the clock separately from `utc`; snap the
        // difference so the two reads can never straddle a second boundary.
        let (y, mo, d, h, mi, s) = local_civil_now();
        snap_to_minute(civil_to_epoch_secs(y, mo, d, h, mi, s) - utc)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = utc;
        0
    }
}

/// Interpret a civil time as if it were UTC, returning Unix seconds.
pub fn civil_to_epoch_secs(y: i64, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
    days_from_civil(y, mo, d) * 86_400 + i64::from(h) * 3600 + i64::from(mi) * 60 + i64::from(s)
}

/// Convert a signed Unix instant to local civil seconds without clamping
/// pre-1970 values to the epoch.
pub fn epoch_to_local_civil_signed(secs: i64) -> i64 {
    secs.saturating_add(local_offset_secs())
}

/// Convert a Unix instant to the "local civil" seconds the legacy catalog
/// stores.
pub fn epoch_to_local_civil(secs: u32) -> u32 {
    epoch_to_local_civil_signed(i64::from(secs)).clamp(0, u32::MAX as i64) as u32
}

/// Convert a legacy "local civil" time back to a Unix instant.
pub fn local_civil_to_epoch(secs: u32) -> u32 {
    (i64::from(secs) - local_offset_secs()).clamp(0, u32::MAX as i64) as u32
}

/// Interpret a *local* civil time as Unix seconds using the current UTC
/// offset. Unlike [`local_civil_to_system_time`], this keeps pre-1970
/// instants instead of clamping them to the epoch.
pub fn local_civil_to_epoch_secs(y: i64, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> i64 {
    civil_to_epoch_secs(y, mo, d, h, mi, s) - local_offset_secs()
}

/// Convert a *local* civil time to a [`SystemTime`] using the current UTC
/// offset.
pub fn local_civil_to_system_time(y: i64, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> SystemTime {
    let local = local_civil_to_epoch_secs(y, mo, d, h, mi, s);
    // A civil date outside `SystemTime`'s range must not panic on the
    // add/subtract. On Windows the earliest representable instant is
    // 1601-01-01 UTC, and the CLI's `-ta0000` (even `-ta1601`, once the local
    // offset is applied) falls below it: subtracting that duration from
    // `UNIX_EPOCH` overflowed. Clamp to the epoch; callers that need true
    // pre-1970 instants use [`local_civil_to_epoch_secs`].
    let delta = Duration::from_secs(local.unsigned_abs());
    if local >= 0 {
        UNIX_EPOCH.checked_add(delta).unwrap_or(UNIX_EPOCH)
    } else {
        UNIX_EPOCH.checked_sub(delta).unwrap_or(UNIX_EPOCH)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        civil_from_days, civil_to_epoch_secs, clamp_unix_secs_u32, days_from_civil,
        local_civil_to_system_time, local_offset_secs, snap_to_minute, system_time_from_unix,
        system_time_to_unix_signed,
    };
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn signed_unix_conversions_keep_pre_epoch_instants() {
        let secs = -315_619_200i64; // 1960-01-01
        let time = system_time_from_unix(secs, 123_456_700).unwrap();
        assert!(time < UNIX_EPOCH);
        assert_eq!(system_time_to_unix_signed(time), Some((secs, 123_456_700)));
        assert_eq!(
            system_time_from_unix(-1, 500_000_000),
            Some(UNIX_EPOCH - Duration::new(1, 0) + Duration::from_nanos(500_000_000))
        );
        assert_eq!(system_time_from_unix(0, 1_000_000_000), None);
        assert_eq!(clamp_unix_secs_u32(-1), 0);
        assert_eq!(clamp_unix_secs_u32(1_700_000_000), 1_700_000_000);
        assert_eq!(clamp_unix_secs_u32(i64::MAX), u32::MAX);
    }

    /// A civil date far below `SystemTime`'s minimum (the CLI's `-ta0000`, and
    /// `-ta1601` once the local offset is applied) must clamp instead of
    /// panicking on `UNIX_EPOCH - Duration`.
    #[test]
    fn out_of_range_civil_dates_clamp_to_the_epoch() {
        assert!(local_civil_to_system_time(0, 1, 1, 0, 0, 0) <= UNIX_EPOCH);
        assert!(local_civil_to_system_time(1600, 1, 1, 0, 0, 0) <= UNIX_EPOCH);
        assert!(local_civil_to_system_time(1601, 1, 1, 0, 0, 0) <= UNIX_EPOCH);
        // A representable future date still lands after the epoch.
        assert!(local_civil_to_system_time(9999, 12, 31, 23, 59, 59) > UNIX_EPOCH);
    }

    #[test]
    fn snap_to_minute_rounds_the_clock_tick_wobble() {
        assert_eq!(snap_to_minute(28_800), 28_800);
        // `GetLocalTime` a tick behind/ahead still lands on the whole minute.
        assert_eq!(snap_to_minute(28_799), 28_800);
        assert_eq!(snap_to_minute(28_801), 28_800);
        assert_eq!(snap_to_minute(-28_799), -28_800);
        assert_eq!(snap_to_minute(-28_801), -28_800);
        assert_eq!(snap_to_minute(0), 0);
    }

    /// Every conversion of one member must see the same offset: a one-second
    /// change flips the 2-second DOS field's `ADD_SECOND` bit, so sequential
    /// and batch writes of the same file would differ byte-for-byte.
    #[test]
    fn local_offset_is_minute_aligned() {
        for _ in 0..200_000 {
            assert_eq!(local_offset_secs() % 60, 0);
        }
    }

    #[test]
    fn civil_day_conversions_are_inverse() {
        for days in [-20_000i64, -1, 0, 1, 19_723, 40_000] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days, "{y}-{m}-{d}");
        }
        // The Unix epoch is day 0, 1970-01-01.
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_to_epoch_secs(1970, 1, 1, 0, 0, 0), 0);
    }

    #[test]
    fn epoch_and_civil_conversions_are_inverse_and_clamped() {
        use super::{epoch_to_local_civil, local_civil_to_epoch};
        let offset = local_offset_secs();
        let max = i64::from(u32::MAX);
        for secs in [0u32, 1, 1_000_000, 1_700_000_000, u32::MAX - 1] {
            // `epoch_to_local_civil` clamps at both ends, so the pair is only
            // an inverse while `secs + offset` is still representable. A
            // negative offset (e.g. TZ=Etc/GMT+12) clamps small inputs to 0;
            // a positive one clamps values near `u32::MAX`.
            let shifted = i64::from(secs) + offset;
            if !(0..=max).contains(&shifted) {
                continue;
            }
            assert_eq!(local_civil_to_epoch(epoch_to_local_civil(secs)), secs);
        }
        // Saturating, not wrapping.
        assert!(epoch_to_local_civil(u32::MAX) >= epoch_to_local_civil(0));
    }
}
