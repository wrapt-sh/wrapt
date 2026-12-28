//! The reverse dual-write (ADR-0126 section 15, DR5b design D4): TEMPORARY, removed in DR7a.
//!
//! Release R2 makes the Directory the writer of people created by a plugin other than the CRM
//! (Web forms, Campaigns, Meetings). The previous release (R1, the rollback floor) still reads the
//! legacy CRM base rows, so the Directory writes them too, in the same transaction, through the
//! temporary grants of the CRM's `directory_reverse_write_grants` migration. A person written
//! here has `origin = 'directory'`: the CRM has not adopted it, its tolerant reads hide it, and
//! its adoption (`crm.directory_adopt`) gives it a regular origin. The shapes equal the
//! unadopted rows of `crates/apps/app/tests/fixtures/r2_shape.sql` part 2.
//!
//! This is the only file of the Directory that touches `crm.*` (the `xtask` literal-SQL rule has
//! an exception for it). It writes base rows only (`person`, `person_email`, `affiliation`, and
//! `company` with its `company_domain` for an organization a creation source made), never a CRM
//! facet (deal, owner, next action, timeline). It deletes only unadopted rows
//! (`origin = 'directory'`): those of a record it is purging, and the address and the affiliation
//! that ended with the statement of a creation source. An existing row stays as it is.

use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;
use wrapt_core::Timestamp;

/// The `origin` of a legacy row the CRM has not adopted (the CRM's `repo::UNADOPTED_ORIGIN`).
pub(crate) const UNADOPTED: &str = "directory";

/// The base fields of a person or a company the Directory writes for the CRM's tables.
pub(crate) struct LegacyBase<'a> {
    pub(crate) id: Uuid,
    pub(crate) number: i64,
    pub(crate) project: Uuid,
    pub(crate) name: &'a str,
    pub(crate) actor: Uuid,
    pub(crate) via: &'a Value,
    pub(crate) at: Timestamp,
}

/// The legacy `origin` of a person, `None` when the CRM table has no row for it.
pub(crate) async fn person_origin(
    c: &mut PgConnection,
    id: Uuid,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT origin FROM crm.person WHERE id = $1")
        .bind(id)
        .fetch_optional(c)
        .await
}

/// Writes the legacy base row of a person, unadopted. Does nothing when the row exists.
pub(crate) async fn write_person(
    c: &mut PgConnection,
    p: &LegacyBase<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO crm.person (id, number, project_id, created_at, updated_at, created_by, \
         updated_by, created_via, updated_via, full_name, origin, last_seen_at) \
         VALUES ($1, $2, $3, $4, $4, $5, $5, $6, $6, $7, $8, $4) ON CONFLICT (id) DO NOTHING",
    )
    .bind(p.id)
    .bind(p.number)
    .bind(p.project)
    .bind(p.at)
    .bind(p.actor)
    .bind(p.via)
    .bind(p.name)
    .bind(UNADOPTED)
    .execute(c)
    .await?;
    Ok(())
}

/// Writes the legacy address row of a person: `email` and `match_key` exactly as the CRM
/// computes them (`wrapt-identifiers`), source `directory`. Does nothing when the address exists;
/// answers whether it wrote the row.
pub(crate) async fn write_email(
    c: &mut PgConnection,
    person: Uuid,
    project: Uuid,
    email: &str,
    match_key: &str,
    primary: bool,
    at: Timestamp,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO crm.person_email (email, match_key, person_id, is_primary, source, created_at, \
         project_id) VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT DO NOTHING",
    )
    .bind(email)
    .bind(match_key)
    .bind(person)
    .bind(primary)
    .bind(UNADOPTED)
    .bind(at)
    .bind(project)
    .execute(c)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Whether a legacy address row holds `email` in `project`, whoever its person is (the CRM's
/// uniqueness is on the address, so a trashed person keeps it).
pub(crate) async fn email_held(
    c: &mut PgConnection,
    project: Uuid,
    email: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM crm.person_email WHERE project_id = $1 AND email = $2)",
    )
    .bind(project)
    .bind(email)
    .fetch_one(c)
    .await
}

/// Writes the legacy current affiliation of a person with an organization, source `directory`.
/// Does nothing when the pair has a row (current or former: affiliations are never ended or
/// reopened automatically) or when the CRM has no company row for the organization.
pub(crate) async fn write_affiliation(
    c: &mut PgConnection,
    person: Uuid,
    organization: Uuid,
    at: Timestamp,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO crm.affiliation (person_id, company_id, title, is_current, \
         is_primary_contact, source, created_at) \
         SELECT $1, id, NULL, true, false, $3, $4 FROM crm.company WHERE id = $2 \
         ON CONFLICT DO NOTHING",
    )
    .bind(person)
    .bind(organization)
    .bind(UNADOPTED)
    .bind(at)
    .execute(c)
    .await?;
    Ok(())
}

/// Deletes the legacy copy of an address the Directory holds no more, of a person the CRM has not
/// adopted. An adopted person's address is the CRM's.
pub(crate) async fn forget_email(
    c: &mut PgConnection,
    project: Uuid,
    email: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM crm.person_email e USING crm.person p \
         WHERE e.person_id = p.id AND e.project_id = $1 AND e.email = $2 AND p.origin = $3 \
           AND NOT EXISTS (SELECT 1 FROM directory.identifier i WHERE i.project_id = $1 \
             AND i.kind = 'email' AND i.value_norm = $2 AND i.valid_to IS NULL)",
    )
    .bind(project)
    .bind(email)
    .bind(UNADOPTED)
    .execute(c)
    .await?;
    Ok(())
}

/// Deletes the legacy copy of where a person the CRM has not adopted works.
pub(crate) async fn forget_affiliation(
    c: &mut PgConnection,
    person: Uuid,
    organization: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM crm.affiliation a USING crm.person p \
         WHERE a.person_id = p.id AND p.id = $1 AND a.company_id = $2 AND p.origin = $3 \
           AND a.source = $3",
    )
    .bind(person)
    .bind(organization)
    .bind(UNADOPTED)
    .execute(c)
    .await?;
    Ok(())
}

/// Whether a legacy row holds `domain` in `project`, whatever the state of its company.
pub(crate) async fn domain_held(
    c: &mut PgConnection,
    project: Uuid,
    domain: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM crm.company_domain WHERE project_id = $1 AND domain = $2)",
    )
    .bind(project)
    .bind(domain)
    .fetch_one(c)
    .await
}

/// Writes the legacy rows of a new organization, unadopted: the company and its one domain. A
/// domain another writer took since the caller looked is an error, and the caller's transaction
/// rolls back.
pub(crate) async fn write_company(
    c: &mut PgConnection,
    o: &LegacyBase<'_>,
    domain: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO crm.company (id, number, project_id, created_at, updated_at, created_by, \
         updated_by, created_via, updated_via, name, origin) \
         VALUES ($1, $2, $3, $4, $4, $5, $5, $6, $6, $7, $8)",
    )
    .bind(o.id)
    .bind(o.number)
    .bind(o.project)
    .bind(o.at)
    .bind(o.actor)
    .bind(o.via)
    .bind(o.name)
    .bind(UNADOPTED)
    .execute(&mut *c)
    .await?;
    sqlx::query(
        "INSERT INTO crm.company_domain (domain, company_id, is_primary, source, created_at, \
         project_id) VALUES ($1, $2, true, $3, $4, $5)",
    )
    .bind(domain)
    .bind(o.id)
    .bind(UNADOPTED)
    .bind(o.at)
    .bind(o.project)
    .execute(c)
    .await?;
    Ok(())
}

/// Deletes the legacy rows the Directory wrote for records it is deleting (a purge left them with
/// no source): the unadopted people and companies with their addresses, domains and
/// affiliations. A row with another origin is the CRM's (adopted) and stays.
pub(crate) async fn delete_unadopted(
    c: &mut PgConnection,
    ids: &[Uuid],
) -> Result<(), sqlx::Error> {
    for sql in [
        "DELETE FROM crm.person_email e USING crm.person p \
         WHERE e.person_id = p.id AND p.id = ANY($1) AND p.origin = $2",
        "DELETE FROM crm.affiliation a USING crm.person p \
         WHERE a.person_id = p.id AND p.id = ANY($1) AND p.origin = $2",
        "DELETE FROM crm.person WHERE id = ANY($1) AND origin = $2",
        "DELETE FROM crm.company_domain d USING crm.company c \
         WHERE d.company_id = c.id AND c.id = ANY($1) AND c.origin = $2",
        "DELETE FROM crm.company WHERE id = ANY($1) AND origin = $2",
    ] {
        sqlx::query(sql)
            .bind(ids)
            .bind(UNADOPTED)
            .execute(&mut *c)
            .await?;
    }
    Ok(())
}
