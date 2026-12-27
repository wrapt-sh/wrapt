//! Signed webhook delivery to service plugins (PL8 D4, amendments A5 and A7; ADR-0006 "Webhook
//! delivery").
//!
//! * **Queueing.** The built-in consumer `plugins.webhooks` ([`super::events::webhook_consumer`])
//!   calls [`Plugins::enqueue_webhooks`] for every published event. A delivery row is queued for
//!   each enabled service plugin that consumes the event type (a public core type, or a plugin
//!   type through `plugins.plugin_event.published`) and may read the event's object under the
//!   plugin's current reach. A row keeps a reference to the event, never a copy.
//! * **Attempts.** [`Plugins::deliver_due`] (the scheduled job, and an eager task right after
//!   queueing) takes each due row, re-reads the plugin's current state, permissions, projects and
//!   the event's current ACL (A7), signs the body with the plugin's secret and posts it. A 2xx is
//!   delivered; a 4xx other than 408 and 429 is dead at once; anything else retries with
//!   exponential backoff from 30 seconds to 2 hours until 24 hours after queueing, then the
//!   delivery is dead. The plugins service holds no `jobs` grants, so attempts are driven by a
//!   claim on the row (`next_attempt_at` leased forward), not by one job per delivery.
//! * **Stopping.** Disable, remove, purge, rotation and a narrowing upgrade cancel open rows; every
//!   attempt re-checks the plugin's state and `service_generation` before sending, and the
//!   subscription is switched off after 24 hours of consecutive failures with an Inbox item for the
//!   installing admin.
//!
//! Delivery is at least once and never part of the event's transaction.

use std::time::Duration;

use serde_json::json;
use uuid::Uuid;
use wrapt_core::{Ctx, FieldError, Timestamp};
use wrapt_events::{AclSnapshot, AuditOutcome, Event, EventDraft, Payloads};
use wrapt_plugins_api::{DeliveryPage, DeliveryView, PluginsError};

use super::client::{ApprovedService, ServiceCallError, ServiceRequest, ServiceResponse};
use super::events::{
    PLUGIN_EVENT_PUBLISHED, PluginEventPublishedV1, WEBHOOKS_DISABLED, WebhooksDisabledV1,
    plugin_subject,
};
use super::repo::{Attempt, CredentialRow, DeliveryRow, DeliveryWrite};
use crate::audit;
use crate::error::{db, internal, sqlx_err};
use crate::repo;
use crate::service::{Plugins, gate};
use crate::service_tier::credentials::account_spec;
use crate::service_tier::repo as tier_repo;

/// A delivery that has not succeeded 24 hours after it was queued is dead (ADR-0006).
pub const DELIVERY_WINDOW_SECS: i64 = 24 * 3600;
/// Settled deliveries are kept 30 days (ADR-0006).
pub const RETENTION_SECS: i64 = 30 * 24 * 3600;
/// The first retry delay.
const BACKOFF_FIRST_SECS: i64 = 30;
/// The longest retry delay (ADR-0006: up to 2 hours).
const BACKOFF_MAX_SECS: i64 = 2 * 3600;
/// How long one POST may take.
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(10);
/// A claimed delivery that has no outcome after this long is taken again (a worker died).
const CLAIM_LEASE_SECS: i64 = 120;
/// The cap on a webhook response body (read and dropped).
const RESPONSE_MAX_BODY: usize = 4096;
/// How many due rows one run takes.
const BATCH: i64 = 100;
const STATUSES: [&str; 6] = [
    "pending",
    "retrying",
    "delivered",
    "dead",
    "cancelled",
    "cancelled_unauthorized",
];

/// The delay before retry number `attempts` (1 after the first failed attempt): 30 seconds,
/// doubling, never above 2 hours.
#[must_use]
pub fn retry_delay_secs(attempts: i64) -> i64 {
    let doublings = u32::try_from(attempts.saturating_sub(1))
        .unwrap_or(0)
        .min(20);
    BACKOFF_FIRST_SECS
        .saturating_mul(1_i64 << doublings)
        .min(BACKOFF_MAX_SECS)
}

fn plus(ts: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_microsecond(
        ts.as_microsecond()
            .saturating_add(secs.saturating_mul(1_000_000)),
    )
    .unwrap_or(ts)
}

fn unix_seconds(ts: Timestamp) -> i64 {
    ts.as_microsecond().div_euclid(1_000_000)
}

/// The type the plugin consumes this event as, if it consumes it: a core type it listed, or the
/// plugin type inside `plugins.plugin_event.published` (never its own events back).
fn consumed_type(service: &ApprovedService, event: &Event) -> Option<String> {
    let consume = &service.manifest.permissions.events_consume;
    if event.event_type == PLUGIN_EVENT_PUBLISHED {
        let payload: PluginEventPublishedV1 = serde_json::from_value(event.payload.clone()).ok()?;
        if payload.plugin == service.id {
            return None;
        }
        consume
            .contains(&payload.event_type)
            .then_some(payload.event_type)
    } else {
        consume
            .contains(&event.event_type)
            .then(|| event.event_type.clone())
    }
}

/// The JSON a plugin receives: the event envelope without the ACL snapshot, the client key, the
/// trace context and the feed position. A plugin event is delivered under the plugin's own type
/// with its data as the payload.
fn delivery_body(
    event: &Event,
    plugin_type: &str,
    delivery: Uuid,
) -> Result<Vec<u8>, PluginsError> {
    let (payload, source) = if event.event_type == PLUGIN_EVENT_PUBLISHED {
        let p: PluginEventPublishedV1 =
            serde_json::from_value(event.payload.clone()).map_err(|e| internal(&e))?;
        (
            json!({"data": p.data, "subject": p.subject}),
            Some(p.plugin),
        )
    } else {
        (event.payload.clone(), None)
    };
    let body = json!({
        "id": event.id,
        "delivery_id": delivery,
        "type": plugin_type,
        "schema_version": event.schema_version,
        "occurred_at": event.occurred_at,
        "actor": event.actor,
        "subject": event.subject,
        "payload": payload,
        "facets": event.facets,
        "source_plugin": source,
        "causation_id": event.causation_id,
        "correlation_id": event.correlation_id,
    });
    serde_json::to_vec(&body).map_err(|e| internal(&e))
}

enum Outcome {
    Delivered(u16),
    Permanent(Option<u16>, String),
    Retry(Option<u16>, String),
}

fn classify(result: Result<ServiceResponse, ServiceCallError>) -> Outcome {
    match result {
        Ok(r) if (200..300).contains(&r.status) => Outcome::Delivered(r.status),
        Ok(r) if (300..400).contains(&r.status) => {
            Outcome::Permanent(Some(r.status), "redirects are not followed".to_owned())
        }
        Ok(r) if r.status == 408 || r.status == 429 => {
            Outcome::Retry(Some(r.status), format!("status {}", r.status))
        }
        Ok(r) if (400..500).contains(&r.status) => {
            Outcome::Permanent(Some(r.status), format!("status {}", r.status))
        }
        Ok(r) => Outcome::Retry(Some(r.status), format!("status {}", r.status)),
        Err(ServiceCallError::Timeout) => Outcome::Retry(None, "timeout".to_owned()),
        Err(ServiceCallError::Refused(why)) => {
            Outcome::Retry(None, format!("address refused: {why}"))
        }
        Err(ServiceCallError::NotApproved | ServiceCallError::Unreachable) => {
            Outcome::Retry(None, "unreachable".to_owned())
        }
    }
}

/// What the checks before sending decided.
enum Verdict {
    /// Send it: the plugin as it is now, with the credential's sealed secret.
    Send(Box<ApprovedService>, Box<CredentialRow>),
    /// End the delivery without sending.
    Settle(&'static str),
}

fn view(row: DeliveryRow) -> DeliveryView {
    DeliveryView {
        id: row.id,
        plugin_id: row.plugin_id,
        event_id: row.event_id,
        event_type: row.event_type,
        status: row.status,
        attempts: row.attempts,
        next_attempt_at: row.next_attempt_at,
        last_status: row.last_status,
        last_error: row.last_error,
        created_at: row.created_at,
        settled_at: row.settled_at,
    }
}

fn invalid(pointer: &str, code: &str, message: &str) -> PluginsError {
    PluginsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

impl Plugins {
    /// Queues a delivery of `event` for every enabled service plugin that consumes it and may
    /// read its object. Idempotent per (plugin, event), so a replayed event queues nothing twice.
    ///
    /// # Errors
    /// `Unavailable` while the runtime is not bound or the database fails (the consumer retries).
    pub(crate) async fn enqueue_webhooks(
        &self,
        cx: &Ctx,
        event: &Event,
    ) -> Result<(), PluginsError> {
        let runtime = self.service_runtime().ok_or(PluginsError::Unavailable)?;
        if event.event_type != PLUGIN_EVENT_PUBLISHED
            && !runtime.public_types.contains(&event.event_type)
        {
            return Ok(());
        }
        let mut tx = self.begin(cx).await?;
        let services = self.approved_services(&mut tx).await?;
        let mut queued = false;
        for service in &services {
            let Some(plugin_type) = consumed_type(service, event) else {
                continue;
            };
            let sub = tier_repo::subscription(&mut tx, &service.id)
                .await
                .map_err(sqlx_err)?;
            if sub.is_some_and(|s| s.disabled_at.is_some()) {
                continue;
            }
            let Some(cred) = tier_repo::live_credential(&mut tx, &service.id)
                .await
                .map_err(sqlx_err)?
            else {
                continue;
            };
            if cred.generation != service.generation {
                continue;
            }
            let grant = account_spec(
                &service.id,
                &service.manifest.permissions,
                &cred.project_ids,
            );
            if !runtime.access.may_receive(&grant, event).await? {
                continue;
            }
            let row = tier_repo::enqueue_delivery(
                &mut tx,
                &DeliveryWrite {
                    id: Uuid::now_v7(),
                    plugin_id: &service.id,
                    event_id: event.id.as_uuid(),
                    event_type: &plugin_type,
                    event_feed_seq: event.feed_seq,
                    generation: cred.generation,
                    next_attempt_at: cx.now(),
                    created_at: cx.now(),
                },
            )
            .await
            .map_err(sqlx_err)?;
            queued |= row.is_some();
        }
        tx.commit().await.map_err(|e| db(&e))?;
        if queued && runtime.eager {
            self.spawn_eager(cx);
        }
        Ok(())
    }

    /// Starts the detached eager delivery task, unless the delivery gate refuses (the instance is
    /// moving: the scheduled sweep delivers later). The task holds the gate's hold for its whole
    /// life, so the move's freeze waits for it (OV4f D2 step 5).
    fn spawn_eager(&self, cx: &Ctx) {
        let hold = match self
            .service_runtime()
            .and_then(|r| r.delivery_gate.as_ref())
        {
            Some(gate) => match gate() {
                Some(hold) => Some(hold),
                None => return,
            },
            None => None,
        };
        let this = self.clone();
        let cx = cx.clone();
        tokio::spawn(async move {
            let _hold = hold;
            if let Err(e) = this.deliver_due(&cx).await {
                tracing::warn!(error = %e, "eager webhook delivery failed");
            }
        });
    }

    /// The `plugins.deliver_webhooks` job: attempts every delivery that is due. Returns how many
    /// attempts were made (a delivery cancelled before sending is not one).
    ///
    /// # Errors
    /// A database failure reading the queue.
    pub async fn deliver_due(&self, cx: &Ctx) -> Result<u32, PluginsError> {
        let mut tx = self.begin(cx).await?;
        let due = tier_repo::due_deliveries(&mut tx, cx.now(), BATCH)
            .await
            .map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let mut attempted = 0;
        for row in due {
            match self.attempt_delivery(cx, &row).await {
                Ok(true) => attempted += 1,
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!(delivery = %row.id, error = %e, "a webhook attempt failed to run");
                }
            }
        }
        Ok(attempted)
    }

    /// The checks before sending (A7): the plugin is an enabled service plugin, its credential
    /// is live and of the generation the delivery was queued under, the subscription is on, and
    /// the plugin still consumes the type.
    async fn delivery_verdict(
        &self,
        tx: &mut wrapt_db::Tx,
        row: &DeliveryRow,
    ) -> Result<Verdict, PluginsError> {
        let rows = repo::all(tx, false).await.map_err(sqlx_err)?;
        let Some(plugin) = rows.iter().find(|r| r.id == row.plugin_id) else {
            return Ok(Verdict::Settle("cancelled"));
        };
        let Some(service) = self.approved_service_of(tx, plugin).await? else {
            return Ok(Verdict::Settle("cancelled"));
        };
        let Some(cred) = tier_repo::live_credential(tx, &row.plugin_id)
            .await
            .map_err(sqlx_err)?
        else {
            return Ok(Verdict::Settle("cancelled"));
        };
        if cred.generation != row.generation
            || service.generation != row.generation
            || cred.signing_secret_ref.is_none()
        {
            return Ok(Verdict::Settle("cancelled"));
        }
        if tier_repo::subscription(tx, &row.plugin_id)
            .await
            .map_err(sqlx_err)?
            .is_some_and(|s| s.disabled_at.is_some())
        {
            return Ok(Verdict::Settle("cancelled"));
        }
        let still_consumed = service
            .manifest
            .permissions
            .events_consume
            .contains(&row.event_type);
        let has_path = service
            .manifest
            .service
            .as_ref()
            .is_some_and(|s| s.webhooks.is_some());
        if !still_consumed {
            return Ok(Verdict::Settle("cancelled_unauthorized"));
        }
        if !has_path {
            return Ok(Verdict::Settle("cancelled"));
        }
        Ok(Verdict::Send(Box::new(service), Box::new(cred)))
    }

    /// Ends a delivery without sending it.
    async fn settle(
        &self,
        cx: &Ctx,
        row: &DeliveryRow,
        status: &'static str,
    ) -> Result<(), PluginsError> {
        let mut tx = self.begin(cx).await?;
        tier_repo::settle_delivery(&mut tx, &row.plugin_id, row.id, status, cx.now())
            .await
            .map_err(sqlx_err)?;
        tx.commit().await.map_err(|e| db(&e))
    }

    /// One attempt. Returns whether a request was sent.
    async fn attempt_delivery(&self, cx: &Ctx, due: &DeliveryRow) -> Result<bool, PluginsError> {
        let now = cx.now();
        let runtime = self.service_runtime();
        // Claim and judge in one short transaction.
        let mut tx = self.begin(cx).await?;
        let Some(row) = tier_repo::claim_delivery(
            &mut tx,
            &due.plugin_id,
            due.id,
            now,
            plus(now, CLAIM_LEASE_SECS),
        )
        .await
        .map_err(sqlx_err)?
        else {
            tx.rollback().await.map_err(|e| db(&e))?;
            return Ok(false);
        };
        let verdict = self.delivery_verdict(&mut tx, &row).await;
        tx.commit().await.map_err(|e| db(&e))?;
        let (service, cred) = match verdict? {
            Verdict::Send(service, cred) => (*service, *cred),
            Verdict::Settle(status) => {
                self.settle(cx, &row, status).await?;
                return Ok(false);
            }
        };
        // The event is read again from the feed and judged against the current ACL and the
        // plugin's current reach (A7).
        let Some(runtime) = runtime else {
            self.settle(cx, &row, "cancelled_unauthorized").await?;
            return Ok(false);
        };
        let event = match self.read_event(cx, &row).await {
            Ok(Some(event)) => event,
            Ok(None) => {
                return self
                    .finish_attempt(
                        cx,
                        &row,
                        &service,
                        Outcome::Permanent(None, "the event is no longer available".to_owned()),
                    )
                    .await
                    .map(|()| false);
            }
            Err(e) => {
                tracing::warn!(delivery = %row.id, error = %e, "reading the event failed");
                return self
                    .finish_attempt(
                        cx,
                        &row,
                        &service,
                        Outcome::Retry(None, "the event could not be read".to_owned()),
                    )
                    .await
                    .map(|()| false);
            }
        };
        let grant = account_spec(
            &service.id,
            &service.manifest.permissions,
            &cred.project_ids,
        );
        match runtime.access.may_receive(&grant, &event).await {
            Ok(true) => {}
            Ok(false) => {
                self.settle(cx, &row, "cancelled_unauthorized").await?;
                return Ok(false);
            }
            Err(e) => {
                tracing::warn!(delivery = %row.id, error = %e, "the ACL check failed");
                return self
                    .finish_attempt(
                        cx,
                        &row,
                        &service,
                        Outcome::Retry(None, "the access check failed".to_owned()),
                    )
                    .await
                    .map(|()| false);
            }
        }
        // Last look at the plugin's state before anything leaves (generation re-check).
        match self.approved_service(cx, &row.plugin_id).await? {
            Some(again) if again.generation == row.generation => {}
            _ => {
                self.settle(cx, &row, "cancelled").await?;
                return Ok(false);
            }
        }
        let tier = self.service_tier()?;
        let sealed = cred.signing_secret_ref.as_deref().unwrap_or_default();
        let secret = match tier.vault.open(&row.plugin_id, sealed).await {
            Ok(secret) => secret,
            Err(e) => {
                tracing::warn!(delivery = %row.id, error = %e, "the signing secret could not be opened");
                return self
                    .finish_attempt(
                        cx,
                        &row,
                        &service,
                        Outcome::Retry(None, "the signing secret is unavailable".to_owned()),
                    )
                    .await
                    .map(|()| false);
            }
        };
        let body = delivery_body(&event, &row.event_type, row.id)?;
        let signature =
            wrapt_plugin_sdk::webhook_signature::sign(secret.as_bytes(), unix_seconds(now), &body);
        let path = service
            .manifest
            .service
            .as_ref()
            .and_then(|s| s.webhooks.clone())
            .unwrap_or_default();
        let request = ServiceRequest::post(path, body)
            .timeout(DELIVERY_TIMEOUT)
            .max_response(RESPONSE_MAX_BODY)
            .header("Content-Type", "application/json")
            .header(wrapt_plugin_sdk::webhook_signature::HEADER, signature)
            .header("Workplace-Event-Id", event.id.as_uuid().to_string())
            .header("Workplace-Event-Type", row.event_type.clone())
            .header("Workplace-Delivery-Id", row.id.to_string());
        let outcome = classify(self.call_approved(&service, &request).await);
        self.finish_attempt(cx, &row, &service, outcome).await?;
        Ok(true)
    }

    /// The event of a delivery, read again from the feed by its position.
    async fn read_event(&self, cx: &Ctx, row: &DeliveryRow) -> Result<Option<Event>, PluginsError> {
        let Some(seq) = row.event_feed_seq else {
            return Ok(None);
        };
        let events = wrapt_events::feed::read_after(&self.deps.db, cx, seq - 1, 1, Payloads::With)
            .await
            .map_err(|e| internal(&e))?;
        Ok(events.into_iter().find(|e| e.id.as_uuid() == row.event_id))
    }

    /// Records the outcome of an attempt: delivered, retrying with backoff, or dead, and the
    /// run of failures that can switch the subscription off.
    async fn finish_attempt(
        &self,
        cx: &Ctx,
        row: &DeliveryRow,
        service: &ApprovedService,
        outcome: Outcome,
    ) -> Result<(), PluginsError> {
        let now = cx.now();
        let attempts = row.attempts + 1;
        let deadline = plus(row.created_at, DELIVERY_WINDOW_SECS);
        let (status, http_status, error, next) = match &outcome {
            Outcome::Delivered(code) => ("delivered", Some(i64::from(*code)), None, None),
            Outcome::Permanent(code, text) => {
                ("dead", code.map(i64::from), Some(text.clone()), None)
            }
            Outcome::Retry(code, text) => {
                if now.as_microsecond() >= deadline.as_microsecond() {
                    ("dead", code.map(i64::from), Some(text.clone()), None)
                } else {
                    let at = plus(now, retry_delay_secs(attempts));
                    let at = if at.as_microsecond() > deadline.as_microsecond() {
                        deadline
                    } else {
                        at
                    };
                    (
                        "retrying",
                        code.map(i64::from),
                        Some(text.clone()),
                        Some(at),
                    )
                }
            }
        };
        let mut tx = self.begin(cx).await?;
        let recorded = tier_repo::record_attempt(
            &mut tx,
            &row.plugin_id,
            row.id,
            &Attempt {
                status,
                http_status,
                error: error.as_deref(),
                next_attempt_at: next,
            },
            now,
        )
        .await
        .map_err(sqlx_err)?;
        if recorded.is_none() {
            // Cancelled while the request was in flight: the cancellation stands.
            tx.rollback().await.map_err(|e| db(&e))?;
            return Ok(());
        }
        if matches!(outcome, Outcome::Delivered(_)) {
            tier_repo::clear_failing(&mut tx, &row.plugin_id)
                .await
                .map_err(sqlx_err)?;
        } else {
            let since = tier_repo::mark_failing(&mut tx, &row.plugin_id, row.created_at)
                .await
                .map_err(sqlx_err)?;
            if status == "dead" {
                audit::record_details(
                    &mut tx,
                    cx,
                    "webhook_dead",
                    AuditOutcome::Failed,
                    json!({
                        "plugin": row.plugin_id,
                        "delivery": row.id,
                        "event_type": row.event_type,
                        "attempts": attempts,
                        "last_status": http_status,
                    }),
                )
                .await?;
            }
            if since.is_some_and(|s| {
                now.as_microsecond() >= plus(s, DELIVERY_WINDOW_SECS).as_microsecond()
            }) {
                self.disable_webhooks(cx, &mut tx, service).await?;
            }
        }
        tx.commit().await.map_err(|e| db(&e))
    }

    /// Switches the plugin's webhook subscription off after 24 hours of consecutive failures
    /// (ADR-0006): open deliveries are cancelled, and the installing admin is told through an
    /// event the shell turns into an Inbox item.
    async fn disable_webhooks(
        &self,
        cx: &Ctx,
        tx: &mut wrapt_db::Tx,
        service: &ApprovedService,
    ) -> Result<(), PluginsError> {
        let now = cx.now();
        tier_repo::disable_subscription(tx, &service.id, now)
            .await
            .map_err(sqlx_err)?;
        tier_repo::cancel_open_deliveries(tx, &service.id, "cancelled", now)
            .await
            .map_err(sqlx_err)?;
        audit::record_details(
            tx,
            cx,
            "webhooks_disabled",
            AuditOutcome::Failed,
            json!({"plugin": service.id, "reason": "failing_24h"}),
        )
        .await?;
        if let (Some(runtime), Some(admin)) = (self.service_runtime(), service.installed_by) {
            let payload = WebhooksDisabledV1 {
                plugin: service.id.clone(),
                reason: "failing_24h".to_owned(),
                recipients: vec![admin],
            };
            let draft = EventDraft::new(
                WEBHOOKS_DISABLED,
                plugin_subject(&service.id)?,
                &payload,
                AclSnapshot::restricted(vec![admin]),
            )
            .map_err(|e| internal(&e))?;
            runtime
                .events
                .emit(tx, draft)
                .await
                .map_err(|e| internal(&e))?;
        }
        Ok(())
    }

    /// The retention sweep (ADR-0006): deletes deliveries that settled more than 30 days ago.
    /// Returns how many.
    ///
    /// # Errors
    /// A database failure.
    pub async fn sweep_deliveries(&self, cx: &Ctx) -> Result<u64, PluginsError> {
        let mut tx = self.begin(cx).await?;
        let n = tier_repo::delete_settled_before(&mut tx, plus(cx.now(), -RETENTION_SECS))
            .await
            .map_err(sqlx_err)?;
        tx.commit().await.map_err(|e| db(&e))?;
        Ok(n)
    }

    /// A page of a plugin's deliveries (admin only).
    pub(crate) async fn list_deliveries(
        &self,
        cx: &Ctx,
        id: &str,
        status: Option<&str>,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<DeliveryPage, PluginsError> {
        gate(cx, true)?;
        if status.is_some_and(|s| !STATUSES.contains(&s)) {
            return Err(invalid(
                "/status",
                "unknown_status",
                "An unknown delivery status.",
            ));
        }
        let after = match cursor {
            None => None,
            Some(text) => Some(parse_cursor(text).ok_or_else(|| {
                invalid(
                    "/cursor",
                    "bad_cursor",
                    "The cursor is not one this list gave.",
                )
            })?),
        };
        let limit = i64::from(limit.clamp(1, 100));
        let mut tx = self.begin(cx).await?;
        let rows = repo::all(&mut tx, false).await.map_err(sqlx_err)?;
        if !rows.iter().any(|r| r.id == id) {
            return Err(PluginsError::NotFound);
        }
        let mut found = tier_repo::list_deliveries(&mut tx, id, status, after, limit + 1)
            .await
            .map_err(sqlx_err)?;
        tx.rollback().await.map_err(|e| db(&e))?;
        let more = i64::try_from(found.len()).unwrap_or(i64::MAX) > limit;
        found.truncate(usize::try_from(limit).unwrap_or(100));
        let next_cursor = if more {
            found
                .last()
                .map(|r| format!("{}_{}", r.created_at.as_microsecond(), r.id))
        } else {
            None
        };
        Ok(DeliveryPage {
            items: found.into_iter().map(view).collect(),
            next_cursor,
        })
    }

    /// Puts a dead delivery back in the queue and turns the subscription back on (admin only).
    pub(crate) async fn requeue_delivery(
        &self,
        cx: &Ctx,
        id: &str,
        delivery: Uuid,
    ) -> Result<DeliveryView, PluginsError> {
        gate(cx, true)?;
        let now = cx.now();
        let mut tx = self.begin(cx).await?;
        let rows = repo::all(&mut tx, false).await.map_err(sqlx_err)?;
        let plugin = rows
            .iter()
            .find(|r| r.id == id)
            .ok_or(PluginsError::NotFound)?;
        if self.approved_service_of(&mut tx, plugin).await?.is_none() {
            return Err(PluginsError::InvalidState("not_enabled"));
        }
        if tier_repo::delivery(&mut tx, id, delivery, false)
            .await
            .map_err(sqlx_err)?
            .is_none()
        {
            return Err(PluginsError::NotFound);
        }
        let generation = tier_repo::generation(&mut tx, id)
            .await
            .map_err(sqlx_err)?
            .unwrap_or(0);
        let row = tier_repo::requeue_dead(&mut tx, id, delivery, now, generation, now)
            .await
            .map_err(sqlx_err)?
            .ok_or(PluginsError::InvalidState("not_dead"))?;
        tier_repo::enable_subscription(&mut tx, id)
            .await
            .map_err(sqlx_err)?;
        audit::record_details(
            &mut tx,
            cx,
            "webhook_retry",
            AuditOutcome::Success,
            json!({"plugin": id, "delivery": delivery}),
        )
        .await?;
        tx.commit().await.map_err(|e| db(&e))?;
        if self.service_runtime().is_some_and(|r| r.eager) {
            self.spawn_eager(cx);
        }
        Ok(view(row))
    }
}

fn parse_cursor(text: &str) -> Option<(Timestamp, Uuid)> {
    let (micros, id) = text.split_once('_')?;
    Some((
        Timestamp::from_microsecond(micros.parse().ok()?).ok()?,
        id.parse().ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backoff_doubles_from_thirty_seconds_to_two_hours() {
        let delays: Vec<i64> = (1..=10).map(retry_delay_secs).collect();
        assert_eq!(delays, [30, 60, 120, 240, 480, 960, 1920, 3840, 7200, 7200]);
        assert_eq!(retry_delay_secs(10_000), 7200);
    }
}
