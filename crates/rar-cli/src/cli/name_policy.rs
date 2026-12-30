//! Name and filter policy for adding files — the `-ep` / `-ep1` / `-ap` /
//! `-x` / `-n` / `-cl` / `-cu` / `-r-` semantics of the `rar a` command.
//!
//! The CLI collects its arguments through [`collect`] and hands the result
//! to [`rar_rs::ArchiveWriter::add_batch`]; this module lives with the CLI
//! because the CLI is its only consumer.
//!
//! The wildcard expansion reproduces official 7.23 `Rar.exe a` argument
//! semantics, measured mask by mask (see the `wildcard_expansion` tests):
//! masks walk the tree segment by segment, a trailing `/` behaves like an
//! extra `*` segment, a wildcard segment may also match deeper levels
//! (walk-crossing) and, under `-r`/`-r0`, the last segment is re-applied
//! recursively. Directory entries are emitted only through the narrow gates
//! measured against the official tool.
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Case conversion applied to stored names (`-cl` / `-cu`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaseKind {
    Lower,
    Upper,
}

/// Name and filter policy for the `a` command (`-ep`, `-ep1`, `-ap`,
/// `-ep4`, `-x`, `-n`, `-cl`, `-cu`, `-r`, `-r0`, `-r-`).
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
    /// Recurse into every matched directory (`-r`; `-r0` behaves the same
    /// for the `a` command). Without it a wildcard mask only walks the
    /// levels its own segments describe; a plain directory argument still
    /// adds its whole tree (official defaults).
    pub recurse: bool,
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
    /// basename. `-ep`/`-ep1` still drop them.
    fn dir_entry_kept(&self, rel: &str) -> bool {
        !self.basename_only && self.file_kept(rel)
    }

    /// Whether the whole directory subtree should be skipped.
    fn dir_subtree_skipped(&self, rel: &str) -> bool {
        self.exclude_masks
            .iter()
            .any(|m| crate::cli::selector::name_matches(rel, m))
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
            Some(prefix) => match normalize_path_prefix(prefix) {
                Some(prefix) => format!("{prefix}\\{name}"),
                None => name,
            },
            None => name,
        }
    }

    fn recursion_mode(&self) -> Mode {
        if self.no_recurse {
            Mode::NoRecurse
        } else if self.recurse {
            Mode::Recursive
        } else {
            Mode::Default
        }
    }
}

/// Normalize `-ap` the way official stores it: separators collapsed to `\`,
/// leading/trailing and repeated separators dropped, `.` components dropped,
/// and on Windows `:` replaced by `_` (the archive would otherwise carry a
/// member name like `C:\win\a.txt` that only this platform can address).
/// `..` is deliberately kept — official stores `-ap..\esc\\` as
/// `..\esc\a.txt`, and the extractor clamps it away.
fn normalize_path_prefix(prefix: &str) -> Option<String> {
    let mut out: Vec<String> = Vec::new();
    for component in prefix.replace('\\', "/").split('/') {
        if component.is_empty() || component == "." {
            continue;
        }
        #[cfg(windows)]
        out.push(component.replace(':', "_"));
        #[cfg(not(windows))]
        out.push(component.to_string());
    }
    (!out.is_empty()).then(|| out.join("\\"))
}

/// One collected add target, ready to convert into a [`rar_rs::WriteEntry`].
#[derive(Debug, Clone)]
pub struct Collected {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub level: u8,
}

/// Everything [`collect`] produced: the members plus the plain-path
/// arguments that named nothing on disk. Official `Rar.exe` prints `Cannot
/// open <name>` for the latter (also into `-ilog`), creates the archive
/// anyway and still exits 10 even when other arguments added files.
#[derive(Debug, Default)]
pub struct Collection {
    pub members: Vec<Collected>,
    pub missing_args: Vec<String>,
}

/// One mask segment: a literal path component or a wildcard pattern.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Seg {
    Lit(String),
    Wild(String),
}

impl Seg {
    fn is_wild(&self) -> bool {
        matches!(self, Seg::Wild(_))
    }

    /// Whether this wildcard segment is exactly `*`.
    fn is_star(&self) -> bool {
        matches!(self, Seg::Wild(p) if p == "*")
    }

    fn pattern(&self) -> &str {
        match self {
            Seg::Lit(lit) => lit,
            Seg::Wild(pat) => pat,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// No `-r` switch: masks walk only the levels they describe.
    Default,
    /// `-r` / `-r0`: the last segment re-applies recursively.
    Recursive,
    /// `-r-`: no descent at all.
    NoRecurse,
}

/// Split a mask argument into segments. A trailing separator behaves like an
/// extra `*` segment (`d1/` ≡ `d1/*`, `d1/*/` ≡ `d1/*/*`, measured against
/// 7.23); empty middle segments are dropped here (the no-wildcard path keeps
/// them verbatim via [`arg_to_name`], matching official stored names).
fn parse_segments(arg: &str) -> Vec<Seg> {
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
            if part.contains('*') || part.contains('?') {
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
fn component_match(pattern: &str, name: &str) -> bool {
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
/// when the previous segment was a wildcard — measured against 7.23).
fn cross_match(pattern: &str, rel: &str) -> bool {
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
) -> Result<Collection, String> {
    let mut out = Collection::default();
    // Deduplicate by *source path*, never by stored name: the official tool
    // stores duplicate archive names (`-ep1 a/f.txt b/f.txt` keeps two
    // `f.txt` members), so a name-keyed set would silently drop data.
    let mut added: HashSet<PathBuf> = HashSet::new();
    let mut ctx = WalkCtx {
        out: &mut out,
        added: &mut added,
        policy,
        level,
        store_links,
        skip_links,
        mode: policy.recursion_mode(),
        ancestors: HashSet::new(),
    };
    for arg in args {
        add_argument(&mut ctx, arg, base).map_err(|e| format!("add {arg}: {e}"))?;
    }
    Ok(out)
}

struct WalkCtx<'a> {
    out: &'a mut Collection,
    added: &'a mut HashSet<PathBuf>,
    policy: &'a NamePolicy,
    level: u8,
    store_links: bool,
    skip_links: bool,
    mode: Mode,
    /// Canonical identities of directories on the active descent path, so a
    /// symlink/junction back to an ancestor is skipped instead of recursed
    /// forever (or escaping the requested tree).
    ancestors: HashSet<PathBuf>,
}

impl WalkCtx<'_> {
    fn links_active(&self) -> bool {
        self.store_links || self.skip_links
    }

    fn canonical_dir_id(path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }

    fn is_ancestor(&self, path: &Path) -> bool {
        self.ancestors.contains(&Self::canonical_dir_id(path))
    }

    /// Record `path` as an ancestor; returns the id when it was newly inserted
    /// (nested same-directory walks see `None` and must not remove it).
    fn push_ancestor(&mut self, path: &Path) -> Option<PathBuf> {
        let id = Self::canonical_dir_id(path);
        self.ancestors.insert(id.clone()).then_some(id)
    }

    fn pop_ancestor(&mut self, id: Option<PathBuf>) {
        if let Some(id) = id {
            self.ancestors.remove(&id);
        }
    }

    /// Add a directory's whole subtree (a plain directory argument or an
    /// officially-expanded directory): every entry and file, in sorted order.
    fn walk_directory(&mut self, dir: &Path, rel_dir: &str) -> Result<(), String> {
        let mounted = self.push_ancestor(dir);
        let result = self.walk_directory_inner(dir, rel_dir);
        self.pop_ancestor(mounted);
        result
    }

    fn walk_directory_inner(&mut self, dir: &Path, rel_dir: &str) -> Result<(), String> {
        let mut children: Vec<_> = std::fs::read_dir(dir)
            .map_err(|e| format!("read dir {}: {e}", dir.display()))?
            .filter_map(|e| e.ok())
            .collect();
        children.sort_by_key(|e| e.file_name());
        let level = self.level;
        let store_links = self.store_links;
        let skip_links = self.skip_links;
        let no_recurse = self.policy.no_recurse;
        for child in children {
            let file_name = child.file_name().to_string_lossy().into_owned();
            let rel = if rel_dir.is_empty() {
                file_name
            } else {
                format!("{rel_dir}/{file_name}")
            };
            let link_leaf = (store_links || skip_links) && is_link_like(&child.path());
            if child.path().is_dir() && !link_leaf {
                if self.is_ancestor(&child.path()) {
                    continue;
                }
                if self.policy.dir_subtree_skipped(&rel) {
                    continue;
                }
                if self.policy.dir_entry_kept(&rel) {
                    let member = Collected {
                        path: child.path(),
                        name: self.policy.stored_name(&rel),
                        is_dir: true,
                        level,
                    };
                    push_dedup(&mut self.out.members, self.added, member);
                }
                if !no_recurse {
                    self.walk_directory(&child.path(), &rel)?;
                }
            } else if self.policy.file_kept(&rel) {
                let member = Collected {
                    path: child.path(),
                    name: self.policy.stored_name(&rel),
                    is_dir: false,
                    level,
                };
                push_dedup(&mut self.out.members, self.added, member);
            }
        }
        Ok(())
    }

    fn push_collected(&mut self, member: Collected) {
        push_dedup(&mut self.out.members, self.added, member);
    }

    fn push_member(&mut self, path: &Path, rel: &str, is_dir: bool) -> bool {
        let kept = if is_dir {
            self.policy.dir_entry_kept(rel)
        } else {
            self.policy.file_kept(rel)
        };
        if !kept || is_dir && self.policy.basename_only {
            return false;
        }
        self.push_collected(Collected {
            path: path.to_path_buf(),
            name: self.policy.stored_name(rel),
            is_dir,
            level: self.level,
        });
        true
    }
}

/// Add a collected member unless its source path was already seen; a repeat
/// moves the earlier entry to the end, matching WinRAR's overwrite (`-o+`)
/// semantics for a file named both explicitly and through a directory.
fn push_dedup(pending: &mut Vec<Collected>, added: &mut HashSet<PathBuf>, member: Collected) {
    if !added.insert(member.path.clone()) {
        pending.retain(|existing| existing.path != member.path);
    }
    pending.push(member);
}

/// Add one command-line argument: a plain path or a wildcard mask.
fn add_argument(ctx: &mut WalkCtx<'_>, arg: &str, base: Option<&Path>) -> Result<(), String> {
    // A trailing separator is a wildcard path even without `*`/`?`:
    // official `a d1/` stores only `d1`'s own files (`d1/` ≡ `d1/*`).
    if has_wildcards(arg) || arg.chars().next_back().is_some_and(std::path::is_separator) {
        return add_wildcard_arg(ctx, arg, base);
    }
    // Resolve filesystem access against `base` (tests pass a temp dir) while
    // the *stored name* keeps coming from `arg`; production passes `None`,
    // i.e. the process CWD, matching the official relative-argument rules.
    let path = match base {
        Some(base) => base.join(arg),
        None => PathBuf::from(arg),
    };
    if !path.exists() {
        // Official prints `Cannot open <name>` on stderr (and into `-ilog`)
        // and exits 10 even when other arguments added files (measured
        // against 7.23).
        eprintln!("Cannot open {arg}");
        ctx.out.missing_args.push(arg.to_string());
        return Ok(());
    }
    // With `-ol` / `-ol-` a directory symlink is a leaf: the link collector
    // stores it as a redirect or drops it, instead of walking the target.
    let links_active = ctx.links_active();
    if path.is_file() || (links_active && is_link_like(&path)) {
        // Relative path names, matching the official `rar a`; `-ep1`
        // strips the parent directories, `-ep2`/`-ep3` store full paths
        // (like the official tool).
        let rel = if ctx.policy.full_paths || ctx.policy.full_paths_drive {
            full_path_name(arg, ctx.policy.full_paths_drive)
        } else {
            arg_to_name(arg)
        };
        let name = if ctx.policy.basename_only || ctx.policy.strip_base {
            let basename = rel.rsplit('/').next().unwrap_or(&rel).to_string();
            match &ctx.policy.path_prefix {
                Some(prefix) => format!("{prefix}/{basename}"),
                None => basename,
            }
        } else {
            ctx.policy.stored_name(&rel)
        };
        if ctx.policy.file_kept(&rel) {
            ctx.push_collected(Collected {
                path,
                name,
                is_dir: false,
                level: ctx.level,
            });
        }
        return Ok(());
    }
    // `-ep1` is ignored for plain directory arguments (the official tool
    // applies it to wildcard paths only).
    let rel = if ctx.policy.full_paths || ctx.policy.full_paths_drive {
        full_path_name(arg, ctx.policy.full_paths_drive)
    } else {
        arg_to_name(arg)
    };
    if ctx.policy.dir_subtree_skipped(&rel) {
        return Ok(());
    }
    // A `.`/`./` argument names the current directory itself, which has no
    // stored name: skip its directory entry, only its children are stored.
    if !rel.is_empty() && ctx.policy.dir_entry_kept(&rel) {
        let name = ctx.policy.stored_name(&rel);
        ctx.push_collected(Collected {
            path: path.clone(),
            name,
            is_dir: true,
            level: ctx.level,
        });
    }
    if ctx.policy.no_recurse {
        return Ok(());
    }
    ctx.walk_directory(&path, &rel)
}

/// Expand a wildcard argument against the filesystem the way official 7.23
/// does (measured mask by mask; see the `wildcard_expansion` tests).
fn add_wildcard_arg(
    ctx: &mut WalkCtx<'_>,
    pattern: &str,
    base: Option<&Path>,
) -> Result<(), String> {
    let segs = parse_segments(pattern);
    let wildcount = segs.iter().filter(|s| s.is_wild()).count();
    // The literal prefix before the first wildcard segment resolves as a
    // strict path (its components never emit directory entries — official
    // `a d1/d2/d3` stores only `d1\d2\d3` itself).
    let prefix_len = segs.iter().position(|s| s.is_wild()).unwrap_or(segs.len());
    let prefix_text = segs[..prefix_len]
        .iter()
        .map(|s| s.pattern())
        .collect::<Vec<_>>()
        .join("/");
    let start_dir = match base {
        Some(base) if !prefix_text.is_empty() => base.join(&prefix_text),
        Some(base) => base.to_path_buf(),
        None if prefix_text.is_empty() => PathBuf::from("."),
        None => PathBuf::from(&prefix_text),
    };
    if !start_dir.is_dir() {
        // Official reports plain exit 10 for `nosuch/*` (no warning).
        return Ok(());
    }
    let rel_base = if prefix_text.is_empty() {
        String::new()
    } else {
        arg_to_name(&prefix_text)
    };
    let mut walk = MaskWalk {
        ctx,
        segs: &segs,
        wildcount,
        prefix_len,
    };
    walk.walk(&start_dir, &rel_base, prefix_len, false, false)
}

struct MaskWalk<'a, 'b> {
    ctx: &'a mut WalkCtx<'b>,
    segs: &'a [Seg],
    wildcount: usize,
    /// Segments resolved as the literal path prefix; segment indexes in the
    /// walk are relative to them.
    prefix_len: usize,
}

impl MaskWalk<'_, '_> {
    /// Whether a directory matched by non-final wildcard segment `i` becomes
    /// a directory entry: the next segment must be exactly `*`, and either
    /// this segment is not a bare `*` or the next one is the last segment
    /// (`*/*` stores `d1` and `ee`; `*/*/*` stores `d1\d2` but not `d1`;
    /// `d*/d*/` stores `d1\d2` but not `d1`).
    fn wild_gate(&self, i: usize) -> bool {
        let Some(next) = self.segs.get(i + 1) else {
            return false;
        };
        next.is_star() && (!self.segs[i].is_star() || i + 1 == self.segs.len() - 1)
    }

    /// Whether wildcard segment `i` also matches deeper levels (walk
    /// crossing): the first mask segment, a segment starting with `*`, or one
    /// whose predecessor is a wildcard (`*/f*` reaches `d1\d2\d3\f4.txt`,
    /// `d*/z.log` reaches `d1\e1` through the crossing match `d*` ≈ `d1/e1`).
    fn crosses(&self, i: usize, prev_wild: bool) -> bool {
        let Seg::Wild(pat) = &self.segs[i] else {
            return false;
        };
        i + self.prefix_len == 0 || pat.starts_with('*') || prev_wild
    }

    /// Whether segment `i` may match zero components (an empty match): a
    /// wildcard whose previous mask segment is literal, with another segment
    /// after it (`d1/*/*/d3` reaches `d1\d2\d3`; under `-r` the last segment
    /// may also take the empty match, which is how `-r a/*/f*` reaches
    /// `a\f1.txt` and `-r d1/*/*` reaches `d1\f2.txt`).
    fn empty_match_allowed(&self, i: usize) -> bool {
        if !self.segs[i].is_wild() || i + 1 >= self.segs.len() {
            return false;
        }
        let prev_literal = if i == 0 {
            self.prefix_len > 0
        } else {
            !self.segs[i - 1].is_wild()
        };
        if !prev_literal {
            return false;
        }
        match self.ctx.mode {
            Mode::Recursive => true,
            // Without `-r` the empty match may not be the last step
            // (`d1/*/*` stores no `d1\f2.txt`).
            _ => i + 1 < self.segs.len() - 1,
        }
    }

    fn walk(
        &mut self,
        dir: &Path,
        rel: &str,
        i: usize,
        seen: bool,
        prev_wild: bool,
    ) -> Result<(), String> {
        let mounted = self.ctx.push_ancestor(dir);
        let result = self.walk_impl(dir, rel, i, seen, prev_wild);
        self.ctx.pop_ancestor(mounted);
        result
    }

    fn walk_impl(
        &mut self,
        dir: &Path,
        rel: &str,
        i: usize,
        seen: bool,
        prev_wild: bool,
    ) -> Result<(), String> {
        let Some(seg) = self.segs.get(i) else {
            return Ok(());
        };
        let last = i + 1 == self.segs.len();
        match seg {
            Seg::Lit(lit) => {
                let mut children: Vec<_> = std::fs::read_dir(dir)
                    .map_err(|e| format!("read dir {}: {e}", dir.display()))?
                    .filter_map(|e| e.ok())
                    .collect();
                children.sort_by_key(|e| e.file_name());
                for child in children {
                    let name = child.file_name().to_string_lossy().into_owned();
                    if name != *lit {
                        continue;
                    }
                    let rel_child = join_rel(rel, &name);
                    let link_leaf = self.ctx.links_active() && is_link_like(&child.path());
                    let is_dir = child.path().is_dir() && !link_leaf;
                    if self.ctx.policy.dir_subtree_skipped(&rel_child) {
                        continue;
                    }
                    if is_dir {
                        if self.ctx.is_ancestor(&child.path()) {
                            continue;
                        }
                        if last {
                            self.final_dir(seg, &child.path(), &rel_child, seen, prev_wild)?;
                        } else {
                            // Official stores intermediate literal directories
                            // only when the last segment is `*` (`*/d2/*`
                            // stores `d1\d2`; `*/e1/z.log` stores no `d1\e1`).
                            if seen && self.segs[self.segs.len() - 1].is_star() {
                                self.ctx.push_member(&child.path(), &rel_child, true);
                            }
                            if self.ctx.mode != Mode::NoRecurse {
                                self.walk(&child.path(), &rel_child, i + 1, seen, false)?;
                            }
                        }
                    } else if last {
                        self.ctx.push_member(&child.path(), &rel_child, false);
                    }
                }
            }
            Seg::Wild(pat) => {
                if last {
                    match self.ctx.mode {
                        // The `-r` deep pass covers direct children too.
                        Mode::Recursive => {
                            self.deep_pass(dir, rel, "", pat, seen, prev_wild)?;
                        }
                        _ => {
                            let mut children: Vec<_> = std::fs::read_dir(dir)
                                .map_err(|e| format!("read dir {}: {e}", dir.display()))?
                                .filter_map(|e| e.ok())
                                .collect();
                            children.sort_by_key(|e| e.file_name());
                            // Subdirectories to cross into when the previous
                            // segment was a wildcard: the final wildcard also
                            // applies to their contents (`*/d*` stores
                            // `d1\d2\d3` under `d1\d2`, `d?/f*` stores
                            // `d1\d2\f3.txt` even though `d2` matches neither
                            // pattern's own level).
                            let mut crossing: Vec<(std::path::PathBuf, String)> = Vec::new();
                            for child in children {
                                let name = child.file_name().to_string_lossy().into_owned();
                                let rel_child = join_rel(rel, &name);
                                let link_leaf =
                                    self.ctx.links_active() && is_link_like(&child.path());
                                let is_dir = child.path().is_dir() && !link_leaf;
                                if is_dir && self.ctx.is_ancestor(&child.path()) {
                                    continue;
                                }
                                if is_dir && !self.ctx.policy.dir_subtree_skipped(&rel_child) {
                                    crossing.push((child.path(), rel_child.clone()));
                                }
                                if !component_match(pat, &name) {
                                    continue;
                                }
                                if self.ctx.policy.dir_subtree_skipped(&rel_child) {
                                    continue;
                                }
                                if is_dir {
                                    self.final_dir(
                                        seg,
                                        &child.path(),
                                        &rel_child,
                                        seen,
                                        prev_wild,
                                    )?;
                                } else {
                                    self.ctx.push_member(&child.path(), &rel_child, false);
                                }
                            }
                            if self.ctx.mode == Mode::Default && prev_wild {
                                for (child_path, rel_child) in crossing {
                                    self.walk(&child_path, &rel_child, i, true, true)?;
                                }
                            }
                        }
                    }
                } else {
                    let mut children: Vec<_> = std::fs::read_dir(dir)
                        .map_err(|e| format!("read dir {}: {e}", dir.display()))?
                        .filter_map(|e| e.ok())
                        .collect();
                    children.sort_by_key(|e| e.file_name());
                    for child in children {
                        let name = child.file_name().to_string_lossy().into_owned();
                        if !component_match(pat, &name) {
                            continue;
                        }
                        let rel_child = join_rel(rel, &name);
                        let link_leaf = self.ctx.links_active() && is_link_like(&child.path());
                        let is_dir = child.path().is_dir() && !link_leaf;
                        if self.ctx.policy.dir_subtree_skipped(&rel_child) {
                            continue;
                        }
                        // A file matched by a non-final segment adds nothing.
                        if !is_dir {
                            continue;
                        }
                        if self.ctx.is_ancestor(&child.path()) {
                            continue;
                        }
                        if self.wild_gate(i) {
                            self.ctx.push_member(&child.path(), &rel_child, true);
                        }
                        if self.ctx.mode != Mode::NoRecurse {
                            self.walk(&child.path(), &rel_child, i + 1, true, true)?;
                            if self.crosses(i, prev_wild) {
                                self.cross_descend(dir, rel, i, pat)?;
                            }
                        }
                    }
                    if self.empty_match_allowed(i) {
                        self.walk(dir, rel, i + 1, seen, true)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// A directory matched by the final segment.
    fn final_dir(
        &mut self,
        seg: &Seg,
        path: &Path,
        rel: &str,
        seen: bool,
        prev_wild: bool,
    ) -> Result<(), String> {
        match seg {
            Seg::Lit(_) => {
                let expand = match self.ctx.mode {
                    // `-r` collapses a seen literal directory to its entry
                    // (`-r */d2` stores only `d1\d2`).
                    Mode::Recursive if seen => false,
                    // Two or more wildcard segments leave a bare entry
                    // (`*/*/d3` stores `d1\d2\d3` but not its contents).
                    _ => self.wildcount <= 1,
                };
                if expand && self.ctx.push_member(path, rel, true) {
                    if self.ctx.mode != Mode::NoRecurse {
                        self.ctx.walk_directory(path, rel)?;
                    }
                } else {
                    self.ctx.push_member(path, rel, true);
                }
            }
            Seg::Wild(pat) => match self.ctx.mode {
                Mode::NoRecurse => {}
                Mode::Default => {
                    if seen {
                        if seg.is_star() {
                            if self.ctx.push_member(path, rel, true) {
                                self.ctx.walk_directory(path, rel)?;
                            }
                        } else {
                            self.ctx.push_member(path, rel, true);
                        }
                    }
                }
                Mode::Recursive => {
                    if (!seen || (seg.is_star() && prev_wild))
                        && self.ctx.push_member(path, rel, true)
                    {
                        self.reapply(path, rel, pat, false)?;
                    }
                }
            },
        }
        Ok(())
    }

    /// Walk-crossing: a non-final wildcard also matches whole relative paths
    /// under `dir` (`d*/z.log` matches `d1/e1` and then finds `z.log` inside
    /// it). A matched directory continues with the remaining segments; files
    /// add nothing (they cannot extend a mask).
    fn cross_descend(&mut self, dir: &Path, rel: &str, i: usize, pat: &str) -> Result<(), String> {
        self.cross_descend_inner(dir, rel, "", i, pat)
    }

    fn cross_descend_inner(
        &mut self,
        dir: &Path,
        rel: &str,
        pass_rel: &str,
        i: usize,
        pat: &str,
    ) -> Result<(), String> {
        let mounted = self.ctx.push_ancestor(dir);
        let result = self.cross_descend_inner_impl(dir, rel, pass_rel, i, pat);
        self.ctx.pop_ancestor(mounted);
        result
    }

    fn cross_descend_inner_impl(
        &mut self,
        dir: &Path,
        rel: &str,
        pass_rel: &str,
        i: usize,
        pat: &str,
    ) -> Result<(), String> {
        let mut children: Vec<_> = std::fs::read_dir(dir)
            .map_err(|e| format!("read dir {}: {e}", dir.display()))?
            .filter_map(|e| e.ok())
            .collect();
        children.sort_by_key(|e| e.file_name());
        for child in children {
            let name = child.file_name().to_string_lossy().into_owned();
            let rel_child = join_rel(rel, &name);
            let pass_child = join_rel(pass_rel, &name);
            let link_leaf = self.ctx.links_active() && is_link_like(&child.path());
            let is_dir = child.path().is_dir() && !link_leaf;
            if self.ctx.policy.dir_subtree_skipped(&rel_child) {
                continue;
            }
            let matched = cross_match(pat, &pass_child);
            if is_dir {
                if self.ctx.is_ancestor(&child.path()) {
                    continue;
                }
                if matched {
                    if self.wild_gate(i) {
                        self.ctx.push_member(&child.path(), &rel_child, true);
                    }
                    self.walk(&child.path(), &rel_child, i + 1, true, true)?;
                }
                self.cross_descend_inner(&child.path(), &rel_child, &pass_child, i, pat)?;
            }
        }
        Ok(())
    }

    /// Re-application of the final segment's pattern inside a matched
    /// directory, recursively. `-r` re-applies to files and directories
    /// (`-r d1/*` stores everything under `d1`); without `-r` only the
    /// directories re-apply (`*/d*` stores `d1\d2\d3` but no files).
    fn reapply(&mut self, dir: &Path, rel: &str, pat: &str, dirs_only: bool) -> Result<(), String> {
        let mounted = self.ctx.push_ancestor(dir);
        let result = self.reapply_impl(dir, rel, pat, dirs_only);
        self.ctx.pop_ancestor(mounted);
        result
    }

    fn reapply_impl(
        &mut self,
        dir: &Path,
        rel: &str,
        pat: &str,
        dirs_only: bool,
    ) -> Result<(), String> {
        let mut children: Vec<_> = std::fs::read_dir(dir)
            .map_err(|e| format!("read dir {}: {e}", dir.display()))?
            .filter_map(|e| e.ok())
            .collect();
        children.sort_by_key(|e| e.file_name());
        for child in children {
            let name = child.file_name().to_string_lossy().into_owned();
            if !component_match(pat, &name) {
                continue;
            }
            let rel_child = join_rel(rel, &name);
            let link_leaf = self.ctx.links_active() && is_link_like(&child.path());
            let is_dir = child.path().is_dir() && !link_leaf;
            if self.ctx.policy.dir_subtree_skipped(&rel_child) {
                continue;
            }
            if is_dir {
                if self.ctx.is_ancestor(&child.path()) {
                    continue;
                }
                if self.ctx.push_member(&child.path(), &rel_child, true) {
                    self.reapply(&child.path(), &rel_child, pat, dirs_only)?;
                }
            } else if !dirs_only {
                self.ctx.push_member(&child.path(), &rel_child, false);
            }
        }
        Ok(())
    }

    /// The `-r` deep pass for the final wildcard segment: the pattern matches
    /// whole relative paths under `dir` (with separator crossing when the
    /// pattern starts with `*` or the previous segment was a wildcard).
    /// Files are added (`-r *.txt` stores every `.txt` at any depth); a
    /// matched directory re-enters [`MaskWalk::final_dir`]'s rules
    /// (`-r */d*` stores `d1\d2\f3.txt` but neither `d1\d2` nor `d1\d2\d3`).
    fn deep_pass(
        &mut self,
        dir: &Path,
        rel: &str,
        pass_rel: &str,
        pat: &str,
        seen: bool,
        prev_wild: bool,
    ) -> Result<(), String> {
        let mounted = self.ctx.push_ancestor(dir);
        let result = self.deep_pass_impl(dir, rel, pass_rel, pat, seen, prev_wild);
        self.ctx.pop_ancestor(mounted);
        result
    }

    fn deep_pass_impl(
        &mut self,
        dir: &Path,
        rel: &str,
        pass_rel: &str,
        pat: &str,
        seen: bool,
        prev_wild: bool,
    ) -> Result<(), String> {
        let allow_cross = pat.starts_with('*') || prev_wild;
        let mut children: Vec<_> = std::fs::read_dir(dir)
            .map_err(|e| format!("read dir {}: {e}", dir.display()))?
            .filter_map(|e| e.ok())
            .collect();
        children.sort_by_key(|e| e.file_name());
        for child in children {
            let name = child.file_name().to_string_lossy().into_owned();
            let rel_child = join_rel(rel, &name);
            let pass_child = join_rel(pass_rel, &name);
            let link_leaf = self.ctx.links_active() && is_link_like(&child.path());
            let is_dir = child.path().is_dir() && !link_leaf;
            if self.ctx.policy.dir_subtree_skipped(&rel_child) {
                continue;
            }
            let matched =
                component_match(pat, &name) || (allow_cross && cross_match(pat, &pass_child));
            if is_dir {
                if self.ctx.is_ancestor(&child.path()) {
                    continue;
                }
                if matched {
                    self.final_dir(
                        &Seg::Wild(pat.to_string()),
                        &child.path(),
                        &rel_child,
                        seen,
                        prev_wild,
                    )?;
                }
                self.deep_pass(&child.path(), &rel_child, &pass_child, pat, seen, prev_wild)?;
            } else if matched {
                self.ctx.push_member(&child.path(), &rel_child, false);
            }
        }
        Ok(())
    }
}

fn join_rel(rel: &str, name: &str) -> String {
    if rel.is_empty() {
        name.to_string()
    } else {
        format!("{rel}/{name}")
    }
}

/// Whether `path` is a symbolic link or a Windows reparse point (junction),
/// i.e. a link the `-ol` / `-ol-` switches can store or skip instead of
/// following.
///
/// Windows marks both a symlink and a junction with the reparse-point
/// attribute, so there the attribute decides; elsewhere only symlinks exist.
#[cfg(windows)]
pub fn is_link_like(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
pub fn is_link_like(path: &Path) -> bool {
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

/// Wildcard mask match: the canonical implementation lives in
/// [`crate::cli::selector`] because both binaries include that module.
pub use crate::cli::selector::mask_match;

#[cfg(test)]
mod tests {
    use super::*;

    /// The `/tmp/mtx` probe tree from the official 7.23 measurements:
    /// files and directories at every level, plus an empty directory.
    fn mtx_tree(dir: &Path) {
        for sub in ["d1/d2/d3", "d1/e1", "ee"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        for (name, body) in [
            ("f1.txt", "a"),
            ("g.log", "b"),
            ("d1/f2.txt", "c"),
            ("d1/d2/f3.txt", "d"),
            ("d1/d2/d3/f4.txt", "e"),
            ("d1/e1/z.log", "f"),
        ] {
            std::fs::write(dir.join(name), body).unwrap();
        }
    }

    fn collect_names(policy: &NamePolicy, args: &[&str], base: &Path) -> Vec<String> {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let collected = collect(policy, &args, 3, false, false, Some(base)).unwrap();
        let mut names: Vec<String> = collected.members.iter().map(|c| c.name.clone()).collect();
        names.sort();
        names
    }

    fn policy(mode: fn(&mut NamePolicy)) -> NamePolicy {
        let mut policy = NamePolicy::default();
        mode(&mut policy);
        policy
    }

    fn recurse(p: &mut NamePolicy) {
        p.recurse = true;
    }

    fn no_recurse(p: &mut NamePolicy) {
        p.no_recurse = true;
    }

    fn sorted(names: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = names.iter().map(|s| s.to_string()).collect();
        v.sort();
        v
    }

    #[test]
    fn wildcard_expansion_matches_official_default_mode() {
        let dir = tempfile::tempdir().unwrap();
        mtx_tree(dir.path());
        let cases: &[(&str, &[&str])] = &[
            ("*", &["f1.txt", "g.log"]),
            ("*.*", &["f1.txt", "g.log"]),
            ("*.txt", &["f1.txt"]),
            ("d*", &[]),
            (
                "d*/",
                &[
                    "d1",
                    "d1/d2",
                    "d1/d2/d3",
                    "d1/d2/d3/f4.txt",
                    "d1/d2/f3.txt",
                    "d1/e1",
                    "d1/e1/z.log",
                    "d1/f2.txt",
                ],
            ),
            (
                "*/",
                &[
                    "d1",
                    "d1/d2",
                    "d1/d2/d3",
                    "d1/d2/d3/f4.txt",
                    "d1/d2/f3.txt",
                    "d1/e1",
                    "d1/e1/z.log",
                    "d1/f2.txt",
                    "ee",
                ],
            ),
            (
                "*/*",
                &[
                    "d1",
                    "d1/d2",
                    "d1/d2/d3",
                    "d1/d2/d3/f4.txt",
                    "d1/d2/f3.txt",
                    "d1/e1",
                    "d1/e1/z.log",
                    "d1/f2.txt",
                    "ee",
                ],
            ),
            (
                "*/*/*",
                &[
                    "d1/d2",
                    "d1/d2/d3",
                    "d1/d2/d3/f4.txt",
                    "d1/d2/f3.txt",
                    "d1/e1",
                    "d1/e1/z.log",
                ],
            ),
            (
                "d1",
                &[
                    "d1",
                    "d1/d2",
                    "d1/d2/d3",
                    "d1/d2/d3/f4.txt",
                    "d1/d2/f3.txt",
                    "d1/e1",
                    "d1/e1/z.log",
                    "d1/f2.txt",
                ],
            ),
            ("d1/", &["d1/f2.txt"]),
            ("d1/*", &["d1/f2.txt"]),
            (
                "d1/*/",
                &[
                    "d1/d2",
                    "d1/d2/d3",
                    "d1/d2/d3/f4.txt",
                    "d1/d2/f3.txt",
                    "d1/e1",
                    "d1/e1/z.log",
                ],
            ),
            (
                "d1/*/*",
                &[
                    "d1/d2",
                    "d1/d2/d3",
                    "d1/d2/d3/f4.txt",
                    "d1/d2/f3.txt",
                    "d1/e1",
                    "d1/e1/z.log",
                ],
            ),
            ("d1/d*", &[]),
            (
                "d1/d*/",
                &["d1/d2", "d1/d2/d3", "d1/d2/d3/f4.txt", "d1/d2/f3.txt"],
            ),
            (
                "d1/d2",
                &["d1/d2", "d1/d2/d3", "d1/d2/d3/f4.txt", "d1/d2/f3.txt"],
            ),
            ("d1/d2/", &["d1/d2/f3.txt"]),
            ("d1/d2/*", &["d1/d2/f3.txt"]),
            ("d1/d2/d*", &[]),
            ("d1/d2/d3", &["d1/d2/d3", "d1/d2/d3/f4.txt"]),
            ("d1/e1/*", &["d1/e1/z.log"]),
            ("d1/e*", &[]),
            ("d1/f*", &["d1/f2.txt"]),
            ("d1/?*", &["d1/f2.txt"]),
            ("d1/*.log", &[]),
            ("d1/*.txt", &["d1/f2.txt"]),
            ("d1/*/f3.txt", &["d1/d2/f3.txt"]),
            ("d1/*/d3", &["d1/d2/d3", "d1/d2/d3/f4.txt"]),
            ("*/d*", &["d1/d2", "d1/d2/d3"]),
            ("*/d2*", &["d1/d2"]),
            (
                "*/d2",
                &["d1/d2", "d1/d2/d3", "d1/d2/d3/f4.txt", "d1/d2/f3.txt"],
            ),
            (
                "*/d2/",
                &["d1/d2", "d1/d2/d3", "d1/d2/d3/f4.txt", "d1/d2/f3.txt"],
            ),
            ("*/d3", &["d1/d2/d3", "d1/d2/d3/f4.txt"]),
            ("*/e*", &["d1/e1"]),
            ("*/e1", &["d1/e1", "d1/e1/z.log"]),
            ("*/f*", &["d1/d2/d3/f4.txt", "d1/d2/f3.txt", "d1/f2.txt"]),
            ("*/z.log", &["d1/e1/z.log"]),
            ("*/e1/z.log", &["d1/e1/z.log"]),
            ("*/*/z.log", &["d1/e1/z.log"]),
            ("*/*/f3.txt", &["d1/d2/f3.txt"]),
            ("*/d2/f3.txt", &["d1/d2/f3.txt"]),
            ("*/*/d3", &["d1/d2/d3"]),
            ("d*/d*", &["d1/d2", "d1/d2/d3"]),
            ("d*/d2*", &["d1/d2"]),
            ("d*/f*", &["d1/d2/d3/f4.txt", "d1/d2/f3.txt", "d1/f2.txt"]),
            ("d*/z.log", &["d1/e1/z.log"]),
            (
                "d*/d*/",
                &["d1/d2", "d1/d2/d3", "d1/d2/d3/f4.txt", "d1/d2/f3.txt"],
            ),
            (
                "?1/*",
                &[
                    "d1",
                    "d1/d2",
                    "d1/d2/d3",
                    "d1/d2/d3/f4.txt",
                    "d1/d2/f3.txt",
                    "d1/e1",
                    "d1/e1/z.log",
                    "d1/f2.txt",
                ],
            ),
            ("?1/d*", &["d1/d2", "d1/d2/d3"]),
            (
                "d?/*",
                &[
                    "d1",
                    "d1/d2",
                    "d1/d2/d3",
                    "d1/d2/d3/f4.txt",
                    "d1/d2/f3.txt",
                    "d1/e1",
                    "d1/e1/z.log",
                    "d1/f2.txt",
                ],
            ),
            ("d?/f*", &["d1/d2/d3/f4.txt", "d1/d2/f3.txt", "d1/f2.txt"]),
            (
                "d?/*.txt",
                &["d1/d2/d3/f4.txt", "d1/d2/f3.txt", "d1/f2.txt"],
            ),
            ("ee", &["ee"]),
            ("ee/*", &[]),
            ("nosuch", &[]),
            ("nosuch/*", &[]),
        ];
        for (mask, expected) in cases {
            let names = collect_names(&NamePolicy::default(), &[mask], dir.path());
            assert_eq!(&names, &sorted(expected), "mask {mask:?}");
        }
    }

    #[test]
    fn wildcard_expansion_matches_official_dash_r() {
        let dir = tempfile::tempdir().unwrap();
        mtx_tree(dir.path());
        let cases: &[(&str, &[&str])] = &[
            (
                "-r *",
                &[
                    "d1",
                    "d1/d2",
                    "d1/d2/d3",
                    "d1/d2/d3/f4.txt",
                    "d1/d2/f3.txt",
                    "d1/e1",
                    "d1/e1/z.log",
                    "d1/f2.txt",
                    "ee",
                    "f1.txt",
                    "g.log",
                ],
            ),
            (
                "-r *.txt",
                &["d1/d2/d3/f4.txt", "d1/d2/f3.txt", "d1/f2.txt", "f1.txt"],
            ),
            (
                "-r d1",
                &[
                    "d1",
                    "d1/d2",
                    "d1/d2/d3",
                    "d1/d2/d3/f4.txt",
                    "d1/d2/f3.txt",
                    "d1/e1",
                    "d1/e1/z.log",
                    "d1/f2.txt",
                ],
            ),
            (
                "-r d1/",
                &[
                    "d1/d2",
                    "d1/d2/d3",
                    "d1/d2/d3/f4.txt",
                    "d1/d2/f3.txt",
                    "d1/e1",
                    "d1/e1/z.log",
                    "d1/f2.txt",
                ],
            ),
            (
                "-r d1/*",
                &[
                    "d1/d2",
                    "d1/d2/d3",
                    "d1/d2/d3/f4.txt",
                    "d1/d2/f3.txt",
                    "d1/e1",
                    "d1/e1/z.log",
                    "d1/f2.txt",
                ],
            ),
            ("-r d1/d*", &["d1/d2", "d1/d2/d3"]),
            (
                "-r d1/d2/*",
                &["d1/d2/d3", "d1/d2/d3/f4.txt", "d1/d2/f3.txt"],
            ),
            ("-r */d*", &["d1/d2/d3/f4.txt", "d1/d2/f3.txt"]),
            ("-r d*", &["d1", "d1/d2", "d1/d2/d3"]),
            ("-r */f*", &["d1/d2/d3/f4.txt", "d1/d2/f3.txt", "d1/f2.txt"]),
            (
                "-r */*",
                &[
                    "d1",
                    "d1/d2",
                    "d1/d2/d3",
                    "d1/d2/d3/f4.txt",
                    "d1/d2/f3.txt",
                    "d1/e1",
                    "d1/e1/z.log",
                    "d1/f2.txt",
                    "ee",
                ],
            ),
            ("-r */d2/*", &["d1/d2", "d1/d2/d3/f4.txt", "d1/d2/f3.txt"]),
            ("-r d*/d*", &["d1/d2/d3/f4.txt", "d1/d2/f3.txt"]),
            ("-r ?1/d*", &["d1/d2/d3/f4.txt", "d1/d2/f3.txt"]),
            ("-r */d2", &["d1/d2"]),
            ("-r */d3", &["d1/d2/d3"]),
            ("-r d1/*/d3", &["d1/d2/d3"]),
            ("-r ee/*", &[]),
            ("-r d1/e1/*", &["d1/e1/z.log"]),
            (
                "-r0 *",
                &[
                    "d1",
                    "d1/d2",
                    "d1/d2/d3",
                    "d1/d2/d3/f4.txt",
                    "d1/d2/f3.txt",
                    "d1/e1",
                    "d1/e1/z.log",
                    "d1/f2.txt",
                    "ee",
                    "f1.txt",
                    "g.log",
                ],
            ),
            ("-r0 */d*", &["d1/d2/d3/f4.txt", "d1/d2/f3.txt"]),
            ("-r0 d1/d*", &["d1/d2", "d1/d2/d3"]),
            ("-r0 */d2", &["d1/d2"]),
        ];
        for (case, expected) in cases {
            let (flags, mask) = case.split_once(' ').unwrap();
            assert!(flags == "-r" || flags == "-r0");
            // `-r0` recurses exactly like `-r` for the `a` command.
            let names = collect_names(&policy(recurse), &[mask], dir.path());
            assert_eq!(&names, &sorted(expected), "{case}");
        }
    }

    #[test]
    fn wildcard_expansion_matches_official_dash_r_dash() {
        let dir = tempfile::tempdir().unwrap();
        mtx_tree(dir.path());
        let cases: &[(&str, &[&str])] = &[
            ("-r- *", &["f1.txt", "g.log"]),
            ("-r- d1", &["d1"]),
            ("-r- d1/", &["d1/f2.txt"]),
            ("-r- d1/*", &["d1/f2.txt"]),
            ("-r- */", &["d1", "ee"]),
            ("-r- d1/d2", &["d1/d2"]),
            ("-r- */d*", &[]),
            ("-r- d1/d2/*", &["d1/d2/f3.txt"]),
        ];
        for (case, expected) in cases {
            let (flags, mask) = case.split_once(' ').unwrap();
            assert_eq!(flags, "-r-");
            let pol = policy(no_recurse);
            let names = collect_names(&pol, &[mask], dir.path());
            assert_eq!(&names, &sorted(expected), "{case}");
        }
    }

    #[test]
    fn missing_plain_argument_warns_and_flags() {
        let dir = tempfile::tempdir().unwrap();
        mtx_tree(dir.path());
        let collected = collect(
            &NamePolicy::default(),
            &["f1.txt".to_string(), "nosuch".to_string()],
            3,
            false,
            false,
            Some(dir.path()),
        )
        .unwrap();
        assert_eq!(collected.missing_args, ["nosuch"]);
        assert_eq!(collected.members.len(), 1);
        let collected = collect(
            &NamePolicy::default(),
            &["d1".to_string()],
            3,
            false,
            false,
            Some(dir.path()),
        )
        .unwrap();
        assert!(collected.missing_args.is_empty());
    }

    #[test]
    fn mask_match_star_question_literal() {
        assert!(mask_match("*.txt", "a/b.txt"));
        assert!(mask_match("sub/*", "sub/f3.txt"));
        assert!(!mask_match("*.txt", "a.bin"));
        assert!(mask_match("a?c", "abc"));
        assert!(!mask_match("a?c", "abdc"));
        assert!(mask_match("*", "anything/at/all"));
    }

    /// A Unix filename may literally contain `*`/`?` (`*.rar`, `34*.rar`).
    /// The glob always covers such a name — the wildcard matches the literal
    /// character — which is also official UnRAR's behavior on Linux: there
    /// is no escape that would exclude the literal file from its own
    /// pattern's match set.
    #[test]
    fn mask_match_always_covers_a_literal_wildcard_name() {
        assert!(mask_match("*.rar", "*.rar"));
        assert!(mask_match("34*.rar", "34*.rar"));
        assert!(mask_match("f?.rar", "f?.rar"));
        assert!(mask_match("*.rar", "34abc.rar"), "and the other matches");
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
    fn collect_moves_a_repeated_source_to_the_last_position() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("d")).unwrap();
        std::fs::write(dir.path().join("b.txt"), b"b").unwrap();
        std::fs::write(dir.path().join("d/f.txt"), b"f").unwrap();
        std::fs::write(dir.path().join("d/g.txt"), b"g").unwrap();
        let args = vec!["d/f.txt".to_string(), "b.txt".to_string(), "d".to_string()];
        let collected = collect(
            &NamePolicy::default(),
            &args,
            3,
            false,
            false,
            Some(dir.path()),
        )
        .unwrap();
        let order: Vec<String> = collected
            .members
            .iter()
            .map(|member| {
                member
                    .path
                    .strip_prefix(dir.path())
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(order, ["b.txt", "d", "d/f.txt", "d/g.txt"]);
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
        assert_eq!(
            collected.members.len(),
            2,
            "colliding stored names must both stay"
        );
        assert!(collected.members.iter().all(|c| c.name == "f.txt"));

        let twice = vec![args[0].clone(), args[0].clone()];
        let collected = collect(&policy, &twice, 3, false, false, None).unwrap();
        assert_eq!(
            collected.members.len(),
            1,
            "one source added twice stays single"
        );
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
        let names: Vec<String> = collected.members.iter().map(|c| c.name.clone()).collect();
        assert_eq!(names, ["sub", "sub/f3.txt"], "exclude mask must apply");

        let args: Vec<String> = vec!["sub/f3.txt".into()];
        let policy = NamePolicy {
            basename_only: true,
            ..Default::default()
        };
        let flat = collect(&policy, &args, 3, false, false, Some(dir.path())).unwrap();
        assert_eq!(flat.members.len(), 1);
        assert_eq!(
            flat.members[0].name, "f3.txt",
            "-ep must store the basename"
        );
    }
}
