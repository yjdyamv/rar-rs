//! Per-run CLI context: cancellation timeout and accumulated diagnostics.
//!
//! Output/progress/charset sessions remain process-level for now; the
//! control-flow and exit-code state lives in this value and is passed down
//! from `main` instead of process globals.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rar_rs::{AppendOptions, ArchiveWriter, CancelToken, WriterOptions};

use crate::ops::{ArchiveDiagnostics, OpenPurpose, OpenRequest, OpenedArchive};

pub(crate) struct CliContext {
    pub(crate) diagnostics: ArchiveDiagnostics,
    time_limit: Option<CancelToken>,
}

impl CliContext {
    /// Create a run context, arming the `-limt<sec>` cancellation timer once.
    pub(crate) fn new(time_limit_seconds: Option<u64>) -> Self {
        let time_limit = time_limit_seconds
            .filter(|seconds| *seconds > 0)
            .map(|seconds| {
                let flag = Arc::new(AtomicBool::new(false));
                let timer_flag = flag.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(seconds));
                    timer_flag.store(true, Ordering::Relaxed);
                });
                CancelToken::from(flag)
            });
        Self {
            diagnostics: ArchiveDiagnostics::default(),
            time_limit,
        }
    }

    /// Open an archive through the shared purpose policy and absorb its
    /// initial diagnostics into this run.
    pub(crate) fn open(
        &mut self,
        path: &std::path::Path,
        password: Option<&str>,
        purpose: OpenPurpose,
    ) -> crate::error::CliResult<OpenedArchive> {
        let mut opened = crate::ops::open_archive(&OpenRequest {
            path,
            password,
            cancel: self.time_limit.as_ref(),
            purpose,
        })?;
        self.diagnostics.absorb(opened.diagnostics);
        opened.diagnostics = self.diagnostics;
        Ok(opened)
    }

    /// The `-limt` cancellation token, when a deadline was requested.
    #[allow(dead_code)] // unused by `unrar`, which rejects `-limt`
    pub(crate) fn cancel(&self) -> Option<&CancelToken> {
        self.time_limit.as_ref()
    }

    /// Whether the `-limt` deadline fired.
    #[allow(dead_code)] // unused by `unrar`, which rejects `-limt`
    pub(crate) fn timed_out(&self) -> bool {
        self.time_limit
            .as_ref()
            .is_some_and(CancelToken::is_cancelled)
    }

    /// Create an archive with the context's timeout attached.
    #[allow(dead_code)] // unused by `unrar`, which never writes
    pub(crate) fn create_writer(
        &self,
        path: impl AsRef<std::path::Path>,
        mut options: WriterOptions,
    ) -> rar_rs::RarResult<ArchiveWriter> {
        if let Some(token) = &self.time_limit {
            options = options.with_cancel(token.clone());
        }
        ArchiveWriter::create_with(path, options)
    }

    /// Append to an archive with the context's timeout attached.
    #[allow(dead_code)] // unused by `unrar`, which never writes
    pub(crate) fn append_writer(
        &self,
        path: impl AsRef<std::path::Path>,
        mut options: AppendOptions,
    ) -> rar_rs::RarResult<ArchiveWriter> {
        if let Some(token) = &self.time_limit {
            options = options.with_cancel(token.clone());
        }
        ArchiveWriter::append_with(path, options)
    }

    pub(crate) fn finish_read(&self) -> crate::error::CliResult<()> {
        self.diagnostics.finish_read()
    }

    pub(crate) fn finish_test(&self) -> crate::error::CliResult<()> {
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
}
