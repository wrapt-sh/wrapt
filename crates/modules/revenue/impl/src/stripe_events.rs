//! Revenue's `StripeEvents` (plan DT7c D4, D7): the receiver of the Stripe connector's webhook
//! deliveries and gap-fill reads. An event is deduplicated, recorded, mapped to the objects it
//! names, and each object gets a fetch request (see [`crate::fetch`]); the payload of a webhook
//! is a notification, never the state.

use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::StripeEvents;
use wrapt_integrations_api::sdk::ConnectionInfo;
use wrapt_integrations_api::stripe::{EventVia, StripeEventEnvelope, StripeObjectKind};
use wrapt_jobs::JobDraft;
use wrapt_revenue_api::RevenueError;

use crate::RevenueDeps;
use crate::fetch::{FETCH, FETCH_DELAY, FetchArgs, fetch_ordering_key};
use crate::raw::columns::extract;
use crate::raw::objects::table_of;
use crate::raw::{EventRecord, FetchReason, Provenance, SourceRef};
use crate::service::{Service, unavailable};
use crate::sources::SourceFull;

/// The receiver Revenue binds into the Stripe connector.
#[derive(Clone)]
pub struct RevenueStripeEvents {
    service: Service,
}

impl RevenueStripeEvents {
    /// The receiver over the module's handles.
    #[must_use]
    pub fn new(deps: RevenueDeps) -> Self {
        Self {
            service: crate::service(deps),
        }
    }
}

/// What an event asks of Revenue.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The objects to fetch, in a fixed order.
    pub fetch: Vec<(StripeObjectKind, String)>,
    /// The object a `*.deleted` event wrote a tombstone for.
    pub tombstone: Option<(StripeObjectKind, String)>,
}

fn text(object: &Value, field: &str) -> Option<String> {
    object
        .get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Maps an event to the objects it names (plan D7), by the type of its `data.object`:
///
/// - an invoice (`invoice.*`): the invoice, its lines come with it; an invoice item
///   (`invoiceitem.*`): the invoice it belongs to, when it has one;
/// - a subscription (`customer.subscription.*`): the subscription, its items come with it;
/// - a charge (`charge.*`): the charge, its balance transaction and refunds come with it;
///   a refund (`charge.refund.updated`, `refund.*`): the refund and its charge;
/// - a credit note, customer, product, price or checkout session: that object.
///
/// A `*.deleted` event is a tombstone of its object and fetches nothing, except a deleted
/// subscription: Stripe keeps it as `canceled`, and that state is what churn needs. Events whose
/// object is none of these (`customer.source.created`) name nothing.
pub(crate) fn plan(event_type: &str, object: &Value) -> Plan {
    use StripeObjectKind as K;
    let id = text(object, "id");
    let own = |kind: K| id.clone().map(|id| (kind, id));
    let deleted = event_type.ends_with(".deleted");
    let primary = match object.get("object").and_then(Value::as_str) {
        Some("invoiceitem") => {
            let fetch = if deleted {
                Vec::new()
            } else {
                text(object, "invoice")
                    .map(|invoice| (K::Invoice, invoice))
                    .into_iter()
                    .collect()
            };
            return Plan {
                fetch,
                tombstone: None,
            };
        }
        Some("invoice") => own(K::Invoice),
        Some("subscription") => own(K::Subscription),
        Some("customer") => own(K::Customer),
        Some("refund") => own(K::Refund),
        Some("charge") => own(K::Charge),
        Some("credit_note") => own(K::CreditNote),
        Some("product") => own(K::Product),
        Some("price") => own(K::Price),
        Some("checkout.session") => own(K::CheckoutSession),
        _ => None,
    };
    let Some(primary) = primary else {
        return Plan::default();
    };
    if deleted {
        let fetch = if primary.0 == K::Subscription {
            vec![primary.clone()]
        } else {
            Vec::new()
        };
        return Plan {
            fetch,
            tombstone: Some(primary),
        };
    }
    let mut fetch = vec![primary.clone()];
    if primary.0 == K::Refund
        && let Some(charge) = text(object, "charge")
    {
        fetch.push((K::Charge, charge));
    }
    fetch.sort_by(|a, b| (a.0.as_str(), &a.1).cmp(&(b.0.as_str(), &b.1)));
    fetch.dedup();
    Plan {
        fetch,
        tombstone: None,
    }
}

fn reason(via: &EventVia) -> FetchReason {
    match via {
        EventVia::Webhook { .. } => FetchReason::Webhook,
        EventVia::GapFill => FetchReason::EventsPull,
    }
}

impl Service {
    /// Receives one event: dedupe, tombstone, record, request fetches.
    pub(crate) async fn receive_event(
        &self,
        connection: uuid::Uuid,
        event: StripeEventEnvelope,
        via: EventVia,
    ) -> Result<(), RevenueError> {
        let cx = Ctx::system("revenue.stripe_events", self.deps.clock.clone());
        let mut tx = self.begin_w(&cx).await?;
        let source = Self::source_by_connection(&mut tx, connection)
            .await?
            .ok_or(RevenueError::NotFound)?;
        let seen: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM revenue.stripe_event WHERE source_id = $1 AND event_id = $2)",
        )
        .bind(source.id)
        .bind(&event.id)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        if seen {
            return Ok(());
        }
        // ADR-0112 decision 6 and 15: the account's binding names the project. A router failure
        // fails the delivery (the connector retries it; nothing is stamped wrongly). A binding that
        // disagrees with the source's own project is refused with the same retryable error:
        // nothing is recorded and an alert is logged, and the connector keeps the delivery (and
        // does not advance a gap-fill cursor past it) until the binding is corrected, when the
        // retry is recorded. The events a delivery leads to carry the source's project, never a
        // different one. No router, no binding or isolation off (the router answers nothing):
        // handled exactly as before.
        if let Some(router) = &self.deps.router {
            let routed = router
                .projects_for("stripe_account", &source.stripe_account_id)
                .await
                .map_err(unavailable)?;
            if let [only] = routed.as_slice()
                && source.project_id.is_some_and(|p| p != only.as_uuid())
            {
                tracing::error!(
                    source = %source.key,
                    "revenue: a Stripe delivery is refused, the account is bound to another project than the source's; it is retried until the binding agrees"
                );
                return Err(RevenueError::Unavailable);
            }
        }
        // A body that is not an object names nothing to fetch; the event is still recorded.
        let object: Value = serde_json::from_slice(&event.data_object).unwrap_or(Value::Null);
        let mut plan = plan(&event.event_type, &object);
        // A deletion that cannot be written now (a paused source, the module off) is kept as a
        // fetch request of the deleted object: resuming the source, or the job passing the
        // gate, retrieves it and writes the tombstone, and a later gap-fill of the same event
        // is a duplicate that loses nothing.
        let deferred = !(source.is_active() && self.enabled(&cx));
        if deferred
            && let Some(object) = &plan.tombstone
            && !plan.fetch.contains(object)
        {
            plan.fetch.push(object.clone());
            plan.fetch
                .sort_by(|a, b| (a.0.as_str(), &a.1).cmp(&(b.0.as_str(), &b.1)));
        }
        // The gate off and a paused source take no ClickHouse action; the request is kept in
        // `fetch_request` and served when the source resumes (a paused source enqueues no job;
        // with the gate off the job waits for it).
        if source.is_active()
            && self.enabled(&cx)
            && let Some((kind, id)) = &plan.tombstone
        {
            self.write_tombstone(&cx, &source, *kind, id, &event, &via)
                .await?;
        }
        let now = self.deps.clock.now();
        let mut tx = self.begin_w(&cx).await?;
        let (via_name, webhook) = match via {
            EventVia::Webhook { .. } => ("webhook", true),
            EventVia::GapFill => ("events_pull", false),
        };
        let lag_ms = now.as_jiff().as_millisecond() - event.created.as_jiff().as_millisecond();
        let inserted = sqlx::query(
            "INSERT INTO revenue.stripe_event (source_id, event_id, event_type, created_at, received_at, received_via, lag_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (source_id, event_id) DO NOTHING",
        )
        .bind(source.id)
        .bind(&event.id)
        .bind(&event.event_type)
        .bind(event.created)
        .bind(now)
        .bind(via_name)
        .bind(lag_ms)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        if inserted == 0 {
            tx.rollback().await.map_err(unavailable)?;
            return Ok(());
        }
        sqlx::query(
            "UPDATE revenue.source SET
                last_event_at = GREATEST(COALESCE(last_event_at, $2), $2),
                last_webhook_at = CASE WHEN $3 THEN $4 ELSE last_webhook_at END,
                last_pull_at = CASE WHEN $3 THEN last_pull_at ELSE $4 END
             WHERE id = $1",
        )
        .bind(source.id)
        .bind(event.created)
        .bind(webhook)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        // The body is archived in the transaction that records the event (D8). A webhook body
        // reaches Revenue parsed, so the archived text is the re-serialized object.
        self.deps
            .write_hooks
            .archive_event(
                &mut tx,
                &SourceRef {
                    id: source.id,
                    key: source.warehouse_id.clone(),
                },
                &EventRecord {
                    id: &event.id,
                    event_type: &event.event_type,
                    created_secs: event.created.as_jiff().as_second(),
                    object: &object,
                    received_ms: now.as_jiff().as_millisecond(),
                    via: via_name,
                    api_version: &source.api_version,
                },
            )
            .await
            .map_err(|e| unavailable(format!("archive: {e}")))?;
        // Objects are requested in one order, so concurrent events lock the same rows and
        // ordering keys in the same sequence.
        for (kind, id) in &plan.fetch {
            self.request_fetch(
                &mut tx,
                &source,
                *kind,
                id,
                via_name,
                &event.id,
                Some(FETCH_DELAY),
                now,
            )
            .await?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(())
    }

    /// The single-flight request of one object: increments `requested_gen` and, for an active
    /// source, enqueues `revenue.fetch` in the same transaction (see `fetch.rs`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn request_fetch(
        &self,
        tx: &mut wrapt_db::Tx,
        source: &SourceFull,
        kind: StripeObjectKind,
        id: &str,
        reason: &str,
        event_id: &str,
        delay: Option<Duration>,
        now: wrapt_core::Timestamp,
    ) -> Result<(), RevenueError> {
        let generation: i64 = sqlx::query_scalar(
            "INSERT INTO revenue.fetch_request (source_id, kind, object_id, requested_gen, requested_at)
             VALUES ($1, $2, $3, 1, $4)
             ON CONFLICT (source_id, kind, object_id)
             DO UPDATE SET requested_gen = revenue.fetch_request.requested_gen + 1, requested_at = EXCLUDED.requested_at
             RETURNING requested_gen",
        )
        .bind(source.id)
        .bind(kind.as_str())
        .bind(id)
        .bind(now)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        if source.is_active() {
            let args = FetchArgs {
                source_id: source.id,
                kind: kind.as_str().to_owned(),
                id: id.to_owned(),
                generation,
                reason: reason.to_owned(),
                event_id: event_id.to_owned(),
            };
            self.enqueue_fetch(tx, &source.warehouse_id, &args, delay)
                .await?;
        }
        Ok(())
    }

    /// Enqueues `revenue.fetch` for one object in `tx`, behind the fetches of the same object.
    pub(crate) async fn enqueue_fetch(
        &self,
        tx: &mut wrapt_db::Tx,
        source_key: &str,
        args: &FetchArgs,
        delay: Option<Duration>,
    ) -> Result<(), RevenueError> {
        let jobs = self.deps.jobs.get().ok_or(RevenueError::Unavailable)?;
        let kind = StripeObjectKind::parse(&args.kind).ok_or(RevenueError::Unavailable)?;
        let mut draft = JobDraft::new(FETCH, args)
            .ordering_key(&fetch_ordering_key(source_key, kind, &args.id));
        if let Some(delay) = delay {
            draft = draft.delay(delay);
        }
        jobs.enqueue(tx, draft).await.map_err(unavailable)?;
        Ok(())
    }

    /// Writes the tombstone of a `*.deleted` event: `deleted = 1` and the event's `data.object`.
    async fn write_tombstone(
        &self,
        cx: &Ctx,
        source: &SourceFull,
        kind: StripeObjectKind,
        id: &str,
        event: &StripeEventEnvelope,
        via: &EventVia,
    ) -> Result<(), RevenueError> {
        let Some(table) = table_of(kind) else {
            return Ok(());
        };
        let payload = std::str::from_utf8(&event.data_object).map_err(unavailable)?;
        let prov = Provenance {
            fetched_at_ms: self.deps.clock.now().as_jiff().as_millisecond(),
            reason: reason(via),
            event_id: event.id.clone(),
            api_version: source.api_version.clone(),
        };
        let Ok(row) = extract(table, &source.warehouse_id, payload, &prov, true) else {
            // Nothing to write for a body that is not an object; the event is still recorded.
            tracing::warn!(id, "revenue: a deleted event carries no object");
            return Ok(());
        };
        let source_ref = SourceRef {
            id: source.id,
            key: source.warehouse_id.clone(),
        };
        self.deps
            .writer()
            .write(cx, &source_ref, vec![row])
            .await
            .map_err(|e| unavailable(format!("tombstone: {e}")))?;
        Ok(())
    }

    /// An event gap beyond the Events API retention: a partial backfill from `since`.
    pub(crate) async fn partial_backfill(
        &self,
        connection: uuid::Uuid,
        since: Timestamp,
    ) -> Result<(), RevenueError> {
        let cx = Ctx::system("revenue.stripe_events", self.deps.clock.clone());
        let mut tx = self.begin_w(&cx).await?;
        let source = Self::source_by_connection(&mut tx, connection)
            .await?
            .ok_or(RevenueError::NotFound)?;
        if source.is_active() {
            self.request_backfill_in(
                &mut tx,
                source.id,
                &source.warehouse_id,
                None,
                Some(since),
                false,
            )
            .await?;
            tx.commit().await.map_err(unavailable)?;
        } else {
            tx.rollback().await.map_err(unavailable)?;
        }
        Ok(())
    }
}

fn integrations(error: &RevenueError) -> IntegrationsError {
    tracing::warn!(reason = %error.reason(), "revenue: an event could not be taken");
    IntegrationsError::Unavailable
}

#[async_trait]
impl StripeEvents for RevenueStripeEvents {
    async fn event(
        &self,
        _cx: &Ctx,
        connection: &ConnectionInfo,
        event: StripeEventEnvelope,
        via: EventVia,
    ) -> Result<(), IntegrationsError> {
        self.service
            .receive_event(connection.id.as_uuid(), event, via)
            .await
            .map_err(|e| integrations(&e))
    }

    async fn gap_exceeded(
        &self,
        _cx: &Ctx,
        connection: &ConnectionInfo,
        since: Timestamp,
    ) -> Result<(), IntegrationsError> {
        self.service
            .partial_backfill(connection.id.as_uuid(), since)
            .await
            .map_err(|e| integrations(&e))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn kinds(plan: &Plan) -> Vec<(&'static str, &str)> {
        plan.fetch
            .iter()
            .map(|(k, i)| (k.as_str(), i.as_str()))
            .collect()
    }

    #[test]
    fn families_map_to_their_objects() {
        let invoice = json!({"id": "in_DT7cA", "object": "invoice"});
        assert_eq!(
            kinds(&plan("invoice.paid", &invoice)),
            [("invoice", "in_DT7cA")]
        );
        let item = json!({"id": "ii_DT7cA", "object": "invoiceitem", "invoice": "in_DT7cB"});
        assert_eq!(
            kinds(&plan("invoiceitem.created", &item)),
            [("invoice", "in_DT7cB")]
        );
        let pending = json!({"id": "ii_DT7cA", "object": "invoiceitem", "invoice": null});
        assert!(plan("invoiceitem.created", &pending).fetch.is_empty());
        let refund = json!({"id": "re_DT7cA", "object": "refund", "charge": "ch_DT7cA"});
        assert_eq!(
            kinds(&plan("charge.refund.updated", &refund)),
            [("charge", "ch_DT7cA"), ("refund", "re_DT7cA")]
        );
        // Objects that are none of the stored kinds name nothing.
        let card = json!({"id": "card_DT7cA", "object": "card"});
        assert!(plan("customer.source.created", &card).fetch.is_empty());
        assert!(
            plan("invoice.paid", &json!({"object": "invoice"}))
                .fetch
                .is_empty()
        );
    }

    #[test]
    fn deleted_events_are_tombstones() {
        let customer = json!({"id": "cus_DT7cA", "object": "customer"});
        let p = plan("customer.deleted", &customer);
        assert!(p.fetch.is_empty());
        assert_eq!(
            p.tombstone,
            Some((StripeObjectKind::Customer, "cus_DT7cA".to_owned()))
        );
        // A deleted subscription is also fetched: it lives on as `canceled`.
        let sub = plan(
            "customer.subscription.deleted",
            &json!({"id": "sub_DT7cA", "object": "subscription"}),
        );
        assert_eq!(kinds(&sub), [("subscription", "sub_DT7cA")]);
        assert!(sub.tombstone.is_some());
    }
}
