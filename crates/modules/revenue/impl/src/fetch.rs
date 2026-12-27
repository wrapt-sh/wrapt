//! Fetch on notify (plan DT7c D7): `revenue.fetch {source, kind, id, gen}` retrieves one object
//! after an event named it and writes its state to `revenue_raw`.
//!
//! **Single flight without lost updates.** `revenue.fetch_request` holds two durable generations
//! per object. Each event increments `requested_gen` and, in the same transaction, enqueues a job
//! with the ordering key `fetch:<source>:<kind>:<id>` (jobs of one key run one at a time, in the
//! order their enqueues committed) and a ten-second delay; there is no unique key. A job reads
//! `R = requested_gen`; when `served_gen >= R` it returns at once (this is how a burst coalesces
//! into one Stripe call), otherwise it retrieves, writes, and sets
//! `served_gen = greatest(served_gen, R)`. A request that arrives after the job read `R` has its
//! own job queued behind this one with a higher generation, which retrieves again. Nothing relies
//! on deduplicating against a running job.
//!
//! **Tombstones.** A `404`, or an answer that says `deleted: true`, writes `deleted = 1`: for a
//! `404` with the last known payload, for `deleted: true` with the answer. `*.deleted` events
//! write theirs directly (see `stripe_events`).

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_integrations_api::StripeRaw;
use wrapt_integrations_api::stripe::StripeObjectKind;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec};

use crate::RevenueDeps;
use crate::backfill::PageError;
use crate::raw::columns::{RawRow, extract};
use crate::raw::objects::{expanded_balance_transaction, provenance, rows_for, table_of};
use crate::raw::writer::{SourceRef, WriteError};
use crate::raw::{FetchReason, Provenance};
use crate::service::{Service, unavailable};
use crate::sources::SourceFull;

/// The job kind.
pub const FETCH: &str = "revenue.fetch";
/// How long a fetch waits after the event, so that a burst of events is one Stripe call.
pub const FETCH_DELAY: Duration = Duration::from_secs(10);
/// How long a job waits while the module is off.
const GATE_RECHECK: Duration = Duration::from_secs(10 * 60);
/// A write refused as stale is retried (the object is retrieved again) this many times.
const STALE_RETRIES: u32 = 3;

/// The arguments of `revenue.fetch`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FetchArgs {
    /// The source.
    pub source_id: Uuid,
    /// The Stripe object kind (`invoice`, `checkout.session`, ...).
    pub kind: String,
    /// The object id.
    pub id: String,
    /// The generation this job was enqueued for (informational: the job serves what is
    /// requested when it runs).
    #[serde(rename = "gen")]
    pub generation: i64,
    /// `webhook` or `events_pull`.
    pub reason: String,
    /// The event that asked.
    pub event_id: String,
}

/// The ordering key of the fetches of one object.
#[must_use]
pub(crate) fn fetch_ordering_key(source_key: &str, kind: StripeObjectKind, id: &str) -> String {
    format!("fetch:{source_key}:{}:{id}", kind.as_str())
}

/// The job spec and handler of `revenue.fetch`.
#[must_use]
pub fn fetch_job(deps: RevenueDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: FETCH,
            queue: "sync",
            max_attempts: 5,
            timeout: Duration::from_secs(120),
            critical: false,
        },
        Arc::new(Fetch {
            service: crate::service(deps),
        }),
    )
}

struct Fetch {
    service: Service,
}

impl JobHandler for Fetch {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: FetchArgs = job.args()?;
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = self.service.run_fetch(args) => result,
            }
        })
    }
}

fn store(e: &wrapt_revenue_api::RevenueError) -> JobError {
    // The purge fence is set (PL7 Revenue): the job ends, it does not retry.
    if matches!(e, wrapt_revenue_api::RevenueError::Disabled) {
        return JobError::Cancelled;
    }
    JobError::retryable(format!("the revenue store is unavailable ({})", e.reason()))
}

/// The price expansions (CP0): the tiers and the currency options. The one list that the fetch
/// and the backfill (with a `data.` prefix) both use.
pub(crate) const PRICE_EXPANSIONS: [&str; 2] = ["tiers", "currency_options"];

/// The expansions a retrieve asks for (D6): a price's tiers and currency options, a charge's
/// balance transaction.
fn expansions(kind: StripeObjectKind) -> Vec<String> {
    match kind {
        StripeObjectKind::Price => PRICE_EXPANSIONS.iter().map(|e| (*e).to_owned()).collect(),
        StripeObjectKind::Charge => vec!["balance_transaction".to_owned()],
        _ => Vec::new(),
    }
}

/// The currency codes of a tiered price whose `currency_options` has an entry without `tiers`
/// (Stripe lists the nested tiers as separately expandable). Empty when nothing is missing.
pub(crate) fn codes_lacking_tiers(raw: &StripeRaw) -> Vec<String> {
    let Ok(price) = serde_json::from_slice::<Value>(&raw.bytes) else {
        return Vec::new();
    };
    if price["billing_scheme"] != "tiered" {
        return Vec::new();
    }
    let Some(options) = price["currency_options"].as_object() else {
        return Vec::new();
    };
    if options
        .values()
        .all(|o| o.get("tiers").is_some_and(|t| !t.is_null()))
    {
        return Vec::new();
    }
    options.keys().cloned().collect()
}

fn refs(names: &[String]) -> Vec<&str> {
    names.iter().map(String::as_str).collect()
}

/// Whether Stripe answered with a deleted object (`{"id": .., "deleted": true}`).
fn is_deleted(raw: &StripeRaw) -> bool {
    #[derive(Deserialize)]
    struct Marker {
        #[serde(default)]
        deleted: bool,
    }
    serde_json::from_slice::<Marker>(&raw.bytes).is_ok_and(|m| m.deleted)
}

impl Service {
    fn fetch_cx(&self) -> Ctx {
        Ctx::system("revenue.fetch", self.deps.clock.clone())
    }

    /// One `revenue.fetch` job.
    pub(crate) async fn run_fetch(&self, args: FetchArgs) -> Result<(), JobError> {
        let cx = self.fetch_cx();
        if !self.enabled(&cx) {
            return Err(JobError::Snooze(GATE_RECHECK));
        }
        let kind = StripeObjectKind::parse(&args.kind)
            .filter(|k| table_of(*k).is_some())
            .ok_or_else(|| JobError::permanent("unknown_kind", "an object kind is not fetched"))?;
        let mut tx = self.begin_w(&cx).await.map_err(|e| store(&e))?;
        let source = Self::source_by_id(&mut tx, args.source_id, false)
            .await
            .map_err(|e| store(&e))?;
        let requested: Option<(i64, i64)> = sqlx::query_as(
            "SELECT requested_gen, served_gen FROM revenue.fetch_request
             WHERE source_id = $1 AND kind = $2 AND object_id = $3",
        )
        .bind(args.source_id)
        .bind(kind.as_str())
        .bind(&args.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| store(&unavailable(e)))?;
        tx.rollback().await.map_err(|e| store(&unavailable(e)))?;
        // A paused source calls nothing: the request stays and resuming the source serves it.
        let Some(source) = source.filter(SourceFull::is_active) else {
            return Ok(());
        };
        let Some((requested, served)) = requested else {
            return Ok(());
        };
        if served >= requested {
            return Ok(());
        }
        let mut attempts = 0;
        loop {
            match self.fetch_once(&cx, &source, kind, &args).await {
                Ok(()) => break,
                Err(PageError::Write(WriteError::Stale)) if attempts < STALE_RETRIES => {
                    attempts += 1;
                }
                Err(failure) => {
                    self.mark_fetch_failed(&cx, source.id, kind, &args.id, &failure)
                        .await
                        .map_err(|e| store(&e))?;
                    return self.page_failure(&cx, &source, failure).await;
                }
            }
        }
        let mut tx = self.begin_w(&cx).await.map_err(|e| store(&e))?;
        sqlx::query(
            "UPDATE revenue.fetch_request SET served_gen = GREATEST(served_gen, $4),
                    first_failed_at = CASE WHEN GREATEST(served_gen, $4) >= requested_gen
                                           THEN NULL ELSE first_failed_at END
             WHERE source_id = $1 AND kind = $2 AND object_id = $3",
        )
        .bind(source.id)
        .bind(kind.as_str())
        .bind(&args.id)
        .bind(requested)
        .execute(&mut *tx)
        .await
        .map_err(|e| store(&unavailable(e)))?;
        tx.commit().await.map_err(|e| store(&unavailable(e)))?;
        self.record_success(&cx, source.id)
            .await
            .map_err(|e| store(&e))
    }

    /// Stamps the request with the time it first failed (kept while it keeps failing); a rate
    /// limit is a wait, not a failure. The tick turns a stamp older than
    /// `revenue.webhook_failure_alert_min` into `revenue.sync.failed` (REV-FR-32).
    async fn mark_fetch_failed(
        &self,
        cx: &Ctx,
        source_id: Uuid,
        kind: StripeObjectKind,
        id: &str,
        failure: &PageError,
    ) -> Result<(), wrapt_revenue_api::RevenueError> {
        if matches!(
            failure,
            PageError::Api(wrapt_integrations_api::stripe::StripeApiError::RateLimited { .. })
        ) {
            return Ok(());
        }
        let mut tx = self.begin_w(cx).await?;
        sqlx::query(
            "UPDATE revenue.fetch_request SET first_failed_at = COALESCE(first_failed_at, $4)
             WHERE source_id = $1 AND kind = $2 AND object_id = $3",
        )
        .bind(source_id)
        .bind(kind.as_str())
        .bind(id)
        .bind(self.deps.clock.now())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)
    }

    /// The webhook-failure alert (REV-FR-32): a source whose webhook-driven fetches have been
    /// failing for longer than `revenue.webhook_failure_alert_min` raises `revenue.sync.failed`
    /// (kind `webhook`) once per incident; `webhook_alerted_at` marks the incident and is cleared
    /// when no fetch of the source is failing any more. A source that is not active is skipped
    /// (its pause has its own alert).
    pub(crate) async fn check_webhook_failures(
        &self,
        cx: &Ctx,
    ) -> Result<(), wrapt_revenue_api::RevenueError> {
        let now = self.deps.clock.now();
        let limit = jiff::SignedDuration::from_mins(i64::from(
            self.deps
                .settings
                .get(&crate::settings::WEBHOOK_FAILURE_ALERT_MIN),
        ));
        let cutoff = wrapt_core::Timestamp::from_jiff(
            now.as_jiff()
                .checked_sub(limit)
                .unwrap_or(jiff::Timestamp::MIN),
        );
        let mut tx = self.begin_w(cx).await?;
        sqlx::query(
            "UPDATE revenue.source s SET webhook_alerted_at = NULL
             WHERE webhook_alerted_at IS NOT NULL AND NOT EXISTS (
                 SELECT 1 FROM revenue.fetch_request f
                 WHERE f.source_id = s.id AND f.first_failed_at IS NOT NULL
                   AND f.requested_gen > f.served_gen)",
        )
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let due: Vec<(Uuid, String, i64, wrapt_core::Timestamp)> = sqlx::query_as(
            "SELECT s.id, s.key, s.consecutive_failures, min(f.first_failed_at)
             FROM revenue.source s JOIN revenue.fetch_request f ON f.source_id = s.id
             WHERE s.status = 'active' AND s.webhook_alerted_at IS NULL
               AND f.first_failed_at IS NOT NULL AND f.requested_gen > f.served_gen
             GROUP BY s.id, s.key, s.consecutive_failures
             HAVING min(f.first_failed_at) <= $1
             ORDER BY s.key",
        )
        .bind(cutoff)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        for (source_id, key, failures, since) in due {
            let claimed: Option<Uuid> = sqlx::query_scalar(
                "UPDATE revenue.source SET webhook_alerted_at = $2
                 WHERE id = $1 AND webhook_alerted_at IS NULL RETURNING id",
            )
            .bind(source_id)
            .bind(now)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
            if claimed.is_none() {
                continue;
            }
            crate::events::emit(
                &self.deps.events,
                &mut tx,
                "revenue.sync.failed",
                "source",
                &key,
                source_id,
                &wrapt_revenue_api::SyncFailedV1 {
                    source_id,
                    key: key.clone(),
                    kind: "webhook".to_owned(),
                    consecutive_failures: i32::try_from(failures).unwrap_or(i32::MAX),
                    drift_ratio: None,
                    since,
                },
            )
            .await?;
        }
        tx.commit().await.map_err(unavailable)
    }

    /// Retrieves the object and writes what it is: its rows, or its tombstone.
    async fn fetch_once(
        &self,
        cx: &Ctx,
        source: &SourceFull,
        kind: StripeObjectKind,
        args: &FetchArgs,
    ) -> Result<(), PageError> {
        let reason = if args.reason == "events_pull" {
            FetchReason::EventsPull
        } else {
            FetchReason::Webhook
        };
        let table = table_of(kind).ok_or(PageError::Shape)?;
        let answer = self
            .deps
            .stripe
            .retrieve(
                cx,
                source.connection(),
                kind,
                &args.id,
                &refs(&expansions(kind)),
            )
            .await?;
        let rows: Vec<RawRow> = match answer {
            None => {
                // Stripe has no such object: the tombstone keeps the last state we knew.
                let known = self
                    .deps
                    .writer()
                    .latest_payload(table, &source.warehouse_id, &args.id)
                    .await?;
                let Some(known) = known else {
                    return Ok(());
                };
                let prov = Provenance {
                    fetched_at_ms: self.deps.clock.now().as_jiff().as_millisecond(),
                    reason,
                    event_id: args.event_id.clone(),
                    api_version: source.api_version.clone(),
                };
                vec![
                    extract(table, &source.warehouse_id, &known, &prov, true)
                        .map_err(|_| PageError::Shape)?,
                ]
            }
            Some(raw) => {
                let prov = provenance(&raw, reason, &args.event_id);
                if is_deleted(&raw) {
                    let payload = std::str::from_utf8(&raw.bytes).map_err(|_| PageError::Shape)?;
                    vec![
                        extract(table, &source.warehouse_id, payload, &prov, true)
                            .map_err(|_| PageError::Shape)?,
                    ]
                } else {
                    self.live_rows(cx, source, kind, &raw, &prov).await?
                }
            }
        };
        let source_ref = SourceRef {
            id: source.id,
            key: source.warehouse_id.clone(),
        };
        // The customers whose mapping signals this object carries (D16): the customer itself, its
        // subscriptions (metadata) and its checkout sessions (client reference).
        let mut customers: Vec<String> = rows
            .iter()
            .filter_map(|r| match r {
                RawRow::Customer(c) if c.deleted == 0 => Some(c.id.clone()),
                RawRow::Subscription(s) if s.deleted == 0 => Some(s.customer_id.clone()),
                RawRow::CheckoutSession(c) if c.deleted == 0 => Some(c.customer_id.clone()),
                _ => None,
            })
            .filter(|c| !c.is_empty())
            .collect();
        customers.sort();
        customers.dedup();
        self.deps.writer().write(cx, &source_ref, rows).await?;
        if !customers.is_empty() {
            let mut tx = self.begin_w(cx).await?;
            for customer in customers {
                crate::mapping::enqueue_map(
                    &self.deps,
                    &mut tx,
                    &crate::mapping::MapArgs {
                        source_id: Some(source.id),
                        customer: Some(customer),
                    },
                )
                .await?;
            }
            tx.commit().await.map_err(unavailable)?;
        }
        Ok(())
    }

    /// A price as the catalog needs it: when a tiered price has a currency option without its
    /// tiers, one more retrieve asks `currency_options.<code>.tiers` for every code the price
    /// lists (the codes are discovered from the price itself, never from the source currency).
    /// Used by the fetch and the backfill alike.
    pub(crate) async fn complete_price(
        &self,
        cx: &Ctx,
        source: &SourceFull,
        raw: &StripeRaw,
    ) -> Result<StripeRaw, PageError> {
        let codes = codes_lacking_tiers(raw);
        if codes.is_empty() {
            return Ok(raw.clone());
        }
        let mut expand = expansions(StripeObjectKind::Price);
        expand.extend(codes.iter().map(|c| format!("currency_options.{c}.tiers")));
        let again = self
            .deps
            .stripe
            .retrieve(
                cx,
                source.connection(),
                StripeObjectKind::Price,
                &raw.id,
                &refs(&expand),
            )
            .await?;
        Ok(again.unwrap_or_else(|| raw.clone()))
    }

    /// The rows of a live object: its own, those of the lists it embeds (continued through their
    /// endpoints), and for a charge its expanded balance transaction and its refunds.
    async fn live_rows(
        &self,
        cx: &Ctx,
        source: &SourceFull,
        kind: StripeObjectKind,
        raw: &StripeRaw,
        prov: &Provenance,
    ) -> Result<Vec<RawRow>, PageError> {
        let completed;
        let raw = if kind == StripeObjectKind::Price {
            completed = self.complete_price(cx, source, raw).await?;
            &completed
        } else {
            raw
        };
        let mut expanded =
            rows_for(kind, &source.warehouse_id, raw, prov).map_err(|_| PageError::Shape)?;
        let mut rows = std::mem::take(&mut expanded.rows);
        let mut more = expanded.more;
        while let Some(next) = more.take() {
            more = self
                .continue_list(cx, source, next, prov, &mut rows)
                .await?;
        }
        // The list is complete here (a failed page left the loop with an error): children stored
        // earlier that it no longer names were removed from their parent, so they are tombstoned.
        self.retire_removed_children(source, kind, raw, prov, &mut rows)
            .await?;
        if kind == StripeObjectKind::Charge {
            let payload = std::str::from_utf8(&raw.bytes).map_err(|_| PageError::Shape)?;
            if let Some(bt) = expanded_balance_transaction(&source.warehouse_id, payload, prov)
                .map_err(|_| PageError::Shape)?
            {
                rows.push(bt);
            }
            let mut after: Option<String> = None;
            loop {
                let page = self
                    .deps
                    .stripe
                    .refunds_for_charge_page(cx, source.connection(), &raw.id, after.as_deref())
                    .await?;
                for item in &page.items {
                    let text = std::str::from_utf8(&item.bytes).map_err(|_| PageError::Shape)?;
                    let refund_prov = provenance(item, prov.reason, &prov.event_id);
                    rows.push(
                        extract(
                            crate::raw::Table::Refunds,
                            &source.warehouse_id,
                            text,
                            &refund_prov,
                            false,
                        )
                        .map_err(|_| PageError::Shape)?,
                    );
                }
                match (page.has_more, page.items.last()) {
                    (true, Some(last)) => after = Some(last.id.clone()),
                    _ => break,
                }
            }
        }
        Ok(rows)
    }

    /// Appends the tombstones of the invoice lines or subscription items of the parent that were
    /// stored before and are absent from the complete list in `rows`. A payload that does not
    /// embed the list names nothing and retires nothing.
    async fn retire_removed_children(
        &self,
        source: &SourceFull,
        kind: StripeObjectKind,
        raw: &StripeRaw,
        prov: &Provenance,
        rows: &mut Vec<RawRow>,
    ) -> Result<(), PageError> {
        let (table, list) = match kind {
            StripeObjectKind::Invoice => (crate::raw::Table::InvoiceLines, "lines"),
            StripeObjectKind::Subscription => (crate::raw::Table::SubscriptionItems, "items"),
            _ => return Ok(()),
        };
        let payload: Value = serde_json::from_slice(&raw.bytes).map_err(|_| PageError::Shape)?;
        if !payload[list]["data"].is_array() {
            return Ok(());
        }
        let present: std::collections::BTreeSet<String> =
            rows.iter().skip(1).map(|r| r.id().to_owned()).collect();
        let customer = rows
            .first()
            .and_then(RawRow::customer_id)
            .unwrap_or_default()
            .to_owned();
        let stored = self
            .deps
            .writer()
            .live_children(table, &source.warehouse_id, &raw.id)
            .await?;
        for (id, known, order) in stored {
            if present.contains(&id) {
                continue;
            }
            let mut row = if table == crate::raw::Table::InvoiceLines {
                crate::raw::columns::invoice_line(
                    &source.warehouse_id,
                    &known,
                    &raw.id,
                    &customer,
                    order,
                    prov,
                )
            } else {
                extract(table, &source.warehouse_id, &known, prov, false)
            }
            .map_err(|_| PageError::Shape)?;
            row.set_deleted();
            rows.push(row);
        }
        Ok(())
    }

    /// Enqueues a fetch for every request of a source that no fetch served (events recorded while
    /// it was paused), in `tx`. Called when the source resumes.
    pub(crate) async fn kick_pending_fetches(
        &self,
        tx: &mut wrapt_db::Tx,
        source: &SourceFull,
    ) -> Result<(), wrapt_revenue_api::RevenueError> {
        let pending: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT kind, object_id, requested_gen FROM revenue.fetch_request
             WHERE source_id = $1 AND requested_gen > served_gen ORDER BY kind, object_id",
        )
        .bind(source.id)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        for (kind, id, generation) in pending {
            let args = FetchArgs {
                source_id: source.id,
                kind,
                id,
                generation,
                reason: "webhook".to_owned(),
                event_id: String::new(),
            };
            self.enqueue_fetch(tx, &source.warehouse_id, &args, None)
                .await?;
        }
        Ok(())
    }
}
