//! The restore of a merge's moved rows (ADR-0126 section 8, OD4 a, DR5c part 2).
//!
//! For every `campaigns.merge_move` row of the merge record that no undo has looked at, the row
//! goes back to its state before the merge, only while it still equals the state the merge left
//! (the `after` image; for a partner also its `version`); what is not restored is recorded, never
//! a value:
//!
//! * `restored`: the row is back to what it was before the merge;
//! * `kept_changed`: the row holds another state now (an edit, a later merge, another owner);
//! * `kept_deleted`: the row is gone (or its campaign is);
//! * `kept_conflict`: restoring it would collide with a row that exists now.
//!
//! What each action undoes:
//! * `lead_link` `moved`, `retracted` and `coalesced`: the whole link goes back to its logged
//!   image (the loser's link to the loser and un-retracted, the survivor's to what it was before
//!   the models were united);
//! * `person_redirect`: a redirect the merge created is removed, one it re-pointed is pointed back;
//! * `partner` `coalesced`: the survivor's partner goes back to its logged image (version bumped);
//!   `deleted`: the loser's partner is inserted again from its whole logged image; `moved`: the
//!   partner goes back to the loser;
//! * `partner_event`, `partner_feedback` and `tracked_link` `moved`: the child goes back to the
//!   partner it came from, while that partner exists;
//! * `partner_event` `created`: the history is an audit trail, so the `merged` entry the merge
//!   wrote stays and a `Merge undone` entry (kind `updated`) is added to the same partner, when the
//!   undo restored that partner.
//!
//! Rows are taken in dependency order (the survivor's partner before the loser's, the partners
//! before their children, the children before the history entries), then latest first (`at`
//! descending), so chained merges unwind in order. A row marked `undone_at` is never looked at
//! again. Both people's links are locked in key order, as the merge locks them, and the campaign
//! before its partners, as every partner write does.

use std::cmp::Reverse;
use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_campaigns_api::{CampaignsError, PartnerChange, PartnerEventKind};
use wrapt_core::principal::Principal;
use wrapt_core::{Ctx, Date, Timestamp, Version};
use wrapt_db::Tx;

use crate::CampaignsDeps;
use crate::lead_repo::{self, LeadRow};
use crate::merge_log::{lead_image, partner_image};
use crate::partner_repo::{self as prepo, PartnerRow};
use crate::repo::{self, CampaignRow};
use crate::service::partners::{history, payload, touched};
use crate::service::{Failure, Service};
use crate::unmerged::lock_merge;

/// One log row.
struct Logged {
    table: String,
    row_id: String,
    campaign: Option<Uuid>,
    action: String,
    before: Option<Value>,
    after: Option<Value>,
    at: Timestamp,
}

impl Logged {
    /// The order the rows of one merge are undone in.
    fn rank(&self) -> u8 {
        match (self.table.as_str(), self.action.as_str()) {
            ("partner", "coalesced") => 0,
            ("partner", _) => 1,
            ("partner_event" | "partner_feedback" | "tracked_link", "moved") => 2,
            ("partner_event", _) => 3,
            ("lead_link", "coalesced") => 4,
            ("lead_link", _) => 5,
            ("person_redirect", _) => 6,
            _ => 7,
        }
    }
}

async fn mark(tx: &mut Tx, record: Uuid, l: &Logged, outcome: &str) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.merge_move SET undone_at = now(), undo_outcome = $4 \
         WHERE merge_record_id = $1 AND table_name = $2 AND row_id = $3 AND undone_at IS NULL",
    )
    .bind(record)
    .bind(&l.table)
    .bind(&l.row_id)
    .bind(outcome)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Whether the live image equals the logged one. Timestamps are compared to the microsecond (what
/// the database keeps), everything else exactly.
fn same(live: &Value, logged: &Value) -> bool {
    match (live, logged) {
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| same(v, w)))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same(x, y))
        }
        (Value::String(a), Value::String(b)) => {
            a == b
                || a.parse::<Timestamp>()
                    .ok()
                    .zip(b.parse::<Timestamp>().ok())
                    .is_some_and(|(x, y)| {
                        x.as_jiff().as_microsecond() == y.as_jiff().as_microsecond()
                    })
        }
        _ => live == logged,
    }
}

fn text_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)?.as_str()
}

#[derive(Deserialize)]
struct LeadImage {
    id: Uuid,
    campaign_id: Uuid,
    person_key: String,
    company_key: Option<String>,
    basis: String,
    models: Vec<String>,
    evidence: Value,
    created_by: Option<Uuid>,
    created_at: Timestamp,
    first_touch_at: Option<Timestamp>,
    last_touch_at: Option<Timestamp>,
    retracted_at: Option<Timestamp>,
    retracted_by: Option<Uuid>,
    retract_reason: Option<String>,
}

impl From<LeadImage> for LeadRow {
    fn from(i: LeadImage) -> Self {
        Self {
            id: i.id,
            campaign_id: i.campaign_id,
            person_key: i.person_key,
            company_key: i.company_key,
            basis: i.basis,
            models: i.models,
            evidence: i.evidence,
            created_by: i.created_by,
            created_at: i.created_at,
            first_touch_at: i.first_touch_at,
            last_touch_at: i.last_touch_at,
            retracted_at: i.retracted_at,
            retracted_by: i.retracted_by,
            retract_reason: i.retract_reason,
        }
    }
}

#[derive(Deserialize)]
struct PartnerImage {
    id: Uuid,
    campaign_id: Uuid,
    person_key: Option<String>,
    company_key: Option<String>,
    outlet: String,
    outlet_url: Option<String>,
    stage: String,
    stage_since: Date,
    access: Option<Value>,
    deliverables: Value,
    reach: Option<Value>,
    fee_minor: Option<i64>,
    fee_currency: Option<String>,
    value_given_minor: Option<i64>,
    value_given_currency: Option<String>,
    link_code: Option<String>,
    access_proposal_key: Option<String>,
    reminder_task_key: Option<String>,
    reminder_notified_at: Option<Timestamp>,
    notes: String,
    version: Version,
    created_at: Timestamp,
    created_by: Uuid,
    updated_at: Timestamp,
    updated_by: Uuid,
}

impl From<PartnerImage> for PartnerRow {
    fn from(i: PartnerImage) -> Self {
        Self {
            id: i.id,
            campaign_id: i.campaign_id,
            person_key: i.person_key,
            company_key: i.company_key,
            outlet: i.outlet,
            outlet_url: i.outlet_url,
            stage: i.stage,
            stage_since: i.stage_since,
            access: i.access,
            deliverables: i.deliverables,
            reach: i.reach,
            fee_minor: i.fee_minor,
            fee_currency: i.fee_currency,
            value_given_minor: i.value_given_minor,
            value_given_currency: i.value_given_currency,
            link_code: i.link_code,
            access_proposal_key: i.access_proposal_key,
            reminder_task_key: i.reminder_task_key,
            reminder_notified_at: i.reminder_notified_at,
            notes: i.notes,
            version: i.version,
            created_at: i.created_at,
            created_by: i.created_by,
            updated_at: i.updated_at,
            updated_by: i.updated_by,
        }
    }
}

/// What the restore of one merge needs besides the transaction.
struct Undo<'a> {
    service: Service,
    cx: &'a Ctx,
    /// The partners this undo put back: the ones a `Merge undone` entry is added to.
    restored: BTreeSet<Uuid>,
}

/// Puts back what the merge moved; whether any row of the log was looked at.
pub(crate) async fn apply(
    deps: &CampaignsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    record: Uuid,
) -> Result<bool, Failure> {
    // A merge's moves and its undo never run at the same time.
    lock_merge(tx, record).await?;
    let rows = sqlx::query(
        "SELECT table_name, row_id, campaign_id, person_keys, action, before, after, at \
         FROM campaigns.merge_move WHERE merge_record_id = $1 AND undone_at IS NULL \
         FOR UPDATE",
    )
    .bind(record)
    .fetch_all(&mut **tx)
    .await?;
    if rows.is_empty() {
        return Ok(false);
    }
    let mut keys = BTreeSet::new();
    let mut log = Vec::with_capacity(rows.len());
    for row in &rows {
        keys.extend(row.try_get::<Vec<String>, _>("person_keys")?);
        log.push(Logged {
            table: row.try_get("table_name")?,
            row_id: row.try_get("row_id")?,
            campaign: row.try_get("campaign_id")?,
            action: row.try_get("action")?,
            before: row.try_get("before")?,
            after: row.try_get("after")?,
            at: row.try_get("at")?,
        });
    }
    log.sort_by(|a, b| {
        (a.rank(), Reverse(a.at), &a.table, &a.row_id).cmp(&(
            b.rank(),
            Reverse(b.at),
            &b.table,
            &b.row_id,
        ))
    });
    // Both people are locked in key order, as the merge locks them.
    for key in &keys {
        lead_repo::lock_person(tx, key).await?;
    }
    let mut undo = Undo {
        service: Service::new(deps.clone()),
        cx,
        restored: BTreeSet::new(),
    };
    for l in &log {
        let outcome = match (l.table.as_str(), l.action.as_str()) {
            ("lead_link", _) => restore_lead(tx, l).await?,
            ("person_redirect", _) => restore_redirect(tx, l).await?,
            ("partner", "coalesced") => Box::pin(undo.restore_survivor(tx, l)).await?,
            ("partner", "deleted") => Box::pin(undo.reinsert_partner(tx, l)).await?,
            ("partner", "moved") => Box::pin(undo.restore_moved(tx, l)).await?,
            ("partner_event" | "partner_feedback" | "tracked_link", "moved") => {
                restore_child(tx, l).await?
            }
            ("partner_event", "created") => Box::pin(undo.compensate(tx, l)).await?,
            _ => "kept_changed",
        };
        mark(tx, record, l, outcome).await?;
    }
    Ok(true)
}

// ----------------------------------------------------------------------------- lead links

/// A lead link goes back to its logged image while it still equals the one the merge left.
async fn restore_lead(tx: &mut Tx, l: &Logged) -> Result<&'static str, Failure> {
    let (Some(before), Some(after), Ok(id)) = (&l.before, &l.after, l.row_id.parse::<Uuid>())
    else {
        return Ok("kept_conflict");
    };
    let Some(live) = lead_repo::lead_row_locked(tx, id).await? else {
        return Ok("kept_deleted");
    };
    if !same(&lead_image(&live), after) {
        return Ok("kept_changed");
    }
    let Ok(back) = serde_json::from_value::<LeadImage>(before.clone()).map(LeadRow::from) else {
        return Ok("kept_conflict");
    };
    if back.retracted_at.is_none() && lead_repo::active_lead_exists(tx, &back).await? {
        return Ok("kept_conflict");
    }
    lead_repo::save_lead(tx, &back).await?;
    Ok("restored")
}

/// A redirect the merge created is removed; one it pointed at the survivor is pointed back.
async fn restore_redirect(tx: &mut Tx, l: &Logged) -> Result<&'static str, Failure> {
    let Some(after) = &l.after else {
        return Ok("kept_conflict");
    };
    let Some(live) = lead_repo::redirect_of(tx, &l.row_id).await? else {
        return Ok("kept_deleted");
    };
    if Some(live.as_str()) != text_of(after, "winner_key") {
        return Ok("kept_changed");
    }
    match l.before.as_ref().and_then(|b| text_of(b, "winner_key")) {
        None => {
            sqlx::query("DELETE FROM campaigns.person_redirect WHERE loser_key = $1")
                .bind(&l.row_id)
                .execute(&mut **tx)
                .await?;
        }
        Some(back) => {
            sqlx::query(
                "UPDATE campaigns.person_redirect SET winner_key = $2 WHERE loser_key = $1",
            )
            .bind(&l.row_id)
            .bind(back)
            .execute(&mut **tx)
            .await?;
        }
    }
    Ok("restored")
}

// -------------------------------------------------------------------------------- partners

/// The campaign of a logged row; `None` when it has none or is deleted.
async fn campaign_of(tx: &mut Tx, id: Option<Uuid>) -> Result<Option<CampaignRow>, Failure> {
    let Some(id) = id else { return Ok(None) };
    match repo::read_campaign(tx, &Principal::system(), repo::Which::Id(id), true).await {
        Ok(campaign) => Ok(Some(campaign)),
        Err(Failure::Error(CampaignsError::NotFound)) => Ok(None),
        Err(e) => Err(e),
    }
}

impl Undo<'_> {
    async fn announce(
        &self,
        tx: &mut Tx,
        campaign: &CampaignRow,
        p: &PartnerRow,
        what: PartnerChange,
    ) -> Result<(), Failure> {
        self.service
            .emit_partner(tx, campaign, &payload(campaign, p, what))
            .await
    }

    /// The survivor's partner, while it still equals the post-merge image (version included).
    async fn restore_survivor(&mut self, tx: &mut Tx, l: &Logged) -> Result<&'static str, Failure> {
        let (Some(before), Some(after), Ok(id)) = (&l.before, &l.after, l.row_id.parse::<Uuid>())
        else {
            return Ok("kept_conflict");
        };
        let Some(campaign) = campaign_of(tx, l.campaign).await? else {
            return Ok("kept_deleted");
        };
        let Some(live) = prepo::partner(tx, campaign.id, id, true).await? else {
            return Ok("kept_deleted");
        };
        if !same(&partner_image(&live), after) {
            return Ok("kept_changed");
        }
        let Ok(mut back) =
            serde_json::from_value::<PartnerImage>(before.clone()).map(PartnerRow::from)
        else {
            return Ok("kept_conflict");
        };
        back.version = live.version;
        touched(self.cx, &mut back)?;
        prepo::save_partner(tx, &back).await?;
        self.restored.insert(id);
        self.announce(tx, &campaign, &back, PartnerChange::Updated)
            .await?;
        Ok("restored")
    }

    /// The loser's partner the merge deleted, inserted again from its whole image unless its place
    /// is taken.
    async fn reinsert_partner(&mut self, tx: &mut Tx, l: &Logged) -> Result<&'static str, Failure> {
        let (Some(before), Ok(id)) = (&l.before, l.row_id.parse::<Uuid>()) else {
            return Ok("kept_conflict");
        };
        let Ok(back) = serde_json::from_value::<PartnerImage>(before.clone()).map(PartnerRow::from)
        else {
            return Ok("kept_conflict");
        };
        let Some(campaign) = campaign_of(tx, l.campaign).await? else {
            return Ok("kept_deleted");
        };
        if prepo::partner(tx, campaign.id, id, false).await?.is_some() {
            return Ok("kept_conflict");
        }
        if let Some(key) = &back.person_key
            && prepo::partner_by_person(tx, campaign.id, key)
                .await?
                .is_some()
        {
            return Ok("kept_conflict");
        }
        prepo::insert_partner(tx, &back).await?;
        self.restored.insert(id);
        self.announce(tx, &campaign, &back, PartnerChange::Created)
            .await?;
        Ok("restored")
    }

    /// A partner that moved to the survivor goes back to the loser, while it is as the merge left
    /// it and the loser has no other partner on the campaign.
    async fn restore_moved(&mut self, tx: &mut Tx, l: &Logged) -> Result<&'static str, Failure> {
        let (Some(before), Some(after), Ok(id)) = (&l.before, &l.after, l.row_id.parse::<Uuid>())
        else {
            return Ok("kept_conflict");
        };
        let Some(campaign) = campaign_of(tx, l.campaign).await? else {
            return Ok("kept_deleted");
        };
        let Some(mut p) = prepo::partner(tx, campaign.id, id, true).await? else {
            return Ok("kept_deleted");
        };
        // Older rows log the key only; newer ones the version too, so any later edit is seen.
        let at_merge = p.person_key.as_deref() == text_of(after, "person_key")
            && after
                .get("version")
                .and_then(Value::as_i64)
                .is_none_or(|v| v == p.version.get());
        if !at_merge {
            return Ok("kept_changed");
        }
        let Some(back) = text_of(before, "person_key") else {
            return Ok("kept_conflict");
        };
        if prepo::partner_by_person(tx, campaign.id, back)
            .await?
            .is_some_and(|other| other.id != id)
        {
            return Ok("kept_conflict");
        }
        p.person_key = Some(back.to_owned());
        touched(self.cx, &mut p)?;
        prepo::save_partner(tx, &p).await?;
        self.restored.insert(id);
        self.announce(tx, &campaign, &p, PartnerChange::Updated)
            .await?;
        Ok("restored")
    }

    /// The `merged` history entry stays; a `Merge undone` entry is added to its partner when the
    /// undo put that partner back.
    async fn compensate(&mut self, tx: &mut Tx, l: &Logged) -> Result<&'static str, Failure> {
        let (Some(after), Ok(entry)) = (&l.after, l.row_id.parse::<Uuid>()) else {
            return Ok("kept_conflict");
        };
        let present: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM campaigns.partner_event WHERE id = $1)",
        )
        .bind(entry)
        .fetch_one(&mut **tx)
        .await?;
        if !present {
            return Ok("kept_deleted");
        }
        let Some(partner) = text_of(after, "partner_id").and_then(|p| p.parse::<Uuid>().ok())
        else {
            return Ok("kept_conflict");
        };
        if !self.restored.contains(&partner) {
            return Ok("kept_changed");
        }
        let Some(campaign) = campaign_of(tx, l.campaign).await? else {
            return Ok("kept_deleted");
        };
        let Some(p) = prepo::partner(tx, campaign.id, partner, false).await? else {
            return Ok("kept_deleted");
        };
        let note = history(
            self.cx,
            PartnerEventKind::Updated,
            None,
            None,
            "Merge undone: the person records were unmerged",
        );
        prepo::insert_event(tx, p.id, &note).await?;
        Ok("restored")
    }
}

/// A history entry, feedback row or tracked link that moved onto the survivor's partner goes back
/// to the partner it came from, while it still belongs to the one the merge gave it and the
/// partner it came from exists.
async fn restore_child(tx: &mut Tx, l: &Logged) -> Result<&'static str, Failure> {
    let (column, select, update) = match l.table.as_str() {
        "partner_event" => (
            "partner_id",
            "SELECT partner_id::text FROM campaigns.partner_event WHERE id = $1 FOR UPDATE",
            "UPDATE campaigns.partner_event SET partner_id = $2::uuid WHERE id = $1",
        ),
        "partner_feedback" => (
            "partner_id",
            "SELECT partner_id::text FROM campaigns.partner_feedback WHERE id = $1 FOR UPDATE",
            "UPDATE campaigns.partner_feedback SET partner_id = $2::uuid WHERE id = $1",
        ),
        _ => (
            "partner_ref",
            "SELECT partner_ref FROM campaigns.tracked_link WHERE id = $1 FOR UPDATE",
            "UPDATE campaigns.tracked_link SET partner_ref = $2 WHERE id = $1",
        ),
    };
    let (Some(before), Some(after), Ok(id)) = (&l.before, &l.after, l.row_id.parse::<Uuid>())
    else {
        return Ok("kept_conflict");
    };
    let owner: Option<Option<String>> = sqlx::query_scalar(select)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(owner) = owner else {
        return Ok("kept_deleted");
    };
    if owner.as_deref() != text_of(after, column) {
        return Ok("kept_changed");
    }
    let Some(back) = text_of(before, column) else {
        return Ok("kept_conflict");
    };
    let exists: bool = match back.parse::<Uuid>() {
        Ok(partner) => {
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM campaigns.partner WHERE id = $1)")
                .bind(partner)
                .fetch_one(&mut **tx)
                .await?
        }
        Err(_) => false,
    };
    if !exists {
        return Ok("kept_conflict");
    }
    sqlx::query(update)
        .bind(id)
        .bind(back)
        .execute(&mut **tx)
        .await?;
    Ok("restored")
}
