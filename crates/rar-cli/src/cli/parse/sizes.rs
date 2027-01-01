//! Numeric switch grammars: byte counts, volumes, dictionaries and threads.

/// Unit grammar for a CLI size switch. The three syntaxes are intentionally
/// different because WinRAR's switches are: making the grammar explicit stops
/// `-v100` (thousands of bytes), `-mdx8` (GiB) and `--max-unpacked 8`
/// (bytes) from being confused at a call site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // each binary uses its own subset of the shared grammars
pub enum SizeSyntax {
    /// Optional binary `k`/`m`/`g`/`t` suffix; no suffix means bytes.
    ByteSuffix,
    /// WinRAR `-v` size: fractions allowed; lowercase binary, uppercase
    /// decimal thousands; `b` bytes; no suffix means thousands of bytes.
    WinRarVolume,
    /// WinRAR `-limd`/`-limm` resource limits: same fractions/units as `-v`,
    /// except no suffix means bytes and an empty value means unlimited (`0`).
    WinRarLimit,
    /// WinRAR `-mdx` extraction dictionary cap: optional binary suffix; no
    /// suffix means GiB.
    ExtractionDict,
    /// WinRAR `-md` used on an extraction/test command: optional binary
    /// suffix; no suffix means MiB.
    DictionaryMebi,
}

/// Parse a CLI size using the explicit unit grammar for its switch.
pub fn parse_size(spec: &str, syntax: SizeSyntax) -> Result<u64, String> {
    match syntax {
        SizeSyntax::ByteSuffix => parse_byte_suffix(spec),
        SizeSyntax::WinRarVolume => parse_winrar_volume(spec),
        SizeSyntax::WinRarLimit => parse_winrar_limit(spec),
        SizeSyntax::ExtractionDict => parse_extraction_dict(spec),
        SizeSyntax::DictionaryMebi => parse_dictionary_mebi(spec),
    }
}

/// Parse a WinRAR dictionary size into its raw byte count. Units are binary
/// and case-insensitive; no unit uses `default_unit`. WinRAR drops any
/// fractional part (`-md1.5` and `-md1.9` both request 1 MiB).
pub fn parse_dictionary_bytes(s: &str, default_unit: u64) -> Result<u64, String> {
    let s = s.trim();
    let (num, mult) = match s.chars().last() {
        Some('k') | Some('K') => (&s[..s.len() - 1], 1024u64),
        Some('m') | Some('M') => (&s[..s.len() - 1], 1024 * 1024),
        Some('g') | Some('G') => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, default_unit),
    };
    let (whole, fraction) = match num.split_once('.') {
        Some((whole, fraction)) => (whole, fraction),
        None => (num, ""),
    };
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || (num.contains('.') && fraction.is_empty())
        || !fraction.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(format!("invalid dictionary size: {s}"));
    }
    whole
        .parse::<u64>()
        .map_err(|_| format!("invalid dictionary size: {s}"))?
        .checked_mul(mult)
        .ok_or_else(|| format!("dictionary size is too large: {s}"))
}

/// WinRAR's dictionary-size validity rule: below 4 GiB the size must be a
/// power of two from 128 KiB upwards, or within the first 1/32 increment above
/// one (WinRAR's own tolerant parser, e.g. `-mdx129m` and `-mdx513m` are
/// accepted while `-mdx3m` and `-mdx600m` are "Unknown option"). Larger
/// dictionaries use the RAR7 non-power-of-two byte encoding.
fn dictionary_size_is_valid(bytes: u64) -> bool {
    if bytes == 0 {
        return false;
    }
    if bytes > 4 * 1024 * 1024 * 1024 {
        return true;
    }
    if bytes < 128 * 1024 {
        return false;
    }
    let power = 1u64 << (63 - bytes.leading_zeros());
    bytes == power || bytes - power < power / 32
}

/// The RAR5 dictionary log for a valid <= 4 GiB size (the lower power of two
/// when WinRAR's tolerance accepted a value just above one).
pub fn rar5_dictionary_log(bytes: u64) -> Option<u8> {
    if !(128 * 1024..=4 * 1024 * 1024 * 1024).contains(&bytes) {
        return None;
    }
    let power = 1u64 << (63 - bytes.leading_zeros());
    if bytes != power && bytes - power >= power / 32 {
        return None;
    }
    Some((power.trailing_zeros() - 17) as u8)
}

fn parse_dict_with_default_unit(s: &str, default_unit: u64) -> Result<u64, String> {
    let bytes = parse_dictionary_bytes(s, default_unit)?;
    if !dictionary_size_is_valid(bytes) {
        return Err(format!("invalid dictionary size: {s}"));
    }
    Ok(bytes)
}

fn parse_extraction_dict(s: &str) -> Result<u64, String> {
    parse_dict_with_default_unit(s, 1024 * 1024 * 1024)
}

fn parse_dictionary_mebi(s: &str) -> Result<u64, String> {
    parse_dict_with_default_unit(s, 1024 * 1024)
}

/// Parse a thread count for `-mt` / `--threads`: any positive integer, with no
/// upper cap. This deliberately does *not* follow official `Rar.exe`/`UnRAR.exe`
/// (which reject `-mt65`+): the worker pool clamps the count to the host's
/// available parallelism and falls back to one thread, so `-mt100` on a
/// 128-core box just works. Only zero and non-numbers are rejected.
pub fn parse_threads(s: &str) -> Result<usize, String> {
    let n: usize = s
        .parse()
        .map_err(|_| format!("invalid thread count: {s}"))?;
    if n == 0 {
        return Err(format!("invalid thread count: {s}"));
    }
    Ok(n)
}

fn parse_byte_suffix(s: &str) -> Result<u64, String> {
    let s = s.trim();
    // Slicing off the last byte is sound because every suffix arm matched an
    // ASCII character, so `s.len() - 1` is a char boundary in those arms.
    let (num, mult) = match s.chars().last() {
        Some('k') | Some('K') => (&s[..s.len() - 1], 1024u64),
        Some('m') | Some('M') => (&s[..s.len() - 1], 1024 * 1024),
        Some('g') | Some('G') => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        Some('t') | Some('T') => (&s[..s.len() - 1], 1024 * 1024 * 1024 * 1024),
        _ => (s, 1),
    };
    num.parse::<u64>()
        .map_err(|_| format!("invalid size: {s}"))?
        .checked_mul(mult)
        .ok_or_else(|| format!("size is too large: {s}"))
}

fn parse_winrar_size(s: &str, default_mult: f64, empty_is_zero: bool) -> Result<u64, String> {
    let s = s.trim();
    if empty_is_zero && s.is_empty() {
        return Ok(0);
    }
    let (num, mult) = match s.chars().last() {
        Some('b') | Some('B') => (&s[..s.len() - 1], 1f64),
        Some('k') => (&s[..s.len() - 1], 1024f64),
        Some('K') => (&s[..s.len() - 1], 1000f64),
        Some('m') => (&s[..s.len() - 1], 1024f64 * 1024f64),
        Some('M') => (&s[..s.len() - 1], 1_000_000f64),
        Some('g') => (&s[..s.len() - 1], 1024f64 * 1024f64 * 1024f64),
        Some('G') => (&s[..s.len() - 1], 1_000_000_000f64),
        Some('t') => (&s[..s.len() - 1], 1024f64 * 1024f64 * 1024f64 * 1024f64),
        Some('T') => (&s[..s.len() - 1], 1_000_000_000_000f64),
        _ => (s, default_mult),
    };
    let value: f64 = num.parse().map_err(|_| format!("invalid size: {s}"))?;
    if !value.is_finite() || value < 0.0 {
        return Err(format!("invalid size: {s}"));
    }
    let bytes = (value * mult).round();
    if bytes >= (u64::MAX as f64) {
        return Err(format!("size is too large: {s}"));
    }
    Ok(bytes as u64)
}

fn parse_winrar_volume(s: &str) -> Result<u64, String> {
    parse_winrar_size(s, 1000f64, false)
}

fn parse_winrar_limit(s: &str) -> Result<u64, String> {
    // Bare `-limd` and `-limd0` both mean "no limit" in WinRAR.
    parse_winrar_size(s, 1f64, true)
}

#[cfg(test)]
mod tests {
    use super::{SizeSyntax, parse_size, parse_threads};

    #[test]
    fn winrar_volume_sizes_use_their_own_units_and_fractions() {
        let parse = |s| parse_size(s, SizeSyntax::WinRarVolume);
        assert_eq!(parse("100k"), Ok(102_400));
        assert_eq!(parse("100K"), Ok(100_000));
        assert_eq!(parse("1m"), Ok(1_048_576));
        assert_eq!(parse("1M"), Ok(1_000_000));
        assert_eq!(parse("1.5m"), Ok(1_572_864));
        assert_eq!(parse("1.5k"), Ok(1_536));
        assert_eq!(parse("100000"), Ok(100_000_000));
        assert_eq!(parse("512b"), Ok(512));
        assert!(parse("1.5x").is_err());
        assert!(parse("-1m").is_err());
    }

    #[test]
    fn limd_sizes_match_winrar_units_and_empty_means_unlimited() {
        let parse = |s| parse_size(s, SizeSyntax::WinRarLimit);
        assert_eq!(parse(""), Ok(0));
        assert_eq!(parse("0"), Ok(0));
        assert_eq!(parse("1000"), Ok(1000));
        assert_eq!(parse("1000b"), Ok(1000));
        assert_eq!(parse("1.5k"), Ok(1536));
        assert_eq!(parse("1.5K"), Ok(1500));
        assert_eq!(parse("1m"), Ok(1_048_576));
        assert_eq!(parse("1M"), Ok(1_000_000));
        assert_eq!(parse("1g"), Ok(1_073_741_824));
        assert_eq!(parse("1G"), Ok(1_000_000_000));
        assert!(parse("1.5x").is_err());
        assert!(parse("-1").is_err());
        assert!(parse("nan").is_err());
    }

    #[test]
    fn mdx_size_parsing_checks_units_validation_and_overflow() {
        let parse = |s| parse_size(s, SizeSyntax::ExtractionDict);
        for (spec, want) in [
            ("128k", 128 * 1024),
            ("2m", 2 * 1024 * 1024),
            ("2", 2 * 1024 * 1024 * 1024),
            ("129m", 129 * 1024 * 1024),
            ("513m", 513 * 1024 * 1024),
            ("1.5g", 1024 * 1024 * 1024),
            ("5.5g", 5 * 1024 * 1024 * 1024),
        ] {
            assert_eq!(parse(spec), Ok(want), "{spec}");
        }
        for bad in [
            "0",
            "0g",
            "64k",
            "2k",
            "3m",
            "600m",
            "3g",
            "1.",
            ".5g",
            "18446744073709551615g",
        ] {
            assert!(parse(bad).is_err(), "{bad} must be rejected");
        }
    }

    #[test]
    fn md_extraction_size_defaults_to_mebibytes() {
        let parse = |s| parse_size(s, SizeSyntax::DictionaryMebi);
        assert_eq!(parse("5"), Err("invalid dictionary size: 5".to_string()));
        assert_eq!(parse("4"), Ok(4 * 1024 * 1024));
        assert_eq!(parse("1.9"), Ok(1024 * 1024));
        assert_eq!(parse("2.5m"), Ok(2 * 1024 * 1024));
        assert_eq!(parse("5g"), Ok(5 * 1024 * 1024 * 1024));
        assert_eq!(parse("5.001G"), Ok(5 * 1024 * 1024 * 1024));
        assert!(parse("18446744073709551615g").is_err());
        assert!(parse("3g").is_err());
    }

    /// Any positive count, no upper cap (deliberate divergence from official,
    /// which rejects `-mt65`+); zero and non-numbers are rejected. The worker
    /// pool clamps large values to the host, so `-mt100` is fine.
    #[test]
    fn thread_count_is_any_positive_integer() {
        assert_eq!(parse_threads("1"), Ok(1));
        assert_eq!(parse_threads("100"), Ok(100));
        assert_eq!(parse_threads("65535"), Ok(65535));
        for bad in ["0", "-1", "1.5", ""] {
            assert!(parse_threads(bad).is_err(), "{bad} should be rejected");
        }
    }
}
