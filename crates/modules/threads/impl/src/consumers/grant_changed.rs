//! The durable consumer of `identity.grant.changed` for data-class grants (plan threads-ux-v2
//! D5, review finding 2): when a person or a group gains or loses a class, the stored principals
//! of every retained multi-class thread they belong to are recomputed, finished threads
//! included, so the platform's projections (graph entity, search document, event snapshots)
//! follow. Content never waits for this: every Threads read path checks the classes per request.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use uuid::Uuid;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, OnFailure, dedupe,
};
use wrapt_threads_api::ThreadsError;

use crate::acl_sweep::{Scope, recompute};
use crate::{LateThreads, SCHEMA, ThreadsDeps};

/// The consumer's name.
pub const CONSUMER: &str = "threads.acl_grant_changed";

#[derive(Deserialize)]
struct Payload {
    kind: String,
    #[serde(default)]
    principal_kind: Option<String>,
    #[serde(default)]
    principal_id: Option<Uuid>,
}

fn handler_error(error: &ThreadsError) -> HandlerError {
    match error {
        ThreadsError::Unavailable => HandlerError::retryable("the threads store is unavailable"),
        _ => HandlerError::permanent("the identity event could not be applied"),
    }
}

/// Applies one `identity.grant.changed` event, once per event id (a replay recomputes nothing
/// that changed). Public so that tests can feed fixture events; the registered consumer calls it.
///
/// # Errors
/// A retryable error when the store is unavailable.
pub async fn handle(deps: &ThreadsDeps, event: &Event) -> Result<(), HandlerError> {
    if !event.known {
        return Err(HandlerError::unsupported(
            "the identity event version is unknown",
        ));
    }
    let payload: Payload = serde_json::from_value(event.payload.clone())
        .map_err(|_| HandlerError::permanent("the event payload is invalid"))?;
    if payload.kind != "data_class" {
        return Ok(());
    }
    // A person: the threads they are a member of. A group: every multi-class thread, because
    // the group's members are not listed here.
    let scope = match (payload.principal_kind.as_deref(), payload.principal_id) {
        (Some("user"), Some(user)) => Scope::Member(user),
        (Some("group"), _) => Scope::All,
        _ => return Err(HandlerError::permanent("the event payload is invalid")),
    };
    recompute(deps, scope)
        .await
        .map_err(|e| handler_error(&e))?;
    // Recorded after the work, so a failure in the middle is retried, not skipped.
    let cx = wrapt_core::Ctx::system("threads.acl", deps.clock.clone());
    let id = event.id;
    wrapt_db::retry_tx(
        &deps.db,
        SCHEMA,
        &cx,
        &wrapt_db::RetryPolicy::default(),
        |tx| {
            Box::pin(async move {
                dedupe(tx, CONSUMER, id)
                    .await
                    .map_err(|e| crate::service::Failure::Error(crate::service::unavailable(e)))?;
                Ok::<_, crate::service::Failure>(())
            })
        },
    )
    .await
    .map_err(|e| handler_error(&ThreadsError::from(e)))
}

struct Consumer {
    late: LateThreads,
}

impl EventHandler for Consumer {
    fn handle<'a>(
        &'a self,
        _cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            let deps = self
                .late
                .get()
                .ok_or_else(|| HandlerError::retryable("threads are not wired yet"))?;
            handle(deps, event).await
        })
    }
}

/// The consumer spec. It runs whatever `threads.enabled` says, like the kill consumers: a
/// revocation must not wait for the module to be turned on.
#[must_use]
pub fn consumer(late: &LateThreads) -> ConsumerSpec {
    ConsumerSpec::new(
        CONSUMER,
        EventFilter::Types(vec!["identity.grant.changed"]),
        Arc::new(Consumer { late: late.clone() }),
    )
    .on_failure(OnFailure::Block)
}
