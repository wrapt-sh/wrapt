//! Admin functions on consumers (plan 5.1, D9): resetting a cursor, unblocking a consumer and
//! replaying its parked events.

use std::pin::Pin;

use std::future::Future;
use wrapt_core::Ctx;
use wrapt_db::{Db, DbError, Tx};

use crate::SCHEMA;
use crate::consumer::ConsumerSpec;
use crate::error::EventsError;
use crate::registry::Events;
use wrapt_jobs::LeaderToken;

use crate::runner::{Delivery, Reason, deliver, read_events};

/// What [`replay_parked`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplayOutcome {
    /// Dead letters whose event was handed to the handler again.
    pub replayed: u32,
    /// Of those, the ones the handler accepted (`resolved_at` is set).
    pub resolved: u32,
    /// Unresolved dead letters left after the replay (failed again, or the event is gone).
    pub still_parked: u32,
}

/// Moves the cursor of `name` to `to_feed_seq`, creating the cursor row when there is none: the
/// events after it are delivered again (the handlers deduplicate). A runner mid-batch loses its
/// next compare-and-set and ends the batch. It does not change the consumer's state.
///
/// # Errors
/// A cursor outside the published feed, or a database error.
pub async fn reset_cursor(
    db: &Db,
    cx: &Ctx,
    name: &str,
    to_feed_seq: i64,
) -> Result<(), EventsError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    crate::admin::reset_cursor_in(&mut tx, name, to_feed_seq)
        .await
        .map_err(|e| match e {
            crate::admin::AdminError::Events(e) => e,
            _ => EventsError::Jobs(wrapt_jobs::JobsError::Invalid(
                "cursor must be within the feed".into(),
            )),
        })?;
    tx.commit().await?;
    Ok(())
}

/// Puts a blocked consumer back to `active` and clears `blocked_reason` and `last_error`; a
/// running `run` picks it up within a second and retries the event it blocked on.
///
/// # Errors
/// A database error.
pub async fn unblock(db: &Db, cx: &Ctx, name: &str) -> Result<(), EventsError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    crate::admin::unblock_in(&mut tx, name).await?;
    tx.commit().await?;
    Ok(())
}

/// Hands the unresolved dead letters of consumer `name` to its handler again, in `feed_seq`
/// order, and sets `resolved_at` on each one the handler accepts; the others stay parked with
/// their new error. The cursor is not touched.
///
/// # Errors
/// [`EventsError::UnknownConsumer`] when `events` has no consumer `name`; a database error.
pub async fn replay_parked(
    events: &Events,
    db: &Db,
    cx: &Ctx,
    name: &str,
) -> Result<ReplayOutcome, EventsError> {
    let spec = events
        .consumer_spec(name)
        .ok_or_else(|| EventsError::UnknownConsumer(name.to_owned()))?;
    let never = std::pin::pin!(std::future::pending::<()>());
    let (outcome, _) = replay(events, spec, db, cx, None, never, None).await?;
    Ok(outcome)
}

/// Hands one event that consumer `name` has set aside to its handler again. `Some(true)` when the
/// handler accepted it; `None` when it was settled meanwhile. The caller audits it.
///
/// # Errors
/// [`EventsError::UnknownConsumer`] when `events` has no consumer `name`; a database error.
pub async fn retry_parked(
    events: &Events,
    db: &Db,
    cx: &Ctx,
    name: &str,
    id: uuid::Uuid,
) -> Result<Option<bool>, EventsError> {
    let spec = events
        .consumer_spec(name)
        .ok_or_else(|| EventsError::UnknownConsumer(name.to_owned()))?;
    let never = std::pin::pin!(std::future::pending::<()>());
    retry_one(events, spec, db, cx, id, never, None, false).await
}

/// The shared replay: `reason` restricts it to dead letters of that reason. The flag says the
/// shutdown arrived during a backoff sleep or between two events.
pub(crate) async fn replay<S: Future<Output = ()>>(
    events: &Events,
    spec: &ConsumerSpec,
    db: &Db,
    cx: &Ctx,
    reason: Option<Reason>,
    mut shutdown: Pin<&mut S>,
    leader: Option<&LeaderToken>,
) -> Result<(ReplayOutcome, bool), EventsError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let letters = parked(&mut tx, spec.name, reason, None).await?;
    tx.commit().await?;

    let mut outcome = ReplayOutcome::default();
    for (letter, _, _) in letters {
        // A graceful stop (or a shutdown) ends the replay between events: the current event was
        // finished and resolved; start no other.
        if leader.is_some_and(|l| l.stopping().is_cancelled()) {
            return Ok((outcome, true));
        }
        tokio::select! {
            biased;
            () = shutdown.as_mut() => return Ok((outcome, true)),
            () = std::future::ready(()) => {}
        }
        let retried = retry_one(
            events,
            spec,
            db,
            cx,
            letter,
            shutdown.as_mut(),
            leader,
            false,
        )
        .await;
        let retried = match retried {
            Ok(retried) => retried,
            // The startup replay (a reason is given) skips a letter that cannot be retried, so
            // one bad letter does not restart the whole replay forever; it stays parked. A transient (availability) error is returned instead, so the
            // runner retries the whole replay rather than marking it done.
            Err(error) if reason.is_some() && !is_transient(&error) => {
                tracing::error!(consumer = spec.name, dead_letter = %letter, %error, "replaying a parked event failed; skipping it");
                outcome.still_parked += 1;
                continue;
            }
            Err(error) => return Err(error),
        };
        match retried {
            Some(resolved) => {
                outcome.replayed += 1;
                if resolved {
                    outcome.resolved += 1;
                } else {
                    outcome.still_parked += 1;
                }
            }
            None => outcome.still_parked += 1,
        }
    }
    Ok((outcome, false))
}

/// Shared single-delivery path for ordinary replay and audited administration. The row lock
/// is not held across the handler; the result is written only while the letter is unresolved.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn retry_one<S: Future<Output = ()>>(
    events: &Events,
    spec: &ConsumerSpec,
    db: &Db,
    cx: &Ctx,
    id: uuid::Uuid,
    mut shutdown: Pin<&mut S>,
    leader: Option<&LeaderToken>,
    audited: bool,
) -> Result<Option<bool>, EventsError> {
    // Read without a lock and commit: the handler runs outside any transaction, so no row lock
    // or open transaction is held across it. The result is written under `resolved_at IS NULL`.
    let mut read_tx = Tx::begin(db, SCHEMA, cx).await?;
    let letter = parked(&mut read_tx, spec.name, None, Some(id)).await?;
    read_tx.commit().await?;
    let Some((_, event_id, feed_seq)) = letter.into_iter().next() else {
        return Ok(None);
    };
    let found = read_events(db, cx, &[feed_seq]).await?;
    let Some(event) = found.into_iter().find(|e| e.id.as_uuid() == event_id) else {
        return Ok(None);
    };
    let delivery = deliver(events, spec, db, cx, event, shutdown.as_mut(), leader).await;
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let failure = match delivery {
        Delivery::Interrupted | Delivery::Lost | Delivery::Deferred(_) => return Ok(None),
        Delivery::Done => None,
        Delivery::Failed {
            reason,
            error,
            attempts,
        } => Some((reason, error, attempts)),
    };
    let resolved = failure.is_none();
    let (reason, error, attempts) = failure.map_or((None, None, 0), |(reason, error, attempts)| {
        (Some(reason.as_str()), Some(error), i64::from(attempts))
    });
    let written: bool = sqlx::query_scalar("SELECT wrapt_api_v1.consumer_retried($1, $2, $3, $4)")
        .bind(id)
        .bind(reason)
        .bind(error)
        .bind(attempts)
        .fetch_one(&mut *tx)
        .await?;
    if !written {
        // Another caller resolved it while the handler ran; that result stands.
        return Ok(None);
    }
    if audited {
        let mut draft=crate::AuditDraft::new(crate::AuditCategory::Security,"events.dead_letter.retried",crate::AuditOutcome::Success)
            .details(serde_json::json!({"consumer":spec.name,"dead_letter_id":id,"event_id":event_id,"resolved":resolved}));
        draft.request_id = Some(cx.request_id());
        crate::audit::record(&mut tx, draft).await?;
    }
    tx.commit().await?;
    Ok(Some(resolved))
}

/// Whether a failed retry may heal by itself: the database was unavailable, or the lease failed.
/// The startup replay returns such an error (so the runner retries the replay) and skips only a
/// letter that fails deterministically.
/// The unresolved dead letters of a consumer, oldest first: id, event and position in the feed.
async fn parked(
    tx: &mut Tx,
    consumer: &str,
    reason: Option<Reason>,
    id: Option<uuid::Uuid>,
) -> Result<Vec<(uuid::Uuid, uuid::Uuid, i64)>, EventsError> {
    Ok(sqlx::query_as(
        "SELECT id, event_id, feed_seq FROM wrapt_api_v1.consumer_parked($1, $2, $3)",
    )
    .bind(consumer)
    .bind(reason.map(Reason::as_str))
    .bind(id)
    .fetch_all(&mut **tx)
    .await?)
}

fn is_transient(error: &EventsError) -> bool {
    matches!(
        error,
        EventsError::Db(DbError::Unavailable { .. }) | EventsError::Jobs(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_db::Unavailable;

    #[test]
    fn only_availability_errors_are_transient() {
        let down = EventsError::Db(DbError::Unavailable {
            reason: Unavailable::Connection,
            error: sqlx::Error::PoolTimedOut,
        });
        assert!(is_transient(&down));
        assert!(!is_transient(&EventsError::Db(DbError::NotFound)));
        assert!(!is_transient(&EventsError::UnknownType("x".to_owned())));
    }
}
