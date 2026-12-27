//! Storage rows of companies, deals and persons and the single-statement reads that carry the
//! visibility predicate. Runtime queries only; no offline data.

use sqlx::{Postgres, QueryBuilder, Row, postgres::PgRow};
use uuid::Uuid;
use wrapt_authz::{ModuleTerm, ProjectTerm, Visible, visibility_predicate_in_project};
use wrapt_core::{
    Timestamp, Version,
    principal::{Principal, ProjectScope, ProjectSet},
    refs::{HumanKey, Prefix},
};
use wrapt_crm_api::{COMPANY, CrmError, DEAL, MODULE, PERSON};
use wrapt_db::{Tx, fragment};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::service::{Failure, unavailable};

/// An entity addressed by key or id.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Which {
    Number(i64),
    Id(Uuid),
}

/// Parses `C-12`, `P-3`, `D-9` or a UUID; any other spelling is not an address.
pub(crate) fn parse_key(prefix: Prefix, key: &str) -> Option<Which> {
    if key.len() == 36 {
        return Uuid::parse_str(key).ok().map(Which::Id);
    }
    let parsed: HumanKey = key.parse().ok()?;
    if parsed.prefix() != prefix || parsed.to_string() != key {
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

/// The legacy `origin` of a company or person the Directory wrote and the CRM has not adopted
/// (ADR-0126 section 15, DR5a). After release R2 moves `P` and `C` to the Directory, a rollback to
/// this release meets such rows: they are personal data the installation holds (privacy and the
/// Directory mirror still find them), but not CRM records. The CRM adopts one, giving it a
/// regular origin, when an intake finds it by address or domain. The `Origin` wire enum has no
/// such value, so no row mapping reads it: every user-facing read filters it out in SQL.
pub(crate) const UNADOPTED_ORIGIN: &str = "directory";

/// The SQL condition "the CRM has adopted this company or person" for the row aliased `alias`.
pub(crate) fn adopted(alias: &str) -> String {
    format!("{alias}.origin <> '{UNADOPTED_ORIGIN}'")
}

/// Pushes the Content-level visibility predicate of `p` over the CRM row aliased `alias`: a
/// company or a person, which carry `project_id` themselves (ADR-0112, PJ6 T4). For a principal
/// without project scoping (isolation off) the fragment is the one the CRM always issued. A row
/// the CRM has not adopted ([`adopted`]) is not visible: a by-key read answers `NotFound`.
pub(crate) fn visible(
    q: &mut QueryBuilder<Postgres>,
    p: &Principal,
    alias: &str,
) -> Result<(), CrmError> {
    q.push("(");
    visible_any(q, p, alias)?;
    q.push(format!(") AND {}", adopted(alias)));
    Ok(())
}

/// [`visible`] without the adoption condition, for the lookups an intake runs to find (and then
/// adopt) a record by address or domain.
pub(crate) fn visible_any(
    q: &mut QueryBuilder<Postgres>,
    p: &Principal,
    alias: &str,
) -> Result<(), CrmError> {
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

/// [`visible`] for a deal (alias `alias`). A deal has no project column: its project is its
/// pipeline's, so the project term is an `exists` over `crm.pipeline` next to the deal's own
/// access predicate. Nothing is added for an unscoped principal.
pub(crate) fn visible_deal(
    q: &mut QueryBuilder<Postgres>,
    p: &Principal,
    alias: &str,
) -> Result<(), CrmError> {
    fragment::push(
        q,
        &visibility_predicate_in_project(
            p,
            alias,
            Visible::Content,
            ModuleTerm::Fixed(MODULE),
            ProjectTerm::None,
        )
        .map_err(unavailable)?,
    );
    let (ids, all) = match &p.projects {
        ProjectSet::Unscoped => return Ok(()),
        ProjectSet::All => (None, true),
        ProjectSet::List(ids) => (Some(ids.clone()), false),
    };
    q.push(format!(
        " AND EXISTS (SELECT 1 FROM crm.pipeline vp WHERE vp.id = {alias}.pipeline_id"
    ));
    match ids {
        Some(ids) => {
            q.push(" AND vp.project_id = ANY(").push_bind(ids).push(")");
        }
        None if all => {
            q.push(" AND vp.project_id IS NOT NULL");
        }
        None => {}
    }
    let off: Vec<Uuid> = p
        .modules_off
        .iter()
        .filter(|o| o.module == MODULE)
        .map(|o| o.project)
        .collect();
    if !off.is_empty() {
        q.push(" AND vp.project_id <> ALL(")
            .push_bind(off)
            .push(")");
    }
    q.push(")");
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
    /// The row's project (ADR-0112); a deal's is its pipeline's.
    pub(crate) project: Option<Uuid>,
    pub(crate) visibility: &'a str,
    pub(crate) acl_principals: &'a [Uuid],
    pub(crate) data_class: Option<&'a str>,
}

// ---------------------------------------------------------------------------------- companies

pub(crate) const COMPANY_COLUMNS: &str = "c.id, c.number, c.version, c.visibility, c.acl_principals, c.data_class, \
    c.created_at, c.updated_at, c.created_by, c.updated_by, c.created_via, c.updated_via, \
    c.deleted_at, c.name, c.status, c.owner_id, c.website, c.source, c.origin, \
    c.relationship, c.custom, c.project_id";

#[derive(Debug, Clone)]
pub(crate) struct CompanyRow {
    pub(crate) id: Uuid,
    pub(crate) number: i64,
    pub(crate) version: Version,
    pub(crate) visibility: String,
    pub(crate) acl_principals: Vec<Uuid>,
    pub(crate) data_class: Option<String>,
    pub(crate) created_at: Timestamp,
    pub(crate) updated_at: Timestamp,
    pub(crate) created_by: Uuid,
    pub(crate) updated_by: Uuid,
    pub(crate) created_via: serde_json::Value,
    pub(crate) updated_via: serde_json::Value,
    pub(crate) deleted_at: Option<Timestamp>,
    pub(crate) name: String,
    pub(crate) status: String,
    pub(crate) owner_id: Option<Uuid>,
    pub(crate) website: Option<String>,
    pub(crate) source: Option<String>,
    pub(crate) origin: String,
    pub(crate) relationship: Option<String>,
    pub(crate) custom: serde_json::Value,
    pub(crate) project_id: Option<Uuid>,
}

impl CompanyRow {
    pub(crate) fn key(&self) -> String {
        format!("{COMPANY}-{}", self.number)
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

pub(crate) fn company_of(row: &PgRow) -> Result<CompanyRow, sqlx::Error> {
    Ok(CompanyRow {
        id: row.try_get("id")?,
        number: row.try_get("number")?,
        version: row.try_get("version")?,
        visibility: row.try_get("visibility")?,
        acl_principals: row.try_get("acl_principals")?,
        data_class: row.try_get("data_class")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        created_by: row.try_get("created_by")?,
        updated_by: row.try_get("updated_by")?,
        created_via: row.try_get("created_via")?,
        updated_via: row.try_get("updated_via")?,
        deleted_at: row.try_get("deleted_at")?,
        name: row.try_get("name")?,
        status: row.try_get("status")?,
        owner_id: row.try_get("owner_id")?,
        website: row.try_get("website")?,
        source: row.try_get("source")?,
        origin: row.try_get("origin")?,
        relationship: row.try_get("relationship")?,
        custom: row.try_get("custom")?,
        project_id: row.try_get("project_id")?,
    })
}

/// Reads (and optionally locks) one company with the viewer's predicate in the same statement.
/// PostgreSQL rechecks the predicate after a lock wait, so a row made unreadable meanwhile is
/// `NotFound`. A company merged into another is `AlreadyMerged` naming the survivor (CC6 D9):
/// writers never land on a tombstone; readers that follow the redirect use
/// [`read_company_any`].
pub(crate) async fn read_company(
    tx: &mut Tx,
    p: &Principal,
    which: Which,
    trash: bool,
    lock: bool,
) -> Result<CompanyRow, Failure> {
    let row = read_company_any(tx, p, which, trash, lock).await?;
    if row.status == "merged" {
        return Err(already_merged(tx, "company", row.id).await);
    }
    Ok(row)
}

/// [`read_company`] that also returns a `merged` company.
pub(crate) async fn read_company_any(
    tx: &mut Tx,
    p: &Principal,
    which: Which,
    trash: bool,
    lock: bool,
) -> Result<CompanyRow, Failure> {
    let mut q = QueryBuilder::new(format!(
        "SELECT {COMPANY_COLUMNS} FROM crm.company c WHERE "
    ));
    if !trash {
        q.push("c.deleted_at IS NULL AND ");
    }
    push_which(&mut q, "c", which);
    q.push(" AND ");
    visible(&mut q, p, "c")?;
    if lock {
        // NO KEY UPDATE keeps deal inserts (a foreign key share lock) from queueing behind a
        // company edit while still serialising company writers.
        q.push(" FOR NO KEY UPDATE OF c");
    }
    let row = q
        .build()
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(CrmError::NotFound)?;
    Ok(company_of(&row)?)
}

/// A company row by id, whatever its adoption, status or visibility: for the CRM's own consumers
/// (the system principal), which move facets for a merge the Directory performed. `None` when the
/// CRM holds no row. Locked `FOR NO KEY UPDATE` when `lock`.
pub(crate) async fn read_company_raw(
    tx: &mut Tx,
    id: Uuid,
    lock: bool,
) -> Result<Option<CompanyRow>, Failure> {
    let sql = format!(
        "SELECT {COMPANY_COLUMNS} FROM crm.company c WHERE c.id = $1{}",
        if lock { " FOR NO KEY UPDATE OF c" } else { "" }
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row.as_ref().map(company_of).transpose()?)
}

/// [`read_company_raw`] for a person (a deleted person is `None`).
pub(crate) async fn read_person_raw(
    tx: &mut Tx,
    id: Uuid,
    lock: bool,
) -> Result<Option<PersonRow>, Failure> {
    let sql = format!(
        "SELECT {PERSON_COLUMNS} FROM crm.person pe WHERE pe.id = $1 AND pe.deleted_at IS NULL{}",
        if lock { " FOR UPDATE OF pe" } else { "" }
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(row.as_ref().map(person_of).transpose()?)
}

/// Writes a locked company row (everything an update can change).
pub(crate) async fn save_company(tx: &mut Tx, r: &CompanyRow) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE crm.company SET version=$2, name=$3, status=$4, owner_id=$5, website=$6, source=$7, \
         relationship=$8, custom=$9, updated_at=$10, updated_by=$11, updated_via=$12, deleted_at=$13 \
         WHERE id=$1",
    )
    .bind(r.id)
    .bind(r.version)
    .bind(&r.name)
    .bind(&r.status)
    .bind(r.owner_id)
    .bind(&r.website)
    .bind(&r.source)
    .bind(&r.relationship)
    .bind(&r.custom)
    .bind(r.updated_at)
    .bind(r.updated_by)
    .bind(&r.updated_via)
    .bind(r.deleted_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn insert_company(tx: &mut Tx, r: &CompanyRow) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO crm.company (id, number, visibility, acl_principals, created_at, updated_at, \
         created_by, updated_by, created_via, updated_via, name, status, owner_id, website, source, \
         origin, relationship, custom, project_id) \
         VALUES ($1,$2,$3,$4,$5,$5,$6,$6,$7,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)",
    )
    .bind(r.id)
    .bind(r.number)
    .bind(&r.visibility)
    .bind(&r.acl_principals)
    .bind(r.created_at)
    .bind(r.created_by)
    .bind(&r.created_via)
    .bind(&r.name)
    .bind(&r.status)
    .bind(r.owner_id)
    .bind(&r.website)
    .bind(&r.source)
    .bind(&r.origin)
    .bind(&r.relationship)
    .bind(&r.custom)
    .bind(r.project_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

// ------------------------------------------------------------------------------------- deals

/// A deal with the columns of its stage, pipeline and company that every reader needs.
pub(crate) const DEAL_SELECT: &str = "SELECT d.id, d.number, d.version, d.visibility, d.acl_principals, d.data_class, \
    d.created_at, d.updated_at, d.created_by, d.updated_by, d.created_via, d.updated_via, \
    d.deleted_at, d.company_id, d.pipeline_id, d.stage_id, d.rank, d.status, \
    d.owner_id, d.source, d.value_cents, d.value_is_manual, d.stage_entered_at, d.closed_at, \
    d.lost_reason, d.custom, s.key AS stage_key, s.name AS stage_name, s.kind AS stage_kind, \
    p.slug AS pipeline_slug, c.number AS company_number, c.name AS company_name, \
    c.status AS company_status, d.quantity, d.value_one_time_cents, dp.stripe_price_id AS price_id, \
    s.win_probability_pct, p.project_id AS project_id \
    FROM crm.deal d JOIN crm.stage s ON s.id = d.stage_id JOIN crm.pipeline p ON p.id = d.pipeline_id \
    JOIN crm.company c ON c.id = d.company_id LEFT JOIN crm.deal_price dp ON dp.deal_id = d.id";

#[derive(Debug, Clone)]
pub(crate) struct DealRow {
    pub(crate) id: Uuid,
    pub(crate) number: i64,
    pub(crate) version: Version,
    pub(crate) visibility: String,
    pub(crate) acl_principals: Vec<Uuid>,
    pub(crate) data_class: Option<String>,
    pub(crate) created_at: Timestamp,
    pub(crate) updated_at: Timestamp,
    pub(crate) created_by: Uuid,
    pub(crate) updated_by: Uuid,
    pub(crate) created_via: serde_json::Value,
    pub(crate) updated_via: serde_json::Value,
    pub(crate) deleted_at: Option<Timestamp>,
    pub(crate) company_id: Uuid,
    pub(crate) pipeline_id: Uuid,
    pub(crate) stage_id: Uuid,
    pub(crate) rank: String,
    pub(crate) status: String,
    pub(crate) owner_id: Option<Uuid>,
    pub(crate) source: Option<String>,
    pub(crate) value_cents: Option<i64>,
    pub(crate) value_is_manual: bool,
    pub(crate) stage_entered_at: Timestamp,
    pub(crate) closed_at: Option<Timestamp>,
    pub(crate) lost_reason: Option<String>,
    pub(crate) custom: serde_json::Value,
    pub(crate) stage_key: String,
    pub(crate) stage_name: String,
    pub(crate) stage_kind: String,
    pub(crate) pipeline_slug: String,
    pub(crate) company_number: i64,
    pub(crate) company_name: String,
    pub(crate) company_status: String,
    /// The quantity typed on the deal.
    pub(crate) quantity: Option<i32>,
    /// The one-time amount (a one-time price, or a typed one-time amount).
    pub(crate) value_one_time_cents: Option<i64>,
    /// The Stripe price id of the deal's snapshot (read only; the snapshot is `crm.deal_price`).
    pub(crate) price_id: Option<String>,
    /// The win probability of the deal's stage, percent.
    pub(crate) win_probability_pct: i32,
    /// The project of the deal's pipeline (a deal has no column of its own).
    pub(crate) project_id: Option<Uuid>,
}

impl DealRow {
    pub(crate) fn key(&self) -> String {
        format!("{DEAL}-{}", self.number)
    }
    pub(crate) fn company_key(&self) -> String {
        format!("{COMPANY}-{}", self.company_number)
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

pub(crate) fn deal_of(row: &PgRow) -> Result<DealRow, sqlx::Error> {
    Ok(DealRow {
        id: row.try_get("id")?,
        number: row.try_get("number")?,
        version: row.try_get("version")?,
        visibility: row.try_get("visibility")?,
        acl_principals: row.try_get("acl_principals")?,
        data_class: row.try_get("data_class")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        created_by: row.try_get("created_by")?,
        updated_by: row.try_get("updated_by")?,
        created_via: row.try_get("created_via")?,
        updated_via: row.try_get("updated_via")?,
        deleted_at: row.try_get("deleted_at")?,
        company_id: row.try_get("company_id")?,
        pipeline_id: row.try_get("pipeline_id")?,
        stage_id: row.try_get("stage_id")?,
        rank: row.try_get("rank")?,
        status: row.try_get("status")?,
        owner_id: row.try_get("owner_id")?,
        source: row.try_get("source")?,
        value_cents: row.try_get("value_cents")?,
        value_is_manual: row.try_get("value_is_manual")?,
        stage_entered_at: row.try_get("stage_entered_at")?,
        closed_at: row.try_get("closed_at")?,
        lost_reason: row.try_get("lost_reason")?,
        custom: row.try_get("custom")?,
        stage_key: row.try_get("stage_key")?,
        stage_name: row.try_get("stage_name")?,
        stage_kind: row.try_get("stage_kind")?,
        pipeline_slug: row.try_get("pipeline_slug")?,
        company_number: row.try_get("company_number")?,
        company_name: row.try_get("company_name")?,
        company_status: row.try_get("company_status")?,
        quantity: row.try_get("quantity")?,
        value_one_time_cents: row.try_get("value_one_time_cents")?,
        price_id: row.try_get("price_id")?,
        win_probability_pct: row.try_get("win_probability_pct")?,
        project_id: row.try_get("project_id")?,
    })
}

/// Reads (and optionally locks) one deal whose company the viewer can also read. A deal merged
/// into another is `AlreadyMerged` naming the surviving deal (CC6 D9).
pub(crate) async fn read_deal(
    tx: &mut Tx,
    p: &Principal,
    which: Which,
    trash: bool,
    lock: bool,
) -> Result<DealRow, Failure> {
    let row = read_deal_any(tx, p, which, trash, lock).await?;
    if row.status == "merged" {
        return Err(already_merged(tx, "deal", row.id).await);
    }
    Ok(row)
}

/// [`read_deal`] that also returns a `merged` deal.
pub(crate) async fn read_deal_any(
    tx: &mut Tx,
    p: &Principal,
    which: Which,
    trash: bool,
    lock: bool,
) -> Result<DealRow, Failure> {
    let mut q = QueryBuilder::new(format!("{DEAL_SELECT} WHERE "));
    if !trash {
        q.push("d.deleted_at IS NULL AND c.deleted_at IS NULL AND ");
    }
    push_which(&mut q, "d", which);
    q.push(" AND ");
    visible_deal(&mut q, p, "d")?;
    q.push(" AND ");
    visible(&mut q, p, "c")?;
    if lock {
        q.push(" FOR UPDATE OF d");
    }
    let row = q
        .build()
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(CrmError::NotFound)?;
    Ok(deal_of(&row)?)
}

/// Every live deal of a company, open first and then closed by `closed_at` descending.
pub(crate) async fn company_deals(
    tx: &mut Tx,
    p: &Principal,
    company: Uuid,
) -> Result<Vec<DealRow>, Failure> {
    let mut q = QueryBuilder::new(format!("{DEAL_SELECT} WHERE d.company_id = "));
    q.push_bind(company)
        .push(" AND d.deleted_at IS NULL AND d.status <> 'merged' AND ");
    visible_deal(&mut q, p, "d")?;
    q.push(
        " ORDER BY (d.status = 'open') DESC, d.closed_at DESC NULLS LAST, d.created_at DESC, d.id",
    );
    let rows = q.build().fetch_all(&mut **tx).await?;
    rows.iter()
        .map(|r| deal_of(r).map_err(Failure::from))
        .collect()
}

pub(crate) async fn save_deal(tx: &mut Tx, r: &DealRow) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE crm.deal SET version=$2, stage_id=$3, rank=$4, status=$5, owner_id=$6, source=$7, \
         value_cents=$8, value_is_manual=$9, stage_entered_at=$10, closed_at=$11, lost_reason=$12, \
         custom=$13, updated_at=$14, updated_by=$15, updated_via=$16, deleted_at=$17, quantity=$18, \
         value_one_time_cents=$19 WHERE id=$1",
    )
    .bind(r.id)
    .bind(r.version)
    .bind(r.stage_id)
    .bind(&r.rank)
    .bind(&r.status)
    .bind(r.owner_id)
    .bind(&r.source)
    .bind(r.value_cents)
    .bind(r.value_is_manual)
    .bind(r.stage_entered_at)
    .bind(r.closed_at)
    .bind(&r.lost_reason)
    .bind(&r.custom)
    .bind(r.updated_at)
    .bind(r.updated_by)
    .bind(&r.updated_via)
    .bind(r.deleted_at)
    .bind(r.quantity)
    .bind(r.value_one_time_cents)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Records that a deal entered a stage (ADR-0111, `crm.deal_stage_entry`). Call it in the
/// transaction of the write that put the deal there: creation, a stage change, a close, a reopen.
pub(crate) async fn record_stage_entry(
    tx: &mut Tx,
    deal_id: Uuid,
    stage_id: Uuid,
    entered_at: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO crm.deal_stage_entry (deal_id, stage_id, entered_at) VALUES ($1, $2, $3) \
         ON CONFLICT DO NOTHING",
    )
    .bind(deal_id)
    .bind(stage_id)
    .bind(entered_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn insert_deal(tx: &mut Tx, r: &DealRow) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO crm.deal (id, number, visibility, acl_principals, created_at, updated_at, \
         created_by, updated_by, created_via, updated_via, company_id, pipeline_id, stage_id, rank, \
         status, owner_id, source, value_cents, value_is_manual, stage_entered_at, closed_at, \
         lost_reason, custom, quantity, value_one_time_cents) \
         VALUES ($1,$2,$3,$4,$5,$5,$6,$6,$7,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22)",
    )
    .bind(r.id)
    .bind(r.number)
    .bind(&r.visibility)
    .bind(&r.acl_principals)
    .bind(r.created_at)
    .bind(r.created_by)
    .bind(&r.created_via)
    .bind(r.company_id)
    .bind(r.pipeline_id)
    .bind(r.stage_id)
    .bind(&r.rank)
    .bind(&r.status)
    .bind(r.owner_id)
    .bind(&r.source)
    .bind(r.value_cents)
    .bind(r.value_is_manual)
    .bind(r.stage_entered_at)
    .bind(r.closed_at)
    .bind(&r.lost_reason)
    .bind(&r.custom)
    .bind(r.quantity)
    .bind(r.value_one_time_cents)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

// ----------------------------------------------------------------------------------- persons

pub(crate) const PERSON_COLUMNS: &str = "pe.id, pe.number, pe.version, pe.visibility, pe.acl_principals, pe.data_class, \
    pe.created_at, pe.updated_at, pe.created_by, pe.updated_by, pe.created_via, pe.updated_via, \
    pe.full_name, pe.phone, pe.linkedin_url, pe.title, pe.status, \
    pe.origin, pe.custom, pe.last_seen_at, pe.last_meeting_at, pe.project_id";

#[derive(Debug, Clone)]
pub(crate) struct PersonRow {
    pub(crate) id: Uuid,
    pub(crate) number: i64,
    pub(crate) version: Version,
    pub(crate) visibility: String,
    pub(crate) acl_principals: Vec<Uuid>,
    pub(crate) data_class: Option<String>,
    pub(crate) created_at: Timestamp,
    pub(crate) updated_at: Timestamp,
    pub(crate) created_by: Uuid,
    pub(crate) updated_by: Uuid,
    pub(crate) created_via: serde_json::Value,
    pub(crate) updated_via: serde_json::Value,
    pub(crate) full_name: Option<String>,
    pub(crate) phone: Option<String>,
    pub(crate) linkedin_url: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) status: String,
    pub(crate) origin: String,
    pub(crate) custom: serde_json::Value,
    pub(crate) last_seen_at: Timestamp,
    pub(crate) last_meeting_at: Option<Timestamp>,
    pub(crate) project_id: Option<Uuid>,
}

impl PersonRow {
    pub(crate) fn key(&self) -> String {
        format!("{PERSON}-{}", self.number)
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

pub(crate) fn person_of(row: &PgRow) -> Result<PersonRow, sqlx::Error> {
    Ok(PersonRow {
        id: row.try_get("id")?,
        number: row.try_get("number")?,
        version: row.try_get("version")?,
        visibility: row.try_get("visibility")?,
        acl_principals: row.try_get("acl_principals")?,
        data_class: row.try_get("data_class")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        created_by: row.try_get("created_by")?,
        updated_by: row.try_get("updated_by")?,
        created_via: row.try_get("created_via")?,
        updated_via: row.try_get("updated_via")?,
        full_name: row.try_get("full_name")?,
        phone: row.try_get("phone")?,
        linkedin_url: row.try_get("linkedin_url")?,
        title: row.try_get("title")?,
        status: row.try_get("status")?,
        origin: row.try_get("origin")?,
        custom: row.try_get("custom")?,
        last_seen_at: row.try_get("last_seen_at")?,
        last_meeting_at: row.try_get("last_meeting_at")?,
        project_id: row.try_get("project_id")?,
    })
}

/// Reads (and optionally locks) one person; a person merged into another is `AlreadyMerged`
/// naming the survivor (CC6 D9).
pub(crate) async fn read_person(
    tx: &mut Tx,
    p: &Principal,
    which: Which,
    lock: bool,
) -> Result<PersonRow, Failure> {
    let row = read_person_any(tx, p, which, lock).await?;
    if row.status == "merged" {
        return Err(already_merged(tx, "person", row.id).await);
    }
    Ok(row)
}

/// [`read_person`] that also returns a `merged` person.
pub(crate) async fn read_person_any(
    tx: &mut Tx,
    p: &Principal,
    which: Which,
    lock: bool,
) -> Result<PersonRow, Failure> {
    let mut q = QueryBuilder::new(format!(
        "SELECT {PERSON_COLUMNS} FROM crm.person pe WHERE pe.deleted_at IS NULL AND "
    ));
    push_which(&mut q, "pe", which);
    q.push(" AND ");
    visible(&mut q, p, "pe")?;
    if lock {
        q.push(" FOR UPDATE OF pe");
    }
    let row = q
        .build()
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(CrmError::NotFound)?;
    Ok(person_of(&row)?)
}

pub(crate) async fn save_person(tx: &mut Tx, r: &PersonRow) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE crm.person SET version=$2, full_name=$3, phone=$4, linkedin_url=$5, title=$6, \
         status=$7, custom=$8, last_seen_at=$9, last_meeting_at=$10, updated_at=$11, updated_by=$12, \
         updated_via=$13 WHERE id=$1",
    )
    .bind(r.id)
    .bind(r.version)
    .bind(&r.full_name)
    .bind(&r.phone)
    .bind(&r.linkedin_url)
    .bind(&r.title)
    .bind(&r.status)
    .bind(&r.custom)
    .bind(r.last_seen_at)
    .bind(r.last_meeting_at)
    .bind(r.updated_at)
    .bind(r.updated_by)
    .bind(&r.updated_via)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn insert_person(tx: &mut Tx, r: &PersonRow) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO crm.person (id, number, visibility, acl_principals, created_at, updated_at, \
         created_by, updated_by, created_via, updated_via, full_name, phone, linkedin_url, title, \
         status, origin, custom, last_seen_at, project_id) \
         VALUES ($1,$2,$3,$4,$5,$5,$6,$6,$7,$7,$8,$9,$10,$11,$12,$13,$14,$5,$15)",
    )
    .bind(r.id)
    .bind(r.number)
    .bind(&r.visibility)
    .bind(&r.acl_principals)
    .bind(r.created_at)
    .bind(r.created_by)
    .bind(&r.created_via)
    .bind(&r.full_name)
    .bind(&r.phone)
    .bind(&r.linkedin_url)
    .bind(&r.title)
    .bind(&r.status)
    .bind(&r.origin)
    .bind(&r.custom)
    .bind(r.project_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

// ----------------------------------------------------------------------------- merged rows

/// The table of a mergeable entity kind (`company`, `person` or `deal`).
fn merge_table(kind: &str) -> &'static str {
    match kind {
        "company" => "crm.company",
        "person" => "crm.person",
        _ => "crm.deal",
    }
}

/// The id a merged row points at (`merged_into_id`), if it is merged.
pub(crate) async fn merged_into(
    tx: &mut Tx,
    kind: &str,
    id: Uuid,
) -> Result<Option<Uuid>, Failure> {
    let sql = format!(
        "SELECT merged_into_id FROM {} WHERE id = $1",
        merge_table(kind)
    );
    let found: Option<Option<Uuid>> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(found.flatten())
}

/// The key of the entity `id`, whatever its status.
pub(crate) async fn key_of(tx: &mut Tx, kind: &str, id: Uuid) -> Result<Option<String>, Failure> {
    let sql = format!("SELECT number FROM {} WHERE id = $1", merge_table(kind));
    let number: Option<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
    let prefix = match kind {
        "company" => COMPANY,
        "person" => PERSON,
        _ => DEAL,
    };
    Ok(number.map(|n| format!("{prefix}-{n}")))
}

/// The `AlreadyMerged` failure for the merged row `id`, naming its survivor.
pub(crate) async fn already_merged(tx: &mut Tx, kind: &str, id: Uuid) -> Failure {
    let survivor = async {
        let target = merged_into(tx, kind, id).await?;
        match target {
            Some(t) => key_of(tx, kind, t).await,
            None => Ok(None),
        }
    }
    .await;
    match survivor {
        Ok(Some(key)) => Failure::Error(CrmError::AlreadyMerged { survivor: key }),
        Ok(None) => Failure::Error(CrmError::NotFound),
        Err(e) => e,
    }
}

/// The surviving id of `id` (CC6 D5a): a merged row's `merged_into_id`, followed to the end
/// (merges flatten chains, so this is one hop in practice), otherwise `id` itself. The row is
/// read `FOR SHARE`, which serialises with a merge's `FOR UPDATE`: a writer that locked first
/// finishes and its row is moved by the merge; a writer that comes second sees the merged row
/// and writes to the survivor.
async fn canonical(tx: &mut Tx, kind: &str, id: Uuid) -> Result<Uuid, Failure> {
    let sql = format!(
        "SELECT merged_into_id FROM {} WHERE id = $1 FOR KEY SHARE",
        merge_table(kind)
    );
    let mut at = id;
    // The share lock waits for a running merge and then reads the merged row.
    for _ in 0..8 {
        let next: Option<Option<Uuid>> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.clone()))
            .bind(at)
            .fetch_optional(&mut **tx)
            .await?;
        match next.flatten() {
            Some(next) => at = next,
            None => break,
        }
    }
    Ok(at)
}

/// [`canonical`] for a company id.
pub(crate) async fn canonical_company(tx: &mut Tx, id: Uuid) -> Result<Uuid, Failure> {
    canonical(tx, "company", id).await
}

/// The surviving ids of `ids`, sorted and without duplicates: [`canonical_company`] for a set,
/// one statement per merge hop (one when nothing is merged), each row read `FOR KEY SHARE`.
pub(crate) async fn canonical_companies(tx: &mut Tx, ids: &[Uuid]) -> Result<Vec<Uuid>, Failure> {
    let mut done: std::collections::BTreeSet<Uuid> = std::collections::BTreeSet::new();
    let mut pending: Vec<Uuid> = ids
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    // The share lock waits for a running merge and then reads the merged row.
    for _ in 0..8 {
        if pending.is_empty() {
            break;
        }
        let rows: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
            "SELECT id, merged_into_id FROM crm.company WHERE id = ANY($1) ORDER BY id \
             FOR KEY SHARE",
        )
        .bind(&pending)
        .fetch_all(&mut **tx)
        .await?;
        let mut next = Vec::new();
        for id in &pending {
            match rows.iter().find(|r| r.0 == *id).and_then(|r| r.1) {
                Some(target) => next.push(target),
                None => {
                    done.insert(*id);
                }
            }
        }
        pending = next;
    }
    // A chain longer than the bound ends where the single-row form ends: at its last hop.
    done.extend(pending);
    Ok(done.into_iter().collect())
}

/// [`canonical`] for a person id.
pub(crate) async fn canonical_person(tx: &mut Tx, id: Uuid) -> Result<Uuid, Failure> {
    canonical(tx, "person", id).await
}

/// [`canonical`] for a deal id.
pub(crate) async fn canonical_deal(tx: &mut Tx, id: Uuid) -> Result<Uuid, Failure> {
    canonical(tx, "deal", id).await
}
