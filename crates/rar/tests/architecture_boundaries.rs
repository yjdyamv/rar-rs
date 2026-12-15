//! Layering invariants, checked on the parsed shipped source.
//!
//! The dependency direction is `archive` → `format` → `engine` →
//! `{codec, crypto, fs, model, options}` (see `docs/ARCHITECTURE.md`), with
//! `detect`/`version`/`vint` as root vocabulary. `archive` owns the
//! method-shaped seam the facades call (`archive/ops.rs`); `format`'s family
//! code is free functions over `&mut dyn Engine`.
//!
//! These checks parse the shipped source, so a reference spelled inside an
//! expression counts like an import, and a `use crate::{` tree broken over
//! several lines is still found. Comments and the body of an inline
//! `mod tests` are skipped by construction; test files are skipped by path.

use std::path::{Path, PathBuf};

use syn::visit::Visit;

fn rust_sources_below(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read source directory") {
        let path = entry.expect("read source entry").path();
        if path.is_dir() {
            rust_sources_below(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn rar40_does_not_import_models_from_rar50_headers() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source_dir = manifest_dir.join("src").join("format").join("rar4");
    let mut sources = Vec::new();
    rust_sources_below(&source_dir, &mut sources);

    let offenders: Vec<_> = sources
        .into_iter()
        .filter(|path| {
            std::fs::read_to_string(path)
                .expect("read RAR4 source")
                .contains("rar5::headers")
        })
        .collect();

    assert!(
        offenders.is_empty(),
        "RAR4 must use crate::model instead of rar5 headers: {offenders:?}"
    );
}

/// The RAR5 read/write paths are self-contained: family dispatching lives in
/// `format::shared::extract`, so no RAR5 source may reach into the legacy
/// families (the reverse direction is pinned by
/// `rar40_does_not_import_models_from_rar50_headers`).
#[test]
fn rar50_does_not_import_the_legacy_families() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let source_dir = manifest_dir.join("src").join("format").join("rar5");
    let mut sources = Vec::new();
    rust_sources_below(&source_dir, &mut sources);

    let offenders: Vec<_> = sources
        .into_iter()
        .filter(|path| {
            let text = std::fs::read_to_string(path).expect("read RAR5 source");
            text.contains("format::rar4")
                || text.contains("format::rar13")
                || text.contains("format::{rar4")
                || text.contains("format::{rar13")
        })
        .collect();

    assert!(
        offenders.is_empty(),
        "RAR5 must not depend on the legacy families: {offenders:?}"
    );
}

/// Every `crate::<layer>` path in `sources`, as `(file, path, layer)`.
///
/// The source is parsed rather than scanned line by line, so a path split
/// across lines (`use crate::{\n format::rar5,\n};`) is still a reference,
/// and prose, strings and test code cannot produce false hits. Test-only code
/// is skipped the way before: `tests.rs` files, `tests/` subdirectories and
/// inline `mod tests` bodies.
fn layer_references_in(
    sources: &[PathBuf],
    base: &Path,
    layers: &[&str],
) -> Vec<(String, String, String)> {
    struct Collector<'a> {
        layers: &'a [&'a str],
        file: String,
        out: Vec<(String, String, String)>,
    }

    impl Collector<'_> {
        fn hit(&self, prefix: &[String]) -> Option<String> {
            let first = prefix.first()?;
            let second = prefix.get(1)?;
            (first == "crate" && self.layers.iter().any(|layer| *layer == second))
                .then(|| prefix.join("::"))
        }

        fn record_use(&mut self, tree: &syn::UseTree, prefix: &mut Vec<String>) {
            match tree {
                syn::UseTree::Path(path) => {
                    prefix.push(path.ident.to_string());
                    self.record_use(&path.tree, prefix);
                    prefix.pop();
                }
                syn::UseTree::Group(group) => {
                    for item in &group.items {
                        self.record_use(item, prefix);
                    }
                }
                syn::UseTree::Name(_) | syn::UseTree::Rename(_) | syn::UseTree::Glob(_) => {
                    if self.hit(prefix).is_some() {
                        let layer = prefix[1].clone();
                        self.out.push((self.file.clone(), prefix.join("::"), layer));
                    }
                }
            }
        }
    }

    impl<'ast> Visit<'ast> for Collector<'_> {
        fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
            let test_only = node.ident == "tests"
                || node.attrs.iter().any(|attr| {
                    attr.path().is_ident("cfg")
                        && attr
                            .meta
                            .require_list()
                            .is_ok_and(|list| list.tokens.to_string().contains("test"))
                });
            if !test_only {
                syn::visit::visit_item_mod(self, node);
            }
        }

        fn visit_item_use(&mut self, node: &'ast syn::ItemUse) {
            self.record_use(&node.tree, &mut Vec::new());
        }

        fn visit_path(&mut self, path: &'ast syn::Path) {
            if path.leading_colon.is_none() {
                let prefix: Vec<String> = path
                    .segments
                    .iter()
                    .map(|segment| segment.ident.to_string())
                    .collect();
                if self.hit(&prefix).is_some() {
                    let layer = prefix[1].clone();
                    self.out.push((self.file.clone(), prefix.join("::"), layer));
                }
            }
            syn::visit::visit_path(self, path);
        }
    }

    let mut out = Vec::new();
    for path in sources {
        let file = path
            .strip_prefix(base)
            .unwrap_or(path)
            .display()
            .to_string()
            .replace('\\', "/");
        if file.ends_with("tests.rs") || file.contains("tests/") {
            continue;
        }
        let text = std::fs::read_to_string(path).expect("read source");
        let ast = syn::parse_file(&text).unwrap_or_else(|err| panic!("{file}: {err}"));
        let mut collector = Collector {
            layers,
            file,
            out: Vec::new(),
        };
        collector.visit_file(&ast);
        out.extend(collector.out);
    }
    out
}

/// [`layer_references_in`] for a whole directory, with paths relative to it.
fn layer_references(dir: &Path, layers: &[&str]) -> Vec<(String, String, String)> {
    let mut sources = Vec::new();
    rust_sources_below(dir, &mut sources);
    layer_references_in(&sources, dir, layers)
}

/// The old line scanner missed a `use` tree split over several lines; parsing
/// must see it, and must not see prose or string literals.
#[test]
fn layer_references_parse_multiline_use_and_ignore_prose() {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = dir.path().join("sample.rs");
    std::fs::write(
        &source,
        "use crate::{\n    archive::RarArchive,\n};\n\
         // crate::archive in a comment is prose\n\
         const PROSE: &str = \"crate::archive\";\n",
    )
    .expect("write sample");
    let references = layer_references_in(&[source], dir.path(), &["archive"]);
    assert_eq!(references.len(), 1, "{references:?}");
    assert_eq!(references[0].2, "archive");
    assert!(references[0].1.starts_with("crate::archive"));
}

/// The identifiers a `pub use <module>::{ ... };` block re-exports at the
/// crate root. Used to catch a dependency spelled through a re-export
/// (`crate::DictionarySize`) rather than the module path
/// (`crate::archive::…`) — the exact hole that let `format` keep naming
/// `archive` after the `impl RarArchive` blocks were removed.
fn crate_root_reexports(lib_rs: &Path, module: &str) -> Vec<String> {
    let text = std::fs::read_to_string(lib_rs).expect("read lib.rs");
    let needle = format!("pub use {module}::{{");
    let Some(start) = text.find(&needle) else {
        return Vec::new();
    };
    let rest = &text[start + needle.len()..];
    let end = rest.find("};").expect("terminated re-export block");
    rest[..end]
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|token| {
            !token.is_empty()
                && token
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        })
        .map(str::to_string)
        .collect()
}

/// The typed role facades (reader/writer/editor) orchestrate the legacy
/// facade; they must not reach format, codec, crypto or recovery internals
/// directly. Those seams stay inside `archive/mod`, `create`,
/// `transaction` and the format modules.
#[test]
fn role_facades_stay_off_format_and_codec_internals() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let facades = ["reader.rs", "writer.rs", "editor.rs"];
    let offenders = layer_references(
        &manifest_dir.join("src/archive"),
        &["format", "codec", "crypto", "recovery"],
    )
    .into_iter()
    .filter(|(file, _, _)| facades.contains(&file.as_str()))
    .collect::<Vec<_>>();
    assert!(
        offenders.is_empty(),
        "role facades must not reference format/codec/crypto/recovery: {offenders:?}"
    );
}

/// Filesystem and model policy are leaf layers: they must not reach archive,
/// format, codec, crypto or recovery — nothing above them.
#[test]
fn fs_and_model_policy_do_not_depend_upward() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    for leaf in ["src/fs", "src/model"] {
        let offenders = layer_references(
            &manifest_dir.join(leaf),
            &["archive", "format", "codec", "crypto", "recovery"],
        );
        assert!(
            offenders.is_empty(),
            "{leaf} must not depend upward: {offenders:?}"
        );
    }
}

/// The per-family container code sits *below* the archive engine, so no
/// `format` source may name `archive` — neither through the module path nor
/// through a crate-root re-export of an `archive` item. `RarArchive` used to
/// be reached through `impl RarArchive` blocks living in `format`; those are
/// gone, and this pins that they cannot come back.
#[test]
fn format_does_not_depend_on_the_archive_engine() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut layers = vec!["archive".to_string()];
    layers.extend(crate_root_reexports(
        &manifest_dir.join("src/lib.rs"),
        "archive",
    ));
    let layers = layers.iter().map(String::as_str).collect::<Vec<_>>();
    let offenders = layer_references(&manifest_dir.join("src/format"), &layers);
    assert!(
        offenders.is_empty(),
        "format must not name archive (module path or re-exported item); the family code takes `&mut dyn Engine`: {offenders:?}"
    );
}

/// `recovery` and `wire` sit *below* the archive engine too: recovery reuses
/// the RAR4 envelope reader over `format`, and the public `wire` surface
/// re-exports format types. Neither may name `archive`, so that
/// `archive::reconstruct_archive` (which needs both) stays the only place
/// that composes them.
#[test]
fn recovery_and_wire_do_not_depend_on_the_archive_engine() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut layers = vec!["archive".to_string()];
    layers.extend(crate_root_reexports(
        &manifest_dir.join("src/lib.rs"),
        "archive",
    ));
    let layers = layers.iter().map(String::as_str).collect::<Vec<_>>();
    let recovery = layer_references(&manifest_dir.join("src/recovery"), &layers);
    assert!(
        recovery.is_empty(),
        "src/recovery must not name archive (module path or re-exported item): {recovery:?}"
    );
    let wire = layer_references_in(&[manifest_dir.join("src/wire.rs")], manifest_dir, &layers);
    assert!(
        wire.is_empty(),
        "src/wire must not name archive (module path or re-exported item): {wire:?}"
    );
}

/// Everything `format` is allowed to sit on must not reference it back:
/// `engine` (the `Engine` seam), the codec/crypto/fs/model leaves, the
/// option layer, and the root vocabulary (`detect`/`version`/`vint`).
/// Together with `format_does_not_depend_on_the_archive_engine` this makes
/// the documented order a one-way acyclic chain up to `archive`.
#[test]
fn layers_below_format_do_not_depend_on_it() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut sources = Vec::new();
    for dir in [
        "src/engine",
        "src/codec",
        "src/crypto",
        "src/fs",
        "src/hooks",
        "src/model",
    ] {
        rust_sources_below(&manifest_dir.join(dir), &mut sources);
    }
    for file in [
        "src/options.rs",
        "src/detect.rs",
        "src/version.rs",
        "src/vint.rs",
        "src/parallel.rs",
        "src/io_util.rs",
        "src/values.rs",
        "src/crc32.rs",
    ] {
        sources.push(manifest_dir.join(file));
    }
    let offenders = layer_references_in(&sources, manifest_dir, &["format"]);
    assert!(
        offenders.is_empty(),
        "layers below format must not depend on it: {offenders:?}"
    );
}

/// The root vocabulary files are true leaves: `detect`/`version`/`vint`/
/// `time`/`error`/`platform`/`io_util`/`parallel`/`crc32`/`hooks`/`values`
/// must not reference any higher layer. (They have no outbound edges except
/// `values -> error`; a future need must fail here so the ordering is
/// re-reviewed instead of silently inverted.)
#[test]
fn root_vocabulary_files_stay_leaves() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let upward = [
        "archive", "format", "engine", "codec", "crypto", "recovery", "wire", "fs", "model",
        "options",
    ];
    let sources: Vec<PathBuf> = [
        "src/detect.rs",
        "src/version.rs",
        "src/vint.rs",
        "src/time.rs",
        "src/error.rs",
        "src/platform.rs",
        "src/io_util.rs",
        "src/parallel.rs",
        "src/hooks/mod.rs",
        "src/hooks/cancel.rs",
        "src/hooks/slot.rs",
        "src/hooks/progress.rs",
        "src/hooks/member_counter.rs",
        "src/values.rs",
        "src/crc32.rs",
    ]
    .iter()
    .map(|file| manifest_dir.join(file))
    .collect();
    let offenders = layer_references_in(&sources, manifest_dir, &upward);
    assert!(
        offenders.is_empty(),
        "root vocabulary files must not depend upward: {offenders:?}"
    );
}

/// Tuning knobs are read through the frozen snapshot in `src/tuning.rs`, so a
/// knob cannot change the bytes halfway through an archive. Any other source
/// file that reaches `std::env` directly reintroduces a per-call read and
/// fails here; add the knob to `tuning` instead.
#[test]
fn environment_reads_go_through_tuning() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut sources = Vec::new();
    rust_sources_below(&manifest_dir.join("src"), &mut sources);
    let offenders: Vec<_> = sources
        .into_iter()
        .filter(|path| !path.ends_with("tuning.rs"))
        .filter(|path| {
            std::fs::read_to_string(path)
                .expect("read source")
                .contains("std::env")
        })
        .collect();
    assert!(
        offenders.is_empty(),
        "environment reads must go through crate::tuning: {offenders:?}"
    );
}
/// The `parallel` feature is a compile-time capability seam: pool code sits
/// behind `#[cfg(feature = "parallel")]` **in the same file** as the serial
/// path it accelerates, and the serial path stays the authority for the bytes
/// produced.
///
/// Two properties are enforced here:
/// * no `rayon` reference may appear outside a gated item, block or
///   statement, so a non-`parallel` build never sees the pool API; and
/// * a parallel path owns a single file — the seam files the old design split
///   it into (`mt.rs`, `serial.rs`) may not come back, so an edit cannot land
///   in the arm nobody reads.
#[test]
fn parallel_code_sits_behind_one_gate_in_one_file() {
    struct Gates {
        gated: bool,
        offenders: Vec<String>,
    }

    fn is_parallel_gate(attr: &syn::Attribute) -> bool {
        // `cfg_attr` only toggles another attribute (`allow(unused_variables)`),
        // it does not gate the code, so it is not a seam decision.
        if !attr.path().is_ident("cfg") {
            return false;
        }
        let syn::Meta::List(list) = &attr.meta else {
            return false;
        };
        let text = list.tokens.to_string();
        // Test-only gates are fine: they never ship in a library build.
        text.contains("feature") && text.contains("parallel") && !text.contains("test")
    }

    fn gate_in(attrs: &[syn::Attribute]) -> bool {
        attrs.iter().any(is_parallel_gate)
    }

    fn is_test_gate(attr: &syn::Attribute) -> bool {
        attr.path().is_ident("cfg")
            && matches!(&attr.meta, syn::Meta::List(list) if list.tokens.to_string().contains("test"))
    }

    fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
        match item {
            syn::Item::Const(item) => &item.attrs,
            syn::Item::Enum(item) => &item.attrs,
            syn::Item::ExternCrate(item) => &item.attrs,
            syn::Item::Fn(item) => &item.attrs,
            syn::Item::ForeignMod(item) => &item.attrs,
            syn::Item::Impl(item) => &item.attrs,
            syn::Item::Macro(item) => &item.attrs,
            syn::Item::Mod(item) => &item.attrs,
            syn::Item::Static(item) => &item.attrs,
            syn::Item::Struct(item) => &item.attrs,
            syn::Item::Trait(item) => &item.attrs,
            syn::Item::TraitAlias(item) => &item.attrs,
            syn::Item::Type(item) => &item.attrs,
            syn::Item::Union(item) => &item.attrs,
            syn::Item::Use(item) => &item.attrs,
            _ => &[],
        }
    }

    impl<'ast> Visit<'ast> for Gates {
        fn visit_item(&mut self, item: &'ast syn::Item) {
            let attrs = item_attrs(item);
            // Test modules are not part of a library build; skip them whole.
            if attrs.iter().any(is_test_gate) {
                return;
            }
            let outer = self.gated;
            self.gated |= gate_in(attrs);
            syn::visit::visit_item(self, item);
            self.gated = outer;
        }

        fn visit_expr_if(&mut self, expr: &'ast syn::ExprIf) {
            let outer = self.gated;
            self.gated |= gate_in(&expr.attrs);
            syn::visit::visit_expr_if(self, expr);
            self.gated = outer;
        }

        fn visit_expr_block(&mut self, expr: &'ast syn::ExprBlock) {
            let outer = self.gated;
            self.gated |= gate_in(&expr.attrs);
            syn::visit::visit_expr_block(self, expr);
            self.gated = outer;
        }

        fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
            let outer = self.gated;
            if let syn::Stmt::Local(local) = stmt {
                self.gated |= gate_in(&local.attrs);
            }
            syn::visit::visit_stmt(self, stmt);
            self.gated = outer;
        }

        fn visit_path(&mut self, path: &'ast syn::Path) {
            if !self.gated
                && let Some(first) = path.segments.first()
                && first.ident == "rayon"
            {
                let path_text = path
                    .segments
                    .iter()
                    .map(|segment| segment.ident.to_string())
                    .collect::<Vec<_>>()
                    .join("::");
                self.offenders.push(format!("`{path_text}`"));
            }
            syn::visit::visit_path(self, path);
        }
    }

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = manifest_dir.join("src");
    let mut sources = Vec::new();
    rust_sources_below(&src, &mut sources);

    let mut bad = Vec::new();
    let mut seams = Vec::new();
    for path in sources {
        let rel = path
            .strip_prefix(&src)
            .expect("source below src")
            .to_string_lossy()
            .replace('\\', "/");
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if file_name == "mt.rs" || file_name == "serial.rs" {
            seams.push(rel);
            continue;
        }
        // Test-only files are not part of a library build.
        if rel.ends_with("tests.rs") || rel == "parallel.rs" {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("read source");
        let file = syn::parse_file(&text).expect("parse source");
        let mut gates = Gates {
            gated: false,
            offenders: Vec::new(),
        };
        gates.visit_file(&file);
        if !gates.offenders.is_empty() {
            bad.push(format!("{rel}: {:?}", gates.offenders));
        }
    }

    assert!(
        bad.is_empty(),
        "pool code must sit behind a `feature = \"parallel\"` gate\n\
         unexpected: {bad:#?}"
    );
    assert!(
        seams.is_empty(),
        "a parallel path lives in one file: put the pool arm and the serial arm \
         in the same file as the code they serve\nfound seam files: {seams:#?}"
    );
}

/// The serial arm of a feature-dependent decision is a `#[cfg(not(feature =
/// "parallel"))]` block in the same function as the pool arm, so a reader
/// opening the function sees both answers; the split layout that hid it in a
/// whole `serial.rs` file is what the gate above forbids.
#[test]
fn serial_arm_is_a_block_in_one_function() {
    struct Arms {
        parallel: bool,
        serial: bool,
    }

    /// Record which arm a `cfg` attribute selects, ignoring test-only gates.
    fn note_arm(arms: &mut Arms, attr: &syn::Attribute) {
        if !attr.path().is_ident("cfg") {
            return;
        }
        let syn::Meta::List(list) = &attr.meta else {
            return;
        };
        let text = list.tokens.to_string();
        if !text.contains("parallel") || text.contains("test") {
            return;
        }
        if text.contains("not") {
            arms.serial = true;
        } else {
            arms.parallel = true;
        }
    }

    impl<'ast> Visit<'ast> for Arms {
        /// `#[cfg(...)] { … }` as a block statement or an expression tail.
        fn visit_expr_block(&mut self, block: &'ast syn::ExprBlock) {
            for attr in &block.attrs {
                note_arm(self, attr);
            }
            syn::visit::visit_expr_block(self, block);
        }

        /// `#[cfg(...)] let out = …;` — the arms of `fn … -> T` that return a
        /// value bind it and return it once at the end.
        fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
            if let syn::Stmt::Local(local) = stmt {
                for attr in &local.attrs {
                    note_arm(self, attr);
                }
            }
            syn::visit::visit_stmt(self, stmt);
        }
    }

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = manifest_dir.join("src");
    let mut sources = Vec::new();
    rust_sources_below(&src, &mut sources);

    // (a) A `mod` gated `not(feature = "parallel")` is the split layout under
    //     another name: the reader following the call lands in a file nobody
    //     diffs against the other arm.
    let mut gated_mods = Vec::new();
    // (b) `#[path = "…"]` on a parallel seam is the same trick with the module
    //     name unchanged.
    let mut path_seams = Vec::new();
    for path in &sources {
        let text = std::fs::read_to_string(path).expect("read source");
        let rel = path
            .strip_prefix(&src)
            .expect("source below src")
            .to_string_lossy()
            .replace('\\', "/");
        for line in text.lines() {
            let Some(value) = line.split("#[path =").nth(1) else {
                continue;
            };
            let value = value.trim().trim_matches('"');
            if value.ends_with("mt.rs") || value.ends_with("serial.rs") {
                path_seams.push(format!("{rel}: {value}"));
            }
        }
        let lines: Vec<&str> = text.lines().collect();
        for (idx, line) in lines.iter().enumerate() {
            let not_parallel = line.contains("cfg(not(feature = \"parallel\"))");
            if !not_parallel {
                continue;
            }
            let next = lines[idx + 1..]
                .iter()
                .find(|candidate| !candidate.trim_start().starts_with("#["));
            if next.is_some_and(|next| {
                next.trim_start()
                    .trim_start_matches("pub")
                    .trim_start()
                    .starts_with("mod ")
            }) {
                gated_mods.push(format!("{rel}:{}", idx + 1));
            }
        }
    }
    assert!(
        gated_mods.is_empty(),
        "the serial arm is a block in the function, not a gated module\n{gated_mods:#?}"
    );
    assert!(
        path_seams.is_empty(),
        "no `#[path]` seam for the parallel arm\n{path_seams:#?}"
    );

    // (c) The entry points that pick "pool or stream" carry both arms.
    /// The public entries whose `threads`/`cancel` arguments mean "maybe the
    /// pool": each must decide in one body, so the serial answer sits next to
    /// the pool one instead of in a second declaration further down.
    const FEATURE_DECISIONS: &[&str] = &[
        "encode_chunked_mt",
        "encode_with_filters_continue",
        "encode_with_filters_mt",
        "extract_all_parallel",
        "verify_members_parallel",
    ];
    let mut seen = Vec::new();
    for path in &sources {
        let text = std::fs::read_to_string(path).expect("read source");
        let file = syn::parse_file(&text).expect("parse source");
        for item in &file.items {
            let name = match item {
                syn::Item::Fn(item) => Some((item.sig.ident.to_string(), &item.block)),
                _ => None,
            };
            let Some((name, block)) = name else { continue };
            if !FEATURE_DECISIONS.contains(&name.as_str()) {
                continue;
            }
            let mut arms = Arms {
                parallel: false,
                serial: false,
            };
            arms.visit_block(block);
            assert!(
                arms.parallel && arms.serial,
                "`{name}` must decide in one body: one `feature = \"parallel\"` arm \
                 and one `not(...)` arm (found parallel={}, serial={})",
                arms.parallel,
                arms.serial
            );
            seen.push(name);
        }
    }
    let missing: Vec<&&str> = FEATURE_DECISIONS
        .iter()
        .filter(|name| !seen.iter().any(|seen| seen == *name))
        .collect();
    assert!(missing.is_empty(), "decision points not found: {missing:?}");
}

/// Per-call read/extract options are local plans (`DecodeSpec`/`ExtractPlan`),
/// never ambient state written into the engine or read back by format code.
#[test]
fn per_call_extract_options_stay_out_of_engine_state_and_format() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = manifest_dir.join("src");
    let mut sources = Vec::new();
    rust_sources_below(&src, &mut sources);
    let offenders: Vec<String> = sources
        .into_iter()
        .filter(|path| {
            let rel = path
                .strip_prefix(&src)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            !rel.ends_with("tests.rs") && !rel.contains("tests/")
        })
        .filter_map(|path| {
            let text = std::fs::read_to_string(&path).expect("read source");
            let ambient = text.contains(".extract_options") || text.contains("extract_options:");
            ambient.then(|| {
                path.strip_prefix(&src)
                    .unwrap_or(&path)
                    .display()
                    .to_string()
            })
        })
        .collect();
    assert!(
        offenders.is_empty(),
        "per-call extraction options must be passed as DecodeSpec/ExtractPlan, \
         not stored in ReadState or read through the engine: {offenders:?}"
    );
}

/// Cancellation flags and callback slots have one owner (`hooks/`). No other
/// module may add another `Arc<AtomicBool>` cancel field or
/// `Arc<Mutex<Option<Box<...>>>>` callback alias.
#[test]
fn cancellation_and_callback_cells_live_only_in_hooks() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = manifest_dir.join("src");
    let mut sources = Vec::new();
    rust_sources_below(&src, &mut sources);
    let offenders: Vec<String> = sources
        .into_iter()
        .filter_map(|path| {
            let rel = path
                .strip_prefix(&src)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if rel.starts_with("hooks/") || rel.ends_with("tests.rs") || rel.contains("tests/") {
                return None;
            }
            let text = std::fs::read_to_string(&path).expect("read source");
            let alias = text.contains("Arc<AtomicBool>")
                || text.contains("Arc<Mutex<Option<Box")
                || text.contains("Mutex<Option<Box");
            alias.then(|| {
                path.strip_prefix(&src)
                    .unwrap_or(&path)
                    .display()
                    .to_string()
            })
        })
        .collect();
    assert!(
        offenders.is_empty(),
        "cancellation/callback storage must go through crate::hooks: {offenders:?}"
    );
}
