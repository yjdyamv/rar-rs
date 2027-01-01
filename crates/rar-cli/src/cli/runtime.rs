//! Per-run CLI context: cancellation, timeout and accumulated diagnostics.
//!
//! Output/progress/charset sessions remain process-level for now; the
//! control-flow and exit-code state lives in this value and is passed down
//! from `main` instead of process globals.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rar_rs::{AppendOptions, ArchiveWriter, CancelToken, WriterOptions};

use crate::cli::archive_ops::{ArchiveDiagnostics, OpenPurpose, OpenRequest, OpenedArchive};

pub struct CliContext {
    pub diagnostics: ArchiveDiagnostics,
    /// Inputs and targets that must still be protected if the top-level
    /// error handler opens `-ilog` after the write plan has unwound.
    pub protected_log_paths: Vec<std::path::PathBuf>,
    /// Shared cooperative-cancellation token used by `-limt`, Ctrl-C and
    /// operations that support cancellation.
    cancel: CancelToken,
    /// Set only when the `-limt` timer fires.
    timed_out: Arc<AtomicBool>,
    /// Set only by the Ctrl-C/SIGINT handler.
    interrupted: Arc<AtomicBool>,
}

impl CliContext {
    /// Create a run context, arming the `-limt<sec>` cancellation timer once.
    pub fn new(time_limit_seconds: Option<u64>) -> Self {
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let timed_out = Arc::new(AtomicBool::new(false));
        let interrupted = Arc::new(AtomicBool::new(false));
        let cancel = CancelToken::from(cancel_flag.clone());
        if let Some(seconds) = time_limit_seconds.filter(|seconds| *seconds > 0) {
            let timer_cancel = cancel_flag;
            let timer_timed_out = timed_out.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(seconds));
                // Set the timeout marker before cancelling so a run that
                // observes the cancellation also reports exit 15, not 255.
                timer_timed_out.store(true, Ordering::SeqCst);
                timer_cancel.store(true, Ordering::SeqCst);
            });
        }
        Self {
            diagnostics: ArchiveDiagnostics::default(),
            protected_log_paths: Vec::new(),
            cancel,
            timed_out,
            interrupted,
        }
    }

    /// Install the process-wide Ctrl-C/SIGINT handler for this run.
    pub fn install_interrupt_handler(&self) -> Result<(), String> {
        crate::cli::signal::install(self.cancel.clone(), self.interrupted.clone())
    }

    /// Open an archive through the shared purpose policy and absorb its
    /// initial diagnostics into this run.
    pub fn open(
        &mut self,
        path: &std::path::Path,
        password: Option<&str>,
        purpose: OpenPurpose,
    ) -> crate::cli::error::CliResult<OpenedArchive> {
        let mut opened = match crate::cli::archive_ops::open_archive(&OpenRequest {
            path,
            password,
            cancel: Some(&self.cancel),
            purpose,
        }) {
            Ok(opened) => opened,
            Err(error) if error.exit_code() == crate::cli::error::EXIT_WRONG_PASSWORD => {
                if !crate::cli::output::silent() {
                    crate::cli::conout::print_stderr(format_args!(
                        "Incorrect password for {}\r\n",
                        path.display()
                    ));
                }
                return Err(crate::cli::error::CliError::silent(
                    crate::cli::error::EXIT_WRONG_PASSWORD,
                ));
            }
            Err(error) => return Err(error),
        };
        self.diagnostics.absorb(opened.diagnostics);
        opened.diagnostics = self.diagnostics;
        Ok(opened)
    }

    /// The shared cancellation token. It is always present so Ctrl-C can
    /// cancel every operation, even without a `-limt` deadline.
    #[allow(dead_code)] // unused by `unrar`, which rejects `-limt`
    pub fn cancel(&self) -> Option<&CancelToken> {
        Some(&self.cancel)
    }

    /// Whether the `-limt` deadline fired.
    #[allow(dead_code)] // unused by `unrar`, which rejects `-limt`
    pub fn timed_out(&self) -> bool {
        self.timed_out.load(Ordering::SeqCst)
    }

    /// Whether Ctrl-C/SIGINT asked the current run to stop.
    pub fn interrupted(&self) -> bool {
        self.interrupted.load(Ordering::SeqCst)
    }

    /// Create an archive with the context's cancellation token attached.
    #[allow(dead_code)] // unused by `unrar`, which never writes
    pub fn create_writer(
        &self,
        path: impl AsRef<std::path::Path>,
        options: WriterOptions,
    ) -> crate::cli::error::CliResult<ArchiveWriter> {
        self.create_with_prefix(path, options, None)
    }

    /// Reserve any self-extractor in the writer, before the first file and parity.
    pub fn create_with_prefix(
        &self,
        path: impl AsRef<std::path::Path>,
        options: WriterOptions,
        prefix: Option<(std::fs::File, u64)>,
    ) -> crate::cli::error::CliResult<ArchiveWriter> {
        let path = path.as_ref();
        let options = options.with_cancel(self.cancel.clone());
        match prefix {
            Some(prefix) => rar_rs::internal::staging::create_prefixed(path, options, prefix),
            None => ArchiveWriter::create_with(path, options),
        }
        .map_err(|error| {
            crate::cli::error::CliError::with_fixed_code(
                format!("Cannot create {}: {error}", path.display()),
                crate::cli::error::EXIT_CREATE,
            )
        })
    }

    /// Append to an archive with the context's cancellation token attached.
    #[allow(dead_code)] // unused by `unrar`, which never writes
    pub fn append_writer(
        &self,
        path: impl AsRef<std::path::Path>,
        options: AppendOptions,
    ) -> rar_rs::RarResult<ArchiveWriter> {
        let options = options.with_cancel(self.cancel.clone());
        ArchiveWriter::append_with(path, options)
    }

    pub fn finish_read(&self) -> crate::cli::error::CliResult<()> {
        self.diagnostics.finish_read()
    }

    pub fn finish_test(&self) -> crate::cli::error::CliResult<()> {
        self.diagnostics.finish_test()
    }
}

#[cfg(test)]
mod tests {
    use super::CliContext;

    /// `-limt<sec>` arms a timer whose token the archive operations observe.
    #[test]
    fn time_limit_flag_fires_after_the_deadline() {
        let ctx = CliContext::new(Some(0));
        assert!(!ctx.timed_out());
        let ctx = CliContext::new(Some(1));
        std::thread::sleep(std::time::Duration::from_millis(1200));
        assert!(ctx.timed_out(), "the -limt timer must set the flag");
    }

    /// The cancellation token exists even without `-limt`, and cancelling it
    /// does not make the run look timed out.
    #[test]
    fn cancel_token_is_always_present_and_distinct_from_timeout() {
        let ctx = CliContext::new(None);
        let token = ctx.cancel().expect("cancel token is always installed");
        assert!(!token.is_cancelled());
        token.cancel();
        assert!(token.is_cancelled());
        assert!(!ctx.timed_out());
        assert!(!ctx.interrupted());
    }
}
