//! File-organization guards from ADR 0015: production files carry module
//! docs, generic placeholder stems stay retired, the format families stay
//! symmetric, and the CLI binaries stop using `#[path]` includes.

use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/rar is two levels below the workspace root")
        .to_path_buf()
}

fn walk_rs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_rs(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn production_sources() -> Vec<PathBuf> {
    let root = workspace_root();
    let mut files = Vec::new();
    for dir in [
        "crates/rar/src",
        "crates/rar-cli/src",
        "crates/rar-napi/src",
    ] {
        walk_rs(&root.join(dir), &mut files);
    }
    files
        .into_iter()
        .filter(|path| {
            let rel = path
                .strip_prefix(root.join("crates"))
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            !rel.contains("/tests/")
                && name != "tests.rs"
                && !name.ends_with("_tests.rs")
                && name != "test_support.rs"
        })
        .collect()
}

#[test]
fn production_sources_have_module_docs() {
    let mut missing = Vec::new();
    for path in production_sources() {
        let text = std::fs::read_to_string(&path).expect("read source");
        let head = text.trim_start();
        if !head.starts_with("//!") && !head.starts_with("#![") {
            missing.push(path.display().to_string());
        }
    }
    assert!(
        missing.is_empty(),
        "production .rs files must open with a module doc comment: {missing:#?}"
    );
}

#[test]
fn generic_placeholder_stems_stay_retired() {
    let root = workspace_root();
    let mut offenders = Vec::new();
    for path in production_sources() {
        let rel = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let banned_file = matches!(
            name,
            "common.rs"
                | "util.rs"
                | "utils.rs"
                | "helpers.rs"
                | "misc.rs"
                | "values.rs"
                | "ops.rs"
                | "ctx.rs"
                | "shell.rs"
                | "engine.rs"
        );
        let banned_path = rel.split('/').any(|part| {
            matches!(
                part,
                "shared" | "rar50" | "rev50" | "rev3" | "rar30" | "parity2"
            )
        });
        if banned_file || banned_path {
            offenders.push(rel);
        }
    }
    assert!(
        offenders.is_empty(),
        "retired placeholder/history path names reappeared: {offenders:#?}"
    );
}

#[test]
fn format_families_have_symmetric_entry_files() {
    let root = workspace_root().join("crates/rar/src/format");
    for family in ["rar13", "rar4", "rar5"] {
        let dir = root.join(family);
        assert!(dir.join("mod.rs").is_file(), "{family}/mod.rs missing");
        assert!(
            dir.join("policy.rs").is_file(),
            "{family}/policy.rs missing"
        );
        let read_ok = dir.join("read.rs").is_file() || dir.join("read/mod.rs").is_file();
        let write_ok = dir.join("write.rs").is_file() || dir.join("write/mod.rs").is_file();
        assert!(read_ok, "{family} needs read.rs or read/mod.rs");
        assert!(write_ok, "{family} needs write.rs or write/mod.rs");
    }
}

#[test]
fn cli_binaries_do_not_use_path_includes() {
    let root = workspace_root().join("crates/rar-cli/src/bin");
    let mut files = Vec::new();
    walk_rs(&root, &mut files);
    let mut offenders = Vec::new();
    for path in files {
        let text = std::fs::read_to_string(&path).expect("read bin source");
        if text.contains("#[path") {
            offenders.push(path.display().to_string());
        }
    }
    assert!(
        offenders.is_empty(),
        "CLI bin sources must use the hidden lib, not #[path]: {offenders:#?}"
    );
}
