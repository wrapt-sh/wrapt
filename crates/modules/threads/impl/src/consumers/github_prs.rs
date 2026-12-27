//! The durable consumer of `integrations.github_pull_request.synced` (TC9a, plan decision E4):
//! the pull requests linked to threads follow GitHub, and a pull request opened from a branch a
//! thread created is linked to that thread by itself.
//!
//! One transaction per event: the replay record (by event id, never by delivery id, which backfill
//! and reconcile leave empty), the link rows, the thread's version and the events all commit
//! together, so a retry applies the event once.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, StartFrom, dedupe,
};
use wrapt_integrations_api::events::{
    GITHUB_PULL_REQUEST_SYNCED, GithubPullRequestSyncedV1, Origin,
};
use wrapt_threads_api::{PrLinkedV1, PrState, PrStateChangedV1, ThreadsError};

use crate::pr_checks::{self, LINK_COLUMNS, LinkChecks, PrChecksArgs};
use crate::repo::{self, Which};
use crate::service::{Failure, draft_for, pr_state, unavailable};
use crate::{LateThreads, SCHEMA, ThreadsDeps};

/// The consumer's name.
pub const CONSUMER: &str = "threads.github_prs";

fn handler_error(error: &ThreadsError) -> HandlerError {
    match error {
        ThreadsError::Unavailable => HandlerError::retryable("the threads store is unavailable"),
        _ => HandlerError::permanent("the pull request event could not be applied"),
    }
}

/// Applies one `integrations.github_pull_request.synced` event, once per event id, as the
/// registered consumer does: with the event's correlation id, and the event as the cause of what
/// it emits. Public so that tests can feed fixture events.
///
/// # Errors
/// An unsupported-version error for an unknown schema version, a permanent error for a payload
/// that is not a pull request, a retryable error when the store is unavailable.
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
            "the pull request event version is unknown",
        ));
    }
    let pr: GithubPullRequestSyncedV1 = serde_json::from_value(event.payload.clone())
        .map_err(|_| HandlerError::permanent("the event payload is invalid"))?;
    let id = event.id;
    wrapt_db::retry_tx(
        &deps.db,
        SCHEMA,
        cx,
        &wrapt_db::RetryPolicy::default(),
        |tx| {
            let cx = cx.clone();
            let pr = pr.clone();
            let deps = deps.clone();
            Box::pin(async move {
                let fresh = dedupe(tx, CONSUMER, id)
                    .await
                    .map_err(|e| Failure::Error(unavailable(e)))?;
                if !fresh {
                    return Ok::<_, Failure>(());
                }
                apply(&deps, tx, &cx, &pr, id.as_uuid()).await
            })
        },
    )
    .await
    .map_err(|e| handler_error(&ThreadsError::from(e)))
}

/// `cause` is the synced event's id, the causation of every event this emits.
async fn apply(
    deps: &ThreadsDeps,
    tx: &mut wrapt_db::Tx,
    cx: &Ctx,
    pr: &GithubPullRequestSyncedV1,
    cause: Uuid,
) -> Result<(), Failure> {
    let Ok(number) = i64::try_from(pr.number) else {
        return Ok(());
    };
    let linked_threads = update_links(deps, tx, pr, Some(cause)).await?;
    let state = pr_state(pr);
    let repository = &pr.repository.full_name;
    // A pull request from a branch a thread created, in the same repository (not a fork). A
    // backfill item (an open pull request listed when GitHub is connected) updates the links
    // that exist but links nothing new: Tasks applies its manual-link rule to every
    // `threads.pr.linked`, which could move a task on connect, and ADR-0035 links backfill items
    // without rules.
    if pr.origin == Origin::Backfill
        || !pr
            .head_repo
            .as_ref()
            .is_some_and(|h| h.id == pr.repository.id)
    {
        return Ok(());
    }
    // A thread created after the pull request closed did not open it: the threads of one task
    // share the generated branch name, and a late event for an old pull request must not link it
    // to a newer thread (and, through Tasks' manual-link rule, move the task).
    let candidates = sqlx::query(
        "SELECT r.thread_id, r.repo FROM threads.thread_repo r
         JOIN threads.thread t ON t.id = r.thread_id
         WHERE lower(r.repo) = lower($1) AND r.branch = $2 AND r.created_branch
           AND t.deleted_at IS NULL
           AND ($3::timestamptz IS NULL OR t.created_at <= $3)
         ORDER BY r.thread_id",
    )
    .bind(repository)
    .bind(&pr.head_ref)
    .bind(pr.closed_at)
    .fetch_all(&mut **tx)
    .await?;
    for candidate in &candidates {
        let thread: Uuid = candidate.try_get("thread_id")?;
        if linked_threads.contains(&thread) {
            continue;
        }
        let repo_name: String = candidate.try_get("repo")?;
        let Some(mut row) = readable(tx, thread).await? else {
            continue;
        };
        let link_id = Uuid::now_v7();
        let inserted: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO threads.pr_link (id, thread_id, repo, number, url, head_branch, state,
                                          draft, head_sha, provider_updated_at, linked_by, linked_at,
                                          base_ref)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, NULL, $11, NULLIF($12, ''))
             ON CONFLICT (thread_id, repo, number) DO NOTHING RETURNING id",
        )
        .bind(link_id)
        .bind(thread)
        .bind(&repo_name)
        .bind(number)
        .bind(&pr.url)
        .bind(&pr.head_ref)
        .bind(state.as_str())
        .bind(pr.draft)
        .bind(&pr.head_sha)
        .bind(pr.updated_at)
        .bind(cx.now())
        .bind(&pr.base_ref)
        .fetch_optional(&mut **tx)
        .await?;
        if inserted.is_none() {
            continue;
        }
        // The suites that ran on the head before the link are read from GitHub (TC9b).
        if !pr.head_sha.is_empty() {
            pr_checks::enqueue_or_retry(
                deps,
                tx,
                &PrChecksArgs {
                    pr_id: link_id,
                    head_sha: pr.head_sha.clone(),
                },
            )
            .await?;
        }
        repo::advance_version(tx, &mut row).await?;
        let draft = draft_for(
            &row,
            "threads.pr.linked",
            &PrLinkedV1 {
                pr_id: link_id,
                repo: repo_name,
                number,
                url: pr.url.clone(),
                head_branch: Some(pr.head_ref.clone()),
                state,
                by: None,
            },
        )?;
        deps.events.emit(tx, draft.causation_id(cause)).await?;
    }
    Ok(())
}

/// Applies GitHub's state of a pull request to every link of it, in a fixed order, unless the
/// link's stored provider state is newer; a change of state or draft flag moves the thread's
/// version and emits `threads.pr.state_changed`, caused by `cause` when an event caused it.
/// Returns the threads that link it. The consumer and the `threads.pr_refresh` job share it.
///
/// A new head commit (TC9b) drops the suites of the old one and enqueues `threads.pr_checks`
/// for the new one; when that changes the chip without a change of state or draft flag, it is
/// announced by `threads.pr.checks_changed`.
pub(crate) async fn update_links(
    deps: &ThreadsDeps,
    tx: &mut wrapt_db::Tx,
    pr: &GithubPullRequestSyncedV1,
    cause: Option<Uuid>,
) -> Result<Vec<Uuid>, Failure> {
    let Ok(number) = i64::try_from(pr.number) else {
        return Ok(Vec::new());
    };
    let state = pr_state(pr);
    let repository = &pr.repository.full_name;
    let links = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {LINK_COLUMNS}, provider_updated_at FROM threads.pr_link
         WHERE lower(repo) = lower($1) AND number = $2 ORDER BY id FOR UPDATE"
    )))
    .bind(repository)
    .bind(number)
    .fetch_all(&mut **tx)
    .await?;
    let mut linked_threads = Vec::new();
    for link in &links {
        let link_id: Uuid = link.try_get("id")?;
        let thread: Uuid = link.try_get("thread_id")?;
        let link_repo: String = link.try_get("repo")?;
        linked_threads.push(thread);
        // Only an older state is skipped: GitHub's `updated_at` has one-second resolution, and
        // two events of one second can carry different states (a replay is deduplicated by event
        // id before this, and an equal state emits nothing).
        let stored: Option<Timestamp> = link.try_get("provider_updated_at")?;
        if stored.is_some_and(|stored| stored > pr.updated_at) {
            continue;
        }
        let previous_state = PrState::parse(&link.try_get::<String, _>("state")?)
            .ok_or_else(|| unavailable("pr link state"))?;
        let previous_draft: bool = link.try_get("draft")?;
        let checks = LinkChecks::read(tx, link).await?;
        sqlx::query(
            // A new head is not hydrated (TC9b): its suites are read again,
            // also when it returns to an earlier head whose rows the move dropped.
            "UPDATE threads.pr_link SET state = $2, draft = $3, head_sha = $4, head_branch = $5,
                provider_updated_at = $6, base_ref = COALESCE(NULLIF($7, ''), base_ref),
                checks_hydrated_sha = CASE WHEN head_sha IS DISTINCT FROM $4 THEN NULL
                                           ELSE checks_hydrated_sha END
             WHERE id = $1",
        )
        .bind(link_id)
        .bind(state.as_str())
        .bind(pr.draft)
        .bind(&pr.head_sha)
        .bind(&pr.head_ref)
        .bind(pr.updated_at)
        .bind(&pr.base_ref)
        .execute(&mut **tx)
        .await?;
        if !pr.head_sha.is_empty() && checks.head_sha.as_deref() != Some(pr.head_sha.as_str()) {
            pr_checks::drop_other_heads(tx, link_id, Some(&pr.head_sha)).await?;
            let args = PrChecksArgs {
                pr_id: link_id,
                head_sha: pr.head_sha.clone(),
            };
            // An event retries until the read can be queued. Without a cause,
            // this is the `threads.pr_refresh` job, which runs with a handle, or the manual
            // link's after-commit fallback in a process without one, which reads the state only.
            if cause.is_some() {
                pr_checks::enqueue_or_retry(deps, tx, &args).await?;
            } else {
                pr_checks::enqueue(deps, tx, &args).await?;
            }
        }
        if previous_state == state && previous_draft == pr.draft {
            checks.announce(deps, tx, cause).await?;
            continue;
        }
        // The thread's version moves so that open screens refetch; a thread in the trash keeps
        // the new state without an announcement.
        let Some(mut row) = readable(tx, thread).await? else {
            continue;
        };
        repo::advance_version(tx, &mut row).await?;
        let mut draft = draft_for(
            &row,
            "threads.pr.state_changed",
            &PrStateChangedV1 {
                pr_id: link_id,
                repo: link_repo,
                number,
                url: pr.url.clone(),
                state,
                draft: pr.draft,
                previous_state,
                previous_draft,
            },
        )?;
        if let Some(cause) = cause {
            draft = draft.causation_id(cause);
        }
        deps.events.emit(tx, draft).await?;
    }
    Ok(linked_threads)
}

/// The thread locked for update, or `None` when it is gone or in the trash.
async fn readable(tx: &mut wrapt_db::Tx, thread: Uuid) -> Result<Option<repo::ThreadRow>, Failure> {
    match repo::read_system(tx, Which::Id(thread), true).await {
        Ok(row) => Ok(Some(row)),
        Err(ThreadsError::NotFound) => Ok(None),
        Err(e) => Err(e.into()),
    }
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

/// The consumer spec. A synced pull request is applied whatever `threads.enabled` says: the
/// state of links that exist must not go stale while the module is off. An event that keeps
/// failing is parked (the default), as `tasks.github` parks it: one bad payload must not stop
/// every later pull request update. It starts at the head of the log: replaying the retained
/// history on its first run would link old pull requests and, through Tasks' manual-link rule,
/// move old tasks.
#[must_use]
pub fn consumer(late: &LateThreads) -> ConsumerSpec {
    ConsumerSpec::new(
        CONSUMER,
        EventFilter::Types(vec![GITHUB_PULL_REQUEST_SYNCED]),
        Arc::new(Consumer { late: late.clone() }),
    )
    .start(StartFrom::Head)
}
