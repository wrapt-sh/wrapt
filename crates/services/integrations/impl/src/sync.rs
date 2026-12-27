//! The sync handler (D12, `integrations.sync`) and the two daily schedules, reconcile and purge.
//!
//! A run's state lives in the connection's `sync_cursor` row, never in the job's arguments:
//! `cursor`, `mode`, `run_started_at` and a `revision` counter. One job runs every page of a run:
//! after each non-final page is committed the handler returns `Snooze(1 s)`, so the same job
//! (and its unique key) runs again without using an attempt. `run_started_at` is the
//! run's watermark, kept across continuations; a successful reconcile stores it as
//! `reconciled_at`, so anything updated after the run began falls in the next run's window.
//!
//! A run that ends on a `done` page keeps that page's `cursor` as the stream's resting state,
//! handed to the next run's first call (`None` clears it). A run that ends in `error` restores the
//! resting cursor it started from, never the mid-run one: the run's start is snapshotted in the
//! stored cursor (`run_resting`, hidden from the connector). A connector with incremental sync tokens (Google) relies on it; GitHub returns
//! `None` when done, so nothing changes for them (SV3b D10).

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_integrations_api::dto::{ConnectionId, Status};
use wrapt_integrations_api::sdk::{Budget, ConnectorError, CredentialKind, SyncMode};
use wrapt_jobs::{JobDraft, JobError};

use crate::SCHEMA;
use crate::connections::SYNC_KIND;
use crate::credentials::INACTIVE_RETENTION_DAYS;
use crate::deliveries::DELIVERY_RETENTION_DAYS;
use crate::error::{CoreError, CoreResult};
use crate::events::emit_item_in_projects;
use crate::jobs::{error_code, job_error};
use crate::rows::{self, ConnRow, select_conn};
use crate::service::Integrations;
use crate::util::{
    after_error, minus_days, plus_secs, split_pending, take_resting, with_pending, with_resting,
};

/// Wall-clock budget of one page fetch (D12).
const DEADLINE_SECS: i64 = 30;
/// Pages one connector call may fetch.
const MAX_PAGES: u32 = 20;
/// How far back a first reconcile looks.
const FIRST_RECONCILE_DAYS: i64 = 7;
/// The pause between two pages of one run.
const NEXT_PAGE_DELAY: Duration = Duration::from_secs(1);

/// The arguments of `integrations.sync`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncArgs {
    /// The connection.
    pub connection_id: Uuid,
    /// The stream to sync.
    pub stream: String,
    /// The mode the run starts in (a run under way keeps its stored mode).
    pub mode: SyncMode,
}

#[derive(Debug, FromRow)]
struct CursorRow {
    cursor: Option<Value>,
    status: String,
    mode: Option<String>,
    run_started_at: Option<Timestamp>,
    revision: i64,
    reconciled_at: Option<Timestamp>,
    polled_through: Option<Timestamp>,
}

/// How long a sync of a stream whose plugin is not enabled waits before it looks again.
const STREAM_OFF_RETRY: std::time::Duration = std::time::Duration::from_secs(300);

fn job_failure(error: &CoreError) -> JobError {
    tracing::warn!(%error, "integrations: sync failed");
    JobError::retryable("internal error")
}

impl Integrations {
    /// Runs one invocation of a sync run: fetches the next page, commits its items and the new
    /// cursor, and asks to be run again (`Snooze`) unless the run is complete.
    ///
    /// # Errors
    /// The job outcome, as for [`process_delivery`](Self::process_delivery).
    pub async fn run_sync(
        &self,
        args: &SyncArgs,
        attempt: u32,
        max_attempts: u32,
    ) -> Result<(), JobError> {
        self.run_sync_inner(args, attempt, max_attempts)
            .await
            .unwrap_or_else(|e| Err(job_failure(&e)))
    }

    #[allow(clippy::too_many_lines)]
    async fn run_sync_inner(
        &self,
        args: &SyncArgs,
        attempt: u32,
        max_attempts: u32,
    ) -> CoreResult<Result<(), JobError>> {
        let cx = self.system_cx();
        let now = self.clock().now();
        let id = args.connection_id;
        let stream = args.stream.as_str();
        if !self.stream_runs(stream) {
            // The stream's plugin is not enabled: leave the cursor as it is and look again later.
            return Ok(Err(JobError::snooze(STREAM_OFF_RETRY)));
        }

        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let row = rows::load(&mut tx, id, false).await?;
        let cursor_row = sqlx::query_as::<_, CursorRow>(
            "SELECT cursor, status, mode, run_started_at, revision, reconciled_at, \
             polled_through FROM integrations.sync_cursor WHERE connection_id = $1 AND stream = $2",
        )
        .bind(id)
        .bind(stream)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let (Some(row), Some(cursor_row)) = (row, cursor_row) else {
            return Ok(Ok(()));
        };
        if row.status()? != Status::Active || cursor_row.status == "paused" {
            return Ok(Ok(()));
        }
        if !self.provider_available(&row.provider) {
            tracing::info!(
                connection_id = %row.id, provider = %row.provider,
                "integrations: sync skipped, the plugin of the provider is not enabled"
            );
            return Ok(Ok(()));
        }
        let Some(source) = self.connector(&row.provider).and_then(|c| c.sync()) else {
            return Ok(Err(JobError::permanent(
                "no_sync",
                "the provider has no sync",
            )));
        };

        // The first invocation of a run sets its state; a continuation reads it.
        let (revision, mode, run_started_at) = if cursor_row.status == "running" {
            (
                cursor_row.revision,
                cursor_row
                    .mode
                    .as_deref()
                    .and_then(SyncMode::parse)
                    .unwrap_or(args.mode),
                cursor_row.run_started_at.unwrap_or(now),
            )
        } else {
            let resting_at_start = take_resting(split_pending(cursor_row.cursor.clone()).0).0;
            let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
            let started: Option<i64> = sqlx::query_scalar(
                "UPDATE integrations.sync_cursor SET status = 'running', mode = $3, \
                 run_started_at = $4, last_run_at = $4, last_error = NULL, \
                 cursor = $6, revision = revision + 1 \
                 WHERE connection_id = $1 AND stream = $2 AND revision = $5 AND status <> 'paused' \
                 RETURNING revision",
            )
            .bind(id)
            .bind(stream)
            .bind(args.mode.as_str())
            .bind(now)
            .bind(cursor_row.revision)
            // The resting cursor this run starts from (a run's own pending scope is not part of it).
            .bind(with_resting(None, resting_at_start.as_ref()))
            .fetch_optional(&mut *tx)
            .await?;
            let Some(revision) = started else {
                tx.rollback().await?;
                return Ok(Ok(())); // lost a race with another writer
            };
            tx.commit().await?;
            (revision, args.mode, now)
        };

        // A reconcile reads from the previous reconcile's start; an incremental run from the
        // start of the last completed run of the stream (`polled_through`), or a week back.
        let since = match mode {
            SyncMode::Reconcile => Some(
                cursor_row
                    .reconciled_at
                    .unwrap_or_else(|| minus_days(run_started_at, FIRST_RECONCILE_DAYS)),
            ),
            SyncMode::Incremental => Some(
                cursor_row
                    .polled_through
                    .unwrap_or_else(|| minus_days(run_started_at, FIRST_RECONCILE_DAYS)),
            ),
            SyncMode::Backfill => None,
        };
        let budget = Budget {
            deadline: plus_secs(now, DEADLINE_SECS),
            max_pages: MAX_PAGES,
            since,
        };
        // The credential generation this invocation runs with: a lost grant is only the
        // connection's if no reconnect replaced the credential meanwhile.
        let generation = {
            let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
            let generation = self.refresh_generation(&mut tx, id).await?;
            tx.rollback().await?;
            generation
        };
        let ctx = self.conn_ctx_for_row(&row)?;
        // Backfills requested while the run is under way wait beside the connector's cursor.
        let (own_cursor, _) = take_resting(split_pending(cursor_row.cursor.clone()).0);
        let page = match source.sync(&ctx, stream, mode, own_cursor, budget).await {
            Ok(page) => page,
            Err(error) => {
                self.record_sync_error(id, stream, &error, generation, attempt, max_attempts)
                    .await?;
                return Ok(Err(job_error(&error, self.clock().now())));
            }
        };

        // The projects that bind each item's resource are read before the transaction opens.
        let routes = self.item_projects(&page.items).await?;
        // One transaction per page: the items and the cursor, with a compare-and-set on the
        // revision (a lost race rolls back, so nothing is emitted twice).
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        // Lock order: the connection row first, then the cursor row (see `rows::load`).
        let locked = rows::load(&mut tx, id, true).await?;
        let current: Option<(i64, String, Option<Value>)> = sqlx::query_as(
            "SELECT revision, status, cursor FROM integrations.sync_cursor \
             WHERE connection_id = $1 AND stream = $2 FOR UPDATE",
        )
        .bind(id)
        .bind(stream)
        .fetch_optional(&mut *tx)
        .await?;
        // Read under the lock: a delivery may have added a pending backfill since the fetch.
        let (pending, resting) = match current {
            Some((current_revision, status, cursor))
                if current_revision == revision && status == "running" =>
            {
                let (own, pending) = split_pending(cursor);
                (pending, take_resting(own).1)
            }
            _ => {
                tx.rollback().await?;
                return Ok(Ok(()));
            }
        };
        let Some(locked) = locked.filter(|r| r.status == "active") else {
            tx.rollback().await?;
            return Ok(Ok(()));
        };
        let acl = locked.acl();
        for (item, projects) in page.items.iter().zip(&routes) {
            emit_item_in_projects(self.events(), &mut tx, item, acl.clone(), projects).await?;
        }
        let mut done = page.done;
        if done && let Some(scope) = &pending {
            // The run is over; the backfill requested meanwhile is the next run, in this job.
            // Its mode is a backfill, whatever the run it follows.
            sqlx::query(
                "UPDATE integrations.sync_cursor SET cursor = $3, mode = 'backfill', \
                 reconciled_at = CASE WHEN mode = 'reconcile' THEN run_started_at \
                                      ELSE reconciled_at END, \
                 polled_through = CASE WHEN mode IN ('backfill', 'incremental') \
                                       THEN run_started_at ELSE polled_through END, \
                 run_started_at = $4, last_run_at = $4, last_error = NULL, \
                 revision = revision + 1 \
                 WHERE connection_id = $1 AND stream = $2",
            )
            .bind(id)
            .bind(stream)
            // the backfill's own start state is the resting cursor the finished run left
            .bind(with_resting(Some(scope.clone()), page.cursor.as_ref()))
            .bind(self.clock().now())
            .execute(&mut *tx)
            .await?;
            done = false;
        } else if done {
            sqlx::query(
                "UPDATE integrations.sync_cursor SET status = 'idle', cursor = $4, \
                 last_success_at = $3, last_run_at = $3, last_error = NULL, \
                 reconciled_at = CASE WHEN mode = 'reconcile' THEN run_started_at \
                                      ELSE reconciled_at END, \
                 polled_through = CASE WHEN mode IN ('backfill', 'incremental') \
                                       THEN run_started_at ELSE polled_through END, \
                 revision = revision + 1 \
                 WHERE connection_id = $1 AND stream = $2",
            )
            .bind(id)
            .bind(stream)
            .bind(self.clock().now())
            // The stream's resting state (D10); `None` clears it.
            .bind(page.cursor.clone())
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "UPDATE integrations.sync_cursor SET cursor = $3, last_run_at = $4, \
                 last_error = NULL, revision = revision + 1 \
                 WHERE connection_id = $1 AND stream = $2",
            )
            .bind(id)
            .bind(stream)
            .bind({
                let kept = with_resting(page.cursor.clone(), resting.as_ref());
                match &pending {
                    Some(scope) => Some(with_pending(kept, scope)),
                    None => kept,
                }
            })
            .bind(self.clock().now())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        if done {
            Ok(Ok(()))
        } else {
            Ok(Err(JobError::snooze(NEXT_PAGE_DELAY)))
        }
    }

    /// The newest active `oauth_refresh` version of the connection: `None` for connectors
    /// without one (GitHub App), whose behaviour is therefore unchanged.
    async fn refresh_generation(&self, tx: &mut Tx, id: Uuid) -> CoreResult<Option<i32>> {
        self.0
            .credentials
            .newest_active_version(
                tx,
                ConnectionId::from_uuid(id),
                CredentialKind::OauthRefresh,
            )
            .await
    }

    /// Records a failed fetch on the cursor: the code only. A run that ends restores the resting
    /// cursor it started from (Stripe's `since` survives; a mid-run page cursor does not). A
    /// snooze leaves it alone; a
    /// permanent failure, or the last transient attempt, ends the run in `error`. An
    /// `InvalidGrant` also moves an active connection to `needs_reauth` (D8).
    async fn record_sync_error(
        &self,
        connection_id: Uuid,
        stream: &str,
        error: &ConnectorError,
        generation: Option<i32>,
        attempt: u32,
        max_attempts: u32,
    ) -> CoreResult<()> {
        let retryable = matches!(
            error,
            ConnectorError::Transient(_) | ConnectorError::Unauthorized
        );
        let snooze = matches!(
            error,
            ConnectorError::RateLimited { .. } | ConnectorError::Unavailable { .. }
        );
        if snooze {
            return Ok(());
        }
        let ended = !retryable || attempt >= max_attempts;
        // A lost grant moves the connection to `needs_reauth` (D8); who is told is looked up
        // before the transaction starts.
        let lost_grant = match error {
            ConnectorError::InvalidGrant(detail) => Some(detail.as_str()),
            _ => None,
        };
        let mut recipients = Vec::new();
        if lost_grant.is_some() {
            let cx = self.system_cx();
            let mut peek = Tx::begin(self.db(), SCHEMA, &cx).await?;
            let row = rows::load(&mut peek, connection_id, false).await?;
            peek.rollback().await?;
            if let Some(row) = row {
                recipients = self
                    .reauth_recipients(row.scope()?, row.owner_user_id)
                    .await?;
            }
        }
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        // Lock order: the connection row (needed for a lost grant) before the cursor row.
        let locked_row = if lost_grant.is_some() {
            rows::load(&mut tx, connection_id, true).await?
        } else {
            None
        };
        // An ended run restores the cursor it started from (never a mid-run page cursor).
        let current: Option<Option<Value>> = sqlx::query_scalar(
            "SELECT cursor FROM integrations.sync_cursor \
             WHERE connection_id = $1 AND stream = $2 AND status <> 'paused' FOR UPDATE",
        )
        .bind(connection_id)
        .bind(stream)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(current) = current {
            let restored = if ended {
                after_error(current.clone())
            } else {
                current
            };
            sqlx::query(
                "UPDATE integrations.sync_cursor SET last_error = $3, \
                 status = CASE WHEN $4 THEN 'error' ELSE status END, cursor = $5, \
                 revision = revision + 1 \
                 WHERE connection_id = $1 AND stream = $2",
            )
            .bind(connection_id)
            .bind(stream)
            .bind(error_code(error))
            .bind(ended)
            .bind(restored)
            .execute(&mut *tx)
            .await?;
        }
        if let Some(detail) = lost_grant
            && let Some(row) = locked_row
            && row.status()? == Status::Active
        {
            if self.refresh_generation(&mut tx, connection_id).await? == generation {
                // Only an active connection moves; a revoked one is never touched. The same
                // path as a refused refresh: streams pause, `reauth_required` goes to the
                // recipients.
                self.set_status_row(
                    &mut tx,
                    &row,
                    Status::NeedsReauth,
                    Some(detail),
                    &recipients,
                )
                .await?;
            } else {
                // A reconnect stored a new refresh credential while the request was in flight:
                // the refused grant is the old one. The run's failure stays on the cursor.
                tracing::info!(
                    %connection_id,
                    "integrations: a lost grant of an older credential generation is ignored"
                );
            }
        }
        tx.commit().await?;
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // Schedules

    /// The daily reconcile (D12): re-runs account discovery for every connection that is not
    /// revoked and applies its status and metadata (a missed `unsuspend` or repository change
    /// recovers within a day, review M2), then enqueues a `reconcile` sync for every active
    /// connection and stream (a backfill for a stream with no cursor yet). One connection's
    /// failure does not stop the others.
    ///
    /// # Errors
    /// Database failures while listing.
    pub async fn run_reconcile(&self) -> CoreResult<()> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let rows = sqlx::query_as::<_, ConnRow>(select_conn!(
            "WHERE status <> 'revoked' ORDER BY created_at, id"
        ))
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        for row in &rows {
            if let Err(error) = self.rediscover_one(row).await {
                tracing::warn!(%error, connection_id = %row.id, "integrations: rediscovery failed");
            }
        }
        for row in &rows {
            if let Err(error) = self.enqueue_reconcile(row.id).await {
                tracing::warn!(%error, connection_id = %row.id, "integrations: reconcile not enqueued");
            }
        }
        Ok(())
    }

    async fn rediscover_one(&self, row: &ConnRow) -> CoreResult<()> {
        let Some(connector) = self.connector(&row.provider) else {
            return Ok(());
        };
        if !self.provider_available(&row.provider) {
            tracing::info!(
                connection_id = %row.id, provider = %row.provider,
                "integrations: rediscovery skipped, the plugin of the provider is not enabled"
            );
            return Ok(());
        }
        let ctx = self.conn_ctx_for_recovery(row)?;
        let (to, detail, metadata) = match connector.connect().rediscover(&ctx).await {
            Ok(found) => (found.status, found.detail, Some(found.metadata)),
            Err(ConnectorError::InvalidGrant(m)) => (Status::NeedsReauth, Some(m), None),
            Err(ConnectorError::Revoked(m)) => (Status::Revoked, Some(m), None),
            Err(ConnectorError::Permanent { code, .. })
                if code == crate::refresh::APP_KEY_REJECTED =>
            {
                (Status::Error, Some(code), None)
            }
            // A credential that cannot be renewed and that the provider refuses.
            Err(ConnectorError::Unauthorized) if connector.refresher().is_none() => (
                Status::NeedsReauth,
                Some("the provider rejected the credentials".to_owned()),
                None,
            ),
            Err(error) => {
                tracing::info!(%error, connection_id = %row.id, "integrations: rediscovery skipped");
                return Ok(());
            }
        };
        let recipients = if to == Status::NeedsReauth {
            self.reauth_recipients(row.scope()?, row.owner_user_id)
                .await?
        } else {
            Vec::new()
        };
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let Some(fresh) = rows::load(&mut tx, row.id, true).await? else {
            tx.rollback().await?;
            return Ok(());
        };
        if fresh.status()? == Status::Revoked {
            tx.rollback().await?; // revoked meanwhile: never reactivated
            return Ok(());
        }
        self.set_status_row(&mut tx, &fresh, to, detail.as_deref(), &recipients)
            .await?;
        if let Some(metadata) = metadata {
            sqlx::query(
                "UPDATE integrations.connection SET metadata = $2, updated_at = $3 WHERE id = $1",
            )
            .bind(row.id)
            .bind(metadata)
            .bind(self.clock().now())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Enqueues a `reconcile` of every stream of an active connection. A stream the connector
    /// declared after the connection was made has no cursor yet (cursors are created on
    /// connect), so nothing would ever run it: its cursor is created here and the stream is
    /// backfilled instead (threads-composer TC9b, ADR-0015).
    async fn enqueue_reconcile(&self, id: Uuid) -> CoreResult<()> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        // Locked: a cursor may be created below (lock order, see `rows::load`).
        let Some(row) = rows::load(&mut tx, id, true).await? else {
            tx.rollback().await?;
            return Ok(());
        };
        let streams = self
            .descriptor(&row.provider)
            .map(|d| d.streams.clone())
            .unwrap_or_default();
        if row.status()? != Status::Active || streams.is_empty() {
            tx.rollback().await?;
            return Ok(());
        }
        let jobs = self.jobs()?;
        for stream in &streams {
            let created = sqlx::query(
                "INSERT INTO integrations.sync_cursor (connection_id, stream, status) \
                 VALUES ($1, $2, 'idle') ON CONFLICT DO NOTHING",
            )
            .bind(id)
            .bind(stream)
            .execute(&mut *tx)
            .await?
            .rows_affected()
                > 0;
            let mode = if created {
                SyncMode::Backfill
            } else {
                SyncMode::Reconcile
            };
            jobs.enqueue(
                &mut tx,
                JobDraft::new(
                    SYNC_KIND,
                    &json!({
                        "connection_id": ConnectionId::from_uuid(id),
                        "stream": stream,
                        "mode": mode.as_str()
                    }),
                )
                .unique_key(&format!("sync:{id}:{stream}")),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The poll (ADR-0047 section 4, `integrations.poll`, every minute): for every active
    /// connection whose connector polls a stream (`SyncSource::poll_every`), enqueues an
    /// `incremental` sync of the stream when its cursor is `idle` or `error` and its last run is
    /// older than the interval. The job's unique key is the one every sync of the stream uses
    /// (`sync:<connection>:<stream>`), so a queued or running sync makes the enqueue a no-op and
    /// a poll never overlaps itself, a reconcile or a backfill of the same stream. One
    /// connection's failure does not stop the others.
    ///
    /// # Errors
    /// Database failures while listing.
    pub async fn run_poll(&self) -> CoreResult<()> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let rows = sqlx::query_as::<_, ConnRow>(select_conn!(
            "WHERE status = 'active' ORDER BY created_at, id"
        ))
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        for row in &rows {
            if let Err(error) = self.poll_one(row).await {
                tracing::warn!(%error, connection_id = %row.id, "integrations: poll failed");
            }
        }
        Ok(())
    }

    async fn poll_one(&self, row: &ConnRow) -> CoreResult<()> {
        let Some(source) = self.connector(&row.provider).and_then(|c| c.sync()) else {
            return Ok(());
        };
        if !self.provider_available(&row.provider) {
            return Ok(());
        }
        let streams = self
            .descriptor(&row.provider)
            .map(|d| d.streams.clone())
            .unwrap_or_default();
        let polled: Vec<String> = streams
            .into_iter()
            .filter(|s| self.stream_runs(s) && source.poll_every(s).is_some())
            .collect();
        if polled.is_empty() {
            return Ok(());
        }
        let cx = self.system_cx();
        let now = self.clock().now();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let Some(fresh) = rows::load(&mut tx, row.id, false).await? else {
            tx.rollback().await?;
            return Ok(());
        };
        if fresh.status()? != Status::Active {
            tx.rollback().await?;
            return Ok(());
        }
        let jobs = self.jobs()?;
        for stream in &polled {
            let due: Option<(String, Option<Timestamp>, Option<Value>)> = sqlx::query_as(
                "SELECT status, last_run_at, cursor FROM integrations.sync_cursor \
                 WHERE connection_id = $1 AND stream = $2",
            )
            .bind(row.id)
            .bind(stream)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((status, last_run_at, cursor)) = due else {
                continue; // cursors are created when the connection is
            };
            // the connector may shorten or lengthen the interval from the resting cursor
            let Some(every) = source.poll_every_for(stream, cursor.as_ref(), now) else {
                continue;
            };
            let idle = status == "idle" || status == "error";
            let elapsed = last_run_at.is_none_or(|at| {
                now.as_jiff().duration_since(at.as_jiff())
                    >= jiff::SignedDuration::try_from(every).unwrap_or(jiff::SignedDuration::MAX)
            });
            if !idle || !elapsed {
                continue;
            }
            jobs.enqueue(
                &mut tx,
                JobDraft::new(
                    SYNC_KIND,
                    &json!({
                        "connection_id": ConnectionId::from_uuid(row.id),
                        "stream": stream,
                        "mode": "incremental"
                    }),
                )
                .unique_key(&format!("sync:{}:{stream}", row.id)),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// The purge rules at their default retention (D12, ADR-0019): webhook deliveries older than
    /// 30 days, inactive credential versions seven days after their deactivation, and expired
    /// OAuth consents. The privacy sweeper runs them daily through `IntegrationsPrivacy::expire`.
    ///
    /// # Errors
    /// Database failures.
    pub async fn run_purge(&self) -> CoreResult<()> {
        let now = self.clock().now();
        self.purge_before(
            Some(minus_days(now, DELIVERY_RETENTION_DAYS)),
            Some(minus_days(now, INACTIVE_RETENTION_DAYS)),
            Some(now),
        )
        .await
        .map(|_| ())
    }

    /// The purge rules of [`run_purge`](Self::run_purge) with explicit cutoffs (the privacy
    /// `expire` operation: the sweeper passes the cutoff of each rule it has). `None` skips the
    /// rule.
    ///
    /// # Errors
    /// Database failures.
    pub(crate) async fn purge_before(
        &self,
        deliveries_before: Option<Timestamp>,
        credentials_before: Option<Timestamp>,
        oauth_states_before: Option<Timestamp>,
    ) -> CoreResult<PurgeReport> {
        let cx = self.system_cx();
        let mut deliveries = 0;
        let mut oauth_states = 0;
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        if let Some(cutoff) = deliveries_before {
            deliveries =
                sqlx::query("DELETE FROM integrations.webhook_delivery WHERE received_at < $1")
                    .bind(cutoff)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
        }
        if let Some(cutoff) = oauth_states_before {
            oauth_states =
                sqlx::query("DELETE FROM integrations.oauth_state WHERE expires_at < $1")
                    .bind(cutoff)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected();
        }
        tx.commit().await?;
        let mut credentials = 0;
        if let Some(cutoff) = credentials_before {
            credentials = self
                .credentials()
                .purge_inactive_before(self.db(), &cx, cutoff)
                .await?;
        }
        tracing::debug!(deliveries, credentials, oauth_states, "integrations: purge");
        Ok(PurgeReport {
            deliveries,
            credentials,
            oauth_states,
        })
    }
}

/// What a purge removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PurgeReport {
    pub(crate) deliveries: u64,
    pub(crate) credentials: u64,
    pub(crate) oauth_states: u64,
}
