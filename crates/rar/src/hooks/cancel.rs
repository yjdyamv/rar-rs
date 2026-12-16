//! Process-local cancellation token shared by option surfaces and operations.

/// Shared cooperative cancellation flag for long-running archive operations.
///
/// Cloning a token shares the same flag. Options install a token with
/// `with_cancel(...)`; a token supplied to `OpenOptions` / `WriterOptions`
/// applies to every operation performed through that handle unless a call's
/// options override it.
///
/// Use [`From`] to wrap an existing `Arc<AtomicBool>` (for example one wired to
/// an `AbortSignal`) without changing where it is signalled.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl CancelToken {
    /// Create a fresh, not-yet-cancelled token.
    pub fn new() -> Self {
        Self::default()
    }

    /// Request cancellation. The next checkpoint of any operation holding this
    /// token returns [`RarError::Cancelled`](crate::RarError::Cancelled).
    pub fn cancel(&self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Whether cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Clear a previous cancellation request so the token can be reused.
    pub fn reset(&self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }

    /// Borrow the underlying atomic flag. Leaf codec/format entry points that
    /// predate `CancelToken` can still take a plain flag reference.
    pub fn as_atomic(&self) -> &std::sync::atomic::AtomicBool {
        &self.0
    }

    /// Consume the token and return the underlying shared flag.
    pub fn into_arc(self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.0
    }
}

impl PartialEq for CancelToken {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for CancelToken {}

impl From<std::sync::Arc<std::sync::atomic::AtomicBool>> for CancelToken {
    fn from(flag: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        Self(flag)
    }
}

impl From<&CancelToken> for CancelToken {
    fn from(token: &CancelToken) -> Self {
        token.clone()
    }
}
