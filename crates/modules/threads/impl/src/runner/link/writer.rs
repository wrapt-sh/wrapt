//! Link state, audit and events (OV4c D7): `link_state`, `link_changed_at` and `link_detail`
//! are written on transitions only; repeated failures write at most once per 10 s per pairing
//! with the newest transition kept; `threads.runner_link_refused` is audited at most once per
//! hour per pairing and state. The clock is injected.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use uuid::Uuid;

use super::Hub;
use super::store::{self, Row};
use crate::runner::pairing::audit_guard;

/// The least time between two writes for one pairing (milliseconds).
const WRITE_EVERY_MS: u64 = 10_000;
/// The least time between two audit rows for one pairing and state (milliseconds).
const AUDIT_EVERY_MS: u64 = 3_600_000;

/// What to audit with a refused link.
pub(super) struct Refusal {
    pub(super) offered: Option<Vec<u16>>,
    pub(super) update: Option<&'static str>,
}

struct Held {
    state: &'static str,
    detail: Option<String>,
}

#[derive(Default)]
struct Inner {
    /// The newest state seen per pairing (written or held back).
    latest: HashMap<Uuid, (String, Option<String>)>,
    last_write: HashMap<Uuid, u64>,
    held: HashMap<Uuid, Held>,
    audited: HashMap<(Uuid, &'static str), u64>,
}

#[derive(Default)]
pub(super) struct Writer {
    inner: Mutex<Inner>,
    writes: AtomicU64,
}

impl Writer {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn writes(&self) -> u64 {
        self.writes.load(Ordering::SeqCst)
    }
}

impl Hub {
    /// Records that the link of `row`'s pairing is in `state`. A change of state or detail is a
    /// transition; the write is made now, or held back when this pairing was written less than
    /// 10 s ago. A `connected` transition is never held back.
    pub(super) async fn set_state(
        &self,
        row: &Row,
        state: &'static str,
        detail: Option<String>,
        refusal: Option<Refusal>,
    ) {
        let now = self.clock.now_ms();
        let (write_now, audit_now) = {
            let mut inner = self.writer.lock();
            let known = (
                row.link_state.clone().unwrap_or_default(),
                row.link_detail.clone(),
            );
            let latest = inner.latest.entry(row.id).or_insert(known);
            if latest.0 == state && latest.1 == detail {
                return;
            }
            *latest = (state.to_owned(), detail.clone());
            let audit_now = refusal.is_some()
                && inner
                    .audited
                    .get(&(row.id, state))
                    .is_none_or(|at| now.saturating_sub(*at) >= AUDIT_EVERY_MS);
            if audit_now {
                inner.audited.insert((row.id, state), now);
            }
            let due = state == "connected"
                || inner
                    .last_write
                    .get(&row.id)
                    .is_none_or(|at| now.saturating_sub(*at) >= WRITE_EVERY_MS);
            if due {
                inner.held.remove(&row.id);
                inner.last_write.insert(row.id, now);
            } else {
                inner.held.insert(
                    row.id,
                    Held {
                        state,
                        detail: detail.clone(),
                    },
                );
            }
            (due, audit_now)
        };
        if audit_now && let Some(refusal) = refusal {
            let details = store::refusal_details(
                row,
                state,
                self.key.fingerprint(),
                refusal.offered.as_deref(),
                &self.supported,
                refusal.update,
            );
            audit_guard(
                &self.deps,
                "threads.runner_link_refused",
                &row.profile,
                details,
            )
            .await;
        }
        if write_now {
            self.write(row.id, state, detail.as_deref()).await;
        }
    }

    async fn write(&self, id: Uuid, state: &str, detail: Option<&str>) {
        match store::write_state(&self.deps, id, state, detail).await {
            Ok(Some(_)) => {
                self.writer.writes.fetch_add(1, Ordering::SeqCst);
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(?error, "writing a runner link state failed"),
        }
    }

    /// Writes the held-back transitions whose pairing was last written 10 s or more ago.
    pub(super) async fn flush_states(&self) {
        let now = self.clock.now_ms();
        let due: Vec<(Uuid, Held)> = {
            let mut inner = self.writer.lock();
            let ready: Vec<Uuid> = inner
                .held
                .keys()
                .filter(|id| {
                    inner
                        .last_write
                        .get(id)
                        .is_none_or(|at| now.saturating_sub(*at) >= WRITE_EVERY_MS)
                })
                .copied()
                .collect();
            let mut due = Vec::new();
            for id in ready {
                if let Some(held) = inner.held.remove(&id) {
                    inner.last_write.insert(id, now);
                    due.push((id, held));
                }
            }
            due
        };
        for (id, held) in due {
            self.write(id, held.state, held.detail.as_deref()).await;
        }
    }
}
