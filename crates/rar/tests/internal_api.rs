//! Hidden workspace-seam surface snapshot.
//!
//! `rar_rs::internal` is not an API, but its reachable names are shared with
//! the CLI, benches, examples and tests. Pinning them makes every new export a
//! deliberate diff while keeping the compatibility promise out of it.
//!
//! Regenerate after an intentional change and review the diff:
//!
//! ```sh
//! UPDATE_INTERNAL_API=1 cargo test -p rar-rs --test internal_api
//! ```

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const SNAPSHOT: &str = "../../docs/internal-api.txt";

fn crate_src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn module_dir(owner: &Path) -> Option<PathBuf> {
    let name = owner.file_name()?.to_string_lossy();
    if name == "lib.rs" || name == "mod.rs" {
        owner.parent().map(Path::to_path_buf)
    } else {
        Some(owner.with_file_name(owner.file_stem()?))
    }
}

fn resolve_module(owner: &Path, path: &str) -> Option<PathBuf> {
    let base = if let Some(rest) = path.strip_prefix("crate::") {
        crate_src().join(rest.replace("::", "/"))
    } else {
        let dir = module_dir(owner)?;
        let mut target = dir;
        for segment in path.split("::") {
            target = target.join(segment);
        }
        target
    };
    [base.with_extension("rs"), base.join("mod.rs")]
        .into_iter()
        .find(|candidate| candidate.is_file())
}

struct UseClause {
    path: Option<String>,
    names: Vec<String>,
    is_glob: bool,
}

fn use_clause(clause: &str) -> UseClause {
    let clause = clause.trim().trim_end_matches(';').trim();
    let (head, body) = match clause.find('{') {
        Some(open) => {
            let tail = clause[open + 1..].trim_end_matches('}');
            (clause[..open].trim().trim_end_matches(':'), Some(tail))
        }
        None => (clause, None),
    };
    let mut names = Vec::new();
    let mut is_glob = false;
    let mut body_glob = false;
    if let Some(body) = body {
        for part in body.split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            if part == "*" {
                body_glob = true;
                continue;
            }
            let segment = part.rsplit("::").next().unwrap_or(part);
            let name = segment.split(" as ").nth(1).unwrap_or(segment);
            let name = name.trim().trim_end_matches('}').trim();
            if !name.is_empty() {
                names.push(name.to_string());
            }
        }
    } else if head.ends_with("::*") {
        is_glob = true;
    } else {
        let item = head.rsplit("::").next().unwrap_or(head);
        let name = item.split(" as ").nth(1).unwrap_or(item);
        names.push(name.trim().to_string());
    }
    let head = head.trim_end_matches("::*");
    let path = (!head.is_empty()).then(|| head.to_string());
    UseClause {
        path,
        names,
        is_glob: is_glob || body_glob,
    }
}

struct Decl {
    names: Vec<String>,
    is_module: bool,
    use_target: Option<UseClause>,
}

fn collect(path: &Path) -> Vec<Decl> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut out = Vec::new();
    let mut pending_cfg_test = false;
    let mut in_use = false;
    let mut use_buf = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if in_use {
            use_buf.push(' ');
            use_buf.push_str(trimmed);
            if trimmed.ends_with(';') {
                in_use = false;
                if !pending_cfg_test {
                    let clause = use_buf.trim_start_matches("pub use").trim().to_string();
                    out.push(Decl {
                        names: use_clause(&clause).names,
                        is_module: false,
                        use_target: Some(use_clause(&clause)),
                    });
                }
                pending_cfg_test = false;
                use_buf.clear();
            }
            continue;
        }
        if trimmed.starts_with("#[") {
            if trimmed.contains("cfg(test)") {
                pending_cfg_test = true;
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        let cfg_test = pending_cfg_test;
        pending_cfg_test = false;
        if !line.starts_with("pub ") || line.starts_with("pub(crate)") || line.starts_with("pub(") {
            continue;
        }
        let rest = trimmed.strip_prefix("pub ").unwrap_or(trimmed);
        if let Some(use_rest) = rest.strip_prefix("use ") {
            if cfg_test {
                continue;
            }
            let clause = use_rest.trim_end_matches(';').trim();
            if !use_rest.ends_with(';') || clause.contains('{') {
                if use_rest.ends_with(';') {
                    out.push(Decl {
                        names: use_clause(clause).names,
                        is_module: false,
                        use_target: Some(use_clause(clause)),
                    });
                } else {
                    in_use = true;
                    use_buf = rest.to_string();
                }
                continue;
            }
            out.push(Decl {
                names: use_clause(clause).names,
                is_module: false,
                use_target: Some(use_clause(clause)),
            });
            continue;
        }
        if let Some(name) = rest.strip_prefix("mod ") {
            out.push(Decl {
                names: vec![name.trim_end_matches(';').trim().to_string()],
                is_module: true,
                use_target: None,
            });
            continue;
        }
        for keyword in [
            "fn ", "struct ", "enum ", "trait ", "type ", "const ", "static ",
        ] {
            if let Some(name) = rest.strip_prefix(keyword) {
                let name = name
                    .split(|c: char| {
                        c == '('
                            || c == '<'
                            || c == ':'
                            || c == '='
                            || c == ';'
                            || c.is_whitespace()
                    })
                    .next()
                    .unwrap_or("")
                    .trim();
                if !name.is_empty() {
                    out.push(Decl {
                        names: vec![name.to_string()],
                        is_module: false,
                        use_target: None,
                    });
                }
                break;
            }
        }
    }
    out
}

fn walk(path: &Path, prefix: &str, out: &mut BTreeSet<String>) {
    let Ok(owner) = std::fs::canonicalize(path) else {
        return;
    };
    for decl in collect(&owner) {
        if decl.is_module {
            if let Some(child) = decl
                .names
                .first()
                .and_then(|name| resolve_module(&owner, name))
            {
                let name = &decl.names[0];
                let inner = format!("{prefix}::{name}");
                out.insert(inner.clone());
                walk(&child, &inner, out);
            }
            continue;
        }
        if let Some(clause) = decl.use_target {
            let relative = clause
                .path
                .as_deref()
                .filter(|path| !path.starts_with("crate::") && *path != "self" && *path != "super");
            if let Some(target) = relative.and_then(|path| resolve_module(&owner, path)) {
                if clause.is_glob {
                    walk(&target, prefix, out);
                } else if clause.names.len() == 1 {
                    let inner = format!("{prefix}::{}", clause.names[0]);
                    out.insert(inner.clone());
                    walk(&target, &inner, out);
                } else {
                    for name in clause.names {
                        out.insert(format!("{prefix}::{name}"));
                    }
                }
                continue;
            }
        }
        for name in decl.names {
            if !name.is_empty() {
                out.insert(format!("{prefix}::{name}"));
            }
        }
    }
}

#[test]
fn internal_surface_matches_the_snapshot() {
    let mut names = BTreeSet::new();
    walk(&crate_src().join("internal/mod.rs"), "internal", &mut names);
    let mut rendered = String::new();
    for name in &names {
        writeln!(rendered, "{name}").expect("write to string");
    }

    let snapshot = Path::new(env!("CARGO_MANIFEST_DIR")).join(SNAPSHOT);
    if std::env::var_os("UPDATE_INTERNAL_API").is_some() {
        std::fs::write(&snapshot, &rendered).expect("write snapshot");
        return;
    }
    let expected = std::fs::read_to_string(&snapshot).expect("read docs/internal-api.txt");
    if expected != rendered {
        let expected_set: BTreeSet<&str> = expected.lines().collect();
        let actual_set: BTreeSet<&str> = names.iter().map(String::as_str).collect();
        let mut detail = String::new();
        for name in actual_set.difference(&expected_set) {
            writeln!(detail, "+ {name}").expect("write to string");
        }
        for name in expected_set.difference(&actual_set) {
            writeln!(detail, "- {name}").expect("write to string");
        }
        panic!(
            "the internal workspace seam changed:\n{detail}\n\
             This is not a compatibility promise, but every export needs a named \
             in-repo consumer. Regenerate with \
             `UPDATE_INTERNAL_API=1 cargo test -p rar-rs --test internal_api`."
        );
    }
}
