//! Multi-volume archive discovery.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Case-insensitive view of one directory's entries.
///
/// Foreign sets may spell their volume names in upper case (`MULTIVOL.RAR` +
/// `MULTIVOL.R00`, as the DOS-era rars fixtures do) while every probe below
/// is lower case. Windows folds case for free; a case-sensitive filesystem
/// does not, and the set then looks like a single truncated volume. The
/// index is consulted only when the exact probe is missing, and returns the
/// real on-disk spelling.
///
/// On Unix the keys are the raw name bytes, so a non-UTF-8 volume name can
/// be indexed and matched too.
struct SiblingIndex {
    #[cfg(unix)]
    names: HashMap<Vec<u8>, PathBuf>,
    #[cfg(not(unix))]
    names: HashMap<String, PathBuf>,
}

impl SiblingIndex {
    fn new(dir: &Path) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let mut names = HashMap::new();
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    // First spelling wins on a case collision (possible on a
                    // case-sensitive filesystem).
                    names
                        .entry(entry.file_name().as_bytes().to_ascii_lowercase())
                        .or_insert_with(|| entry.path());
                }
            }
            Self { names }
        }
        #[cfg(not(unix))]
        {
            let mut names = HashMap::new();
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    if let Some(name) = entry.file_name().to_str() {
                        names
                            .entry(name.to_ascii_lowercase())
                            .or_insert_with(|| entry.path());
                    }
                }
            }
            Self { names }
        }
    }

    /// The real path for `candidate` (always a direct child of the indexed
    /// directory) when it exists under either spelling.
    fn resolve(&self, candidate: &Path) -> Option<PathBuf> {
        if candidate.exists() {
            return Some(candidate.to_path_buf());
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let key = candidate.file_name()?.as_bytes().to_ascii_lowercase();
            self.names.get(&key).cloned()
        }
        #[cfg(not(unix))]
        {
            let name = candidate.file_name()?.to_str()?;
            self.names.get(&name.to_ascii_lowercase()).cloned()
        }
    }
}

/// Append an ASCII suffix to a name without a UTF-8 round trip: on Unix the
/// raw base bytes are kept, elsewhere the lossy spelling is used (Windows
/// UTF-16 names are always representable).
fn with_name_suffix(base: &OsStr, suffix: &str) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let mut name = base.as_bytes().to_vec();
        name.extend_from_slice(suffix.as_bytes());
        OsString::from_vec(name)
    }
    #[cfg(not(unix))]
    {
        let mut name = base.to_string_lossy().into_owned();
        name.push_str(suffix);
        OsString::from(name)
    }
}

/// Volume base and digit width of a `{base}.partN.rar` (or `.rev`) name.
/// On Unix the raw bytes are parsed, so a non-UTF-8 base survives; elsewhere
/// the existing `&str` parser runs on the lossy spelling.
#[cfg(unix)]
fn part_volume_base(name: &OsStr) -> Option<(OsString, usize)> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    const PART: &[u8] = b".part";
    let bytes = name.as_bytes();
    let stem = strip_archive_extension_bytes(bytes)?;
    let lower = stem.to_ascii_lowercase();
    let position = lower
        .windows(PART.len())
        .rposition(|window| window == PART)?;
    let base = &stem[..position];
    let tail = &stem[position + PART.len()..];
    if base.is_empty() || tail.is_empty() || !tail.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some((OsString::from_vec(base.to_vec()), tail.len()))
}

#[cfg(not(unix))]
fn part_volume_base(name: &OsStr) -> Option<(OsString, usize)> {
    crate::fs::volume::extract_volume_base(&name.to_string_lossy())
        .map(|(base, width)| (OsString::from(base), width))
}

/// Strip a trailing `.rar`, `.rev`, `.exe` or `.sfx` extension (ASCII
/// case-insensitive) from raw bytes. `.exe`/`.sfx` are the SFX first volume
/// (`{base}.part1.exe` on Windows, `{base}.part1.sfx` elsewhere).
#[cfg(unix)]
fn strip_archive_extension_bytes(name: &[u8]) -> Option<&[u8]> {
    let stem_len = name.len().checked_sub(4)?;
    let extension = &name[stem_len..];
    (extension.eq_ignore_ascii_case(b".rar")
        || extension.eq_ignore_ascii_case(b".rev")
        || extension.eq_ignore_ascii_case(b".exe")
        || extension.eq_ignore_ascii_case(b".sfx"))
    .then(|| &name[..stem_len])
}

/// Legacy volume base (`x.rar` / `x.r00` / `x.s37`) from raw Unix bytes.
#[cfg(unix)]
fn legacy_volume_base_os(name: &OsStr) -> Option<OsString> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    let bytes = name.as_bytes();
    let lower = bytes.to_ascii_lowercase();
    if let Some(base) = lower.strip_suffix(b".rar") {
        return Some(OsString::from_vec(bytes[..base.len()].to_vec()));
    }
    if lower.len() >= 5
        && lower[lower.len() - 4] == b'.'
        && lower[lower.len() - 3].is_ascii_lowercase()
        && lower[lower.len() - 3] >= b'r'
        && lower[lower.len() - 3] <= b'z'
        && lower[lower.len() - 2].is_ascii_digit()
        && lower[lower.len() - 1].is_ascii_digit()
    {
        let end = lower.len() - 4;
        return Some(OsString::from_vec(bytes[..end].to_vec()));
    }
    None
}

#[cfg(not(unix))]
fn legacy_volume_base_os(name: &OsStr) -> Option<OsString> {
    crate::fs::volume::legacy_volume_base(&name.to_string_lossy()).map(OsString::from)
}

/// Part number in a `{base}.partN.<ext>` volume name.
#[cfg(unix)]
fn part_volume_number(name: &OsStr) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;

    let bytes = name.as_bytes();
    let stem = strip_archive_extension_bytes(bytes)?;
    let lower = stem.to_ascii_lowercase();
    const PART: &[u8] = b".part";
    let position = lower
        .windows(PART.len())
        .rposition(|window| window == PART)?;
    let tail = &lower[position + PART.len()..];
    if tail.is_empty() || !tail.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(tail).ok()?.parse().ok()
}

#[cfg(not(unix))]
fn part_volume_number(name: &OsStr) -> Option<u64> {
    let text = name.to_string_lossy();
    crate::fs::volume::extract_volume_base(&text)?;
    let lower = text.to_ascii_lowercase();
    let tail = lower.rsplit_once(".part")?.1;
    let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// Volume number of a legacy `x.rar` (1) / `x.r00` (2) / … name.
#[cfg(unix)]
fn legacy_volume_number(name: &OsStr) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;

    let bytes = name.as_bytes();
    let lower = bytes.to_ascii_lowercase();
    if lower.ends_with(b".rar") {
        return Some(1);
    }
    if lower.len() >= 5
        && lower[lower.len() - 4] == b'.'
        && (b'r'..=b'z').contains(&lower[lower.len() - 3])
        && lower[lower.len() - 2].is_ascii_digit()
        && lower[lower.len() - 1].is_ascii_digit()
    {
        let letter = u64::from(lower[lower.len() - 3] - b'r');
        let number =
            u64::from((lower[lower.len() - 2] - b'0') * 10 + (lower[lower.len() - 1] - b'0'));
        return Some(2 + letter * 100 + number);
    }
    None
}

#[cfg(not(unix))]
fn legacy_volume_number(name: &OsStr) -> Option<u64> {
    let lower = name.to_string_lossy().to_ascii_lowercase();
    if lower.ends_with(".rar") {
        return Some(1);
    }
    let bytes = lower.as_bytes();
    if bytes.len() >= 5
        && bytes[bytes.len() - 4] == b'.'
        && (b'r'..=b'z').contains(&bytes[bytes.len() - 3])
        && bytes[bytes.len() - 2].is_ascii_digit()
        && bytes[bytes.len() - 1].is_ascii_digit()
    {
        let letter = u64::from(bytes[bytes.len() - 3] - b'r');
        let number =
            u64::from((bytes[bytes.len() - 2] - b'0') * 10 + (bytes[bytes.len() - 1] - b'0'));
        return Some(2 + letter * 100 + number);
    }
    None
}

/// A `{base}.partN.rar` candidate, zero-padded to the set's digit width.
fn part_volume_path(parent: &Path, base: &OsStr, number: u64, width: usize) -> PathBuf {
    let suffix = if width > 1 {
        format!(".part{number:0width$}.rar", width = width)
    } else {
        format!(".part{number}.rar")
    };
    parent.join(with_name_suffix(base, &suffix))
}

/// A legacy `{base}.{letter}{NN}` candidate (`.rar` is the first volume).
fn legacy_volume_path(parent: &Path, base: &OsStr, letter: u8, number: u8) -> PathBuf {
    parent.join(with_name_suffix(
        base,
        &format!(".{}{:02}", letter as char, number),
    ))
}

/// A scan may start after a gap. Catalog chunk indices still start at zero,
/// but the ENDARC number is relative to the original first volume.
pub(crate) fn first_volume_index(path: &Path, new_numbering: bool) -> u64 {
    let number = if new_numbering {
        part_volume_number
    } else {
        legacy_volume_number
    };
    path.file_name()
        .and_then(number)
        .unwrap_or(1)
        .saturating_sub(1)
}

fn legacy_volumes(index: &SiblingIndex, parent: &Path, base: &OsStr, start: u64) -> Vec<PathBuf> {
    let mut volumes = Vec::new();
    for n in start..=crate::fs::volume::LEGACY_VOLUME_MAX as u64 {
        let candidate = if n == 1 {
            parent.join(with_name_suffix(base, ".rar"))
        } else {
            let i = n - 2;
            legacy_volume_path(parent, base, b'r' + (i / 100) as u8, (i % 100) as u8)
        };
        // A gap ends the whole chain, not just one letter's run.
        let Some(vol) = index.resolve(&candidate) else {
            break;
        };
        volumes.push(vol);
    }
    volumes
}

/// An apparent `.partN.rar` followed by `.r00` has two possible naming
/// families. The read preference must not authorize `-da` for either set.
pub(crate) fn mixed_legacy_names(paths: &[PathBuf]) -> bool {
    matches!(paths, [first, second, ..] if first.file_name().and_then(part_volume_base).is_some()
        && first_volume_index(second, false) != 0)
}

// Only an old-format volume marker overrides the apparent `.partN` stem.
fn is_rar13_volume(path: &Path) -> bool {
    let mut main = [0; 7];
    path.is_file()
        && std::fs::File::open(path)
            .and_then(|mut f| f.read_exact(&mut main))
            .is_ok()
        && &main[..4] == crate::detect::RAR13_SIGNATURE
        && u16::from_le_bytes([main[4], main[5]]) >= 7
        && main[6] & 1 != 0
}

/// Discover all volumes of a multi-volume RAR5 or legacy archive.
///
/// Given a volume path in a complete set, returns a sorted list of all volume
/// paths starting from the first. When the named volume lies after a gap in
/// the set, discovery instead returns the contiguous suffix starting at that
/// volume, matching WinRAR (which lists the members the named volume carries).
/// Handles the `.partN.rar` naming convention
/// (zero-padded or not; WinRAR pads to the digit count of the total volume
/// count, e.g. `part01..part15`) and the legacy naming used by RAR 1.5–3.x
/// sets (first volume `x.rar`, then `x.r00`, `x.r01`, … `.r99`, then
/// `x.s00`, … — one letter per hundred volumes). Volume names are matched
/// ASCII-case-insensitively so upper-case sets open on case-sensitive
/// filesystems too, and on Unix they are matched as raw bytes so a base
/// that is not valid UTF-8 is discovered.
pub fn discover_volumes(path: impl AsRef<Path>) -> Vec<PathBuf> {
    let path = path.as_ref();
    let Some(file_name) = path.file_name() else {
        return vec![path.to_path_buf()];
    };
    let parent = path.parent().unwrap_or(Path::new("."));
    // `read_dir("")` is invalid; a bare file name still means the current
    // directory.
    let scan_dir = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let index = SiblingIndex::new(scan_dir);

    // Match .partN.rar naming (zero-padded or not). An SFX set keeps the
    // module on its first volume, named `{base}.part1.exe` on Windows and
    // `{base}.part1.sfx` elsewhere; that spelling is used for part 1 whenever
    // the plain `.part1.rar` is absent, so any starting volume (and the base
    // name) resolves the set.
    if let Some((base, width)) = part_volume_base(file_name) {
        let Some(requested_n) = part_volume_number(file_name).filter(|&n| n > 0) else {
            return vec![path.to_owned()];
        };
        // A named data volume fixes both its spelling and its identity. Only
        // a later part (or a REV lookup) may infer the first extension.
        let data = !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("rev"));
        let requested = index.resolve(path);
        if data
            && (requested.is_none()
                || (requested_n > 1
                    && !path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("rar"))))
        {
            return vec![requested.unwrap_or_else(|| path.to_owned())];
        }
        let first_volume = |width: usize| -> Option<PathBuf> {
            if data && requested_n == 1 {
                return requested.clone();
            }
            let rar = part_volume_path(parent, &base, 1, width);
            if let Some(volume) = index.resolve(&rar) {
                return Some(volume);
            }
            for extension in ["exe", "sfx"] {
                let sfx = parent.join(with_name_suffix(
                    &base,
                    &format!(".part{:0width$}.{extension}", 1, width = width),
                ));
                if let Some(volume) = index.resolve(&sfx) {
                    return Some(volume);
                }
            }
            None
        };
        let scan_from = |start: u64, width: usize| -> Vec<PathBuf> {
            let mut volumes = Vec::new();
            for n in start.max(1)..=u64::MAX {
                let vol = if n == 1 {
                    first_volume(width)
                } else {
                    index.resolve(&part_volume_path(parent, &base, n, width))
                };
                if let Some(vol) = vol {
                    volumes.push(vol);
                } else {
                    break;
                }
            }
            volumes
        };
        // RAR 1.3/1.4 treats `set.part1` as a literal base if the old
        // continuation exists. Otherwise keep accepting part-numbered sets.
        if let Some(first) = first_volume(width)
            && let Some(stem) = first.file_stem()
            && first
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("rar"))
            && index.resolve(&first.with_extension("r00")).is_some()
            && is_rar13_volume(&first)
        {
            if requested_n != 1 {
                return vec![index.resolve(path).unwrap_or_else(|| path.to_owned())];
            }
            return legacy_volumes(&index, parent, stem, 1);
        }
        let prefix = scan_from(1, width);
        if !prefix.is_empty() && requested_n <= prefix.len() as u64 {
            return prefix;
        }
        // The named volume is past a gap (or earlier parts are missing):
        // official opens the present suffix starting at the file the caller
        // named instead of silently falling back to the first prefix volume.
        if index.resolve(path).is_some() {
            let suffix = scan_from(requested_n, width);
            if !suffix.is_empty() {
                return suffix;
            }
        }
        // Fall back to the unpadded enumeration (mixed/odd sets).
        if width != 1 {
            let fallback = scan_from(1, 1);
            if !fallback.is_empty() && requested_n <= fallback.len() as u64 {
                return fallback;
            }
            if index.resolve(path).is_some() {
                let suffix = scan_from(requested_n, 1);
                if !suffix.is_empty() {
                    return suffix;
                }
            }
        }
        // A named part that does not exist must fail to open on its own path
        // rather than opening some other volume of the set.
        return vec![path.to_path_buf()];
    }

    // Legacy volume naming: x.rar, x.r00, x.r01, …; extension letters
    // advance every hundred volumes (r, s, t, …).
    if let Some(base) = legacy_volume_base_os(file_name) {
        let scan_from = |start| legacy_volumes(&index, parent, &base, start);
        let volumes = scan_from(1);
        let requested_resolved = index.resolve(path);
        let requested_in_prefix = requested_resolved.as_ref().is_some_and(|requested| {
            volumes.iter().any(|volume| {
                volume == requested
                    || volume.file_name().is_some_and(|a| {
                        requested.file_name().is_some_and(|b| {
                            a.to_string_lossy()
                                .eq_ignore_ascii_case(&b.to_string_lossy())
                        })
                    })
            })
        });
        if requested_in_prefix {
            return volumes;
        }
        if let Some(requested) = requested_resolved.as_ref() {
            let requested_n = legacy_volume_number(file_name).unwrap_or(1);
            let suffix = scan_from(requested_n);
            if !suffix.is_empty() {
                return suffix;
            }
            return vec![requested.clone()];
        }
        // A named legacy volume that does not exist must fail to open on its
        // own path rather than silently opening an earlier part. When no
        // legacy volume exists at all, fall through to the `{base}.part1`
        // inference below (the caller may have named the set's base).
        if !volumes.is_empty() || legacy_volume_number(file_name) != Some(1) {
            return vec![path.to_path_buf()];
        }
    }

    // An existing, explicitly named standalone file (including an SFX)
    // must never be redirected to a neighbouring .part1 archive.
    if let Some(requested) = index.resolve(path) {
        return vec![requested];
    }

    // Check if path itself names a single-volume file that has a
    // `{base}.part1.rar` (or SFX) first volume beside it. A caller naming the
    // base (`set.rar`) must still find the set, and so must one naming a
    // middle part.
    if let Some(stem) = path.file_stem() {
        let first_volume = |suffix: &str| -> Option<std::path::PathBuf> {
            let probe = index.resolve(&parent.join(with_name_suffix(stem, suffix)))?;
            (probe != path).then_some(probe)
        };
        if let Some(first) = first_volume(".part1.rar") {
            return discover_volumes(&first);
        }
        // An SFX set's first volume is `{base}.part1.exe` (Windows) or
        // `{base}.part1.sfx` (elsewhere).
        for extension in ["exe", "sfx"] {
            if let Some(first) = first_volume(&format!(".part1.{extension}")) {
                return discover_volumes(&first);
            }
        }
        // The maximum 16384-part set needs five digits.
        for width in 2..=5 {
            for extension in ["rar", "exe", "sfx"] {
                let suffix = format!(".part{:0width$}.{extension}", 1, width = width);
                if let Some(first) = first_volume(&suffix) {
                    return discover_volumes(&first);
                }
            }
        }
    }

    vec![path.to_path_buf()]
}

#[cfg(test)]
mod tests {
    use super::discover_volumes;

    fn names(path: &std::path::Path) -> Vec<String> {
        discover_volumes(path)
            .iter()
            .map(|volume| volume.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn sfx_first_volume_exe_is_discovered_from_every_spelling() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["set.part1.exe", "set.part2.rar", "set.part3.rar"] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        let expected = ["set.part1.exe", "set.part2.rar", "set.part3.rar"];
        for start in ["set.part1.exe", "set.part2.rar", "set.rar"] {
            assert_eq!(names(&dir.path().join(start)), expected, "{start}");
        }
    }

    #[test]
    fn sfx_first_volume_sfx_is_discovered_from_every_spelling() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["set.part1.sfx", "set.part2.rar", "set.part3.rar"] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        let expected = ["set.part1.sfx", "set.part2.rar", "set.part3.rar"];
        for start in ["set.part1.sfx", "set.part2.rar", "set.rar"] {
            assert_eq!(names(&dir.path().join(start)), expected, "{start}");
        }
    }

    #[test]
    fn padded_sfx_first_volume_is_discovered() {
        for expected in [
            ["set.part01.exe", "set.part02.rar", "set.part03.rar"],
            ["set.part01.sfx", "set.part02.rar", "set.part03.rar"],
            [
                "set.part00001.sfx",
                "set.part00002.rar",
                "set.part00003.rar",
            ],
        ] {
            let dir = tempfile::tempdir().unwrap();
            for name in expected {
                std::fs::write(dir.path().join(name), b"x").unwrap();
            }
            for start in [expected[0], expected[1], "set.rar"] {
                assert_eq!(names(&dir.path().join(start)), expected, "{start}");
            }
        }
    }

    #[test]
    fn a_volume_after_a_hole_discovers_the_present_suffix() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["set.part1.rar", "set.part3.rar", "set.part4.rar"] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        assert_eq!(names(&dir.path().join("set.part1.rar")), ["set.part1.rar"]);
        assert_eq!(
            names(&dir.path().join("set.part3.rar")),
            ["set.part3.rar", "set.part4.rar"]
        );
        assert_eq!(names(&dir.path().join("set.part4.rar")), ["set.part4.rar"]);
        // A nonexistent part must not fall back to an earlier existing part.
        assert_eq!(names(&dir.path().join("set.part2.rar")), ["set.part2.rar"]);
    }

    #[test]
    fn invalid_part_numbers_do_not_fall_back_to_a_different_archive() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("set.part1.rar"), b"x").unwrap();
        for name in [
            "set.part0.rar",
            "set.part18446744073709551615.rar",
            "set.part18446744073709551616.rar",
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, b"x").unwrap();
            assert_eq!(names(&path), [name]);
        }
    }

    #[test]
    fn legacy_letter_roll_requires_all_preceding_volumes() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("set.rar");
        let next = dir.path().join("set.s00");
        for path in [&first, &next, &dir.path().join("set.r00")] {
            std::fs::write(path, b"x").unwrap();
        }
        assert_eq!(names(&first), ["set.rar", "set.r00"]);
        assert_eq!(names(&next), ["set.s00"]);
        for i in 1..100 {
            std::fs::write(dir.path().join(format!("set.r{i:02}")), b"x").unwrap();
        }
        assert_eq!(names(&next), names(&first));
        assert_eq!(names(&first).len(), 102);
    }

    #[test]
    fn a_legacy_volume_after_a_hole_discovers_the_present_suffix() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["set.rar", "set.r01", "set.r02"] {
            std::fs::write(dir.path().join(name), b"x").unwrap();
        }
        assert_eq!(names(&dir.path().join("set.rar")), ["set.rar"]);
        assert_eq!(names(&dir.path().join("set.r01")), ["set.r01", "set.r02"]);
        assert_eq!(names(&dir.path().join("set.r02")), ["set.r02"]);
        assert_eq!(names(&dir.path().join("set.r00")), ["set.r00"]);

        // Once a full legacy set exists, naming any existing part returns the
        // whole prefix, including from the last volume.
        std::fs::write(dir.path().join("set.r00"), b"x").unwrap();
        let all = ["set.rar", "set.r00", "set.r01", "set.r02"];
        for start in all {
            assert_eq!(names(&dir.path().join(start)), all, "{start}");
        }
    }
}
