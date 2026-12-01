//! Name and filter policy for adding files — the `-ep` / `-ep1` / `-ap` /
//! `-x` / `-n` / `-cl` / `-cu` / `-r-` semantics of the `rar a` command.
//!
//! The CLI collects its arguments through [`collect`] and hands the result
//! to [`rar_rs::ArchiveWriter::add_batch`]; this module lives with the CLI
//! because the CLI is its only consumer.
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Case conversion applied to stored names (`-cl` / `-cu`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaseKind {
    Lower,
    Upper,
}

/// Name and filter policy for the `a` command (`-ep`, `-ep1`, `-ap`,
/// `-ep4`, `-x`, `-n`, `-cl`, `-cu`, `-r-`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NamePolicy {
    pub path_prefix: Option<String>,
    /// Exclude this path prefix from stored names (`-ep4<path>`).
    pub exclude_prefix: Option<String>,
    /// Store basename-only names, no directory entries (`-ep`).
    pub basename_only: bool,
    /// Exclude the base directory from names (`-ep1`, wildcard paths).
    pub strip_base: bool,
    /// Store full paths without the drive letter (`-ep2`).
    pub full_paths: bool,
    /// Store full paths including the drive letter, `C:` written as `C_`
    /// (`-ep3`, WinRAR's convention).
    pub full_paths_drive: bool,
    /// Do not recurse into directories (`-r-`).
    pub no_recurse: bool,
    /// Wildcard expansion matches names without path separators only and
    /// does not descend into matched directories (`-r0`).
    pub wildcard_top_only: bool,
    pub case: Option<CaseKind>,
    pub include_masks: Vec<String>,
    pub exclude_masks: Vec<String>,
}

impl NamePolicy {
    /// Whether a file with the relative archive name should be added.
    ///
    /// The masks go through `selector::name_matches`, i.e. the same rule the
    /// extractor uses: a mask without a separator matches the basename, one
    /// with a separator matches the whole stored path, and a mask with no
    /// wildcard also selects a directory's subtree. Verified against 6.23
    /// (`a -n*f1.txt` stores `t/f1.txt`, `a -ns*` stores the `t/sub`
    /// directory, `a -nsub` stores nothing because the stored path is
    /// `t/sub`).
    fn file_kept(&self, rel: &str) -> bool {
        let included = self.include_masks.is_empty()
            || self
                .include_masks
                .iter()
                .any(|m| crate::selector::name_matches(rel, m));
        let excluded = self
            .exclude_masks
            .iter()
            .any(|m| crate::selector::name_matches(rel, m));
        included && !excluded
    }

    /// Whether a directory entry should be written. Directories take part in
    /// the masks exactly like files -- official `a -n*` stores `t` and `t/sub`
    /// while `a -n*.txt` stores neither, because `*.txt` matches no directory
    /// basename. `-ep`/`-ep1` still drop them.
    fn dir_entry_kept(&self, rel: &str) -> bool {
        !self.basename_only && self.file_kept(rel)
    }

    /// Whether the whole directory subtree should be skipped.
    fn dir_subtree_skipped(&self, rel: &str) -> bool {
        self.exclude_masks
            .iter()
            .any(|m| crate::selector::name_matches(rel, m))
    }

    /// The stored archive name for a member with the relative name `rel`,
    /// applying `-ep`, `-ep1`, `-ep4` and `-ap` in that order.
    fn stored_name(&self, rel: &str) -> String {
        let mut name = rel.to_string();
        if self.strip_base
            && let Some((_, rest)) = name.split_once('/')
            && !rest.is_empty()
        {
            name = rest.to_string();
        }
        if self.basename_only {
            name = name.rsplit('/').next().unwrap_or(&name).to_string();
        }
        if let Some(prefix) = &self.exclude_prefix {
            let prefix = prefix.trim_end_matches('/');
            let with_slash = format!("{prefix}/");
            // Only a *path* prefix (`sub/...`) is stripped. A member whose name
            // is exactly the prefix (the `sub` directory entry itself, or a file
            // named `sub`) is kept unchanged, matching WinRAR -- clearing it
            // dropped the directory entry from the archive.
            if name.starts_with(&with_slash) {
                name = name[with_slash.len()..].to_string();
            }
        }
        if let Some(kind) = self.case {
            name = match kind {
                CaseKind::Lower => name.to_lowercase(),
                CaseKind::Upper => name.to_uppercase(),
            };
        }
        match &self.path_prefix {
            Some(prefix) => format!("{prefix}/{name}"),
            None => name,
        }
    }
}

/// One collected add target, ready to convert into a [`rar_rs::BatchEntry`].
#[derive(Debug, Clone)]
pub struct Collected {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub level: u8,
}

/// Normalize a path argument into an archive name: relative paths stay as
/// given, absolute paths drop the leading slash — and, on Windows, the drive
/// letter (`C:\dir\f` stores `dir/f`, matching the official `rar a`) — and
/// leading `.`/`./` components are removed (like `rar`: `.\sel\root.txt`
/// stores `sel/root.txt`). Interior components are preserved verbatim.
pub fn arg_to_name(arg: &str) -> String {
    let normalized = arg.replace('\\', "/");
    // The official tool drops the drive from an absolute Windows path in its
    // default mode (the same form `-ep2` produces explicitly). Keeping `C:`
    // made the default store the un-extractable `C:/...` name.
    #[cfg(windows)]
    let normalized = {
        let bytes = normalized.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            normalized[2..].to_owned()
        } else {
            normalized
        }
    };
    let mut rest = normalized.as_str();
    loop {
        rest = rest.trim_start_matches('/');
        match rest.strip_prefix("./") {
            Some(tail) => rest = tail,
            None => {
                if rest == "." {
                    rest = "";
                }
                break;
            }
        }
    }
    rest.trim_end_matches('/').to_string()
}

/// Full-path stored name for `-ep2` / `-ep3`: the absolute path with the
/// drive letter dropped (`-ep2`) or with `:` replaced by `_` (`-ep3`,
/// WinRAR's convention, e.g. `C:\dir\f` → `C_/dir/f`).
fn full_path_name(arg: &str, keep_drive: bool) -> String {
    let abs = std::path::absolute(arg)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| arg.replace('\\', "/"));
    #[cfg(windows)]
    {
        let bytes = abs.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            if keep_drive {
                return format!("{}_{}", &abs[..1], &abs[2..]);
            }
            return abs[2..].trim_start_matches('/').to_string();
        }
        if keep_drive {
            return abs;
        }
        abs.trim_start_matches('/').to_string()
    }
    #[cfg(not(windows))]
    {
        if keep_drive {
            abs
        } else {
            abs.trim_start_matches('/').to_string()
        }
    }
}

fn has_wildcards(arg: &str) -> bool {
    arg.contains('*') || arg.contains('?')
}

/// Collect the members for the given arguments under `policy`, expanding
/// wildcards and walking directories (like the official `rar a`).
pub fn collect(
    policy: &NamePolicy,
    args: &[String],
    level: u8,
    store_links: bool,
    skip_links: bool,
    base: Option<&Path>,
) -> Result<Vec<Collected>, String> {
    let mut pending: Vec<Collected> = Vec::new();
    // Deduplicate by *source path*, never by stored name: the official tool
    // stores duplicate archive names (`-ep1 a/f.txt b/f.txt` keeps two
    // `f.txt` members), so a name-keyed set would silently drop data.
    let mut added: HashSet<PathBuf> = HashSet::new();
    for arg in args {
        add_with_policy(
            &mut pending,
            arg,
            level,
            policy,
            store_links,
            skip_links,
            &mut added,
            base,
        )
        .map_err(|e| format!("add {arg}: {e}"))?;
    }
    Ok(pending)
}

/// Whether `path` is a symbolic link or a Windows reparse point (junction),
/// i.e. a link the `-ol` / `-ol-` switches can store or skip instead of
/// following.
///
/// Windows marks both a symlink and a junction with the reparse-point
/// attribute, so there the attribute decides; elsewhere only symlinks exist.
#[cfg(windows)]
pub(crate) fn is_link_like(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
pub(crate) fn is_link_like(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

/// Whether an archive member passes the extraction `-n` / `-x` masks.
///
/// WinRAR applies both to the member path as stored: a member is kept when it
/// matches an include mask (or none were given) and matches no exclude mask.
/// These switches were previously only consulted when collecting *input* files,
/// so `x -x<mask>` extracted everything (verified against 7.23).
pub fn member_matches(name: &str, include: &[String], exclude: &[String]) -> bool {
    let rel = arg_to_name(name);
    let included = include.is_empty() || include.iter().any(|mask| mask_match(mask, &rel));
    let excluded = exclude.iter().any(|mask| mask_match(mask, &rel));
    included && !excluded
}

/// Add a file or directory tree honoring the name/filter policy.
#[allow(clippy::too_many_arguments)]
fn add_with_policy(
    pending: &mut Vec<Collected>,
    arg: &str,
    level: u8,
    policy: &NamePolicy,
    store_links: bool,
    skip_links: bool,
    added: &mut HashSet<PathBuf>,
    base: Option<&Path>,
) -> Result<(), String> {
    if has_wildcards(arg) {
        return add_wildcard_arg(
            pending,
            arg,
            level,
            policy,
            store_links,
            skip_links,
            added,
            base,
        );
    }
    // Resolve filesystem access against `base` (tests pass a temp dir) while
    // the *stored name* keeps coming from `arg`; production passes `None`,
    // i.e. the process CWD, matching the official relative-argument rules.
    let path = match base {
        Some(base) => base.join(arg),
        None => PathBuf::from(arg),
    };
    if !path.exists() {
        return Err(format!("path not found: {arg}"));
    }
    // With `-ol` / `-ol-` a directory symlink is a leaf: the link collector
    // stores it as a redirect or drops it, instead of walking the target.
    let links_active = store_links || skip_links;
    if path.is_file() || (links_active && is_link_like(&path)) {
        // Relative path names, matching the official `rar a`; `-ep1`
        // strips the parent directories, `-ep2`/`-ep3` store full paths
        // (like the official tool).
        let rel = if policy.full_paths || policy.full_paths_drive {
            full_path_name(arg, policy.full_paths_drive)
        } else {
            arg_to_name(arg)
        };
        let name = if policy.basename_only || policy.strip_base {
            let basename = rel.rsplit('/').next().unwrap_or(&rel).to_string();
            match &policy.path_prefix {
                Some(prefix) => format!("{prefix}/{basename}"),
                None => basename,
            }
        } else {
            policy.stored_name(&rel)
        };
        if policy.file_kept(&rel) && added.insert(path.to_path_buf()) {
            pending.push(Collected {
                path: path.to_path_buf(),
                name,
                is_dir: false,
                level,
            });
        }
        return Ok(());
    }
    // `-ep1` is ignored for plain directory arguments (the official tool
    // applies it to wildcard paths only).
    let plain = NamePolicy {
        path_prefix: policy.path_prefix.clone(),
        exclude_prefix: policy.exclude_prefix.clone(),
        basename_only: policy.basename_only,
        strip_base: false,
        full_paths: policy.full_paths,
        full_paths_drive: policy.full_paths_drive,
        no_recurse: policy.no_recurse,
        wildcard_top_only: policy.wildcard_top_only,
        case: policy.case,
        include_masks: policy.include_masks.clone(),
        exclude_masks: policy.exclude_masks.clone(),
    };
    let rel = if plain.full_paths || plain.full_paths_drive {
        full_path_name(arg, plain.full_paths_drive)
    } else {
        arg_to_name(arg)
    };
    if plain.dir_subtree_skipped(&rel) {
        return Ok(());
    }
    // A `.`/`./` argument names the current directory itself, which has no
    // stored name: skip its directory entry, only its children are stored.
    if !rel.is_empty() && plain.dir_entry_kept(&rel) && added.insert(path.to_path_buf()) {
        pending.push(Collected {
            path: path.to_path_buf(),
            name: plain.stored_name(&rel),
            is_dir: true,
            level,
        });
    }
    if plain.no_recurse {
        return Ok(());
    }
    walk_directory(
        pending,
        &path,
        &rel,
        level,
        &plain,
        store_links,
        skip_links,
        added,
    )
}

/// Expand a wildcard argument (`sub/*.txt`, like the official `rar`, which
/// performs its own pattern expansion). `-ep1` drops the pattern's base
/// directory from the stored names.
#[allow(clippy::too_many_arguments)]
fn add_wildcard_arg(
    pending: &mut Vec<Collected>,
    pattern: &str,
    level: u8,
    policy: &NamePolicy,
    store_links: bool,
    skip_links: bool,
    added: &mut HashSet<PathBuf>,
    base: Option<&Path>,
) -> Result<(), String> {
    let pattern = crate::selector::normalize_mask_separators(pattern);
    let pattern = pattern.as_ref();
    let wc = pattern.find(['*', '?']).unwrap();
    let prefix = &pattern[..wc];
    let base_dir = match prefix.rfind('/') {
        Some(i) => &prefix[..i],
        None => ".",
    };
    if base_dir.is_empty() {
        return Ok(());
    }
    let base_path = match base {
        Some(base) => base.join(base_dir),
        None => PathBuf::from(base_dir),
    };
    if !base_path.is_dir() {
        return Ok(());
    }
    let rel_base = arg_to_name(base_dir);
    let mut children: Vec<_> = std::fs::read_dir(&base_path)
        .map_err(|e| format!("read dir {}: {e}", base_path.display()))?
        .filter_map(|e| e.ok())
        .collect();
    children.sort_by_key(|e| e.file_name());
    for child in children {
        let rel = if rel_base.is_empty() {
            child.file_name().to_string_lossy().into_owned()
        } else {
            format!("{rel_base}/{}", child.file_name().to_string_lossy())
        };
        if !mask_match(pattern, &rel) {
            continue;
        }
        let link_leaf = (store_links || skip_links) && is_link_like(&child.path());
        if child.path().is_dir() && !link_leaf {
            if policy.dir_subtree_skipped(&rel) {
                continue;
            }
            if policy.dir_entry_kept(&rel) && added.insert(child.path()) {
                pending.push(Collected {
                    path: child.path(),
                    name: policy.stored_name(&rel),
                    is_dir: true,
                    level,
                });
            }
            // -r0: wildcard expansion does not descend into directories.
            if !policy.no_recurse && !policy.wildcard_top_only {
                walk_directory(
                    pending,
                    &child.path(),
                    &rel,
                    level,
                    policy,
                    store_links,
                    skip_links,
                    added,
                )?;
            }
        } else if policy.file_kept(&rel) && added.insert(child.path()) {
            pending.push(Collected {
                path: child.path(),
                name: policy.stored_name(&rel),
                is_dir: false,
                level,
            });
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn walk_directory(
    pending: &mut Vec<Collected>,
    dir: &Path,
    rel_dir: &str,
    level: u8,
    policy: &NamePolicy,
    store_links: bool,
    skip_links: bool,
    added: &mut HashSet<PathBuf>,
) -> Result<(), String> {
    let mut children: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| format!("read dir {}: {e}", dir.display()))?
        .filter_map(|e| e.ok())
        .collect();
    children.sort_by_key(|e| e.file_name());
    for child in children {
        let file_name = child.file_name().to_string_lossy().into_owned();
        let rel = if rel_dir.is_empty() {
            file_name
        } else {
            format!("{rel_dir}/{file_name}")
        };
        let link_leaf = (store_links || skip_links) && is_link_like(&child.path());
        if child.path().is_dir() && !link_leaf {
            if policy.dir_subtree_skipped(&rel) {
                continue;
            }
            if policy.dir_entry_kept(&rel) && added.insert(child.path()) {
                pending.push(Collected {
                    path: child.path(),
                    name: policy.stored_name(&rel),
                    is_dir: true,
                    level,
                });
            }
            if !policy.no_recurse {
                walk_directory(
                    pending,
                    &child.path(),
                    &rel,
                    level,
                    policy,
                    store_links,
                    skip_links,
                    added,
                )?;
            }
        } else if policy.file_kept(&rel) && added.insert(child.path()) {
            pending.push(Collected {
                path: child.path(),
                name: policy.stored_name(&rel),
                is_dir: false,
                level,
            });
        }
    }
    Ok(())
}

/// Wildcard mask match: the canonical implementation lives in
/// [`crate::selector`] because both binaries include that module.
pub use crate::selector::mask_match;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_match_star_question_literal() {
        assert!(mask_match("*.txt", "a/b.txt"));
        assert!(mask_match("sub/*", "sub/f3.txt"));
        assert!(!mask_match("*.txt", "a.bin"));
        assert!(mask_match("a?c", "abc"));
        assert!(!mask_match("a?c", "abdc"));
        assert!(mask_match("*", "anything/at/all"));
    }

    #[cfg(windows)]
    #[test]
    fn mask_match_folds_case_on_windows() {
        assert!(mask_match("*.TXT", "lower.txt"));
        assert!(mask_match("LOWER.*", "lower.txt"));
    }

    #[test]
    fn arg_to_name_strips_leading_dot_components() {
        assert_eq!(arg_to_name(".\\sel\\root.txt"), "sel/root.txt");
        assert_eq!(arg_to_name("./sel/root.txt"), "sel/root.txt");
        assert_eq!(arg_to_name(".//sel//root.txt"), "sel//root.txt");
        assert_eq!(arg_to_name("."), "");
        assert_eq!(arg_to_name("./"), "");
        assert_eq!(arg_to_name(".hidden/f.txt"), ".hidden/f.txt");
        assert_eq!(arg_to_name("a/./b.txt"), "a/./b.txt");
        assert_eq!(arg_to_name("/abs/x.txt"), "abs/x.txt");
        assert_eq!(arg_to_name("sub/"), "sub");
    }

    #[cfg(windows)]
    #[test]
    fn arg_to_name_drops_a_windows_drive() {
        assert_eq!(arg_to_name("C:\\Users\\x\\f.txt"), "Users/x/f.txt");
        assert_eq!(arg_to_name("C:/Users/x"), "Users/x");
        assert_eq!(arg_to_name("D:\\dir\\"), "dir");
    }

    #[test]
    fn collect_dedups_by_source_not_by_stored_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a")).unwrap();
        std::fs::create_dir_all(dir.path().join("b")).unwrap();
        let first = dir.path().join("a/f.txt");
        let second = dir.path().join("b/f.txt");
        std::fs::write(&first, b"1").unwrap();
        std::fs::write(&second, b"2").unwrap();
        let policy = NamePolicy {
            basename_only: true,
            ..Default::default()
        };
        let args = vec![
            first.to_string_lossy().into_owned(),
            second.to_string_lossy().into_owned(),
        ];
        let collected = collect(&policy, &args, 3, false, false, None).unwrap();
        assert_eq!(collected.len(), 2, "colliding stored names must both stay");
        assert!(collected.iter().all(|c| c.name == "f.txt"));

        let twice = vec![args[0].clone(), args[0].clone()];
        let collected = collect(&policy, &twice, 3, false, false, None).unwrap();
        assert_eq!(collected.len(), 1, "one source added twice stays single");
    }

    #[test]
    fn collect_applies_exclude_and_basename_policy() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("f1.txt"), b"1").unwrap();
        std::fs::write(dir.path().join("f2.tmp"), b"2").unwrap();
        std::fs::write(dir.path().join("sub").join("f3.txt"), b"3").unwrap();

        // Relative arguments are resolved against the explicit `base`, so
        // the test never mutates the process CWD (a process-global that
        // would race the other parallel unit tests).
        let args: Vec<String> = vec!["sub".into()];
        let policy = NamePolicy {
            exclude_masks: vec!["*.tmp".into()],
            ..Default::default()
        };
        let collected = collect(&policy, &args, 3, false, false, Some(dir.path())).unwrap();
        let names: Vec<String> = collected.iter().map(|c| c.name.clone()).collect();
        assert_eq!(names, ["sub", "sub/f3.txt"], "exclude mask must apply");

        let args: Vec<String> = vec!["sub/f3.txt".into()];
        let policy = NamePolicy {
            basename_only: true,
            ..Default::default()
        };
        let flat = collect(&policy, &args, 3, false, false, Some(dir.path())).unwrap();
        assert_eq!(flat.len(), 1);
        assert_eq!(flat[0].name, "f3.txt", "-ep must store the basename");
    }
}
