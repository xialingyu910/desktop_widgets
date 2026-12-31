use std::sync::Mutex;

use desktop_ui::StateReadSlot;

struct SlotInner<T> {
    value: T,
    notification_pending: bool,
}

/// Latest-value overwrite slot with wakeup-notification coalescing.
///
/// Multiple consecutive writes while the UI thread has not yet polled
/// [`StateReadSlot::read_latest`] keep only the newest value and coalesce into
/// a single pending wakeup notification.
pub struct OverwriteSlot<T> {
    inner: Mutex<SlotInner<T>>,
}

impl<T: Clone + Send + Sync> OverwriteSlot<T> {
    pub fn new(initial: T) -> Self {
        Self {
            inner: Mutex::new(SlotInner {
                value: initial,
                notification_pending: false,
            }),
        }
    }

    /// Overwrites the stored value and returns `true` if a wakeup notification
    /// should be emitted (or `false` if one is already pending).
    pub fn write(&self, value: T) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        guard.value = value;
        if guard.notification_pending {
            false
        } else {
            guard.notification_pending = true;
            true
        }
    }

    /// Overwrites the stored value and invokes `notify` only if no wakeup
    /// notification is already pending.
    pub fn publish(&self, value: T, notify: impl FnOnce()) {
        if self.write(value) {
            notify();
        }
    }

    /// Reads a clone of the stored value without clearing the pending wakeup
    /// notification flag.
    pub fn peek(&self) -> T {
        let guard = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        guard.value.clone()
    }
}

impl<T: Clone + Send + Sync> StateReadSlot<T> for OverwriteSlot<T> {
    fn read_latest(&self) -> T {
        let mut guard = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        guard.notification_pending = false;
        guard.value.clone()
    }
}
