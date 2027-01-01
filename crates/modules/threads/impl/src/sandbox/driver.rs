//! `GET /sandbox/{id}/driver-commands` and `POST /sandbox/{id}/driver-commands/{seq}:ack`
//! (plan D4, D6, D10): the commands threadd executes, and the acknowledgements that open the
//! seat release barrier.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_db::{RetryPolicy, retry_tx};
use wrapt_threads_api::internal::{
    ACK_STALE_GENERATION, DriverCommand, DriverCommandAck, DriverCommandBody, DriverCommandsQuery,
    DriverCommandsResponse,
};
use wrapt_threads_api::{CommandOutcome, DriverCommandKind, ThreadId, ThreadsError};

use super::commands::{WaitListener, wait_listener};
use super::{InternalError, fence, locate, number_of, system};
use crate::service::{Failure, unavailable};
use crate::{SCHEMA, ThreadsDeps};

/// The channel `enqueue_driver_command` notifies, with the sandbox id as payload.
pub(crate) const CHANNEL: &str = "threads_driver_commands";
const RECHECK: Duration = Duration::from_secs(2);
const LIMIT: i64 = 100;

/// A stored command's body.
pub(crate) fn body_of(kind: &str, payload: &Value) -> Result<DriverCommandBody, ThreadsError> {
    let mut object = match payload {
        Value::Object(map) => map.clone(),
        _ => serde_json::Map::new(),
    };
    object.insert("kind".to_owned(), json!(kind));
    serde_json::from_value(Value::Object(object)).map_err(unavailable)
}

/// The unacknowledged commands of generation `query.generation` after `query.after`, oldest
/// first. A command is delivered again until it is acknowledged, and marked as fetched with the
/// first delivery: a message nobody fetched moves along when the generation changes
/// (`service::waiting`). With `wait` and nothing to
/// deliver the call holds until a command is queued (`NOTIFY threads_driver_commands`),
/// re-checking every two seconds, and answers an empty list when the wait ends.
///
/// **A machine that is to stop gets no message.** Its runner asks until it has stopped, and in
/// the generation of the stop, which the driver does not belong to: it refuses what it gets. The
/// messages wait for the next machine, also when a resume overtakes the stop.
///
/// # Errors
/// `StaleGeneration` (also while waiting, when the generation moves on), `NotFound`.
pub async fn driver_commands(
    deps: &ThreadsDeps,
    sandbox: &str,
    query: &DriverCommandsQuery,
) -> Result<DriverCommandsResponse, InternalError> {
    number_of(sandbox)?;
    let wait = Duration::from_secs(
        query
            .wait
            .as_deref()
            .and_then(|w| w.strip_suffix('s').unwrap_or(w).parse::<u64>().ok())
            .map_or(0, |n| n.min(wrapt_threads_api::internal::MAX_WAIT_SECONDS)),
    );
    let deadline = Instant::now() + wait;
    let mut listener = if wait.is_zero() {
        None
    } else {
        listen(deps).await
    };
    loop {
        let commands = pending(deps, sandbox, query).await?;
        let left = deadline.saturating_duration_since(Instant::now());
        if !commands.is_empty() || left.is_zero() {
            return Ok(DriverCommandsResponse { commands });
        }
        let nap = left.min(RECHECK);
        match listener.as_mut() {
            Some(l) => {
                if matches!(tokio::time::timeout(nap, l.recv()).await, Ok(Err(_))) {
                    listener = listen(deps).await;
                }
            }
            None => {
                tokio::time::sleep(nap.min(Duration::from_millis(500))).await;
                listener = listen(deps).await;
            }
        }
    }
}

async fn listen(deps: &ThreadsDeps) -> Option<WaitListener> {
    wait_listener(deps, CHANNEL).await
}

async fn pending(
    deps: &ThreadsDeps,
    sandbox: &str,
    query: &DriverCommandsQuery,
) -> Result<Vec<DriverCommand>, InternalError> {
    let cx = system(deps);
    let after = i64::try_from(query.after).unwrap_or(i64::MAX);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let sandbox = sandbox.to_owned();
        let generation = query.generation;
        let now = cx.now();
        Box::pin(async move {
            let (row, sb) = locate(tx, &sandbox, false).await?;
            fence(&sb, generation)?;
            // A model control queued before the machine announced reaches only a sandbox that
            // declares both capabilities; for any other it is acknowledged as skipped.
            if !crate::service::model_controls_ok(tx, row.id).await? {
                sqlx::query(
                    "UPDATE threads.driver_command SET acked_at = now(), outcome = 'skipped'
                     WHERE thread_id = $1 AND generation = $2 AND acked_at IS NULL
                       AND (kind = 'set_model'
                            OR (kind = 'set_permission_mode' AND payload ->> 'mode' = 'auto'))",
                )
                .bind(row.id)
                .bind(sb.generation)
                .execute(&mut **tx)
                .await?;
            }
            // Plan mode (TC5, E6): a `send` with `plan` reaches only a sandbox that declares both
            // capabilities. Before the machine announces, the batch stops ahead of it (command
            // order is kept); once it announced without them, the send is skipped (the start gap
            // fails the thread).
            let plan_state = crate::service::plan_mode_state(tx, row.id).await?;
            if plan_state == Some(false) {
                sqlx::query(
                    "UPDATE threads.driver_command SET acked_at = now(), outcome = 'skipped'
                     WHERE thread_id = $1 AND generation = $2 AND acked_at IS NULL
                       AND kind = 'send' AND payload ->> 'plan' = 'true'",
                )
                .bind(row.id)
                .bind(sb.generation)
                .execute(&mut **tx)
                .await?;
            }
            let rows = sqlx::query(
                "SELECT seq, generation, kind, payload FROM threads.driver_command
                 WHERE thread_id = $1 AND generation = $2 AND seq > $3 AND acked_at IS NULL
                   AND (kind <> 'send' OR NOT $5)
                 ORDER BY seq LIMIT $4 FOR UPDATE",
            )
            .bind(row.id)
            .bind(sb.generation)
            .bind(after)
            .bind(LIMIT)
            .bind(sb.stopping)
            .fetch_all(&mut **tx)
            .await?;
            let mut out = Vec::with_capacity(rows.len());
            let mut seqs = Vec::with_capacity(rows.len());
            for r in rows {
                let kind: String = r.try_get("kind")?;
                let payload: Value = r.try_get("payload")?;
                if plan_state.is_none() && kind == "send" && payload["plan"] == Value::Bool(true) {
                    break;
                }
                let seq: i64 = r.try_get("seq")?;
                seqs.push(seq);
                out.push(DriverCommand {
                    seq: u64::try_from(seq).map_err(unavailable)?,
                    generation: u64::try_from(r.try_get::<i64, _>("generation")?)
                        .map_err(unavailable)?,
                    body: body_of(&kind, &payload)?,
                });
            }
            // In the transaction that hands them out, on rows it holds: the generation cannot
            // change between the two (a move of the messages waits for these rows).
            if !seqs.is_empty() {
                sqlx::query(
                    "UPDATE threads.driver_command SET fetched_at = $3
                     WHERE thread_id = $1 AND seq = ANY($2) AND fetched_at IS NULL",
                )
                .bind(row.id)
                .bind(&seqs)
                .bind(now)
                .execute(&mut **tx)
                .await?;
            }
            Ok::<_, Failure>(out)
        })
    })
    .await
    .map_err(|e| ThreadsError::from(e).into())
}

/// `POST /sandbox/{id}/driver-commands/{seq}:ack`: threadd's acknowledgement. Idempotent.
///
/// The acknowledgement (`ok` or `skipped`) of `scrub_credentials`, `stop` or `restart_driver` is
/// the release barrier: the thread's `releasing` seat leases become `released`, and a handover
/// that waits for the scrub finishes. A `failed` outcome confirms nothing.
///
/// A message refused as [`ACK_STALE_GENERATION`] stays unconfirmed: a machine it was not meant
/// for got it. The right one still gets it, and if none does the chat says so.
///
/// # Errors
/// `StaleGeneration` (the ack names another generation than the sandbox's), `NotFound` (no such
/// command).
pub async fn ack_driver_command(
    deps: &ThreadsDeps,
    sandbox: &str,
    seq: u64,
    ack: &DriverCommandAck,
) -> Result<(), InternalError> {
    number_of(sandbox)?;
    let cx = system(deps);
    let seq_i = i64::try_from(seq).map_err(|_| ThreadsError::NotFound)?;
    let scrubbed = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let sandbox = sandbox.to_owned();
        let ack = ack.clone();
        let deps = deps.clone();
        let now = cx.now();
        Box::pin(async move {
            let (row, sb) = locate(tx, &sandbox, true).await?;
            fence(&sb, ack.generation)?;
            let command = sqlx::query(
                "SELECT kind, generation, release_leases FROM threads.driver_command
                 WHERE thread_id = $1 AND seq = $2 FOR UPDATE",
            )
            .bind(row.id)
            .bind(seq_i)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(ThreadsError::NotFound)?;
            let kind: String = command.try_get("kind")?;
            let command_generation: i64 = command.try_get("generation")?;
            let release: Option<Vec<uuid::Uuid>> = command.try_get("release_leases")?;
            if kind == "send"
                && ack.outcome == CommandOutcome::Failed
                && ack.detail.as_deref() == Some(ACK_STALE_GENERATION)
            {
                return Ok(None);
            }
            // Only the first successful acknowledgement acts (a failed one may be retried): a replay
            // or a late duplicate changes nothing.
            let first = sqlx::query(
                "UPDATE threads.driver_command SET acked_at = $3, outcome = $4
                 WHERE thread_id = $1 AND seq = $2 AND (acked_at IS NULL OR outcome = 'failed')",
            )
            .bind(row.id)
            .bind(seq_i)
            .bind(now)
            .bind(ack.outcome.as_str())
            .execute(&mut **tx)
            .await?
            .rows_affected()
                == 1;
            let barrier = matches!(
                DriverCommandKind::parse(&kind),
                Some(
                    DriverCommandKind::ScrubCredentials
                        | DriverCommandKind::Stop
                        | DriverCommandKind::RestartDriver
                )
            ) && ack.outcome != CommandOutcome::Failed
                && first
                && command_generation == sb.generation;
            if barrier {
                // Exactly the leases this command was queued to scrub, never a newer one.
                let freed = deps
                    .leases
                    .confirm_leases_released(
                        tx,
                        ThreadId::from_uuid(row.id),
                        &release.unwrap_or_default(),
                    )
                    .await?;
                if freed > 0 {
                    crate::pool::jobs::nudge_dispatch(&deps, tx).await?;
                }
            }
            Ok::<_, Failure>((barrier && kind == "scrub_credentials").then(|| row.key()))
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    if let Some(key) = scrubbed {
        crate::handover::complete_scrubbing(deps, &key).await?;
    }
    Ok(())
}
