//! Storage for the measurement tables (CM3a): lead links, self-report aliases and the unmapped
//! queue, the erasure tombstone, pause periods and the launch annotation id. Runtime queries
//! only. Nothing here reads a person: rows hold person keys (`P-n`).

use sqlx::{AssertSqlSafe, Row};
use uuid::Uuid;
use wrapt_core::Timestamp;

use crate::repo::{COLUMNS, CampaignRow, campaign_of};
use crate::service::Failure;
use wrapt_db::Tx;

/// One stored lead link, retracted ones included.
#[derive(Debug, Clone)]
pub(crate) struct LeadRow {
    pub(crate) id: Uuid,
    pub(crate) campaign_id: Uuid,
    pub(crate) person_key: String,
    pub(crate) company_key: Option<String>,
    pub(crate) basis: String,
    pub(crate) models: Vec<String>,
    pub(crate) evidence: serde_json::Value,
    pub(crate) created_by: Option<Uuid>,
    pub(crate) created_at: Timestamp,
    pub(crate) first_touch_at: Option<Timestamp>,
    pub(crate) last_touch_at: Option<Timestamp>,
    pub(crate) retracted_at: Option<Timestamp>,
    pub(crate) retracted_by: Option<Uuid>,
    pub(crate) retract_reason: Option<String>,
}

fn dyn_query(
    sql: String,
) -> sqlx::query::Query<'static, sqlx::Postgres, sqlx::postgres::PgArguments> {
    sqlx::query(AssertSqlSafe(sql))
}

const LEAD_COLUMNS: &str = "id, campaign_id, person_key, company_key, basis, models, evidence, created_by, \
    created_at, first_touch_at, last_touch_at, retracted_at, retracted_by, retract_reason";

fn lead_of(r: &sqlx::postgres::PgRow) -> Result<LeadRow, sqlx::Error> {
    Ok(LeadRow {
        id: r.try_get("id")?,
        campaign_id: r.try_get("campaign_id")?,
        person_key: r.try_get("person_key")?,
        company_key: r.try_get("company_key")?,
        basis: r.try_get("basis")?,
        models: r.try_get("models")?,
        evidence: r.try_get("evidence")?,
        created_by: r.try_get("created_by")?,
        created_at: r.try_get("created_at")?,
        first_touch_at: r.try_get("first_touch_at")?,
        last_touch_at: r.try_get("last_touch_at")?,
        retracted_at: r.try_get("retracted_at")?,
        retracted_by: r.try_get("retracted_by")?,
        retract_reason: r.try_get("retract_reason")?,
    })
}

fn leads_of(rows: &[sqlx::postgres::PgRow]) -> Result<Vec<LeadRow>, Failure> {
    rows.iter()
        .map(lead_of)
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Failure::from)
}

/// Every lead link of a campaign.
pub(crate) async fn lead_rows(tx: &mut Tx, campaign: Uuid) -> Result<Vec<LeadRow>, Failure> {
    let rows = dyn_query(format!(
        "SELECT {LEAD_COLUMNS} FROM campaigns.lead_link WHERE campaign_id = $1 \
         ORDER BY created_at, id"
    ))
    .bind(campaign)
    .fetch_all(&mut **tx)
    .await?;
    leads_of(&rows)
}

/// The lead links of one person in one campaign.
pub(crate) async fn lead_rows_of(
    tx: &mut Tx,
    campaign: Uuid,
    person: &str,
) -> Result<Vec<LeadRow>, Failure> {
    let rows = dyn_query(format!(
        "SELECT {LEAD_COLUMNS} FROM campaigns.lead_link WHERE campaign_id = $1 AND person_key = $2 \
         ORDER BY created_at, id"
    ))
    .bind(campaign)
    .bind(person)
    .fetch_all(&mut **tx)
    .await?;
    leads_of(&rows)
}

/// Every lead link of one person, in every campaign.
pub(crate) async fn lead_rows_of_person(
    tx: &mut Tx,
    person: &str,
) -> Result<Vec<LeadRow>, Failure> {
    let rows = dyn_query(format!(
        "SELECT {LEAD_COLUMNS} FROM campaigns.lead_link WHERE person_key = $1 \
         ORDER BY created_at, id"
    ))
    .bind(person)
    .fetch_all(&mut **tx)
    .await?;
    leads_of(&rows)
}

/// One lead link by id, locked, for the undo of a merge.
pub(crate) async fn lead_row_locked(tx: &mut Tx, id: Uuid) -> Result<Option<LeadRow>, Failure> {
    let row = dyn_query(format!(
        "SELECT {LEAD_COLUMNS} FROM campaigns.lead_link WHERE id = $1 FOR UPDATE"
    ))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.as_ref().map(lead_of).transpose()?)
}

/// Whether another active link of the same (campaign, person, basis) exists.
pub(crate) async fn active_lead_exists(tx: &mut Tx, l: &LeadRow) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM campaigns.lead_link WHERE campaign_id = $1 \
           AND person_key = $2 AND basis = $3 AND retracted_at IS NULL AND id <> $4)",
    )
    .bind(l.campaign_id)
    .bind(&l.person_key)
    .bind(&l.basis)
    .bind(l.id)
    .fetch_one(&mut **tx)
    .await?)
}

pub(crate) async fn insert_lead(tx: &mut Tx, l: &LeadRow) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO campaigns.lead_link (id, campaign_id, person_key, company_key, basis, models, \
         evidence, created_by, created_at, first_touch_at, last_touch_at, retracted_at, retracted_by, \
         retract_reason) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)",
    )
    .bind(l.id)
    .bind(l.campaign_id)
    .bind(&l.person_key)
    .bind(&l.company_key)
    .bind(&l.basis)
    .bind(&l.models)
    .bind(&l.evidence)
    .bind(l.created_by)
    .bind(l.created_at)
    .bind(l.first_touch_at)
    .bind(l.last_touch_at)
    .bind(l.retracted_at)
    .bind(l.retracted_by)
    .bind(&l.retract_reason)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Writes every mutable field of a stored link.
pub(crate) async fn save_lead(tx: &mut Tx, l: &LeadRow) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.lead_link SET person_key = $2, company_key = $3, models = $4, evidence = $5, \
         created_at = $6, first_touch_at = $7, last_touch_at = $8, retracted_at = $9, retracted_by = $10, \
         retract_reason = $11 WHERE id = $1",
    )
    .bind(l.id)
    .bind(&l.person_key)
    .bind(&l.company_key)
    .bind(&l.models)
    .bind(&l.evidence)
    .bind(l.created_at)
    .bind(l.first_touch_at)
    .bind(l.last_touch_at)
    .bind(l.retracted_at)
    .bind(l.retracted_by)
    .bind(&l.retract_reason)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Serialises writers of one person's links (the touch and merge consumers and the manual
/// writes) for the rest of the transaction.
pub(crate) async fn lock_person(tx: &mut Tx, key: &str) -> Result<(), Failure> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('campaigns.person:' || $1, 0))")
        .bind(key)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

// The registry's advisory lock `projects.currency:<project>` orders a project's currency change
// against monetary writes (it replaced the `campaigns.money` pair).

/// Taken by every write that stores a budget, a spend amount, a partner fee or value given,
/// before it reads the project's currency: any number of writes run together, and a currency
/// change waits for them (and they wait for it, then see the new currency).
pub(crate) async fn lock_money_shared(tx: &mut Tx, project: Option<Uuid>) -> Result<(), Failure> {
    let name = wrapt_projects_api::currency_lock_name(
        project.unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID),
    );
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1, 0))")
        .bind(name)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Follows the durable merge redirects from `key` to the person it ended as (bounded, so a
/// corrupt cycle cannot loop).
pub(crate) async fn follow_redirects(tx: &mut Tx, key: &str) -> Result<String, Failure> {
    let mut at = key.to_owned();
    for _ in 0..16 {
        let next: Option<String> = sqlx::query_scalar(
            "SELECT winner_key FROM campaigns.person_redirect WHERE loser_key = $1",
        )
        .bind(&at)
        .fetch_optional(&mut **tx)
        .await?;
        match next {
            Some(n) if n != key => at = n,
            _ => break,
        }
    }
    Ok(at)
}

/// The person `loser` was redirected to, when it was.
pub(crate) async fn redirect_of(tx: &mut Tx, loser: &str) -> Result<Option<String>, Failure> {
    Ok(
        sqlx::query_scalar("SELECT winner_key FROM campaigns.person_redirect WHERE loser_key = $1")
            .bind(loser)
            .fetch_optional(&mut **tx)
            .await?,
    )
}

/// The people whose redirect ends on `winner`.
pub(crate) async fn redirects_to(tx: &mut Tx, winner: &str) -> Result<Vec<String>, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT loser_key FROM campaigns.person_redirect WHERE winner_key = $1 ORDER BY loser_key",
    )
    .bind(winner)
    .fetch_all(&mut **tx)
    .await?)
}

/// Records `loser -> winner` and points every earlier redirect that ended on the loser at the
/// winner.
pub(crate) async fn record_redirect(
    tx: &mut Tx,
    loser: &str,
    winner: &str,
    now: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO campaigns.person_redirect (loser_key, winner_key, merged_at) VALUES ($1, $2, $3) \
         ON CONFLICT (loser_key) DO UPDATE SET winner_key = EXCLUDED.winner_key, merged_at = EXCLUDED.merged_at",
    )
    .bind(loser)
    .bind(winner)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    sqlx::query("UPDATE campaigns.person_redirect SET winner_key = $2 WHERE winner_key = $1 AND loser_key <> $2")
        .bind(loser)
        .bind(winner)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The non-draft campaigns whose slug is `slug`, compared without case.
///
/// A slug is project-local (ADR-0112): when the touch event names its project (the person's), only
/// that project's campaigns match. An event without one (written before projects) matches all.
pub(crate) async fn campaigns_by_slug(
    tx: &mut Tx,
    slug: &str,
    project: Option<Uuid>,
) -> Result<Vec<CampaignRow>, Failure> {
    let mut q = sqlx::QueryBuilder::new(format!(
        "SELECT {COLUMNS} FROM campaigns.campaign c WHERE c.deleted_at IS NULL \
         AND c.status <> 'draft' AND lower(c.slug) = lower("
    ));
    q.push_bind(slug.to_owned()).push(")");
    if let Some(project) = project {
        q.push(" AND ");
        crate::repo::push_in_project(&mut q, "c.project_id", project);
    }
    q.push(" ORDER BY c.number");
    let rows = q.build().fetch_all(&mut **tx).await?;
    rows.iter()
        .map(campaign_of)
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Failure::from)
}

/// `(answer, campaign)` of every alias of a non-draft campaign.
pub(crate) async fn aliases_all(tx: &mut Tx) -> Result<Vec<(String, Uuid)>, Failure> {
    Ok(sqlx::query_as(
        "SELECT a.answer, a.campaign_id FROM campaigns.self_report_alias a \
         JOIN campaigns.campaign c ON c.id = a.campaign_id \
         WHERE c.deleted_at IS NULL AND c.status <> 'draft'",
    )
    .fetch_all(&mut **tx)
    .await?)
}

/// `(code, campaign)` of every tracked link of a non-draft campaign.
pub(crate) async fn codes_all(tx: &mut Tx) -> Result<Vec<(String, Uuid)>, Failure> {
    Ok(sqlx::query_as(
        "SELECT l.code, l.campaign_id FROM campaigns.tracked_link l \
         JOIN campaigns.campaign c ON c.id = l.campaign_id \
         WHERE c.deleted_at IS NULL AND c.status <> 'draft'",
    )
    .fetch_all(&mut **tx)
    .await?)
}

/// A campaign by id, without a visibility predicate (consumers run as the platform).
pub(crate) async fn campaign_by_id(tx: &mut Tx, id: Uuid) -> Result<Option<CampaignRow>, Failure> {
    let row = dyn_query(format!(
        "SELECT {COLUMNS} FROM campaigns.campaign c WHERE c.id = $1 AND c.deleted_at IS NULL"
    ))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.as_ref().map(campaign_of).transpose()?)
}

/// A stored alias.
#[derive(Debug, Clone)]
pub(crate) struct AliasRow {
    pub(crate) answer: String,
    pub(crate) created_by: Uuid,
    pub(crate) created_at: Timestamp,
}

pub(crate) async fn aliases(tx: &mut Tx, campaign: Uuid) -> Result<Vec<AliasRow>, Failure> {
    let rows = sqlx::query(
        "SELECT answer, created_by, created_at FROM campaigns.self_report_alias \
         WHERE campaign_id = $1 ORDER BY answer",
    )
    .bind(campaign)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(AliasRow {
                answer: r.try_get("answer")?,
                created_by: r.try_get("created_by")?,
                created_at: r.try_get("created_at")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Failure::from)
}

/// The live campaigns that already hold `answer` as an alias.
pub(crate) async fn alias_campaigns(tx: &mut Tx, answer: &str) -> Result<Vec<Uuid>, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT a.campaign_id FROM campaigns.self_report_alias a \
         JOIN campaigns.campaign c ON c.id = a.campaign_id \
         WHERE a.answer = $1 AND c.deleted_at IS NULL",
    )
    .bind(answer)
    .fetch_all(&mut **tx)
    .await?)
}

/// Serialises writers of one normalised answer for the rest of the transaction, so two mappings
/// to different campaigns cannot both pass the holder check.
pub(crate) async fn lock_answer(tx: &mut Tx, answer: &str) -> Result<(), Failure> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('campaigns.alias:' || $1, 0))")
        .bind(answer)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Adds an alias; false when it exists.
pub(crate) async fn insert_alias(
    tx: &mut Tx,
    campaign: Uuid,
    answer: &str,
    by: Uuid,
    at: Timestamp,
) -> Result<bool, Failure> {
    let done = sqlx::query(
        "INSERT INTO campaigns.self_report_alias (answer, campaign_id, created_by, created_at) \
         VALUES ($1,$2,$3,$4) ON CONFLICT DO NOTHING",
    )
    .bind(answer)
    .bind(campaign)
    .bind(by)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

pub(crate) async fn delete_alias(
    tx: &mut Tx,
    campaign: Uuid,
    answer: &str,
) -> Result<bool, Failure> {
    let done = sqlx::query(
        "DELETE FROM campaigns.self_report_alias WHERE campaign_id = $1 AND answer = $2",
    )
    .bind(campaign)
    .bind(answer)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Queues an answer that matched nothing (or counts it again). Returns whether it is a new open
/// answer, which is what raises an Inbox item. A dismissed answer stays dismissed.
pub(crate) async fn bump_unmapped(
    tx: &mut Tx,
    answer: &str,
    at: Timestamp,
) -> Result<bool, Failure> {
    let row: (bool,) = sqlx::query_as(
        "INSERT INTO campaigns.self_report_unmapped (answer, count, first_seen_at, last_seen_at) \
         VALUES ($1, 1, $2, $2) \
         ON CONFLICT (answer) DO UPDATE SET count = self_report_unmapped.count + 1, \
            last_seen_at = GREATEST(self_report_unmapped.last_seen_at, EXCLUDED.last_seen_at) \
         RETURNING (xmax = 0)",
    )
    .bind(answer)
    .bind(at)
    .fetch_one(&mut **tx)
    .await?;
    Ok(row.0)
}

/// An open queued answer.
#[derive(Debug, Clone)]
pub(crate) struct UnmappedRow {
    pub(crate) answer: String,
    pub(crate) count: i64,
    pub(crate) first_seen_at: Timestamp,
    pub(crate) last_seen_at: Timestamp,
}

pub(crate) async fn unmapped_open(tx: &mut Tx) -> Result<Vec<UnmappedRow>, Failure> {
    let rows = sqlx::query(
        "SELECT answer, count, first_seen_at, last_seen_at FROM campaigns.self_report_unmapped \
         WHERE status = 'open' ORDER BY last_seen_at DESC, answer",
    )
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(UnmappedRow {
                answer: r.try_get("answer")?,
                count: r.try_get("count")?,
                first_seen_at: r.try_get("first_seen_at")?,
                last_seen_at: r.try_get("last_seen_at")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Failure::from)
}

pub(crate) async fn dismiss_unmapped(tx: &mut Tx, answer: &str) -> Result<(), Failure> {
    sqlx::query("UPDATE campaigns.self_report_unmapped SET status = 'dismissed' WHERE answer = $1")
        .bind(answer)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(crate) async fn delete_unmapped(tx: &mut Tx, answer: &str) -> Result<(), Failure> {
    sqlx::query("DELETE FROM campaigns.self_report_unmapped WHERE answer = $1")
        .bind(answer)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Whether any of the keys is on the local erasure tombstone list.
pub(crate) async fn locally_erased(tx: &mut Tx, keys: &[String]) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM campaigns.erased_person WHERE person_key = ANY($1))",
    )
    .bind(keys)
    .fetch_one(&mut **tx)
    .await?)
}

/// Opens a pause; a second open pause is ignored.
pub(crate) async fn open_pause(tx: &mut Tx, campaign: Uuid, at: Timestamp) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO campaigns.pause_period (campaign_id, paused_at) VALUES ($1, $2) \
         ON CONFLICT DO NOTHING",
    )
    .bind(campaign)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Closes the open pause, if there is one.
pub(crate) async fn close_pause(tx: &mut Tx, campaign: Uuid, at: Timestamp) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.pause_period SET resumed_at = GREATEST($2, paused_at) \
         WHERE campaign_id = $1 AND resumed_at IS NULL",
    )
    .bind(campaign)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The pauses of a campaign, oldest first.
pub(crate) async fn pauses(
    tx: &mut Tx,
    campaign: Uuid,
) -> Result<Vec<(Timestamp, Option<Timestamp>)>, Failure> {
    Ok(sqlx::query_as(
        "SELECT paused_at, resumed_at FROM campaigns.pause_period WHERE campaign_id = $1 \
         ORDER BY paused_at",
    )
    .bind(campaign)
    .fetch_all(&mut **tx)
    .await?)
}

/// The launch annotation of a campaign, once stored.
pub(crate) async fn annotation_id(tx: &mut Tx, campaign: Uuid) -> Result<Option<Uuid>, Failure> {
    Ok(
        sqlx::query_scalar("SELECT annotation_id FROM campaigns.campaign WHERE id = $1")
            .bind(campaign)
            .fetch_optional(&mut **tx)
            .await?
            .flatten(),
    )
}

/// The annotation id is stored once; a second writer finds it already set.
pub(crate) async fn set_annotation_id(
    tx: &mut Tx,
    campaign: Uuid,
    annotation: Uuid,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.campaign SET annotation_id = $2 WHERE id = $1 AND annotation_id IS NULL",
    )
    .bind(campaign)
    .bind(annotation)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// What the daily jobs remember about a campaign: the last pacing label (an alert fires on the
/// transition into `behind`), the guardrail metrics found breached (`breached`) and the readout
/// windows already announced (`readouts`).
#[derive(Debug, Clone)]
pub(crate) struct PacingState {
    pub(crate) label: String,
    pub(crate) alerted_at: Option<Timestamp>,
    pub(crate) guardrail: serde_json::Value,
}

pub(crate) async fn pacing_state(
    tx: &mut Tx,
    campaign: Uuid,
) -> Result<Option<PacingState>, Failure> {
    let row = sqlx::query(
        "SELECT label, alerted_at, guardrail FROM campaigns.pacing_state WHERE campaign_id = $1",
    )
    .bind(campaign)
    .fetch_optional(&mut **tx)
    .await?;
    row.map(|r| {
        Ok(PacingState {
            label: r.try_get("label")?,
            alerted_at: r.try_get("alerted_at")?,
            guardrail: r.try_get("guardrail")?,
        })
    })
    .transpose()
    .map_err(|e: sqlx::Error| Failure::from(e))
}

pub(crate) async fn save_pacing_state(
    tx: &mut Tx,
    campaign: Uuid,
    s: &PacingState,
) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO campaigns.pacing_state (campaign_id, label, alerted_at, guardrail) \
         VALUES ($1, $2, $3, $4) \
         ON CONFLICT (campaign_id) DO UPDATE SET label = EXCLUDED.label, \
            alerted_at = EXCLUDED.alerted_at, guardrail = EXCLUDED.guardrail",
    )
    .bind(campaign)
    .bind(&s.label)
    .bind(s.alerted_at)
    .bind(&s.guardrail)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
