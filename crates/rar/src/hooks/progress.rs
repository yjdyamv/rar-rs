//! Progress callback types and the aggregated write-progress tracker.
//!
//! The event and reporter types are adapted from the `rars` project
//! (Apache-2.0, `write_progress.rs` at `v0.4.5`); see NOTICE and
//! THIRD_PARTY_LICENSES.md.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

/// Whole-operation progress callback: `(bytes_done, bytes_total)`.
pub(crate) type ProgressFn = dyn FnMut(u64, u64) + Send;

/// Per-member progress callback: `(member_index, bytes_done, member_total)`.
pub(crate) type MemberProgressFn = dyn FnMut(usize, u64, u64) + Send;

/// Volume-start prompt callback: `(next_volume_number) -> continue?`.
pub(crate) type VolumeStartFn = dyn FnMut(u64) -> bool + Send;

/// A high-level archive-writing operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum WriteOperation {
    /// Building a RAR 5 recovery record.
    Recovery,
}

/// Progress reported by archive writers.
///
/// Callbacks can be invoked concurrently when parallel compression is enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum WriteProgressEvent {
    /// An operation has started.
    OperationStarted {
        operation: WriteOperation,
        total_bytes: Option<u64>,
        total_entries: Option<usize>,
        pass: usize,
    },
    /// Absolute progress within the current operation or pass.
    Advanced {
        operation: WriteOperation,
        completed_bytes: u64,
        total_bytes: u64,
        pass: usize,
    },
    /// An operation has finished.
    OperationFinished {
        operation: WriteOperation,
        total_bytes: Option<u64>,
        total_entries: Option<usize>,
        pass: usize,
    },
}

/// Receives archive-writing progress events.
///
/// Reporting is one-way: the write pipeline never asks the sink whether to
/// keep going. Cancellation travels on its own token.
pub(crate) trait WriteProgress: Send + Sync {
    fn report(&self, event: WriteProgressEvent);
}

impl<F> WriteProgress for F
where
    F: Fn(WriteProgressEvent) + Send + Sync,
{
    fn report(&self, event: WriteProgressEvent) {
        self(event);
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ProgressReporter<'a>(pub(crate) &'a dyn WriteProgress);

impl std::fmt::Debug for ProgressReporter<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProgressReporter(..)")
    }
}

impl ProgressReporter<'_> {
    pub(crate) fn report(self, event: WriteProgressEvent) {
        self.0.report(event);
    }
}

/// Aggregates per-member progress into a single monotonic, operation-global
/// stream for the user callback.
pub(crate) struct ProgressTracker {
    callback: Option<Box<ProgressFn>>,
    member_callback: Option<Box<MemberProgressFn>>,
    total: u64,
    /// A caller-supplied denominator wins over the automatic batch sum.
    total_fixed: bool,
    committed: u64,
    per_member: std::collections::HashMap<usize, u64>,
    /// Members whose completion was already announced.
    completed: std::collections::HashSet<usize>,
}

impl ProgressTracker {
    pub(crate) fn new(callback: Option<Box<ProgressFn>>) -> Self {
        Self {
            callback,
            member_callback: None,
            total: 0,
            total_fixed: false,
            committed: 0,
            per_member: std::collections::HashMap::new(),
            completed: std::collections::HashSet::new(),
        }
    }

    pub(crate) fn set_member_callback(&mut self, callback: Option<Box<MemberProgressFn>>) {
        self.member_callback = callback;
    }

    pub(crate) fn take_member_callback(&mut self) -> Option<Box<MemberProgressFn>> {
        self.member_callback.take()
    }

    /// Mark a member as finished: the display sees its exact total once.
    pub(crate) fn complete(&mut self, member: usize, member_total: u64) {
        if !self.completed.insert(member) {
            return;
        }
        self.invoke_member(member, member_total, member_total);
    }

    fn invoke_member(&mut self, member: usize, done: u64, member_total: u64) {
        if let Some(cb) = self.member_callback.as_mut() {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                cb(member, done, member_total);
            }));
        }
    }

    /// Set the operation-wide total from outside the batch loop.
    pub(crate) fn set_total(&mut self, total: u64) {
        self.total = total;
        self.total_fixed = true;
    }

    /// Set the operation-wide total to the batch's summed member sizes.
    pub(crate) fn set_batch_total(&mut self, total: u64) {
        if !self.total_fixed {
            self.total = total;
        }
    }

    /// Report `done` bytes of member `member`.
    pub(crate) fn report(&mut self, member: usize, done: u64, member_total: u64) {
        if done != 0 && done < member_total {
            self.invoke_member(member, done, member_total);
        }
        if self.total == 0 {
            self.total = member_total;
        }
        let prev = self.per_member.get(&member).copied().unwrap_or(0);
        let delta = done.saturating_sub(prev);
        if delta == 0 {
            return;
        }
        self.per_member.insert(member, done);
        self.committed = self.committed.saturating_add(delta);
        if let Some(cb) = self.callback.as_mut() {
            let committed = self.committed.min(self.total);
            let total = self.total;
            let _ = catch_unwind(AssertUnwindSafe(|| {
                cb(committed, total);
            }));
        }
    }
}

/// Cloneable handle to the shared [`ProgressTracker`].
///
/// All locking, poison recovery and callback invocation live behind this
/// handle; format and archive code never touches the mutex directly.
#[derive(Clone)]
pub(crate) struct ProgressHandle {
    inner: Arc<Mutex<ProgressTracker>>,
}

impl ProgressHandle {
    pub(crate) fn new(callback: Option<Box<ProgressFn>>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ProgressTracker::new(callback))),
        }
    }

    fn with_tracker<R>(&self, run: impl FnOnce(&mut ProgressTracker) -> R) -> R {
        let mut tracker = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        run(&mut tracker)
    }

    pub(crate) fn set_total(&self, total: u64) {
        self.with_tracker(|tracker| tracker.set_total(total));
    }

    pub(crate) fn set_batch_total(&self, total: u64) {
        self.with_tracker(|tracker| tracker.set_batch_total(total));
    }

    pub(crate) fn set_member_callback(&self, callback: Option<Box<MemberProgressFn>>) {
        self.with_tracker(|tracker| tracker.set_member_callback(callback));
    }

    pub(crate) fn take_member_callback(&self) -> Option<Box<MemberProgressFn>> {
        self.with_tracker(|tracker| tracker.take_member_callback())
    }

    pub(crate) fn report(&self, member: usize, done: u64, member_total: u64) {
        self.with_tracker(|tracker| tracker.report(member, done, member_total));
    }

    pub(crate) fn complete(&self, member: usize, member_total: u64) {
        self.with_tracker(|tracker| tracker.complete(member, member_total));
    }
}

#[cfg(test)]
mod tests {
    use super::ProgressHandle;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn panicking_callback_does_not_escape_or_stop_progress() {
        let mut tracker =
            super::ProgressTracker::new(Some(Box::new(|_, _| panic!("user callback"))));
        tracker.report(0, 10, 10);
        tracker.report(0, 20, 20);
        assert_eq!(tracker.committed, 20);
    }

    #[test]
    fn panicking_callback_does_not_poison_later_reports() {
        let panic_once = Arc::new(AtomicBool::new(true));
        let calls = Arc::new(AtomicUsize::new(0));
        let (panic_flag, call_count) = (panic_once.clone(), calls.clone());
        let handle = ProgressHandle::new(Some(Box::new(move |_, _| {
            if panic_flag.swap(false, Ordering::SeqCst) {
                panic!("user callback");
            }
            call_count.fetch_add(1, Ordering::SeqCst);
        })));
        handle.report(0, 5, 10);
        handle.report(0, 10, 10);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
