//! The badge command's rule and the hook OS3i fills. No Tauri types.
//!
//! The badge rule, the [`Notifier`] seam and the aggregate badge of OS3i. The platform side
//! (notifications, dock badge, tray tooltip) lives in `windows.rs`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, TryLockError};

use crate::click::PendingClick;
use crate::notifytext::Text;

/// The largest badge count a page may set.
pub const MAX_BADGE: u32 = 9999;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the badge count must be between 0 and {MAX_BADGE}")]
pub struct BadgeError;

/// Validates a count: 0 clears the badge, 1 to 9999 shows it.
///
/// # Errors
/// [`BadgeError`] for a count above [`MAX_BADGE`].
pub const fn badge_value(count: u32) -> Result<Option<i64>, BadgeError> {
    match count {
        0 => Ok(None),
        1..=MAX_BADGE => Ok(Some(count as i64)),
        _ => Err(BadgeError),
    }
}

/// Where a validated badge goes. The slice's implementation sets the dock or taskbar badge of the
/// window that asked; OS3i can route it to the unread count of all instances instead.
pub trait BadgeSink {
    /// Shows `value` (`None` clears).
    fn set(&self, value: Option<i64>);
}

impl<S: BadgeSink + ?Sized> BadgeSink for Arc<S> {
    fn set(&self, value: Option<i64>) {
        (**self).set(value);
    }
}

/// Raises OS notifications for the watchers.
pub trait Notifier: Send + Sync {
    /// Shows one notification. `click` is what a tap on it opens; the notifier keeps it until the
    /// tap (or until [`Self::forget_instance`]).
    fn notify(&self, instance_id: &str, text: &Text, click: PendingClick);
    /// Drops the pending clicks of a removed instance.
    fn forget_instance(&self, instance_id: &str);
}

impl<N: Notifier + ?Sized> Notifier for Arc<N> {
    fn notify(&self, instance_id: &str, text: &Text, click: PendingClick) {
        (**self).notify(instance_id, text, click);
    }
    fn forget_instance(&self, instance_id: &str) {
        (**self).forget_instance(instance_id);
    }
}

/// Where each instance's unread count goes (to be summed into one badge).
pub trait BadgeShare: Send + Sync {
    fn set(&self, instance_id: &str, unread: u32);
    fn clear(&self, instance_id: &str);
}

impl<B: BadgeShare + ?Sized> BadgeShare for Arc<B> {
    fn set(&self, instance_id: &str, unread: u32) {
        (**self).set(instance_id, unread);
    }
    fn clear(&self, instance_id: &str) {
        (**self).clear(instance_id);
    }
}

/// Serializes "read the current value, then publish it" so that a publication can never be
/// overtaken by an older one. It never blocks a caller: the platform calls behind a sink may wait
/// for the main thread, and a caller on the main thread (a window appeared) must not wait for a
/// holder that is waiting for it. A caller that finds a publication in progress marks it dirty and
/// returns; the holder reads again and publishes again before it lets go, so the last value read
/// after the last change is always the last one published.
#[derive(Debug, Default)]
struct Serial {
    publishing: Mutex<()>,
    dirty: AtomicBool,
}

impl Serial {
    fn run<T>(&self, read: impl Fn() -> T, publish: impl Fn(T)) {
        self.dirty.store(true, Ordering::SeqCst);
        loop {
            let guard = match self.publishing.try_lock() {
                Ok(guard) => guard,
                Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                // Someone is publishing: they will see the dirty flag and read again.
                Err(TryLockError::WouldBlock) => return,
            };
            while self.dirty.swap(false, Ordering::SeqCst) {
                publish(read());
            }
            drop(guard);
            if !self.dirty.load(Ordering::SeqCst) {
                return;
            }
        }
    }
}

/// The last badge value and its application: the value is read and applied serially, so a
/// re-application can never overwrite a newer value.
pub struct Latest<F> {
    last: Mutex<Option<i64>>,
    serial: Serial,
    apply: F,
}

impl<F: Fn(Option<i64>) + Send + Sync> Latest<F> {
    pub fn new(apply: F) -> Self {
        Self {
            last: Mutex::new(None),
            serial: Serial::default(),
            apply,
        }
    }

    fn read(&self) -> Option<i64> {
        *self.last.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set(&self, value: Option<i64>) {
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = value;
        self.serial.run(|| self.read(), |v| (self.apply)(v));
    }

    /// Applies the remembered value again (a window appeared).
    pub fn reapply(&self) {
        self.serial.run(|| self.read(), |v| (self.apply)(v));
    }
}

/// The aggregate badge: the sum of every instance's unread count, clamped to [`MAX_BADGE`], pushed
/// to the [`BadgeSink`] on every change. Calculation and publication are serial, so the sink's
/// last value is always the total of the last change.
#[derive(Debug)]
pub struct BadgeTotal<S> {
    shares: Mutex<HashMap<String, u32>>,
    serial: Serial,
    sink: S,
}

impl<S: BadgeSink + Send + Sync> BadgeTotal<S> {
    #[must_use]
    pub fn new(sink: S) -> Self {
        Self {
            shares: Mutex::new(HashMap::new()),
            serial: Serial::default(),
            sink,
        }
    }

    /// The clamped sum now.
    #[must_use]
    pub fn total(&self) -> u32 {
        let shares = self.shares.lock().unwrap_or_else(PoisonError::into_inner);
        shares
            .values()
            .fold(0u32, |sum, n| sum.saturating_add(*n))
            .min(MAX_BADGE)
    }

    fn push(&self) {
        self.serial.run(
            || self.total(),
            |total| self.sink.set(badge_value(total).ok().flatten()),
        );
    }
}

impl<S: BadgeSink + Send + Sync> BadgeShare for BadgeTotal<S> {
    fn set(&self, instance_id: &str, unread: u32) {
        self.shares
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(instance_id.to_owned(), unread);
        self.push();
    }

    fn clear(&self, instance_id: &str) {
        self.shares
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(instance_id);
        self.push();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn zero_clears_and_the_range_ends_are_accepted() {
        assert_eq!(badge_value(0), Ok(None));
        assert_eq!(badge_value(1), Ok(Some(1)));
        assert_eq!(badge_value(9999), Ok(Some(9999)));
    }

    #[test]
    fn above_the_maximum_is_refused() {
        assert_eq!(badge_value(10_000), Err(BadgeError));
        assert_eq!(badge_value(u32::MAX), Err(BadgeError));
    }

    struct Recorder(Mutex<Vec<Option<i64>>>);
    impl BadgeSink for Recorder {
        fn set(&self, value: Option<i64>) {
            self.0.lock().unwrap().push(value);
        }
    }

    #[test]
    fn the_total_is_the_sum_clamped_and_falls_on_clear() {
        let sink = Arc::new(Recorder(Mutex::new(Vec::new())));
        let total = BadgeTotal::new(Arc::clone(&sink));
        total.set("a", 3);
        total.set("b", 4);
        total.set("b", 9998);
        total.clear("b");
        total.clear("a");
        assert_eq!(
            *sink.0.lock().unwrap(),
            vec![Some(3), Some(7), Some(9999), Some(3), None]
        );
    }

    /// A sink that records the applied values and can hold the first call before it records.
    struct Gated {
        applied: Mutex<Vec<Option<i64>>>,
        entered: std::sync::mpsc::Sender<()>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
        first: std::sync::atomic::AtomicBool,
    }
    impl Gated {
        fn record(&self, value: Option<i64>) {
            if self.first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                self.entered.send(()).unwrap();
                self.release.lock().unwrap().recv().unwrap();
            }
            self.applied.lock().unwrap().push(value);
        }
    }
    impl BadgeSink for Gated {
        fn set(&self, value: Option<i64>) {
            self.record(value);
        }
    }

    fn gated() -> (
        Arc<Gated>,
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (entered, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release) = std::sync::mpsc::channel();
        let sink = Arc::new(Gated {
            applied: Mutex::new(Vec::new()),
            entered,
            release: Mutex::new(release),
            first: std::sync::atomic::AtomicBool::new(true),
        });
        (sink, entered_rx, release_tx)
    }

    #[test]
    fn interleaved_updates_cannot_leave_a_stale_total() {
        let (sink, entered, release) = gated();
        let total = Arc::new(BadgeTotal::new(Arc::clone(&sink)));
        let a = {
            let total = Arc::clone(&total);
            std::thread::spawn(move || total.set("a", 3))
        };
        entered.recv().unwrap(); // A computed 3 and is inside the sink.
        let b = {
            let total = Arc::clone(&total);
            std::thread::spawn(move || total.set("b", 4))
        };
        std::thread::sleep(std::time::Duration::from_millis(100));
        release.send(()).unwrap();
        a.join().unwrap();
        b.join().unwrap();
        let applied = sink.applied.lock().unwrap().clone();
        assert_eq!(applied.last(), Some(&Some(7)), "applied {applied:?}");
    }

    #[test]
    fn a_reapply_cannot_overwrite_a_newer_value() {
        let (sink, entered, release) = gated();
        let latest = {
            let sink = Arc::clone(&sink);
            Arc::new(Latest::new(move |v| sink.record(v)))
        };
        sink.first.store(false, std::sync::atomic::Ordering::SeqCst);
        latest.set(Some(1));
        // Re-arm: the next application is the gated one.
        sink.first.store(true, std::sync::atomic::Ordering::SeqCst);
        let r = {
            let latest = Arc::clone(&latest);
            std::thread::spawn(move || latest.reapply())
        };
        entered.recv().unwrap(); // reapply read Some(1) and is applying it.
        let s = {
            let latest = Arc::clone(&latest);
            std::thread::spawn(move || latest.set(Some(5)))
        };
        std::thread::sleep(std::time::Duration::from_millis(100));
        release.send(()).unwrap();
        r.join().unwrap();
        s.join().unwrap();
        let applied = sink.applied.lock().unwrap().clone();
        assert_eq!(applied.last(), Some(&Some(5)), "applied {applied:?}");
    }
}
