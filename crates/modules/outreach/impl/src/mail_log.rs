//! The `outreach.mail_log` consumer (ML1b T5, plan Tasks 13 and 14): when a mail left through
//! `integrations.action.executed` (`kind=email`, `provider=google`), it records the mail on the
//! CRM timeline (`MailFeed`, an `email.sent` item per company it concerns) and, for a partner
//! source, in the partner's history (`PartnerMailLog`, "Mail sent by <name>").
//!
//! It is producer-side, like the Meetings feed, and runs whether or not `outreach.enabled` is on:
//! a mail that left must be logged. The sender, the source and its access come from the
//! `send_request` claim, which is committed before the provider is called; the claim is found by
//! the receipt id once Outreach stored it, and otherwise by the event's sender, recipients,
//! subject and source, confirmed against the receipt stored under the claim's key. Both ports
//! are idempotent on the receipt id and the dedupe table makes a replay free.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_crm_api::{MailFact, MailSender, MailSource};
use wrapt_db::Tx;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, dedupe,
};
use wrapt_integrations_api::events::{ACTION_EXECUTED, ActionExecutedV1};
use wrapt_integrations_api::receipt_key;

use crate::{LateOutreach, SCHEMA, fence};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const MAIL_LOG_CONSUMER: &str = "outreach.mail_log";

/// The `outreach.mail_log` consumer over the late-bound module handles.
#[must_use]
pub fn mail_log_consumer(late: LateOutreach) -> ConsumerSpec {
    ConsumerSpec::new(
        MAIL_LOG_CONSUMER,
        EventFilter::Types(vec![ACTION_EXECUTED]),
        Arc::new(MailLog(late)),
    )
}

struct MailLog(LateOutreach);

fn retryable<E: std::fmt::Display>(error: E) -> HandlerError {
    tracing::warn!(%error, "outreach.mail_log: the mail could not be logged");
    HandlerError::retryable("the mail log is unavailable")
}

/// The claim a receipt belongs to.
struct Claim {
    sender: Uuid,
    sender_name: String,
    source_kind: Option<String>,
    source_ref: Option<String>,
    campaign_ref: Option<String>,
    visibility_ref: Option<String>,
    visibility_entity_id: Option<Uuid>,
    data_classes: Vec<String>,
    /// The project the mail belongs to; `None` for a claim the backfill has not reached.
    project: Option<Uuid>,
}

const CLAIM_COLUMNS: &str = "id, sender_user_id, connection_id, idempotency_key, receipt_id, \
     sender_name, source_kind, source_ref, campaign_ref, visibility_ref, visibility_entity_id, \
     data_classes, project_id";

fn claim_of(r: &sqlx::postgres::PgRow) -> Result<Claim, sqlx::Error> {
    Ok(Claim {
        sender: r.try_get("sender_user_id")?,
        sender_name: r.try_get("sender_name")?,
        source_kind: r.try_get("source_kind")?,
        source_ref: r.try_get("source_ref")?,
        campaign_ref: r.try_get("campaign_ref")?,
        visibility_ref: r.try_get("visibility_ref")?,
        visibility_entity_id: r.try_get("visibility_entity_id")?,
        data_classes: r.try_get("data_classes")?,
        project: r.try_get("project_id")?,
    })
}

impl MailLog {
    /// The claim of the event's receipt, or `None` when Outreach holds none (not its mail).
    async fn find(
        tx: &mut Tx,
        cx: &Ctx,
        deps: &crate::OutreachDeps,
        event: &Event,
        payload: &ActionExecutedV1,
    ) -> Result<Option<Claim>, HandlerError> {
        let receipt = payload.receipt.id;
        let by_receipt =
            format!("SELECT {CLAIM_COLUMNS} FROM outreach.send_request WHERE receipt_id = $1");
        if let Some(row) = sqlx::query(sqlx::AssertSqlSafe(by_receipt))
            .bind(receipt.to_string())
            .fetch_optional(&mut **tx)
            .await
            .map_err(retryable)?
        {
            return Ok(Some(claim_of(&row).map_err(retryable)?));
        }
        // Not stored yet (the send is still finishing): the claim that matches the event, and
        // whose key holds this very receipt. Every identical claim is checked (the receipt lookup is
        // exact), up to a generous cap, so a burst of identical sends is never cut short.
        let source_kind = payload
            .source_ref
            .as_ref()
            .and_then(|v| v.get("kind"))
            .and_then(|v| v.as_str());
        let source_ref = payload
            .source_ref
            .as_ref()
            .and_then(|v| v.get("ref"))
            .and_then(|v| v.as_str());
        let candidates = format!(
            "SELECT {CLAIM_COLUMNS} FROM outreach.send_request \
             WHERE sender_user_id = $1 AND subject = $2 AND to_addrs = $3 AND cc_addrs = $4 \
               AND status IN ('sending', 'sent') AND receipt_id IS NULL \
               AND source_kind IS NOT DISTINCT FROM $5 AND source_ref IS NOT DISTINCT FROM $6 \
               AND proposal_ref IS NOT DISTINCT FROM $7 \
             ORDER BY created_at DESC LIMIT 500"
        );
        let rows = sqlx::query(sqlx::AssertSqlSafe(candidates))
            .bind(event.actor.user_id().as_uuid())
            .bind(&payload.subject)
            .bind(&payload.to)
            .bind(&payload.cc)
            .bind(source_kind)
            .bind(source_ref)
            .bind(&payload.proposal_ref)
            .fetch_all(&mut **tx)
            .await
            .map_err(retryable)?;
        for row in &rows {
            let Some(connection) = row
                .try_get::<Option<Uuid>, _>("connection_id")
                .map_err(retryable)?
            else {
                continue;
            };
            let key: String = row.try_get("idempotency_key").map_err(retryable)?;
            let stored = deps
                .receipts
                .action_receipt(
                    cx,
                    &receipt_key(
                        wrapt_integrations_api::ConnectionId::from_uuid(connection),
                        &key,
                    ),
                )
                .await
                .map_err(retryable)?;
            if stored.is_some_and(|s| s.id == receipt) {
                return Ok(Some(claim_of(row).map_err(retryable)?));
            }
        }
        Ok(None)
    }
}

impl EventHandler for MailLog {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the action event version is unknown",
                ));
            }
            let payload: ActionExecutedV1 = serde_json::from_value(event.payload.clone())
                .map_err(|_| HandlerError::unsupported("the action payload is malformed"))?;
            if payload.kind != "email" || payload.provider != "google" {
                return Ok(());
            }
            let deps = self
                .0
                .deps()
                .cloned()
                .ok_or_else(|| HandlerError::retryable("outreach is not wired yet"))?;
            let feed = self
                .0
                .mail_feed()
                .get()
                .cloned()
                .ok_or_else(|| HandlerError::retryable("the CRM mail feed is not bound yet"))?;
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            // The purge fence, read `FOR SHARE` and held for the whole delivery (the CRM and
            // Campaigns calls below): a purge waits for it; a fenced delivery is deferred (cursor
            // kept, no attempt burned) and nothing is written.
            if fence::is_set(&mut tx).await.map_err(retryable)? {
                let _ = tx.rollback().await;
                return Err(HandlerError::defer("the purge fence is set"));
            }
            if !dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            let Some(claim) = Self::find(&mut tx, cx.ctx(), &deps, event, &payload).await? else {
                tracing::warn!(receipt = %payload.receipt.id, "outreach.mail_log: no send request holds this receipt");
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            };
            let source = claim
                .source_kind
                .as_ref()
                .zip(claim.source_ref.as_ref())
                .map(|(kind, reference)| MailSource {
                    kind: kind.clone(),
                    reference: reference.clone(),
                    campaign_ref: claim.campaign_ref.clone(),
                });
            let fact = MailFact {
                receipt_id: payload.receipt.id,
                sent_at: event.occurred_at,
                sender: MailSender {
                    user_key: claim.sender.to_string(),
                    name: claim.sender_name.clone(),
                },
                subject: payload.subject.clone(),
                to: payload.to.clone(),
                cc: payload.cc.clone(),
                source,
                subject_refs: payload.subject_refs.clone(),
                visibility_ref: claim.visibility_ref.clone(),
                visibility_entity_id: claim.visibility_entity_id,
                data_classes: claim.data_classes.clone(),
            };
            // The companies the mail concerns are looked up in the request's project only.
            let outcome = match feed.apply_in(cx.ctx(), fact, claim.project).await {
                Ok(outcome) => outcome,
                // The CRM is not enabled right now: wait, nothing burned, cursor kept.
                Err(wrapt_crm_api::CrmError::Disabled) => {
                    let _ = tx.rollback().await;
                    return Err(HandlerError::defer("the CRM is not enabled"));
                }
                Err(error) => return Err(retryable(error)),
            };
            tracing::debug!(?outcome, "outreach.mail_log: CRM feed applied");
            if claim.source_kind.as_deref() == Some("campaign_partner")
                && let Some(partner) = claim
                    .source_ref
                    .as_deref()
                    .and_then(|r| r.parse::<Uuid>().ok())
            {
                let log =
                    self.0.partner_log().get().cloned().ok_or_else(|| {
                        HandlerError::retryable("the partner log is not bound yet")
                    })?;
                // The CRM leg above is idempotent on the receipt, so a deferred partner leg
                // replays it for free once Campaigns is enabled.
                match log
                    .record(
                        cx.ctx(),
                        partner,
                        wrapt_core::id::UserId::from_uuid(claim.sender),
                        event.occurred_at,
                        payload.receipt.id,
                    )
                    .await
                {
                    Ok(_) => {}
                    Err(wrapt_campaigns_api::CampaignsError::Disabled) => {
                        let _ = tx.rollback().await;
                        return Err(HandlerError::defer("Campaigns is not enabled"));
                    }
                    Err(error) => return Err(retryable(error)),
                }
            }
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}
