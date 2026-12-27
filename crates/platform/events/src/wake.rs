//! The typed wake of consumers (ADR-0006, perf audit F9).
//!
//! After a batch the publisher sends two notifications in one statement: `events_wake` with the
//! batch's `feed_seq` and its distinct event types, then the bare `events_feed`. A worker's one
//! listener turns `events_wake` into a wake of only the consumers whose filter matches one of the
//! types ([`ConsumerWakes::wake_types`]). Admin changes address a consumer by name
//! (`{"consumers":[...]}`). A wake is a `Notify` permit: one is stored when nobody waits, so a
//! wake that arrives during a step is not lost.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};

use wrapt_jobs::JobWakes;

use crate::consumer::EventFilter;

/// The notification channel of the typed wake.
pub const WAKE_CHANNEL: &str = "events_wake";

/// A payload longer than this (PostgreSQL's limit is 8,000 bytes) drops its type list.
const MAX_PAYLOAD_BYTES: usize = 7_000;

/// How many typed batches the listener remembers; the smallest is dropped first.
const MAX_TYPED_BATCHES: usize = 1_024;

/// A parsed `events_wake` payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Wake {
    /// A published batch; `types` is `None` when the list was too long (every type).
    Batch {
        seq: i64,
        types: Option<Vec<String>>,
    },
    /// An admin change addressed these consumers.
    Consumers(Vec<String>),
}

#[derive(Serialize, Deserialize)]
struct Wire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    types: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    consumers: Option<Vec<String>>,
}

/// The payload of a published batch: its highest `feed_seq` and its distinct types, sorted.
pub(crate) fn batch_payload(seq: i64, types: &BTreeSet<String>) -> String {
    let full = Wire {
        seq: Some(seq),
        types: Some(types.iter().cloned().collect()),
        consumers: None,
    };
    let text = serde_json::to_string(&full).unwrap_or_default();
    if !text.is_empty() && text.len() <= MAX_PAYLOAD_BYTES {
        return text;
    }
    format!("{{\"seq\":{seq}}}")
}

/// The payload that addresses consumers by name.
pub(crate) fn consumers_payload(names: &[&str]) -> String {
    serde_json::to_string(&Wire {
        seq: None,
        types: None,
        consumers: Some(names.iter().map(|n| (*n).to_owned()).collect()),
    })
    .unwrap_or_default()
}

/// Parses a payload; `None` when it is not one this code understands.
pub(crate) fn parse(payload: &str) -> Option<Wake> {
    let wire: Wire = serde_json::from_str(payload).ok()?;
    match wire {
        Wire {
            consumers: Some(names),
            seq: None,
            types: None,
        } => Some(Wake::Consumers(names)),
        Wire {
            seq: Some(seq),
            types,
            consumers: None,
        } => Some(Wake::Batch { seq, types }),
        _ => None,
    }
}

struct Entry {
    name: &'static str,
    filter: EventFilter,
    notify: Arc<Notify>,
}

struct Inner {
    consumers: Mutex<Vec<Entry>>,
    head: watch::Sender<i64>,
    typed: Mutex<BTreeSet<i64>>,
}

/// The registry of consumer wakes of one process. Cheap to clone. Give it to
/// [`FeedListener::spawn_with_wakes`](crate::FeedListener::spawn_with_wakes) and to every
/// runner's [`with_wakes`](crate::ConsumerRunner::with_wakes).
#[derive(Clone)]
pub struct ConsumerWakes {
    inner: Arc<Inner>,
    jobs: Option<JobWakes>,
}

impl Default for ConsumerWakes {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for ConsumerWakes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsumerWakes").finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ConsumerWakes {
    /// An empty registry; its head is 0.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                consumers: Mutex::new(Vec::new()),
                head: watch::channel(0_i64).0,
                typed: Mutex::new(BTreeSet::new()),
            }),
            jobs: None,
        }
    }

    /// Also feeds the queue wakes of the job worker: the listener then listens to `jobs_wake` on
    /// its one connection and wakes every queue after a reconnection. Call it before cloning the
    /// registry into the listener.
    #[must_use]
    pub fn with_jobs(mut self, jobs: JobWakes) -> Self {
        self.jobs = Some(jobs);
        self
    }

    /// The job wakes this registry feeds, if any.
    pub(crate) fn jobs(&self) -> Option<&JobWakes> {
        self.jobs.as_ref()
    }

    /// The highest `feed_seq` the listener has heard of (0 before the first answer).
    #[must_use]
    pub fn head(&self) -> watch::Receiver<i64> {
        self.inner.head.subscribe()
    }

    /// Registers a consumer and returns the `Notify` its runner waits on.
    pub(crate) fn register(&self, name: &'static str, filter: EventFilter) -> Arc<Notify> {
        let notify = Arc::new(Notify::new());
        lock(&self.inner.consumers).push(Entry {
            name,
            filter,
            notify: notify.clone(),
        });
        notify
    }

    /// Wakes the consumers that match one of `types`: `All` always, `Types` by exact type,
    /// `Modules` by the type's first `.` segment (the rule of the scan statement).
    // `contains` would need a `&'static str`; the filters hold those, the types here do not.
    #[allow(clippy::manual_contains)]
    pub fn wake_types(&self, types: &[String]) {
        for entry in lock(&self.inner.consumers).iter() {
            let hit = match &entry.filter {
                EventFilter::All => true,
                EventFilter::Types(wanted) => types.iter().any(|t| wanted.iter().any(|w| *w == t)),
                EventFilter::Modules(modules) => types.iter().any(|t| {
                    let module = t.split('.').next().unwrap_or("");
                    modules.iter().any(|m| *m == module)
                }),
            };
            if hit {
                entry.notify.notify_one();
            }
        }
    }

    /// Wakes the consumers with these names.
    pub fn wake_consumers(&self, names: &[String]) {
        for entry in lock(&self.inner.consumers).iter() {
            if names.iter().any(|n| n == entry.name) {
                entry.notify.notify_one();
            }
        }
    }

    /// Wakes every consumer.
    pub fn wake_all(&self) {
        for entry in lock(&self.inner.consumers).iter() {
            entry.notify.notify_one();
        }
    }

    /// Raises the head to `seq`; it never goes down.
    pub(crate) fn raise_head(&self, seq: i64) {
        self.inner.head.send_if_modified(|current| {
            if seq > *current {
                *current = seq;
                true
            } else {
                false
            }
        });
    }

    /// Remembers a typed batch (its consumers were woken); keeps at most 1,024, dropping the
    /// smallest.
    pub(crate) fn remember_typed(&self, seq: i64) {
        let mut set = lock(&self.inner.typed);
        set.insert(seq);
        while set.len() > MAX_TYPED_BATCHES {
            set.pop_first();
        }
    }

    /// Takes the bare notification of `seq`: `true` when a typed batch with exactly this `seq`
    /// was remembered (it is forgotten now), `false` otherwise.
    pub(crate) fn take_typed(&self, seq: i64) -> bool {
        lock(&self.inner.typed).remove(&seq)
    }

    #[cfg(test)]
    fn typed_len(&self) -> usize {
        lock(&self.inner.typed).len()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::Duration;

    use super::*;

    fn types(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|t| (*t).to_owned()).collect()
    }

    async fn woken(notify: &Notify) -> bool {
        tokio::time::timeout(Duration::from_millis(50), notify.notified())
            .await
            .is_ok()
    }

    #[test]
    fn a_batch_payload_round_trips_with_sorted_types() {
        let text = batch_payload(7, &types(&["b.x.y", "a.x.y"]));
        assert_eq!(text, r#"{"seq":7,"types":["a.x.y","b.x.y"]}"#);
        assert_eq!(
            parse(&text),
            Some(Wake::Batch {
                seq: 7,
                types: Some(vec!["a.x.y".into(), "b.x.y".into()])
            })
        );
    }

    #[test]
    fn an_addressed_payload_round_trips() {
        let text = consumers_payload(&["fx.a", "fx.b"]);
        assert_eq!(text, r#"{"consumers":["fx.a","fx.b"]}"#);
        assert_eq!(
            parse(&text),
            Some(Wake::Consumers(vec!["fx.a".into(), "fx.b".into()]))
        );
    }

    #[test]
    fn an_oversized_type_list_becomes_every_type() {
        let many: BTreeSet<String> = (0..1_000)
            .map(|n| format!("module.thing.kind{n:04}"))
            .collect();
        let text = batch_payload(9, &many);
        assert_eq!(text, r#"{"seq":9}"#);
        assert_eq!(
            parse(&text),
            Some(Wake::Batch {
                seq: 9,
                types: None
            })
        );
    }

    #[test]
    fn unparseable_payloads_are_none() {
        for bad in [
            "",
            "12",
            "not json",
            "{}",
            r#"{"types":["a"]}"#,
            r#"{"seq":"x"}"#,
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[tokio::test]
    async fn wake_types_matches_all_types_and_modules() {
        let wakes = ConsumerWakes::new();
        let all = wakes.register("fx.all", EventFilter::All);
        let typed = wakes.register(
            "fx.types",
            EventFilter::Types(vec!["widgets.widget.created"]),
        );
        let other = wakes.register(
            "fx.other",
            EventFilter::Types(vec!["gadgets.gadget.updated"]),
        );
        let module = wakes.register("fx.module", EventFilter::Modules(vec!["widgets"]));
        let module_other = wakes.register("fx.module2", EventFilter::Modules(vec!["gadgets"]));
        wakes.wake_types(&["widgets.widget.created".to_owned()]);
        assert!(woken(&all).await);
        assert!(woken(&typed).await);
        assert!(woken(&module).await);
        assert!(!woken(&other).await);
        assert!(!woken(&module_other).await);
    }

    #[tokio::test]
    async fn wake_consumers_is_by_name_and_wake_all_wakes_everyone() {
        let wakes = ConsumerWakes::new();
        let a = wakes.register("fx.a", EventFilter::All);
        let b = wakes.register("fx.b", EventFilter::Types(vec!["x.y.z"]));
        wakes.wake_consumers(&["fx.b".to_owned()]);
        assert!(!woken(&a).await);
        assert!(woken(&b).await);
        wakes.wake_all();
        assert!(woken(&a).await);
        assert!(woken(&b).await);
    }

    #[tokio::test]
    async fn a_wake_while_nobody_waits_is_kept_as_one_permit() {
        let wakes = ConsumerWakes::new();
        let a = wakes.register("fx.a", EventFilter::All);
        wakes.wake_all();
        wakes.wake_all();
        assert!(woken(&a).await, "the stored permit");
        assert!(!woken(&a).await, "only one permit is stored");
    }

    #[test]
    fn the_head_never_goes_down() {
        let wakes = ConsumerWakes::new();
        let rx = wakes.head();
        wakes.raise_head(5);
        wakes.raise_head(3);
        assert_eq!(*rx.borrow(), 5);
    }

    #[test]
    fn a_typed_batch_is_suppressed_only_by_its_own_seq() {
        let wakes = ConsumerWakes::new();
        wakes.remember_typed(11);
        assert!(!wakes.take_typed(10), "a lower seq is not suppressed");
        assert!(!wakes.take_typed(12), "an unknown seq is not suppressed");
        assert!(wakes.take_typed(11), "the exact seq is");
        assert!(!wakes.take_typed(11), "and only once");
    }

    #[test]
    fn the_typed_batch_set_never_holds_more_than_1024_entries() {
        let wakes = ConsumerWakes::new();
        for seq in 1..=2_000 {
            wakes.remember_typed(seq);
            assert!(wakes.typed_len() <= MAX_TYPED_BATCHES);
        }
        assert_eq!(wakes.typed_len(), MAX_TYPED_BATCHES);
        assert!(!wakes.take_typed(1), "the smallest were dropped");
        assert!(wakes.take_typed(2_000));
    }
}
