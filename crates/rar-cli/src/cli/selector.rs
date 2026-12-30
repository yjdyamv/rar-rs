//! Shared archive-member selection for the `rar` and `unrar` binaries.

/// Normalize path separators in a user-supplied wildcard mask: WinRAR
/// accepts both `\` and `/` in masks, while stored names always use `/`.
/// On Unix `\` is a literal filename character, so the mask is returned
/// unchanged there.
pub fn normalize_mask_separators(mask: &str) -> std::borrow::Cow<'_, str> {
    if cfg!(windows) && mask.contains('\\') {
        std::borrow::Cow::Owned(mask.replace('\\', "/"))
    } else {
        std::borrow::Cow::Borrowed(mask)
    }
}

/// Wildcard mask match: `*` matches any sequence, `?` matches a single
/// character, everything else is literal. WinRAR folds ASCII case in masks,
/// so matching is case-insensitive on Windows; on Unix the stored names are
/// case-sensitive and matching stays exact.
///
/// A `*` that sits at the start of a mask segment also crosses separators
/// (`src\*b.txt` selects `src/d/sub/b.txt`), while a `*` that follows a
/// literal stays inside its segment (`src\d\s*` selects only `src/d/sub`).
/// That asymmetry was measured against 6.23 `UnRAR lb`.
pub fn mask_match(mask: &str, name: &str) -> bool {
    let mask = normalize_mask_separators(mask);
    let mask = mask.as_ref();
    // WinRAR/DOS wildcard rule: a trailing `.*` extension pattern also
    // matches a name with no extension (`*.*` matches `noext`, `f.*` matches
    // `f`, `dir/*.*` matches `dir/a`).
    if let Some(base) = mask.strip_suffix(".*")
        && mask_match_inner(base, name)
    {
        return true;
    }
    mask_match_inner(mask, name)
}

fn mask_match_inner(mask: &str, name: &str) -> bool {
    fn char_eq(mask: char, name: char) -> bool {
        if cfg!(windows) {
            mask.eq_ignore_ascii_case(&name)
        } else {
            mask == name
        }
    }
    let m: Vec<char> = mask.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let mut prev = vec![false; n.len() + 1];
    prev[0] = true;
    for (i, mc) in m.iter().enumerate() {
        let mut cur = vec![false; n.len() + 1];
        let crosses = i == 0 || m[i - 1] == '/';
        if *mc == '*' {
            cur[0] = prev[0];
        }
        for (j, nc) in n.iter().enumerate() {
            let take = match mc {
                '*' => {
                    if crosses {
                        prev[j + 1] || cur[j]
                    } else {
                        prev[j + 1] || (cur[j] && *nc != '/')
                    }
                }
                '?' => prev[j] && *nc != '/',
                c => char_eq(*c, *nc) && prev[j],
            };
            cur[j + 1] = take;
        }
        prev = cur;
    }
    prev[n.len()]
}

/// Match an archive member by its stored path, `*`/`?` mask or directory
/// name.
///
/// A non-mask selector must match the complete stored path or name the
/// member's directory (selecting the whole `dir/...` subtree), like the
/// official extractor: `rar x arc.rar file.txt` does not match a member
/// stored as `dir/file.txt` (official tools report "No files to extract").
///
/// Masks follow WinRAR's two-way rule, measured against 6.23 `UnRAR lb` on a
/// tree stored as `src/d/a.txt`, `src/d/sub/b.txt`, `src/d/sub`, `src/e/c.txt`,
/// `src/root.txt`, `src/d`, `src/e`, `src`:
///
/// * a mask **with** a separator is matched against the whole stored path,
///   and its `*` crosses separators — `src\*` selects `src/d/a.txt`,
///   `src/d/sub/b.txt` and `src/d/sub`, while `src/d/s*` selects only the
///   `src/d/sub` entries;
/// * a mask **without** a separator is matched against the basename only —
///   `d*` selects the member `src/d`, not `src/d/a.txt`, and `sr*` selects
///   `src` alone.
///
/// A mask never expands to a subtree: there is no `src/d/**`. ASCII case is
/// folded on Windows.
pub fn name_matches(member: &str, requested: &str) -> bool {
    let member = member.replace('\\', "/");
    let requested = requested.replace('\\', "/");
    let requested = requested.trim_end_matches('/');
    if requested.is_empty() {
        return false;
    }
    if requested.contains(['*', '?']) {
        return if requested.contains('/') {
            mask_match(requested, &member)
        } else {
            member
                .rsplit('/')
                .next()
                .is_some_and(|name| mask_match(requested, name))
        };
    }
    eq_name(&member, requested) || under_dir(&member, requested)
}

/// Whether two name components are equal under the platform's case rules
/// (Windows folds ASCII case, matching WinRAR; Unix stays exact).
fn eq_name(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// Whether `member` lives under the directory `requested` (separator-aware,
/// so `sub` never matches `submarine/...`).
fn under_dir(member: &str, requested: &str) -> bool {
    let requested = requested.trim_end_matches('/');
    let bytes = requested.as_bytes();
    member
        .as_bytes()
        .get(..bytes.len() + 1)
        .is_some_and(|prefix| {
            prefix[bytes.len()] == b'/' && {
                if cfg!(windows) {
                    prefix[..bytes.len()].eq_ignore_ascii_case(bytes)
                } else {
                    prefix[..bytes.len()] == *bytes
                }
            }
        })
}

/// Select member identities in archive order. An empty selector list selects
/// all members. Distinct identities are preserved when names are duplicated.
pub fn select_entries<'a, T>(
    members: impl IntoIterator<Item = (T, &'a str)>,
    requested: &[String],
) -> Vec<T> {
    members
        .into_iter()
        .filter(|(_, member)| {
            requested.is_empty()
                || requested
                    .iter()
                    .any(|selector| name_matches(member, selector))
        })
        .map(|(id, _)| id)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{mask_match, name_matches, select_entries};

    #[test]
    fn does_not_match_member_as_selector_suffix() {
        assert!(!name_matches("a", "data"));
        assert!(!name_matches("data", "a"));
    }

    #[test]
    fn non_mask_selector_does_not_match_a_nested_basename() {
        assert!(name_matches("file.txt", "file.txt"));
        assert!(!name_matches("dir/sub/file.txt", "file.txt"));
        assert!(!name_matches("dir/sub/file.txt", "sub/file.txt"));
    }

    #[test]
    fn path_selector_requires_the_full_stored_path() {
        assert!(name_matches("dir/sub/file.txt", "dir/sub/file.txt"));
        assert!(!name_matches("top/dir/sub/file.txt", "dir/sub/file.txt"));
        assert!(!name_matches("dir/sub/file.txt", "sub/file.txt"));
    }

    #[test]
    fn normalizes_backslashes_before_matching() {
        assert!(name_matches("dir\\sub\\file.txt", "dir/sub/file.txt"));
        assert!(name_matches("dir/sub/file.txt", "dir\\sub\\file.txt"));
        assert!(name_matches("dir\\sub\\file.txt", "dir\\sub\\file.txt"));
        assert!(!name_matches("dir\\sub\\file.txt", "file.txt"));
    }

    #[test]
    fn directory_selectors_match_the_subtree() {
        assert!(name_matches("sub", "sub"));
        assert!(name_matches("sub/f3.txt", "sub"));
        assert!(name_matches("sub/deep/f4.bin", "sub"));
        assert!(name_matches("sub/f3.txt", "sub/"));
        assert!(!name_matches("submarine/f.txt", "sub"));
        assert!(!name_matches("top/sub/f.txt", "sub"));
        // A directory name is a path prefix, so it has to name the path: a
        // bare `b` only selects a top-level `b`, as with WinRAR.
        assert!(!name_matches("a/b", "b"));
        assert!(name_matches("a/b/c", "a/b"));
    }

    #[test]
    fn wildcard_selectors_match_like_masks() {
        assert!(name_matches("a.txt", "*.txt"));
        assert!(name_matches("sub/f3.txt", "*.txt"));
        assert!(name_matches("sub/f3.txt", "sub/*.txt"));
        assert!(!name_matches("other/sub/f3.txt", "sub/*.txt"));
        assert!(!name_matches("a.bin", "*.txt"));
        assert!(name_matches("big.txt", "big?txt"));
        assert!(name_matches("noext", "*.*"));
        assert!(name_matches("f", "f.*"));
        assert!(name_matches("dir/a", "dir/*.*"));
    }

    /// WinRAR matches a mask on one side only: a mask with a separator is
    /// tested against the whole stored path, a mask without one against the
    /// basename. `*` still crosses separators, and a mask never selects a
    /// subtree.
    #[test]
    fn masks_match_the_stored_path_or_the_basename_but_never_a_subtree() {
        // Separator masks: whole path only.
        assert!(name_matches("src/d/sub/b.txt", "*\\b.txt"));
        assert!(name_matches("src/d/sub/b.txt", "src/*/b.txt"));
        assert!(!name_matches("src/d/a.txt", "src/d/sub"));
        assert!(name_matches("src/d/sub/b.txt", "src/d/*"));
        assert!(name_matches("src/d/a.txt", "src/d/*"));
        // Bare masks: basename only, so they never reach into a directory.
        assert!(name_matches("src/d", "d*"));
        assert!(!name_matches("src/d/a.txt", "d*"));
        assert!(name_matches("src/d/sub", "*sub*"));
        assert!(!name_matches("src/d/sub/b.txt", "*sub*"));
        assert!(name_matches("src", "sr*"));
        assert!(!name_matches("src/root.txt", "sr*"));
        // A `*` behind a literal stays inside its segment; one at a segment
        // start reaches across separators.
        assert!(!name_matches("src/d/sub/b.txt", "src/d/s*"));
        assert!(name_matches("src/d/sub", "src/d/s*"));
        assert!(name_matches("src/d/sub/b.txt", "src/*b.txt"));
        assert!(name_matches("src/d/sub/b.txt", "*sub/b.txt"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_mask_accepts_backslash_separators() {
        assert!(mask_match("sub\\*.txt", "sub/f3.txt"));
        assert!(!mask_match("sub\\*.txt", "other/f3.txt"));
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_mask_keeps_backslashes_literal() {
        assert!(mask_match("sub\\*.txt", "sub\\f3.txt"));
        assert!(!mask_match("sub\\*.txt", "sub/f3.txt"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_folds_selector_case() {
        assert!(name_matches("Dir/File.TXT", "dir"));
        assert!(name_matches("Dir/File.TXT", "dir/FILE.txt"));
        assert!(!name_matches("Dir/File.TXT", "FILE.txt"));
        assert!(name_matches("Dir/File.TXT", "*.txt"));
    }

    #[test]
    fn empty_selector_list_selects_every_member_in_order() {
        let members = [(1, "a"), (2, "dir/b")];
        assert_eq!(select_entries(members, &[]), [1, 2]);
    }

    #[test]
    fn duplicate_names_keep_their_distinct_identities() {
        let members = [(1, "same.bin"), (2, "same.bin"), (3, "other.bin")];
        assert_eq!(select_entries(members, &["same.bin".to_string()]), [1, 2]);
    }

    #[test]
    fn directory_selector_selects_its_files() {
        let members = [(1, "sub"), (2, "sub/f.txt"), (3, "other.txt")];
        assert_eq!(select_entries(members, &["sub".to_string()]), [1, 2]);
    }
}
