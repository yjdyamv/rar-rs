//! Shared cancellation, callback slots, progress tracking and member byte
//! counting used by every option surface and long-running operation.

mod cancel;
mod member_counter;
mod progress;
mod slot;

pub use cancel::CancelToken;
pub(crate) use member_counter::{MemberByteCounter, report_member_done};
pub(crate) use progress::{
    MemberProgressFn, ProgressFn, ProgressHandle, ProgressReporter, VolumeStartFn, WriteOperation,
    WriteProgressEvent,
};
pub(crate) use slot::CallbackSlot;

/// Shared callback/cancellation policy for read, extract, write and recovery
/// options. Cloning copies the callback handles, not the closures.
#[derive(Clone, Default)]
pub(crate) struct Hooks {
    pub(crate) progress: CallbackSlot<ProgressFn>,
    pub(crate) member_progress: CallbackSlot<MemberProgressFn>,
    pub(crate) volume_start: CallbackSlot<VolumeStartFn>,
    pub(crate) cancel: Option<CancelToken>,
    pub(crate) progress_total: Option<u64>,
}

impl std::fmt::Debug for Hooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hooks")
            .field("progress", &self.has_progress())
            .field("member_progress", &self.has_member_progress())
            .field("volume_start", &self.has_volume_start())
            .field("cancel", &self.has_cancel())
            .field("progress_total", &self.progress_total)
            .finish()
    }
}

impl Hooks {
    pub(crate) fn with_progress_closure(
        &mut self,
        progress: impl FnMut(u64, u64) + Send + 'static,
    ) {
        self.progress.install(Box::new(progress));
    }

    pub(crate) fn with_member_progress_closure(
        &mut self,
        progress: impl FnMut(usize, u64, u64) + Send + 'static,
    ) {
        self.member_progress.install(Box::new(progress));
    }

    pub(crate) fn with_volume_start_closure(
        &mut self,
        prompt: impl FnMut(u64) -> bool + Send + 'static,
    ) {
        self.volume_start.install(Box::new(prompt));
    }

    pub(crate) fn with_cancel_token(&mut self, cancel: impl Into<CancelToken>) {
        self.cancel = Some(cancel.into());
    }

    pub(crate) fn cancel_token(&self) -> Option<CancelToken> {
        self.cancel.clone()
    }

    pub(crate) fn has_progress(&self) -> bool {
        self.progress.is_installed()
    }

    pub(crate) fn has_member_progress(&self) -> bool {
        self.member_progress.is_installed()
    }

    pub(crate) fn has_cancel(&self) -> bool {
        self.cancel.is_some()
    }

    pub(crate) fn has_volume_start(&self) -> bool {
        self.volume_start.is_installed()
    }
}
