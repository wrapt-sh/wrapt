//! Storage rows and the single-statement reads that carry the visibility predicate. Runtime
//! queries only; no offline data.

use sqlx::{Postgres, QueryBuilder, Row, postgres::PgRow};
use uuid::Uuid;
use wrapt_authz::{ModuleTerm, ProjectTerm, Visible, visibility_predicate_in_project};
use wrapt_campaigns_api::{CampaignsError, MODULE, PREFIX};
use wrapt_core::{
    Date, Timestamp, Version,
    principal::{Principal, ProjectScope},
    refs::HumanKey,
};
use wrapt_db::{Tx, fragment};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::service::project::Scope;
use crate::service::{Failure, unavailable};

/// A campaign addressed by key or id.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Which {
    Number(i64),
    Id(Uuid),
}

/// Parses `MC-12` or a UUID; any other spelling is not an address.
pub(crate) fn parse_key(key: &str) -> Option<Which> {
    if key.len() == 36 {
        return Uuid::parse_str(key).ok().map(Which::Id);
    }
    let parsed: HumanKey = key.parse().ok()?;
    if parsed.prefix() != PREFIX || parsed.to_string() != key {
        return None;
    }
    i64::try_from(parsed.number()).ok().map(Which::Number)
}

fn push_which(q: &mut QueryBuilder<Postgres>, alias: &str, which: Which) {
    match which {
        Which::Number(n) => {
            q.push(format!("{alias}.number = ")).push_bind(n);
        }
        Which::Id(id) => {
            q.push(format!("{alias}.id = ")).push_bind(id);
        }
    }
}

/// Pushes the Content-level visibility predicate of `p` over the campaign row aliased `alias`,
/// with the project term (ADR-0112, PJ6 T4). Child tables read through their campaign, so every
/// read of a child joins the campaign and calls this. For a principal without project scoping
/// (isolation off) the fragment is the one Campaigns always issued.
pub(crate) fn visible(
    q: &mut QueryBuilder<Postgres>,
    p: &Principal,
    alias: &str,
) -> Result<(), CampaignsError> {
    fragment::push(
        q,
        &visibility_predicate_in_project(
            p,
            alias,
            Visible::Content,
            ModuleTerm::Fixed(MODULE),
            ProjectTerm::own("project_id", ProjectScope::PerProject),
        )
        .map_err(unavailable)?,
    );
    Ok(())
}

/// Pushes `(<column> = <project>)` for a lookup inside one project. Rows written before the
/// backfill have no project and count as the Default project until it has run (ADR-0112
/// "Migration"), so the Default project's test also accepts null.
pub(crate) fn push_in_project(q: &mut QueryBuilder<Postgres>, column: &str, project: Uuid) {
    q.push(format!("({column} = ")).push_bind(project);
    if project == DEFAULT_PROJECT_ID {
        q.push(format!(" OR {column} IS NULL"));
    }
    q.push(")");
}

/// A row's project, the Default project for a row the backfill has not reached.
pub(crate) fn project_of(row: Option<Uuid>) -> Uuid {
    row.unwrap_or(DEFAULT_PROJECT_ID)
}

/// The facts authorization needs about a row.
pub(crate) struct Guard<'a> {
    pub(crate) id: Uuid,
    /// The row's project (ADR-0112).
    pub(crate) project: Option<Uuid>,
    pub(crate) visibility: &'a str,
    pub(crate) acl_principals: &'a [Uuid],
    pub(crate) data_class: Option<&'a str>,
}

pub(crate) const COLUMNS: &str = "c.id, c.number, c.version, c.slug, c.name, c.type, c.status, c.owner_id, \
    c.visibility, c.acl_principals, c.data_class, c.start_date, c.end_date, c.budget_planned_minor, \
    c.budget_currency, c.audience, c.channels, c.description, c.links, c.template_id, c.launched_at, \
    c.stopped_at, c.stop_reason, c.stop_note, c.stop_by, c.paused_note, c.closed_at, c.completed_at, \
    c.verdict, c.not_trackable_reason, c.stop_cancel_pending, c.created_at, c.created_by, c.created_via, \
    c.updated_at, c.updated_by, c.updated_via, c.deleted_at, c.project_id";

/// One `campaigns.campaign` row.
#[derive(Debug, Clone)]
pub(crate) struct CampaignRow {
    pub(crate) id: Uuid,
    pub(crate) number: i64,
    pub(crate) version: Version,
    pub(crate) slug: String,
    pub(crate) name: String,
    pub(crate) kind: String,
    pub(crate) status: String,
    pub(crate) owner_id: Uuid,
    pub(crate) visibility: String,
    pub(crate) acl_principals: Vec<Uuid>,
    pub(crate) data_class: Option<String>,
    pub(crate) start_date: Option<Date>,
    pub(crate) end_date: Option<Date>,
    pub(crate) budget_planned_minor: Option<i64>,
    pub(crate) budget_currency: Option<String>,
    pub(crate) audience: String,
    pub(crate) channels: Vec<String>,
    pub(crate) description: Option<serde_json::Value>,
    pub(crate) links: serde_json::Value,
    pub(crate) template_id: Option<Uuid>,
    pub(crate) launched_at: Option<Timestamp>,
    pub(crate) stopped_at: Option<Timestamp>,
    pub(crate) stop_reason: Option<String>,
    pub(crate) stop_note: Option<String>,
    pub(crate) stop_by: Option<Uuid>,
    pub(crate) paused_note: Option<String>,
    pub(crate) closed_at: Option<Timestamp>,
    pub(crate) completed_at: Option<Timestamp>,
    pub(crate) verdict: Option<serde_json::Value>,
    pub(crate) not_trackable_reason: Option<String>,
    pub(crate) stop_cancel_pending: bool,
    pub(crate) created_at: Timestamp,
    pub(crate) created_by: Uuid,
    pub(crate) created_via: serde_json::Value,
    pub(crate) updated_at: Timestamp,
    pub(crate) updated_by: Uuid,
    pub(crate) updated_via: serde_json::Value,
    pub(crate) deleted_at: Option<Timestamp>,
    pub(crate) project_id: Option<Uuid>,
}

impl CampaignRow {
    pub(crate) fn key(&self) -> String {
        format!("{PREFIX}-{}", self.number)
    }

    pub(crate) fn guard(&self) -> Guard<'_> {
        Guard {
            id: self.id,
            project: Some(project_of(self.project_id)),
            visibility: &self.visibility,
            acl_principals: &self.acl_principals,
            data_class: self.data_class.as_deref(),
        }
    }
}

pub(crate) fn campaign_of(row: &PgRow) -> Result<CampaignRow, sqlx::Error> {
    Ok(CampaignRow {
        id: row.try_get("id")?,
        number: row.try_get("number")?,
        version: row.try_get("version")?,
        slug: row.try_get("slug")?,
        name: row.try_get("name")?,
        kind: row.try_get("type")?,
        status: row.try_get("status")?,
        owner_id: row.try_get("owner_id")?,
        visibility: row.try_get("visibility")?,
        acl_principals: row.try_get("acl_principals")?,
        data_class: row.try_get("data_class")?,
        start_date: row.try_get("start_date")?,
        end_date: row.try_get("end_date")?,
        budget_planned_minor: row.try_get("budget_planned_minor")?,
        budget_currency: row.try_get("budget_currency")?,
        audience: row.try_get("audience")?,
        channels: row.try_get("channels")?,
        description: row.try_get("description")?,
        links: row.try_get("links")?,
        template_id: row.try_get("template_id")?,
        launched_at: row.try_get("launched_at")?,
        stopped_at: row.try_get("stopped_at")?,
        stop_reason: row.try_get("stop_reason")?,
        stop_note: row.try_get("stop_note")?,
        stop_by: row.try_get("stop_by")?,
        paused_note: row.try_get("paused_note")?,
        closed_at: row.try_get("closed_at")?,
        completed_at: row.try_get("completed_at")?,
        verdict: row.try_get("verdict")?,
        not_trackable_reason: row.try_get("not_trackable_reason")?,
        stop_cancel_pending: row.try_get("stop_cancel_pending")?,
        created_at: row.try_get("created_at")?,
        created_by: row.try_get("created_by")?,
        created_via: row.try_get("created_via")?,
        updated_at: row.try_get("updated_at")?,
        updated_by: row.try_get("updated_by")?,
        updated_via: row.try_get("updated_via")?,
        deleted_at: row.try_get("deleted_at")?,
        project_id: row.try_get("project_id")?,
    })
}

/// Reads (and optionally locks) one live campaign with the viewer's predicate in the same
/// statement. PostgreSQL rechecks the predicate after a lock wait, so a row made unreadable
/// meanwhile is `NotFound`.
pub(crate) async fn read_campaign(
    tx: &mut Tx,
    p: &Principal,
    which: Which,
    lock: bool,
) -> Result<CampaignRow, Failure> {
    let mut q = QueryBuilder::new(format!(
        "SELECT {COLUMNS} FROM campaigns.campaign c WHERE c.deleted_at IS NULL AND "
    ));
    push_which(&mut q, "c", which);
    q.push(" AND ");
    visible(&mut q, p, "c")?;
    if lock {
        q.push(" FOR UPDATE OF c");
    }
    let row = q
        .build()
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(CampaignsError::NotFound)?;
    Ok(campaign_of(&row)?)
}

pub(crate) async fn insert_campaign(tx: &mut Tx, r: &CampaignRow) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO campaigns.campaign (id, number, slug, name, type, status, owner_id, visibility, \
         acl_principals, start_date, end_date, budget_planned_minor, budget_currency, audience, channels, \
         description, links, template_id, not_trackable_reason, created_at, created_by, created_via, \
         updated_at, updated_by, updated_via, project_id) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$20,$21,$22,$23)",
    )
    .bind(r.id)
    .bind(r.number)
    .bind(&r.slug)
    .bind(&r.name)
    .bind(&r.kind)
    .bind(&r.status)
    .bind(r.owner_id)
    .bind(&r.visibility)
    .bind(&r.acl_principals)
    .bind(r.start_date)
    .bind(r.end_date)
    .bind(r.budget_planned_minor)
    .bind(&r.budget_currency)
    .bind(&r.audience)
    .bind(&r.channels)
    .bind(&r.description)
    .bind(&r.links)
    .bind(r.template_id)
    .bind(&r.not_trackable_reason)
    .bind(r.created_at)
    .bind(r.created_by)
    .bind(&r.created_via)
    .bind(r.project_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Writes a locked row: everything an update or a lifecycle action can change.
pub(crate) async fn save_campaign(tx: &mut Tx, r: &CampaignRow) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.campaign SET version=$2, slug=$3, name=$4, type=$5, status=$6, owner_id=$7, \
         visibility=$8, acl_principals=$9, start_date=$10, end_date=$11, budget_planned_minor=$12, \
         budget_currency=$13, audience=$14, channels=$15, description=$16, links=$17, launched_at=$18, \
         stopped_at=$19, stop_reason=$20, stop_note=$21, stop_by=$22, paused_note=$23, closed_at=$24, \
         completed_at=$25, verdict=$26, not_trackable_reason=$27, stop_cancel_pending=$28, \
         updated_at=$29, updated_by=$30, updated_via=$31, deleted_at=$32 WHERE id=$1",
    )
    .bind(r.id)
    .bind(r.version)
    .bind(&r.slug)
    .bind(&r.name)
    .bind(&r.kind)
    .bind(&r.status)
    .bind(r.owner_id)
    .bind(&r.visibility)
    .bind(&r.acl_principals)
    .bind(r.start_date)
    .bind(r.end_date)
    .bind(r.budget_planned_minor)
    .bind(&r.budget_currency)
    .bind(&r.audience)
    .bind(&r.channels)
    .bind(&r.description)
    .bind(&r.links)
    .bind(r.launched_at)
    .bind(r.stopped_at)
    .bind(&r.stop_reason)
    .bind(&r.stop_note)
    .bind(r.stop_by)
    .bind(&r.paused_note)
    .bind(r.closed_at)
    .bind(r.completed_at)
    .bind(&r.verdict)
    .bind(&r.not_trackable_reason)
    .bind(r.stop_cancel_pending)
    .bind(r.updated_at)
    .bind(r.updated_by)
    .bind(&r.updated_via)
    .bind(r.deleted_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The team's user ids, in the order they joined.
pub(crate) async fn team(tx: &mut Tx, id: Uuid) -> Result<Vec<Uuid>, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT user_id FROM campaigns.campaign_member WHERE campaign_id = $1 ORDER BY created_at, user_id",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?)
}

/// The teams of many campaigns in one statement: members in `team` order, keyed by campaign.
/// A campaign with no member has no entry.
pub(crate) async fn teams(
    tx: &mut Tx,
    ids: &[Uuid],
) -> Result<std::collections::HashMap<Uuid, Vec<Uuid>>, Failure> {
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT campaign_id, user_id FROM campaigns.campaign_member WHERE campaign_id = ANY($1) \
         ORDER BY campaign_id, created_at, user_id",
    )
    .bind(ids)
    .fetch_all(&mut **tx)
    .await?;
    let mut out: std::collections::HashMap<Uuid, Vec<Uuid>> = std::collections::HashMap::new();
    for (campaign, user) in rows {
        out.entry(campaign).or_default().push(user);
    }
    Ok(out)
}

/// Replaces the team with `members`.
pub(crate) async fn replace_team(
    tx: &mut Tx,
    id: Uuid,
    members: &[Uuid],
    at: Timestamp,
    by: Uuid,
) -> Result<(), Failure> {
    sqlx::query(
        "DELETE FROM campaigns.campaign_member WHERE campaign_id = $1 AND NOT (user_id = ANY($2))",
    )
    .bind(id)
    .bind(members)
    .execute(&mut **tx)
    .await?;
    for m in members {
        sqlx::query(
            "INSERT INTO campaigns.campaign_member (campaign_id, user_id, role, created_at, created_by) \
             VALUES ($1,$2,'team',$3,$4) ON CONFLICT (campaign_id, user_id) DO NOTHING",
        )
        .bind(id)
        .bind(m)
        .bind(at)
        .bind(by)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Whether another live campaign of the project holds the slug (a slug is project-local,
/// ADR-0112). A row the backfill has not reached is the Default project's.
pub(crate) async fn slug_taken(
    tx: &mut Tx,
    project: Uuid,
    slug: &str,
    except: Option<Uuid>,
) -> Result<bool, Failure> {
    let mut q = QueryBuilder::new("SELECT EXISTS(SELECT 1 FROM campaigns.campaign WHERE slug = ");
    q.push_bind(slug.to_owned());
    q.push(" AND deleted_at IS NULL AND ");
    push_in_project(&mut q, "project_id", project);
    q.push(" AND (")
        .push_bind(except)
        .push("::uuid IS NULL OR id <> ");
    q.push_bind(except).push("))");
    Ok(q.build_query_scalar().fetch_one(&mut **tx).await?)
}

/// Whether any live campaign holds the slug, in any project: the old unique index on the slug
/// stays until PJ8, so a derived slug must avoid the other projects' too.
pub(crate) async fn slug_taken_anywhere(tx: &mut Tx, slug: &str) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM campaigns.campaign WHERE slug = $1 AND deleted_at IS NULL)",
    )
    .bind(slug)
    .fetch_one(&mut **tx)
    .await?)
}

/// A stored goal version.
#[derive(Debug, Clone)]
pub(crate) struct GoalRow {
    pub(crate) version: i32,
    pub(crate) metric_key: String,
    pub(crate) metric_version: Option<i32>,
    pub(crate) model: String,
    pub(crate) target: f64,
    pub(crate) direction: String,
    pub(crate) due_date: Date,
    pub(crate) window_days: i32,
    pub(crate) lookback_days: i32,
    pub(crate) curve: Option<serde_json::Value>,
    pub(crate) secondary: serde_json::Value,
    pub(crate) guardrails: serde_json::Value,
    pub(crate) set_by: Uuid,
    pub(crate) reason: Option<String>,
    pub(crate) set_at: Timestamp,
}

pub(crate) fn goal_of(row: &PgRow) -> Result<GoalRow, sqlx::Error> {
    Ok(GoalRow {
        version: row.try_get("version")?,
        metric_key: row.try_get("metric_key")?,
        metric_version: row.try_get("metric_version")?,
        model: row.try_get("model")?,
        target: row.try_get("target")?,
        direction: row.try_get("direction")?,
        due_date: row.try_get("due_date")?,
        window_days: row.try_get("window_days")?,
        lookback_days: row.try_get("lookback_days")?,
        curve: row.try_get("curve")?,
        secondary: row.try_get("secondary")?,
        guardrails: row.try_get("guardrails")?,
        set_by: row.try_get("set_by")?,
        reason: row.try_get("reason")?,
        set_at: row.try_get("set_at")?,
    })
}

/// The current (latest) goal version of a campaign.
pub(crate) async fn current_goal(tx: &mut Tx, id: Uuid) -> Result<Option<GoalRow>, Failure> {
    let row = sqlx::query(
        "SELECT version, metric_key, metric_version, model, target, direction, due_date, window_days, \
         lookback_days, curve, secondary, guardrails, set_by, reason, set_at FROM campaigns.goal \
         WHERE campaign_id = $1 ORDER BY version DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.as_ref().map(goal_of).transpose()?)
}

/// The current goals of many campaigns in one statement, keyed by campaign; a campaign with no
/// goal has no entry.
pub(crate) async fn current_goals(
    tx: &mut Tx,
    ids: &[Uuid],
) -> Result<std::collections::HashMap<Uuid, GoalRow>, Failure> {
    let rows = sqlx::query(
        "SELECT DISTINCT ON (campaign_id) campaign_id, version, metric_key, metric_version, model, \
         target, direction, due_date, window_days, lookback_days, curve, secondary, guardrails, \
         set_by, reason, set_at FROM campaigns.goal WHERE campaign_id = ANY($1) \
         ORDER BY campaign_id, version DESC",
    )
    .bind(ids)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("campaign_id")?, goal_of(r)?)))
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Into::into)
}

pub(crate) async fn insert_goal(tx: &mut Tx, id: Uuid, g: &GoalRow) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO campaigns.goal (campaign_id, version, metric_key, metric_version, model, target, \
         direction, due_date, window_days, lookback_days, curve, secondary, guardrails, set_by, reason, \
         set_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)",
    )
    .bind(id)
    .bind(g.version)
    .bind(&g.metric_key)
    .bind(g.metric_version)
    .bind(&g.model)
    .bind(g.target)
    .bind(&g.direction)
    .bind(g.due_date)
    .bind(g.window_days)
    .bind(g.lookback_days)
    .bind(&g.curve)
    .bind(&g.secondary)
    .bind(&g.guardrails)
    .bind(g.set_by)
    .bind(&g.reason)
    .bind(g.set_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Spend per currency, by currency; empty when no entry exists.
pub(crate) async fn spend_totals(tx: &mut Tx, id: Uuid) -> Result<Vec<(String, i64)>, Failure> {
    let rows = sqlx::query(
        "SELECT currency, sum(amount_minor)::bigint AS total FROM campaigns.spend_entry \
         WHERE campaign_id = $1 GROUP BY currency ORDER BY currency",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("currency")?, r.try_get("total")?)))
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Into::into)
}

/// The spend totals of many campaigns in one statement, per currency, keyed by campaign; a
/// campaign with no spend has no entry.
pub(crate) async fn spend_totals_many(
    tx: &mut Tx,
    ids: &[Uuid],
) -> Result<std::collections::HashMap<Uuid, Vec<(String, i64)>>, Failure> {
    let rows = sqlx::query(
        "SELECT campaign_id, currency, sum(amount_minor)::bigint AS total FROM campaigns.spend_entry \
         WHERE campaign_id = ANY($1) GROUP BY campaign_id, currency ORDER BY campaign_id, currency",
    )
    .bind(ids)
    .fetch_all(&mut **tx)
    .await?;
    let mut out: std::collections::HashMap<Uuid, Vec<(String, i64)>> =
        std::collections::HashMap::new();
    for r in &rows {
        out.entry(r.try_get("campaign_id")?)
            .or_default()
            .push((r.try_get("currency")?, r.try_get("total")?));
    }
    Ok(out)
}

/// The readable campaigns whose budget is not in `currency`, by key, one more than `limit` at
/// most.
pub(crate) async fn foreign_budgets(
    tx: &mut Tx,
    p: &Principal,
    project: Uuid,
    currency: &str,
    limit: i64,
) -> Result<Vec<CampaignRow>, Failure> {
    let mut q = QueryBuilder::new(format!(
        "SELECT {COLUMNS} FROM campaigns.campaign c WHERE c.deleted_at IS NULL \
         AND c.budget_currency IS NOT NULL AND c.budget_currency <> "
    ));
    q.push_bind(currency.to_owned());
    q.push(" AND ");
    push_in_project(&mut q, "c.project_id", project);
    q.push(" AND ");
    visible(&mut q, p, "c")?;
    q.push(" ORDER BY c.number LIMIT ");
    q.push_bind(limit);
    let rows = q.build().fetch_all(&mut **tx).await?;
    Ok(rows
        .iter()
        .map(campaign_of)
        .collect::<Result<Vec<_>, _>>()?)
}

/// A spend entry in another currency with its campaign's number.
pub(crate) struct ForeignSpend {
    pub(crate) number: i64,
    pub(crate) id: Uuid,
    pub(crate) spent_on: Date,
    pub(crate) amount_minor: i64,
    pub(crate) currency: String,
}

/// The readable campaigns' spend entries of `project` not in `currency`, oldest campaign first.
pub(crate) async fn foreign_spend(
    tx: &mut Tx,
    p: &Principal,
    project: Uuid,
    currency: &str,
    limit: i64,
) -> Result<Vec<ForeignSpend>, Failure> {
    let mut q = QueryBuilder::new(
        "SELECT c.number, s.id, s.spent_on, s.amount_minor, s.currency FROM campaigns.spend_entry s \
         JOIN campaigns.campaign c ON c.id = s.campaign_id WHERE c.deleted_at IS NULL AND s.currency <> ",
    );
    q.push_bind(currency.to_owned());
    q.push(" AND ");
    push_in_project(&mut q, "c.project_id", project);
    q.push(" AND ");
    visible(&mut q, p, "c")?;
    q.push(" ORDER BY c.number, s.spent_on, s.created_at, s.id LIMIT ");
    q.push_bind(limit);
    let rows = q.build().fetch_all(&mut **tx).await?;
    Ok(rows
        .iter()
        .map(|r| {
            Ok(ForeignSpend {
                number: r.try_get("number")?,
                id: r.try_get("id")?,
                spent_on: r.try_get("spent_on")?,
                amount_minor: r.try_get("amount_minor")?,
                currency: r.try_get("currency")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?)
}

/// Whether the campaign has a tracked link that is not archived.
pub(crate) async fn has_tracked_link(tx: &mut Tx, id: Uuid) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM campaigns.tracked_link WHERE campaign_id = $1 AND archived_at IS NULL)",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?)
}

/// Whether the campaign ever had a tracked link (archived ones lock the slug too).
pub(crate) async fn had_tracked_link(tx: &mut Tx, id: Uuid) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM campaigns.tracked_link WHERE campaign_id = $1)",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?)
}

/// A readout row, for the window states.
#[derive(Debug, Clone)]
pub(crate) struct ReadoutRow {
    pub(crate) id: Uuid,
    pub(crate) window_key: String,
    pub(crate) kind: String,
    pub(crate) taken_at: Timestamp,
    pub(crate) text: Option<serde_json::Value>,
    pub(crate) author_id: Uuid,
    pub(crate) base_date: Date,
    pub(crate) numbers: Option<serde_json::Value>,
    pub(crate) data_through: Option<Timestamp>,
    pub(crate) draft_verdict: Option<serde_json::Value>,
}

const READOUT_COLUMNS: &str = "id, window_key, kind, taken_at, text, author_id, base_date, numbers, \
    data_through, draft_verdict";

fn readout_of(r: &PgRow) -> Result<ReadoutRow, sqlx::Error> {
    Ok(ReadoutRow {
        id: r.try_get("id")?,
        window_key: r.try_get("window_key")?,
        kind: r.try_get("kind")?,
        taken_at: r.try_get("taken_at")?,
        text: r.try_get("text")?,
        author_id: r.try_get("author_id")?,
        base_date: r.try_get("base_date")?,
        numbers: r.try_get("numbers")?,
        data_through: r.try_get("data_through")?,
        draft_verdict: r.try_get("draft_verdict")?,
    })
}

pub(crate) async fn readouts(tx: &mut Tx, id: Uuid) -> Result<Vec<ReadoutRow>, Failure> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {READOUT_COLUMNS} FROM campaigns.readout WHERE campaign_id = $1 ORDER BY taken_at, id"
    )))
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(readout_of)
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Into::into)
}

/// One draft readout of a campaign.
pub(crate) async fn draft_readout(
    tx: &mut Tx,
    campaign: Uuid,
    id: Uuid,
) -> Result<Option<ReadoutRow>, Failure> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {READOUT_COLUMNS} FROM campaigns.readout \
         WHERE campaign_id = $1 AND id = $2 AND kind = 'agent_draft'"
    )))
    .bind(campaign)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.as_ref().map(readout_of).transpose()?)
}

/// A readout to record: a human one takes its window, a draft never does.
pub(crate) struct NewReadout<'a> {
    pub(crate) campaign: Uuid,
    pub(crate) window_key: &'a str,
    pub(crate) kind: &'a str,
    pub(crate) text: Option<&'a serde_json::Value>,
    pub(crate) numbers: Option<&'a serde_json::Value>,
    pub(crate) data_through: Option<Timestamp>,
    pub(crate) draft_verdict: Option<&'a serde_json::Value>,
    pub(crate) author: Uuid,
    pub(crate) at: Timestamp,
    pub(crate) base_date: Date,
}

/// Records a readout. A concurrent take of the same window loses to the unique index and
/// reports `None`.
pub(crate) async fn insert_readout(
    tx: &mut Tx,
    r: &NewReadout<'_>,
) -> Result<Option<Uuid>, Failure> {
    let id = Uuid::now_v7();
    let done = sqlx::query(
        "INSERT INTO campaigns.readout (id, campaign_id, window_key, kind, taken_at, text, author_id, \
         created_at, base_date, numbers, data_through, draft_verdict) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$5,$8,$9,$10,$11) ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(r.campaign)
    .bind(r.window_key)
    .bind(r.kind)
    .bind(r.at)
    .bind(r.text)
    .bind(r.author)
    .bind(r.base_date)
    .bind(r.numbers)
    .bind(r.data_through)
    .bind(r.draft_verdict)
    .execute(&mut **tx)
    .await?;
    Ok((done.rows_affected() == 1).then_some(id))
}

pub(crate) async fn insert_waiver(
    tx: &mut Tx,
    campaign: Uuid,
    window_key: &str,
    reason: &str,
    author: Uuid,
    at: Timestamp,
    base_date: Date,
) -> Result<Uuid, Failure> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO campaigns.readout (id, campaign_id, window_key, kind, taken_at, text, author_id, created_at, base_date) \
         VALUES ($1,$2,$3,'waiver',$4,$5,$6,$4,$7)",
    )
    .bind(id)
    .bind(campaign)
    .bind(window_key)
    .bind(at)
    .bind(serde_json::json!({"reason": reason}))
    .bind(author)
    .bind(base_date)
    .execute(&mut **tx)
    .await?;
    Ok(id)
}

/// A template by id.
#[derive(Debug, Clone)]
pub(crate) struct TemplateRow {
    pub(crate) id: Uuid,
    pub(crate) kind: String,
    pub(crate) label: String,
    pub(crate) channels: Vec<String>,
    pub(crate) goal_suggestion: Option<serde_json::Value>,
    pub(crate) milestone_tasks: serde_json::Value,
    pub(crate) sections: serde_json::Value,
    pub(crate) built_in: bool,
    pub(crate) funnel_emphasis: Option<String>,
    pub(crate) version: i32,
    pub(crate) created_at: Timestamp,
    pub(crate) updated_at: Option<Timestamp>,
}

const TEMPLATE_COLUMNS: &str = "id, type, label, channels, goal_suggestion, milestone_tasks, sections, \
    built_in, funnel_emphasis, version, created_at, updated_at";

fn template_of(r: &PgRow) -> Result<TemplateRow, sqlx::Error> {
    Ok(TemplateRow {
        id: r.try_get("id")?,
        kind: r.try_get("type")?,
        label: r.try_get("label")?,
        channels: r.try_get("channels")?,
        goal_suggestion: r.try_get("goal_suggestion")?,
        milestone_tasks: r.try_get("milestone_tasks")?,
        sections: r.try_get("sections")?,
        built_in: r.try_get("built_in")?,
        funnel_emphasis: r.try_get("funnel_emphasis")?,
        version: r.try_get("version")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
    })
}

pub(crate) async fn template(tx: &mut Tx, id: Uuid) -> Result<Option<TemplateRow>, Failure> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {TEMPLATE_COLUMNS} FROM campaigns.template WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.as_ref().map(template_of).transpose()?)
}

/// A template by id, locked for a change.
pub(crate) async fn template_for_update(
    tx: &mut Tx,
    id: Uuid,
) -> Result<Option<TemplateRow>, Failure> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {TEMPLATE_COLUMNS} FROM campaigns.template WHERE id = $1 FOR UPDATE"
    )))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.as_ref().map(template_of).transpose()?)
}

/// The built-in template of a campaign type.
pub(crate) async fn built_in_template(
    tx: &mut Tx,
    kind: &str,
) -> Result<Option<TemplateRow>, Failure> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {TEMPLATE_COLUMNS} FROM campaigns.template WHERE built_in AND type = $1"
    )))
    .bind(kind)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.as_ref().map(template_of).transpose()?)
}

/// Every template, the built-in one of a type before its custom ones.
pub(crate) async fn templates(tx: &mut Tx) -> Result<Vec<TemplateRow>, Failure> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {TEMPLATE_COLUMNS} FROM campaigns.template ORDER BY built_in DESC, created_at, id"
    )))
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(template_of).collect::<Result<_, _>>()?)
}

/// Inserts a custom template.
pub(crate) async fn insert_template(tx: &mut Tx, t: &TemplateRow, by: Uuid) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO campaigns.template (id, type, label, channels, goal_suggestion, milestone_tasks, \
         sections, built_in, funnel_emphasis, version, created_at, updated_at, updated_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, false, $8, $9, $10, $10, $11)",
    )
    .bind(t.id)
    .bind(&t.kind)
    .bind(&t.label)
    .bind(&t.channels)
    .bind(&t.goal_suggestion)
    .bind(&t.milestone_tasks)
    .bind(&t.sections)
    .bind(&t.funnel_emphasis)
    .bind(t.version)
    .bind(t.created_at)
    .bind(by)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Writes an edited template.
pub(crate) async fn save_template(
    tx: &mut Tx,
    t: &TemplateRow,
    at: Timestamp,
    by: Uuid,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.template SET label = $2, channels = $3, goal_suggestion = $4, \
         milestone_tasks = $5, sections = $6, funnel_emphasis = $7, version = $8, \
         updated_at = $9, updated_by = $10 WHERE id = $1",
    )
    .bind(t.id)
    .bind(&t.label)
    .bind(&t.channels)
    .bind(&t.goal_suggestion)
    .bind(&t.milestone_tasks)
    .bind(&t.sections)
    .bind(&t.funnel_emphasis)
    .bind(t.version)
    .bind(at)
    .bind(by)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Whether any campaign, a deleted one included, was made from the template.
pub(crate) async fn template_in_use(tx: &mut Tx, id: Uuid) -> Result<bool, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM campaigns.campaign WHERE template_id = $1)",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?)
}

pub(crate) async fn delete_template(tx: &mut Tx, id: Uuid) -> Result<(), Failure> {
    sqlx::query("DELETE FROM campaigns.template WHERE id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Pins the catalog version of a goal version that has none.
pub(crate) async fn pin_goal(
    tx: &mut Tx,
    id: Uuid,
    version: i32,
    metric_version: i32,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.goal SET metric_version = $3 \
         WHERE campaign_id = $1 AND version = $2 AND metric_version IS NULL",
    )
    .bind(id)
    .bind(version)
    .bind(metric_version)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Every goal version, newest first.
pub(crate) async fn goals(tx: &mut Tx, id: Uuid) -> Result<Vec<GoalRow>, Failure> {
    let rows = sqlx::query(
        "SELECT version, metric_key, metric_version, model, target, direction, due_date, window_days, \
         lookback_days, curve, secondary, guardrails, set_by, reason, set_at FROM campaigns.goal \
         WHERE campaign_id = $1 ORDER BY version DESC",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(goal_of).collect::<Result<_, _>>()?)
}

/// A tracked link row.
#[derive(Debug, Clone)]
pub(crate) struct LinkRow {
    pub(crate) code: String,
    pub(crate) destination_url: String,
    pub(crate) utm_source: String,
    pub(crate) utm_medium: String,
    pub(crate) utm_campaign: String,
    pub(crate) utm_content: String,
    pub(crate) utm_term: Option<String>,
    pub(crate) channel: String,
    pub(crate) placement: String,
    pub(crate) partner_ref: Option<String>,
    pub(crate) archived_at: Option<Timestamp>,
    pub(crate) created_at: Timestamp,
}

const LINK_COLUMNS: &str = "code, destination_url, utm_source, utm_medium, utm_campaign, \
    utm_content, utm_term, channel, placement, partner_ref, archived_at, created_at";

fn link_of(r: &PgRow) -> Result<LinkRow, sqlx::Error> {
    Ok(LinkRow {
        code: r.try_get("code")?,
        destination_url: r.try_get("destination_url")?,
        utm_source: r.try_get("utm_source")?,
        utm_medium: r.try_get("utm_medium")?,
        utm_campaign: r.try_get("utm_campaign")?,
        utm_content: r.try_get("utm_content")?,
        utm_term: r.try_get("utm_term")?,
        channel: r.try_get("channel")?,
        placement: r.try_get("placement")?,
        partner_ref: r.try_get("partner_ref")?,
        archived_at: r.try_get("archived_at")?,
        created_at: r.try_get("created_at")?,
    })
}

pub(crate) async fn links(tx: &mut Tx, id: Uuid) -> Result<Vec<LinkRow>, Failure> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {LINK_COLUMNS} FROM campaigns.tracked_link WHERE campaign_id = $1 ORDER BY created_at, code"
    )))
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(link_of).collect::<Result<_, _>>()?)
}

pub(crate) async fn link(
    tx: &mut Tx,
    id: Uuid,
    code: &str,
    lock: bool,
) -> Result<Option<LinkRow>, Failure> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {LINK_COLUMNS} FROM campaigns.tracked_link WHERE campaign_id = $1 AND code = $2{}",
        if lock { " FOR UPDATE" } else { "" }
    )))
    .bind(id)
    .bind(code)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.as_ref().map(link_of).transpose()?)
}

/// Inserts a link; `false` when the code is already taken.
pub(crate) async fn insert_link(
    tx: &mut Tx,
    campaign: Uuid,
    l: &LinkRow,
    by: Uuid,
) -> Result<bool, Failure> {
    let done = sqlx::query(
        "INSERT INTO campaigns.tracked_link (id, campaign_id, code, destination_url, utm_source, utm_medium, \
         utm_campaign, utm_content, utm_term, channel, placement, partner_ref, created_at, created_by) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14) ON CONFLICT (code) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(campaign)
    .bind(&l.code)
    .bind(&l.destination_url)
    .bind(&l.utm_source)
    .bind(&l.utm_medium)
    .bind(&l.utm_campaign)
    .bind(&l.utm_content)
    .bind(&l.utm_term)
    .bind(&l.channel)
    .bind(&l.placement)
    .bind(&l.partner_ref)
    .bind(l.created_at)
    .bind(by)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

pub(crate) async fn archive_link(
    tx: &mut Tx,
    campaign: Uuid,
    code: &str,
    at: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.tracked_link SET archived_at = $3 \
         WHERE campaign_id = $1 AND code = $2 AND archived_at IS NULL",
    )
    .bind(campaign)
    .bind(code)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// A spend entry row.
#[derive(Debug, Clone)]
pub(crate) struct SpendRow {
    pub(crate) id: Uuid,
    pub(crate) spent_on: Date,
    pub(crate) amount_minor: i64,
    pub(crate) currency: String,
    pub(crate) channel: String,
    pub(crate) note: String,
    pub(crate) invoice_url: Option<String>,
    pub(crate) source: String,
    pub(crate) history: serde_json::Value,
    pub(crate) version: Version,
    pub(crate) created_by: Uuid,
    pub(crate) created_at: Timestamp,
}

const SPEND_COLUMNS: &str = "id, spent_on, amount_minor, currency, channel, note, invoice_url, \
    source, history, version, created_by, created_at";

fn spend_of(r: &PgRow) -> Result<SpendRow, sqlx::Error> {
    Ok(SpendRow {
        id: r.try_get("id")?,
        spent_on: r.try_get("spent_on")?,
        amount_minor: r.try_get("amount_minor")?,
        currency: r.try_get("currency")?,
        channel: r.try_get("channel")?,
        note: r.try_get("note")?,
        invoice_url: r.try_get("invoice_url")?,
        source: r.try_get("source")?,
        history: r.try_get("history")?,
        version: r.try_get("version")?,
        created_by: r.try_get("created_by")?,
        created_at: r.try_get("created_at")?,
    })
}

pub(crate) async fn spend_entries(tx: &mut Tx, id: Uuid) -> Result<Vec<SpendRow>, Failure> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {SPEND_COLUMNS} FROM campaigns.spend_entry WHERE campaign_id = $1 ORDER BY spent_on, created_at, id"
    )))
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.iter().map(spend_of).collect::<Result<_, _>>()?)
}

pub(crate) async fn spend_entry(
    tx: &mut Tx,
    campaign: Uuid,
    id: Uuid,
    lock: bool,
) -> Result<Option<SpendRow>, Failure> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {SPEND_COLUMNS} FROM campaigns.spend_entry WHERE campaign_id = $1 AND id = $2{}",
        if lock { " FOR UPDATE" } else { "" }
    )))
    .bind(campaign)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.as_ref().map(spend_of).transpose()?)
}

pub(crate) async fn insert_spend(tx: &mut Tx, campaign: Uuid, e: &SpendRow) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO campaigns.spend_entry (id, campaign_id, spent_on, amount_minor, currency, channel, note, \
         invoice_url, source, history, version, created_by, created_at, updated_at) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$13)",
    )
    .bind(e.id)
    .bind(campaign)
    .bind(e.spent_on)
    .bind(e.amount_minor)
    .bind(&e.currency)
    .bind(&e.channel)
    .bind(&e.note)
    .bind(&e.invoice_url)
    .bind(&e.source)
    .bind(&e.history)
    .bind(e.version)
    .bind(e.created_by)
    .bind(e.created_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn save_spend(tx: &mut Tx, e: &SpendRow, at: Timestamp) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.spend_entry SET spent_on=$2, amount_minor=$3, currency=$4, channel=$5, note=$6, \
         invoice_url=$7, history=$8, version=$9, updated_at=$10 WHERE id=$1",
    )
    .bind(e.id)
    .bind(e.spent_on)
    .bind(e.amount_minor)
    .bind(&e.currency)
    .bind(&e.channel)
    .bind(&e.note)
    .bind(&e.invoice_url)
    .bind(&e.history)
    .bind(e.version)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn delete_spend(tx: &mut Tx, id: Uuid) -> Result<(), Failure> {
    sqlx::query("DELETE FROM campaigns.spend_entry WHERE id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// A row of the task index.
#[derive(Debug, Clone)]
pub(crate) struct TaskIndexRow {
    pub(crate) task_key: String,
    pub(crate) title: String,
    pub(crate) status: String,
    pub(crate) owner_id: Option<Uuid>,
    pub(crate) due_date: Option<Date>,
    pub(crate) updated_at: Timestamp,
}

pub(crate) async fn task_index(tx: &mut Tx, campaign: Uuid) -> Result<Vec<TaskIndexRow>, Failure> {
    let rows = sqlx::query(
        "SELECT task_key, title, status, owner_id, due_date, updated_at FROM campaigns.task_index \
         WHERE campaign_id = $1 ORDER BY updated_at DESC, task_key",
    )
    .bind(campaign)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(TaskIndexRow {
                task_key: r.try_get("task_key")?,
                title: r.try_get("title")?,
                status: r.try_get("status")?,
                owner_id: r.try_get("owner_id")?,
                due_date: r.try_get("due_date")?,
                updated_at: r.try_get("updated_at")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Into::into)
}

/// Advances the campaign's access generation (the row is locked by the caller's write) and
/// returns the new one.
pub(crate) async fn bump_acl_generation(tx: &mut Tx, id: Uuid) -> Result<i64, Failure> {
    Ok(sqlx::query_scalar(
        "UPDATE campaigns.campaign SET acl_generation = acl_generation + 1 WHERE id = $1 \
         RETURNING acl_generation",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?)
}

/// The access generation of a campaign and the newest one a propagation finished for.
pub(crate) async fn acl_generations(tx: &mut Tx, id: Uuid) -> Result<(i64, i64), Failure> {
    Ok(sqlx::query_as(
        "SELECT acl_generation, acl_propagated_generation FROM campaigns.campaign WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await?)
}

/// Records that the tasks hold the access of `generation`.
pub(crate) async fn mark_acl_propagated(
    tx: &mut Tx,
    id: Uuid,
    generation: i64,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE campaigns.campaign SET acl_propagated_generation = GREATEST(acl_propagated_generation, $2) \
         WHERE id = $1",
    )
    .bind(id)
    .bind(generation)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Writes a task into the index unless the index already holds a newer version of it.
pub(crate) async fn upsert_task_index(
    tx: &mut Tx,
    campaign: Uuid,
    t: &wrapt_tasks_api::Task,
) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO campaigns.task_index (task_key, task_id, campaign_id, title, status, owner_id, due_date, \
         task_version, updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) \
         ON CONFLICT (task_key) DO UPDATE SET campaign_id = EXCLUDED.campaign_id, title = EXCLUDED.title, status = EXCLUDED.status, \
         owner_id = EXCLUDED.owner_id, due_date = EXCLUDED.due_date, task_version = EXCLUDED.task_version, \
         updated_at = EXCLUDED.updated_at WHERE campaigns.task_index.task_version < EXCLUDED.task_version",
    )
    .bind(&t.key)
    .bind(t.id.as_uuid())
    .bind(campaign)
    .bind(&t.title)
    .bind(t.status.as_str())
    .bind(t.assignee_id.map(|u| u.as_uuid()))
    .bind(t.due_date)
    .bind(t.version)
    .bind(t.updated_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Clears the durable "cancel the open tasks" flag; the version is not part of this change.
pub(crate) async fn clear_cancel_pending(tx: &mut Tx, id: Uuid) -> Result<(), Failure> {
    sqlx::query("UPDATE campaigns.campaign SET stop_cancel_pending = false WHERE id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The id of a live campaign by its number.
pub(crate) async fn campaign_id_of_number(
    tx: &mut Tx,
    number: i64,
) -> Result<Option<Uuid>, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM campaigns.campaign WHERE number = $1 AND deleted_at IS NULL",
    )
    .bind(number)
    .fetch_optional(&mut **tx)
    .await?)
}

/// The version of a task the index holds, locking its row.
pub(crate) async fn indexed_task_version(
    tx: &mut Tx,
    task_id: Uuid,
) -> Result<Option<i64>, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT task_version FROM campaigns.task_index WHERE task_id = $1 FOR UPDATE",
    )
    .bind(task_id)
    .fetch_optional(&mut **tx)
    .await?)
}

/// Removes a task from the index; true when a row was there.
pub(crate) async fn remove_task_index(tx: &mut Tx, task_id: Uuid) -> Result<bool, Failure> {
    let done = sqlx::query("DELETE FROM campaigns.task_index WHERE task_id = $1")
        .bind(task_id)
        .execute(&mut **tx)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// One recorded link of a person to a readable campaign.
pub(crate) struct TouchRow {
    pub(crate) number: i64,
    pub(crate) name: String,
    pub(crate) basis: String,
    pub(crate) person_key: String,
    pub(crate) last_touch_at: Option<Timestamp>,
}

/// Which side of a lead link a touch query asks about.
#[derive(Debug, Clone, Copy)]
pub(crate) enum TouchOf<'a> {
    Person(&'a str),
    Company(&'a str),
}

/// Active lead links of `of`, only for campaigns the viewer can read (the predicate is in the
/// statement), newest touch first.
pub(crate) async fn touches(
    tx: &mut Tx,
    p: &Principal,
    of: TouchOf<'_>,
) -> Result<Vec<TouchRow>, Failure> {
    let mut q = QueryBuilder::new(
        "SELECT c.number, c.name, l.basis, l.person_key, l.last_touch_at \
         FROM campaigns.lead_link l JOIN campaigns.campaign c ON c.id = l.campaign_id \
         WHERE l.retracted_at IS NULL AND c.deleted_at IS NULL AND ",
    );
    match of {
        TouchOf::Person(k) => q.push("l.person_key = ").push_bind(k.to_owned()),
        TouchOf::Company(k) => q.push("l.company_key = ").push_bind(k.to_owned()),
    };
    q.push(" AND ");
    visible(&mut q, p, "c")?;
    q.push(" ORDER BY l.last_touch_at DESC NULLS LAST, c.number, l.person_key, l.basis");
    let rows = q.build().fetch_all(&mut **tx).await?;
    rows.iter()
        .map(|r| {
            Ok(TouchRow {
                number: r.try_get("number")?,
                name: r.try_get("name")?,
                basis: r.try_get("basis")?,
                person_key: r.try_get("person_key")?,
                last_touch_at: r.try_get("last_touch_at")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Failure::from)
}

/// Live and paused campaigns the viewer can read, by name.
pub(crate) async fn active_campaigns(
    tx: &mut Tx,
    p: &Principal,
    scope: &Scope,
) -> Result<Vec<CampaignRow>, Failure> {
    let mut q = QueryBuilder::new(format!(
        "SELECT {COLUMNS} FROM campaigns.campaign c WHERE c.deleted_at IS NULL \
         AND c.status IN ('live', 'paused') AND "
    ));
    visible(&mut q, p, "c")?;
    scope.push(&mut q, "c.project_id");
    q.push(" ORDER BY c.name, c.number");
    let rows = q.build().fetch_all(&mut **tx).await?;
    rows.iter()
        .map(campaign_of)
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Failure::from)
}

/// One audited write of an agent (`campaigns.agent_action`).
pub(crate) struct AgentAction<'a> {
    pub(crate) campaign: Option<Uuid>,
    pub(crate) action: &'a str,
    pub(crate) outcome: &'a str,
    pub(crate) proposal_key: Option<&'a str>,
    pub(crate) on_behalf_of: Uuid,
    pub(crate) actor: serde_json::Value,
    pub(crate) at: Timestamp,
}

pub(crate) async fn insert_agent_action(tx: &mut Tx, a: &AgentAction<'_>) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO campaigns.agent_action (id, campaign_id, action, outcome, proposal_key, on_behalf_of, actor, created_at) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
    )
    .bind(Uuid::now_v7())
    .bind(a.campaign)
    .bind(a.action)
    .bind(a.outcome)
    .bind(a.proposal_key)
    .bind(a.on_behalf_of)
    .bind(&a.actor)
    .bind(a.at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// How many candidate campaigns the calendar and the portfolio read at most; more asks the
/// caller for filters.
pub(crate) const RANGE_CANDIDATES: i64 = 2000;

/// The filters of the range reads, as the database stores them.
#[derive(Debug, Default)]
pub(crate) struct RangeFilter {
    pub(crate) types: Vec<String>,
    pub(crate) statuses: Vec<String>,
    pub(crate) owners: Vec<Uuid>,
}

/// The live campaigns the viewer can read (the list's visibility predicate and lifecycle) that
/// pass the filters, by start date and number. At most [`RANGE_CANDIDATES`] + 1 rows.
pub(crate) async fn range_candidates(
    tx: &mut Tx,
    p: &Principal,
    f: &RangeFilter,
    scope: &Scope,
) -> Result<Vec<CampaignRow>, Failure> {
    let mut q = QueryBuilder::new(format!(
        "SELECT {COLUMNS} FROM campaigns.campaign c WHERE c.deleted_at IS NULL AND c.archived_at IS NULL AND "
    ));
    visible(&mut q, p, "c")?;
    scope.push(&mut q, "c.project_id");
    if !f.types.is_empty() {
        q.push(" AND c.type = ANY(")
            .push_bind(f.types.clone())
            .push(")");
    }
    if !f.statuses.is_empty() {
        q.push(" AND c.status = ANY(")
            .push_bind(f.statuses.clone())
            .push(")");
    }
    if !f.owners.is_empty() {
        q.push(" AND c.owner_id = ANY(")
            .push_bind(f.owners.clone())
            .push(")");
    }
    q.push(" ORDER BY c.start_date NULLS LAST, c.number LIMIT ")
        .push_bind(RANGE_CANDIDATES + 1);
    let rows = q.build().fetch_all(&mut **tx).await?;
    Ok(rows.iter().map(campaign_of).collect::<Result<_, _>>()?)
}

/// The due date of the current goal of each campaign that has one.
pub(crate) async fn goal_due_dates(
    tx: &mut Tx,
    ids: &[Uuid],
) -> Result<std::collections::HashMap<Uuid, Date>, Failure> {
    let rows = sqlx::query(
        "SELECT DISTINCT ON (campaign_id) campaign_id, due_date FROM campaigns.goal \
         WHERE campaign_id = ANY($1) ORDER BY campaign_id, version DESC",
    )
    .bind(ids)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("campaign_id")?, r.try_get("due_date")?)))
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Into::into)
}

/// A partner's dated facts: where the calendar pins come from.
#[derive(Debug, Clone)]
pub(crate) struct PartnerDates {
    pub(crate) campaign_id: Uuid,
    pub(crate) id: Uuid,
    pub(crate) outlet: String,
    pub(crate) access: Option<serde_json::Value>,
    pub(crate) deliverables: serde_json::Value,
}

/// The partners of the campaigns, oldest first.
pub(crate) async fn partner_dates(tx: &mut Tx, ids: &[Uuid]) -> Result<Vec<PartnerDates>, Failure> {
    let rows = sqlx::query(
        "SELECT campaign_id, id, outlet, access, deliverables FROM campaigns.partner \
         WHERE campaign_id = ANY($1) ORDER BY id",
    )
    .bind(ids)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(PartnerDates {
                campaign_id: r.try_get("campaign_id")?,
                id: r.try_get("id")?,
                outlet: r.try_get("outlet")?,
                access: r.try_get("access")?,
                deliverables: r.try_get("deliverables")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Into::into)
}

/// The spend of each campaign in `currency` on days inside the optional range.
pub(crate) async fn spend_in_range(
    tx: &mut Tx,
    ids: &[Uuid],
    currency: &str,
    from: Option<Date>,
    to: Option<Date>,
) -> Result<std::collections::HashMap<Uuid, i64>, Failure> {
    let rows = sqlx::query(
        "SELECT campaign_id, sum(amount_minor)::bigint AS total FROM campaigns.spend_entry \
         WHERE campaign_id = ANY($1) AND currency = $2 \
         AND ($3::date IS NULL OR spent_on >= $3) AND ($4::date IS NULL OR spent_on <= $4) \
         GROUP BY campaign_id",
    )
    .bind(ids)
    .bind(currency)
    .bind(from)
    .bind(to)
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("campaign_id")?, r.try_get("total")?)))
        .collect::<Result<_, sqlx::Error>>()
        .map_err(Into::into)
}

/// A campaign's A/B link or holdout definition (at most one is set).
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ExperimentRow {
    pub(crate) ab_key: Option<String>,
    pub(crate) holdout: Option<serde_json::Value>,
}

pub(crate) async fn experiment_of(tx: &mut Tx, campaign: Uuid) -> Result<ExperimentRow, Failure> {
    let row = sqlx::query("SELECT ab_key, holdout FROM campaigns.campaign WHERE id = $1")
        .bind(campaign)
        .fetch_one(&mut **tx)
        .await?;
    Ok(ExperimentRow {
        ab_key: row.try_get("ab_key")?,
        holdout: row.try_get("holdout")?,
    })
}

/// Writes the link and the holdout; the caller advances the version in `save_campaign`.
pub(crate) async fn save_experiment(
    tx: &mut Tx,
    campaign: Uuid,
    e: &ExperimentRow,
) -> Result<(), Failure> {
    sqlx::query("UPDATE campaigns.campaign SET ab_key = $2, holdout = $3 WHERE id = $1")
        .bind(campaign)
        .bind(&e.ab_key)
        .bind(&e.holdout)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
