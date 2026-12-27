//! Queue wakes (ADR-0007 amendment 2026-12-02): an enqueue tells the worker queues that serve it
//! to look at once, instead of every queue loop probing five times a second.
//!
//! A wake is only a hint: the claim statement, the advisory lock and `FOR UPDATE SKIP LOCKED`
//! decide, so a spurious or duplicate wake costs one probe and cannot double-claim.
//!
//! Two halves. [`JobWakes`] is the in-process registry the worker queue loops wait on; the
//! events crate's listener feeds it from the `jobs_wake` channel. [`JobNotifier`] is the sending
//! side: it sends `NOTIFY` **after** the enqueuing transaction commits, batched, on a connection
//! of its own, never inside a domain transaction (ADR-0005: notifying commits serialise on a
//! global lock).

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::Notify;
use wrapt_db::{Db, Tx};

/// The Postgres channel jobs are announced on. The payload is the queue name.
pub const WAKE_CHANNEL: &str = "jobs_wake";

/// How long the notifier collects enqueues before it sends them in one statement.
const FLUSH_DELAY: Duration = Duration::from_millis(20);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The in-process registry of queue wakes. Cloning is cheap (the map is shared).
///
/// Each queue has a [`Notify`], created on first use by either side, so a wake that arrives
/// before a queue loop registers is kept as the `Notify`'s permit and is not lost.
#[derive(Debug, Clone, Default)]
pub struct JobWakes {
    queues: Arc<Mutex<HashMap<String, Arc<Notify>>>>,
}

impl JobWakes {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Wakes the loops of `queue`.
    pub fn notify_queue(&self, queue: &str) {
        self.notify_for(queue).notify_one();
    }

    /// Wakes every queue that has been used so far (after a listener reconnection, because
    /// notifications sent while disconnected are lost).
    pub fn notify_all(&self) {
        for notify in lock(&self.queues).values() {
            notify.notify_one();
        }
    }

    /// Handles a `jobs_wake` payload: a queue name wakes that queue; an empty or unreadable
    /// payload wakes every queue.
    pub fn handle_notification(&self, payload: &str) {
        let queue = payload.trim();
        if queue.is_empty() || queue.chars().any(char::is_control) {
            self.notify_all();
        } else {
            self.notify_queue(queue);
        }
    }

    /// The `Notify` of `queue`, created on first use. The worker queue loops wait on it.
    #[must_use]
    pub fn notify_for(&self, queue: &str) -> Arc<Notify> {
        Arc::clone(lock(&self.queues).entry(queue.to_owned()).or_default())
    }
}

#[derive(Debug, Default)]
struct Pending {
    queues: BTreeSet<String>,
    flush_scheduled: bool,
}

/// Sends queue wakes after commit, one statement per 20 ms per process. Cloning is cheap.
#[derive(Debug, Clone, Default)]
pub struct JobNotifier {
    pending: Arc<Mutex<Pending>>,
}

impl JobNotifier {
    /// Registers a wake of `queue` that is sent once `tx` has committed. Nothing is sent when
    /// the transaction rolls back or is dropped.
    pub fn notify_after_commit(&self, tx: &mut Tx, queue: &str) {
        let pending = Arc::clone(&self.pending);
        let queue = queue.to_owned();
        tx.after_commit(move |db| {
            let schedule = {
                let mut p = lock(&pending);
                p.queues.insert(queue);
                !std::mem::replace(&mut p.flush_scheduled, true)
            };
            if schedule {
                let db = db.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(FLUSH_DELAY).await;
                    let queues: Vec<String> = {
                        let mut p = lock(&pending);
                        p.flush_scheduled = false;
                        std::mem::take(&mut p.queues).into_iter().collect()
                    };
                    // The wake is not part of the operation that enqueued the job: its statement
                    // stays out of the statement logs of whoever is capturing that operation (the
                    // flush runs on the enqueuer's thread, after an arbitrary delay).
                    let sent = tracing::instrument::WithSubscriber::with_subscriber(
                        send(&db, &queues),
                        tracing::subscriber::NoSubscriber::default(),
                    )
                    .await;
                    if let Err(error) = sent {
                        tracing::warn!(%error, "sending job wakes failed; the fallback poll covers it");
                    }
                });
            }
        });
    }
}

/// One statement, autocommitted on a pooled connection of its own: never the caller's `Tx`.
async fn send(db: &Db, queues: &[String]) -> Result<(), sqlx::Error> {
    if queues.is_empty() {
        return Ok(());
    }
    sqlx::query("SELECT pg_notify($1, q) FROM unnest($2::text[]) AS q")
        .bind(WAKE_CHANNEL)
        .bind(queues)
        .execute(db.pool())
        .await
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    async fn is_woken(wakes: &JobWakes, queue: &str) -> bool {
        let notify = wakes.notify_for(queue);
        tokio::time::timeout(Duration::from_millis(50), notify.notified())
            .await
            .is_ok()
    }

    #[tokio::test]
    async fn a_wake_before_registration_is_kept() {
        let wakes = JobWakes::new();
        wakes.notify_queue("default");
        assert!(is_woken(&wakes, "default").await);
        // The permit is consumed once.
        assert!(!is_woken(&wakes, "default").await);
    }

    #[tokio::test]
    async fn an_unreadable_payload_wakes_every_queue() {
        let wakes = JobWakes::new();
        let _ = wakes.notify_for("a");
        let _ = wakes.notify_for("b");
        wakes.handle_notification("");
        assert!(is_woken(&wakes, "a").await);
        assert!(is_woken(&wakes, "b").await);
        wakes.handle_notification("a");
        assert!(is_woken(&wakes, "a").await);
        assert!(!is_woken(&wakes, "b").await);
        wakes.handle_notification("bad\u{0}payload");
        assert!(is_woken(&wakes, "b").await);
    }
}
