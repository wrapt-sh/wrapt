//! The `meetings.granola_import` consumer (plan D3): records the newest version of a note in
//! `note_sync` and enqueues one `meetings.import_note` job per version, ordered per note.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use serde_json::json;
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_integrations_api::events::{GRANOLA_NOTE_SYNCED, GranolaNoteSyncedV1};
use wrapt_jobs::JobDraft;

use crate::SCHEMA;
use crate::deps::LateMeetings;
use crate::fence::dedupe;

/// The consumer name.
pub const IMPORT_CONSUMER: &str = "meetings.granola_import";
/// The job kind of one note version.
pub const IMPORT_KIND: &str = "meetings.import_note";

/// Turns `integrations.granola_note.synced` into import jobs.
#[must_use]
pub fn import_consumer(late: LateMeetings) -> ConsumerSpec {
    ConsumerSpec::new(
        IMPORT_CONSUMER,
        EventFilter::Types(vec![GRANOLA_NOTE_SYNCED]),
        Arc::new(Importer(late)),
    )
}

struct Importer(LateMeetings);

fn retryable<T: std::fmt::Display>(error: T) -> HandlerError {
    tracing::warn!(%error, "the Granola import consumer failed");
    HandlerError::retryable("the meetings import store is unavailable")
}

impl EventHandler for Importer {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known || event.event_type != GRANOLA_NOTE_SYNCED {
                return Err(HandlerError::unsupported(
                    "the event type or version is unknown",
                ));
            }
            let payload: GranolaNoteSyncedV1 = serde_json::from_value(event.payload.clone())
                .map_err(|_| {
                    HandlerError::permanent("the Granola note event payload is invalid")
                })?;
            let deps = self
                .0
                .get()
                .ok_or_else(|| HandlerError::retryable("meetings are not wired yet"))?;
            let jobs = deps
                .jobs
                .get()
                .ok_or_else(|| HandlerError::retryable("the jobs handle is not bound yet"))?;
            let version = crate::import::version_of(payload.updated_at);
            let note = payload.note_id.to_lowercase();
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            if !dedupe(&mut tx, cx.consumer(), event.id).await? {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            let seen: Option<(i64, Option<i64>)> = sqlx::query_as(
                "SELECT seen_version, imported_version FROM meetings.note_sync WHERE note_id = $1 FOR UPDATE",
            )
            .bind(&note)
            .fetch_optional(&mut *tx)
            .await
            .map_err(retryable)?;
            // An older version after a newer one, or one already imported, changes nothing.
            if let Some((seen_version, imported)) = seen
                && (version < seen_version || imported.is_some_and(|i| i >= version))
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            sqlx::query(
                "INSERT INTO meetings.note_sync (note_id, seen_version, updated_at) VALUES ($1, $2, $3) \
                 ON CONFLICT (note_id) DO UPDATE SET \
                   seen_version = GREATEST(meetings.note_sync.seen_version, EXCLUDED.seen_version), \
                   updated_at = EXCLUDED.updated_at",
            )
            .bind(&note)
            .bind(version)
            .bind(cx.ctx().now())
            .execute(&mut *tx)
            .await
            .map_err(retryable)?;
            jobs.enqueue(
                &mut tx,
                JobDraft::new(
                    IMPORT_KIND,
                    &json!({"note_id": payload.note_id, "version": version}),
                )
                .unique_key(&format!("import:{note}:{version}"))
                .ordering_key(&format!("note:{note}")),
            )
            .await
            .map_err(retryable)?;
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}

/// The consumer name of the task-state mirror.
pub const TASK_STATE_CONSUMER: &str = "meetings.task_state";
const SUGGESTION_ACCEPTED: &str = "tasks.task.suggestion_accepted";
const SUGGESTION_DISMISSED: &str = "tasks.task.suggestion_dismissed";
const STATUS_CHANGED: &str = "tasks.task.status_changed";
const TASK_RESTORED: &str = "tasks.task.restored";

/// The state of a task as an item shows it, from a Tasks status: `done` and `canceled` are
/// closed, every other status (triage and backlog included) is open (CC3 D12).
pub(crate) fn task_status_of(status: &str) -> &'static str {
    match status {
        "done" => "done",
        "canceled" => "canceled",
        _ => "open",
    }
}

/// Mirrors a person's triage in Tasks onto the action item that produced the task (plan D9,
/// ADR-0043 "Action-item lifecycle"): accepted or dismissed, with the dismissal reason; and the
/// task's status category (open, done, canceled) on `action_item.task_status`.
#[must_use]
pub fn task_state_consumer(late: LateMeetings) -> ConsumerSpec {
    ConsumerSpec::new(
        TASK_STATE_CONSUMER,
        EventFilter::Types(vec![
            SUGGESTION_ACCEPTED,
            SUGGESTION_DISMISSED,
            STATUS_CHANGED,
            TASK_RESTORED,
        ]),
        Arc::new(TaskState(late)),
    )
}

struct TaskState(LateMeetings);

/// Bumps and re-publishes the meetings whose items changed, so search follows (the open-items
/// facet) and the meeting page shows the item counts (plan D14/D16): one event per meeting, in
/// the handler's transaction. Unchanged rows (a replay, a task that is not ours) emit nothing.
async fn republish(
    deps: &crate::deps::MeetingsDeps,
    cx: &HandlerCtx,
    tx: &mut Tx,
    meetings: &[Uuid],
) -> Result<(), HandlerError> {
    let mut seen: Vec<Uuid> = Vec::with_capacity(meetings.len());
    for meeting in meetings {
        if seen.contains(meeting) {
            continue;
        }
        seen.push(*meeting);
        crate::write::touch(tx, cx.ctx(), *meeting)
            .await
            .map_err(retryable)?;
        crate::events::emit_updated(deps, tx, *meeting, &["action_item"])
            .await
            .map_err(retryable)?;
    }
    Ok(())
}

impl TaskState {
    fn deps(&self) -> Result<&crate::deps::MeetingsDeps, HandlerError> {
        self.0
            .get()
            .ok_or_else(|| HandlerError::retryable("meetings are not wired yet"))
    }
}

impl EventHandler for TaskState {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the task event type or version is unknown",
                ));
            }
            if event.event_type == STATUS_CHANGED {
                let status = event
                    .payload
                    .get("to")
                    .and_then(|s| s.as_str())
                    .map(task_status_of)
                    .ok_or_else(|| HandlerError::permanent("the status event has no status"))?;
                let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                    .await
                    .map_err(retryable)?;
                if !dedupe(&mut tx, cx.consumer(), event.id).await? {
                    tx.commit().await.map_err(retryable)?;
                    return Ok(());
                }
                // Only a newer task version changes the mirror (ADR-0006); the version advances
                // even when the status is the same. A meeting is re-published only for a changed
                // status.
                let version = event.subject.version.map(i64::from);
                let changed: Vec<Uuid> = sqlx::query_scalar(
                    "WITH old AS ( \
                       SELECT id, task_status FROM meetings.action_item \
                       WHERE task_id = $1 AND ($4::bigint IS NULL OR task_version IS NULL \
                                               OR task_version < $4) \
                       FOR UPDATE), \
                     upd AS ( \
                       UPDATE meetings.action_item a SET task_status = $2, \
                         task_version = COALESCE($4, a.task_version), \
                         updated_at = CASE WHEN old.task_status IS DISTINCT FROM $2 \
                                           THEN $3 ELSE a.updated_at END \
                       FROM old WHERE a.id = old.id \
                       RETURNING a.meeting_id, old.task_status AS before) \
                     SELECT meeting_id FROM upd WHERE before IS DISTINCT FROM $2",
                )
                .bind(event.subject.id)
                .bind(status)
                .bind(cx.ctx().now())
                .bind(version)
                .fetch_all(&mut *tx)
                .await
                .map_err(retryable)?;
                if !changed.is_empty() {
                    republish(self.deps()?, cx, &mut tx, &changed).await?;
                }
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            if event.event_type == TASK_RESTORED {
                let restored_suggestion =
                    event.payload.get("status").and_then(|s| s.as_str()) == Some("suggested");
                let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                    .await
                    .map_err(retryable)?;
                if !dedupe(&mut tx, cx.consumer(), event.id).await? {
                    tx.commit().await.map_err(retryable)?;
                    return Ok(());
                }
                // Only a dismissed suggestion that comes back changes the item (A1-4); a task
                // restored from the trash or the archive is not a triage decision.
                if restored_suggestion {
                    let changed: Vec<Uuid> = sqlx::query_scalar(
                        "UPDATE meetings.action_item SET state = 'suggested', \
                           dismiss_reason = NULL, \
                           task_status = CASE WHEN $3::bigint IS NULL OR task_version IS NULL \
                                                   OR task_version < $3 \
                             THEN 'open' ELSE task_status END, \
                           task_version = CASE WHEN $3::bigint IS NULL OR task_version IS NULL \
                                                    OR task_version < $3 \
                             THEN COALESCE($3, task_version) ELSE task_version END, \
                           updated_at = $2 \
                         WHERE task_id = $1 AND state = 'dismissed' \
                           AND ($3::bigint IS NULL OR task_version IS NULL OR task_version < $3) RETURNING meeting_id",
                    )
                    .bind(event.subject.id)
                    .bind(cx.ctx().now())
                    .bind(event.subject.version.map(i64::from))
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(retryable)?;
                    if !changed.is_empty() {
                        republish(self.deps()?, cx, &mut tx, &changed).await?;
                    }
                }
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            let (state, reason) = match event.event_type.as_str() {
                SUGGESTION_ACCEPTED => ("accepted", None),
                SUGGESTION_DISMISSED => (
                    "dismissed",
                    event
                        .payload
                        .get("reason")
                        .and_then(|r| r.as_str())
                        .map(str::to_owned),
                ),
                _ => return Err(HandlerError::unsupported("the task event type is unknown")),
            };
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            if !dedupe(&mut tx, cx.consumer(), event.id).await? {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            // An accepted task of a purged meeting still carries its excerpt: the clearing stays
            // owed (the daily sweep sends it).
            // A withdrawal by Meetings itself (`superseded`) leaves a superseded item as it is,
            // and a dismissal never undoes an acceptance. Tasks that are not ours match nothing.
            let from: &[&str] = if state == "accepted" {
                &["suggested", "superseded", "dismissed", "external"]
            } else {
                &["suggested", "external"]
            };
            let changed: Vec<Uuid> = sqlx::query_scalar(
                "UPDATE meetings.action_item SET state = $2, \
                   dismiss_reason = CASE WHEN $2 = 'dismissed' THEN $3 ELSE NULL END, \
                   c1_pending = CASE \
                     WHEN $2 = 'accepted' AND c1_pending IN ('dismiss', 'clear') AND EXISTS ( \
                       SELECT 1 FROM meetings.meeting m WHERE m.id = meeting_id \
                         AND (m.purged_at IS NOT NULL OR m.record_decision = 'skip')) \
                     THEN 'clear' ELSE NULL END, \
                   task_status = CASE WHEN $6::bigint IS NULL OR task_version IS NULL \
                                           OR task_version < $6 \
                     THEN CASE WHEN $2 = 'accepted' THEN 'open' ELSE 'canceled' END \
                     ELSE task_status END, \
                   task_version = CASE WHEN $6::bigint IS NULL OR task_version IS NULL \
                                            OR task_version < $6 \
                     THEN COALESCE($6, task_version) ELSE task_version END, \
                   updated_at = $4 \
                 WHERE task_id = $1 AND state = ANY($5) RETURNING meeting_id",
            )
            .bind(event.subject.id)
            .bind(state)
            .bind(reason)
            .bind(cx.ctx().now())
            .bind(from)
            .bind(event.subject.version.map(i64::from))
            .fetch_all(&mut *tx)
            .await
            .map_err(retryable)?;
            if !changed.is_empty() {
                republish(self.deps()?, cx, &mut tx, &changed).await?;
            }
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}
