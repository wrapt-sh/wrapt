//! The moved-row log of person merges (`campaigns.merge_move`; ADR-0126 section 8, DR5b).
//!
//! Every row a merge of two people moves, coalesces, retracts, redirects, creates or deletes in
//! Campaigns is written here in the transaction of the move: the merge record's id, the table,
//! the row's id, the before-image and the post-merge image, so an undo reverses only what the
//! merge changed. The key is `(merge_record_id, table_name, row_id)`, so a replayed event or a
//! reconciler pass logs nothing twice. The rows name the two merged people (erasure deletes by
//! them) and the campaign they belong to (a legal hold keeps them) and are kept 90 days by the
//! rule `campaigns.merge_move`.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_db::Tx;

use crate::lead_repo::LeadRow;
use crate::partner_repo::PartnerRow;
use crate::service::Failure;

/// The retention rule of the log.
pub const MERGE_MOVE_RULE: &str = "campaigns.merge_move";

/// One merge of two people, as Campaigns applies it.
#[derive(Debug, Clone)]
pub(crate) struct PersonMerge {
    /// The Directory's merge record (what the log is keyed by).
    pub(crate) record: Uuid,
    /// The merged-away person's key.
    pub(crate) loser: String,
    /// The survivor's key.
    pub(crate) winner: String,
}

/// One row of the log.
pub(crate) struct Moved<'a> {
    pub(crate) merge: &'a PersonMerge,
    pub(crate) table: &'static str,
    pub(crate) row_id: String,
    pub(crate) campaign: Option<Uuid>,
    pub(crate) action: &'static str,
    pub(crate) before: Option<Value>,
    pub(crate) after: Option<Value>,
}

/// Writes a moved row; a second write of the same row for the same merge record changes nothing.
pub(crate) async fn log_move(tx: &mut Tx, m: &Moved<'_>) -> Result<(), Failure> {
    let people = [m.merge.loser.clone(), m.merge.winner.clone()];
    sqlx::query(
        "INSERT INTO campaigns.merge_move \
           (merge_record_id, table_name, row_id, campaign_id, person_keys, action, before, after) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
         ON CONFLICT (merge_record_id, table_name, row_id) DO NOTHING",
    )
    .bind(m.merge.record)
    .bind(m.table)
    .bind(&m.row_id)
    .bind(m.campaign)
    .bind(people.as_slice())
    .bind(m.action)
    .bind(&m.before)
    .bind(&m.after)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// A lead link as the log stores it.
pub(crate) fn lead_image(l: &LeadRow) -> Value {
    json!({
        "id": l.id,
        "campaign_id": l.campaign_id,
        "person_key": l.person_key,
        "company_key": l.company_key,
        "basis": l.basis,
        "models": l.models,
        "evidence": l.evidence,
        "created_by": l.created_by,
        "created_at": l.created_at,
        "first_touch_at": l.first_touch_at,
        "last_touch_at": l.last_touch_at,
        "retracted_at": l.retracted_at,
        "retracted_by": l.retracted_by,
        "retract_reason": l.retract_reason,
    })
}

/// A partner as the log stores it.
pub(crate) fn partner_image(p: &PartnerRow) -> Value {
    json!({
        "id": p.id,
        "campaign_id": p.campaign_id,
        "person_key": p.person_key,
        "company_key": p.company_key,
        "outlet": p.outlet,
        "outlet_url": p.outlet_url,
        "stage": p.stage,
        "stage_since": p.stage_since,
        "access": p.access,
        "deliverables": p.deliverables,
        "reach": p.reach,
        "fee_minor": p.fee_minor,
        "fee_currency": p.fee_currency,
        "value_given_minor": p.value_given_minor,
        "value_given_currency": p.value_given_currency,
        "link_code": p.link_code,
        "access_proposal_key": p.access_proposal_key,
        "reminder_task_key": p.reminder_task_key,
        "reminder_notified_at": p.reminder_notified_at,
        "notes": p.notes,
        "version": p.version.get(),
        "created_at": p.created_at,
        "created_by": p.created_by,
        "updated_at": p.updated_at,
        "updated_by": p.updated_by,
    })
}
