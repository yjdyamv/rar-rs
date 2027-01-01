//! Volume sizes, prompts, missing volumes and streaming output.

use crate::support::{RAR_CLI, make_temp_dir};

#[test]
fn pause_volumes_prompts_only_on_a_console_between_volumes() {
    let dir = make_temp_dir();
    let big = dir.path().join("big.bin");
    let mut bytes = Vec::with_capacity(200_000);
    for index in 0..200_000u32 {
        bytes.push((index.wrapping_mul(31) >> 3) as u8);
    }
    std::fs::write(&big, &bytes).unwrap();
    let run = |name: &str, force: bool, answers: &[u8]| {
        use std::io::Write;
        let mut cmd = std::process::Command::new(RAR_CLI);
        cmd.args(["a", "-y", "-vp", "-m0", "-v60k", name, "big.bin"])
            .current_dir(dir.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if force {
            cmd.env("RAR_RS_FORCE_PROMPT", "1");
        } else {
            cmd.env_remove("RAR_RS_FORCE_PROMPT");
        }
        let mut child = cmd.spawn().unwrap();
        child.stdin.as_mut().unwrap().write_all(answers).unwrap();
        drop(child.stdin.take());
        child.wait_with_output().unwrap()
    };

    // Piped stdin is not a console: volumes are created without a pause.
    let out = run("quiet.rar", false, b"\n\n\n\n\n");
    assert!(out.status.success(), "{out:?}");
    let volumes = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("quiet.part")
        })
        .count();
    assert!(volumes > 1, "expected a volume set");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("Create next volume? "), "{stdout}");

    // With the console prompt forced on, one prompt per volume after the first.
    let out = run("loud.rar", true, b"\n\n\n\n\n");
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout
            .matches("Create next volume? [Y]es, [N]o, [A]ll")
            .count(),
        volumes - 1
    );
}

#[test]
fn pause_volumes_answers_cancel_all_and_eof_like_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("big.bin"), vec![9u8; 200_000]).unwrap();
    let run = |name: &str, answers: &[u8], close_stdin: bool| {
        use std::io::Write;
        let mut cmd = std::process::Command::new(RAR_CLI);
        cmd.args(["a", "-y", "-vp", "-m0", "-v60k", name, "big.bin"])
            .current_dir(dir.path())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .env("RAR_RS_FORCE_PROMPT", "1");
        let mut child = cmd.spawn().unwrap();
        if !close_stdin {
            child.stdin.as_mut().unwrap().write_all(answers).unwrap();
        }
        drop(child.stdin.take());
        child.wait_with_output().unwrap()
    };

    let out = run("cancel.rar", b"n\n", false);
    assert_eq!(out.status.code(), Some(255), "{out:?}");

    let out = run("all.rar", b"a\n", false);
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout.matches("Create next volume? ").count(),
        1,
        "{stdout}"
    );

    let out = run("eof.rar", b"", true);
    assert_eq!(out.status.code(), Some(12), "{out:?}");
}

#[test]
fn missing_volume_is_reported_on_test_and_extract() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("big.bin"), vec![0x5au8; 200_000]).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-m0", "-v60k", "mv.rar", "big.bin"])
        .status()
        .unwrap();
    assert!(status.success(), "create: {status:?}");
    let parts: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("mv.part")
        })
        .collect();
    assert!(parts.len() > 1, "expected volumes, got {parts:?}");
    std::fs::remove_file(dir.path().join("mv.part2.rar")).unwrap();

    for command in ["t", "x"] {
        let output = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args([command, "-idq", "-y", "mv.part1.rar", "out/"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(6), "{command}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("Cannot find volume mv.part2.rar"),
            "{command}: {stderr}"
        );
    }

    let listed = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["l", "-idq", "mv.part1.rar"])
        .status()
        .unwrap();
    assert!(listed.success(), "l must still list: {listed:?}");
}

#[test]
fn missing_legacy_volume_names_the_member_and_exits_6() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("big.bin"), vec![0x33u8; 120_000]).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-ma4", "-m0", "-v40k", "lv.rar", "big.bin"])
        .status()
        .unwrap();
    assert!(status.success(), "create: {status:?}");
    std::fs::remove_file(dir.path().join("lv.part2.rar")).unwrap();

    for command in ["t", "x"] {
        let output = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args([command, "-idq", "-y", "lv.part1.rar", "out/"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(6), "{command}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("Cannot find volume lv.part2.rar"),
            "{command}: {stderr}"
        );
        assert!(
            stderr.contains("big.bin              - checksum error"),
            "{command}: {stderr}"
        );
    }
}

#[test]
fn closing_the_stdout_pipe_ends_p_with_success() {
    use std::io::Read;

    let dir = make_temp_dir();
    std::fs::write(dir.path().join("big.bin"), vec![0x7eu8; 200_000]).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-m0", "pipe.rar", "big.bin"])
        .status()
        .unwrap();
    assert!(status.success(), "create: {status:?}");

    let mut child = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["p", "-idq", "pipe.rar"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut first = [0u8; 10];
    stdout.read_exact(&mut first).unwrap();
    drop(stdout); // closing the pipe is what `| head` does

    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(
        output.stderr.is_empty(),
        "broken pipe must stay quiet: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn missing_rar5_volume_names_the_member_like_winrar() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("big.bin"), vec![0x5au8; 60_000]).unwrap();
    let status = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-m0", "-v20k", "mv.rar", "big.bin"])
        .status()
        .unwrap();
    assert!(status.success(), "create: {status:?}");
    std::fs::remove_file(dir.path().join("mv.part2.rar")).unwrap();

    let output = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["t", "-idq", "mv.part1.rar"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(6), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
    assert!(
        stderr.contains("Cannot find volume")
            && stderr.contains("mv.part2.rar")
            && stderr.contains("big.bin")
            && stderr.contains("- checksum error"),
        "unexpected diagnostics: {stderr:?}"
    );
}

#[test]
fn printing_a_complete_volume_set_succeeds() {
    let dir = make_temp_dir();
    let payload: Vec<u8> = (0..50_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(dir.path().join("big.bin"), &payload).unwrap();
    for (name, format) in [("r5.rar", &[][..]), ("r4.rar", &["-ma4"][..])] {
        let status = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(["a", "-idq", "-m0", "-v20k"])
            .args(format)
            .args([name, "big.bin"])
            .status()
            .unwrap();
        assert!(status.success(), "create {name}: {status:?}");
        // A complete set also has no file after its last part; that must not be
        // mistaken for the missing volume the `p` report is about.
        let printed = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(["p", "-idq", &name.replace(".rar", ".part1.rar")])
            .output()
            .unwrap();
        assert_eq!(printed.status.code(), Some(0), "{name}: {printed:?}");
        assert_eq!(printed.stdout, payload, "{name}: payload mismatch");
        assert!(
            printed.stderr.is_empty(),
            "{name}: unexpected diagnostics {:?}",
            String::from_utf8_lossy(&printed.stderr)
        );
    }
}

#[test]
fn printed_missing_volume_reports_once_and_exits_6() {
    let dir = make_temp_dir();
    std::fs::write(dir.path().join("big.bin"), vec![0x33u8; 60_000]).unwrap();
    for name in ["s1.rar", "s2.rar"] {
        let status = std::process::Command::new(RAR_CLI)
            .current_dir(dir.path())
            .args(["a", "-idq", "-m0", "-v20k", name, "big.bin"])
            .status()
            .unwrap();
        assert!(status.success(), "create {name}: {status:?}");
        std::fs::remove_file(
            dir.path()
                .join(name.replace("s1", "s1.part2").replace("s2", "s2.part2")),
        )
        .unwrap();
    }

    let masked = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["t", "-idq", "*.part1.rar"])
        .output()
        .unwrap();
    assert_eq!(masked.status.code(), Some(6), "{masked:?}");
    let stderr = String::from_utf8_lossy(&masked.stderr);
    assert_eq!(
        stderr.matches("\r\n\r\n").count(),
        0,
        "one blank line only: {stderr:?}"
    );
    assert_eq!(
        stderr.matches("Cannot find volume").count(),
        2,
        "{stderr:?}"
    );

    let printed = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["p", "-idq", "s1.part1.rar"])
        .output()
        .unwrap();
    assert_eq!(printed.status.code(), Some(6), "{printed:?}");
    // Official `p` streams what the present volumes still hold and then reports
    // the missing part: the salvaged catalog publishes the truncated member
    // with the chunks of volume 1, so its payload belongs on stdout.
    assert!(
        !printed.stdout.is_empty() && printed.stdout.len() < 60_000,
        "expected the readable prefix, got {} bytes",
        printed.stdout.len()
    );
    assert!(
        printed.stdout.iter().all(|&byte| byte == 0x33),
        "prefix must be the member's stored bytes"
    );
    let stderr = String::from_utf8_lossy(&printed.stderr).replace("\r\n", "\n");
    assert!(
        stderr.contains("Cannot find volume") && stderr.contains("s1.part2.rar"),
        "{stderr:?}"
    );
    assert!(
        stderr.contains("big.bin              - checksum error"),
        "{stderr:?}"
    );
}

#[test]
fn repeated_volume_sizes_size_the_first_volumes_individually() {
    let dir = make_temp_dir();
    let mut data = vec![0u8; 60_000];
    let mut seed = 0x1234_5678u32;
    for byte in &mut data {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        *byte = (seed >> 16) as u8;
    }
    std::fs::write(dir.path().join("big.bin"), &data).unwrap();
    let output = std::process::Command::new(RAR_CLI)
        .current_dir(dir.path())
        .args(["a", "-idq", "-m0", "-v5k", "-v10k", "sched.rar", "big.bin"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let mut volumes: Vec<(u32, u64)> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy().to_string();
            let number: u32 = name
                .strip_prefix("sched.part")?
                .strip_suffix(".rar")?
                .parse()
                .ok()?;
            Some((number, entry.metadata().unwrap().len()))
        })
        .collect();
    volumes.sort_unstable();
    assert!(volumes.len() >= 3, "{volumes:?}");
    assert!(
        volumes[0].1 <= 5 * 1024,
        "first volume takes the first -v: {volumes:?}"
    );
    assert!(
        volumes[1].1 > 5 * 1024 && volumes[1].1 <= 10 * 1024,
        "later volumes take the last -v: {volumes:?}"
    );
    assert!(
        volumes[2..].iter().all(|(_, len)| *len <= 10 * 1024),
        "{volumes:?}"
    );
}
