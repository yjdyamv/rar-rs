//! WinRAR-compatible operation progress.
//!
//! WinRAR writes its progress to **stdout**, in place, even when stdout is a
//! pipe: a member line padded to 73 columns, followed by backspace-separated
//! percentages (`0x08 52%`) and a final `  OK `, then `Done` / `All OK`.
//! Existing wrappers parse that stream, so we reproduce the shape rather than
//! inventing a protocol (see `docs/CLI.md`).
//!
//! `-idp` drops the percentages, `-idn` the member names, `-idd` the closing
//! `Done`/`All OK`; `-idq`/`-inul` silence everything. `p` and `-so` never
//! enable it, because their stdout is payload.
//!
//! The module is shared by both binaries (`rar` and `unrar`), so it lives at
//! the shared CLI library and is included like `conout`.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use crate::cli::conout::{write_stderr, write_stdout};

/// Width of a member line before the first progress backspace.
const LINE_WIDTH: usize = 73;
/// Percentage step between repaints (WinRAR uses 5).
const STEP: u64 = 5;
/// The backspace character WinRAR overwrites the percentage with.
const BS: u8 = 0x08;
const CR: u8 = 0x0d;
const LF: u8 = 0x0a;

#[derive(Debug, Clone, Copy)]
struct Config {
    enabled: bool,
    names: bool,
    percent: bool,
    terminator: bool,
    banner: bool,
    to_stderr: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            names: true,
            percent: true,
            terminator: true,
            banner: true,
            to_stderr: false,
        }
    }
}

struct Entry {
    name: String,
    started: bool,
    pct: u64,
    /// Percentages seen while another member owned the line, replayed when
    /// this member's line opens (parallel prepare interleaving).
    samples: Vec<u64>,
}

struct State {
    cfg: Config,
    label: &'static str,
    entries: Vec<Entry>,
    slot_of: HashMap<usize, usize>,
    current: Option<usize>,
    banner_done: bool,
    open: bool,
    /// A member line (even an abandoned one) was drawn in this run.
    drew: bool,
}

impl State {
    fn new() -> Self {
        Self {
            cfg: Config::default(),
            label: "",
            entries: Vec::new(),
            slot_of: HashMap::new(),
            current: None,
            banner_done: false,
            open: false,
            drew: false,
        }
    }

    fn sink(&self, bytes: &[u8]) {
        if self.cfg.to_stderr {
            write_stderr(bytes);
        } else {
            write_stdout(bytes);
        }
    }

    fn line(&self, bytes: &[u8]) {
        self.sink(bytes);
        self.sink(&[CR, LF]);
    }

    fn banner(&mut self) {
        if self.banner_done || !self.cfg.enabled || !self.cfg.banner {
            return;
        }
        self.banner_done = true;
        let mut text = String::from("\r\nRAR 7.30 CLI parity (rar-rs ");
        text.push_str(env!("CARGO_PKG_VERSION"));
        text.push_str(")   Copyright (c) 2025 librar contributors, 2026 yjdyamv\r\n\r\n");
        self.sink(text.as_bytes());
    }

    /// Close the currently open member line, if any.
    fn close_member(&mut self) {
        if !self.open {
            return;
        }
        self.open = false;
        self.current = None;
    }

    /// The member whose line may be drawn: the first one not finished yet.
    ///
    /// Compression waves prepare several members concurrently, so their
    /// per-chunk reports arrive interleaved; WinRAR's display is sequential.
    /// Only the lowest unfinished member paints, and completions (which the
    /// writer emits in catalog order) advance that cursor. The ignored
    /// reports belong to members whose turn has not come.
    fn next_open_slot(&self) -> Option<usize> {
        self.entries.iter().position(|entry| entry.pct < 100)
    }

    fn report(&mut self, slot: usize, done: u64, total: u64) {
        if !self.cfg.enabled {
            return;
        }
        let pct = done
            .saturating_mul(100)
            .checked_div(total)
            .map_or(100, |pct| pct.min(100));
        if self.entries.get(slot).is_none() {
            return;
        }
        // Compression waves prepare several members concurrently, so their
        // per-chunk reports arrive interleaved while WinRAR's display is
        // sequential. Members whose turn has not come record the samples and
        // replay them when their line starts; only the first unfinished
        // member paints right away.
        if self.next_open_slot() != Some(slot) {
            let entry = self.entries.get_mut(slot).expect("checked above");
            if self.cfg.percent
                && pct < 100
                && entry
                    .samples
                    .last()
                    .is_none_or(|last| last / STEP < pct / STEP)
            {
                entry.samples.push(pct);
            }
            return;
        }
        let (mut prev, name, started) = {
            let entry = self.entries.get(slot).expect("checked above");
            (entry.pct, entry.name.clone(), entry.started)
        };
        // A member can be completed by more than one path (the writer after
        // its last chunk, the accounting shortcut at the total); only the
        // first completion paints `  OK `.
        if started && prev == 100 && pct == 100 {
            return;
        }
        let replay: Vec<u64> = if started {
            Vec::new()
        } else {
            let entry = self.entries.get_mut(slot).expect("checked above");
            entry.started = true;
            std::mem::take(&mut entry.samples)
        };

        if !started {
            self.close_member();
            self.current = Some(slot);
            if self.cfg.names {
                // WinRAR pads `Adding`/`Updating` to 10 columns and the
                // extraction/test verbs to 12.
                let width = if self.label == "Adding" || self.label == "Updating" {
                    10
                } else {
                    12
                };
                let label = format!("{:<width$}", self.label, width = width);
                let mut head = format!("{label}{name}");
                let width = head.chars().count();
                if width < LINE_WIDTH {
                    head.extend(std::iter::repeat_n(' ', LINE_WIDTH - width));
                }
                self.sink(head.as_bytes());
            }
            self.open = true;
            for sample in replay {
                if self.cfg.percent {
                    self.percent(sample);
                }
                prev = sample;
            }
        } else if self.current != Some(slot) {
            self.close_member();
            self.current = Some(slot);
            self.open = true;
        }

        if !self.cfg.percent {
            if pct == 100 {
                self.ok();
            }
        } else if pct == 100 {
            if pct / STEP > prev / STEP {
                self.percent(pct);
            }
            self.ok();
        } else if pct / STEP > prev / STEP {
            self.percent(pct);
        }
        if let Some(entry) = self.entries.get_mut(slot) {
            entry.pct = pct;
        }
    }

    fn percent(&self, pct: u64) {
        let mut buf = vec![BS; 4];
        let text = format!("{pct:>3}%");
        buf.extend_from_slice(text.as_bytes());
        self.sink(&buf);
    }

    /// Finish the current member line with WinRAR's `  OK ` and a CRLF.
    fn ok(&mut self) {
        let mut buf = vec![BS; 5];
        buf.extend_from_slice(b"  OK ");
        buf.push(CR);
        buf.push(LF);
        self.sink(&buf);
        self.open = false;
        self.current = None;
    }

    fn finish(&mut self, terminator: &'static str, success: bool) {
        if !self.cfg.enabled {
            return;
        }
        if self.open {
            self.close_member();
            self.sink(&[CR, LF]);
        }
        if success && self.cfg.terminator {
            let text = terminator.to_string();
            self.line(text.as_bytes());
        }
    }
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| Mutex::new(State::new()))
}

/// The state lock, recovering from a poisoned mutex.
///
/// A callback panic while the state is held would otherwise poison it and
/// turn every later progress call into a second panic, aborting a write or
/// extraction that is otherwise healthy.
fn lock_state() -> std::sync::MutexGuard<'static, State> {
    state()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Closes an open member line when an operation returns early through `?`.
///
/// Success paths disarm the guard and call [`finish`] themselves (they know
/// whether the terminator should be printed); every other exit, including a
/// propagated error, leaves an unterminated line without this.
pub struct FinishGuard {
    terminator: &'static str,
    armed: bool,
}

impl FinishGuard {
    pub fn new(terminator: &'static str) -> Self {
        Self {
            terminator,
            armed: true,
        }
    }

    pub fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for FinishGuard {
    fn drop(&mut self) {
        if self.armed {
            finish(self.terminator, false);
        }
    }
}

/// Configure the display from the parsed `-id` switches.
pub fn configure(id_flags: &[String], quiet: bool, silent: bool, err: bool) {
    let has = |flag: &str| id_flags.iter().any(|value| value == flag);
    let enabled = !quiet && !silent;
    let mut guard = lock_state();
    guard.cfg = Config {
        enabled,
        // `-idn` hides names, `-idp` hides percentages, `-idd` hides Done.
        names: enabled && !has("n"),
        percent: enabled && !has("p"),
        terminator: enabled && !has("d"),
        // `-idc` drops the banner, like WinRAR.
        banner: enabled && !has("c"),
        to_stderr: err,
    };
}

/// Whether the display is active for this invocation.
pub fn enabled() -> bool {
    lock_state().cfg.enabled
}

/// Print the banner and the operation line (`Creating archive x.rar`).
/// Print the banner ahead of any per-archive output, like the official
/// tool does even when the first archive turns out to be unreadable.
pub fn banner() {
    let mut guard = lock_state();
    guard.banner();
}

/// Print a member line that stops at 100% without the final `  OK ` — what
/// official tools leave behind when the next volume is missing.
pub fn abandon_member(name: &str) {
    let mut guard = lock_state();
    if !guard.cfg.enabled {
        return;
    }
    if guard.cfg.names {
        let width = match guard.label {
            "Extracting" | "Testing" => 12,
            _ => 10,
        };
        let mut bytes = format!("{:<width$}{name}", guard.label).into_bytes();
        bytes.resize(LINE_WIDTH.max(bytes.len()), b' ');
        guard.open = true;
        guard.sink(&bytes);
    }
    if guard.cfg.percent {
        guard.sink(&[BS, BS, BS, BS]);
        guard.sink(b"100%");
    }
    guard.sink(&[CR, LF]);
    guard.open = false;
    guard.drew = true;
}

/// Draw the next unfinished member as stopped at 100% without `  OK `, e.g.
/// the member that triggered a `-limd` refusal.
pub fn abandon_next_member() {
    let guard = lock_state();
    if !guard.cfg.enabled {
        return;
    }
    let Some(slot) = guard.entries.iter().position(|entry| entry.pct < 100) else {
        return;
    };
    let name = guard.entries[slot].name.clone();
    drop(guard);
    abandon_member(&name);
}

/// Print `Program aborted` with WinRAR's CRLF line ending, honoring quiet
/// mode and `-ierr`.
pub fn program_aborted() {
    if crate::cli::output::quiet() {
        return;
    }
    let bytes = b"Program aborted\r\n";
    if crate::cli::output::ERR.load(std::sync::atomic::Ordering::Relaxed) {
        crate::cli::conout::write_stderr(bytes);
    } else {
        crate::cli::conout::write_stdout(bytes);
    }
}

/// True once any member line of the current operation has been drawn.
pub fn any_member_started() -> bool {
    let guard = lock_state();
    guard.drew || guard.open || guard.entries.iter().any(|entry| entry.started)
}

pub fn begin(label: &'static str, operation: &str) {
    let mut guard = lock_state();
    if !guard.cfg.enabled {
        return;
    }
    guard.banner();
    guard.label = label;
    let line = operation.to_string();
    guard.line(line.as_bytes());
    // WinRAR leaves an empty line between the operation and the first member.
    guard.line(b"");
}

/// Install the members that may be reported, keyed by the index the writer or
/// extractor uses in its callback.
/// `-vp`: wait for Enter before the next volume starts. WinRAR only really
/// prompts on a console; a piped stdin keeps going, so non-interactive runs
/// (and `-idq`) are unaffected.
/// Shape of the panel `-vp` draws, shared with [`crate::cli::progress::finish`] so
/// a cancellation still terminates the member line.
static ASK_EVERY_VOLUME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Exit code to use after a `-vp` answer cancelled the set: 255 for `n`/`q`,
/// 12 for a closed stdin (WinRAR's `Read error in the file stdin`).
pub fn volume_abort_code() -> Option<i32> {
    match ABORT_KIND.load(std::sync::atomic::Ordering::Relaxed) {
        1 => Some(255),
        2 => Some(crate::cli::error::EXIT_PASSWORD_REQUIRED),
        _ => None,
    }
}

/// Ask before starting volume `number` like WinRAR's
/// `Create next volume? [Y]es, [N]o, [A]ll ` prompt.
///
/// The official console reads an answer only when stdin is a console; a pipe
/// keeps creating volumes (measured on 6.23 and 7.30), which is what
/// `interactive()` already encodes. `n`/`q` cancel the set, `a` answers all
/// remaining volumes at once, anything else (including an empty line) is a
/// `y`.
pub fn pause_before_volume(_number: u64) -> bool {
    if crate::cli::output::quiet()
        || !crate::cli::output::interactive()
        || !ASK_EVERY_VOLUME.load(std::sync::atomic::Ordering::Relaxed)
    {
        return true;
    }
    crate::cli::conout::print_stdout(format_args!("\r\nCreate next volume? [Y]es, [N]o, [A]ll "));
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line);
    match read {
        Ok(0) => {
            crate::cli::conout::println_stdout(format_args!(""));
            crate::info!("Read error in the file stdin");
            ABORT_KIND.store(2, std::sync::atomic::Ordering::Relaxed);
            false
        }
        Err(_) => {
            ABORT_KIND.store(2, std::sync::atomic::Ordering::Relaxed);
            false
        }
        Ok(_) => match line.trim().to_ascii_lowercase().as_str() {
            "n" | "no" | "q" | "quit" => {
                ABORT_KIND.store(1, std::sync::atomic::Ordering::Relaxed);
                false
            }
            "a" | "all" => {
                ASK_EVERY_VOLUME.store(false, std::sync::atomic::Ordering::Relaxed);
                true
            }
            _ => true,
        },
    }
}

/// 0 = none, 1 = answered `n`/`q`, 2 = stdin read failure.
static ABORT_KIND: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn set_members(members: Vec<(usize, String)>) {
    let mut guard = lock_state();
    guard.entries.clear();
    guard.slot_of.clear();
    for (slot, (key, name)) in members.into_iter().enumerate() {
        guard.slot_of.insert(key, slot);
        guard.entries.push(Entry {
            name,
            started: false,
            pct: 0,
            samples: Vec::new(),
        });
    }
}

/// Report in-flight bytes for one member, as
/// `(catalog/batch index, bytes_done, member_total)`.
///
/// The final byte arrives before the member's CRC is checked, so this only
/// paints percentages: it never marks the member finished (that would print
/// `  OK ` for data that then fails verification). [`member_finished`] closes
/// the line once the library reports the decode succeeded.
pub fn member_bytes(index: usize, done: u64, total: u64) {
    let mut guard = lock_state();
    let Some(slot) = guard.slot_of.get(&index).copied() else {
        return;
    };
    let done = if total == 0 {
        done
    } else {
        done.min(total.saturating_sub(1))
    };
    guard.report(slot, done, total);
}

/// Writer callback: unlike extraction, the writer's reports are complete in
/// themselves — the library announces a member's total (its completion
/// signal) only once the member is written, so reaching the total here means
/// the line can close.
pub fn member_progress(index: usize, done: u64, total: u64) {
    if total == 0 || done >= total {
        let mut guard = lock_state();
        let Some(slot) = guard.slot_of.get(&index).copied() else {
            return;
        };
        guard.report(slot, 1, 1);
    } else {
        member_bytes(index, done, total);
    }
}

/// Report that the next not-yet-finished member finished successfully (the
/// library's per-member completion callback carries sizes but no index).
pub fn member_finished(size: u64) {
    let mut guard = lock_state();
    let Some(slot) = guard.entries.iter().position(|entry| entry.pct < 100) else {
        return;
    };
    let unit = size.max(1);
    guard.report(slot, unit, unit);
}

/// Finish the operation: close the line, then print `Done` or `All OK`.
pub fn finish(terminator: &'static str, success: bool) {
    let mut guard = lock_state();
    guard.finish(terminator, success);
}
