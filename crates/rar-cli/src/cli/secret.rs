//! Reading a password from the console without echoing it.
//!
//! WinRAR's `-p` with no value prompts with an `Enter password` message and
//! also accepts the password from redirected stdin or a pipe (`rar -p
//! texts.rar *.txt < psw.txt`, Rar.txt `-p[pwd]`), so this reader does both:
//! echo is disabled only when stdin really is a terminal, and a piped or
//! redirected line is read exactly as written. Passwords are case-sensitive and
//! "Maximum password length is 127 characters. Longer passwords are truncated
//! to this length" — the same boundary `rar_rs::crypto::clamp_password`
//! enforces, so the truncation is done here as well rather than surfacing as a
//! surprise when the archive is read back.

use std::io::{self, Write};

use zeroize::{Zeroize, Zeroizing};

/// WinRAR's documented password length limit (characters, not bytes).
const MAX_PASSWORD_CHARS: usize = 127;

/// Print `prompt`, then read one password line.
///
/// `None` means stdin was closed without a line at all; the caller aborts
/// (WinRAR does the same rather than continuing with an empty password).
/// `-p-`, which disables password use, never reaches this function.
pub fn read_password(prompt: &str) -> Option<Zeroizing<String>> {
    print!("{prompt}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let read = read_secret(&mut line).ok()?;
    // A terminal echoes the newline the user typed; a pipe does not, so close
    // the prompt line here either way.
    let _ = io::stdout().write_all(b"\n");
    if read == 0 {
        return None;
    }
    let password = clamp(line.trim_end_matches(['\r', '\n']));
    // The untruncated line still holds the secret; wipe it before dropping.
    line.zeroize();
    Some(password)
}

/// Truncate to WinRAR's limit, counting characters (the format stores a
/// 127-`wchar_t` password, so a longer one would be cut at archive time anyway
/// — better to cut it where the user can still see what was accepted).
fn clamp(value: &str) -> Zeroizing<String> {
    let mut password = Zeroizing::new(String::with_capacity(
        value.len().min(4 * MAX_PASSWORD_CHARS),
    ));
    password.extend(value.chars().take(MAX_PASSWORD_CHARS));
    password
}

#[cfg(unix)]
fn read_secret(line: &mut String) -> io::Result<usize> {
    use std::os::unix::io::AsRawFd;

    let fd = io::stdin().as_raw_fd();
    // SAFETY: `fd` is stdin's valid descriptor and `termios` is plain data.
    let mut term: libc::termios = unsafe { std::mem::zeroed() };
    let is_tty = unsafe { libc::isatty(fd) } == 1;
    let restore = if is_tty && unsafe { libc::tcgetattr(fd, &mut term) } == 0 {
        let saved = term;
        let mut hidden = term;
        hidden.c_lflag &= !libc::ECHO;
        // SAFETY: `hidden` is a valid termios for this terminal.
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &hidden) };
        Some(saved)
    } else {
        None
    };
    let read = io::stdin().read_line(line);
    if let Some(saved) = restore {
        // SAFETY: restore the mode captured above.
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &saved) };
    }
    read
}

#[cfg(windows)]
fn read_secret(line: &mut String) -> io::Result<usize> {
    use windows_sys::Win32::System::Console::{
        ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
    };

    // SAFETY: console-mode calls on stdin; a non-console stdin simply fails
    // `GetConsoleMode`, and the password is then read with echo as usual
    // (which is what a redirected or piped password needs).
    let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    let mut mode = 0u32;
    let has_mode = unsafe { GetConsoleMode(handle, &mut mode) } != 0;
    if has_mode {
        unsafe { SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT) };
    }
    let read = io::stdin().read_line(line);
    if has_mode {
        unsafe { SetConsoleMode(handle, mode) };
    }
    read
}

#[cfg(test)]
mod tests {
    use super::clamp;

    #[test]
    fn a_long_password_is_truncated_to_127_characters() {
        // Multi-byte characters count as one each, like the archive side's
        // 127-`wchar_t` clamp: truncating by bytes would split a character.
        let long = "ä".repeat(200);
        let kept = clamp(&long);
        assert_eq!(kept.chars().count(), 127);
        assert!(kept.is_char_boundary(kept.len()));
        assert_eq!(clamp("secret").as_str(), "secret");
    }
}
