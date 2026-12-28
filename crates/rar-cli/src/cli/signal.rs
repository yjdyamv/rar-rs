//! Console interrupt handling (Ctrl-C / SIGINT).
//!
//! The handler only flips atomics: it marks the run as interrupted and
//! cancels the shared [`CancelToken`]. Archive operations observe the token
//! at their next checkpoint, unwind normally, and let staging files be
//! removed by their existing cleanup paths instead of leaving temporaries
//! behind.

use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, OnceLock};

use rar_rs::CancelToken;

struct SignalState {
    cancel: CancelToken,
    interrupted: Arc<AtomicBool>,
}

/// Latest state installed by `rar`/`unrar`.
///
/// Previous values are intentionally leaked: a console handler thread can
/// be reading the pointer concurrently with a (test-only) reinstall, and a
/// leaked box is valid for the rest of the process lifetime.
static STATE: AtomicPtr<SignalState> = AtomicPtr::new(std::ptr::null_mut());

/// Whether the platform handler was installed successfully.
static INSTALLED: OnceLock<Result<(), String>> = OnceLock::new();

fn set_state(cancel: CancelToken, interrupted: Arc<AtomicBool>) {
    let state = Box::into_raw(Box::new(SignalState {
        cancel,
        interrupted,
    }));
    let _ = STATE.swap(state, Ordering::SeqCst);
}

/// Request cooperative cancellation from a signal/console handler.
///
/// Only atomic operations are used, so this is safe to call from an OS
/// signal handler.
fn request_cancel() {
    let state = STATE.load(Ordering::SeqCst);
    if state.is_null() {
        return;
    }
    // SAFETY: every pointer stored in `STATE` comes from `Box::into_raw`,
    // is never freed, and is valid for the process lifetime.
    let state = unsafe { &*state };
    state.interrupted.store(true, Ordering::Release);
    state.cancel.cancel();
}

/// Whether the installed handler has observed Ctrl-C/SIGINT in this
/// process.
pub fn was_interrupted() -> bool {
    let state = STATE.load(Ordering::SeqCst);
    if state.is_null() {
        return false;
    }
    // SAFETY: every pointer stored in `STATE` comes from `Box::into_raw` and
    // is valid for the process lifetime.
    let state = unsafe { &*state };
    state.interrupted.load(Ordering::Acquire)
}

/// Install a process-wide Ctrl-C/SIGINT handler that cancels `cancel` and
/// sets `interrupted`. Safe to call more than once; the platform handler is
/// installed once and later calls only replace the shared state.
pub fn install(cancel: CancelToken, interrupted: Arc<AtomicBool>) -> Result<(), String> {
    // Install the state before the handler: a signal arriving right after
    // the OS handler is registered must already find a valid token.
    set_state(cancel, interrupted);
    INSTALLED.get_or_init(install_platform).clone()
}

#[cfg(windows)]
fn install_platform() -> Result<(), String> {
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, PHANDLER_ROUTINE, SetConsoleCtrlHandler,
    };

    unsafe extern "system" fn handler(ctrl_type: u32) -> i32 {
        match ctrl_type {
            CTRL_C_EVENT | CTRL_BREAK_EVENT => {
                request_cancel();
                1
            }
            _ => 0,
        }
    }

    let handler: PHANDLER_ROUTINE = Some(handler);
    // SAFETY: `handler` has the required signature and stays valid for the
    // process lifetime; `add = 1` registers it.
    let ok = unsafe { SetConsoleCtrlHandler(handler, 1) };
    if ok != 0 {
        Ok(())
    } else {
        Err(format!(
            "cannot install Ctrl-C handler: {}",
            std::io::Error::last_os_error()
        ))
    }
}

#[cfg(unix)]
fn install_platform() -> Result<(), String> {
    extern "C" fn handler(_signal: libc::c_int) {
        request_cancel();
    }

    let handler = handler as *const () as usize as libc::sighandler_t;
    // SAFETY: `libc::signal` installs a plain C signal handler; `handler`
    // only touches atomics and lives for the process lifetime.
    let previous = unsafe { libc::signal(libc::SIGINT, handler) };
    if previous == libc::SIG_ERR {
        Err(format!(
            "cannot install SIGINT handler: {}",
            std::io::Error::last_os_error()
        ))
    } else {
        Ok(())
    }
}

#[cfg(not(any(windows, unix)))]
fn install_platform() -> Result<(), String> {
    Err("Ctrl-C handling is not supported on this platform".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_cancel_sets_the_installed_token_and_flag() {
        let token = CancelToken::new();
        let interrupted = Arc::new(AtomicBool::new(false));
        set_state(token.clone(), interrupted.clone());

        request_cancel();

        assert!(token.is_cancelled());
        assert!(interrupted.load(Ordering::Acquire));
        assert!(was_interrupted());
    }
}
