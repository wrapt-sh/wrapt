//! Delivery processing (D12, `integrations.process_delivery`).
//!
//! The handler loads a stored delivery, asks the connector what it means (network, outside any
//! transaction) and applies the answer in one transaction that first locks the delivery row and
//! compares its status (review M5: a replay or a concurrent execution changes nothing).
//!
//! * `Lifecycle` changes apply to every connection that is not `revoked`, so an
//!   `installation.unsuspend` reactivates a suspended installation;
//! * `Items` are emitted only for `active` connections;
//! * a `revoked` connection ignores every delivery and is never reactivated by one.

use serde_json::{Value, json};
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_integrations_api::dto::{ConnectionId, Status};
use wrapt_integrations_api::sdk::{ConnectorError, Handled, LifecycleChange, StoredDelivery};
use wrapt_jobs::{JobDraft, JobError};

use crate::SCHEMA;
use crate::connections::SYNC_KIND;
use crate::error::{CoreError, CoreResult};
use crate::events::emit_item_in_projects;
use crate::jobs::{error_code, job_error};
use crate::rows::{self, ConnRow};
use crate::service::Integrations;
use crate::util::{merge_scopes, split_pending, with_pending};

/// The kind of the job the ingress enqueues per stored delivery.
pub const PROCESS_DELIVERY_KIND: &str = "integrations.process_delivery";

/// Stored deliveries are kept this many days (ADR-0019).
pub const DELIVERY_RETENTION_DAYS: i64 = 30;

#[derive(Debug, FromRow)]
struct DeliveryRow {
    id: Uuid,
    provider: String,
    connection_id: Option<Uuid>,
    dedupe_key: String,
    event_type: String,
    resource_id: String,
    status: String,
    headers: Value,
    payload: Value,
}

fn job_failure(error: &CoreError) -> JobError {
    tracing::warn!(%error, "integrations: delivery processing failed");
    JobError::retryable("internal error")
}

/// Sets a terminal status on a delivery that is still `received`.
async fn mark(
    tx: &mut Tx,
    id: Uuid,
    status: &str,
    detail: Option<&str>,
    now: Timestamp,
) -> CoreResult<()> {
    sqlx::query(
        "UPDATE integrations.webhook_delivery SET status = $2, detail = $3, processed_at = $4 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(detail)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Locks a delivery and reports whether it is still `received`.
async fn lock_received(tx: &mut Tx, id: Uuid) -> CoreResult<bool> {
    let status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM integrations.webhook_delivery WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(status.as_deref() == Some("received"))
}

impl Integrations {
    /// Processes one stored delivery. `attempt` counts from 1 and `max_attempts` is the job's
    /// limit: a retryable failure on the last attempt marks the delivery `failed`.
    ///
    /// # Errors
    /// The job outcome: [`JobError::Snooze`] for rate limits and an open breaker,
    /// [`JobError::Retryable`] for transient failures, [`JobError::Permanent`] for the rest.
    pub async fn process_delivery(
        &self,
        delivery_id: Uuid,
        attempt: u32,
        max_attempts: u32,
    ) -> Result<(), JobError> {
        self.process_delivery_inner(delivery_id, attempt, max_attempts)
            .await
            .unwrap_or_else(|e| Err(job_failure(&e)))
    }

    async fn process_delivery_inner(
        &self,
        delivery_id: Uuid,
        attempt: u32,
        max_attempts: u32,
    ) -> CoreResult<Result<(), JobError>> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        let delivery: Option<DeliveryRow> = sqlx::query_as(
            "SELECT id, provider, connection_id, dedupe_key, event_type, resource_id, status, \
             headers, payload FROM integrations.webhook_delivery WHERE id = $1",
        )
        .bind(delivery_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(delivery) = delivery else {
            tx.rollback().await?;
            return Ok(Ok(())); // purged
        };
        // Replay guard: a delivery that is no longer `received` is done.
        if delivery.status != "received" {
            tx.rollback().await?;
            return Ok(Ok(()));
        }
        let row = match delivery.connection_id {
            Some(id) => rows::load(&mut tx, id, false).await?,
            None => None,
        };
        tx.rollback().await?;
        let Some(row) = row else {
            self.finish_delivery(delivery.id, "ignored", Some("connection_gone"))
                .await?;
            return Ok(Ok(()));
        };
        if row.status()? == Status::Revoked {
            self.finish_delivery(delivery.id, "ignored", Some("connection_revoked"))
                .await?;
            return Ok(Ok(()));
        }
        let Some(webhooks) = self
            .connector(&delivery.provider)
            .and_then(|c| c.webhooks())
        else {
            self.finish_delivery(delivery.id, "failed", Some("no_webhooks"))
                .await?;
            return Ok(Err(JobError::permanent(
                "no_webhooks",
                "the provider takes no webhooks",
            )));
        };
        let stored = StoredDelivery {
            id: delivery.id,
            provider: delivery.provider.clone(),
            connection_id: ConnectionId::from_uuid(row.id),
            event_type: delivery.event_type.clone(),
            dedupe_key: delivery.dedupe_key.clone(),
            resource_id: delivery.resource_id.clone(),
            headers: delivery.headers.clone(),
            payload: delivery.payload.clone(),
        };
        let ctx = self.conn_ctx_for_row(&row)?;
        match webhooks.handle(&ctx, &stored).await {
            Ok(handled) => {
                self.apply_handled(&delivery, row.id, handled).await?;
                Ok(Ok(()))
            }
            Err(error) => {
                let now = self.clock().now();
                match &error {
                    ConnectorError::RateLimited { .. } | ConnectorError::Unavailable { .. } => {}
                    ConnectorError::Transient(_) | ConnectorError::Unauthorized => {
                        if attempt >= max_attempts {
                            self.finish_delivery(delivery.id, "failed", Some("retries_exhausted"))
                                .await?;
                        }
                    }
                    other => {
                        let code = error_code(other);
                        self.finish_delivery(delivery.id, "failed", Some(&code))
                            .await?;
                    }
                }
                Ok(Err(job_error(&error, now)))
            }
        }
    }

    /// Marks a delivery terminal in its own transaction, unless another execution already did.
    async fn finish_delivery(
        &self,
        id: Uuid,
        status: &str,
        detail: Option<&str>,
    ) -> CoreResult<()> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        if lock_received(&mut tx, id).await? {
            mark(&mut tx, id, status, detail, self.clock().now()).await?;
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(())
    }

    /// The effect transaction: lock the delivery, compare its status, apply, mark.
    async fn apply_handled(
        &self,
        delivery: &DeliveryRow,
        connection_id: Uuid,
        handled: Handled,
    ) -> CoreResult<()> {
        let cx = self.system_cx();
        let now = self.clock().now();
        // Who to tell about a re-authentication is looked up before the transaction starts.
        let mut recipients = Vec::new();
        if let Handled::Lifecycle(changes) = &handled
            && changes
                .iter()
                .any(|c| matches!(c, LifecycleChange::Status(Status::NeedsReauth, _)))
        {
            let mut peek = Tx::begin(self.db(), SCHEMA, &cx).await?;
            let row = rows::load(&mut peek, connection_id, false).await?;
            peek.rollback().await?;
            if let Some(row) = row {
                recipients = self
                    .reauth_recipients(row.scope()?, row.owner_user_id)
                    .await?;
            }
        }
        // The projects that bind each item's resource are read before the transaction opens, so no
        // second connection is taken while one is held.
        let routes = match &handled {
            Handled::Items(items) => self.item_projects(items).await?,
            _ => Vec::new(),
        };
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        if !lock_received(&mut tx, delivery.id).await? {
            tx.rollback().await?; // another execution committed first
            return Ok(());
        }
        let Some(row) = rows::load(&mut tx, connection_id, true).await? else {
            mark(
                &mut tx,
                delivery.id,
                "ignored",
                Some("connection_gone"),
                now,
            )
            .await?;
            tx.commit().await?;
            return Ok(());
        };
        if row.status()? == Status::Revoked {
            mark(
                &mut tx,
                delivery.id,
                "ignored",
                Some("connection_revoked"),
                now,
            )
            .await?;
            tx.commit().await?;
            return Ok(());
        }
        match handled {
            Handled::Ignored(reason) => {
                mark(&mut tx, delivery.id, "ignored", Some(reason), now).await?;
            }
            Handled::Items(items) => {
                if row.status()? == Status::Active {
                    let acl = row.acl();
                    for (item, projects) in items.iter().zip(&routes) {
                        emit_item_in_projects(self.events(), &mut tx, item, acl.clone(), projects)
                            .await?;
                    }
                    mark(&mut tx, delivery.id, "processed", None, now).await?;
                } else {
                    mark(
                        &mut tx,
                        delivery.id,
                        "ignored",
                        Some("connection_inactive"),
                        now,
                    )
                    .await?;
                }
            }
            Handled::Lifecycle(changes) => {
                self.apply_lifecycle(&mut tx, &row, &changes, &recipients)
                    .await?;
                mark(&mut tx, delivery.id, "processed", None, now).await?;
            }
        }
        tx.commit().await?;
        Ok(())
    }

    async fn apply_lifecycle(
        &self,
        tx: &mut Tx,
        row: &ConnRow,
        changes: &[LifecycleChange],
        recipients: &[Uuid],
    ) -> CoreResult<()> {
        let id = ConnectionId::from_uuid(row.id);
        let now = self.clock().now();
        let mut backfills: Vec<(&str, &Value)> = Vec::new();
        let mut syncs: Vec<&str> = Vec::new();
        for change in changes {
            // A connection revoked by an earlier change of this delivery stays revoked.
            let current = rows::load(tx, row.id, true)
                .await?
                .ok_or(CoreError::NotFound)?;
            if current.status()? == Status::Revoked {
                break;
            }
            match change {
                LifecycleChange::Status(to, detail) => {
                    self.set_status_in(tx, id, *to, detail.as_deref(), recipients)
                        .await?;
                }
                LifecycleChange::Metadata(metadata) => {
                    sqlx::query(
                        "UPDATE integrations.connection SET metadata = $2, updated_at = $3 \
                         WHERE id = $1",
                    )
                    .bind(row.id)
                    .bind(metadata)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;
                }
                LifecycleChange::Backfill { stream, scope } => backfills.push((stream, scope)),
                LifecycleChange::Sync { stream } => syncs.push(stream),
            }
        }
        if backfills.is_empty() && syncs.is_empty() {
            return Ok(());
        }
        let current = rows::load(tx, row.id, true)
            .await?
            .ok_or(CoreError::NotFound)?;
        if current.status()? != Status::Active {
            return Ok(());
        }
        let declared = self
            .descriptor(&row.provider)
            .map(|d| d.streams.clone())
            .unwrap_or_default();
        let jobs = self.jobs()?;
        for (stream, scope) in backfills {
            if !declared.iter().any(|s| s == stream) {
                tracing::warn!(stream, provider = %row.provider, "integrations: backfill for an undeclared stream");
                continue;
            }
            sqlx::query(
                "INSERT INTO integrations.sync_cursor (connection_id, stream, status) \
                 VALUES ($1, $2, 'idle') ON CONFLICT DO NOTHING",
            )
            .bind(row.id)
            .bind(stream)
            .execute(&mut **tx)
            .await?;
            // The scope is the first cursor of the run. A run already under way keeps its own
            // cursor and takes the scope as pending, merged with earlier ones, to run when it
            // ends; no revision bump, so the run's next page still commits.
            let started = sqlx::query(
                "UPDATE integrations.sync_cursor SET cursor = $3, status = 'idle', \
                 revision = revision + 1 \
                 WHERE connection_id = $1 AND stream = $2 AND status IN ('idle', 'error')",
            )
            .bind(row.id)
            .bind(stream)
            .bind(scope)
            .execute(&mut **tx)
            .await?;
            if started.rows_affected() == 0 {
                let running: Option<Option<Value>> = sqlx::query_scalar(
                    "SELECT cursor FROM integrations.sync_cursor \
                     WHERE connection_id = $1 AND stream = $2 AND status = 'running' FOR UPDATE",
                )
                .bind(row.id)
                .bind(stream)
                .fetch_optional(&mut **tx)
                .await?;
                if let Some(cursor) = running {
                    let (own, earlier) = split_pending(cursor);
                    let merged = earlier.map_or_else(|| scope.clone(), |e| merge_scopes(&e, scope));
                    sqlx::query(
                        "UPDATE integrations.sync_cursor SET cursor = $3 \
                         WHERE connection_id = $1 AND stream = $2",
                    )
                    .bind(row.id)
                    .bind(stream)
                    .bind(with_pending(own, &merged))
                    .execute(&mut **tx)
                    .await?;
                }
            }
            jobs.enqueue(
                tx,
                JobDraft::new(
                    SYNC_KIND,
                    &json!({"connection_id": row.id, "stream": stream, "mode": "backfill"}),
                )
                .unique_key(&format!("sync:{}:{stream}", row.id)),
            )
            .await?;
        }
        // An incremental run per stream (D11). While a run is queued (the unique key) or
        // running, or the stream is paused, nothing is enqueued; the next poll covers a change
        // that lands in that gap.
        for stream in syncs {
            if !declared.iter().any(|s| s == stream) {
                tracing::warn!(stream, provider = %row.provider, "integrations: sync for an undeclared stream");
                continue;
            }
            let state: Option<String> = sqlx::query_scalar(
                "SELECT status FROM integrations.sync_cursor \
                 WHERE connection_id = $1 AND stream = $2 FOR UPDATE",
            )
            .bind(row.id)
            .bind(stream)
            .fetch_optional(&mut **tx)
            .await?;
            if matches!(state.as_deref(), Some("running" | "paused")) {
                continue;
            }
            if state.is_none() {
                sqlx::query(
                    "INSERT INTO integrations.sync_cursor (connection_id, stream, status) \
                     VALUES ($1, $2, 'idle') ON CONFLICT DO NOTHING",
                )
                .bind(row.id)
                .bind(stream)
                .execute(&mut **tx)
                .await?;
            }
            jobs.enqueue(
                tx,
                JobDraft::new(
                    SYNC_KIND,
                    &json!({"connection_id": row.id, "stream": stream, "mode": "incremental"}),
                )
                .unique_key(&format!("sync:{}:{stream}", row.id)),
            )
            .await?;
        }
        Ok(())
    }
}
