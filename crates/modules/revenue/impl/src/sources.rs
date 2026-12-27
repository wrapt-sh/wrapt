//! Sources (plan DT7c D5): one row per connected Stripe account, created by the connect flow's
//! `integrations.connection.connected` event or by an admin; pause and resume; "pull now"; a
//! re-run of one object kind's backfill; and the failure accounting every ingestion job shares.

use async_trait::async_trait;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::actor::ActorKind;
use wrapt_core::{Ctx, FieldError, Timestamp};
use wrapt_db::Tx;
use wrapt_integrations_api::dto::{Connection, Status};
use wrapt_integrations_api::stripe::{DEFAULT_SOURCE_KEY, DEFAULT_SOURCE_LABEL};
use wrapt_integrations_api::{ConnectionId, StripeApiError};
use wrapt_jobs::JobDraft;
use wrapt_revenue_api::{
    BackfillCompletedV1, BackfillSource, CreateSource, PauseSource, QueueBuild, ReplaySource,
    RevenueAdmin, RevenueError, SourceConnectedV1, SourcePausedV1, SourceResumedV1, SourceSummary,
    SyncFailedV1,
};

use crate::access::Need;
use crate::events::emit;
use crate::project::{KeyScope, source_id_by_key};
use crate::service::{Service, SourceRow, source_summary, unavailable};
use crate::settings::REPORTING_TIMEZONE;

/// The job kind of the backfill (one job per source, unique key `backfill:<source warehouse id>`).
pub const BACKFILL: &str = "revenue.backfill";
/// The job kind of the integrations service that runs one sync of a stream. Revenue enqueues it
/// for "pull now"; the integrations API offers no direct call (open question in the report).
pub const SYNC_KIND: &str = "integrations.sync";
/// The Stripe connector's one stream.
pub const STREAM: &str = "stripe_event";
/// Consecutive non-auth failures that pause a source (ADR-0074 section 5).
pub const FAILURES_TO_PAUSE: i64 = 5;
/// A backfill that is not forced starts in the night, UTC hours `[0, NIGHT_END_HOUR)`
/// (ADR-0074 section 4).
pub const NIGHT_END_HOUR: i8 = 6;

const DEFAULT_API_VERSION: &str = "2024-11-20.acacia";
const DEFAULT_CURRENCY: &str = "usd";

/// The object kinds a backfill reads, in dependency order (D6).
pub const BACKFILL_KINDS: [&str; 10] = [
    "customer",
    "product",
    "price",
    "subscription",
    "invoice",
    "charge",
    "refund",
    "credit_note",
    "balance_transaction",
    "checkout.session",
];

/// The arguments of `revenue.backfill`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackfillArgs {
    /// The source.
    pub source_id: Uuid,
    /// Only the timer of a run that starts later: it enqueues the job that reads.
    #[serde(default)]
    pub timer: bool,
}

/// A query over the columns of [`SourceFull`] (a macro, so the SQL stays a literal).
macro_rules! source_full {
    ($tail:literal) => {
        concat!(
            "SELECT id, key, label, connection_id, stripe_account_id, api_version, currency,
             reporting_timezone, seat_metadata_key, workspace_metadata_key, status, pause_reason,
             consecutive_failures, backfill_started_at, backfill_not_before, backfill_replan, backfill_since,
             project_id, warehouse_id
             FROM revenue.source ",
            $tail
        )
    };
}

/// One source row, with what the ingestion jobs need (the fetch and mapping groups read the rest).
#[derive(Debug, Clone, FromRow)]
#[allow(dead_code)]
pub(crate) struct SourceFull {
    pub id: Uuid,
    pub key: String,
    pub label: String,
    pub connection_id: Uuid,
    pub stripe_account_id: String,
    pub api_version: String,
    pub currency: String,
    pub reporting_timezone: String,
    pub seat_metadata_key: String,
    pub workspace_metadata_key: Option<String>,
    pub status: String,
    pub pause_reason: Option<String>,
    pub consecutive_failures: i64,
    pub backfill_started_at: Option<Timestamp>,
    pub backfill_not_before: Option<Timestamp>,
    pub backfill_replan: Vec<String>,
    pub backfill_since: Option<Timestamp>,
    pub project_id: Option<Uuid>,
    /// The immutable warehouse identity (ADR-0112 "PJ8h notes"): ClickHouse `source_id`, archive
    /// prefix, job and ledger keys. Equal to `key` for every source made before PJ8h.
    pub warehouse_id: String,
}

impl SourceFull {
    pub(crate) fn is_active(&self) -> bool {
        self.status == "active"
    }

    pub(crate) fn connection(&self) -> ConnectionId {
        ConnectionId::from_uuid(self.connection_id)
    }
}

/// The start of the next night window (UTC hours `[0, NIGHT_END_HOUR)`): `now` inside it, else
/// the next midnight.
#[must_use]
pub fn next_night_start(now: Timestamp) -> Timestamp {
    let utc = now.as_jiff().to_zoned(TimeZone::UTC);
    if utc.hour() < NIGHT_END_HOUR {
        return now;
    }
    utc.date()
        .tomorrow()
        .ok()
        .and_then(|d| d.to_zoned(TimeZone::UTC).ok())
        .map_or(now, |z| Timestamp::from_jiff(z.timestamp()))
}

fn invalid(pointer: &str, code: &str, message: &str) -> RevenueError {
    RevenueError::Invalid(vec![FieldError::new(pointer, code, message)])
}

/// A source key as the database stores it, unchanged apart from case: the connector's
/// `^[a-z][a-z0-9_]{1,30}$`.
fn normalize_key(raw: &str) -> Option<String> {
    let key = raw.trim().to_ascii_lowercase();
    let mut chars = key.chars();
    let first = chars.next()?;
    let ok = first.is_ascii_lowercase()
        && (2..=31).contains(&key.len())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    ok.then_some(key)
}

/// What a source row is made of, from the connection and the admin's overrides.
struct Draft {
    key: String,
    label: String,
    api_version: String,
    currency: String,
    reporting_timezone: String,
    seat_metadata_key: String,
    workspace_metadata_key: Option<String>,
}

fn text(connection: &Connection, name: &str) -> Option<String> {
    connection
        .config
        .get(name)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn draft(
    connection: &Connection,
    key: Option<&str>,
    label: Option<&str>,
    default_timezone: &str,
) -> Result<Draft, RevenueError> {
    let raw_key = key
        .map(str::to_owned)
        .or_else(|| text(connection, "source_key"))
        .unwrap_or_else(|| DEFAULT_SOURCE_KEY.to_owned());
    let key = normalize_key(&raw_key)
        .ok_or_else(|| invalid("/key", "invalid_key", "The source key is not valid."))?;
    let label = label
        .map(str::to_owned)
        .or_else(|| text(connection, "label"))
        .unwrap_or_else(|| {
            if raw_key == DEFAULT_SOURCE_KEY {
                DEFAULT_SOURCE_LABEL.to_owned()
            } else {
                raw_key.clone()
            }
        });
    if label.chars().count() > 100 {
        return Err(invalid("/label", "too_long", "The label is too long."));
    }
    Ok(Draft {
        key,
        label,
        api_version: text(connection, "api_version")
            .unwrap_or_else(|| DEFAULT_API_VERSION.to_owned()),
        currency: text(connection, "currency").unwrap_or_else(|| DEFAULT_CURRENCY.to_owned()),
        reporting_timezone: text(connection, "reporting_timezone")
            .unwrap_or_else(|| default_timezone.to_owned()),
        seat_metadata_key: text(connection, "seat_metadata_key")
            .unwrap_or_else(|| "product_name".to_owned()),
        workspace_metadata_key: text(connection, "workspace_metadata_key"),
    })
}

impl Service {
    fn system_cx(&self, component: &str) -> Ctx {
        Ctx::system(component, self.deps.clock.clone())
    }

    pub(crate) async fn source_by_id(
        tx: &mut Tx,
        id: Uuid,
        lock: bool,
    ) -> Result<Option<SourceFull>, RevenueError> {
        let query = if lock {
            sqlx::query_as(source_full!("WHERE id = $1 FOR UPDATE"))
        } else {
            sqlx::query_as(source_full!("WHERE id = $1"))
        };
        query
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)
    }

    pub(crate) async fn source_by_connection(
        tx: &mut Tx,
        connection_id: Uuid,
    ) -> Result<Option<SourceFull>, RevenueError> {
        sqlx::query_as(source_full!("WHERE connection_id = $1"))
            .bind(connection_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)
    }

    /// The source named `key` in the project `scope` selects, locked for update.
    pub(crate) async fn source_by_key(
        tx: &mut Tx,
        key: &str,
        scope: &KeyScope,
    ) -> Result<SourceFull, RevenueError> {
        let id = source_id_by_key(tx, key, scope).await?;
        Self::source_by_id(tx, id, true)
            .await?
            .ok_or(RevenueError::NotFound)
    }

    pub(crate) async fn summary(tx: &mut Tx, id: Uuid) -> Result<SourceSummary, RevenueError> {
        let row: SourceRow = sqlx::query_as(source_summary!("WHERE id = $1"))
            .bind(id)
            .fetch_one(&mut **tx)
            .await
            .map_err(unavailable)?;
        row.into_summary()
    }

    /// The source behind a connection, creating it on the first call. Idempotent: the connect
    /// flow's event may be delivered twice, and an admin may press the button after it. Returns
    /// the source and whether this call created it. A source that waited for new credentials is
    /// resumed when `resume_blocked` (the connection was reconnected).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn connect_source(
        &self,
        cx: &Ctx,
        connection_id: Uuid,
        key: Option<&str>,
        label: Option<&str>,
        forced: bool,
        resume_blocked: bool,
        project: Option<&str>,
    ) -> Result<(SourceSummary, bool), RevenueError> {
        let lookup = self.system_cx("revenue.sources");
        let connection = self
            .deps
            .integrations
            .list_connections(&lookup)
            .await
            .map_err(unavailable)?
            .into_iter()
            .find(|c| c.id.as_uuid() == connection_id)
            .ok_or(RevenueError::NotFound)?;
        if connection.provider != "stripe" || connection.status != Status::Active {
            return Err(invalid(
                "/connection_id",
                "not_a_stripe_connection",
                "The connection is not an active Stripe connection.",
            ));
        }
        let timezone = self.deps.settings.get(&REPORTING_TIMEZONE).clone();
        let draft = draft(&connection, key, label, &timezone)?;
        let mut tx = self.begin_w(cx).await?;
        let existing: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM revenue.source WHERE connection_id = $1 FOR UPDATE")
                .bind(connection_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(unavailable)?;
        if let Some(id) = existing {
            if resume_blocked {
                self.resume_in(&mut tx, id, "reconnected").await?;
            }
            let summary = Self::summary(&mut tx, id).await?;
            if forced && Self::read_term(cx).allows(summary.project_id) {
                self.start_first_import_now(&mut tx, id).await?;
            }
            tx.commit().await.map_err(unavailable)?;
            // A source of a project the caller does not reach is never confirmed (ADR-0112).
            if !Self::read_term(cx).allows(summary.project_id) {
                return Err(RevenueError::NotFound);
            }
            return Ok((summary, false));
        }
        // ADR-0112: the source's project. A person names it (or has only one); with isolation on
        // the Stripe account must be bound to it, so the binding, the source and the events
        // agree (decision 6). The connect event of the platform carries no person: the account's
        // binding names the project, else the first project.
        let project_id = self
            .source_project_for_create(cx, project, &connection.external_account_id)
            .await?;
        // The key is unique per project; the Stripe account stays unique workspace-wide.
        let clash: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM revenue.source WHERE (key = $1 AND project_id = $3) OR stripe_account_id = $2",
        )
        .bind(&draft.key)
        .bind(&connection.external_account_id)
        .bind(project_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        if clash.is_some() {
            return Err(invalid(
                "/key",
                "already_connected",
                "A source with this key or Stripe account already exists.",
            ));
        }
        let id = Uuid::now_v7();
        let created_by =
            (cx.actor().kind() == ActorKind::User).then(|| cx.actor().user_id().as_uuid());
        // The trigger of PJ8h gives the source its warehouse identity: the key when free, else
        // the key with the source id.
        // After a purge the graph keeps `stripe:<warehouse_id>:<customer>` reserved for the
        // customers it registered, so a source created while a purged one exists never reuses
        // the bare key as its warehouse identity (the trigger's collision form is used instead).
        let after_purge: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM revenue.source WHERE stripe_account_id LIKE 'purged:%')",
        )
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        let explicit_warehouse =
            after_purge.then(|| format!("{}_{}", draft.key, id.to_string().replace('-', "")));
        let warehouse_id: String = sqlx::query_scalar(
            "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency,
                reporting_timezone, seat_metadata_key, workspace_metadata_key, created_by, catalog_expanded_at,
                project_id, warehouse_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, now(), $12, $13)
             RETURNING warehouse_id",
        )
        .bind(id)
        .bind(&draft.key)
        .bind(&draft.label)
        .bind(connection_id)
        .bind(&connection.external_account_id)
        .bind(&draft.api_version)
        .bind(draft.currency.to_ascii_lowercase())
        .bind(&draft.reporting_timezone)
        .bind(&draft.seat_metadata_key)
        .bind(&draft.workspace_metadata_key)
        .bind(created_by)
        .bind(project_id)
        .bind(explicit_warehouse)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| {
            // A lost race on the key: the per-project unique `source_project_key` (PJ8h-2 dropped
            // the global `source_key_key`; the old name is still accepted for a database not yet
            // migrated).
            if e.as_database_error().is_some_and(|d| {
                matches!(
                    d.constraint(),
                    Some("source_key_key" | "source_project_key")
                )
            })
            {
                invalid(
                    "/key",
                    "already_connected",
                    "A source with this key or Stripe account already exists.",
                )
            } else {
                unavailable(e)
            }
        })?;
        // Erasure survives a purge (plan PL7 follow-ups, decision 5): the tombstones of a purged
        // source (the sanitized account marker `purged:`) are copied to the new source, with the same
        // salt, so a customer erased before the purge is still erased here.
        sqlx::query(
            "INSERT INTO revenue.privacy_tombstone \
               (source_id, stripe_customer_id, erased_at, salt, mutations_issued_at) \
             SELECT $1, t.stripe_customer_id, t.erased_at, t.salt, t.mutations_issued_at \
             FROM revenue.privacy_tombstone t JOIN revenue.source s ON s.id = t.source_id \
             WHERE s.stripe_account_id LIKE 'purged:%' AND t.source_id <> $1 \
             ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        sqlx::query(
            "INSERT INTO revenue.seat_setting (source_id, seat_metadata_key) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(&draft.seat_metadata_key)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        // The source's project reaches `revenue_dict.source_project` (ADR-0112).
        crate::dict::enqueue_push_if_bound(
            &self.deps,
            &mut tx,
            crate::dict::DictTable::SourceProject,
        )
        .await?;
        emit(
            &self.deps.events,
            &mut tx,
            "revenue.source.connected",
            "source",
            &draft.key,
            id,
            &SourceConnectedV1 {
                source_id: id,
                key: draft.key.clone(),
                label: draft.label.clone(),
                stripe_account_id: connection.external_account_id.clone(),
                currency: draft.currency.to_ascii_lowercase(),
            },
        )
        .await?;
        self.request_backfill_in(&mut tx, id, &warehouse_id, None, None, forced)
            .await?;
        let summary = Self::summary(&mut tx, id).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok((summary, true))
    }

    /// Starts a backfill run, or adds `kinds` (every kind when `None`) to the run under way, and
    /// makes sure a job will pick it up: at once when `force`, else in the next night window. A
    /// forced request also starts a run that still waits for the night. With `since` the windows
    /// start there instead of at the account's first object (a partial backfill after an event
    /// gap); a full request widens a partial run.
    pub(crate) async fn request_backfill_in(
        &self,
        tx: &mut Tx,
        id: Uuid,
        warehouse_id: &str,
        kinds: Option<Vec<String>>,
        since: Option<Timestamp>,
        force: bool,
    ) -> Result<(), RevenueError> {
        let now = self.deps.clock.now();
        let kinds: Vec<String> =
            kinds.unwrap_or_else(|| BACKFILL_KINDS.iter().map(|k| (*k).to_owned()).collect());
        let started: Option<Timestamp> = sqlx::query_scalar(
            "SELECT backfill_started_at FROM revenue.source WHERE id = $1 FOR UPDATE",
        )
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        let wanted = if force { now } else { next_night_start(now) };
        let not_before: Timestamp = if started.is_none() {
            sqlx::query(
                "UPDATE revenue.source SET backfill_started_at = $2, backfill_not_before = $3,
                    backfill_replan = $4, backfill_since = $5, updated_at = $2 WHERE id = $1",
            )
            .bind(id)
            .bind(now)
            .bind(wanted)
            .bind(&kinds)
            .bind(since)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
            wanted
        } else {
            sqlx::query_scalar(
                "UPDATE revenue.source SET
                    backfill_replan = ARRAY(SELECT DISTINCT k FROM unnest(backfill_replan || $2::text[]) AS k),
                    backfill_not_before = CASE WHEN $3 THEN LEAST(COALESCE(backfill_not_before, $4), $4) ELSE backfill_not_before END,
                    backfill_since = CASE WHEN $5::timestamptz IS NULL OR backfill_since IS NULL THEN NULL
                                          ELSE LEAST(backfill_since, $5) END,
                    updated_at = $4
                 WHERE id = $1 RETURNING COALESCE(backfill_not_before, $4)",
            )
            .bind(id)
            .bind(&kinds)
            .bind(force)
            .bind(now)
            .bind(since)
            .fetch_one(&mut **tx)
            .await
            .map_err(unavailable)?
        };
        self.enqueue_backfill(tx, id, warehouse_id, not_before)
            .await
    }

    /// Moves a first import that still waits for the night to now. The connect flow's event makes
    /// the source too, and when it is handled before the administrator's own request, the request
    /// finds the source and an import planned for the night.
    async fn start_first_import_now(&self, tx: &mut Tx, id: Uuid) -> Result<(), RevenueError> {
        let warehouse_id: Option<String> = sqlx::query_scalar(
            "SELECT warehouse_id FROM revenue.source
             WHERE id = $1 AND status = 'active' AND last_backfill_at IS NULL
               AND backfill_started_at IS NOT NULL AND backfill_not_before > $2",
        )
        .bind(id)
        .bind(self.deps.clock.now())
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        match warehouse_id {
            // No kind is added: the run already plans them all.
            Some(warehouse_id) => {
                self.request_backfill_in(tx, id, &warehouse_id, Some(Vec::new()), None, true)
                    .await
            }
            None => Ok(()),
        }
    }

    pub(crate) async fn enqueue_backfill(
        &self,
        tx: &mut Tx,
        id: Uuid,
        warehouse_id: &str,
        not_before: Timestamp,
    ) -> Result<(), RevenueError> {
        let jobs = self.deps.jobs.get().ok_or(RevenueError::Unavailable)?;
        // Two jobs with two keys. The one that reads is unique, so a source is never read twice at
        // the same time. A start that lies ahead gets a timer beside it: a job in the queue cannot
        // be moved, and with one key a request to start now would find the waiting job and wait.
        let timer = not_before > self.deps.clock.now();
        let args = BackfillArgs {
            source_id: id,
            timer,
        };
        let draft = JobDraft::new(BACKFILL, &args);
        let draft = if timer {
            draft
                .unique_key(&format!("backfill-timer:{warehouse_id}"))
                .run_at(not_before)
        } else {
            draft.unique_key(&format!("backfill:{warehouse_id}"))
        };
        jobs.enqueue(tx, draft).await.map_err(unavailable)?;
        Ok(())
    }

    /// Resumes a paused source in `tx`; a run that was under way continues.
    async fn resume_in(&self, tx: &mut Tx, id: Uuid, cause: &str) -> Result<bool, RevenueError> {
        let Some(source) = Self::source_by_id(tx, id, true).await? else {
            return Err(RevenueError::NotFound);
        };
        if source.is_active() {
            return Ok(false);
        }
        sqlx::query(
            "UPDATE revenue.source SET status = 'active', pause_reason = NULL, consecutive_failures = 0,
                version = version + 1, updated_at = $2 WHERE id = $1",
        )
        .bind(id)
        .bind(self.deps.clock.now())
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        tracing::info!(source = %source.key, cause, "revenue source resumed");
        emit(
            &self.deps.events,
            tx,
            "revenue.source.resumed",
            "source",
            &source.key,
            id,
            &SourceResumedV1 {
                source_id: id,
                key: source.key.clone(),
            },
        )
        .await?;
        if source.backfill_started_at.is_some() {
            let not_before = source.backfill_not_before.unwrap_or(self.deps.clock.now());
            self.enqueue_backfill(tx, id, &source.warehouse_id, not_before)
                .await?;
        }
        // Events that arrived while it was paused asked for fetches that were not enqueued.
        self.kick_pending_fetches(tx, &source).await?;
        Ok(true)
    }

    async fn pause_in(
        &self,
        tx: &mut Tx,
        source: &SourceFull,
        cause: &str,
        reason: Option<String>,
    ) -> Result<(), RevenueError> {
        let stored = reason.clone().unwrap_or_else(|| cause.to_owned());
        let status = if cause == "invalid_credentials" {
            "invalid_credentials"
        } else {
            "paused"
        };
        sqlx::query(
            "UPDATE revenue.source SET status = $2, pause_reason = $3, version = version + 1, updated_at = $4 WHERE id = $1",
        )
        .bind(source.id)
        .bind(status)
        .bind(&stored)
        .bind(self.deps.clock.now())
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        emit(
            &self.deps.events,
            tx,
            "revenue.source.paused",
            "source",
            &source.key,
            source.id,
            &SourcePausedV1 {
                source_id: source.id,
                key: source.key.clone(),
                cause: cause.to_owned(),
                reason,
            },
        )
        .await
    }

    /// Records that a Stripe call of a source failed. An authentication failure (the key was
    /// rejected) sets `invalid_credentials`, pauses the source and raises `revenue.sync.failed`;
    /// the fifth consecutive other failure pauses it. A source that is not active is left alone.
    pub(crate) async fn record_failure(
        &self,
        cx: &Ctx,
        source_id: Uuid,
        error: &StripeApiError,
    ) -> Result<(), RevenueError> {
        let auth = matches!(
            error,
            StripeApiError::InvalidGrant | StripeApiError::Forbidden
        );
        let mut tx = self.begin_w(cx).await?;
        let Some(source) = Self::source_by_id(&mut tx, source_id, true).await? else {
            return Ok(());
        };
        if !source.is_active() {
            tx.commit().await.map_err(unavailable)?;
            return Ok(());
        }
        let failures = source.consecutive_failures.saturating_add(1);
        sqlx::query("UPDATE revenue.source SET consecutive_failures = $2 WHERE id = $1")
            .bind(source_id)
            .bind(failures)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        if auth {
            self.pause_in(&mut tx, &source, "invalid_credentials", None)
                .await?;
            emit(
                &self.deps.events,
                &mut tx,
                "revenue.sync.failed",
                "source",
                &source.key,
                source_id,
                &SyncFailedV1 {
                    source_id,
                    key: source.key.clone(),
                    kind: "credentials".to_owned(),
                    consecutive_failures: i32::try_from(failures).unwrap_or(i32::MAX),
                    drift_ratio: None,
                    since: self.deps.clock.now(),
                },
            )
            .await?;
        } else if failures >= FAILURES_TO_PAUSE {
            self.pause_in(&mut tx, &source, "failures", None).await?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(())
    }

    /// Records that a Stripe call of a source succeeded: the failure streak ends.
    pub(crate) async fn record_success(
        &self,
        cx: &Ctx,
        source_id: Uuid,
    ) -> Result<(), RevenueError> {
        let mut tx = self.begin_w(cx).await?;
        sqlx::query(
            "UPDATE revenue.source SET consecutive_failures = 0 WHERE id = $1 AND consecutive_failures > 0",
        )
        .bind(source_id)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)
    }

    /// Closes a finished backfill run: stamps `last_backfill_at`, clears the run, raises
    /// `revenue.backfill.completed` and marks the environment dirty for a build. Does nothing
    /// (returns `false`) when another invocation closed the run or more kinds are waiting.
    pub(crate) async fn complete_backfill(
        &self,
        cx: &Ctx,
        source: &SourceFull,
    ) -> Result<bool, RevenueError> {
        let now = self.deps.clock.now();
        let mut tx = self.begin_w(cx).await?;
        let closed: Option<Timestamp> = sqlx::query_scalar(
            "UPDATE revenue.source SET last_backfill_at = $2, backfill_started_at = NULL, backfill_not_before = NULL,
                    backfill_since = NULL, updated_at = $2
             WHERE id = $1 AND backfill_started_at IS NOT NULL AND backfill_replan = '{}'
               AND NOT EXISTS (SELECT 1 FROM revenue.ingestion_job j WHERE j.source_id = $1 AND j.status <> 'done')
             RETURNING (SELECT backfill_started_at FROM revenue.source WHERE id = $1)",
        )
        .bind(source.id)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?
        .flatten();
        let Some(started_at) = closed else {
            tx.rollback().await.map_err(unavailable)?;
            return Ok(false);
        };
        let (kinds, objects): (Vec<String>, Option<i64>) = {
            let kinds: Vec<String> = sqlx::query_scalar(
                "SELECT DISTINCT object_kind FROM revenue.ingestion_job
                 WHERE source_id = $1 AND finished_at >= $2 ORDER BY 1",
            )
            .bind(source.id)
            .bind(started_at)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            let objects: Option<i64> = sqlx::query_scalar(
                "SELECT sum(objects)::bigint FROM revenue.ingestion_job WHERE source_id = $1 AND finished_at >= $2",
            )
            .bind(source.id)
            .bind(started_at)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
            (kinds, objects)
        };
        emit(
            &self.deps.events,
            &mut tx,
            "revenue.backfill.completed",
            "source",
            &source.key,
            source.id,
            &BackfillCompletedV1 {
                source_id: source.id,
                key: source.key.clone(),
                object_kinds: kinds,
                objects: objects.unwrap_or(0),
                started_at,
            },
        )
        .await?;
        // Every customer the backfill brought in is mapped (D16).
        crate::mapping::enqueue_map(
            &self.deps,
            &mut tx,
            &crate::mapping::MapArgs {
                source_id: Some(source.id),
                customer: None,
            },
        )
        .await?;
        sqlx::query(
            "INSERT INTO revenue.build_state (id, dirty_since) VALUES (1, $1) \
             ON CONFLICT (id) DO UPDATE SET \
               dirty_since = GREATEST(COALESCE(revenue.build_state.dirty_since, $1), $1)",
        )
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(true)
    }
}

impl Service {
    /// Pauses a source: its jobs stop calling Stripe. `project` names the project of the key (the
    /// `project` query parameter); see [`KeyScope`] for what no project means.
    ///
    /// # Errors
    /// `NotFound` for an unknown or hidden source, `SourceKeyAmbiguous`, the project and
    /// authorization errors, or a store failure.
    pub async fn pause_source_in_project(
        &self,
        cx: &Ctx,
        key: &str,
        project: Option<&str>,
        input: PauseSource,
    ) -> Result<SourceSummary, RevenueError> {
        self.check(cx, Need::Admin)?;
        let scope = self.key_scope(cx, project).await?;
        let mut tx = self.begin_w(cx).await?;
        let source = Self::source_by_key(&mut tx, key, &scope).await?;
        self.authorize_in_project(cx, Action::Write, source.project_id)
            .await?;
        if source.is_active() {
            let reason = input
                .reason
                .map(|r| r.trim().to_owned())
                .filter(|r| !r.is_empty());
            self.pause_in(&mut tx, &source, "admin", reason).await?;
        }
        let summary = Self::summary(&mut tx, source.id).await?;
        tx.commit().await.map_err(unavailable)?;
        self.attach_one(cx, summary).await
    }

    /// Resumes a paused source; `project` as for [`Self::pause_source_in_project`].
    ///
    /// # Errors
    /// As [`Self::pause_source_in_project`].
    pub async fn resume_source_in_project(
        &self,
        cx: &Ctx,
        key: &str,
        project: Option<&str>,
    ) -> Result<SourceSummary, RevenueError> {
        self.check(cx, Need::Admin)?;
        let scope = self.key_scope(cx, project).await?;
        let mut tx = self.begin_w(cx).await?;
        let source = Self::source_by_key(&mut tx, key, &scope).await?;
        self.authorize_in_project(cx, Action::Write, source.project_id)
            .await?;
        self.resume_in(&mut tx, source.id, "admin").await?;
        let summary = Self::summary(&mut tx, source.id).await?;
        tx.commit().await.map_err(unavailable)?;
        self.attach_one(cx, summary).await
    }

    /// "Pull now"; `project` as for [`Self::pause_source_in_project`].
    ///
    /// # Errors
    /// As [`Self::pause_source_in_project`], and `SourcePaused`.
    pub async fn pull_source_in_project(
        &self,
        cx: &Ctx,
        key: &str,
        project: Option<&str>,
    ) -> Result<SourceSummary, RevenueError> {
        self.check(cx, Need::Admin)?;
        let scope = self.key_scope(cx, project).await?;
        let mut tx = self.begin_w(cx).await?;
        let source = Self::source_by_key(&mut tx, key, &scope).await?;
        self.authorize_in_project(cx, Action::Write, source.project_id)
            .await?;
        if !source.is_active() {
            return Err(RevenueError::SourcePaused);
        }
        let jobs = self.deps.jobs.get().ok_or(RevenueError::Unavailable)?;
        jobs.enqueue(
            &mut tx,
            JobDraft::new(
                SYNC_KIND,
                &json!({
                    "connection_id": source.connection(),
                    "stream": STREAM,
                    "mode": "incremental"
                }),
            )
            .unique_key(&format!("sync:{}:{STREAM}", source.connection_id)),
        )
        .await
        .map_err(unavailable)?;
        sqlx::query("UPDATE revenue.source SET last_pull_at = $2 WHERE id = $1")
            .bind(source.id)
            .bind(self.deps.clock.now())
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        let summary = Self::summary(&mut tx, source.id).await?;
        tx.commit().await.map_err(unavailable)?;
        self.attach_one(cx, summary).await
    }

    /// Re-runs the backfill; `project` as for [`Self::pause_source_in_project`].
    ///
    /// # Errors
    /// As [`Self::pause_source_in_project`], `SourcePaused`, and `Invalid` for an unknown kind.
    pub async fn backfill_source_in_project(
        &self,
        cx: &Ctx,
        key: &str,
        project: Option<&str>,
        input: BackfillSource,
    ) -> Result<SourceSummary, RevenueError> {
        self.check(cx, Need::Admin)?;
        let kinds = match input.object_kind.as_deref() {
            None => None,
            Some(kind) if BACKFILL_KINDS.contains(&kind) => Some(vec![kind.to_owned()]),
            Some(_) => {
                return Err(invalid(
                    "/object_kind",
                    "unknown_kind",
                    "This object kind is not backfilled.",
                ));
            }
        };
        let scope = self.key_scope(cx, project).await?;
        let mut tx = self.begin_w(cx).await?;
        let source = Self::source_by_key(&mut tx, key, &scope).await?;
        self.authorize_in_project(cx, Action::Write, source.project_id)
            .await?;
        if !source.is_active() {
            return Err(RevenueError::SourcePaused);
        }
        self.request_backfill_in(&mut tx, source.id, &source.warehouse_id, kinds, None, true)
            .await?;
        let summary = Self::summary(&mut tx, source.id).await?;
        tx.commit().await.map_err(unavailable)?;
        self.attach_one(cx, summary).await
    }

    /// Rebuilds the raw tables of a window from the archive; `project` as for
    /// [`Self::pause_source_in_project`].
    ///
    /// # Errors
    /// As [`Self::pause_source_in_project`], and `Invalid` for an empty window.
    pub async fn replay_source_in_project(
        &self,
        cx: &Ctx,
        key: &str,
        project: Option<&str>,
        input: ReplaySource,
    ) -> Result<SourceSummary, RevenueError> {
        self.request_replay(cx, key, project, input).await
    }
}

#[async_trait]
impl RevenueAdmin for Service {
    async fn create_source(
        &self,
        cx: &Ctx,
        input: CreateSource,
    ) -> Result<SourceSummary, RevenueError> {
        self.check(cx, Need::Admin)?;
        // An explicit request starts the backfill at once (ADR-0074 section 4: "unless an admin
        // forces them").
        let created = self
            .connect_source(
                cx,
                input.connection_id,
                input.key.as_deref(),
                input.label.as_deref(),
                true,
                false,
                input.project.as_deref(),
            )
            .await?;
        self.attach_one(cx, created.0).await
    }

    async fn pause_source(
        &self,
        cx: &Ctx,
        key: &str,
        input: PauseSource,
    ) -> Result<SourceSummary, RevenueError> {
        self.pause_source_in_project(cx, key, None, input).await
    }

    async fn resume_source(&self, cx: &Ctx, key: &str) -> Result<SourceSummary, RevenueError> {
        self.resume_source_in_project(cx, key, None).await
    }

    async fn pull_source(&self, cx: &Ctx, key: &str) -> Result<SourceSummary, RevenueError> {
        self.pull_source_in_project(cx, key, None).await
    }

    async fn backfill_source(
        &self,
        cx: &Ctx,
        key: &str,
        input: BackfillSource,
    ) -> Result<SourceSummary, RevenueError> {
        self.backfill_source_in_project(cx, key, None, input).await
    }

    async fn replay_source(
        &self,
        cx: &Ctx,
        key: &str,
        input: ReplaySource,
    ) -> Result<SourceSummary, RevenueError> {
        self.replay_source_in_project(cx, key, None, input).await
    }

    async fn queue_build(
        &self,
        cx: &Ctx,
        input: QueueBuild,
    ) -> Result<wrapt_revenue_api::BuildSummary, RevenueError> {
        self.queue_build_impl(cx, input).await
    }

    async fn list_builds(
        &self,
        cx: &Ctx,
        limit: Option<u32>,
    ) -> Result<wrapt_revenue_api::BuildList, RevenueError> {
        self.list_builds_impl(cx, limit).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn the_night_window_is_utc_midnight_to_six() {
        // Inside the window the run starts at once.
        assert_eq!(
            next_night_start(at("2026-10-21T00:00:00Z")),
            at("2026-10-21T00:00:00Z")
        );
        assert_eq!(
            next_night_start(at("2026-10-21T05:59:59Z")),
            at("2026-10-21T05:59:59Z")
        );
        // Outside it waits for the next midnight.
        assert_eq!(
            next_night_start(at("2026-10-21T06:00:00Z")),
            at("2026-10-22T00:00:00Z")
        );
        assert_eq!(
            next_night_start(at("2026-10-20T13:06:11Z")),
            at("2026-10-21T00:00:00Z")
        );
        assert_eq!(
            next_night_start(at("2026-12-31T23:59:59Z")),
            at("2027-01-01T00:00:00Z")
        );
    }

    #[test]
    fn source_keys_follow_the_connectors_pattern() {
        assert_eq!(normalize_key("toucan").as_deref(), Some("toucan"));
        assert_eq!(normalize_key("Quince_EU").as_deref(), Some("quince_eu"));
        assert!(normalize_key("9lives").is_none());
        assert!(normalize_key("").is_none());
        assert!(normalize_key("a").is_none());
        assert!(normalize_key("-lead").is_none());
        assert!(normalize_key("has space").is_none());
        assert!(normalize_key("has-hyphen").is_none());
        assert!(normalize_key(&"a".repeat(32)).is_none());
        assert!(normalize_key(&"a".repeat(31)).is_some());
    }
}
