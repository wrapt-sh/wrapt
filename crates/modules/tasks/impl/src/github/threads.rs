//! The `tasks.thread_prs` consumer (plan D6): a pull request linked to a thread is
//! linked to the tasks the thread `works_on`, as an explicit closing link of source `thread`.
//!
//! Threads emits `threads.pr.linked` in the transaction that stores its own link, so the
//! hand-off is durable and retried. The handler reads the thread's `works_on` targets in the
//! graph, reads the pull request from GitHub **before** its transaction, then links it to every
//! task in one transaction with the same lock order as every other code-link writer.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use uuid::Uuid;
use wrapt_core::{Actor, Ctx, Principal, principal::SYSTEM_USER_ID};
use wrapt_db::Tx;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_graph::{LinkDirection, LinksQuery};
use wrapt_tasks_api::{LinkOrigin, PREFIX, TasksError};

use super::{link::Request, settings::GITHUB};
use crate::{
    LateTasks, SCHEMA,
    repo::Which,
    service::{Failure, Service, retry_rank_tx},
};

/// The event type Threads emits when a pull request is linked to a thread.
pub const PR_LINKED: &str = "threads.pr.linked";

/// Tasks' own minimal view of `threads.pr.linked` v1 (plan D1): only what Tasks reads. A
/// contract test serializes Threads' payload and parses it with this struct.
#[derive(Debug, Clone, Deserialize)]
pub struct PrLinked {
    /// `owner/name`.
    pub repo: String,
    /// The pull request number.
    pub number: i64,
}

impl PrLinked {
    /// Reads a payload.
    ///
    /// # Errors
    /// The payload does not carry a repository and a positive number.
    pub fn from_value(value: serde_json::Value) -> Result<Self, &'static str> {
        let parsed: Self =
            serde_json::from_value(value).map_err(|_| "the pull request payload is invalid")?;
        if parsed.number < 1 {
            return Err("the pull request number is invalid");
        }
        Ok(parsed)
    }
}

/// Links the pull requests of threads to the tasks they work on.
#[must_use]
pub fn thread_prs_consumer(late: LateTasks) -> ConsumerSpec {
    ConsumerSpec::new(
        "tasks.thread_prs",
        EventFilter::Types(vec![PR_LINKED]),
        Arc::new(ThreadPrs(late)),
    )
}

struct ThreadPrs(LateTasks);

fn retryable<T: std::fmt::Debug>(failure: T) -> HandlerError {
    tracing::warn!(
        ?failure,
        "the thread pull request hand-off failed an attempt"
    );
    HandlerError::retryable("the tasks store or GitHub is unavailable")
}

fn threads_ctx(base: &Ctx) -> Result<Ctx, HandlerError> {
    Ctx::builder(
        Actor::System {
            user_id: SYSTEM_USER_ID,
            component: "threads".into(),
        },
        Principal::system(),
        base.clock().clone(),
    )
    .correlation_id(base.correlation_id())
    .build()
    .map_err(|_| HandlerError::permanent("the hand-off context is invalid"))
}

impl Service {
    /// The tasks a thread `works_on`, by entity id, as the context may see them.
    async fn thread_tasks(&self, cx: &Ctx, thread: Uuid) -> Result<Vec<Uuid>, Failure> {
        // fence-ok: a read of a thread's links.
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        let mut ids = Vec::new();
        let mut query = LinksQuery {
            direction: LinkDirection::Out,
            kind: Some("works_on".to_owned()),
            prefix: Some(PREFIX),
            limit: LinksQuery::MAX_LIMIT,
            ..LinksQuery::default()
        };
        loop {
            let page = self
                .deps
                .graph
                .links(&mut tx, cx.principal(), thread, &query)
                .await?;
            ids.extend(page.items.into_iter().map(|item| item.other.id));
            match page.next {
                Some(cursor) => query.after = Some(cursor),
                None => break,
            }
        }
        drop(tx);
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }
}

impl EventHandler for ThreadPrs {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the thread pull request event version is unknown",
                ));
            }
            let pr =
                PrLinked::from_value(event.payload.clone()).map_err(HandlerError::permanent)?;
            let deps = self
                .0
                .get()
                .ok_or_else(|| HandlerError::retryable("tasks are not wired yet"))?;
            let acx = threads_ctx(cx.ctx())?;
            let service = Service::new(deps.clone());
            let tasks = service
                .thread_tasks(&acx, event.subject.id)
                .await
                .map_err(retryable)?;
            if tasks.is_empty() {
                return Ok(());
            }
            let number = u64::try_from(pr.number)
                .map_err(|_| HandlerError::permanent("the pull request number is invalid"))?;
            let item = match service.read_pull_request(&acx, &pr.repo, number).await {
                Ok(item) => item,
                Err(Failure::Error(TasksError::PullRequestNotFound)) => {
                    tracing::warn!(
                        repository = %pr.repo,
                        number,
                        "the GitHub App cannot see a pull request linked to a thread; skipped"
                    );
                    return Ok(());
                }
                Err(other) => return Err(retryable(other)),
            };
            let request = Request {
                item,
                closing: None,
                origin: LinkOrigin::Thread,
                settings: deps.settings.get(&GITHUB),
            };
            let targets: Vec<Which> = tasks.into_iter().map(Which::Id).collect();
            let consumer = cx.consumer().to_owned();
            let event_id = event.id;
            let causation = cx.causation_id().as_uuid();
            let caller = acx.clone();
            retry_rank_tx(&deps.db, &acx, move |tx| {
                let (service, acx, request, targets, consumer) = (
                    service.clone(),
                    caller.clone(),
                    request.clone(),
                    targets.clone(),
                    consumer.clone(),
                );
                Box::pin(async move {
                    if !crate::fence::dedupe(tx, &consumer, event_id).await? {
                        return Ok(());
                    }
                    Box::pin(service.link_pr_in(
                        tx,
                        &acx,
                        &targets,
                        false,
                        &request,
                        None,
                        None,
                        Some(causation),
                    ))
                    .await
                    .map(|_| ())
                })
            })
            .await
            // A purge is running: acknowledge the event and write nothing.
            .or_else(|failure| {
                if failure.is_fenced() {
                    Ok(())
                } else {
                    Err(retryable(failure))
                }
            })
        })
    }
}
