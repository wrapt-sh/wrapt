//! The CRM's current state of an entity, in the Directory's input types (design D4). Readers
//! take a CRM transaction and either one id or a page of ids after a cursor, so the helpers of
//! [`super::mirror`], the back-fill and the drift checker build the same values.

use serde_json::json;
use sqlx::Row;
use sqlx::postgres::PgRow;
use std::collections::BTreeMap;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_directory_api::{
    AccountUpsert, AssertIdentifier, AssertRelation, AssertionMethod, IdentifierKind,
    OrganizationStatus, OrganizationUpsert, PersonStatus, PersonUpsert, RelationKind,
    StandardColumns, Visibility,
};

use crate::service::{Failure, unavailable};

/// The data class an email address carries when its person's row names none.
const PII: &str = "crm.pii";

/// Which entities a reader returns.
#[derive(Debug, Clone)]
pub(crate) enum Select {
    /// One entity by id.
    One(Uuid),
    /// These entities (the drift checker's recheck).
    Many(Vec<Uuid>),
    /// Up to `limit` entities with an id above `after`, in id order (the back-fill and the drift
    /// checker page through the CRM this way).
    After { after: Option<Uuid>, limit: i64 },
    /// Like `After`, for the back-fill: the rows are locked `FOR UPDATE SKIP LOCKED` until the
    /// transaction ends, so no live writer changes a row between its read and the copy; a row a
    /// live writer holds is left out (that writer mirrors it itself).
    LockedAfter { after: Option<Uuid>, limit: i64 },
}

/// A person with the values and relations the CRM asserts for them.
#[derive(Debug, Clone)]
pub(crate) struct PersonSnapshot {
    pub(crate) upsert: PersonUpsert,
    pub(crate) emails: Vec<AssertIdentifier>,
    pub(crate) works_at: Vec<AssertRelation>,
}

/// A company with its domains and its account links.
#[derive(Debug, Clone)]
pub(crate) struct CompanySnapshot {
    pub(crate) upsert: OrganizationUpsert,
    pub(crate) domains: Vec<AssertIdentifier>,
    pub(crate) accounts: Vec<AccountLink>,
}

/// One row of `crm.company_account`: the account, and the `billed_as` relation to assert when
/// the link is current.
#[derive(Debug, Clone)]
pub(crate) struct AccountLink {
    pub(crate) account: AccountUpsert,
    pub(crate) linked: bool,
    pub(crate) method: AssertionMethod,
    pub(crate) since: Timestamp,
    /// When the link row last changed (when an unlinked link ended).
    pub(crate) changed: Timestamp,
}

/// A row the CRM has not adopted (`origin = 'directory'`, written by the Directory for another
/// plugin, DR5b) is the Directory's: the CRM's mirror, back-fill and drift checker never read it,
/// so they assert no `crm` source for it. Adoption gives it a regular origin first.
const ADOPTED: &str = "origin <> 'directory'";

const STANDARD: &str = "id, number, project_id, version, visibility, acl_principals, data_class, \
     created_at, updated_at, created_by, updated_by, created_via, updated_via, archived_at, \
     deleted_at, status, merged_into_id";

fn standard(row: &PgRow) -> Result<StandardColumns, Failure> {
    let visibility: String = row.try_get("visibility")?;
    Ok(StandardColumns {
        version: row.try_get::<wrapt_core::Version, _>("version")?.get(),
        visibility: Visibility::parse(&visibility).ok_or_else(|| unavailable("visibility"))?,
        acl_principals: row.try_get("acl_principals")?,
        data_class: row.try_get("data_class")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        created_by: row.try_get("created_by")?,
        updated_by: row.try_get("updated_by")?,
        created_via: row.try_get("created_via")?,
        updated_via: row.try_get("updated_via")?,
        archived_at: row.try_get("archived_at")?,
        deleted_at: row.try_get("deleted_at")?,
    })
}

fn person_of(row: &PgRow) -> Result<PersonUpsert, Failure> {
    let standard = standard(row)?;
    let crm_status: String = row.try_get("status")?;
    let status = match crm_status.as_str() {
        "erased" => PersonStatus::Erased,
        "merged" => PersonStatus::Merged,
        "active" if standard.deleted_at.is_some() => PersonStatus::Trashed,
        "active" => PersonStatus::Active,
        _ => return Err(unavailable("person status").into()),
    };
    let full_name: Option<String> = row.try_get("full_name")?;
    Ok(PersonUpsert {
        id: row.try_get("id")?,
        number: row.try_get("number")?,
        project_id: row.try_get("project_id")?,
        standard,
        display_name: full_name
            .filter(|n| !n.is_empty())
            .filter(|_| status != PersonStatus::Erased),
        status,
        merged_into: row.try_get("merged_into_id")?,
    })
}

fn company_of(row: &PgRow) -> Result<OrganizationUpsert, Failure> {
    let standard = standard(row)?;
    let crm_status: String = row.try_get("status")?;
    let trashed = standard.deleted_at.is_some();
    let status = match crm_status.as_str() {
        "merged" => OrganizationStatus::Merged,
        "erased" => OrganizationStatus::Erased,
        "active" | "hidden" if trashed => OrganizationStatus::Trashed,
        "active" => OrganizationStatus::Active,
        "hidden" => OrganizationStatus::Hidden,
        _ => return Err(unavailable("company status").into()),
    };
    Ok(OrganizationUpsert {
        id: row.try_get("id")?,
        number: row.try_get("number")?,
        project_id: row.try_get("project_id")?,
        standard,
        name: row.try_get("name")?,
        website: row.try_get("website")?,
        status,
        merged_into: row.try_get("merged_into_id")?,
    })
}

/// The person rows the selection names, without their emails and affiliations (the chain of a
/// merged person is mirrored from these).
pub(crate) async fn person_rows(tx: &mut Tx, select: Select) -> Result<Vec<PersonUpsert>, Failure> {
    let rows = match select {
        Select::One(id) => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {STANDARD}, full_name FROM crm.person WHERE id = $1 AND {ADOPTED}"
            )))
            .bind(id)
            .fetch_all(&mut **tx)
            .await?
        }
        Select::Many(ids) => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {STANDARD}, full_name FROM crm.person \
                 WHERE id = ANY($1) AND {ADOPTED} ORDER BY id"
            )))
            .bind(ids)
            .fetch_all(&mut **tx)
            .await?
        }
        Select::After { after, limit } => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {STANDARD}, full_name FROM crm.person \
                 WHERE {ADOPTED} AND ($1::uuid IS NULL OR id > $1) ORDER BY id LIMIT $2"
            )))
            .bind(after)
            .bind(limit)
            .fetch_all(&mut **tx)
            .await?
        }
        Select::LockedAfter { after, limit } => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {STANDARD}, full_name FROM crm.person \
                 WHERE {ADOPTED} AND ($1::uuid IS NULL OR id > $1) ORDER BY id LIMIT $2 \
                 FOR UPDATE SKIP LOCKED"
            )))
            .bind(after)
            .bind(limit)
            .fetch_all(&mut **tx)
            .await?
        }
    };
    rows.iter().map(person_of).collect()
}

/// The company rows the selection names, without their domains and links.
pub(crate) async fn company_rows(
    tx: &mut Tx,
    select: Select,
) -> Result<Vec<OrganizationUpsert>, Failure> {
    let rows = match select {
        Select::One(id) => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {STANDARD}, name, website FROM crm.company WHERE id = $1 AND {ADOPTED}"
            )))
            .bind(id)
            .fetch_all(&mut **tx)
            .await?
        }
        Select::Many(ids) => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {STANDARD}, name, website FROM crm.company \
                 WHERE id = ANY($1) AND {ADOPTED} ORDER BY id"
            )))
            .bind(ids)
            .fetch_all(&mut **tx)
            .await?
        }
        Select::After { after, limit } => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {STANDARD}, name, website FROM crm.company \
                 WHERE {ADOPTED} AND ($1::uuid IS NULL OR id > $1) ORDER BY id LIMIT $2"
            )))
            .bind(after)
            .bind(limit)
            .fetch_all(&mut **tx)
            .await?
        }
        Select::LockedAfter { after, limit } => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT {STANDARD}, name, website FROM crm.company \
                 WHERE {ADOPTED} AND ($1::uuid IS NULL OR id > $1) ORDER BY id LIMIT $2 \
                 FOR UPDATE SKIP LOCKED"
            )))
            .bind(after)
            .bind(limit)
            .fetch_all(&mut **tx)
            .await?
        }
    };
    rows.iter().map(company_of).collect()
}

/// People with their emails and current affiliations.
pub(crate) async fn people(tx: &mut Tx, select: Select) -> Result<Vec<PersonSnapshot>, Failure> {
    let rows = person_rows(tx, select).await?;
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let mut emails: BTreeMap<Uuid, Vec<AssertIdentifier>> = BTreeMap::new();
    for row in sqlx::query(
        "SELECT person_id, project_id, email, match_key, is_primary, source \
         FROM crm.person_email WHERE person_id = ANY($1) ORDER BY person_id, email",
    )
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?
    {
        let person: Uuid = row.try_get("person_id")?;
        let source: String = row.try_get("source")?;
        let owner = rows.iter().find(|r| r.id == person);
        emails.entry(person).or_default().push(AssertIdentifier {
            project_id: row.try_get("project_id")?,
            entity_id: person,
            kind: IdentifierKind::Email,
            value: row.try_get("email")?,
            match_key: Some(row.try_get("match_key")?),
            is_primary: row.try_get("is_primary")?,
            method: if source == "form" {
                AssertionMethod::Form
            } else {
                AssertionMethod::Manual
            },
            confidence: None,
            evidence: json!({"source": source}),
            data_class: owner
                .and_then(|o| o.standard.data_class.clone())
                .or_else(|| Some(PII.to_owned())),
        });
    }
    let mut works: BTreeMap<Uuid, Vec<AssertRelation>> = BTreeMap::new();
    for row in sqlx::query(
        "SELECT a.person_id, a.company_id, a.source, a.created_at, pe.project_id, pe.data_class \
         FROM crm.affiliation a JOIN crm.person pe ON pe.id = a.person_id \
         WHERE a.person_id = ANY($1) AND a.is_current ORDER BY a.person_id, a.company_id",
    )
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?
    {
        let person: Uuid = row.try_get("person_id")?;
        let source: String = row.try_get("source")?;
        works.entry(person).or_default().push(AssertRelation {
            project_id: row.try_get("project_id")?,
            kind: RelationKind::WorksAt,
            from_id: person,
            to_id: row.try_get("company_id")?,
            method: if source == "manual" {
                AssertionMethod::Manual
            } else {
                AssertionMethod::DomainExact
            },
            confidence: None,
            evidence: json!({"source": source}),
            data_class: row.try_get("data_class")?,
            valid_from: Some(row.try_get("created_at")?),
        });
    }
    Ok(rows
        .into_iter()
        .map(|upsert| PersonSnapshot {
            emails: emails.remove(&upsert.id).unwrap_or_default(),
            works_at: works.remove(&upsert.id).unwrap_or_default(),
            upsert,
        })
        .collect())
}

/// Companies with their domains and account links.
pub(crate) async fn companies(
    tx: &mut Tx,
    select: Select,
) -> Result<Vec<CompanySnapshot>, Failure> {
    let rows = company_rows(tx, select).await?;
    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let mut domains: BTreeMap<Uuid, Vec<AssertIdentifier>> = BTreeMap::new();
    for row in sqlx::query(
        "SELECT company_id, project_id, domain, is_primary, source \
         FROM crm.company_domain WHERE company_id = ANY($1) ORDER BY company_id, domain",
    )
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?
    {
        let company: Uuid = row.try_get("company_id")?;
        let source: String = row.try_get("source")?;
        domains.entry(company).or_default().push(AssertIdentifier {
            project_id: row.try_get("project_id")?,
            entity_id: company,
            kind: IdentifierKind::Domain,
            value: row.try_get("domain")?,
            match_key: None,
            is_primary: row.try_get("is_primary")?,
            method: AssertionMethod::Manual,
            confidence: None,
            evidence: json!({"source": source}),
            data_class: rows
                .iter()
                .find(|r| r.id == company)
                .and_then(|o| o.standard.data_class.clone()),
        });
    }
    let mut accounts: BTreeMap<Uuid, Vec<AccountLink>> = BTreeMap::new();
    for row in sqlx::query(
        "SELECT ca.company_id, ca.namespace, ca.account_id, ca.link_source, ca.status, \
                ca.linked_at, ca.updated_at, pa.name \
         FROM crm.company_account ca \
         LEFT JOIN crm.product_account pa \
           ON pa.namespace = ca.namespace AND pa.account_id = ca.account_id \
         WHERE ca.company_id = ANY($1) ORDER BY ca.company_id, ca.namespace, ca.account_id",
    )
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?
    {
        let company: Uuid = row.try_get("company_id")?;
        let link_source: String = row.try_get("link_source")?;
        let status: String = row.try_get("status")?;
        accounts.entry(company).or_default().push(AccountLink {
            account: AccountUpsert {
                project_id: None,
                namespace: row.try_get("namespace")?,
                account_id: row.try_get("account_id")?,
                name: row.try_get("name")?,
            },
            linked: status == "linked",
            method: if link_source == "manual" {
                AssertionMethod::Manual
            } else {
                AssertionMethod::ProductTrait
            },
            since: row.try_get("linked_at")?,
            changed: row.try_get("updated_at")?,
        });
    }
    Ok(rows
        .into_iter()
        .map(|upsert| CompanySnapshot {
            domains: domains.remove(&upsert.id).unwrap_or_default(),
            accounts: accounts.remove(&upsert.id).unwrap_or_default(),
            upsert,
        })
        .collect())
}

/// Product accounts: one by `(namespace, account_id)`, or a page after a cursor.
#[derive(Debug, Clone)]
pub(crate) enum AccountSelect {
    One {
        namespace: String,
        account_id: String,
    },
    After {
        after: Option<(String, String)>,
        limit: i64,
    },
    /// A page for the back-fill, locked `FOR UPDATE SKIP LOCKED` (see [`Select::LockedAfter`]).
    LockedAfter {
        after: Option<(String, String)>,
        limit: i64,
    },
}

/// The product accounts the selection names.
pub(crate) async fn accounts(
    tx: &mut Tx,
    select: AccountSelect,
) -> Result<Vec<AccountUpsert>, Failure> {
    let rows = match select {
        AccountSelect::One {
            namespace,
            account_id,
        } => {
            sqlx::query(
                "SELECT namespace, account_id, name FROM crm.product_account \
                 WHERE namespace = $1 AND account_id = $2",
            )
            .bind(namespace)
            .bind(account_id)
            .fetch_all(&mut **tx)
            .await?
        }
        AccountSelect::After { after, limit } => {
            let (namespace, account_id) = after.unzip();
            sqlx::query(
                "SELECT namespace, account_id, name FROM crm.product_account \
                 WHERE $1::text IS NULL OR (namespace, account_id) > ($1, $2) \
                 ORDER BY namespace, account_id LIMIT $3",
            )
            .bind(namespace)
            .bind(account_id)
            .bind(limit)
            .fetch_all(&mut **tx)
            .await?
        }
        AccountSelect::LockedAfter { after, limit } => {
            let (namespace, account_id) = after.unzip();
            sqlx::query(
                "SELECT namespace, account_id, name FROM crm.product_account \
                 WHERE $1::text IS NULL OR (namespace, account_id) > ($1, $2) \
                 ORDER BY namespace, account_id LIMIT $3 FOR UPDATE SKIP LOCKED",
            )
            .bind(namespace)
            .bind(account_id)
            .bind(limit)
            .fetch_all(&mut **tx)
            .await?
        }
    };
    rows.iter()
        .map(|row| {
            Ok(AccountUpsert {
                project_id: None,
                namespace: row.try_get("namespace")?,
                account_id: row.try_get("account_id")?,
                name: row.try_get("name")?,
            })
        })
        .collect()
}
