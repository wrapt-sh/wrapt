//! The `campaigns.merged` consumer (plan decisions 7 and 8; ADR-0126 section 8, DR5b): when the
//! Directory merges one person into another (`directory.person.merged`; the merge itself runs in
//! the Directory's transaction, as the graph's did) it moves the loser's lead links, retracted
//! ones included, to the survivor. Where
//! both have an active link of the same (campaign, basis) the rows are merged: models united,
//! the earliest touch and evidence kept, and the loser's row retracted with the reason
//! `merged`; where the survivor's own retraction stands, it wins over the loser's active link.
//! It takes the same per-person advisory lock as the touch consumer, and runs while
//! `campaigns.enabled` is off.
//!
//! Every row the merge changes (the loser's links moved or retracted, the survivor's row that
//! absorbed one, the durable redirects) is logged in `campaigns.merge_move` with its before-image
//! in the same transaction, idempotent by the merge record's id ([`crate::merge_log`]). The
//! reconciler in [`crate::merge_reconcile`] applies the merges whose events retention trimmed.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures_core::future::BoxFuture;
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;
use wrapt_directory_api::EntityMergedV1;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, dedupe,
};

use crate::lead_repo::{self, LeadRow};
use crate::merge_log::{Moved, PersonMerge, lead_image, log_move};
use crate::service::Failure;
use crate::{LateCampaigns, SCHEMA};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const MERGED_CONSUMER: &str = "campaigns.merged";

/// The Directory's person merge event.
pub(crate) const PERSON_MERGED: &str = "directory.person.merged";

/// The `campaigns.merged` consumer over the late-bound module handles.
#[must_use]
pub fn merged_consumer(late: LateCampaigns) -> ConsumerSpec {
    ConsumerSpec::new(
        MERGED_CONSUMER,
        EventFilter::Types(vec![PERSON_MERGED]),
        Arc::new(Merged(late)),
    )
}

struct Merged(LateCampaigns);

fn retryable<T>(_: T) -> HandlerError {
    HandlerError::retryable("the campaign leads are unavailable")
}

pub(crate) fn person_ref(r: &str) -> bool {
    r.strip_prefix("P-")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn union(a: &[String], b: &[String]) -> Vec<String> {
    let mut all: Vec<String> = a.iter().chain(b).cloned().collect();
    let rank = |m: &str| match m {
        "sourced" => 0,
        "influenced" => 1,
        _ => 2,
    };
    all.sort_by_key(|m| rank(m));
    all.dedup();
    all
}

/// Moves `merge.loser`'s links to `merge.winner`, records the durable redirect and logs every row
/// it changed; whether anything changed.
pub(crate) async fn apply_merge(
    tx: &mut Tx,
    merge: &PersonMerge,
    now: Timestamp,
) -> Result<bool, Failure> {
    let (loser, winner) = (merge.loser.as_str(), merge.winner.as_str());
    // Both people are locked in key order, so two merges that touch the same people cannot
    // deadlock, and a touch for either waits for the move.
    let (a, b) = if loser <= winner {
        (loser, winner)
    } else {
        (winner, loser)
    };
    lead_repo::lock_person(tx, a).await?;
    lead_repo::lock_person(tx, b).await?;
    // The durable redirect first: a touch for the loser key that comes later lands on the winner.
    let mut changed = false;
    let earlier = lead_repo::redirect_of(tx, loser).await?;
    let pointing_at_loser = lead_repo::redirects_to(tx, loser).await?;
    lead_repo::record_redirect(tx, loser, winner, now).await?;
    if earlier.as_deref() != Some(winner) {
        changed = true;
        log_move(
            tx,
            &Moved {
                merge,
                table: "person_redirect",
                row_id: loser.to_owned(),
                campaign: None,
                action: "redirected",
                before: earlier.map(|w| serde_json::json!({"winner_key": w})),
                after: Some(serde_json::json!({"winner_key": winner})),
            },
        )
        .await?;
    }
    // Earlier redirects that ended on the loser now end on the winner.
    for key in pointing_at_loser.iter().filter(|k| k.as_str() != winner) {
        log_move(
            tx,
            &Moved {
                merge,
                table: "person_redirect",
                row_id: key.clone(),
                campaign: None,
                action: "redirected",
                before: Some(serde_json::json!({"winner_key": loser})),
                after: Some(serde_json::json!({"winner_key": winner})),
            },
        )
        .await?;
        changed = true;
    }
    let mut mine = lead_repo::lead_rows_of_person(tx, loser).await?;
    if mine.is_empty() {
        return Ok(changed);
    }
    let theirs = lead_repo::lead_rows_of_person(tx, winner).await?;
    let mut active: BTreeMap<(Uuid, String), LeadRow> = theirs
        .iter()
        .filter(|r| r.retracted_at.is_none())
        .map(|r| ((r.campaign_id, r.basis.clone()), r.clone()))
        .collect();
    let retracted: std::collections::BTreeSet<(Uuid, String)> = theirs
        .iter()
        .filter(|r| r.retracted_at.is_some())
        .map(|r| (r.campaign_id, r.basis.clone()))
        .collect();
    // The survivor's rows this merge changed: the image each had first and the one it ends with.
    let mut survivors: BTreeMap<Uuid, (Value, LeadRow)> = BTreeMap::new();
    // Active links first, so the survivor's state is settled before retracted history moves.
    mine.sort_by_key(|r| r.retracted_at.is_some());
    for mut row in mine {
        let key = (row.campaign_id, row.basis.clone());
        let before = lead_image(&row);
        let mut action = "moved";
        row.person_key = winner.to_owned();
        if row.retracted_at.is_some() {
            // An explicit correction of the loser (not a row retracted as merge history) also
            // suppresses the survivor's active row of the same (campaign, basis): active rows
            // take precedence, so it would otherwise be lost.
            if row.retract_reason.as_deref() != Some("merged")
                && let Some(mut s) = active.remove(&key)
            {
                let first = survivors
                    .remove(&s.id)
                    .map_or_else(|| lead_image(&s), |(first, _)| first);
                s.retracted_at = row.retracted_at;
                s.retracted_by = row.retracted_by;
                s.retract_reason = row.retract_reason.clone();
                lead_repo::save_lead(tx, &s).await?;
                survivors.insert(s.id, (first, s));
            }
            lead_repo::save_lead(tx, &row).await?;
        } else if let Some(s) = active.get_mut(&key) {
            // Same basis on both: one row survives, the loser's is kept as history.
            let first = survivors
                .remove(&s.id)
                .map_or_else(|| lead_image(s), |(first, _)| first);
            s.models = union(&s.models, &row.models);
            s.first_touch_at = [s.first_touch_at, row.first_touch_at]
                .into_iter()
                .flatten()
                .min();
            s.last_touch_at = [s.last_touch_at, row.last_touch_at]
                .into_iter()
                .flatten()
                .max();
            if s.company_key.is_none() {
                s.company_key.clone_from(&row.company_key);
            }
            if row.created_at < s.created_at {
                s.created_at = row.created_at;
                s.evidence = row.evidence.clone();
                s.created_by = row.created_by;
            }
            lead_repo::save_lead(tx, s).await?;
            survivors.insert(s.id, (first, s.clone()));
            row.retracted_at = Some(now);
            row.retract_reason = Some("merged".to_owned());
            action = "retracted";
            lead_repo::save_lead(tx, &row).await?;
        } else if retracted.contains(&key) {
            // The survivor's own retraction stands.
            row.retracted_at = Some(now);
            row.retract_reason = Some("merged".to_owned());
            action = "retracted";
            lead_repo::save_lead(tx, &row).await?;
        } else {
            lead_repo::save_lead(tx, &row).await?;
            active.insert(key, row.clone());
        }
        log_move(
            tx,
            &Moved {
                merge,
                table: "lead_link",
                row_id: row.id.to_string(),
                campaign: Some(row.campaign_id),
                action,
                before: Some(before),
                after: Some(lead_image(&row)),
            },
        )
        .await?;
    }
    for (id, (before, after)) in survivors {
        log_move(
            tx,
            &Moved {
                merge,
                table: "lead_link",
                row_id: id.to_string(),
                campaign: Some(after.campaign_id),
                action: "coalesced",
                before: Some(before),
                after: Some(lead_image(&after)),
            },
        )
        .await?;
    }
    Ok(true)
}

impl EventHandler for Merged {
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
            let deps = self
                .0
                .deps()
                .ok_or_else(|| HandlerError::retryable("campaigns is not wired yet"))?;
            if event.event_type != PERSON_MERGED {
                return Ok(());
            }
            let payload: EntityMergedV1 = serde_json::from_value(event.payload.clone())
                .map_err(|_| HandlerError::unsupported("the merge payload is malformed"))?;
            let merge = PersonMerge {
                record: payload.merge_record_id,
                loser: payload.from_ref,
                winner: payload.into_ref,
            };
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
            crate::unmerged::lock_merge(&mut tx, merge.record)
                .await
                .map_err(retryable)?;
            if crate::unmerged::merge_is_undone(deps, merge.record)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            // Only persons: other merged entities are not ours.
            if person_ref(&merge.loser) && person_ref(&merge.winner) && merge.loser != merge.winner
            {
                apply_merge(&mut tx, &merge, event.occurred_at)
                    .await
                    .map_err(retryable)?;
            }
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}
