use std::path::Path;

use super::*;

/// The `/tmp/mtx` probe tree from the official 7.30 measurements:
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
