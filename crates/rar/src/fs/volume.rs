//! Volume naming policy shared by discovery, creation and recovery.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy)]
enum Extension {
    Rar,
    Rev,
    Exe,
    Sfx,
    Legacy(u64),
}

#[derive(Clone, Copy)]
struct Part<'a> {
    base: &'a str,
    digits: &'a str,
}

impl<'a> Part<'a> {
    fn parse(stem: &'a str) -> Option<Self> {
        // Only the last segment is significant: `my.part2.partition.PART03`.
        let (base, segment) = stem.rsplit_once('.')?;
        let (prefix, digits) = segment.split_at_checked(4)?;
        if base.is_empty()
            || !prefix.eq_ignore_ascii_case("part")
            || digits.is_empty()
            || !digits.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        Some(Self { base, digits })
    }
}

#[derive(Clone, Copy)]
struct VolumeName<'a> {
    stem: &'a str,
    extension: Extension,
    part: Option<Part<'a>>,
}

/// A syntactic part name supplies a base and width even when its number is
/// not usable. Only resolved roles may participate in edits or retirement.
enum Role<'a> {
    Data(&'a str, u64),
    Legacy(&'a str, u64),
    Recovery(&'a str),
    LegacyRecovery,
    PlainSfx(&'a str),
}

impl<'a> VolumeName<'a> {
    fn parse(name: &'a str) -> Option<Self> {
        let (stem, ext) = name.rsplit_once('.')?;
        let extension = if ext.eq_ignore_ascii_case("rar") {
            Extension::Rar
        } else if ext.eq_ignore_ascii_case("rev") {
            Extension::Rev
        } else if ext.eq_ignore_ascii_case("exe") {
            Extension::Exe
        } else if ext.eq_ignore_ascii_case("sfx") {
            Extension::Sfx
        } else {
            let &[letter, tens @ b'0'..=b'9', ones @ b'0'..=b'9'] = ext.as_bytes() else {
                return None;
            };
            let letter = letter.to_ascii_lowercase();
            if stem.is_empty() || !(b'r'..=b'z').contains(&letter) {
                return None;
            }
            let index =
                u64::from(letter - b'r') * 100 + u64::from((tens - b'0') * 10 + (ones - b'0'));
            Extension::Legacy(2 + index)
        };
        let part = match extension {
            Extension::Legacy(_) => None,
            _ => Part::parse(stem),
        };
        Some(Self {
            stem,
            extension,
            part,
        })
    }

    fn archive_base(self) -> Option<&'a str> {
        match (self.extension, self.part) {
            (_, Some(part)) => Some(part.base),
            (Extension::Rar | Extension::Legacy(_), None) => Some(self.stem),
            _ => None,
        }
    }

    fn role(self, legacy_first: &HashSet<&str>) -> Option<Role<'a>> {
        use Extension::*;
        match (self.extension, self.part) {
            (Legacy(number), _) => Some(Role::Legacy(self.stem, number)),
            (Rar, None) => Some(Role::Data(self.stem, 1)),
            // `x.part1.rar` can also be the first volume of `x.part1.r00`.
            (Rar, Some(_)) if legacy_first.contains(self.stem) => Some(Role::Legacy(self.stem, 1)),
            (Rev, None) => Some(Role::LegacyRecovery),
            (Sfx, None) => Some(Role::PlainSfx(self.stem)),
            (Exe, None) => None,
            (extension, Some(part)) => {
                let number = part.digits.parse::<u64>().ok().filter(|&n| n != 0)?;
                match extension {
                    Rar => Some(Role::Data(part.base, number)),
                    Rev => Some(Role::Recovery(part.base)),
                    Exe | Sfx if number == 1 => Some(Role::Data(part.base, 1)),
                    _ => None,
                }
            }
        }
    }
}

/// Read once, including kept files: even a kept `.r00` disambiguates its
/// `.rar` sibling. Extension matching folds ASCII but base identity is exact.
fn directory_names(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.rsplit_once('.').is_some_and(|(_, ext)| ext.len() == 3))
        .collect()
}

struct VolumeFiles<'a> {
    entries: Vec<(&'a str, VolumeName<'a>)>,
    legacy_first: HashSet<&'a str>,
}

impl<'a> VolumeFiles<'a> {
    fn new(names: &'a [String]) -> Self {
        let mut entries = Vec::new();
        let mut legacy_first = HashSet::new();
        for name in names {
            let Some(volume) = VolumeName::parse(name) else {
                continue;
            };
            if matches!(volume.extension, Extension::Legacy(2)) {
                legacy_first.insert(volume.stem);
            }
            entries.push((name.as_str(), volume));
        }
        Self {
            entries,
            legacy_first,
        }
    }

    fn roles(&self) -> impl Iterator<Item = (&'a str, Role<'a>)> {
        self.entries
            .iter()
            .filter_map(|&(name, volume)| Some((name, volume.role(&self.legacy_first)?)))
    }
}

/// Base and digit width of `.partN.rar`, `.partN.rev` or a numbered SFX.
pub(crate) fn extract_volume_base(name: &str) -> Option<(String, usize)> {
    let part = VolumeName::parse(name)?.part?;
    Some((part.base.to_owned(), part.digits.len()))
}

/// Use one transaction base for every data entry, including `.r00`..`.z99`.
pub(crate) fn volume_base_of(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("archive");
    VolumeName::parse(name)
        .and_then(VolumeName::archive_base)
        .unwrap_or(name)
        .to_owned()
}

/// Preserve the digit width when naming recovery volumes for a set.
pub(crate) fn volume_part_width(path: &Path) -> usize {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(VolumeName::parse)
        .and_then(|v| v.part)
        .map_or(1, |part| part.digits.len())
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
    let volume = VolumeName::parse(name)?;
    match volume.extension {
        Extension::Rar | Extension::Legacy(_) => Some(volume.stem.to_owned()),
        _ => None,
    }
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

/// Every volume of the set that is currently on disk, in part order.
///
/// Volume *discovery* stops at the first gap, which is right for reading — the
/// scan cannot continue past a missing part — but wrong for an edit that
/// rewrites volumes in place: the volumes after the gap belong to the set and
/// must neither be left out of the rewrite nor be treated as stale leftovers.
pub(crate) fn present_volume_paths(path: &Path) -> Vec<PathBuf> {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return Vec::new();
    };
    let dir = super::atomic::parent_dir(path);
    let names = directory_names(&dir);
    let files = VolumeFiles::new(&names);
    let base = match VolumeName::parse(name).and_then(|volume| volume.role(&files.legacy_first)) {
        Some(Role::Data(base, _) | Role::Legacy(base, _) | Role::Recovery(base)) => base,
        _ => name,
    };
    let mut found: Vec<_> = files
        .roles()
        .filter_map(|(name, role)| match role {
            Role::Data(candidate, number) | Role::Legacy(candidate, number)
                if candidate == base =>
            {
                Some((number, name))
            }
            _ => None,
        })
        .collect();
    found.sort_unstable();
    found.into_iter().map(|(_, name)| dir.join(name)).collect()
}

/// Detect another publisher even when the two output manifests have no
/// common leaves. Do not infer authority from these names. Unlike best-effort
/// discovery, a failed scan cannot prove a namespace is still vacant.
pub(crate) fn publication_candidates(dest: &Path) -> std::io::Result<Vec<PathBuf>> {
    let dir = super::atomic::parent_dir(dest);
    let base = volume_base_of(dest);
    let mut candidates = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let leaf = entry.file_name();
        if Some(leaf.as_os_str()) == dest.file_name()
            || leaf
                .to_str()
                .and_then(VolumeName::parse)
                .is_some_and(|name| {
                    name.part
                        .map_or(name.stem, |part| part.base)
                        .eq_ignore_ascii_case(&base)
                })
        {
            candidates.push(entry.path());
        }
    }
    candidates.sort();
    Ok(candidates)
}

/// Candidate files outside `keep`. Names detect changes to a directory;
/// they never grant permission to install over or retire a file.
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
    let keep_names: HashSet<_> = keep
        .iter()
        .filter_map(|path| path.file_name()?.to_str())
        .collect();
    let names = directory_names(dir);
    let files = VolumeFiles::new(&names);
    let mut stale = Vec::new();
    for (name, role) in files.roles() {
        if keep_names.contains(name) {
            continue;
        }
        let matches = match role {
            Role::Data(candidate, _) => candidate == base,
            // x.part1.rev also spells row 1 of the legacy x.part.rar set.
            Role::Recovery(candidate) => {
                candidate == base
                    || (rar4
                        && base.ends_with(".part")
                        && name.starts_with(base)
                        && legacy_rev_owned(dir, base, name))
            }
            Role::Legacy(candidate, _) => rar4 && candidate == base,
            Role::PlainSfx(candidate) => !rar4 && candidate == base,
            Role::LegacyRecovery => rar4 && legacy_rev_owned(dir, base, name),
        };
        if matches {
            stale.push(dir.join(name));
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
    fn only_usable_numbers_and_first_part_sfx_are_owned() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        let data = [
            "İ.part2.PART001.SfX",
            "İ.part2.part18446744073709551615.rar",
        ]
        .map(|name| parent.join(name));
        let rev = parent.join("İ.part2.PART002.ReV");
        for path in data.iter().chain([&rev]) {
            std::fs::write(path, b"x").unwrap();
        }
        for suffix in [
            "part0.rar",
            "part00.rev",
            "part0.exe",
            "part2.exe",
            "part02.sfx",
            "part18446744073709551616.rar",
            "part18446744073709551616.rev",
            "part+1.rar",
            "part１.rar",
            "part1.rar.tmp",
            "exe",
        ] {
            std::fs::write(parent.join(format!("İ.part2.{suffix}")), b"other").unwrap();
        }
        assert_eq!(super::present_volume_paths(&data[0]), data);
        assert_eq!(super::present_volume_paths(&rev), data);
        assert!(super::present_volume_paths(&parent.join("İ.part2.part2.exe")).is_empty());
        let mut expected = data.to_vec();
        expected.push(rev);
        expected.sort();
        for rar4 in [false, true] {
            assert_eq!(
                stale_volume_paths(parent, "İ.part2", rar4, &[], &|_, _, name| panic!(
                    "unexpected legacy verdict for {name}"
                )),
                expected
            );
        }
    }

    #[test]
    fn syntactic_part_width_is_independent_of_role_validation() {
        for (name, width) in [
            ("set.part00.rar", 2),
            ("set.part18446744073709551616.rev", 20),
            ("set.part002.exe", 3),
        ] {
            assert_eq!(
                super::extract_volume_base(name),
                Some(("set".to_owned(), width))
            );
            assert_eq!(super::volume_base_of(Path::new(name)), "set");
            assert_eq!(super::volume_part_width(Path::new(name)), width);
        }
    }

    #[test]
    fn r00_disambiguates_a_legacy_first_volume_with_a_part_stem() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        let first = parent.join("x.part1.RAR");
        let second = parent.join("x.part1.R00");
        std::fs::write(&first, b"x").unwrap();
        assert!(stale_volume_paths(parent, "x.part1", true, &[], &no_legacy_rev).is_empty());
        assert_eq!(
            super::legacy_volume_base("x.part1.RAR").as_deref(),
            Some("x.part1")
        );
        std::fs::write(&second, b"x").unwrap();
        for rar4 in [false, true] {
            assert!(stale_volume_paths(parent, "x", rar4, &[], &no_legacy_rev).is_empty());
        }
        assert_eq!(
            super::present_volume_paths(&first),
            [first.clone(), second.clone()]
        );
        assert_eq!(
            super::present_volume_paths(&second),
            [first.clone(), second.clone()]
        );
        assert_eq!(
            stale_volume_paths(parent, "x.part1", true, &[second], &no_legacy_rev),
            [first]
        );
    }

    #[test]
    fn legacy_numbering_round_trips_through_z99_and_orders_across_gaps() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        let paths = ["a.RAR", "a.r00", "a.R99", "a.s00", "a.Z99"].map(|name| parent.join(name));
        for (path, number) in paths.iter().zip([1, 2, 101, 102, super::LEGACY_VOLUME_MAX]) {
            let built = super::volume_path_rar4(parent, "a", number);
            assert!(
                path.file_name()
                    .unwrap()
                    .eq_ignore_ascii_case(built.file_name().unwrap())
            );
            std::fs::write(path, b"x").unwrap();
        }
        for name in [
            "a.q99",
            "a.r0",
            "a.z100",
            "a.r+1",
            "a.r00.rev",
            "a.sfx",
            "a.exe",
        ] {
            std::fs::write(parent.join(name), b"other").unwrap();
        }
        assert_eq!(super::present_volume_paths(&paths[3]), paths);
        assert_eq!(
            stale_volume_paths(parent, "a", false, &paths[..1], &no_legacy_rev),
            [parent.join("a.sfx")]
        );
        let mut expected = paths.to_vec();
        expected.sort();
        assert_eq!(
            stale_volume_paths(parent, "a", true, &[], &no_legacy_rev),
            expected
        );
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
        for name in ["archive.r00", "archive.R99", "archive.s00", "archive.Z99"] {
            assert_eq!(super::volume_base_of(Path::new(name)), "archive");
        }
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
