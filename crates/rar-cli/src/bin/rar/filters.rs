//! Time/size/mask filters shared by update, list and test.

/// Read one mask per line from a filter list file (like `-x@listfile`);
/// blank lines are skipped. Uses the shared list-file decoder, so UTF-8
/// BOMs, UTF-16 lists and legacy single-byte encodings behave like `@`
/// list files.
pub(crate) fn read_mask_file(path: &str) -> Result<Vec<String>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read mask list {path}: {e}"))?;
    Ok(crate::listfile::decode(&bytes)
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect())
}

/// Parse a WinRAR date (`-ta`/`-tb`) into Unix seconds. Accepts
/// `YYYY[MM[DD[HH[MM[SS]]]]]`; missing trailing parts default to their
/// minimum (month/day 01, time 00:00:00). The date is a *local* civil date
/// (like `-tk`), so it is resolved through the current UTC offset before it
/// is compared against file mtimes. Dates before 1970 are negative seconds.
pub(crate) fn parse_rar_date(s: &str) -> Result<i64, String> {
    // Reject a sign or stray character instead of silently dropping it
    // (`-ta-2020` must not become the year 2020). WinRAR dates are digits plus
    // `-`/`.`/`:`/space separators and never start with a sign.
    if s.starts_with('-')
        || s.starts_with('+')
        || !s
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, ' ' | '.' | ':' | '-'))
    {
        return Err(format!("invalid date: {s}"));
    }
    let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    let (y, m, d, hh, mm, ss) = match digits.len() {
        4 => (digits.parse::<i64>().unwrap(), 1, 1, 0, 0, 0),
        6 => (
            digits[0..4].parse().unwrap(),
            digits[4..6].parse().unwrap(),
            1,
            0,
            0,
            0,
        ),
        8 => (
            digits[0..4].parse().unwrap(),
            digits[4..6].parse().unwrap(),
            digits[6..8].parse().unwrap(),
            0,
            0,
            0,
        ),
        10 => (
            digits[0..4].parse().unwrap(),
            digits[4..6].parse().unwrap(),
            digits[6..8].parse().unwrap(),
            digits[8..10].parse().unwrap(),
            0,
            0,
        ),
        12 => (
            digits[0..4].parse().unwrap(),
            digits[4..6].parse().unwrap(),
            digits[6..8].parse().unwrap(),
            digits[8..10].parse().unwrap(),
            digits[10..12].parse().unwrap(),
            0,
        ),
        14 => (
            digits[0..4].parse().unwrap(),
            digits[4..6].parse().unwrap(),
            digits[6..8].parse().unwrap(),
            digits[8..10].parse().unwrap(),
            digits[10..12].parse().unwrap(),
            digits[12..14].parse().unwrap(),
        ),
        _ => return Err(format!("invalid date: {s} (use YYYYMMDDHHMMSS)")),
    };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 59 {
        return Err(format!("invalid date: {s}"));
    }
    Ok(rar_rs::internal::time::local_civil_to_epoch_secs(
        y, m, d, hh, mm, ss,
    ))
}

/// Which file timestamp a `-ta`/`-tb`/`-tn`/`-to` filter compares (`m`/`c`/`a`
/// modifiers; `m` is the default when none is named).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum TimeKind {
    Modified,
    Created,
    Accessed,
}

impl TimeKind {
    /// Slot in the per-kind filter table (`m`/`c`/`a`).
    pub(crate) const fn index(self) -> usize {
        match self {
            TimeKind::Modified => 0,
            TimeKind::Created => 1,
            TimeKind::Accessed => 2,
        }
    }
}

/// Parse the leading `m`/`c`/`a`/`o` modifiers of a time filter.
///
/// Returns every named kind (WinRAR's `-tnmc30d` applies the period to both
/// mtime and ctime), whether the `o` modifier asked for OR logic, and the
/// byte offset where the date/period starts. No kind is the default mtime.
fn parse_time_modifiers(s: &str) -> (Vec<TimeKind>, bool, usize) {
    let mut kinds = Vec::new();
    let mut or = false;
    let mut idx = 0;
    for ch in s.chars() {
        match ch {
            'm' => kinds.push(TimeKind::Modified),
            'c' => kinds.push(TimeKind::Created),
            'a' => kinds.push(TimeKind::Accessed),
            'o' => or = true,
            _ => break,
        }
        idx += 1;
    }
    if kinds.is_empty() {
        kinds.push(TimeKind::Modified);
    }
    (kinds, or, idx)
}

/// Parse a WinRAR `-tn`/`-to` filter: optional leading `m`/`c`/`a`/`o`
/// modifiers followed by a period `[<ndays>d][<nhours>h][<nminutes>m][<nseconds>s]`.
/// Returns the time kinds, whether the `o` modifier selected OR logic, and
/// the period in seconds. An empty period is WinRAR's "0 seconds"; a sign or
/// stray character (e.g. `-5d`) is rejected rather than treated as 0.
pub(crate) fn parse_period_filter(s: &str) -> Result<(Vec<TimeKind>, bool, u64), String> {
    let (kinds, or, idx) = parse_time_modifiers(s);
    let period = &s[idx..];
    // An empty period is WinRAR's "0 seconds" (matches everything); a sign or
    // any stray character (`-5d`) is rejected instead of silently becoming 0.
    if !period.is_empty()
        && !period
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, 'd' | 'h' | 'm' | 's'))
    {
        return Err(format!("invalid period: {period}"));
    }
    Ok((kinds, or, parse_period(period)))
}

/// Parse a WinRAR `-ta`/`-tb` filter: the same modifiers followed by a
/// `YYYYMMDDHHMMSS` date (separators allowed, trailing fields omitted).
pub(crate) fn parse_date_filter(s: &str) -> Result<(Vec<TimeKind>, bool, i64), String> {
    let (kinds, or, idx) = parse_time_modifiers(s);
    parse_rar_date(&s[idx..]).map(|date| (kinds, or, date))
}

const NANOS_PER_SEC: i128 = 1_000_000_000;

/// The comparison a time filter applies.
#[derive(Clone, Copy)]
pub(crate) enum TimeBound {
    /// `-ta<date>`: the time is at or after this Unix second (WinRAR
    /// includes a file matching the date exactly). Pre-1970 dates are
    /// negative.
    After(i64),
    /// `-tb<date>`: the time is before it.
    Before(i64),
    /// `-tn<period>`: the time is within the last `period` seconds.
    Newer(u64),
    /// `-to<period>`: the time is older than `period` seconds.
    Older(u64),
}

/// Whether `meta`'s `kind` timestamp satisfies `bound`.
pub(crate) fn bound_matches(
    kind: TimeKind,
    bound: TimeBound,
    meta: &std::fs::Metadata,
    now_ns: i128,
) -> bool {
    let t = file_time(meta, kind);
    match bound {
        TimeBound::After(secs) => t >= i128::from(secs) * NANOS_PER_SEC,
        TimeBound::Before(secs) => t < i128::from(secs) * NANOS_PER_SEC,
        TimeBound::Newer(period) => t >= now_ns.saturating_sub(i128::from(period) * NANOS_PER_SEC),
        TimeBound::Older(period) => t < now_ns.saturating_sub(i128::from(period) * NANOS_PER_SEC),
    }
}

/// Parse a period string `[<ndays>d][<nhours>h][<nminutes>m][<nseconds>s]`
/// into seconds. Anything that does not parse (including a bare number or
/// an empty string) yields 0, matching WinRAR.
fn parse_period(s: &str) -> u64 {
    let mut secs: u64 = 0;
    let mut num = String::new();
    let mut seen_unit = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            num.push(ch);
            continue;
        }
        let mult = match ch {
            'd' => 86400,
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return 0,
        };
        seen_unit = true;
        let n: u64 = num.parse().unwrap_or(0);
        secs = secs.saturating_add(n.saturating_mul(mult));
        num.clear();
    }
    if !num.is_empty() || !seen_unit {
        return 0; // trailing digits without a unit, or no unit at all
    }
    secs
}

/// Convert a [`std::time::SystemTime`] to signed nanoseconds since the Unix
/// epoch, keeping pre-1970 instants negative.
fn system_time_ns(time: std::time::SystemTime) -> Option<i128> {
    match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => i128::try_from(d.as_nanos()).ok(),
        Err(e) => i128::try_from(e.duration().as_nanos()).ok().map(|ns| -ns),
    }
}

/// Convert Unix seconds and nanoseconds to signed nanoseconds since the
/// epoch, rejecting an out-of-range nanosecond field.
#[cfg(unix)]
fn unix_time_ns(secs: i64, nsec: i64) -> Option<i128> {
    if !(0..1_000_000_000).contains(&nsec) {
        return None;
    }
    Some(i128::from(secs) * NANOS_PER_SEC + i128::from(nsec))
}

/// The file's creation time as a `SystemTime`. `created()` is the birth time
/// where std exposes one (Windows, Linux+statx, the BSDs, Apple); on Unixes
/// without one (e.g. GNU/Hurd) it returns `Unsupported`, and a filesystem can
/// return `InvalidData` for a malformed timestamp. In either case the inode
/// change time — the value the writer records as ctime (`-tsc`) — stands in,
/// keeping the `c` modifier usable there.
fn created_time(meta: &std::fs::Metadata) -> std::io::Result<std::time::SystemTime> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        match meta.created() {
            Ok(time) => Ok(time),
            Err(_) => system_time_from_unix(meta.ctime(), meta.ctime_nsec()),
        }
    }
    #[cfg(not(unix))]
    {
        meta.created()
    }
}

/// Build a `SystemTime` from Unix seconds and nanoseconds.
///
/// POSIX allows a negative `tv_sec` with a non-negative `tv_nsec`: the value
/// is `tv_sec + tv_nsec / 1e9`, not `|tv_sec|` seconds before the epoch.
#[cfg(unix)]
fn system_time_from_unix(secs: i64, nsec: i64) -> std::io::Result<std::time::SystemTime> {
    use std::time::{Duration, UNIX_EPOCH};

    let nsec = u32::try_from(nsec)
        .ok()
        .filter(|nsec| i128::from(*nsec) < NANOS_PER_SEC)
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "Unix time nanoseconds out of range",
            )
        })?;
    let seconds = Duration::from_secs(secs.unsigned_abs());
    let nanos = Duration::from_nanos(u64::from(nsec));
    let time = if secs >= 0 {
        UNIX_EPOCH.checked_add(seconds.saturating_add(nanos))
    } else {
        UNIX_EPOCH
            .checked_sub(seconds)
            .and_then(|epoch| epoch.checked_add(nanos))
    };
    time.ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "Unix time out of range")
    })
}

/// Read one of the three file timestamps as signed unix nanoseconds. Access
/// time is not exposed by std on Windows, so it falls back to the mtime there;
/// creation time falls back to the change time where the platform has no
/// birth time.
pub(crate) fn file_time(meta: &std::fs::Metadata, kind: TimeKind) -> i128 {
    let t = match kind {
        TimeKind::Modified => meta.modified().ok().and_then(system_time_ns),
        TimeKind::Created => created_time(meta).ok().and_then(system_time_ns),
        TimeKind::Accessed => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                unix_time_ns(meta.atime(), meta.atime_nsec())
            }
            #[cfg(not(unix))]
            {
                meta.modified().ok().and_then(system_time_ns)
            }
        }
    };
    t.unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WinRAR's modifiers name several time kinds (`-tnmc30d`) and the `o`
    /// flag selects OR logic; one kind is the default.
    #[test]
    fn modifiers_collect_kinds_and_or() {
        let (kinds, or, period) = parse_period_filter("mc30d").unwrap();
        assert!(!or);
        assert_eq!(period, 30 * 86400);
        assert_eq!(kinds, vec![TimeKind::Modified, TimeKind::Created]);

        let (kinds, or, _) = parse_period_filter("co30d").unwrap();
        assert!(or);
        assert_eq!(kinds, vec![TimeKind::Created]);

        let (kinds, or, _) = parse_period_filter("1h").unwrap();
        assert!(!or);
        assert_eq!(kinds, vec![TimeKind::Modified]);
    }

    #[test]
    fn date_filter_parses_modifiers_and_separators() {
        let (kinds, or, date) = parse_date_filter("mc2019-02-15").unwrap();
        assert!(!or);
        assert_eq!(kinds, vec![TimeKind::Modified, TimeKind::Created]);
        assert!(date > 1_500_000_000);
    }

    /// Every named kind must pass: a file with an old mtime but a fresh ctime
    /// fails `-tamc` while `-tac` passes.
    #[test]
    fn bound_matches_checks_the_named_kind() {
        let dir = std::env::temp_dir().join(format!("rar-timefilter-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f.txt");
        std::fs::write(&path, b"x").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 86400);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        let now = i128::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        )
        .unwrap();
        let yesterday = i64::try_from(now / NANOS_PER_SEC - 86400).unwrap();

        assert!(!bound_matches(
            TimeKind::Modified,
            TimeBound::After(yesterday),
            &meta,
            now
        ));
        // The creation/ctime is fresh, so a ctime-only filter passes; the old
        // mtime is what makes the combined `-tamc` fail.
        assert!(bound_matches(
            TimeKind::Created,
            TimeBound::After(yesterday),
            &meta,
            now
        ));

        std::fs::remove_dir_all(&dir).ok();
    }

    /// A real pre-1970 mtime must survive the metadata conversion and compare
    /// against absolute dates instead of collapsing to the epoch.
    #[test]
    fn bound_matches_keeps_pre_epoch_mtime() {
        let dir = std::env::temp_dir().join(format!("rar-timefilter-old-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("old.txt");
        std::fs::write(&path, b"x").unwrap();
        // 1960-01-01T00:00:00Z
        let old = std::time::UNIX_EPOCH - std::time::Duration::from_secs(315_619_200);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        assert!(
            file_time(&meta, TimeKind::Modified) < 0,
            "filesystem did not keep the pre-epoch mtime"
        );

        let date_1961 = parse_rar_date("19610101").unwrap();
        assert!(bound_matches(
            TimeKind::Modified,
            TimeBound::Before(date_1961),
            &meta,
            0
        ));
        assert!(!bound_matches(
            TimeKind::Modified,
            TimeBound::After(date_1961),
            &meta,
            0
        ));

        std::fs::remove_dir_all(&dir).ok();
    }

    /// Dates and timestamps before 1970 are kept as negative values instead
    /// of being clamped to the epoch.
    #[test]
    fn pre_epoch_times_are_signed() {
        let date = parse_rar_date("19600101").unwrap();
        assert!(date < 0);
        let (kinds, or, filtered) = parse_date_filter("a1960-01-01").unwrap();
        assert_eq!(kinds, vec![TimeKind::Accessed]);
        assert!(!or);
        assert_eq!(filtered, date);

        let before = std::time::UNIX_EPOCH - std::time::Duration::new(1, 500_000_000);
        assert_eq!(system_time_ns(before), Some(-1_500_000_000));
        let after = std::time::UNIX_EPOCH + std::time::Duration::new(1, 500_000_000);
        assert_eq!(system_time_ns(after), Some(1_500_000_000));
        #[cfg(unix)]
        {
            assert_eq!(unix_time_ns(-1, 500_000_000), Some(-500_000_000));
            assert_eq!(unix_time_ns(0, 1_000_000_000), None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn ctime_fallback_preserves_nanoseconds_and_pre_epoch_times() {
        use std::time::{Duration, UNIX_EPOCH};

        let t = system_time_from_unix(1_600_000_000, 123_456_789).unwrap();
        assert_eq!(
            t.duration_since(UNIX_EPOCH).unwrap(),
            Duration::new(1_600_000_000, 123_456_789)
        );
        let before = system_time_from_unix(-1, 500_000_000).unwrap();
        assert_eq!(
            before.duration_since(UNIX_EPOCH).unwrap_err().duration(),
            Duration::from_millis(500)
        );
        assert!(system_time_from_unix(0, 1_000_000_000).is_err());
        assert!(system_time_from_unix(0, -1).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn created_time_falls_back_to_ctime_without_birth_time() {
        use std::os::unix::fs::MetadataExt;

        // procfs has no birth time; skip where /proc is missing or provides one.
        let Ok(meta) = std::fs::metadata("/proc/version") else {
            return;
        };
        if meta.created().is_ok() {
            return;
        }
        let expected_ns = i128::from(meta.ctime()) * NANOS_PER_SEC + i128::from(meta.ctime_nsec());
        let got = created_time(&meta).unwrap();
        assert_eq!(system_time_ns(got), Some(expected_ns));
        assert_eq!(file_time(&meta, TimeKind::Created), expected_ns);
    }
}
