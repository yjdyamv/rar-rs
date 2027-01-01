//! Volume naming policy: base extraction, part-number path builders and
//! the `.partN.rar` name parser shared by archive discovery, creation and
//! the recovery-volume machinery.

use std::path::{Path, PathBuf};

/// Strip one of `extensions` from the end of `name`, matching ASCII
/// case-insensitively while returning a slice of the original spelling.
fn strip_extension_ci<'a>(name: &'a str, extensions: &[&str]) -> Option<&'a str> {
    for extension in extensions {
        let Some(start) = name.len().checked_sub(extension.len()) else {
            continue;
        };
        if name.as_bytes()[start..].eq_ignore_ascii_case(extension.as_bytes()) {
            return Some(&name[..start]);
        }
    }
    None
}

/// Strip a trailing `.rar`, `.rev`, `.exe` or `.sfx` extension (ASCII
/// case-insensitive). `.exe`/`.sfx` cover the SFX first volume
/// (`{base}.part1.exe` on Windows, `{base}.part1.sfx` elsewhere).
fn strip_archive_extension(name: &str) -> Option<&str> {
    strip_extension_ci(name, &[".rar", ".rev", ".exe", ".sfx"])
}

/// Split a `{base}.part{N}` stem (extension already stripped) at its LAST
/// `.part`: returns `(base, digit width)` when the trailing segment is all
/// ASCII digits and the base is non-empty. The last occurrence matters for
/// bases that themselves contain `.part` (`my.partition.part2.rar` →
/// `("my.partition", 1)`). Matching is ASCII case-insensitive; the returned
/// base slices the original `name`, preserving its casing.
fn split_part_stem(name: &str) -> Option<(&str, usize)> {
    let lower = name.to_ascii_lowercase();
    let (base, tail) = lower.rsplit_once(".part")?;
    if base.is_empty() || tail.is_empty() || !tail.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((&name[..base.len()], tail.len()))
}

/// Extract the volume base and the zero-padding width of the part number
/// from a name like `archive.part3.rar` → `("archive", 1)` or
/// `archive.part03.rar` → `("archive", 2)`. WinRAR pads the number to the
/// digit count of the total volume count (part01..part15), so both forms
/// must be discoverable.
pub(crate) fn extract_volume_base(name: &str) -> Option<(String, usize)> {
    let stem = strip_archive_extension(name)?;
    split_part_stem(stem).map(|(base, width)| (base.to_string(), width))
}

/// Volume base of an archive path, stripping `.partN.rar` or `.rar`
/// suffixes (used by the recovery-volume machinery).
pub(crate) fn volume_base_of(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("archive");
    if let Some((base, _)) = extract_volume_base(name) {
        return base;
    }
    if let Some(stem) = strip_extension_ci(name, &[".rar"]) {
        return stem.to_string();
    }
    name.to_string()
}

/// Zero-padding width of the part number in a volume name
/// (`archive.part03.rar` → 2, `archive.part3.rar` → 1). Used to name
/// `.rev` files identically to their volume set.
pub(crate) fn volume_part_width(path: &Path) -> usize {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(extract_volume_base)
        .map(|(_, w)| w)
        .unwrap_or(1)
}

pub(crate) fn volume_path(parent: &Path, base: &str, part_num: usize) -> PathBuf {
    parent.join(format!("{base}.part{part_num}.rar"))
}

/// Legacy volume naming ceiling: `{base}.rar` plus `r00`..`z99` — 901
/// volumes. Larger sets cannot be named (or discovered) in the legacy
/// `.rNN` scheme.
pub(crate) const LEGACY_VOLUME_MAX: usize = 901;

/// Legacy RAR 1.5–3.x volume name: the first volume is `{base}.rar`, then
/// `{base}.r00`, `{base}.r01`, … `.r99`, then `{base}.s00`, … — one extension
/// letter per hundred volumes, matching WinRAR's RAR4 multi-volume naming.
pub(crate) fn volume_path_rar4(parent: &Path, base: &str, part_num: usize) -> PathBuf {
    if part_num <= 1 {
        return parent.join(format!("{base}.rar"));
    }
    let idx = part_num - 2;
    let letter = b'r' + (idx / 100) as u8;
    let num = idx % 100;
    parent.join(format!("{base}.{}{:02}", letter as char, num))
}

/// Legacy volume base from `x.rar` / `x.r00` / `x.s37` (case-insensitive),
/// the inverse of [`volume_path_rar4`].
pub(crate) fn legacy_volume_base(name: &str) -> Option<String> {
    // ASCII lowercasing keeps byte offsets valid for slicing `name`.
    let lower = name.to_ascii_lowercase();
    if let Some(base) = lower.strip_suffix(".rar") {
        return Some(name[..base.len()].to_string());
    }
    let bytes = lower.as_bytes();
    if bytes.len() >= 5
        && bytes[bytes.len() - 4] == b'.'
        && bytes[bytes.len() - 3].is_ascii_lowercase()
        && bytes[bytes.len() - 3] >= b'r'
        && bytes[bytes.len() - 3] <= b'z'
        && bytes[bytes.len() - 2].is_ascii_digit()
        && bytes[bytes.len() - 1].is_ascii_digit()
    {
        let end = bytes.len() - 4;
        return Some(name[..end].to_string());
    }
    None
}

/// Volume path with the part number zero-padded to `width` digits
/// (`part01.rar` for width 2), matching WinRAR's naming for sets of 10
/// or more volumes.
pub(crate) fn volume_path_padded(
    parent: &Path,
    base: &str,
    part_num: usize,
    width: usize,
) -> PathBuf {
    parent.join(format!("{base}.part{part_num:0width$}.rar"))
}

/// Part number encoded in a volume file name of the set based at `base`, or
/// `None` when the name does not belong to that set.
///
/// Both naming families are covered: `{base}.partN.rar` (WinRAR's default)
/// and the RAR 1.5–4.x `{base}.rar` / `{base}.rNN` scheme.
fn volume_part_number(name: &str, base: &str) -> Option<u64> {
    if part_volume_base(name) == Some(base) {
        let lower = name.to_ascii_lowercase();
        let tail = lower.rsplit_once(".part")?.1;
        let digits: String = tail.chars().take_while(char::is_ascii_digit).collect();
        return digits.parse().ok();
    }
    if legacy_volume_base(name).as_deref() != Some(base) {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".rar") {
        return Some(1);
    }
    // `{base}.rNN` … `{base}.zNN`: one extension letter per hundred volumes.
    let bytes = lower.as_bytes();
    let letter = *bytes.get(bytes.len().checked_sub(3)?)?;
    if !(b'r'..=b'z').contains(&letter) {
        return None;
    }
    let num: u64 = lower.get(lower.len() - 2..)?.parse().ok()?;
    Some(2 + u64::from(letter - b'r') * 100 + num)
}

/// Every volume of the set that is currently on disk, in part order.
///
/// Volume *discovery* stops at the first gap, which is right for reading — the
/// scan cannot continue past a missing part — but wrong for an edit that
/// rewrites volumes in place: the volumes after the gap belong to the set and
/// must neither be left out of the rewrite nor be treated as stale leftovers.
pub(crate) fn present_volume_paths(path: &Path) -> Vec<PathBuf> {
    let parent = path.parent().unwrap_or(Path::new("."));
    let dir = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let base = volume_base_of(path);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let candidate = entry.path();
        let Some(name) = candidate.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if let Some(number) = volume_part_number(name, &base) {
            found.push((number, candidate));
        }
    }
    found.sort_by_key(|(number, _)| *number);
    found.into_iter().map(|(_, path)| path).collect()
}

/// Base name of a `{base}.partN.rar` / SFX `.part1.exe` (Windows) or
/// `.part1.sfx` (elsewhere) volume file, if the name parses as one.
fn part_volume_base(name: &str) -> Option<&str> {
    let stem = strip_extension_ci(name, &[".rar", ".exe", ".sfx"])?;
    split_part_stem(stem).map(|(base, _)| base)
}

/// Base name of a `{base}.partN.rev` recovery-volume file, if the name parses
/// as one.
fn part_recovery_base(name: &str) -> Option<&str> {
    let stem = strip_extension_ci(name, &[".rev"])?;
    split_part_stem(stem).map(|(base, _)| base)
}

/// Base name of a plain `{base}.rar` single-volume archive, if the name is
/// one. A set being written over a previous single-volume archive of the same
/// base must retire that file (its `{base}.partN.rar` names do not match it).
/// A `.partN` stem is a volume, handled by [`part_volume_base`], not here.
fn plain_volume_base(name: &str) -> Option<&str> {
    let stem = strip_extension_ci(name, &[".rar", ".sfx"])?;
    if split_part_stem(stem).is_some() {
        return None;
    }
    Some(stem)
}

/// Existing volume files of the set based at `base` that `keep` does not
/// cover, in the naming family selected by `rar4`.
///
/// The multi-volume commit uses this to retire leftover files from a
/// previous set: a shrinking overwrite must not leave stale parts behind,
/// and an overwrite that no longer requests recovery volumes must not leave
/// the old `.rev` files behind either. Only files that parse as volumes (or
/// `.rev` recovery volumes — RAR5 and legacy, the latter resolved by data
/// volumes) of `base` are returned, so the new set's own staged temporaries
/// never match.
///
/// `legacy_rev_owned` answers "does this `.rev` name belong to the set based
/// at `base`?" for the RAR 1.5–4.x naming family. It is injected because the
/// answer needs that family's `.rev` name grammar *and* the data-volume
/// existence scoring that resolves ambiguous names (`set44_2_1.rev` reads as
/// `set` + data 44 or `set4` + data 4) — knowledge owned by
/// `recovery::volumes::rar4`, which this leaf module must not reach into. The caller
/// (`archive`, which may depend on both) passes
/// [`crate::recovery::volumes::rar4::rev_name_belongs_to_set`]. RAR5 `.rev` names need
/// no such help.
pub(crate) fn stale_volume_paths(
    parent: &Path,
    base: &str,
    rar4: bool,
    keep: &[PathBuf],
    legacy_rev_owned: &dyn Fn(&Path, &str, &str) -> bool,
) -> Vec<PathBuf> {
    // A bare archive name has an empty `parent()`; it still means the current
    // directory, and the `keep` paths were built the same way, so compare by
    // file name rather than by (differently prefixed) full path.
    let dir = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let keep_names: Vec<&std::ffi::OsStr> =
        keep.iter().filter_map(|path| path.file_name()).collect();
    let mut stale = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return stale;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(file_name) = path.file_name() else {
            continue;
        };
        if keep_names.contains(&file_name) {
            continue;
        }
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let matches = if rar4 {
            // A RAR 1.5–4.x set is named either the modern `.partNN.rar` way
            // (the default) or the old `.rar`/`.rNN` way (`-vn`), so an
            // overwrite must retire leftovers of *both* families, plus their
            // `.rev` recovery volumes (an overwrite that drops `-rv` must not
            // leave the old parity files behind).
            legacy_volume_base(name).as_deref() == Some(base)
                || part_volume_base(name) == Some(base)
                || part_recovery_base(name) == Some(base)
                || legacy_rev_owned(dir, base, name)
        } else {
            // The old set's `.rev` recovery volumes go with it: they are
            // regenerated after the new data volumes commit. A previous
            // single-volume `{base}.rar` is retired too — reshaping a single
            // file into a set (`-v` on an existing archive) replaces it.
            part_volume_base(name) == Some(base)
                || part_recovery_base(name) == Some(base)
                || plain_volume_base(name) == Some(base)
        };
        if matches {
            stale.push(path);
        }
    }
    stale.sort();
    stale
}

#[cfg(test)]
mod tests {
    use super::stale_volume_paths;
    use std::path::Path;

    /// The RAR5 cases below never consult the injected legacy `.rev` verdict.
    fn no_legacy_rev(_: &Path, _: &str, _: &str) -> bool {
        false
    }

    #[test]
    fn data_volumes_exclude_recovery_files_even_across_gaps() {
        let dir = tempfile::tempdir().unwrap();
        let paths =
            ["set.part1.rar", "set.part3.rar", "set.part1.REV"].map(|name| dir.path().join(name));
        for path in &paths {
            std::fs::write(path, b"x").unwrap();
        }
        assert_eq!(super::present_volume_paths(&paths[0]), paths[..2]);
    }

    #[test]
    fn part_base_splits_at_the_last_part_segment() {
        assert_eq!(
            super::extract_volume_base("my.partition.part2.rar"),
            Some(("my.partition".to_string(), 1))
        );
        assert_eq!(
            super::extract_volume_base("my.part2.rar"),
            Some(("my".to_string(), 1))
        );
        // `part01`: part number 1, zero-padding width 2.
        assert_eq!(
            super::extract_volume_base("set.part01.rar"),
            Some(("set".to_string(), 2))
        );
        // Not part-volume names: the `.part` inside `partition` is not the
        // segment separator, and `.rar`/`.rNN` legacy naming is untouched.
        assert_eq!(super::extract_volume_base("my.partition.rar"), None);
        assert_eq!(super::extract_volume_base("archive.rar"), None);
        assert_eq!(super::extract_volume_base("archive.r00"), None);
        assert_eq!(super::extract_volume_base("archive.exe"), None);
        // SFX first volume: WinRAR names it `{base}.part1.exe`.
        assert_eq!(
            super::extract_volume_base("set.part1.exe"),
            Some(("set".to_string(), 1))
        );
        assert_eq!(
            super::extract_volume_base("set.part01.exe"),
            Some(("set".to_string(), 2))
        );
        // Linux SFX first volume uses `.sfx` instead of `.exe`.
        assert_eq!(
            super::extract_volume_base("set.part1.sfx"),
            Some(("set".to_string(), 1))
        );
        assert_eq!(
            super::extract_volume_base("set.part01.RAR"),
            Some(("set".to_string(), 2))
        );
        assert_eq!(
            super::legacy_volume_base("archive.rar").as_deref(),
            Some("archive")
        );
        assert_eq!(
            super::legacy_volume_base("archive.r00").as_deref(),
            Some("archive")
        );
    }

    #[test]
    fn volume_base_of_agrees_with_part_discovery() {
        assert_eq!(
            super::volume_base_of(Path::new("dir/my.partition.part2.rar")),
            "my.partition"
        );
        assert_eq!(
            super::volume_base_of(Path::new("dir/my.partition.rar")),
            "my.partition"
        );
        assert_eq!(super::volume_base_of(Path::new("dir/my.part2.rar")), "my");
        assert_eq!(
            super::volume_base_of(Path::new("dir/archive.rar")),
            "archive"
        );
        // The legacy `.rNN` fallback still strips only `.rar`.
        assert_eq!(
            super::volume_base_of(Path::new("dir/archive.r00")),
            "archive.r00"
        );
        // An SFX set's first volume is `{base}.part1.exe` (Windows) or
        // `{base}.part1.sfx` (elsewhere).
        assert_eq!(super::volume_base_of(Path::new("dir/set.part1.exe")), "set");
        assert_eq!(super::volume_base_of(Path::new("dir/set.part1.sfx")), "set");
        assert_eq!(
            super::volume_base_of(Path::new("dir/set.part01.exe")),
            "set"
        );
    }

    #[test]
    fn stale_scan_ignores_staged_temporaries_and_kept_parts() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        std::fs::write(parent.join("set.part01.rar"), b"old").unwrap();
        std::fs::write(parent.join("set.part02.rar"), b"old").unwrap();
        std::fs::write(parent.join(".set.rar.1.tmp.part1.rar"), b"stage").unwrap();
        std::fs::write(parent.join("other.part01.rar"), b"other").unwrap();

        let keep = vec![parent.join("set.part01.rar")];
        let stale = stale_volume_paths(parent, "set", false, &keep, &no_legacy_rev);
        let names: Vec<String> = stale
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["set.part02.rar"]);
    }

    #[test]
    fn stale_scan_matches_an_sfx_first_volume_exe() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        // A WinRAR SFX set names its first volume `.part1.exe`; an
        // overwrite must retire it even though the new first volume is a
        // plain `.part1.rar`.
        std::fs::write(parent.join("set.part1.exe"), b"stub").unwrap();
        std::fs::write(parent.join("set.part2.rar"), b"old").unwrap();

        let keep = vec![parent.join("set.part1.rar")];
        let stale = stale_volume_paths(parent, "set", false, &keep, &no_legacy_rev);
        let names: Vec<String> = stale
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["set.part1.exe", "set.part2.rar"]);
    }

    #[test]
    fn stale_scan_matches_legacy_rar4_volume_names() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        std::fs::write(parent.join("set.rar"), b"first").unwrap();
        std::fs::write(parent.join("set.r00"), b"second").unwrap();
        std::fs::write(parent.join("set.r01"), b"third").unwrap();

        let keep = vec![parent.join("set.rar")];
        let stale = stale_volume_paths(parent, "set", true, &keep, &no_legacy_rev);
        let names: Vec<String> = stale
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["set.r00", "set.r01"]);
    }

    #[test]
    fn stale_scan_retires_legacy_recovery_volumes() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        std::fs::write(parent.join("set.rar"), b"first").unwrap();
        std::fs::write(parent.join("set.r00"), b"second").unwrap();
        // The four legacy `.rev` name shapes for this base.
        std::fs::write(parent.join("set.part2.rev"), b"rev").unwrap();
        std::fs::write(parent.join("set2.rev"), b"rev").unwrap();
        std::fs::write(parent.join("set3_2_1.rev"), b"rev").unwrap();
        std::fs::write(parent.join("set.part3_2_1.rev"), b"rev").unwrap();
        // A different base and a non-rev file must survive.
        std::fs::write(parent.join("set-extra.rev"), b"other").unwrap();
        std::fs::write(parent.join("set.txt"), b"other").unwrap();

        let keep = vec![parent.join("set.rar"), parent.join("set.r00")];
        // The legacy `.rev` verdict is injected; the grammar and the
        // ambiguity scoring that produce it are asserted in `recovery::volumes::rar4`
        // (see its `rev_name_belongs_to_set` tests). Here the verdict is a
        // stand-in so this test stays a test of the scan's mechanism.
        let claimed = [
            "set.part2.rev",
            "set2.rev",
            "set3_2_1.rev",
            "set.part3_2_1.rev",
        ];
        let owned = |_: &Path, _: &str, name: &str| claimed.contains(&name);
        let stale = stale_volume_paths(parent, "set", true, &keep, &owned);
        let names: Vec<String> = stale
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec![
                "set.part2.rev",
                "set.part3_2_1.rev",
                "set2.rev",
                "set3_2_1.rev"
            ]
        );
    }
}

#[test]
fn unicode_names_do_not_panic_on_case_folding() {
    // `İ` lowercases to two chars, so a lowercase-derived byte index is
    // not a valid index into the original name.
    let name = "İİİİİ.rar";
    assert_eq!(legacy_volume_base(name).as_deref(), Some("İİİİİ"));
    assert_eq!(
        extract_volume_base("İİİİİ.part07.rar"),
        Some(("İİİİİ".to_string(), 2))
    );
}
