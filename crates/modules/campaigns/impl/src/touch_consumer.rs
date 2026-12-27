//! The `campaigns.touch` consumer (plan decisions 5, 6, 8 and 17, ADR-0105): turns a CRM person's
//! first and last touch and self-reported answer into lead links. For every non-draft campaign
//! whose slug equals a touch's campaign (without case) it writes one `touch` row per person,
//! first touch giving `sourced` and last touch `last_non_direct`; a self-reported answer is
//! routed to an alias, a tracked-link code or the unmapped queue. A retraction already recorded
//! for the same (campaign, person, basis) blocks the write, an erased person writes nothing, and
//! a touch for a merged person lands on the survivor. It runs while `campaigns.enabled` is off,
//! so a cursor never skips events.

use std::collections::BTreeSet;
use std::sync::Arc;

use futures_core::future::BoxFuture;
use serde_json::json;
use uuid::Uuid;
use wrapt_campaigns_api::{Basis, LeadModel};
use wrapt_core::{Ctx, Timestamp};
use wrapt_crm_api::{PERSON_TOUCH_RECORDED, PersonTouchRecordedV1, PersonTouchV1};
use wrapt_db::Tx;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, dedupe,
};

use crate::lead_repo::{self, LeadRow};
use crate::leads::{self, Route, RowState, TouchIn, WriteDecision};
use crate::repo::CampaignRow;
use crate::service::{Failure, Service};
use crate::{LateCampaigns, SCHEMA};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const TOUCH_CONSUMER: &str = "campaigns.touch";

/// The `campaigns.touch` consumer over the late-bound module handles.
#[must_use]
pub fn touch_consumer(late: LateCampaigns) -> ConsumerSpec {
    ConsumerSpec::new(
        TOUCH_CONSUMER,
        EventFilter::Types(vec![PERSON_TOUCH_RECORDED]),
        Arc::new(Touch(late)),
    )
}

struct Touch(LateCampaigns);

fn retryable<T>(_: T) -> HandlerError {
    HandlerError::retryable("the campaign leads are unavailable")
}

fn touch_in(t: &PersonTouchV1) -> TouchIn {
    TouchIn {
        campaign: t.campaign.clone(),
        at: t.at,
    }
}

/// The model names in stable order, existing ones first.
fn union_models(existing: &[String], new: &[LeadModel]) -> Vec<String> {
    let mut all: BTreeSet<u8> = BTreeSet::new();
    let rank = |m: &str| match m {
        "sourced" => Some(0),
        "influenced" => Some(1),
        "last_non_direct" => Some(2),
        _ => None,
    };
    all.extend(existing.iter().filter_map(|m| rank(m)));
    all.extend(new.iter().filter_map(|m| rank(m.as_str())));
    all.into_iter()
        .map(|i| ["sourced", "influenced", "last_non_direct"][usize::from(i)].to_owned())
        .collect()
}

/// What one write to a campaign needs.
struct Write<'a> {
    campaign: &'a CampaignRow,
    person: &'a str,
    basis: Basis,
    models: &'a [LeadModel],
    first: Option<Timestamp>,
    last: Option<Timestamp>,
    evidence: serde_json::Value,
    now: Timestamp,
}

impl Service {
    /// Writes (or widens) one automatic link unless a retraction or an erasure blocks it.
    async fn write_automatic(&self, tx: &mut Tx, w: &Write<'_>) -> Result<(), Failure> {
        let rows = lead_repo::lead_rows_of(tx, w.campaign.id, w.person).await?;
        let states: Vec<RowState> = rows
            .iter()
            .filter_map(|r| {
                Some(RowState {
                    basis: Basis::parse(&r.basis)?,
                    retracted: r.retracted_at.is_some(),
                })
            })
            .collect();
        match leads::write_decision(false, &states, w.basis) {
            WriteDecision::Suppressed | WriteDecision::Erased => Ok(()),
            WriteDecision::Insert => {
                lead_repo::insert_lead(
                    tx,
                    &LeadRow {
                        id: Uuid::now_v7(),
                        campaign_id: w.campaign.id,
                        person_key: w.person.to_owned(),
                        company_key: None,
                        basis: w.basis.as_str().to_owned(),
                        models: union_models(&[], w.models),
                        evidence: w.evidence.clone(),
                        created_by: None,
                        created_at: w.now,
                        first_touch_at: w.first,
                        last_touch_at: w.last,
                        retracted_at: None,
                        retracted_by: None,
                        retract_reason: None,
                    },
                )
                .await?;
                self.emit_linked(tx, w.campaign, w.person, w.basis, w.models)
                    .await
            }
            WriteDecision::UpdateActive => {
                let Some(active) = rows
                    .iter()
                    .find(|r| r.basis == w.basis.as_str() && r.retracted_at.is_none())
                else {
                    return Ok(());
                };
                let mut r = active.clone();
                r.models = union_models(&active.models, w.models);
                r.first_touch_at = [active.first_touch_at, w.first].into_iter().flatten().min();
                r.last_touch_at = [active.last_touch_at, w.last].into_iter().flatten().max();
                let widened = r.models != active.models;
                if widened
                    || r.first_touch_at != active.first_touch_at
                    || r.last_touch_at != active.last_touch_at
                {
                    lead_repo::save_lead(tx, &r).await?;
                }
                if widened {
                    self.emit_linked(tx, w.campaign, w.person, w.basis, w.models)
                        .await?;
                }
                Ok(())
            }
        }
    }

    /// Applies one `touch_recorded` payload for the canonical person inside the transaction.
    pub(crate) async fn apply_touch(
        &self,
        tx: &mut Tx,
        person: &str,
        payload: &PersonTouchRecordedV1,
        now: Timestamp,
        project: Option<Uuid>,
    ) -> Result<(), Failure> {
        lead_repo::lock_person(tx, person).await?;
        let keys = [person.to_owned(), payload.person.clone()];
        if lead_repo::locally_erased(tx, &keys).await? {
            return Ok(());
        }
        let first = payload.first_touch.as_ref().map(touch_in);
        let last = payload.last_touch.as_ref().map(touch_in);
        let slugs: BTreeSet<String> = [first.as_ref(), last.as_ref()]
            .into_iter()
            .flatten()
            .filter_map(|t| t.campaign.as_deref())
            .map(|c| c.trim().to_lowercase())
            .filter(|c| !c.is_empty())
            .collect();
        for slug in slugs {
            for campaign in lead_repo::campaigns_by_slug(tx, &slug, project).await? {
                if let Some(effect) =
                    leads::touch_effect(&campaign.slug, first.as_ref(), last.as_ref())
                {
                    self.write_automatic(
                        tx,
                        &Write {
                            campaign: &campaign,
                            person,
                            basis: Basis::Touch,
                            models: &effect.models,
                            first: effect.first_touch_at,
                            last: effect.last_touch_at,
                            evidence: json!({}),
                            now,
                        },
                    )
                    .await?;
                }
            }
        }
        // The answer is personal text: it is routed here and never stored on a link.
        let Some(answer) = payload
            .self_reported
            .as_deref()
            .and_then(leads::normalize_answer)
        else {
            return Ok(());
        };
        let aliases = lead_repo::aliases_all(tx).await?;
        let codes = lead_repo::codes_all(tx).await?;
        match leads::route_answer(&answer, &aliases, &codes) {
            Route::Alias(ids) => {
                for id in ids {
                    self.write_answer(tx, id, person, Basis::SelfReported, json!({}), now)
                        .await?;
                }
            }
            Route::Code(id) => {
                let code = codes
                    .iter()
                    .find(|(c, cid)| *cid == id && c.eq_ignore_ascii_case(&answer))
                    .map(|(c, _)| c.clone())
                    .unwrap_or_default();
                self.write_answer(tx, id, person, Basis::Code, json!({"link_code": code}), now)
                    .await?;
            }
            Route::Unmapped => {
                lead_repo::bump_unmapped(tx, &answer, now).await?;
            }
        }
        Ok(())
    }

    async fn write_answer(
        &self,
        tx: &mut Tx,
        campaign: Uuid,
        person: &str,
        basis: Basis,
        evidence: serde_json::Value,
        now: Timestamp,
    ) -> Result<(), Failure> {
        let Some(row) = lead_repo::campaign_by_id(tx, campaign).await? else {
            return Ok(());
        };
        self.write_automatic(
            tx,
            &Write {
                campaign: &row,
                person,
                basis,
                models: &[],
                first: None,
                last: None,
                evidence,
                now,
            },
        )
        .await
    }
}

impl EventHandler for Touch {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the touch event version is unknown",
                ));
            }
            let deps = self
                .0
                .deps()
                .ok_or_else(|| HandlerError::retryable("campaigns is not wired yet"))?;
            let payload: PersonTouchRecordedV1 = serde_json::from_value(event.payload.clone())
                .map_err(|_| HandlerError::unsupported("the touch payload is malformed"))?;
            let system = Ctx::system(TOUCH_CONSUMER, deps.clock.clone());
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            // The purge fence: the event waits with its cursor kept (deferred, no attempt used).
            if crate::fence::is_set(&mut tx).await.map_err(retryable)? {
                tx.rollback().await.map_err(retryable)?;
                return Err(HandlerError::defer("the campaigns purge fence is set"));
            }
            if !dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            // Serialise with the merge consumer before resolving anyone: lock the incoming person,
            // then resolve the canonical one inside the lock (the CRM port, then the durable merge
            // redirects). A different canonical person is locked too and the resolution is
            // re-validated until it is stable, so a merge that moved the rows in between is seen.
            // Lock order can differ from the merge's (sorted) order; a deadlock the database
            // detects fails the handler retryably and the event is delivered again.
            lead_repo::lock_person(&mut tx, &payload.person)
                .await
                .map_err(retryable)?;
            let mut locked: BTreeSet<String> = BTreeSet::from([payload.person.clone()]);
            let mut settled: Option<Option<String>> = None;
            for _ in 0..4 {
                let via_port = deps
                    .keys
                    .canonical_person(&system, &payload.person)
                    .await
                    .map_err(retryable)?;
                let canonical = match via_port {
                    Some(c) => Some(
                        lead_repo::follow_redirects(&mut tx, &c)
                            .await
                            .map_err(retryable)?,
                    ),
                    None => None,
                };
                match canonical {
                    Some(c) if !locked.contains(&c) => {
                        lead_repo::lock_person(&mut tx, &c)
                            .await
                            .map_err(retryable)?;
                        locked.insert(c);
                    }
                    other => {
                        settled = Some(other);
                        break;
                    }
                }
            }
            let Some(canonical) = settled else {
                return Err(retryable(()));
            };
            let mut erased = deps
                .erasure
                .is_erased(&system, &payload.person)
                .await
                .map_err(retryable)?;
            if let (false, Some(c)) = (erased, canonical.as_deref()) {
                erased = deps
                    .erasure
                    .is_erased(&system, c)
                    .await
                    .map_err(retryable)?;
            }
            if let (Some(person), false) = (canonical, erased) {
                Service::new(deps.clone())
                    .apply_touch(
                        &mut tx,
                        &person,
                        &payload,
                        event.occurred_at,
                        event.acl.project_id,
                    )
                    .await
                    .map_err(retryable)?;
            }
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}
