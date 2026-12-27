//! System-only exports of CRM identity data for the Analytics sync (CC6 D14 to D16). One
//! statement per export orders by `(change time, unique key)`; the cursor carries the last row's
//! pair, so a page boundary between rows with the same change time loses and repeats nothing.
//!
//! Change times (D15): domains `greatest(company_domain.created_at, company.updated_at)`;
//! accounts `greatest(company_account.updated_at, company.updated_at)` (the company term makes a
//! deleted company's accounts visible); redirects and companies `company.updated_at`; person
//! keys `greatest(person.updated_at, person_email.created_at)`; firmographics
//! `greatest(company.updated_at, latest field_source.applied_at of the firmographic keys)`.

use std::{
    collections::{BTreeMap, HashMap},
    fmt::Write as _,
    sync::Arc,
};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgConnection, Row, postgres::PgRow};
use uuid::Uuid;
use wrapt_analytics_api::identity::email_hmac;
use wrapt_core::{Ctx, Timestamp};
use wrapt_crm_api::{
    AccountCompanyRow, CompanyDimRow, CompanyDomainRow, CompanyStatus, CrmError, CrmExports,
    ExportBatch, ExportPage, FirmographicsRow, MAX_EXPORT_PAGE, PersonKeyRow,
    ProjectCompanyDomainRow, RedirectRow, Relationship, SourceKind, employee_range,
};
use wrapt_db::Tx;

use super::{invalid, unavailable};
use crate::{CrmDeps, SCHEMA, matching::normalize::normalize_domain};

/// The `custom` keys that are firmographic facts, and their provenance keys.
const FIRMOGRAPHIC_KEYS: [&str; 4] = ["org_size", "industry", "hq_country", "founded_year"];
const FIRMOGRAPHIC_SOURCES: [&str; 4] = [
    "custom.org_size",
    "custom.industry",
    "custom.hq_country",
    "custom.founded_year",
];

/// A removed company: deleted or merged.
const GONE: &str = "(c.deleted_at IS NOT NULL OR c.status = 'merged')";

/// The CRM exports over the CRM tables.
pub(crate) struct Exports {
    deps: CrmDeps,
    pepper: Option<Vec<u8>>,
}

impl Exports {
    pub(crate) fn build(deps: CrmDeps, pepper: Option<Vec<u8>>) -> Arc<dyn CrmExports> {
        Arc::new(Self {
            deps,
            pepper: pepper.filter(|p| !p.is_empty()),
        })
    }

    async fn begin(&self) -> Result<Tx, CrmError> {
        // An unavailable CRM is `Disabled`, never an empty page: a consumer that reads pages
        // would take an empty one for "everything was removed" (ADR-0115, PL7 CRM review 3).
        if !self.deps.availability.enabled(wrapt_crm_api::MODULE) {
            return Err(CrmError::Disabled);
        }
        let cx = Ctx::system("crm.exports", Arc::clone(&self.deps.clock));
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &cx)
            .await
            .map_err(unavailable)?;
        // The availability snapshot is per process and may lag: the database fence decides. A
        // sync that reads after the purge set it must not export rows the purge is deleting (it
        // would recreate Analytics' copies after their cleanup). Read `FOR SHARE`, so a purge
        // that sets the fence waits for this page.
        if crate::fence::is_set(&mut tx).await.map_err(unavailable)? {
            return Err(CrmError::Disabled);
        }
        Ok(tx)
    }
}

/// Where a page stopped: the last row's change time and its unique key (two parts, the second
/// empty for single-part keys). Opaque to callers: lowercase hex of this JSON, which never holds
/// an email address (person keys use the HMAC).
#[derive(Debug, Serialize, Deserialize)]
struct Cursor {
    /// The export the cursor belongs to.
    e: String,
    /// The change time.
    t: Timestamp,
    /// The unique key parts.
    k: (String, String),
}

impl Cursor {
    fn encode(&self) -> Result<String, CrmError> {
        let json = serde_json::to_vec(self).map_err(unavailable)?;
        let mut out = String::with_capacity(json.len() * 2);
        for b in json {
            let _ = write!(out, "{b:02x}");
        }
        Ok(out)
    }

    fn decode(export: &str, text: &str) -> Result<Self, CrmError> {
        let bad = || invalid("/cursor", "The cursor is not valid for this export.");
        if text.is_empty()
            || !text.len().is_multiple_of(2)
            || !text.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(bad());
        }
        let bytes: Vec<u8> = (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16))
            .collect::<Result<_, _>>()
            .map_err(|_| bad())?;
        let cursor: Self = serde_json::from_slice(&bytes).map_err(|_| bad())?;
        if cursor.e == export {
            Ok(cursor)
        } else {
            Err(bad())
        }
    }
}

fn limit_of(page: &ExportPage) -> i64 {
    i64::from(page.limit.clamp(1, MAX_EXPORT_PAGE))
}

fn cursor_of(export: &str, page: &ExportPage) -> Result<Option<Cursor>, CrmError> {
    page.cursor
        .as_deref()
        .map(|c| Cursor::decode(export, c))
        .transpose()
}

/// Reads one page of `inner`, a statement that selects its columns plus `t` (change time) and
/// `k1`, `k2` (text key parts), ordered and cut by keyset. Returns the raw rows (at most the
/// limit) and the cursor of the next page.
async fn fetch(
    conn: &mut PgConnection,
    export: &str,
    inner: &str,
    since: Option<Timestamp>,
    page: &ExportPage,
) -> Result<(Vec<PgRow>, Option<String>), CrmError> {
    let limit = limit_of(page);
    let cursor = cursor_of(export, page)?;
    let sql = format!(
        "SELECT * FROM ({inner}) x \
         WHERE ($1::timestamptz IS NULL OR t >= $1) \
           AND ($2::timestamptz IS NULL OR (t, k1, k2) > ($2, $3::text, $4::text)) \
         ORDER BY t, k1, k2 LIMIT $5"
    );
    let (ct, k1, k2) = cursor.map_or((None, None, None), |c| {
        (Some(c.t), Some(c.k.0), Some(c.k.1))
    });
    // The statement is assembled from constants of this file only; every value is bound.
    let mut rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(since)
        .bind(ct)
        .bind(k1)
        .bind(k2)
        .bind(limit + 1)
        .fetch_all(conn)
        .await
        .map_err(unavailable)?;
    let next = if rows.len() > usize::try_from(limit).map_err(unavailable)? {
        rows.truncate(usize::try_from(limit).map_err(unavailable)?);
        rows.last().map(|r| next_cursor(export, r)).transpose()?
    } else {
        None
    };
    Ok((rows, next))
}

fn next_cursor(export: &str, row: &PgRow) -> Result<String, CrmError> {
    Cursor {
        e: export.to_owned(),
        t: row.try_get("t").map_err(unavailable)?,
        k: (
            row.try_get("k1").map_err(unavailable)?,
            row.try_get("k2").map_err(unavailable)?,
        ),
    }
    .encode()
}

fn key(number: i64, prefix: char) -> String {
    format!("{prefix}-{number}")
}

fn status(text: &str) -> Result<CompanyStatus, CrmError> {
    CompanyStatus::parse(text).ok_or_else(|| unavailable("company status"))
}

/// The text of a custom string value, trimmed; empty is none.
fn text_of(custom: &Value, key: &str) -> Option<String> {
    custom
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn int_of(custom: &Value, key: &str) -> Option<i64> {
    let v = custom.get(key)?;
    v.as_i64().or_else(|| {
        v.as_f64()
            .filter(|f| f.is_finite() && f.fract() == 0.0)
            .and_then(|f| format!("{f:.0}").parse().ok())
    })
}

#[async_trait]
impl CrmExports for Exports {
    async fn company_domains(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<CompanyDomainRow>, CrmError> {
        let mut tx = self.begin().await?;
        let inner = format!(
            "SELECT d.domain, d.company_id, c.number, {GONE} AS removed, \
                    greatest(d.created_at, c.updated_at) AS t, d.domain AS k1, ''::text AS k2 \
             FROM crm.company_domain d JOIN crm.company c ON c.id = d.company_id"
        );
        let (rows, next) = fetch(&mut tx, "company_domains", &inner, since, &page).await?;
        let rows = rows
            .iter()
            .map(|r| {
                Ok(CompanyDomainRow {
                    domain: r.try_get("domain")?,
                    company_id: r.try_get("company_id")?,
                    company_key: key(r.try_get("number")?, 'C'),
                    removed: r.try_get("removed")?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(unavailable)?;
        Ok(ExportBatch { rows, next })
    }

    async fn company_domains_by_project(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<ProjectCompanyDomainRow>, CrmError> {
        let mut tx = self.begin().await?;
        // A domain follows its company when it has no project of its own (rows written before
        // the backfill); no project at all reads as the first project in the consumer. The key
        // holds the project, so the same domain in two projects is two rows once PJ8 drops the
        // global primary key.
        let inner = format!(
            "SELECT d.domain, d.company_id, c.number, coalesce(d.project_id, c.project_id) AS project_id, \
                    {GONE} AS removed, greatest(d.created_at, c.updated_at) AS t, \
                    d.domain AS k1, coalesce(coalesce(d.project_id, c.project_id)::text, '') AS k2 \
             FROM crm.company_domain d JOIN crm.company c ON c.id = d.company_id"
        );
        let (rows, next) =
            fetch(&mut tx, "company_domains_by_project", &inner, since, &page).await?;
        let rows = rows
            .iter()
            .map(|r| {
                Ok(ProjectCompanyDomainRow {
                    domain: r.try_get("domain")?,
                    company_id: r.try_get("company_id")?,
                    company_key: key(r.try_get("number")?, 'C'),
                    project_id: r.try_get("project_id")?,
                    removed: r.try_get("removed")?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(unavailable)?;
        Ok(ExportBatch { rows, next })
    }

    async fn account_companies(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<AccountCompanyRow>, CrmError> {
        let mut tx = self.begin().await?;
        let inner = format!(
            "SELECT a.namespace, a.account_id, a.company_id, c.number, \
                    (a.status = 'unlinked' OR {GONE}) AS removed, \
                    greatest(a.updated_at, c.updated_at) AS t, \
                    a.namespace AS k1, a.account_id AS k2 \
             FROM crm.company_account a JOIN crm.company c ON c.id = a.company_id"
        );
        let (rows, next) = fetch(&mut tx, "account_companies", &inner, since, &page).await?;
        let rows = rows
            .iter()
            .map(|r| {
                Ok(AccountCompanyRow {
                    namespace: r.try_get("namespace")?,
                    account_id: r.try_get("account_id")?,
                    company_id: r.try_get("company_id")?,
                    company_key: key(r.try_get("number")?, 'C'),
                    removed: r.try_get("removed")?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(unavailable)?;
        Ok(ExportBatch { rows, next })
    }

    async fn company_redirects(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<RedirectRow>, CrmError> {
        let mut tx = self.begin().await?;
        let inner = "SELECT c.id AS from_id, c.number AS from_number, s.id AS to_id, \
                            s.number AS to_number, c.updated_at AS t, c.id::text AS k1, ''::text AS k2 \
                     FROM crm.company c JOIN crm.company s ON s.id = c.merged_into_id \
                     WHERE c.status = 'merged'";
        let (rows, next) = fetch(&mut tx, "company_redirects", inner, since, &page).await?;
        let rows = rows
            .iter()
            .map(|r| {
                Ok(RedirectRow {
                    from_id: r.try_get("from_id")?,
                    from_key: key(r.try_get("from_number")?, 'C'),
                    to_id: r.try_get("to_id")?,
                    to_key: key(r.try_get("to_number")?, 'C'),
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(unavailable)?;
        Ok(ExportBatch { rows, next })
    }

    async fn companies(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<CompanyDimRow>, CrmError> {
        let mut tx = self.begin().await?;
        // The stored relationship, not the board-derived one: a deal opening does not touch the
        // company's change time, so a derived value could not be seen incrementally.
        let inner = format!(
            "SELECT c.id, c.number, c.name, c.status, c.owner_id, c.relationship, \
                    {GONE} AS removed, c.updated_at AS t, c.id::text AS k1, ''::text AS k2 \
             FROM crm.company c"
        );
        let (rows, next) = fetch(&mut tx, "companies", &inner, since, &page).await?;
        let rows = rows
            .iter()
            .map(|r| {
                let relationship: Option<String> =
                    r.try_get("relationship").map_err(unavailable)?;
                let status_text: String = r.try_get("status").map_err(unavailable)?;
                Ok(CompanyDimRow {
                    id: r.try_get("id").map_err(unavailable)?,
                    key: key(r.try_get("number").map_err(unavailable)?, 'C'),
                    name: r.try_get("name").map_err(unavailable)?,
                    status: status(&status_text)?,
                    owner_id: r.try_get("owner_id").map_err(unavailable)?,
                    relationship: relationship.as_deref().and_then(Relationship::parse),
                    removed: r.try_get("removed").map_err(unavailable)?,
                })
            })
            .collect::<Result<_, CrmError>>()?;
        Ok(ExportBatch { rows, next })
    }

    async fn person_email_keys(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<PersonKeyRow>, CrmError> {
        let Some(pepper) = self.pepper.as_deref() else {
            return Ok(ExportBatch {
                rows: Vec::new(),
                next: None,
            });
        };
        let mut tx = self.begin().await?;
        let limit = usize::try_from(limit_of(&page)).map_err(unavailable)?;
        let after = cursor_of("person_email_keys", &page)?;
        // The HMAC cannot be computed in SQL, so rows are ordered by (change time, email) and
        // the cursor names the last row by (change time, HMAC): on resume the rows with that
        // change time are read again and everything up to and including the named one is
        // skipped. Should the named row be gone, they are all served again (at-least-once).
        let mut raw: Vec<Candidate> = Vec::new();
        if let Some(cursor) = &after {
            raw = candidates_query(&mut tx, since, Some((cursor.t, true)), None).await?;
            let named = raw.iter().position(|c| {
                email_hmac(&c.email, Some(pepper)).as_deref() == Some(cursor.k.0.as_str())
            });
            if let Some(pos) = named {
                raw.drain(..=pos);
            }
        }
        if raw.len() <= limit {
            let want = i64::try_from(limit + 1 - raw.len()).map_err(unavailable)?;
            let later = candidates_query(
                &mut tx,
                since,
                after.as_ref().map(|c| (c.t, false)),
                Some(want),
            )
            .await?;
            raw.extend(later);
        }
        let more = raw.len() > limit;
        raw.truncate(limit);
        let hashed: Vec<(Candidate, Option<String>)> = raw
            .into_iter()
            .map(|c| {
                let hash = email_hmac(&c.email, Some(pepper));
                (c, hash)
            })
            .collect();
        let next = if more {
            hashed
                .last()
                .map(|(c, h)| {
                    Cursor {
                        e: "person_email_keys".into(),
                        t: c.t,
                        k: (h.clone().unwrap_or_default(), String::new()),
                    }
                    .encode()
                })
                .transpose()?
        } else {
            None
        };
        let named: Vec<(&Candidate, &str)> = hashed
            .iter()
            .filter_map(|(c, h)| h.as_deref().map(|h| (c, h)))
            .collect();
        let companies = person_companies(&mut tx, &named).await?;
        let rows = named
            .iter()
            .map(|(c, hash)| PersonKeyRow {
                email_hmac: (*hash).to_owned(),
                company_id: companies.get(&c.email).copied(),
                person_id: c.person_id,
                person_key: key(c.number, 'P'),
                removed: c.removed,
            })
            .collect();
        Ok(ExportBatch { rows, next })
    }

    async fn company_firmographics(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<FirmographicsRow>, CrmError> {
        let mut tx = self.begin().await?;
        // Without `since`, only companies that hold a value have a row. With it, a changed
        // company without values yields a removed row: a cleared value leaves no trace but the
        // company's change time (provenance::forget deletes its field_source row).
        let inner = format!(
            "SELECT c.id, c.custom, {GONE} AS removed, \
                    greatest(c.updated_at, coalesce(fs.applied_at, c.updated_at)) AS t, \
                    fs.source_kind, coalesce(fs.observed_at, fs.applied_at) AS observed_at, \
                    c.id::text AS k1, ''::text AS k2 \
             FROM crm.company c LEFT JOIN LATERAL ( \
                 SELECT source_kind, observed_at, applied_at FROM crm.field_source \
                 WHERE entity_id = c.id AND field_key = ANY(ARRAY['{}']) \
                 ORDER BY applied_at DESC LIMIT 1) fs ON true \
             WHERE c.custom ?| ARRAY['{}'] OR {} ",
            FIRMOGRAPHIC_SOURCES.join("','"),
            FIRMOGRAPHIC_KEYS.join("','"),
            if since.is_some() { "true" } else { "false" },
        );
        let (rows, next) = fetch(&mut tx, "company_firmographics", &inner, since, &page).await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            let custom: Value = r.try_get("custom").map_err(unavailable)?;
            let org_size = int_of(&custom, "org_size");
            let industry = text_of(&custom, "industry");
            let hq_country = text_of(&custom, "hq_country");
            let founded_year = int_of(&custom, "founded_year").and_then(|y| i32::try_from(y).ok());
            let any = org_size.is_some()
                || industry.is_some()
                || hq_country.is_some()
                || founded_year.is_some();
            let gone: bool = r.try_get("removed").map_err(unavailable)?;
            if !any && since.is_none() {
                continue;
            }
            let source: Option<String> = r.try_get("source_kind").map_err(unavailable)?;
            out.push(FirmographicsRow {
                company_id: r.try_get("id").map_err(unavailable)?,
                org_size,
                employee_range: employee_range(org_size).map(str::to_owned),
                industry,
                hq_country,
                founded_year,
                source_kind: source.as_deref().and_then(SourceKind::parse),
                observed_at: r.try_get("observed_at").map_err(unavailable)?,
                removed: gone || !any,
            });
        }
        Ok(ExportBatch { rows: out, next })
    }
}

/// One address row with its person.
struct Candidate {
    email: String,
    person_id: Uuid,
    number: i64,
    removed: bool,
    t: Timestamp,
}

/// Address rows ordered by `(change time, email)`. `from` restricts to the change time of the
/// cursor (`true`) or to strictly later times (`false`).
async fn candidates_query(
    conn: &mut PgConnection,
    since: Option<Timestamp>,
    from: Option<(Timestamp, bool)>,
    limit: Option<i64>,
) -> Result<Vec<Candidate>, CrmError> {
    let (at, exact) = from.map_or((None, false), |(t, exact)| (Some(t), exact));
    let rows = sqlx::query(
        "SELECT e.email, p.id AS person_id, p.number, \
                (p.status <> 'active' OR p.deleted_at IS NOT NULL) AS removed, \
                greatest(p.updated_at, e.created_at) AS t \
         FROM crm.person_email e JOIN crm.person p ON p.id = e.person_id \
         WHERE ($1::timestamptz IS NULL OR greatest(p.updated_at, e.created_at) >= $1) \
           AND ($2::timestamptz IS NULL \
                OR (CASE WHEN $3 THEN greatest(p.updated_at, e.created_at) = $2 \
                         ELSE greatest(p.updated_at, e.created_at) > $2 END)) \
         ORDER BY t, e.email LIMIT $4",
    )
    .bind(since)
    .bind(at)
    .bind(exact)
    .bind(limit.unwrap_or(i64::MAX))
    .fetch_all(conn)
    .await
    .map_err(unavailable)?;
    rows.iter()
        .map(|r| {
            Ok(Candidate {
                email: r.try_get("email")?,
                person_id: r.try_get("person_id")?,
                number: r.try_get("number")?,
                removed: r.try_get("removed")?,
                t: r.try_get("t")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(unavailable)
}

/// The company of each address: the holder of its registrable domain, else the person's only
/// current affiliation, else none.
async fn person_companies(
    conn: &mut PgConnection,
    rows: &[(&Candidate, &str)],
) -> Result<HashMap<String, Uuid>, CrmError> {
    let people: Vec<Uuid> = rows.iter().map(|(c, _)| c.person_id).collect();
    let mut domain_of: BTreeMap<&str, String> = BTreeMap::new();
    for (c, _) in rows {
        if let Some(domain) = c
            .email
            .rsplit_once('@')
            .and_then(|(_, host)| normalize_domain(host).ok())
        {
            domain_of.insert(&c.email, domain);
        }
    }
    let domains: Vec<&str> = domain_of.values().map(String::as_str).collect();
    let held: HashMap<String, Uuid> = sqlx::query(
        "SELECT d.domain, d.company_id FROM crm.company_domain d \
         JOIN crm.company c ON c.id = d.company_id \
         WHERE d.domain = ANY($1) AND c.deleted_at IS NULL AND c.status <> 'merged'",
    )
    .bind(&domains)
    .fetch_all(&mut *conn)
    .await
    .map_err(unavailable)?
    .iter()
    .map(|r| Ok((r.try_get("domain")?, r.try_get("company_id")?)))
    .collect::<Result<_, sqlx::Error>>()
    .map_err(unavailable)?;
    let only: HashMap<Uuid, Uuid> = sqlx::query(
        "SELECT a.person_id, (array_agg(a.company_id))[1] AS company_id \
         FROM crm.affiliation a JOIN crm.company c ON c.id = a.company_id \
         WHERE a.person_id = ANY($1) AND a.is_current \
           AND c.deleted_at IS NULL AND c.status <> 'merged' \
         GROUP BY a.person_id HAVING count(*) = 1",
    )
    .bind(&people)
    .fetch_all(&mut *conn)
    .await
    .map_err(unavailable)?
    .iter()
    .map(|r| Ok((r.try_get("person_id")?, r.try_get("company_id")?)))
    .collect::<Result<_, sqlx::Error>>()
    .map_err(unavailable)?;
    let mut out = HashMap::new();
    for (c, _) in rows {
        let by_domain = domain_of.get(c.email.as_str()).and_then(|d| held.get(d));
        if let Some(company) = by_domain.or_else(|| only.get(&c.person_id)) {
            out.insert(c.email.clone(), *company);
        }
    }
    Ok(out)
}
