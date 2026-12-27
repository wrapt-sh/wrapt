//! The `campaigns.partner_merge` consumer (plan amendment A7; ADR-0126 section 8, DR5b): when the
//! Directory merges two people (`directory.person.merged`), a partner of the loser becomes a
//! partner of the survivor. When the
//! survivor already is a partner of the same campaign, the survivor's row is kept: the loser's
//! history, feedback and tracked links move onto it, its deliverables are appended up to the cap
//! of 20, the notes are joined and the loser row is deleted. A `merged` history row and a
//! `merged` event record it. The consumer runs while `campaigns.enabled` is off, deduped by event
//! id; a replay finds nothing left to repoint. Every row the merge changes (the partner rows with
//! their before-images, the loser's deleted row whole, the moved history, feedback and tracked
//! links, the new history rows) is logged in `campaigns.merge_move` in the same transaction
//! ([`crate::merge_log`]); the reconciler in [`crate::merge_reconcile`] applies the merges whose
//! events retention trimmed.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use serde_json::Value;
use serde_json::json;
use uuid::Uuid;
use wrapt_campaigns_api::{CampaignsError, PartnerChange, PartnerEventKind};
use wrapt_core::principal::Principal;
use wrapt_core::refs::Ref;
use wrapt_db::Tx;
use wrapt_directory_api::EntityMergedV1;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, dedupe,
};
use wrapt_graph::ResolveState;

use crate::merge_consumer::PERSON_MERGED;
use crate::merge_log::{Moved, PersonMerge, log_move, partner_image};
use crate::partner_repo::{self as prepo, PartnerRow};
use crate::repo;
use crate::service::partners::{history, payload, touched};
use crate::service::{Failure, Service};
use crate::{LateCampaigns, SCHEMA};

/// The consumer's name, as listed in `processed_event`.
pub const PARTNER_MERGE: &str = "campaigns.partner_merge";

const MAX_DELIVERABLES: usize = 20;
const MAX_NOTES: usize = 5000;

/// The `campaigns.partner_merge` consumer over the late-bound module handles.
#[must_use]
pub fn partner_merge_consumer(late: LateCampaigns) -> ConsumerSpec {
    ConsumerSpec::new(
        PARTNER_MERGE,
        EventFilter::Types(vec![PERSON_MERGED]),
        Arc::new(Merge(late)),
    )
}

struct Merge(LateCampaigns);

fn retryable<T>(_: T) -> HandlerError {
    HandlerError::retryable("the partners could not be merged right now")
}

pub(crate) fn is_person(reference: &str) -> bool {
    reference
        .strip_prefix("P-")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn join_notes(keep: &str, extra: &str) -> String {
    let joined = match (keep.is_empty(), extra.is_empty()) {
        (_, true) => keep.to_owned(),
        (true, false) => extra.to_owned(),
        (false, false) => format!("{keep}\n\n{extra}"),
    };
    joined.chars().take(MAX_NOTES).collect()
}

/// Folds the loser's row into the survivor's: what the survivor lacks is adopted, lists and notes
/// are joined.
fn combine(keep: &mut PartnerRow, loser: &PartnerRow) {
    keep.notes = join_notes(&keep.notes, &loser.notes);
    let mut list = keep.deliverables.as_array().cloned().unwrap_or_default();
    for d in loser.deliverables.as_array().cloned().unwrap_or_default() {
        if list.len() >= MAX_DELIVERABLES {
            break;
        }
        list.push(d);
    }
    keep.deliverables = Value::Array(list);
    if keep.outlet.trim().is_empty() {
        keep.outlet.clone_from(&loser.outlet);
    }
    if keep.outlet_url.is_none() {
        keep.outlet_url.clone_from(&loser.outlet_url);
    }
    if keep.company_key.is_none() {
        keep.company_key.clone_from(&loser.company_key);
    }
    if keep.access.is_none() && loser.access.is_some() {
        keep.access.clone_from(&loser.access);
        keep.reminder_task_key.clone_from(&loser.reminder_task_key);
        keep.reminder_notified_at = loser.reminder_notified_at;
    }
    if keep.reach.is_none() {
        keep.reach.clone_from(&loser.reach);
    }
    if keep.fee_minor.is_none() {
        keep.fee_minor = loser.fee_minor;
        keep.fee_currency.clone_from(&loser.fee_currency);
    }
    if keep.value_given_minor.is_none() {
        keep.value_given_minor = loser.value_given_minor;
        keep.value_given_currency
            .clone_from(&loser.value_given_currency);
    }
    if keep.link_code.is_none() {
        keep.link_code.clone_from(&loser.link_code);
    }
}

/// Logs the move of a partner's children (history, feedback, tracked links) onto another partner.
async fn log_children(
    tx: &mut Tx,
    merge: &PersonMerge,
    campaign: Uuid,
    from: Uuid,
    to: Uuid,
    children: [(&'static str, &'static str, Vec<Uuid>); 3],
) -> Result<(), Failure> {
    for (table, column, ids) in children {
        let (before, after) = if column == "partner_ref" {
            (
                json!({column: from.to_string()}),
                json!({column: to.to_string()}),
            )
        } else {
            (json!({column: from}), json!({column: to}))
        };
        for id in ids {
            log_move(
                tx,
                &Moved {
                    merge,
                    table,
                    row_id: id.to_string(),
                    campaign: Some(campaign),
                    action: "moved",
                    before: Some(before.clone()),
                    after: Some(after.clone()),
                },
            )
            .await?;
        }
    }
    Ok(())
}

impl Service {
    /// Repoints every partner of `merge.loser` to `merge.winner`, logging every row it changes;
    /// returns how many partner rows were touched.
    pub(crate) async fn repoint_partners(
        &self,
        tx: &mut Tx,
        cx: &wrapt_core::Ctx,
        merge: &PersonMerge,
    ) -> Result<usize, Failure> {
        let (loser, survivor) = (merge.loser.as_str(), merge.winner.as_str());
        let mut done = 0;
        for found in prepo::partners_of_person(tx, loser).await? {
            // The campaign first, as every partner write does.
            // A deleted campaign is out of reach and stays as it was: it would be a permanent
            // `NotFound` that rolls the live campaigns' reconciliation back too.
            let campaign = match repo::read_campaign(
                tx,
                &Principal::system(),
                repo::Which::Id(found.campaign_id),
                true,
            )
            .await
            {
                Ok(campaign) => campaign,
                Err(Failure::Error(CampaignsError::NotFound)) => continue,
                Err(e) => return Err(e),
            };
            let Some(mut p) = prepo::partner(tx, campaign.id, found.id, true).await? else {
                continue;
            };
            if p.person_key.as_deref() != Some(loser) {
                continue;
            }
            let detail = "Merged with another person record";
            match prepo::partner_by_person(tx, campaign.id, survivor).await? {
                None => {
                    p.person_key = Some(survivor.to_owned());
                    touched(cx, &mut p)?;
                    prepo::save_partner(tx, &p).await?;
                    log_move(
                        tx,
                        &Moved {
                            merge,
                            table: "partner",
                            row_id: p.id.to_string(),
                            campaign: Some(campaign.id),
                            action: "moved",
                            before: Some(json!({"person_key": loser})),
                            after: Some(
                                json!({"person_key": survivor, "version": p.version.get()}),
                            ),
                        },
                    )
                    .await?;
                    let event = history(cx, PartnerEventKind::Merged, None, None, detail);
                    prepo::insert_event(tx, p.id, &event).await?;
                    log_created(tx, merge, campaign.id, p.id, &event.id).await?;
                    self.emit_partner(
                        tx,
                        &campaign,
                        &payload(&campaign, &p, PartnerChange::Merged),
                    )
                    .await?;
                }
                Some(mut keep) => {
                    let (loser_image, keep_before) = (partner_image(&p), partner_image(&keep));
                    combine(&mut keep, &p);
                    touched(cx, &mut keep)?;
                    // The loser's unique person slot goes first, then its children move.
                    let children = [
                        (
                            "partner_event",
                            "partner_id",
                            prepo::event_ids(tx, p.id).await?,
                        ),
                        (
                            "partner_feedback",
                            "partner_id",
                            prepo::feedback_ids(tx, p.id).await?,
                        ),
                        (
                            "tracked_link",
                            "partner_ref",
                            prepo::link_ids(tx, p.id).await?,
                        ),
                    ];
                    prepo::move_children(tx, p.id, keep.id).await?;
                    prepo::repoint_links(tx, p.id, keep.id).await?;
                    log_children(tx, merge, campaign.id, p.id, keep.id, children).await?;
                    prepo::delete_partner(tx, p.id).await?;
                    log_move(
                        tx,
                        &Moved {
                            merge,
                            table: "partner",
                            row_id: p.id.to_string(),
                            campaign: Some(campaign.id),
                            action: "deleted",
                            before: Some(loser_image),
                            after: None,
                        },
                    )
                    .await?;
                    prepo::save_partner(tx, &keep).await?;
                    log_move(
                        tx,
                        &Moved {
                            merge,
                            table: "partner",
                            row_id: keep.id.to_string(),
                            campaign: Some(campaign.id),
                            action: "coalesced",
                            before: Some(keep_before),
                            after: Some(partner_image(&keep)),
                        },
                    )
                    .await?;
                    let event = history(cx, PartnerEventKind::Merged, None, None, detail);
                    prepo::insert_event(tx, keep.id, &event).await?;
                    log_created(tx, merge, campaign.id, keep.id, &event.id).await?;
                    self.emit_partner(
                        tx,
                        &campaign,
                        &payload(&campaign, &keep, PartnerChange::Merged),
                    )
                    .await?;
                }
            }
            done += 1;
        }
        Ok(done)
    }
}

/// Logs the `merged` history row a merge wrote for a partner.
async fn log_created(
    tx: &mut Tx,
    merge: &PersonMerge,
    campaign: Uuid,
    partner: Uuid,
    event: &Uuid,
) -> Result<(), Failure> {
    log_move(
        tx,
        &Moved {
            merge,
            table: "partner_event",
            row_id: event.to_string(),
            campaign: Some(campaign),
            action: "created",
            before: None,
            after: Some(json!({"partner_id": partner, "kind": "merged"})),
        },
    )
    .await
}

/// The survivor's current canonical key: the graph follows every later merge. An unknown, hidden
/// or unregistered reference falls back to the event's key.
pub(crate) async fn canonical_person(
    deps: &crate::CampaignsDeps,
    tx: &mut Tx,
    survivor: &str,
) -> Result<String, Failure> {
    let Ok(reference) = survivor.parse::<Ref>() else {
        return Ok(survivor.to_owned());
    };
    let resolved = deps
        .graph
        .resolve_one(tx, &Principal::system(), &reference)
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "the merge survivor could not be resolved");
            Failure::Error(CampaignsError::Unavailable)
        })?;
    Ok(match (resolved.state, resolved.canonical_ref) {
        (ResolveState::Unavailable, _) | (_, None) => survivor.to_owned(),
        (_, Some(canonical)) => canonical.to_string(),
    })
}

impl EventHandler for Merge {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the merge event version is unknown",
                ));
            }
            if event.event_type != PERSON_MERGED {
                return Ok(());
            }
            let merged: EntityMergedV1 = serde_json::from_value(event.payload.clone())
                .map_err(|e| HandlerError::permanent(format!("bad merge payload: {e}")))?;
            if !is_person(&merged.from_ref) || !is_person(&merged.into_ref) {
                return Ok(());
            }
            let deps = self
                .0
                .deps()
                .ok_or_else(|| HandlerError::retryable("campaigns is not wired yet"))?;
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
            // The moves and the undo of one merge never run at the same time, and a merge the
            // Directory has undone is never applied (Campaigns was off through both).
            crate::unmerged::lock_merge(&mut tx, merged.merge_record_id)
                .await
                .map_err(retryable)?;
            if crate::unmerged::merge_is_undone(deps, merged.merge_record_id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            // A survivor that was merged on in the meantime resolves to the last of the chain.
            let winner = canonical_person(deps, &mut tx, &merged.into_ref)
                .await
                .map_err(retryable)?;
            let merge = PersonMerge {
                record: merged.merge_record_id,
                loser: merged.from_ref,
                winner,
            };
            if merge.winner == merge.loser {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            Service::new(deps.clone())
                .repoint_partners(&mut tx, cx.ctx(), &merge)
                .await
                .map_err(retryable)?;
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}
