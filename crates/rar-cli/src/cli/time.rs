//! DOS/Unix date formatting and -ts spec parsing.
//!
//! The civil/local-time primitives themselves live in the library
//! ([`rar_rs::internal::time`]): the CLI and the legacy format code need exactly the
//! same offset and calendar math, and keeping two copies meant they could
//! drift. Callers reach the library module directly (`rar_rs::internal::time::…`).

use std::time::SystemTime;

use rar_rs::internal::time::{civil_from_days, local_civil_to_system_time};

/// Parse a `-tk<date>` argument: `YYYYMMDDHHMMSS` with optional `-`/`:`
/// separators and optional trailing components (`2020`, `202001`,
/// `2020-01-02-03-04-05`). Missing components default to January 1st,
/// midnight; the result is a *local* time.
pub fn parse_tk_date(spec: &str) -> Result<SystemTime, String> {
    // Reject a sign or stray character instead of silently dropping it
    // (`-tk-2020` must not become the year 2020).
    if spec.starts_with('-')
        || spec.starts_with('+')
        || !spec
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '-' | ':'))
    {
        return Err(format!("invalid -tk date: {spec}"));
    }
    let digits: String = spec.chars().filter(|ch| ch.is_ascii_digit()).collect();
    if digits.is_empty() {
        return Err(format!("invalid -tk date: {spec}"));
    }
    let mut fields = [0u32; 6];
    let mut cursor = 0usize;
    let mut index = 0usize;
    while cursor < digits.len() && index < fields.len() {
        let width = if index == 0 { 4 } else { 2 };
        let end = (cursor + width).min(digits.len());
        fields[index] = digits[cursor..end]
            .parse()
            .map_err(|_| format!("invalid -tk date: {spec}"))?;
        cursor = end;
        index += 1;
    }
    if cursor < digits.len() {
        return Err(format!("invalid -tk date: {spec}"));
    }
    let (year, month, day, hour, minute, second) = (
        fields[0],
        fields[1].max(1),
        fields[2].max(1),
        fields[3],
        fields[4],
        fields[5],
    );
    if year < 1970
        || !(1..=12).contains(&fields[1].max(1))
        || !(1..=31).contains(&fields[2].max(1))
        || hour > 23
        || minute > 59
        || second > 60
    {
        return Err(format!("invalid -tk date: {spec}"));
    }
    Ok(local_civil_to_system_time(
        i64::from(year),
        month,
        day,
        hour,
        minute,
        second,
    ))
}

/// Format an `-ag[fmt]` archive-name stamp. A bare `-ag` uses
/// `YYYYMMDDHHMMSS`; otherwise `YYYY`/`MM`/`DD`/`HH`/`mm`/`SS` are
/// substituted (`mm` is minutes, like WinRAR).
pub fn format_auto_name(fmt: &str, y: i64, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> String {
    if fmt.is_empty() {
        return format!("{y:04}{mo:02}{d:02}{h:02}{mi:02}{s:02}");
    }
    fmt.replace("YYYY", &format!("{y:04}"))
        .replace("MM", &format!("{mo:02}"))
        .replace("DD", &format!("{d:02}"))
        .replace("HH", &format!("{h:02}"))
        .replace("mm", &format!("{mi:02}"))
        .replace("SS", &format!("{s:02}"))
}

/// Format a Unix timestamp as a local civil timestamp
/// (`YYYY-MM-DD HH:MM:SS`), the way WinRAR lists member times.
pub fn format_local_time(secs: u32) -> String {
    format_local_time_signed(i64::from(secs))
}

/// Like [`format_local_time`], but accepts signed Unix seconds so pre-1970
/// RAR5 Windows FILETIME values render as their real date.
pub fn format_local_time_signed(secs: i64) -> String {
    let local = rar_rs::internal::time::epoch_to_local_civil_signed(secs);
    format_civil_seconds(local)
}

/// Render a RAR 1.5–4.x timestamp as stored: those formats keep DOS local
/// time with no zone, so no offset is applied.
pub fn format_civil_time(secs: u32) -> String {
    format_civil_seconds(i64::from(secs))
}

fn format_civil_seconds(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        tod / 3600,
        (tod % 3600) / 60,
        tod % 60
    )
}

/// Set a file's modification time.
pub fn set_file_mtime(path: &std::path::Path, time: SystemTime) -> std::io::Result<()> {
    let file = std::fs::File::options().write(true).open(path)?;
    file.set_times(std::fs::FileTimes::new().set_modified(time))
}

/// Parsed `-ts` settings: which times to save and at what precision.
#[derive(Clone, Copy, Default)]
pub struct TsSettings {
    pub save_mtime: bool,
    pub save_ctime: bool,
    pub save_atime: bool,
    /// `p` in a combined `-ts` spec: keep the sources' access time while
    /// reading them (same effect as the standalone `-tsp`).
    pub preserve_atime: bool,
    pub precision_seconds: bool,
}

/// Parse repeatable `-ts[m,c,a,p][+,-,1]` specs with WinRAR semantics:
/// a bare `-ts` (or no kind letters) selects all three times; naming kinds
/// *adds* them on top of the default (the modification time is on unless
/// `-tsm-` removes it — `-tsc` keeps mtime and adds the creation time, like
/// WinRAR); `-` omits the named times, `1` selects 1-second precision, `+`
/// high precision (default). Kinds and modifiers combine in one switch, each
/// kind taking its own modifier (`-tsm1c1p` = low-precision mtime and ctime
/// plus preserve-access-time), matching WinRAR's `-tscap`. All times of a
/// member share one precision (`+` wins over `1`).
pub fn parse_ts_specs(specs: &[String]) -> Result<TsSettings, String> {
    let mut settings = TsSettings {
        save_mtime: true,
        ..Default::default()
    };
    if specs.is_empty() {
        return Ok(settings);
    }
    let mut save = [true, false, false]; // m, c, a (mtime defaults on)
    let mut preserve: Option<bool> = None;
    let mut saw_plus = false;
    let mut saw_one = false;
    for spec in specs {
        let chars: Vec<char> = spec.chars().collect();
        if chars.is_empty() {
            // Bare `-ts`: all three, default precision.
            save = [true, true, true];
            continue;
        }
        let mut cursor = 0;
        while cursor < chars.len() {
            let kind = chars[cursor];
            let mut mode = None;
            if cursor + 1 < chars.len() && matches!(chars[cursor + 1], '+' | '-' | '1') {
                mode = Some(chars[cursor + 1]);
                cursor += 1;
            }
            cursor += 1;
            match kind {
                'p' => preserve = Some(mode != Some('-')),
                'm' | 'c' | 'a' => {
                    let index = match kind {
                        'm' => 0,
                        'c' => 1,
                        _ => 2,
                    };
                    match mode {
                        Some('-') => save[index] = false,
                        Some('1') => {
                            save[index] = true;
                            saw_one = true;
                        }
                        Some('+') => {
                            save[index] = true;
                            saw_plus = true;
                        }
                        Some(_) => unreachable!("modifier set is closed"),
                        None => save[index] = true,
                    }
                }
                // A lone modifier applies to all three times: `-ts-` omits
                // everything, `-ts1` sets one-second precision, `-ts+` asks
                // for the default high precision.
                '+' | '-' | '1' => {
                    if kind == '-' {
                        save = [false, false, false];
                    } else {
                        save = [true, true, true];
                        if kind == '1' {
                            saw_one = true;
                        } else {
                            saw_plus = true;
                        }
                    }
                }
                _ => return Err(format!("invalid -ts spec: {spec}")),
            }
        }
    }
    settings.save_mtime = save[0];
    settings.save_ctime = save[1];
    settings.save_atime = save[2];
    settings.preserve_atime = preserve.unwrap_or(false);
    settings.precision_seconds = saw_one && !saw_plus;
    Ok(settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tk_date_parses_forms_and_defaults() {
        // `parse_tk_date` must agree with the library's civil-to-instant
        // conversion (same offset source, no second copy).
        let expect = rar_rs::internal::time::local_civil_to_system_time;
        assert_eq!(
            parse_tk_date("2020-01-01").unwrap(),
            expect(2020, 1, 1, 0, 0, 0)
        );
        assert_eq!(
            parse_tk_date("20200102030405").unwrap(),
            expect(2020, 1, 2, 3, 4, 5)
        );
        assert_eq!(
            parse_tk_date("2020-01-02-03-04-05").unwrap(),
            expect(2020, 1, 2, 3, 4, 5)
        );
        assert_eq!(
            parse_tk_date("202001020304").unwrap(),
            expect(2020, 1, 2, 3, 4, 0)
        );
        assert_eq!(parse_tk_date("2021").unwrap(), expect(2021, 1, 1, 0, 0, 0));
        assert!(parse_tk_date("").is_err());
        assert!(parse_tk_date("abcd").is_err());
        assert!(parse_tk_date("2020-13-01").is_err());
        assert!(parse_tk_date("2020-01-01-25").is_err());
    }

    /// Naming a time *adds* it: `-tsc`/`-tsa` keep the modification time
    /// (WinRAR shows both `Modified:` and `Created:`/`Accessed:`), only an
    /// explicit `-` removes a time.
    #[test]
    fn ts_specs_add_times_without_dropping_mtime() {
        // The specs are the value part after `-ts` (bare `-ts` is "").
        let ts = |spec: &str| parse_ts_specs(&[spec.to_string()]).unwrap();
        let base = parse_ts_specs(&[]).unwrap();
        assert!(base.save_mtime && !base.save_ctime && !base.save_atime);

        let c = ts("c");
        assert!(c.save_mtime, "-tsc must keep the modification time");
        assert!(c.save_ctime && !c.save_atime);

        let a = ts("a");
        assert!(a.save_mtime, "-tsa must keep the modification time");
        assert!(a.save_atime && !a.save_ctime);

        let all = ts(""); // bare -ts
        assert!(all.save_mtime && all.save_ctime && all.save_atime);

        let no_m = ts("m-");
        assert!(!no_m.save_mtime, "-tsm- removes the modification time");

        let no_c = ts("c-");
        assert!(
            no_c.save_mtime,
            "-tsc- must not touch the modification time"
        );
        assert!(!no_c.save_ctime);

        assert!(ts("1").precision_seconds);
        assert!(!ts("c").precision_seconds);

        // Combined kinds each take their own modifier; `p` preserves the
        // sources' access time like the standalone `-tsp`.
        let combined = ts("m1c1p");
        assert!(combined.save_mtime && combined.save_ctime && !combined.save_atime);
        assert!(combined.precision_seconds);
        assert!(combined.preserve_atime);
        assert!(!ts("m1c1").preserve_atime);
        let cap = ts("cap");
        assert!(cap.save_mtime && cap.save_ctime && cap.save_atime);
        assert!(cap.preserve_atime);
        assert!(!cap.precision_seconds);
    }

    #[test]
    fn auto_name_formats_the_stamp() {
        assert_eq!(
            format_auto_name("", 2026, 9, 13, 16, 18, 52),
            "20260913161852"
        );
        assert_eq!(
            format_auto_name("YYYY-MM-DD", 2026, 9, 13, 16, 18, 52),
            "2026-09-13"
        );
        assert_eq!(
            format_auto_name("x_YYYYMMDD-HHmmSS", 2026, 9, 13, 16, 18, 52),
            "x_20260913-161852"
        );
    }

    /// The legacy-civil conversion must add the local offset (and clamp);
    /// update comparisons depend on it being monotone with the stored time.
    #[test]
    fn local_timestamp_uses_the_local_offset() {
        let secs: u32 = 1_700_000_000;
        // The CLI's formatting must agree with the library's civil encoding
        // (the offset has exactly one implementation).
        let local = i64::from(rar_rs::internal::time::epoch_to_local_civil(secs));
        let days = local.div_euclid(86_400);
        let tod = local.rem_euclid(86_400);
        let (y, mo, d) = civil_from_days(days);
        assert_eq!(
            format_local_time(secs),
            format!(
                "{y:04}-{mo:02}-{d:02} {:02}:{:02}:{:02}",
                tod / 3600,
                (tod % 3600) / 60,
                tod % 60
            )
        );
    }
}
