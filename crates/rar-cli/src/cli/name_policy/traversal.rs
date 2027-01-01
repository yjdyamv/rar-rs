//! Expand filesystem input arguments while respecting recursion and link policies.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::matching::{Seg, component_match, cross_match, has_wildcards, parse_segments};
use super::names::join_rel;
use super::{Collected, Collection, NamePolicy};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// No `-r` switch: masks walk only the levels they describe.
    Default,
    /// `-r` / `-r0`: the last segment re-applies recursively.
    Recursive,
    /// `-r-`: no descent at all.
    NoRecurse,
}

impl NamePolicy {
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
        base_len: 0,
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
    /// Byte length of the current argument's `-ep1` prefix, including `/`.
    /// Only stored names lose it; input masks still see the entire path.
    base_len: usize,
    /// Canonical identities of directories on the active descent path, so a
    /// symlink/junction back to an ancestor is skipped instead of recursed
    /// forever (or escaping the requested tree).
    ancestors: HashSet<PathBuf>,
}

impl WalkCtx<'_> {
    fn stored_name(&self, rel: &str) -> String {
        self.policy.stored_name(&rel[self.base_len..])
    }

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
        if self.policy.basename_only && !rel_dir.is_empty() && dir.file_name().is_some() {
            self.out.flattened_dirs.push(dir.to_owned());
        }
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
                        name: self.stored_name(&rel),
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
                    name: self.stored_name(&rel),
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
            name: self.stored_name(rel),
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
    let link_leaf = ctx.links_active() && is_link_like(&path);
    if !link_leaf && !path.exists() {
        // Official prints `Cannot open <name>` on stderr (and into `-ilog`)
        // and exits 10 even when other arguments added files (measured
        // against 7.30).
        eprintln!("Cannot open {arg}");
        ctx.out.missing_args.push(arg.to_string());
        return Ok(());
    }
    let rel = ctx.policy.plain_arg_name(arg);
    // A literal argument keeps its last component, including when it is
    // the directory at the root of a recursive walk.
    if ctx.policy.strip_base {
        ctx.base_len = rel.rfind('/').map_or(0, |i| i + 1);
    }
    // With `-ol` / `-ol-` a directory symlink is a leaf: the link collector
    // stores it as a redirect or drops it, instead of walking the target.
    if link_leaf || path.is_file() {
        let name = ctx.stored_name(&rel);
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
    if ctx.policy.dir_subtree_skipped(&rel) {
        return Ok(());
    }
    // A `.`/`./` argument names the current directory itself, which has no
    // stored name: skip its directory entry, only its children are stored.
    if !rel.is_empty() && ctx.policy.dir_entry_kept(&rel) {
        let name = ctx.stored_name(&rel);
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

/// Expand a wildcard argument against the filesystem the way official 7.30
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
    // `*` has the working directory as its base under `-ep2`/`-ep3`.
    let prefix = if prefix_text.is_empty() {
        "."
    } else {
        &prefix_text
    };
    let rel_base = ctx.policy.plain_arg_name(prefix);
    let rel_base = rel_base.trim_end_matches('/');
    // For masks, `-ep1` drops all literal directories before the first
    // wildcard. Every collected name starts with `rel_base/` if nonempty.
    if ctx.policy.strip_base {
        ctx.base_len = if rel_base.is_empty() {
            0
        } else {
            rel_base.len() + 1
        };
    }
    let mut walk = MaskWalk {
        ctx,
        segs: &segs,
        wildcount,
        prefix_len,
    };
    walk.walk(&start_dir, rel_base, prefix_len, false, false)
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
