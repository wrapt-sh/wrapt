//! The shell's retention steps (plan D14, SV7 D5): the shell's tables do not grow without bound.
//! The platform sweeper runs them through [`ShellPrivacy::expire`](crate::ShellPrivacy), which
//! replaced the `shell.retention` job; [`purge`] is the work.
//!
//! * done and resolved Inbox items are deleted 180 days after their last change, and their
//!   `inbox_occurrence` rows keep `item_id = null`: a detached occurrence is the guard that stops
//!   a redelivered event from raising a second item (plan D2). It is deleted only when it is
//!   older than the `shell.inbox_occurrence` horizon (90 days by default) AND older than the
//!   replay bound of the event feed ([`wrapt_events::retention::purgeable_before`]): once its
//!   event is out of the outbox it cannot be delivered again, so the guard is no longer needed
//!   (ADR-0090, retention D4);
//! * `processed_event` rows are deleted after 90 days (the remaining consumers are idempotent by
//!   construction);
//! * email deliveries are deleted 90 days after they finished, and a delivery still `pending` 48
//!   hours after its last update is marked `failed`/`abandoned` with its content dropped (plan D10);
//! * comments of purged or erased subjects are deleted ([`delete_comments_of_gone_subjects`]).
//! * MCP tool request results are deleted after 24 hours (MCP2 R4).
//! * push subscriptions are deleted 90 days after their last successful send, or creation (OS3f).
//! * test proposals are deleted seven days after creation, ordinary proposals two calendar
//!   years after their last update; in-flight operations are kept (SV8b D16). Their transitions
//!   cascade, and their PC entities are deleted and purged in the same transaction.
//!
//! Every step runs in batches of its own transactions, so it can be stopped and rerun. Proposals
//! whose entity, or whose target, is under legal hold are kept (SV7 D6).

use jiff::SignedDuration;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_privacy_api::LegalHolds;
use wrapt_shell_api::ShellError;

use crate::ShellDeps;
use crate::comments::delete_comments_of_gone_subjects;
use crate::inbox::internal;

/// Done and resolved items are kept this many days after their last change.
pub const ITEM_DAYS: i64 = 180;
/// `processed_event` rows are kept this many days.
pub const PROCESSED_EVENT_DAYS: i64 = 90;
/// Detached inbox occurrences are kept this many days (and until their event leaves the feed).
pub const INBOX_OCCURRENCE_DAYS: i64 = 90;
/// Test proposals are kept this many days after creation.
pub const TEST_PROPOSAL_DAYS: i64 = 7;
/// Finished deliveries are kept this many days.
pub const DELIVERY_DAYS: i64 = 90;
/// A delivery still `pending` this many hours after its last update is abandoned.
pub const DELIVERY_STALE_HOURS: i64 = 48;
/// Push subscriptions idle this many days are deleted (OS3f).
pub const PUSH_SUBSCRIPTION_DAYS: i64 = crate::push::SUBSCRIPTION_IDLE_DAYS;
/// MCP tool request results are kept this many hours.
pub const TOOL_REQUEST_HOURS: i64 = 24;

const BATCH: i64 = 500;
const MAX_BATCHES: u32 = 200;
const PROPOSAL_BATCH: i64 = 200;
/// Detached occurrences deleted per statement.
const OCCURRENCE_BATCH: i64 = 5_000;
/// Statements per run: at most 40 x 5,000 rows, the rest waits for the next sweep.
const OCCURRENCE_ROUNDS: u32 = 40;

/// Where retention cuts: rows older than these instants go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cutoffs {
    /// Done and resolved items last changed before this go.
    pub items_before: Timestamp,
    /// `processed_event` rows processed before this go.
    pub processed_events_before: Timestamp,
    /// Detached inbox occurrences of events that occurred before this go, if their event has
    /// also left the replayable feed.
    pub inbox_occurrences_before: Timestamp,
    /// Test proposals created at or before this go, unless an operation is in flight.
    pub test_proposals_before: Timestamp,
    /// Ordinary proposals updated at or before this go, unless an operation is in flight.
    pub proposals_before: Timestamp,
    /// Deliveries finished before this go.
    pub deliveries_before: Timestamp,
    /// Deliveries still `pending` and last updated before this are abandoned.
    pub deliveries_stale_before: Timestamp,
    /// Tool request results created before this go.
    pub tool_requests_before: Timestamp,
    /// Push subscriptions without a successful send (or creation) since this go.
    pub push_subscriptions_before: Timestamp,
}

impl Cutoffs {
    /// The policy's cutoffs as of `now`: 180, 90 and 7 days, and two calendar years in UTC.
    #[must_use]
    pub fn policy(now: Timestamp) -> Self {
        Self {
            items_before: days_back(now, ITEM_DAYS),
            processed_events_before: days_back(now, PROCESSED_EVENT_DAYS),
            inbox_occurrences_before: days_back(now, INBOX_OCCURRENCE_DAYS),
            test_proposals_before: days_back(now, TEST_PROPOSAL_DAYS),
            proposals_before: Timestamp::from_jiff(
                now.as_jiff()
                    .to_zoned(jiff::tz::TimeZone::UTC)
                    .checked_sub(jiff::Span::new().years(2))
                    .map_or(jiff::Timestamp::MIN, |at| at.timestamp()),
            ),
            deliveries_before: days_back(now, DELIVERY_DAYS),
            deliveries_stale_before: Timestamp::from_jiff(
                now.as_jiff()
                    .checked_sub(SignedDuration::from_hours(DELIVERY_STALE_HOURS))
                    .unwrap_or(jiff::Timestamp::MIN),
            ),
            tool_requests_before: Timestamp::from_jiff(
                now.as_jiff()
                    .checked_sub(SignedDuration::from_hours(TOOL_REQUEST_HOURS))
                    .unwrap_or(jiff::Timestamp::MIN),
            ),
            push_subscriptions_before: days_back(now, PUSH_SUBSCRIPTION_DAYS),
        }
    }

    /// The cutoffs the sweeper passed for the shell's rules. A rule the sweep carries no cutoff
    /// for (it has none) keeps its rows: its cutoff is the Unix epoch, before any row.
    #[must_use]
    pub fn from_rules(c: &wrapt_privacy_api::Cutoffs) -> Self {
        let none = Timestamp::from_jiff(jiff::Timestamp::UNIX_EPOCH);
        let of = |rule: &str| c.cutoff(rule).unwrap_or(none);
        Self {
            items_before: of("shell.inbox_done"),
            processed_events_before: of("shell.processed_event"),
            inbox_occurrences_before: of("shell.inbox_occurrence"),
            test_proposals_before: of("shell.test_proposal"),
            proposals_before: of("shell.proposal"),
            deliveries_before: of("shell.delivery"),
            deliveries_stale_before: of("shell.delivery_stale"),
            tool_requests_before: of("shell.tool_request"),
            push_subscriptions_before: of("shell.push_subscription"),
        }
    }

    /// All cutoffs at `at`: old rows eligible for retention go.
    #[must_use]
    pub fn at(at: Timestamp) -> Self {
        Self {
            items_before: at,
            processed_events_before: at,
            inbox_occurrences_before: at,
            test_proposals_before: at,
            proposals_before: at,
            deliveries_before: at,
            deliveries_stale_before: at,
            tool_requests_before: at,
            push_subscriptions_before: at,
        }
    }
}

fn days_back(now: Timestamp, days: i64) -> Timestamp {
    Timestamp::from_jiff(
        now.as_jiff()
            .checked_sub(SignedDuration::from_hours(24 * days))
            .unwrap_or(jiff::Timestamp::MIN),
    )
}

/// What one retention run deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RetentionReport {
    /// MCP write results older than their 24-hour replay horizon.
    pub tool_requests_deleted: u64,
    /// Done and resolved items.
    pub items_deleted: u64,
    /// `processed_event` rows.
    pub processed_events_deleted: u64,
    /// Detached inbox occurrences.
    pub inbox_occurrences_deleted: u64,
    /// Comments of purged or erased subjects.
    pub comments_deleted: u64,
    /// Ordinary proposals, excluding in-flight operations and held ones.
    pub proposals_deleted: u64,
    /// Test proposals, excluding in-flight operations and held ones.
    pub test_proposals_deleted: u64,
    /// Deliveries finished more than 90 days ago.
    pub deliveries_deleted: u64,
    /// Deliveries `pending` for more than 48 hours, marked `failed`/`abandoned`.
    pub deliveries_abandoned: u64,
    /// Push subscriptions idle for more than 90 days.
    pub push_subscriptions_deleted: u64,
}

/// Runs the shell's retention steps with `cutoffs`.
///
/// # Errors
/// [`ShellError::Internal`] for a storage failure.
pub async fn purge(
    deps: &ShellDeps,
    cx: &Ctx,
    cutoffs: Cutoffs,
    holds: &LegalHolds,
) -> Result<RetentionReport, ShellError> {
    let tool_requests_deleted = delete_batches(
        deps,
        cx,
        "DELETE FROM shell.tool_request WHERE (actor_key, idempotency_key) IN ( \
             SELECT actor_key, idempotency_key FROM shell.tool_request \
             WHERE created_at < $1 ORDER BY created_at LIMIT $2 FOR UPDATE SKIP LOCKED)",
        cutoffs.tool_requests_before,
    )
    .await?;
    let items_deleted = delete_batches(
        deps,
        cx,
        "WITH gone AS ( \
             SELECT id FROM shell.inbox_item \
             WHERE state IN ('done', 'resolved') AND updated_at < $1 \
             ORDER BY id LIMIT $2 FOR UPDATE), \
         detached AS ( \
             UPDATE shell.inbox_occurrence SET item_id = NULL \
             WHERE item_id IN (SELECT id FROM gone)) \
         DELETE FROM shell.inbox_item WHERE id IN (SELECT id FROM gone)",
        cutoffs.items_before,
    )
    .await?;
    let processed_events_deleted = delete_batches(
        deps,
        cx,
        "DELETE FROM shell.processed_event WHERE (consumer, event_id) IN ( \
             SELECT consumer, event_id FROM shell.processed_event \
             WHERE processed_at < $1 ORDER BY processed_at LIMIT $2)",
        cutoffs.processed_events_before,
    )
    .await?;
    let inbox_occurrences_deleted =
        delete_detached_occurrences(deps, cx, cutoffs.inbox_occurrences_before).await?;
    let comments_deleted = delete_comments_of_gone_subjects(deps, cx).await?;
    let (test_proposals_deleted, proposals_deleted) =
        delete_proposals(deps, cx, cutoffs, holds).await?;
    let deliveries_deleted = delete_batches(
        deps,
        cx,
        "DELETE FROM shell.delivery WHERE id IN ( \
             SELECT id FROM shell.delivery \
             WHERE finished_at IS NOT NULL AND finished_at < $1 \
             ORDER BY finished_at LIMIT $2 FOR UPDATE SKIP LOCKED)",
        cutoffs.deliveries_before,
    )
    .await?;
    let deliveries_abandoned =
        abandon_stale_deliveries(deps, cx, cutoffs.deliveries_stale_before).await?;
    let push_subscriptions_deleted =
        crate::push::sweep_idle(deps, cx, cutoffs.push_subscriptions_before).await?;
    Ok(RetentionReport {
        push_subscriptions_deleted,
        tool_requests_deleted,
        items_deleted,
        processed_events_deleted,
        inbox_occurrences_deleted,
        comments_deleted,
        proposals_deleted,
        test_proposals_deleted,
        deliveries_deleted,
        deliveries_abandoned,
    })
}

/// Deletes detached occurrences (`item_id IS NULL`) older than `before` and older than the replay
/// bound of the event feed, in statements of at most [`OCCURRENCE_BATCH`] rows, each its own
/// short transaction.
///
/// A detached occurrence is what stops a redelivered event from raising a second item (the
/// `inbox.items` consumer inserts it before anything else and skips the draft when it exists),
/// so it goes only when its event can no longer be delivered: `at` is the event's `occurred_at`,
/// and every event not in the outbox occurred before `purgeable_before`. When that bound is
/// unknown nothing is deleted. A direct raise (`InboxService::raise`) writes an occurrence under
/// a fresh id, which nothing redelivers; it is held to the same rule, which is only stricter.
async fn delete_detached_occurrences(
    deps: &ShellDeps,
    cx: &Ctx,
    before: Timestamp,
) -> Result<u64, ShellError> {
    // The rule has no cutoff (the setting is 0, keep): the epoch cutoff matches no row.
    if before == Timestamp::from_jiff(jiff::Timestamp::UNIX_EPOCH) {
        return Ok(0);
    }
    let Some(bound) = wrapt_events::retention::purgeable_before(&deps.db, cx)
        .await
        .map_err(internal)?
    else {
        tracing::warn!(
            "inbox occurrence purge skipped: the retained outbox range is unknown, so a \
             redelivery cannot be ruled out"
        );
        return Ok(0);
    };
    let limit = before.min(bound);
    let mut total = 0;
    for _ in 0..OCCURRENCE_ROUNDS {
        let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
            .await
            .map_err(internal)?;
        let done = sqlx::query(
            "DELETE FROM shell.inbox_occurrence WHERE (event_id, recipient_id, type_id) IN ( \
                 SELECT event_id, recipient_id, type_id FROM shell.inbox_occurrence \
                 WHERE item_id IS NULL AND at < $1 ORDER BY at LIMIT $2 FOR UPDATE SKIP LOCKED)",
        )
        .bind(limit)
        .bind(OCCURRENCE_BATCH)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
        tx.commit().await.map_err(internal)?;
        total += done.rows_affected();
        if i64::try_from(done.rows_affected()).unwrap_or(i64::MAX) < OCCURRENCE_BATCH {
            break;
        }
    }
    Ok(total)
}

/// Marks deliveries still `pending` and last updated before `before` as `failed`/`abandoned`
/// (content dropped), in batches. A finished row no longer matches, so the loop ends.
async fn abandon_stale_deliveries(
    deps: &ShellDeps,
    cx: &Ctx,
    before: Timestamp,
) -> Result<u64, ShellError> {
    let mut total = 0;
    for _ in 0..MAX_BATCHES {
        let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
            .await
            .map_err(internal)?;
        let done = sqlx::query(
            "UPDATE shell.delivery SET status = 'failed', reason = 'abandoned', content = NULL, \
                 finished_at = $3, updated_at = $3 \
             WHERE id IN ( \
                 SELECT id FROM shell.delivery WHERE status = 'pending' AND updated_at < $1 \
                 ORDER BY updated_at LIMIT $2 FOR UPDATE SKIP LOCKED)",
        )
        .bind(before)
        .bind(BATCH)
        .bind(cx.now())
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
        tx.commit().await.map_err(internal)?;
        total += done.rows_affected();
        if i64::try_from(done.rows_affected()).unwrap_or(i64::MAX) < BATCH {
            break;
        }
    }
    Ok(total)
}

/// Deletes expired proposals that are not held; returns the test and the ordinary count.
async fn delete_proposals(
    deps: &ShellDeps,
    cx: &Ctx,
    cutoffs: Cutoffs,
    holds: &LegalHolds,
) -> Result<(u64, u64), ShellError> {
    let held: Vec<Uuid> = holds.iter().collect();
    let (mut tests, mut ordinary) = (0, 0);
    for _ in 0..MAX_BATCHES {
        let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
            .await
            .map_err(internal)?;
        // Lock the eligibility check with the row. An operation cannot start between this
        // check and deletion, and an ACL sync or decision finishes before it is rechecked.
        let rows: Vec<(Uuid, bool)> = sqlx::query_as(
            "SELECT id, test FROM shell.proposal WHERE op IS NULL AND \
             ((test AND created_at <= $1) OR (NOT test AND updated_at <= $2)) \
             AND NOT (id = ANY($4) OR target_id = ANY($4)) \
             ORDER BY id LIMIT $3 FOR UPDATE SKIP LOCKED",
        )
        .bind(cutoffs.test_proposals_before)
        .bind(cutoffs.proposals_before)
        .bind(PROPOSAL_BATCH)
        .bind(&held)
        .fetch_all(&mut *tx)
        .await
        .map_err(internal)?;
        let ids: Vec<Uuid> = rows.iter().map(|r| r.0).collect();
        for id in &ids {
            deps.graph.delete(&mut tx, *id).await.map_err(internal)?;
            deps.graph.purge(&mut tx, *id).await.map_err(internal)?;
        }
        sqlx::query("DELETE FROM shell.proposal WHERE id = ANY($1)")
            .bind(&ids)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
        tx.commit().await.map_err(internal)?;
        tests += u64::try_from(rows.iter().filter(|r| r.1).count()).unwrap_or(0);
        ordinary += u64::try_from(rows.iter().filter(|r| !r.1).count()).unwrap_or(0);
        if i64::try_from(ids.len()).unwrap_or(i64::MAX) < PROPOSAL_BATCH {
            break;
        }
    }
    Ok((tests, ordinary))
}

/// Runs `sql` (a bounded delete taking the cutoff and the batch size) until it deletes less than
/// a batch, each run in its own transaction.
async fn delete_batches(
    deps: &ShellDeps,
    cx: &Ctx,
    sql: &'static str,
    before: Timestamp,
) -> Result<u64, ShellError> {
    let mut total = 0;
    for _ in 0..MAX_BATCHES {
        let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
            .await
            .map_err(internal)?;
        let done = sqlx::query(sql)
            .bind(before)
            .bind(BATCH)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
        tx.commit().await.map_err(internal)?;
        total += done.rows_affected();
        if i64::try_from(done.rows_affected()).unwrap_or(i64::MAX) < BATCH {
            break;
        }
    }
    Ok(total)
}
