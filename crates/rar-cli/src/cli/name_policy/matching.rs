//! Match archive selection masks and wildcard segments during input traversal.

use super::{NamePolicy, arg_to_name};

/// Wildcard mask match: the canonical implementation lives in
/// [`crate::cli::selector`] because both binaries include that module.
pub use crate::cli::selector::mask_match;

/// Whether an archive member passes the extraction `-n` / `-x` masks.
///
/// WinRAR applies both to the member path as stored: a member is kept when it
/// matches an include mask (or none were given) and matches no exclude mask.
/// These switches were previously only consulted when collecting *input* files,
/// so `x -x<mask>` extracted everything (verified against 7.30).
pub fn member_matches(name: &str, include: &[String], exclude: &[String]) -> bool {
    let rel = arg_to_name(name);
    let included = include.is_empty() || include.iter().any(|mask| mask_match(mask, &rel));
    let excluded = exclude.iter().any(|mask| mask_match(mask, &rel));
    included && !excluded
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
    pub(super) fn file_kept(&self, rel: &str) -> bool {
        let included = self.include_masks.is_empty()
            || self
                .include_masks
                .iter()
                .any(|m| crate::cli::selector::name_matches(rel, m));
        let excluded = self
            .exclude_masks
            .iter()
            .any(|m| crate::cli::selector::name_matches(rel, m));
        included && !excluded
    }

    /// Whether a directory entry should be written. Directories take part in
    /// the masks exactly like files -- official `a -n*` stores `t` and `t/sub`
    /// while `a -n*.txt` stores neither, because `*.txt` matches no directory
    /// basename. `-ep` still drops them.
    pub(super) fn dir_entry_kept(&self, rel: &str) -> bool {
        !self.basename_only && self.file_kept(rel)
    }

    /// Whether the whole directory subtree should be skipped.
    pub(super) fn dir_subtree_skipped(&self, rel: &str) -> bool {
        self.exclude_masks
            .iter()
            .any(|m| crate::cli::selector::name_matches(rel, m))
    }
}

/// One mask segment: a literal path component or a wildcard pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Seg {
    Lit(String),
    Wild(String),
}

impl Seg {
    pub(super) fn is_wild(&self) -> bool {
        matches!(self, Seg::Wild(_))
    }

    /// Whether this wildcard segment is exactly `*`.
    pub(super) fn is_star(&self) -> bool {
        matches!(self, Seg::Wild(p) if p == "*")
    }

    pub(super) fn pattern(&self) -> &str {
        match self {
            Seg::Lit(lit) => lit,
            Seg::Wild(pat) => pat,
        }
    }
}

pub(super) fn has_wildcards(arg: &str) -> bool {
    arg.contains('*') || arg.contains('?')
}

/// Split a mask argument into segments. A trailing separator behaves like an
/// extra `*` segment (`d1/` ≡ `d1/*`, `d1/*/` ≡ `d1/*/*`, measured against
/// 7.30); empty middle segments are dropped here (the no-wildcard path keeps
/// them verbatim via [`arg_to_name`], matching official stored names).
pub(super) fn parse_segments(arg: &str) -> Vec<Seg> {
    let normalized = if cfg!(windows) {
        std::borrow::Cow::Owned(arg.replace('\\', "/"))
    } else {
        std::borrow::Cow::Borrowed(arg)
    };
    let mut parts: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    if normalized.ends_with('/') {
        parts.push("*");
    }
    parts
        .into_iter()
        .map(|part| {
            if has_wildcards(part) {
                Seg::Wild(part.to_string())
            } else {
                Seg::Lit(part.to_string())
            }
        })
        .collect()
}

/// Per-component wildcard match: `*` matches any run of characters inside one
/// component, `?` exactly one; ASCII case is folded on Windows like
/// [`crate::cli::selector::mask_match`].
pub(super) fn component_match(pattern: &str, name: &str) -> bool {
    // WinRAR/DOS wildcard rule: a trailing `.*` extension pattern also
    // matches extensionless names (`*.*` matches `noext`, `f.*` matches `f`).
    if let Some(base) = pattern.strip_suffix(".*")
        && component_match_inner(base, name)
    {
        return true;
    }
    component_match_inner(pattern, name)
}

fn component_match_inner(pattern: &str, name: &str) -> bool {
    fn eq(a: char, b: char) -> bool {
        if cfg!(windows) {
            a.eq_ignore_ascii_case(&b)
        } else {
            a == b
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let nlen = n.len();
    let mut prev = vec![false; nlen + 1];
    prev[0] = true;
    for &pc in &p {
        let mut cur = vec![false; nlen + 1];
        for j in 0..=nlen {
            cur[j] = match pc {
                '*' => prev[j] || (j > 0 && cur[j - 1]),
                '?' => j > 0 && prev[j - 1],
                lit => j > 0 && prev[j - 1] && eq(lit, n[j - 1]),
            };
        }
        prev = cur;
    }
    prev[nlen]
}

/// Match a single-segment pattern against a whole relative path, allowing `*`
/// to cross separators. Used by the `-r` deep pass (`d*` matching `d2\f3.txt`
/// when the previous segment was a wildcard — measured against 7.30).
pub(super) fn cross_match(pattern: &str, rel: &str) -> bool {
    fn eq(a: char, b: char) -> bool {
        if cfg!(windows) {
            a.eq_ignore_ascii_case(&b)
        } else {
            a == b
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = rel.chars().collect();
    let nlen = n.len();
    let mut prev = vec![false; nlen + 1];
    prev[0] = true;
    for &pc in &p {
        let mut cur = vec![false; nlen + 1];
        for j in 0..=nlen {
            let nc = j.checked_sub(1).and_then(|k| n.get(k)).copied();
            cur[j] = match pc {
                '*' => prev[j] || (j > 0 && cur[j - 1]),
                '?' => j > 0 && prev[j - 1] && nc != Some('/'),
                '/' => j > 0 && prev[j - 1] && nc == Some('/'),
                lit => j > 0 && prev[j - 1] && nc.is_some_and(|c| eq(lit, c)),
            };
        }
        prev = cur;
    }
    prev[nlen]
}
