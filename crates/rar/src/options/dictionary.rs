//! Dictionary-size options and parsing helpers.

use super::*;

pub(crate) const MIN_DICTIONARY_BYTES: u64 = 128 * 1024;
const MAX_RAR5_DICTIONARY_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub(crate) const DEFAULT_RAR7_DICTIONARY_BYTES: u64 = 32 * 1024 * 1024;
pub(crate) const MAX_RAR7_DICTIONARY_BYTES: u64 = 126 * 1024 * 1024 * 1024;

/// Upper bound on a block's *declared* data size when the payload has to be
/// buffered in memory to be interpreted (archive comment "CMT", NTFS stream
/// "STM", quick-open "QO").
///
/// The RAR5 block reader only validates the header CRC, so a hand-made
/// archive can declare an arbitrarily large data area — a buffer sized
/// straight from that field would abort the process on allocation instead of
/// returning an error. Service payloads are metadata, not member data (member
/// data goes through the caller-configurable [`ExtractOptions`] limits), so
/// one fixed ceiling covers all of them. Owned here because it is also the
/// default of [`ExtractOptions::DEFAULT_MAX_METADATA_BYTES`]; the RAR5 parser
/// imports it from this leaf rather than the other way round.
pub(crate) const MAX_METADATA_BYTES: u64 = 64 * 1024 * 1024;

/// A validated dictionary size accepted by the RAR5 and RAR7 writers.
///
/// Sizes from 128 KiB through 4 GiB may be powers of two (with a RAR5
/// dictionary log) or arbitrary byte counts (RAR7-only, declared with the
/// 5-bit base plus 1/32 increment encoding). Any byte count through
/// 126 GiB is supported.
///
/// A size above 4 GiB selects RAR7 (v70) members. Under the default
/// compression version [`ArchiveVersion::V50`] that selection is
/// automatic, like WinRAR's `-md`: the request is capped at twice the
/// member size, so small members stay plain v50 and only members whose
/// effective dictionary exceeds 4 GiB are written as v70. Use
/// [`ArchiveVersion::V70`] to force v70 members for every member — this
/// is the only way to get a non-power-of-two dictionary through 4 GiB,
/// since a plain v50 member's `comp_dict_size` field is a log.
///
/// Lives in the option layer rather than with the writer facade: the RAR5
/// create policy names it too, and `format` must not depend on `archive`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DictionarySize(u64);

impl DictionarySize {
    /// Smallest supported dictionary size (128 KiB).
    pub const MIN: Self = Self(MIN_DICTIONARY_BYTES);
    /// Default dictionary requested for RAR5 and RAR7 creation (32 MiB).
    pub const DEFAULT: Self = Self(DEFAULT_RAR7_DICTIONARY_BYTES);
    /// Largest supported dictionary size (126 GiB).
    pub const MAX: Self = Self(MAX_RAR7_DICTIONARY_BYTES);

    /// Construct a dictionary size from a RAR5 log (`128 KiB << log`).
    pub fn from_rar5_log(log: u8) -> RarResult<Self> {
        if log > 15 {
            return Err(RarError::invalid_option(format!(
                "RAR5 dictionary log must be in 0..=15, got {log}"
            )));
        }
        Ok(Self(MIN_DICTIONARY_BYTES << log))
    }

    /// Parse a WinRAR `-md<size>[k|m|g]` size specification (no unit = MiB).
    ///
    /// Accepts the same range and power-of-two rule as [`parse_dict_size`],
    /// including clamping `64k` up to the RAR5 128 KiB floor. Use
    /// [`Self::parse_bytes`] for the RAR7/v70 escape hatch that accepts a
    /// non-power-of-two size such as `6m`.
    pub fn parse(spec: &str) -> Option<Self> {
        let (log, bytes) = parse_dict_size(spec)?;
        let bytes = bytes.or_else(|| log.map(|log| MIN_DICTIONARY_BYTES << log))?;
        Self::try_from(bytes).ok()
    }

    /// Parse a WinRAR-style size specification accepting any supported byte
    /// count, including the non-power-of-two values only a RAR7/v70 byte
    /// dictionary can carry (for example `6m`).
    pub fn parse_bytes(spec: &str) -> Option<Self> {
        parse_dict_bytes(spec).and_then(|bytes| Self::try_from(bytes).ok())
    }

    /// Return the dictionary size in bytes.
    pub const fn bytes(self) -> u64 {
        self.0
    }

    /// Return the RAR5 dictionary log, or `None` for a RAR7-only size
    /// (any request above 4 GiB or a non-power-of-two byte count, which
    /// only a v70 header can declare exactly).
    pub const fn rar5_log(self) -> Option<u8> {
        if self.0 <= MAX_RAR5_DICTIONARY_BYTES && self.0.is_power_of_two() {
            Some((self.0.trailing_zeros() - MIN_DICTIONARY_BYTES.trailing_zeros()) as u8)
        } else {
            None
        }
    }
}

impl TryFrom<u64> for DictionarySize {
    type Error = RarError;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        if !(MIN_DICTIONARY_BYTES..=MAX_RAR7_DICTIONARY_BYTES).contains(&value) {
            return Err(RarError::invalid_option(format!(
                "dictionary size must be in {MIN_DICTIONARY_BYTES}..={MAX_RAR7_DICTIONARY_BYTES} bytes, got {value}"
            )));
        }
        Ok(Self(value))
    }
}

impl std::str::FromStr for DictionarySize {
    type Err = RarError;

    fn from_str(spec: &str) -> Result<Self, Self::Err> {
        Self::parse(spec)
            .ok_or_else(|| RarError::invalid_option(format!("invalid dictionary size: {spec}")))
    }
}

/// Split a WinRAR size option into its number and unit multiplier: `64k` and
/// `64K` are KiB, `m`/`M` MiB, `g`/`G` GiB, and no unit at all is MiB — the
/// unit WinRAR's bare `-md<n>` means.
fn split_size_unit(s: &str) -> (&str, u64) {
    match s.chars().last() {
        Some('k') | Some('K') => (&s[..s.len() - 1], 1024),
        Some('m') | Some('M') => (&s[..s.len() - 1], 1024 * 1024),
        Some('g') | Some('G') => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1024 * 1024),
    }
}

/// Parse a WinRAR `-md<size>[k|m|g]` dictionary size into the
/// `(dict_size_log, dict_size_bytes)` pair used by the internal
/// `CreateOptions`. No unit means MiB.
///
/// Sizes in the RAR5 range (128 KiB ..= 4 GiB) must be a power of two and
/// map to a dict log (WinRAR rejects e.g. `-md3m` with "Unknown option");
/// WinRAR also accepts the power-of-two values down to RAR4's 64 KiB window
/// (`-md64k`) and clamps them up to the 128 KiB RAR5 floor (log 0). Anything
/// above 4 GiB is accepted as-is (RAR7 v70 members), capped at the exactly
/// encodable maximum of 126 GiB (a 64 GiB base plus 31/32).
///
/// Non-power-of-two sizes through 4 GiB are rejected here (`None`): a plain
/// v50 header has no way to carry them, matching WinRAR. Callers that
/// force v70 members (the `-ma7` extension, `format: "rar7"`) should fall
/// back to [`parse_dict_bytes`], which accepts any byte count in the
/// supported range for the v70 byte-dictionary header field.
///
/// Returns `None` for empty, unparsable or out-of-range values.
///
/// Prefer [`DictionarySize::parse`] (or [`DictionarySize::parse_bytes`] for
/// RAR7/v70) in application code; this raw tuple form is for callers mapping
/// directly onto wire-level dictionary fields.
pub fn parse_dict_size(s: &str) -> Option<(Option<u8>, Option<u64>)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (num, mult) = split_size_unit(s);
    let bytes = num
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(mult))
        // WinRAR takes a power-of-two request down to RAR4's 64 KiB window
        // (`-md64k`); anything lower is "Unknown option".
        .filter(|b| *b >= 64 * 1024)?;
    if bytes <= 4 * 1024 * 1024 * 1024 {
        if !bytes.is_power_of_two() {
            return None;
        }
        // The RAR5 dictionary floor is 128 KiB, so WinRAR clamps a 64 KiB
        // request up to it. 128 KiB = 2^17, so log = trailing_zeros - 17.
        let bytes = bytes.max(128 * 1024);
        return Some((Some((bytes.trailing_zeros() - 17) as u8), None));
    }
    if bytes > MAX_RAR7_DICTIONARY_BYTES {
        return None;
    }
    Some((None, Some(bytes)))
}

/// Parse a WinRAR-style dictionary size into a raw byte count without the
/// RAR5 power-of-two gate: the escape hatch for forces v70 (`-ma7` /
/// `format: "rar7"`) that need a small non-power-of-two dictionary such as
/// 6 MiB. Any supported range passes; returns `None` for empty, unparsable
/// or out-of-range values.
pub fn parse_dict_bytes(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (num, mult) = split_size_unit(s);
    parse_dict_bytes_with_floor(num, mult, MIN_DICTIONARY_BYTES)
}

/// Parse a WinRAR-style `-md<size>[k|m|g]` with RAR4's 64 KiB dictionary
/// floor — below the RAR5 minimum [`parse_dict_bytes`] enforces, but a
/// `-ma4` `-md` may request it (WinRAR 6.23 accepts `-md64k`). Returns
/// `None` outside 64 KiB ..= 126 GiB.
pub fn parse_dict_size_rar4(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let (num, mult) = split_size_unit(s);
    parse_dict_bytes_with_floor(num, mult, 64 * 1024)
}

/// Shared tail of the raw dictionary parsers: `num` scaled by `mult`, bounded
/// to `floor ..= ` the RAR7-encodable maximum.
fn parse_dict_bytes_with_floor(num: &str, mult: u64, floor: u64) -> Option<u64> {
    let bytes = num
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(mult))
        .filter(|b| (floor..=MAX_RAR7_DICTIONARY_BYTES).contains(b))?;
    Some(bytes)
}
