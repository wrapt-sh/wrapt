//! The durable consumer of `integrations.github_check_suite.synced` (TC9b): the check suites of
//! a linked pull request's head commit follow GitHub (`crate::pr_checks`).
//!
//! One transaction per event: the replay record (by event id), the suite rows, the thread's
//! version and `threads.pr.checks_changed` commit together, so a retry applies the event once.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use wrapt_core::Ctx;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, StartFrom, dedupe,
};
use wrapt_integrations_api::events::{GITHUB_CHECK_SUITE_SYNCED, GithubCheckSuiteSyncedV1};
use wrapt_threads_api::ThreadsError;

use crate::service::{Failure, unavailable};
use crate::{LateThreads, SCHEMA, ThreadsDeps, pr_checks};

/// The consumer's name.
pub const CONSUMER: &str = "threads.github_check_suites";

fn handler_error(error: &ThreadsError) -> HandlerError {
    match error {
        ThreadsError::Unavailable => HandlerError::retryable("the threads store is unavailable"),
        _ => HandlerError::permanent("the check suite event could not be applied"),
    }
}

/// Applies one `integrations.github_check_suite.synced` event, once per event id, as the
/// registered consumer does. Public so that tests can feed fixture events.
///
/// # Errors
/// An unsupported-version error for an unknown schema version, a permanent error for a payload
/// that is not a check suite, a retryable error when the store is unavailable.
pub async fn handle(deps: &ThreadsDeps, event: &Event) -> Result<(), HandlerError> {
    let system = Ctx::system(CONSUMER, deps.clock.clone());
    let cx = Ctx::builder(
        system.actor().clone(),
        system.principal().clone(),
        system.clock().clone(),
    )
    .correlation_id(event.correlation_id)
    .build()
    .map_err(|_| HandlerError::permanent("the consumer context could not be built"))?;
    handle_in(deps, &cx, event).await
}

/// [`handle`] in `cx`, the delivery's context (ADR-0006: its correlation id is the event's).
async fn handle_in(deps: &ThreadsDeps, cx: &Ctx, event: &Event) -> Result<(), HandlerError> {
    if !event.known {
        return Err(HandlerError::unsupported(
            "the check suite event version is unknown",
        ));
    }
    let suite: GithubCheckSuiteSyncedV1 = serde_json::from_value(event.payload.clone())
        .map_err(|_| HandlerError::permanent("the event payload is invalid"))?;
    let id = event.id;
    wrapt_db::retry_tx(
        &deps.db,
        SCHEMA,
        cx,
        &wrapt_db::RetryPolicy::default(),
        |tx| {
            let suite = suite.clone();
            let deps = deps.clone();
            Box::pin(async move {
                let fresh = dedupe(tx, CONSUMER, id)
                    .await
                    .map_err(|e| Failure::Error(unavailable(e)))?;
                if !fresh {
                    return Ok::<_, Failure>(());
                }
                pr_checks::apply_suite(&deps, tx, &suite, id.as_uuid()).await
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
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            let deps = self
                .late
                .get()
                .ok_or_else(|| HandlerError::retryable("threads are not wired yet"))?;
            handle_in(deps, cx.ctx(), event).await
        })
    }
}

/// The consumer spec. As `threads.github_prs`: applied whatever `threads.enabled` says, a
/// failing event is parked, and it starts at the head of the log (the hydration job reads what
/// came before a link from GitHub).
#[must_use]
pub fn consumer(late: &LateThreads) -> ConsumerSpec {
    ConsumerSpec::new(
        CONSUMER,
        EventFilter::Types(vec![GITHUB_CHECK_SUITE_SYNCED]),
        Arc::new(Consumer { late: late.clone() }),
    )
    .start(StartFrom::Head)
}
