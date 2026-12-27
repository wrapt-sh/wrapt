//! The `event` trigger kind (CM5 A, ADR-0056, LOOP-FR-16): a published loop starts a run when a
//! platform event of one of its types arrives and the payload equals the trigger's filter.
//!
//! One consumer, `loops.events`, receives every event (`EventFilter::All`, envelope only) and
//! matches it against the event triggers of the active loops' published versions at handling
//! time, so a trigger published after the worker started receives the events that come after.
//! Each matching loop gets one run whose trigger key is the event id (a duplicate delivery finds
//! the run it made), all in one transaction with the consumer's `dedupe` record: a crash retries
//! the whole fan-out and never loses a second loop. The run holds a content-free context (event
//! id, type, subject) and acts with its owner's own grants, so the event gives it nothing the
//! owner cannot read; the handler reads nothing beyond the envelope.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use wrapt_db::Tx;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, dedupe,
};

use crate::{LoopsDeps, SCHEMA};

/// The consumer's name.
pub const EVENTS: &str = "loops.events";
/// The most event types of one trigger.
pub(crate) const MAX_EVENT_TYPES: usize = 10;
/// The most entries of one trigger's filter.
pub(crate) const MAX_FILTER_ENTRIES: usize = 10;
/// The most segments of a filter path.
pub(crate) const MAX_PATH_SEGMENTS: usize = 5;
/// The longest string a filter value may be, in characters.
pub(crate) const MAX_FILTER_STRING: usize = 200;
/// Event types a loop cannot listen to: its own runs would start runs.
pub(crate) const FORBIDDEN_PREFIX: &str = "loops.run.";

/// Whether `payload` satisfies `filter`: every dotted path exists and equals its value. An empty
/// filter matches; a missing path does not.
pub(crate) fn matches(filter: &BTreeMap<String, Value>, payload: &Value) -> bool {
    filter.iter().all(|(path, want)| {
        let mut at = payload;
        for segment in path.split('.') {
            match at.get(segment) {
                Some(next) => at = next,
                None => return false,
            }
        }
        at == want
    })
}

/// A valid event type: `module.entity.verb`, lower case.
pub(crate) fn valid_type(t: &str) -> bool {
    t.len() <= 100
        && t.split('.').count() >= 3
        && t.split('.').all(|s| {
            s.starts_with(|c: char| c.is_ascii_lowercase())
                && s.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
}

/// A valid dotted payload path.
pub(crate) fn valid_path(path: &str) -> bool {
    let segments: Vec<&str> = path.split('.').collect();
    segments.len() <= MAX_PATH_SEGMENTS
        && segments.iter().all(|s| {
            !s.is_empty()
                && s.len() <= 60
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
}

/// A scalar a filter can compare with: a bounded string, a bool or a number.
pub(crate) fn valid_value(v: &Value) -> bool {
    match v {
        Value::String(s) => s.chars().count() <= MAX_FILTER_STRING,
        Value::Bool(_) | Value::Number(_) => true,
        _ => false,
    }
}

/// The content-free context a run keeps: ids and the type, never payload text.
pub(crate) fn context_of(event: &Event) -> Value {
    json!({
        "event_id": event.id.to_string(),
        "event_type": event.event_type,
        "subject": event.subject.reference.to_string(),
        "subject_id": event.subject.id.to_string(),
        "occurred_at": event.occurred_at.to_string(),
    })
}

/// The handle the composition root binds once the deps exist (consumers are registered before
/// the platform handles do).
#[derive(Clone, Default)]
pub struct LateEventTriggers(Arc<OnceLock<LoopsDeps>>);

impl LateEventTriggers {
    /// An unbound handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the deps; the first binding wins.
    pub fn bind(&self, deps: LoopsDeps) {
        let _ = self.0.set(deps);
    }
}

impl std::fmt::Debug for LateEventTriggers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateEventTriggers")
            .field("bound", &self.0.get().is_some())
            .finish()
    }
}

/// The consumer `loops.events`, registered by the composition root.
#[must_use]
pub fn event_trigger_consumer(late: &LateEventTriggers) -> ConsumerSpec {
    ConsumerSpec::new(
        EVENTS,
        EventFilter::All,
        Arc::new(Handler { late: late.clone() }),
    )
    // Triggers are matched on the stored payload; an event type this binary does not know must
    // not park the consumer. A new consumer sees only what happens after it exists.
    .envelope_only()
}

struct Handler {
    late: LateEventTriggers,
}

fn store<T>(_: T) -> HandlerError {
    HandlerError::retryable("the loops store is unavailable")
}

impl EventHandler for Handler {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            let Some(deps) = self.late.0.get() else {
                return Err(HandlerError::retryable("the loops deps are not bound yet"));
            };
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx()).await.map_err(store)?;
            if !dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(store)?
            {
                tx.commit().await.map_err(store)?;
                return Ok(());
            }
            let started = crate::engine::fan_out_event(deps, &mut tx, cx.ctx(), event)
                .await
                .map_err(|e| match e {
                    wrapt_loops_api::LoopsError::Unavailable => {
                        HandlerError::retryable("the loops store is unavailable")
                    }
                    _ => HandlerError::permanent("an event trigger could not start its run"),
                })?;
            tx.commit().await.map_err(store)?;
            if started > 0 {
                tracing::debug!(event_type = %event.event_type, started, "event triggers fired");
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect()
    }

    #[test]
    fn an_empty_filter_matches_everything() {
        assert!(matches(&BTreeMap::new(), &json!({"a": 1})));
    }

    #[test]
    fn every_entry_must_equal() {
        let f = filter(&[("kind", json!("snapshot")), ("window.n", json!(2))]);
        assert!(matches(
            &f,
            &json!({"kind": "snapshot", "window": {"n": 2}})
        ));
        assert!(!matches(&f, &json!({"kind": "waiver", "window": {"n": 2}})));
        assert!(!matches(
            &f,
            &json!({"kind": "snapshot", "window": {"n": 3}})
        ));
    }

    #[test]
    fn a_missing_path_does_not_match() {
        let f = filter(&[("window.n", json!(2))]);
        assert!(!matches(&f, &json!({"kind": "snapshot"})));
        assert!(!matches(&f, &json!({"window": 5})));
        assert!(!matches(&f, &json!(null)));
    }

    #[test]
    fn types_and_paths_are_checked() {
        assert!(valid_type("campaigns.readout.recorded"));
        assert!(!valid_type("campaigns"));
        assert!(!valid_type("Campaigns.readout.recorded"));
        assert!(!valid_type("a.b.c d"));
        assert!(valid_path("window.id"));
        assert!(!valid_path("window..id"));
        assert!(!valid_path("a.b.c.d.e.f"));
        assert!(!valid_path("a b"));
        assert!(valid_value(&json!("x")));
        assert!(valid_value(&json!(true)));
        assert!(!valid_value(&json!(null)));
        assert!(!valid_value(&json!([1])));
        assert!(!valid_value(&json!({"a": 1})));
    }
}
