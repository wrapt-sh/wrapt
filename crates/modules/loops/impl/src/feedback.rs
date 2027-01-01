//! The feedback consumer `loops.feedback` (AG7 D6, FR-34): what happened to a run's outputs
//! after the run, from the review events of the shell and the suggestion events of Tasks.
//!
//! At-least-once delivery: each event is deduplicated through `loops.processed_event`. The
//! mapping from event to output state:
//!
//! | event | output state | notes |
//! |---|---|---|
//! | `review.proposal.approved`, `.applied` | `accepted` | `resolved_by` is the acting person |
//! | `review.proposal.auto_applied` | `applied` | only from `pending`; a policy, not a person, applied it |
//! | `review.proposal.rejected` | `rejected` | `reason` is the closed `reason_code` |
//! | `review.proposal.expired` | `expired` | |
//! | `review.proposal.withdrawn` | `withdrawn` | |
//! | `review.proposal.failed` | `failed` | `reason` "the application failed" |
//! | `review.proposal.reverted` | `rejected` | `reason` "reverted": the person undid the change |
//! | `tasks.task.suggestion_accepted` | `accepted` | the output whose `target_ref` is the task |
//! | `tasks.task.suggestion_dismissed` | `rejected` | `reason` is the dismissal reason |
//!
//! The proposal events do not say whether the reviewer edited the change, so `edited` is not
//! produced yet (a follow-up: an `edited` flag on the proposal event). Outputs that were
//! recorded without a decision (`recorded`, `test`) never change. Events are processed in the
//! consumer's order; a state only moves to one the table gives, so a replay changes nothing.

use futures_core::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_core::Actor;
use wrapt_db::Tx;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, dedupe,
};
use wrapt_shell_api::events::{
    PROPOSAL_APPLIED, PROPOSAL_APPROVED, PROPOSAL_AUTO_APPLIED, PROPOSAL_EXPIRED, PROPOSAL_FAILED,
    PROPOSAL_REJECTED, PROPOSAL_REVERTED, PROPOSAL_WITHDRAWN, ProposalEventV1,
};

use crate::SCHEMA;

/// The consumer's name.
pub const FEEDBACK: &str = "loops.feedback";
const SUGGESTION_ACCEPTED: &str = "tasks.task.suggestion_accepted";
const SUGGESTION_DISMISSED: &str = "tasks.task.suggestion_dismissed";
/// What the plugin Tasks says about a suggestion that a run made, in version 1.
pub const SUGGESTION_EVENTS: [&str; 2] = [SUGGESTION_ACCEPTED, SUGGESTION_DISMISSED];

/// The consumer, registered by the composition root.
#[must_use]
pub fn feedback_consumer() -> ConsumerSpec {
    ConsumerSpec::new(
        FEEDBACK,
        EventFilter::Types(vec![
            PROPOSAL_APPROVED,
            PROPOSAL_APPLIED,
            PROPOSAL_AUTO_APPLIED,
            PROPOSAL_REJECTED,
            PROPOSAL_EXPIRED,
            PROPOSAL_WITHDRAWN,
            PROPOSAL_FAILED,
            PROPOSAL_REVERTED,
            SUGGESTION_ACCEPTED,
            SUGGESTION_DISMISSED,
        ]),
        Arc::new(Feedback),
    )
}

struct Feedback;

fn store<T>(_: T) -> HandlerError {
    HandlerError::retryable("the loops store is unavailable")
}

/// What an event does to an output.
struct Update {
    state: &'static str,
    reason: Option<String>,
    /// The only state this update may move from, when it is restricted to one.
    only_from: Option<&'static str>,
}

fn update_of(event_type: &str, payload: &Value) -> Option<Update> {
    let plain = |state| Update {
        state,
        reason: None,
        only_from: None,
    };
    Some(match event_type {
        PROPOSAL_APPROVED | PROPOSAL_APPLIED | SUGGESTION_ACCEPTED => plain("accepted"),
        PROPOSAL_AUTO_APPLIED => Update {
            state: "applied",
            reason: None,
            only_from: Some("pending"),
        },
        PROPOSAL_REJECTED => Update {
            state: "rejected",
            reason: payload
                .get("reason_code")
                .and_then(Value::as_str)
                .map(str::to_owned),
            only_from: None,
        },
        PROPOSAL_EXPIRED => plain("expired"),
        PROPOSAL_WITHDRAWN => plain("withdrawn"),
        PROPOSAL_FAILED => Update {
            state: "failed",
            reason: Some("the application failed".to_owned()),
            only_from: None,
        },
        PROPOSAL_REVERTED => Update {
            state: "rejected",
            reason: Some("reverted".to_owned()),
            only_from: None,
        },
        SUGGESTION_DISMISSED => Update {
            state: "rejected",
            reason: payload
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_owned),
            only_from: None,
        },
        _ => return None,
    })
}

/// `L-3/run-5` as `(3, 5)`.
fn run_numbers(source_ref: &str) -> Option<(i64, i64)> {
    let (loop_key, run) = source_ref.split_once('/')?;
    let loop_number = loop_key.strip_prefix("L-")?.parse().ok()?;
    let run_number = run.strip_prefix("run-")?.parse().ok()?;
    Some((loop_number, run_number))
}

impl EventHandler for Feedback {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the feedback event version is unknown",
                ));
            }
            let Some(update) = update_of(&event.event_type, &event.payload) else {
                return Err(HandlerError::unsupported("the feedback event is unknown"));
            };
            // Only a person's decision names who resolved the output.
            let resolved_by: Option<Uuid> = match &event.actor {
                Actor::User { user_id } => Some(user_id.as_uuid()),
                _ => None,
            };

            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx()).await.map_err(store)?;
            if !dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(store)?
            {
                tx.commit().await.map_err(store)?;
                return Ok(());
            }
            let changed = if event.event_type.starts_with("review.proposal.") {
                let proposal: ProposalEventV1 = serde_json::from_value(event.payload.clone())
                    .map_err(|_| HandlerError::permanent("the proposal event is invalid"))?;
                // Only proposals a loop run made: their source is the run.
                let Some(source) = run_numbers(&proposal.source_ref) else {
                    tx.commit().await.map_err(store)?;
                    return Ok(());
                };
                let key = proposal.key.to_string();
                let changed = apply(
                    &mut tx,
                    "proposal_ref",
                    &key,
                    &update,
                    resolved_by,
                    event.occurred_at,
                )
                .await?;
                if !changed && !has_output(&mut tx, "proposal_ref", &key).await? {
                    // The run's step may not have committed its output yet: try again soon,
                    // unless the run is over (nothing will record the output then).
                    if run_is_open(&mut tx, source).await? {
                        return Err(HandlerError::retryable(
                            "the run has not recorded the proposal yet",
                        ));
                    }
                }
                changed
            } else {
                let target = event.subject.reference.to_string();
                apply(
                    &mut tx,
                    "target_ref",
                    &target,
                    &update,
                    resolved_by,
                    event.occurred_at,
                )
                .await?
            };
            tracing::debug!(event_type = %event.event_type, changed, "loops feedback applied");
            tx.commit().await.map_err(store)?;
            Ok(())
        })
    }
}

/// Moves the outputs whose `column` is `value` to the update's state. `column` is one of two
/// fixed names, never caller input.
async fn apply(
    tx: &mut Tx,
    column: &str,
    value: &str,
    update: &Update,
    resolved_by: Option<Uuid>,
    at: wrapt_core::time::Timestamp,
) -> Result<bool, HandlerError> {
    let sql = format!(
        "UPDATE loops.output
         SET state = $2,
             reason = coalesce($3, CASE WHEN state = 'failed' THEN NULL ELSE reason END),
             resolved_by = coalesce($4, resolved_by), updated_at = $5
         WHERE {column} = $1
           AND state NOT IN ('test', 'recorded')
           AND state <> $2
           AND ($6::text IS NULL OR state = $6)"
    );
    let done = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(value)
        .bind(update.state)
        .bind(&update.reason)
        .bind(resolved_by)
        .bind(at)
        .bind(update.only_from)
        .execute(&mut **tx)
        .await
        .map_err(store)?;
    Ok(done.rows_affected() > 0)
}

async fn has_output(tx: &mut Tx, column: &str, value: &str) -> Result<bool, HandlerError> {
    let sql = format!("SELECT EXISTS (SELECT 1 FROM loops.output WHERE {column} = $1)");
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(value)
        .fetch_one(&mut **tx)
        .await
        .map_err(store)
}

/// Whether the run `(loop number, run number)` has not ended.
async fn run_is_open(
    tx: &mut Tx,
    (loop_number, run_number): (i64, i64),
) -> Result<bool, HandlerError> {
    sqlx::query_scalar(
        "SELECT coalesce(bool_or(r.status IN ('queued', 'running')), false)
         FROM loops.run r JOIN loops.loop l ON l.id = r.loop_id
         WHERE l.number = $1 AND r.number = $2",
    )
    .bind(loop_number)
    .bind(run_number)
    .fetch_one(&mut **tx)
    .await
    .map_err(store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn run_numbers_parse_a_run_reference_only() {
        assert_eq!(run_numbers("L-3/run-5"), Some((3, 5)));
        assert_eq!(run_numbers("L-3"), None);
        assert_eq!(run_numbers("user"), None);
        assert_eq!(run_numbers("TH-3/run-5"), None);
    }

    #[test]
    fn every_event_has_a_state_and_the_rest_do_not() {
        for (event, state) in [
            (PROPOSAL_APPROVED, "accepted"),
            (PROPOSAL_APPLIED, "accepted"),
            (PROPOSAL_AUTO_APPLIED, "applied"),
            (PROPOSAL_REJECTED, "rejected"),
            (PROPOSAL_EXPIRED, "expired"),
            (PROPOSAL_WITHDRAWN, "withdrawn"),
            (PROPOSAL_FAILED, "failed"),
            (PROPOSAL_REVERTED, "rejected"),
            (SUGGESTION_ACCEPTED, "accepted"),
            (SUGGESTION_DISMISSED, "rejected"),
        ] {
            assert_eq!(
                update_of(event, &json!({})).unwrap().state,
                state,
                "{event}"
            );
        }
        assert!(update_of("review.proposal.submitted", &json!({})).is_none());
        let rejected = update_of(PROPOSAL_REJECTED, &json!({"reason_code": "wrong"})).unwrap();
        assert_eq!(rejected.reason.as_deref(), Some("wrong"));
    }
}
