//! Storage rows and statements of partners (`campaigns.partner*`). Runtime queries only.

use std::collections::BTreeMap;

use sqlx::{Row, postgres::PgRow};
use uuid::Uuid;
use wrapt_core::{Date, Timestamp, Version};
use wrapt_db::Tx;

use crate::service::Failure;

/// One `campaigns.partner` row.
#[derive(Debug, Clone)]
pub(crate) struct PartnerRow {
    pub(crate) id: Uuid,
    pub(crate) campaign_id: Uuid,
    pub(crate) person_key: Option<String>,
    pub(crate) company_key: Option<String>,
    pub(crate) outlet: String,
    pub(crate) outlet_url: Option<String>,
    pub(crate) stage: String,
    pub(crate) stage_since: Date,
    pub(crate) access: Option<serde_json::Value>,
    pub(crate) deliverables: serde_json::Value,
    pub(crate) reach: Option<serde_json::Value>,
    pub(crate) fee_minor: Option<i64>,
    pub(crate) fee_currency: Option<String>,
    pub(crate) value_given_minor: Option<i64>,
    pub(crate) value_given_currency: Option<String>,
    pub(crate) link_code: Option<String>,
    pub(crate) access_proposal_key: Option<String>,
    pub(crate) reminder_task_key: Option<String>,
    pub(crate) reminder_notified_at: Option<Timestamp>,
    pub(crate) notes: String,
    pub(crate) version: Version,
    pub(crate) created_at: Timestamp,
    pub(crate) created_by: Uuid,
    pub(crate) updated_at: Timestamp,
    pub(crate) updated_by: Uuid,
}

const COLUMNS: &str = "id, campaign_id, person_key, company_key, outlet, outlet_url, stage, \
    stage_since, access, deliverables, reach, fee_minor, fee_currency, value_given_minor, \
    value_given_currency, link_code, access_proposal_key, reminder_task_key, reminder_notified_at, \
    notes, version, created_at, created_by, updated_at, updated_by";

fn partner_of(r: &PgRow) -> Result<PartnerRow, sqlx::Error> {
    Ok(PartnerRow {
        id: r.try_get("id")?,
        campaign_id: r.try_get("campaign_id")?,
        person_key: r.try_get("person_key")?,
        company_key: r.try_get("company_key")?,
        outlet: r.try_get("outlet")?,
        outlet_url: r.try_get("outlet_url")?,
        stage: r.try_get("stage")?,
        stage_since: r.try_get("stage_since")?,
        access: r.try_get("access")?,
        deliverables: r.try_get("deliverables")?,
        reach: r.try_get("reach")?,
        fee_minor: r.try_get("fee_minor")?,
        fee_currency: r.try_get("fee_currency")?,
        value_given_minor: r.try_get("value_given_minor")?,
        value_given_currency: r.try_get("value_given_currency")?,
        link_code: r.try_get("link_code")?,
        access_proposal_key: r.try_get("access_proposal_key")?,
        reminder_task_key: r.try_get("reminder_task_key")?,
        reminder_notified_at: r.try_get("reminder_notified_at")?,
        notes: r.try_get("notes")?,
        version: r.try_get("version")?,
        created_at: r.try_get("created_at")?,
        created_by: r.try_get("created_by")?,
        updated_at: r.try_get("updated_at")?,
        updated_by: r.try_get("updated_by")?,
    })
}

/// A page of a campaign's partners, oldest first (ids are time-ordered).
pub(crate) async fn partners(
    tx: &mut Tx,
    campaign: Uuid,
    stage: Option<&str>,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<PartnerRow>, Failure> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM campaigns.partner WHERE campaign_id = $1 \
         AND ($2::text IS NULL OR stage = $2) AND ($3::uuid IS NULL OR id > $3) \
         ORDER BY id LIMIT $4"
    )))
    .bind(campaign)
    .bind(stage)
    .bind(after)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(partner_of).collect::<Result<_, _>>()?)
}

pub(crate) async fn partner(
    tx: &mut Tx,
    campaign: Uuid,
    id: Uuid,
    lock: bool,
) -> Result<Option<PartnerRow>, Failure> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM campaigns.partner WHERE campaign_id = $1 AND id = $2{}",
        if lock { " FOR UPDATE" } else { "" }
    )))
    .bind(campaign)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.as_ref().map(partner_of).transpose()?)
}

/// Whether the person already is a partner of the campaign.
pub(crate) async fn partner_of_person(
    tx: &mut Tx,
    campaign: Uuid,
    person_key: &str,
) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM campaigns.partner WHERE campaign_id = $1 AND person_key = $2)",
    )
    .bind(campaign)
    .bind(person_key)
    .fetch_one(&mut **tx)
    .await?)
}

pub(crate) async fn insert_partner(tx: &mut Tx, p: &PartnerRow) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO campaigns.partner (id, campaign_id, person_key, company_key, outlet, outlet_url, \
         stage, stage_since, access, deliverables, reach, fee_minor, fee_currency, value_given_minor, \
         value_given_currency, link_code, access_proposal_key, reminder_task_key, reminder_notified_at, \
         notes, version, created_at, created_by, updated_at, updated_by) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24,$25)",
    )
    .bind(p.id)
    .bind(p.campaign_id)
    .bind(&p.person_key)
    .bind(&p.company_key)
    .bind(&p.outlet)
    .bind(&p.outlet_url)
    .bind(&p.stage)
    .bind(p.stage_since)
    .bind(&p.access)
    .bind(&p.deliverables)
    .bind(&p.reach)
    .bind(p.fee_minor)
    .bind(&p.fee_currency)
    .bind(p.value_given_minor)
    .bind(&p.value_given_currency)
    .bind(&p.link_code)
    .bind(&p.access_proposal_key)
    .bind(&p.reminder_task_key)
    .bind(p.reminder_notified_at)
    .bind(&p.notes)
    .bind(p.version)
    .bind(p.created_at)
    .bind(p.created_by)
    .bind(p.updated_at)
    .bind(p.updated_by)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Writes every mutable column of a locked row.
pub(crate) async fn save_partner(tx: &mut Tx, p: &PartnerRow) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.partner SET person_key=$2, company_key=$3, outlet=$4, outlet_url=$5, \
         stage=$6, stage_since=$7, access=$8, deliverables=$9, reach=$10, fee_minor=$11, \
         fee_currency=$12, value_given_minor=$13, value_given_currency=$14, link_code=$15, \
         access_proposal_key=$16, reminder_task_key=$17, reminder_notified_at=$18, notes=$19, \
         version=$20, updated_at=$21, updated_by=$22 WHERE id = $1",
    )
    .bind(p.id)
    .bind(&p.person_key)
    .bind(&p.company_key)
    .bind(&p.outlet)
    .bind(&p.outlet_url)
    .bind(&p.stage)
    .bind(p.stage_since)
    .bind(&p.access)
    .bind(&p.deliverables)
    .bind(&p.reach)
    .bind(p.fee_minor)
    .bind(&p.fee_currency)
    .bind(p.value_given_minor)
    .bind(&p.value_given_currency)
    .bind(&p.link_code)
    .bind(&p.access_proposal_key)
    .bind(&p.reminder_task_key)
    .bind(p.reminder_notified_at)
    .bind(&p.notes)
    .bind(p.version)
    .bind(p.updated_at)
    .bind(p.updated_by)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Sets or clears the pending-proposal marker of a partner. It is a pointer, not content, so the
/// version does not move (CM5b decision D3); the audit columns do.
pub(crate) async fn set_marker(
    tx: &mut Tx,
    id: Uuid,
    proposal_key: Option<&str>,
    by: Uuid,
    at: wrapt_core::time::Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.partner SET access_proposal_key = $2, updated_at = $3, updated_by = $4 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(proposal_key)
    .bind(at)
    .bind(by)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn delete_partner(tx: &mut Tx, id: Uuid) -> Result<(), Failure> {
    sqlx::query("DELETE FROM campaigns.partner WHERE id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// One history row.
#[derive(Debug, Clone)]
pub(crate) struct EventRow {
    pub(crate) id: Uuid,
    pub(crate) at: Timestamp,
    pub(crate) actor_id: Uuid,
    pub(crate) by_agent: bool,
    pub(crate) kind: String,
    pub(crate) from_stage: Option<String>,
    pub(crate) to_stage: Option<String>,
    pub(crate) detail: String,
}

pub(crate) async fn insert_event(tx: &mut Tx, partner: Uuid, e: &EventRow) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO campaigns.partner_event (id, partner_id, at, actor_id, by_agent, kind, from_stage, to_stage, detail) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
    )
    .bind(e.id)
    .bind(partner)
    .bind(e.at)
    .bind(e.actor_id)
    .bind(e.by_agent)
    .bind(&e.kind)
    .bind(&e.from_stage)
    .bind(&e.to_stage)
    .bind(&e.detail)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The history of a partner, newest first.
pub(crate) async fn events(tx: &mut Tx, partner: Uuid) -> Result<Vec<EventRow>, Failure> {
    let rows = sqlx::query(
        "SELECT id, at, actor_id, by_agent, kind, from_stage, to_stage, detail \
         FROM campaigns.partner_event WHERE partner_id = $1 ORDER BY at DESC, id DESC",
    )
    .bind(partner)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(EventRow {
                id: r.try_get("id")?,
                at: r.try_get("at")?,
                actor_id: r.try_get("actor_id")?,
                by_agent: r.try_get("by_agent")?,
                kind: r.try_get("kind")?,
                from_stage: r.try_get("from_stage")?,
                to_stage: r.try_get("to_stage")?,
                detail: r.try_get("detail")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Failure::from)
}

/// One feedback row.
#[derive(Debug, Clone)]
pub(crate) struct FeedbackRow {
    pub(crate) id: Uuid,
    pub(crate) partner_id: Uuid,
    pub(crate) quote: String,
    pub(crate) source: String,
    pub(crate) task_key: Option<String>,
    pub(crate) product_feedback: bool,
    pub(crate) product_note_key: Option<String>,
    pub(crate) created_by: Uuid,
    pub(crate) created_at: Timestamp,
}

/// The feedback of a partner, newest first.
pub(crate) async fn feedback(tx: &mut Tx, partner: Uuid) -> Result<Vec<FeedbackRow>, Failure> {
    let rows = sqlx::query(
        "SELECT id, partner_id, quote, source, task_key, product_feedback, product_note_key, \
         created_by, created_at FROM campaigns.partner_feedback WHERE partner_id = $1 \
         ORDER BY created_at DESC, id DESC",
    )
    .bind(partner)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(FeedbackRow {
                id: r.try_get("id")?,
                partner_id: r.try_get("partner_id")?,
                quote: r.try_get("quote")?,
                source: r.try_get("source")?,
                task_key: r.try_get("task_key")?,
                product_feedback: r.try_get("product_feedback")?,
                product_note_key: r.try_get("product_note_key")?,
                created_by: r.try_get("created_by")?,
                created_at: r.try_get("created_at")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Failure::from)
}

/// Feedback counts per partner of one campaign.
pub(crate) async fn feedback_counts(
    tx: &mut Tx,
    campaign: Uuid,
) -> Result<BTreeMap<Uuid, i64>, Failure> {
    let rows = sqlx::query(
        "SELECT partner_id, count(*) AS n FROM campaigns.partner_feedback WHERE campaign_id = $1 \
         GROUP BY partner_id",
    )
    .bind(campaign)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("partner_id")?, r.try_get("n")?)))
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Failure::from)
}

/// Leads credited to each tracked-link code: distinct people in non-retracted `code`-basis links
/// whose evidence names the code (amendment A9, A10).
pub(crate) async fn leads_by_code(
    tx: &mut Tx,
    campaign: Uuid,
) -> Result<BTreeMap<String, i64>, Failure> {
    let rows = sqlx::query(
        "SELECT evidence ->> 'link_code' AS code, count(DISTINCT person_key) AS n \
         FROM campaigns.lead_link WHERE campaign_id = $1 AND basis = 'code' AND retracted_at IS NULL \
         AND evidence ->> 'link_code' IS NOT NULL GROUP BY 1",
    )
    .bind(campaign)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("code")?, r.try_get("n")?)))
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Failure::from)
}

/// The people credited to one code, at most `limit`.
pub(crate) async fn lead_persons(
    tx: &mut Tx,
    campaign: Uuid,
    code: &str,
    limit: i64,
) -> Result<Vec<String>, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT person_key FROM campaigns.lead_link WHERE campaign_id = $1 AND basis = 'code' \
         AND retracted_at IS NULL AND evidence ->> 'link_code' = $2 \
         GROUP BY person_key ORDER BY min(created_at), person_key LIMIT $3",
    )
    .bind(campaign)
    .bind(code)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await?)
}

/// The graph entity id of a CRM person key `P-n`, when the entity exists. It goes through the
/// graph's own resolver, never its tables (ADR-0002).
pub(crate) async fn person_entity(
    graph: &wrapt_graph::Graph,
    tx: &mut Tx,
    person_key: &str,
) -> Result<Option<Uuid>, Failure> {
    let Ok(reference) = person_key.parse::<wrapt_core::refs::Ref>() else {
        return Ok(None);
    };
    let resolved = graph
        .resolve_one(tx, &wrapt_core::principal::Principal::system(), &reference)
        .await?;
    Ok(match resolved.state {
        wrapt_graph::ResolveState::Active | wrapt_graph::ResolveState::Archived => resolved.id,
        _ => None,
    })
}

const FEEDBACK_COLUMNS: &str = "id, partner_id, quote, source, task_key, product_feedback, \
    product_note_key, created_by, created_at";

fn feedback_of(r: &PgRow) -> Result<FeedbackRow, sqlx::Error> {
    Ok(FeedbackRow {
        id: r.try_get("id")?,
        partner_id: r.try_get("partner_id")?,
        quote: r.try_get("quote")?,
        source: r.try_get("source")?,
        task_key: r.try_get("task_key")?,
        product_feedback: r.try_get("product_feedback")?,
        product_note_key: r.try_get("product_note_key")?,
        created_by: r.try_get("created_by")?,
        created_at: r.try_get("created_at")?,
    })
}

/// One feedback row of a partner.
pub(crate) async fn feedback_one(
    tx: &mut Tx,
    partner: Uuid,
    id: Uuid,
    lock: bool,
) -> Result<Option<FeedbackRow>, Failure> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {FEEDBACK_COLUMNS} FROM campaigns.partner_feedback WHERE partner_id = $1 AND id = $2{}",
        if lock { " FOR UPDATE" } else { "" }
    )))
    .bind(partner)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.as_ref().map(feedback_of).transpose()?)
}

pub(crate) async fn insert_feedback(
    tx: &mut Tx,
    campaign: Uuid,
    f: &FeedbackRow,
) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO campaigns.partner_feedback (id, partner_id, campaign_id, quote, source, \
         task_key, product_feedback, product_note_key, created_by, created_at) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
    )
    .bind(f.id)
    .bind(f.partner_id)
    .bind(campaign)
    .bind(&f.quote)
    .bind(&f.source)
    .bind(&f.task_key)
    .bind(f.product_feedback)
    .bind(&f.product_note_key)
    .bind(f.created_by)
    .bind(f.created_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn delete_feedback(tx: &mut Tx, id: Uuid) -> Result<(), Failure> {
    sqlx::query("DELETE FROM campaigns.partner_feedback WHERE id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Stores the task of a feedback row.
pub(crate) async fn set_feedback_task(tx: &mut Tx, id: Uuid, key: &str) -> Result<(), Failure> {
    sqlx::query("UPDATE campaigns.partner_feedback SET task_key = $2 WHERE id = $1")
        .bind(id)
        .bind(key)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Stores the product page of a feedback row.
pub(crate) async fn set_feedback_note(tx: &mut Tx, id: Uuid, key: &str) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.partner_feedback SET product_feedback = true, product_note_key = $2 \
         WHERE id = $1",
    )
    .bind(id)
    .bind(key)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// A partner whose access ends soon, as the reminder job reads it.
#[derive(Debug, Clone)]
pub(crate) struct DueReminder {
    pub(crate) partner: Uuid,
    pub(crate) campaign: Uuid,
    pub(crate) slug: String,
    pub(crate) campaign_key: String,
    pub(crate) owner: Uuid,
    pub(crate) outlet: String,
    pub(crate) person_key: Option<String>,
    pub(crate) expires_at: String,
    pub(crate) task_key: Option<String>,
}

/// Partners of open campaigns whose access ends on or before `horizon` (an ISO date) and whose
/// reminder is not complete.
pub(crate) async fn due_reminders(tx: &mut Tx, horizon: &str) -> Result<Vec<DueReminder>, Failure> {
    let rows = sqlx::query(
        "SELECT p.id, p.campaign_id, c.slug, c.number, c.owner_id, p.outlet, p.person_key, \
                p.access ->> 'expires_at' AS expires_at, p.reminder_task_key \
         FROM campaigns.partner p JOIN campaigns.campaign c ON c.id = p.campaign_id \
         WHERE c.deleted_at IS NULL AND c.archived_at IS NULL AND c.status <> 'closed' \
           AND p.access ->> 'expires_at' IS NOT NULL AND p.access ->> 'expires_at' <= $1 \
           AND p.reminder_notified_at IS NULL \
         ORDER BY p.id",
    )
    .bind(horizon)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| {
            let number: i64 = r.try_get("number")?;
            Ok(DueReminder {
                partner: r.try_get("id")?,
                campaign: r.try_get("campaign_id")?,
                slug: r.try_get("slug")?,
                campaign_key: format!("{}-{number}", wrapt_campaigns_api::PREFIX.as_str()),
                owner: r.try_get("owner_id")?,
                outlet: r.try_get("outlet")?,
                person_key: r.try_get("person_key")?,
                expires_at: r.try_get("expires_at")?,
                task_key: r.try_get("reminder_task_key")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Failure::from)
}

/// Stores the reminder task of a partner, when the access it was made for is still the stored
/// one. Returns whether the row changed.
pub(crate) async fn set_reminder_task(
    tx: &mut Tx,
    partner: Uuid,
    expires_at: &str,
    key: &str,
) -> Result<bool, Failure> {
    Ok(sqlx::query(
        "UPDATE campaigns.partner SET reminder_task_key = $3 \
         WHERE id = $1 AND access ->> 'expires_at' = $2 AND reminder_task_key IS NULL",
    )
    .bind(partner)
    .bind(expires_at)
    .bind(key)
    .execute(&mut **tx)
    .await?
    .rows_affected()
        == 1)
}

pub(crate) async fn set_reminder_notified(
    tx: &mut Tx,
    partner: Uuid,
    expires_at: &str,
    at: Timestamp,
) -> Result<bool, Failure> {
    Ok(sqlx::query(
        "UPDATE campaigns.partner SET reminder_notified_at = $3 \
         WHERE id = $1 AND access ->> 'expires_at' = $2 AND reminder_task_key IS NOT NULL \
           AND reminder_notified_at IS NULL",
    )
    .bind(partner)
    .bind(expires_at)
    .bind(at)
    .execute(&mut **tx)
    .await?
    .rows_affected()
        == 1)
}

/// The partners of a person across campaigns.
pub(crate) async fn partners_of_person(
    tx: &mut Tx,
    person_key: &str,
) -> Result<Vec<PartnerRow>, Failure> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM campaigns.partner WHERE person_key = $1 ORDER BY id"
    )))
    .bind(person_key)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(partner_of).collect::<Result<_, _>>()?)
}

/// The partner of `person_key` on a campaign, locked.
pub(crate) async fn partner_by_person(
    tx: &mut Tx,
    campaign: Uuid,
    person_key: &str,
) -> Result<Option<PartnerRow>, Failure> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM campaigns.partner WHERE campaign_id = $1 AND person_key = $2 FOR UPDATE"
    )))
    .bind(campaign)
    .bind(person_key)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.as_ref().map(partner_of).transpose()?)
}

/// Moves the history and the feedback of one partner onto another.
pub(crate) async fn move_children(tx: &mut Tx, from: Uuid, to: Uuid) -> Result<(), Failure> {
    sqlx::query("UPDATE campaigns.partner_event SET partner_id = $2 WHERE partner_id = $1")
        .bind(from)
        .bind(to)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE campaigns.partner_feedback SET partner_id = $2 WHERE partner_id = $1")
        .bind(from)
        .bind(to)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Points the tracked links of one partner at another.
pub(crate) async fn repoint_links(tx: &mut Tx, from: Uuid, to: Uuid) -> Result<(), Failure> {
    sqlx::query("UPDATE campaigns.tracked_link SET partner_ref = $2 WHERE partner_ref = $1")
        .bind(from.to_string())
        .bind(to.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The ids of a partner's history rows.
pub(crate) async fn event_ids(tx: &mut Tx, partner: Uuid) -> Result<Vec<Uuid>, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM campaigns.partner_event WHERE partner_id = $1 ORDER BY id",
    )
    .bind(partner)
    .fetch_all(&mut **tx)
    .await?)
}

/// The ids of a partner's feedback rows.
pub(crate) async fn feedback_ids(tx: &mut Tx, partner: Uuid) -> Result<Vec<Uuid>, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM campaigns.partner_feedback WHERE partner_id = $1 ORDER BY id",
    )
    .bind(partner)
    .fetch_all(&mut **tx)
    .await?)
}

/// The ids of the tracked links that point at a partner.
pub(crate) async fn link_ids(tx: &mut Tx, partner: Uuid) -> Result<Vec<Uuid>, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM campaigns.tracked_link WHERE partner_ref = $1 ORDER BY id",
    )
    .bind(partner.to_string())
    .fetch_all(&mut **tx)
    .await?)
}
