//! System-only exports of the Directory's base rows for the Analytics sync (ADR-0126 section 14,
//! plan DR4 task 6): the same tables, keysets, cursors and page sizes as the CRM's
//! `CrmExports`, over the Directory's tables. One statement per export orders by
//! `(change time, unique key)`; the cursor carries the last row's pair, so a page boundary
//! between rows with the same change time loses and repeats nothing.
//!
//! Change times: domains `greatest(identifier.valid_from, organization.updated_at)`; accounts
//! `greatest(link change, organization.updated_at)` where the link change is the time the
//! account's current `billed_as` relation began or its last one ended; redirects and companies
//! `organization.updated_at`; person keys `greatest(person.updated_at, identifier.valid_from)`.
//! `updated_at` is the CRM's own copied standard column, so it equals the CRM export's time.
//!
//! A record that only a creation source made is in none of them until a plugin creates it by its
//! own rules: reports name the companies and people the CRM would show.
//!
//! Closed identifiers (a released domain, a replaced address) are returned as `removed` rows
//! only when `since` is given, at their `valid_to`, and only when no current identifier holds
//! the same value (a value that moved to another owner is that owner's row): a superset of the
//! CRM's incremental export, which cannot name a deleted row. A full export never has them.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, Row, postgres::PgRow};
use uuid::Uuid;
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_directory_api::{
    AccountCompanyRow, CompanyBaseRow, CompanyDomainRow, DirectoryError, DirectoryExports,
    ExportBatch, ExportCompanyStatus, ExportPage, MAX_EXPORT_PAGE, PersonKeyRow,
    ProjectCompanyDomainRow, RedirectRow,
};
use wrapt_identifiers::{email_hmac, normalize_domain};

use crate::SCHEMA;

use crate::creation::source_made;

/// A trashed or merged organization.
const GONE: &str = "(o.deleted_at IS NOT NULL OR o.status = 'merged')";

/// The Directory's exports over the Directory tables.
pub struct DirectoryExporter {
    db: Db,
    clock: Arc<dyn Clock>,
    pepper: Option<Vec<u8>>,
}

impl std::fmt::Debug for DirectoryExporter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryExporter").finish_non_exhaustive()
    }
}

impl DirectoryExporter {
    /// The exports over the platform's database handle. `pepper` is `[analytics] email_pepper`;
    /// without one `person_email_keys` is empty.
    #[must_use]
    pub fn build(
        db: Db,
        clock: Arc<dyn Clock>,
        pepper: Option<Vec<u8>>,
    ) -> Arc<dyn DirectoryExports> {
        Arc::new(Self {
            db,
            clock,
            pepper: pepper.filter(|p| !p.is_empty()),
        })
    }

    async fn begin(&self) -> Result<Tx, DirectoryError> {
        let cx = Ctx::system("directory.exports", Arc::clone(&self.clock));
        let mut tx = Tx::begin(&self.db, SCHEMA, &cx)
            .await
            .map_err(|e| db_failure(&e))?;
        // A sync that reads after the purge set the fence must not export rows the purge is
        // deleting (it would recreate Analytics' copies after their cleanup). Read the fence
        // `FOR SHARE`, so a purge that sets it waits for this page.
        let fenced: Option<bool> = sqlx::query_scalar(
            "SELECT purging_since IS NOT NULL FROM directory.purge_fence WHERE id FOR SHARE",
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(failure)?;
        if fenced == Some(true) {
            return Err(DirectoryError::Fenced);
        }
        Ok(tx)
    }
}

fn db_failure(error: &wrapt_db::DbError) -> DirectoryError {
    crate::writes::db_error(error)
}

fn failure(error: sqlx::Error) -> DirectoryError {
    db_failure(&wrapt_db::DbError::from_sqlx(error))
}

fn corrupt(what: &str) -> DirectoryError {
    DirectoryError::Internal(format!("stored {what}"))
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
    fn encode(&self) -> Result<String, DirectoryError> {
        let json = serde_json::to_vec(self).map_err(|_| corrupt("cursor"))?;
        let mut out = String::with_capacity(json.len() * 2);
        for b in json {
            let _ = write!(out, "{b:02x}");
        }
        Ok(out)
    }

    fn decode(export: &str, text: &str) -> Result<Self, DirectoryError> {
        let bad = || DirectoryError::Invalid("the cursor is not valid for this export".to_owned());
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

fn cursor_of(export: &str, page: &ExportPage) -> Result<Option<Cursor>, DirectoryError> {
    page.cursor
        .as_deref()
        .map(|c| Cursor::decode(export, c))
        .transpose()
}

/// Reads one page of `inner`, a statement that selects its columns plus `t` (change time) and
/// `k1`, `k2` (text key parts), ordered and cut by keyset. `$1` (the `since` bound) is also
/// available to `inner`. Returns the raw rows (at most the limit) and the next cursor.
async fn fetch(
    conn: &mut PgConnection,
    export: &str,
    inner: &str,
    since: Option<Timestamp>,
    page: &ExportPage,
) -> Result<(Vec<PgRow>, Option<String>), DirectoryError> {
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
        .map_err(failure)?;
    let take = usize::try_from(limit).map_err(|_| corrupt("limit"))?;
    let next = if rows.len() > take {
        rows.truncate(take);
        rows.last().map(|r| next_cursor(export, r)).transpose()?
    } else {
        None
    };
    Ok((rows, next))
}

fn next_cursor(export: &str, row: &PgRow) -> Result<String, DirectoryError> {
    Cursor {
        e: export.to_owned(),
        t: row.try_get("t").map_err(failure)?,
        k: (
            row.try_get("k1").map_err(failure)?,
            row.try_get("k2").map_err(failure)?,
        ),
    }
    .encode()
}

fn key(number: i64, prefix: char) -> String {
    format!("{prefix}-{number}")
}

/// The domain identifiers: current ones, and with `$1` the released ones that no current
/// identifier holds again.
fn domain_rows() -> String {
    let made = source_made("o");
    format!(
        "SELECT i.value_norm AS domain, i.entity_id AS company_id, o.number, \
                i.project_id AS project_id, {GONE} AS removed, \
                greatest(i.valid_from, o.updated_at) AS t, i.value_norm AS k1, \
                i.project_id::text || ':' || i.id::text AS k2 \
         FROM directory.identifier i JOIN directory.organization o ON o.id = i.entity_id \
         WHERE i.kind = 'domain' AND i.valid_to IS NULL AND NOT {made} \
         UNION ALL \
         SELECT i.value_norm, i.entity_id, o.number, i.project_id, true, \
                i.valid_to, i.value_norm, i.project_id::text || ':' || i.id::text \
         FROM directory.identifier i JOIN directory.organization o ON o.id = i.entity_id \
         WHERE i.kind = 'domain' AND i.valid_to IS NOT NULL AND $1::timestamptz IS NOT NULL \
           AND NOT {made} \
           AND NOT EXISTS (SELECT 1 FROM directory.identifier c WHERE c.kind = 'domain' \
                           AND c.project_id = i.project_id AND c.value_norm = i.value_norm \
                           AND c.valid_to IS NULL)"
    )
}

fn export_status(status: &str) -> Result<ExportCompanyStatus, DirectoryError> {
    // A trashed organization reads as live (with `removed`): the CRM keeps its status. An
    // erased one has no CRM equivalent and reads as hidden.
    match status {
        "active" | "trashed" => Ok(ExportCompanyStatus::Active),
        "hidden" | "erased" => Ok(ExportCompanyStatus::Hidden),
        "merged" => Ok(ExportCompanyStatus::Merged),
        _ => Err(corrupt("organization status")),
    }
}

#[async_trait]
impl DirectoryExports for DirectoryExporter {
    async fn company_domains(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<CompanyDomainRow>, DirectoryError> {
        let mut tx = self.begin().await?;
        let (rows, next) = fetch(&mut tx, "company_domains", &domain_rows(), since, &page).await?;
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
            .map_err(failure)?;
        Ok(ExportBatch { rows, next })
    }

    async fn company_domains_by_project(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<ProjectCompanyDomainRow>, DirectoryError> {
        let mut tx = self.begin().await?;
        let (rows, next) = fetch(
            &mut tx,
            "company_domains_by_project",
            &domain_rows(),
            since,
            &page,
        )
        .await?;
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
            .map_err(failure)?;
        Ok(ExportBatch { rows, next })
    }

    async fn account_companies(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<AccountCompanyRow>, DirectoryError> {
        let mut tx = self.begin().await?;
        // One row per account, like the CRM's `(namespace, account_id)` key: its current link,
        // else its latest closed one (the account is unlinked). The account id is the external
        // key without its `<namespace>:` prefix.
        let inner = format!(
            "WITH link AS ( \
                 SELECT DISTINCT ON (a.id) a.namespace, \
                        substr(a.external_key, char_length(a.namespace) + 2) AS account_id, \
                        r.from_id AS company_id, (r.valid_to IS NOT NULL) AS closed, \
                        coalesce(r.valid_to, r.valid_from) AS changed \
                 FROM directory.relation r JOIN directory.account a ON a.id = r.to_id \
                 WHERE r.kind = 'billed_as' \
                 ORDER BY a.id, (r.valid_to IS NULL) DESC, r.valid_to DESC NULLS FIRST, \
                          r.valid_from DESC, r.id) \
             SELECT l.namespace, l.account_id, l.company_id, o.number, \
                    (l.closed OR {GONE}) AS removed, \
                    greatest(l.changed, o.updated_at) AS t, \
                    l.namespace AS k1, l.account_id AS k2 \
             FROM link l JOIN directory.organization o ON o.id = l.company_id"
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
            .map_err(failure)?;
        Ok(ExportBatch { rows, next })
    }

    async fn company_redirects(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<RedirectRow>, DirectoryError> {
        let mut tx = self.begin().await?;
        let inner = "SELECT c.id AS from_id, c.number AS from_number, s.id AS to_id, \
                            s.number AS to_number, c.updated_at AS t, c.id::text AS k1, ''::text AS k2 \
                     FROM directory.organization c \
                     JOIN directory.organization s ON s.id = c.merged_into \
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
            .map_err(failure)?;
        Ok(ExportBatch { rows, next })
    }

    async fn companies(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<CompanyBaseRow>, DirectoryError> {
        let mut tx = self.begin().await?;
        let inner = format!(
            "SELECT o.id, o.number, o.name, o.status, {GONE} AS removed, \
                    o.updated_at AS t, o.id::text AS k1, ''::text AS k2 \
             FROM directory.organization o WHERE NOT {}",
            source_made("o")
        );
        let (rows, next) = fetch(&mut tx, "companies", &inner, since, &page).await?;
        let rows = rows
            .iter()
            .map(|r| {
                let status: String = r.try_get("status").map_err(failure)?;
                Ok(CompanyBaseRow {
                    id: r.try_get("id").map_err(failure)?,
                    key: key(r.try_get("number").map_err(failure)?, 'C'),
                    name: r.try_get("name").map_err(failure)?,
                    status: export_status(&status)?,
                    removed: r.try_get("removed").map_err(failure)?,
                })
            })
            .collect::<Result<_, DirectoryError>>()?;
        Ok(ExportBatch { rows, next })
    }

    async fn person_email_keys(
        &self,
        since: Option<Timestamp>,
        page: ExportPage,
    ) -> Result<ExportBatch<PersonKeyRow>, DirectoryError> {
        let Some(pepper) = self.pepper.as_deref() else {
            return Ok(ExportBatch {
                rows: Vec::new(),
                next: None,
            });
        };
        let mut tx = self.begin().await?;
        let limit = usize::try_from(limit_of(&page)).map_err(|_| corrupt("limit"))?;
        let after = cursor_of("person_email_keys", &page)?;
        // The HMAC cannot be computed in SQL, so rows are ordered by (change time, email,
        // identifier) and the cursor names the last row by (change time, HMAC): on resume the
        // rows with that change time are read again and everything up to and including the named
        // one is skipped. Should the named row be gone, they are all served again
        // (at-least-once).
        let mut raw: Vec<Candidate> = Vec::new();
        if let Some(cursor) = &after {
            raw = candidates(&mut tx, since, Some((cursor.t, true)), None).await?;
            let named = raw.iter().position(|c| {
                email_hmac(&c.email, Some(pepper)).as_deref() == Some(cursor.k.0.as_str())
            });
            if let Some(pos) = named {
                raw.drain(..=pos);
            }
        }
        if raw.len() <= limit {
            let want = i64::try_from(limit + 1 - raw.len()).map_err(|_| corrupt("limit"))?;
            let later = candidates(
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
                company_id: companies.get(&(c.project, c.email.clone())).copied(),
                person_id: c.person_id,
                person_key: key(c.number, 'P'),
                removed: c.removed,
            })
            .collect();
        Ok(ExportBatch { rows, next })
    }
}

/// One address with its person.
struct Candidate {
    email: String,
    project: Uuid,
    person_id: Uuid,
    number: i64,
    removed: bool,
    t: Timestamp,
}

/// Address rows ordered by `(change time, email, identifier)`: the current identifiers, and with
/// `since` the released ones no current identifier holds again. `from` restricts to the change
/// time of the cursor (`true`) or to strictly later times (`false`).
async fn candidates(
    conn: &mut PgConnection,
    since: Option<Timestamp>,
    from: Option<(Timestamp, bool)>,
    limit: Option<i64>,
) -> Result<Vec<Candidate>, DirectoryError> {
    let (at, exact) = from.map_or((None, false), |(t, exact)| (Some(t), exact));
    let made = source_made("p");
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT * FROM ( \
             SELECT i.value_norm AS email, i.project_id, i.id, p.id AS person_id, p.number, \
                    (p.status <> 'active' OR p.deleted_at IS NOT NULL) AS removed, \
                    greatest(p.updated_at, i.valid_from) AS t \
             FROM directory.identifier i JOIN directory.person p ON p.id = i.entity_id \
             WHERE i.kind = 'email' AND i.valid_to IS NULL AND NOT {made} \
             UNION ALL \
             SELECT i.value_norm, i.project_id, i.id, p.id, p.number, true, i.valid_to \
             FROM directory.identifier i JOIN directory.person p ON p.id = i.entity_id \
             WHERE i.kind = 'email' AND i.valid_to IS NOT NULL AND $1::timestamptz IS NOT NULL \
               AND NOT {made} \
               AND NOT EXISTS (SELECT 1 FROM directory.identifier c WHERE c.kind = 'email' \
                               AND c.project_id = i.project_id AND c.value_norm = i.value_norm \
                               AND c.valid_to IS NULL)) x \
         WHERE ($1::timestamptz IS NULL OR t >= $1) \
           AND ($2::timestamptz IS NULL \
                OR (CASE WHEN $3 THEN t = $2 ELSE t > $2 END)) \
         ORDER BY t, email, id LIMIT $4",
    )))
    .bind(since)
    .bind(at)
    .bind(exact)
    .bind(limit.unwrap_or(i64::MAX))
    .fetch_all(conn)
    .await
    .map_err(failure)?;
    rows.iter()
        .map(|r| {
            Ok(Candidate {
                email: r.try_get("email")?,
                project: r.try_get("project_id")?,
                person_id: r.try_get("person_id")?,
                number: r.try_get("number")?,
                removed: r.try_get("removed")?,
                t: r.try_get("t")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(failure)
}

/// The organization of each address (by project and address): the holder of its registrable
/// domain, else the person's only current affiliation, else none. Trashed and merged
/// organizations never count.
async fn person_companies(
    conn: &mut PgConnection,
    rows: &[(&Candidate, &str)],
) -> Result<HashMap<(Uuid, String), Uuid>, DirectoryError> {
    let people: Vec<Uuid> = rows.iter().map(|(c, _)| c.person_id).collect();
    let mut domain_of: BTreeMap<(Uuid, &str), String> = BTreeMap::new();
    for (c, _) in rows {
        if let Some(domain) = c
            .email
            .rsplit_once('@')
            .and_then(|(_, host)| normalize_domain(host).ok())
        {
            domain_of.insert((c.project, &c.email), domain);
        }
    }
    let domains: Vec<&str> = domain_of.values().map(String::as_str).collect();
    let held: HashMap<(Uuid, String), Uuid> = sqlx::query(
        "SELECT i.project_id, i.value_norm AS domain, i.entity_id AS company_id \
         FROM directory.identifier i JOIN directory.organization o ON o.id = i.entity_id \
         WHERE i.kind = 'domain' AND i.valid_to IS NULL AND i.value_norm = ANY($1) \
           AND o.deleted_at IS NULL AND o.status <> 'merged'",
    )
    .bind(&domains)
    .fetch_all(&mut *conn)
    .await
    .map_err(failure)?
    .iter()
    .map(|r| {
        Ok((
            (r.try_get("project_id")?, r.try_get("domain")?),
            r.try_get("company_id")?,
        ))
    })
    .collect::<Result<_, sqlx::Error>>()
    .map_err(failure)?;
    let only: HashMap<Uuid, Uuid> = sqlx::query(
        "SELECT r.from_id AS person_id, (array_agg(r.to_id))[1] AS company_id \
         FROM directory.relation r JOIN directory.organization o ON o.id = r.to_id \
         WHERE r.kind = 'works_at' AND r.valid_to IS NULL AND r.from_id = ANY($1) \
           AND o.deleted_at IS NULL AND o.status <> 'merged' \
         GROUP BY r.from_id HAVING count(*) = 1",
    )
    .bind(&people)
    .fetch_all(&mut *conn)
    .await
    .map_err(failure)?
    .iter()
    .map(|r| Ok((r.try_get("person_id")?, r.try_get("company_id")?)))
    .collect::<Result<_, sqlx::Error>>()
    .map_err(failure)?;
    let mut out = HashMap::new();
    for (c, _) in rows {
        let by_domain = domain_of
            .get(&(c.project, c.email.as_str()))
            .and_then(|d| held.get(&(c.project, d.clone())));
        if let Some(company) = by_domain.or_else(|| only.get(&c.person_id)) {
            out.insert((c.project, c.email.clone()), *company);
        }
    }
    Ok(out)
}
