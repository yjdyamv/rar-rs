//! One panic-isolated, poison-tolerant callback slot shared by every option
//! surface.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard};

/// Shared handle to one optional callback closure.
///
/// Cloning shares the same slot, so options cloned before a callback is
/// installed observe the same closure. A panicking callback is caught and the
/// lock is recovered instead of poisoning later calls.
pub(crate) struct CallbackSlot<F: ?Sized> {
    inner: Arc<Mutex<Option<Box<F>>>>,
}

impl<F: ?Sized> Clone for CallbackSlot<F> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<F: ?Sized> Default for CallbackSlot<F> {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(None)),
        }
    }
}

impl<F: ?Sized> CallbackSlot<F> {
    /// Install (or replace) the callback in this shared slot.
    pub(crate) fn install(&self, callback: Box<F>) {
        *self.lock() = Some(callback);
    }

    /// Whether a callback is currently installed.
    pub(crate) fn is_installed(&self) -> bool {
        self.lock().is_some()
    }

    /// Borrow the callback mutably under a poison-recovering lock.
    pub(crate) fn lock(&self) -> MutexGuard<'_, Option<Box<F>>> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Invoke the callback with panic isolation. Returns `None` when no
    /// callback is installed or when it panicked.
    pub(crate) fn with<R>(&self, call: impl FnOnce(&mut F) -> R) -> Option<R> {
        let mut guard = self.lock();
        let callback = guard.as_mut()?;
        match catch_unwind(AssertUnwindSafe(|| call(callback))) {
            Ok(value) => Some(value),
            Err(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::CallbackSlot;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[test]
    fn a_panicking_callback_does_not_poison_the_shared_slot() {
        let panic_once = Arc::new(AtomicBool::new(true));
        let calls = Arc::new(AtomicUsize::new(0));
        let (panic_flag, call_count) = (panic_once.clone(), calls.clone());
        let slot: CallbackSlot<dyn FnMut(u64) + Send> = CallbackSlot::default();
        slot.install(Box::new(move |_| {
            if panic_flag.swap(false, Ordering::SeqCst) {
                panic!("user callback");
            }
            call_count.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(slot.with(|callback| callback(1)), None);
        assert_eq!(slot.with(|callback| callback(2)), Some(()));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
