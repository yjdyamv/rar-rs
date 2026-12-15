//! Write-side progress reporting: the raw `WriteProgress` event trait and
//! the aggregated `(committed, total)` tracker behind the public callback.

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
    // Only emitted by the RAR5 inline-recovery builder.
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
/// keep going. Cancellation travels on its own channel
/// (`set_cancel_flag` → `Engine::check_cancel`), so a progress callback
/// cannot veto an operation that has already started.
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

/// Per-member write-progress callback: `(batch_index, done, total)`.
///
/// Installed through
/// [`ArchiveWriter::set_member_progress_callback`](crate::ArchiveWriter::set_member_progress_callback)
/// or [`WriterOptions::with_member_progress`](crate::WriterOptions::with_member_progress).
pub type WriteMemberProgressCallback = Box<dyn FnMut(usize, u64, u64) + Send>;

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
///
/// The historical per-member contract reported `(done, file_total)` restarting
/// at `0` for every member, which forced consumers to stitch deltas together
/// themselves and made the delta bookkeeping break the moment multiple members
/// compressed concurrently (the `parallel` wave path). This tracker keeps a
/// per-member baseline internally so the user callback always observes
/// `(committed, total)` where `committed` only ever increases and `total` is
/// the operation's whole input byte count. It is `Sync` through the enclosing
/// mutex, so the same instance can be shared by the Rayon workers that
/// compress a wave and by the single-threaded write-back loop.
pub(crate) struct ProgressTracker {
    callback: Option<Box<dyn FnMut(u64, u64) + Send>>,
    member_callback: Option<WriteMemberProgressCallback>,
    total: u64,
    /// A caller-supplied denominator wins over the automatic batch sum.
    total_fixed: bool,
    committed: u64,
    per_member: std::collections::HashMap<usize, u64>,
    /// Members whose completion was already announced. Several paths can
    /// complete the same member (the writer after its last chunk, the engine
    /// at the accounting shortcut), so the display callback must fire once.
    completed: std::collections::HashSet<usize>,
}

impl ProgressTracker {
    pub(crate) fn new(callback: Option<Box<dyn FnMut(u64, u64) + Send>>) -> Self {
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

    /// Install a callback that observes one member's own byte count, as
    /// `(member_index, bytes_done, member_total)`. Unlike the aggregate
    /// callback this one fires even when the delta is zero (an empty member
    /// still has to appear on a progress display), and its index is the
    /// batch position the writer uses for the aggregate stream. It is a
    /// display hook: the aggregate contract stays monotonic and
    /// operation-global.
    pub(crate) fn set_member_callback(&mut self, callback: Option<WriteMemberProgressCallback>) {
        self.member_callback = callback;
    }

    /// Take the installed display callback (used when the aggregate callback
    /// is replaced: the two hooks are independent, so the new tracker must
    /// inherit the display one).
    pub(crate) fn take_member_callback(&mut self) -> Option<WriteMemberProgressCallback> {
        self.member_callback.take()
    }

    /// Mark a member as finished: the display sees its exact total once.
    /// Idempotent: the first completion announces the member, later ones are
    /// ignored (they would otherwise paint the line twice).
    pub(crate) fn complete(&mut self, member: usize, member_total: u64) {
        if !self.completed.insert(member) {
            return;
        }
        self.invoke_member(member, member_total, member_total);
    }

    fn invoke_member(&mut self, member: usize, done: u64, member_total: u64) {
        if let Some(cb) = self.member_callback.as_mut() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                cb(member, done, member_total);
            }));
        }
    }

    /// Set the operation-wide total from outside the batch loop (a caller
    /// override). The automatic batch sum never replaces it.
    pub(crate) fn set_total(&mut self, total: u64) {
        self.total = total;
        self.total_fixed = true;
    }

    /// Set the operation-wide total to the batch's summed member sizes.
    /// A caller override takes precedence, so this is a no-op after
    /// [`Self::set_total`].
    pub(crate) fn set_batch_total(&mut self, total: u64) {
        if !self.total_fixed {
            self.total = total;
        }
    }

    /// Report `done` bytes of member `member` (member sizes are counted
    /// against `member_total`). Deltas are clamped so the emitted stream stays
    /// monotonic even when a member's progress temporarily goes backwards
    /// (e.g. the compress-pass spill of a member that later falls back to
    /// STORE and re-copies from the start).
    pub(crate) fn report(&mut self, member: usize, done: u64, member_total: u64) {
        // A member's bytes are reported from several places: the real write
        // path (per chunk), and accounting shortcuts that jump straight to the
        // total (a prepared entry's bytes, an incompressible member's hashing
        // pass). Only the former is a progress display signal; the latter
        // would show 100% before anything was written. Completion goes through
        // [`Self::complete`] instead.
        // A zero-byte event says nothing: the display would paint the member
        // at 0% as it starts, and for a small member that is the only thing it
        // ever shows before completion. Completion goes through
        // [`Self::complete`] instead.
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
            // The callback is user code running while the enclosing mutex is
            // held: a panic unwinding through the guard would poison the lock
            // and turn every later `lock().expect(...)` in the write pipeline
            // into a second panic. Catch it so a misbehaving callback cannot
            // take down an otherwise healthy write operation.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                cb(committed, total);
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ProgressTracker;

    #[test]
    fn panicking_callback_does_not_escape_or_stop_progress() {
        let mut tracker = ProgressTracker::new(Some(Box::new(|_, _| panic!("user callback"))));
        tracker.report(0, 10, 10);
        tracker.report(0, 20, 20);
        assert_eq!(tracker.committed, 20);
    }
}
