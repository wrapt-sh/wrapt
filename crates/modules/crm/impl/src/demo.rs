//! The demo dataset (OS6f, ADR-0120 section 7): three fictional, neutral companies with a deal
//! each and a few contacts, in the first project, tagged in `crm.demo_record`, removable again.
//!
//! The companies have no website and the contacts no email: a domain or an address is unique per
//! project and stays with a trashed record, so a re-apply after removal would collide, and the
//! demo needs no personal data. Nothing here creates a task or a next action.
//!
//! `apply_demo` holds a transaction-scoped advisory lock for the whole run (a second apply waits,
//! finds the tags and skips), creates each missing slug through the service and tags it straight
//! after (a crash between the two leaves an untagged ordinary record, which is never removed). It
//! uses no idempotency keys: the tag table is the guard.
//!
//! `remove_demo` works company by company, each in one fenced transaction that locks the rows. A
//! company is removed (its deals go with it, through the service's own delete) only when it is
//! live and unedited and **everything attached to it is a tagged, unedited demo record**: every
//! live deal and every contact (a contact must belong to no other company). Its contacts are then
//! detached and trashed, the company is trashed at the tagged version, and the tags go. Otherwise
//! the company is kept whole, its tags are dropped (it is an ordinary record now) and the records
//! are reported as kept. A tag left over without its company is kept and dropped.
use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, Version};
use wrapt_crm_api::CrmError;
use wrapt_db::Tx;

use crate::repo::Which;
use crate::service::{Failure, Service, in_tx};
use crate::{CrmDeps, SCHEMA, fence};

/// The advisory lock that serializes the module's demo applies.
const APPLY_LOCK: &str = "crm.demo.apply";

/// What `remove_demo` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DemoRemoval {
    /// Records removed (companies, deals and contacts trashed).
    pub removed: u32,
    /// Tagged records kept (edited, gone, or attached to something a person made or edited).
    pub kept: u32,
}

/// One fixture company: slug, name, the deal's stage and the source text.
struct Company {
    slug: &'static str,
    name: &'static str,
    stage: &'static str,
    source: &'static str,
}

/// One fixture contact: slug, the company's slug, name and role.
struct Contact {
    slug: &'static str,
    company: &'static str,
    name: &'static str,
    title: &'static str,
}

const COMPANIES: [Company; 3] = [
    Company {
        slug: "alder",
        name: "Alder Works",
        stage: "inbound",
        source: "Example: web form",
    },
    Company {
        slug: "brindle",
        name: "Brindle Supply",
        stage: "contacted",
        source: "Example: introduction",
    },
    Company {
        slug: "cinder",
        name: "Cinder Hill Studio",
        stage: "demo",
        source: "Example: event",
    },
];

const CONTACTS: [Contact; 4] = [
    Contact {
        slug: "alder-lead",
        company: "alder",
        name: "Wren Ashdown",
        title: "Operations lead",
    },
    Contact {
        slug: "alder-finance",
        company: "alder",
        name: "Teo Marlowe",
        title: "Finance contact",
    },
    Contact {
        slug: "brindle-owner",
        company: "brindle",
        name: "Isla Penhale",
        title: "Owner",
    },
    Contact {
        slug: "cinder-design",
        company: "cinder",
        name: "Bram Oakley",
        title: "Design lead",
    },
];

fn company_slug(slug: &str) -> String {
    format!("company:{slug}")
}
fn deal_slug(slug: &str) -> String {
    format!("deal:{slug}")
}
fn person_slug(slug: &str) -> String {
    format!("person:{slug}")
}

fn parse<T: serde::de::DeserializeOwned>(v: Value) -> Result<T, CrmError> {
    serde_json::from_value(v).map_err(crate::service::unavailable)
}

/// Creates the demo records that have no tag yet, in the first project, and tags each. Returns how
/// many records it created.
///
/// # Errors
/// `Disabled` while the purge fence is set or the module is off, or a service or store failure.
pub async fn apply_demo(deps: &CrmDeps, cx: &Ctx) -> Result<u32, CrmError> {
    // The lock transaction stays open for the whole run; the service and the tag writes use their
    // own transactions.
    let mut lock = begin(deps, cx).await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(APPLY_LOCK)
        .execute(&mut *lock)
        .await
        .map_err(crate::service::unavailable)?;
    let result = run_apply(deps, cx).await;
    lock.rollback().await.map_err(crate::service::unavailable)?;
    result
}

/// A transaction that passes the purge fence.
async fn begin(deps: &CrmDeps, cx: &Ctx) -> Result<Tx, CrmError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(crate::service::unavailable)?;
    fence::ensure_open(&mut tx).await.map_err(CrmError::from)?;
    Ok(tx)
}

async fn run_apply(deps: &CrmDeps, cx: &Ctx) -> Result<u32, CrmError> {
    let svc = Service::new(deps.clone());
    svc.enabled(cx)?;
    let mut tx = begin(deps, cx).await?;
    let tagged: Vec<(String, String)> =
        sqlx::query_as("SELECT slug, entity_key FROM crm.demo_record")
            .fetch_all(&mut *tx)
            .await
            .map_err(crate::service::unavailable)?;
    tx.rollback().await.map_err(crate::service::unavailable)?;
    let mut keys: std::collections::HashMap<String, String> = tagged.into_iter().collect();
    let crm = crate::service(deps.clone());
    let project = wrapt_projects_api::DEFAULT_PROJECT_ID.to_string();
    let owner = cx.principal().user_id;
    let mut made: Vec<String> = Vec::new();
    // The version each company holds when only the seeder has written it.
    let mut want: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
    for c in &COMPANIES {
        let tag = company_slug(c.slug);
        if keys.contains_key(&tag) {
            continue;
        }
        let company = crm
            .create_company(
                cx,
                parse(json!({
                    "name": c.name, "owner_id": owner, "source": c.source, "origin": "manual",
                    "project": project, "deal": {"stage": c.stage, "owner_id": owner},
                }))?,
            )
            .await?;
        let version = company.version.get();
        tag_record(deps, cx, &tag, &company.key, "company", Some(version)).await?;
        keys.insert(tag.clone(), company.key.clone());
        want.insert(tag.clone(), version);
        made.push(tag);
        let full = match company.deal.clone() {
            Some(deal) => Some(deal),
            None => crm.company(cx, &company.key).await?.deal,
        };
        if let Some(deal) = full {
            let dtag = deal_slug(c.slug);
            tag_record(deps, cx, &dtag, &deal.key, "deal", Some(deal.version.get())).await?;
            keys.insert(dtag.clone(), deal.key);
            made.push(dtag);
        }
    }
    for p in &CONTACTS {
        let tag = person_slug(p.slug);
        if keys.contains_key(&tag) {
            continue;
        }
        let Some(company) = keys.get(&company_slug(p.company)).cloned() else {
            continue;
        };
        let added = crm
            .add_contact(
                cx,
                &company,
                parse(json!({
                    "person": {"full_name": p.name, "origin": "manual"},
                    "title": p.title,
                    "is_primary_contact": false,
                }))?,
            )
            .await?;
        tag_record(deps, cx, &tag, &added.person.key, "person", None).await?;
        // Adding a contact moves the company's version by the seeder's own write.
        if let Some(v) = want.get_mut(&company_slug(p.company)) {
            *v += 1;
        }
        keys.insert(tag.clone(), added.person.key);
        made.push(tag);
    }
    // Advance a company's tag to what the seeder left, only while the company still holds exactly
    // that version; a person's edit in between keeps the older tag, so it counts as edited.
    for (slug, version) in want {
        let mut tx = begin(deps, cx).await?;
        sqlx::query(
            "UPDATE crm.demo_record d SET version = $2 FROM crm.company c \
             WHERE d.slug = $1 AND d.entity_key = 'C-' || c.number AND c.version = $2",
        )
        .bind(&slug)
        .bind(version)
        .execute(&mut *tx)
        .await
        .map_err(crate::service::unavailable)?;
        tx.commit().await.map_err(crate::service::unavailable)?;
    }
    Ok(u32::try_from(made.len()).unwrap_or(u32::MAX))
}

/// Tags a record with `version`, the one the seeder's own create returned; a person (`None`:
/// the create result carries no version) is tagged with the version stored in the same transaction.
async fn tag_record(
    deps: &CrmDeps,
    cx: &Ctx,
    slug: &str,
    key: &str,
    kind: &str,
    version: Option<i64>,
) -> Result<(), CrmError> {
    let mut tx = begin(deps, cx).await?;
    sqlx::query(
        "INSERT INTO crm.demo_record (slug, entity_key, kind, version, doc_seq, created_at) \
         VALUES ($1, $2, $3, COALESCE($4::bigint, \
           (SELECT version FROM crm.person WHERE 'P-' || number = $2), 0), NULL, clock_timestamp())",
    )
    .bind(slug)
    .bind(key)
    .bind(kind)
    .bind(version)
    .execute(&mut *tx)
    .await
    .map_err(crate::service::unavailable)?;
    tx.commit().await.map_err(crate::service::unavailable)?;
    Ok(())
}

/// Removes the demo records that nobody edited, newest company first; keeps and reports the rest.
///
/// # Errors
/// `Disabled` while the purge fence is set or the module is off, or a store failure.
pub async fn remove_demo(deps: &CrmDeps, cx: &Ctx) -> Result<DemoRemoval, CrmError> {
    let svc = Service::new(deps.clone());
    svc.enabled(cx)?;
    let mut tx = begin(deps, cx).await?;
    let companies: Vec<String> = sqlx::query_scalar(
        "SELECT slug FROM crm.demo_record WHERE kind = 'company' \
         ORDER BY created_at DESC, slug DESC",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(crate::service::unavailable)?;
    tx.rollback().await.map_err(crate::service::unavailable)?;
    let mut out = DemoRemoval::default();
    for slug in companies {
        let (s, caller, tag) = (svc.clone(), cx.clone(), slug.clone());
        let (removed, kept) = in_tx(&deps.db, cx, move |tx| {
            let (s, caller, tag) = (s.clone(), caller.clone(), tag.clone());
            Box::pin(async move { remove_company(&s, tx, &caller, &tag).await })
        })
        .await?;
        out.removed += removed;
        out.kept += kept;
    }
    // Tags left over without their company (a deal or contact whose company was kept earlier or
    // is gone): the record is an ordinary one now.
    let mut tx = begin(deps, cx).await?;
    let left: Vec<String> = sqlx::query_scalar("SELECT slug FROM crm.demo_record")
        .fetch_all(&mut *tx)
        .await
        .map_err(crate::service::unavailable)?;
    tx.rollback().await.map_err(crate::service::unavailable)?;
    if !left.is_empty() {
        let kept = in_tx(&deps.db, cx, move |tx| {
            let left = left.clone();
            Box::pin(async move { drop_tags(tx, &left).await })
        })
        .await?;
        out.kept += kept;
    }
    Ok(out)
}

async fn drop_tags(tx: &mut Tx, slugs: &[String]) -> Result<u32, Failure> {
    let done = sqlx::query("DELETE FROM crm.demo_record WHERE slug = ANY($1)")
        .bind(slugs)
        .execute(&mut **tx)
        .await?;
    Ok(u32::try_from(done.rows_affected()).unwrap_or(u32::MAX))
}

/// The company's attachments as the removal sees them: id, version, the tag's slug and version
/// (absent for a record a person made).
struct Attached {
    id: Uuid,
    version: i64,
    slug: Option<String>,
    tagged: Option<i64>,
    /// Contacts only: the number of affiliations with other companies.
    elsewhere: i64,
}

impl Attached {
    fn pristine(&self) -> bool {
        self.tagged == Some(self.version) && self.elsewhere == 0
    }
}

fn attached(rows: &[sqlx::postgres::PgRow]) -> Result<Vec<Attached>, sqlx::Error> {
    rows.iter()
        .map(|r| {
            Ok(Attached {
                id: r.try_get("id")?,
                version: r.try_get("version")?,
                slug: r.try_get("slug")?,
                tagged: r.try_get("tagv")?,
                elsewhere: r.try_get("elsewhere")?,
            })
        })
        .collect()
}

/// One company's removal, in the caller's transaction. Returns `(removed, kept)`.
fn remove_company<'t>(
    svc: &'t Service,
    tx: &'t mut Tx,
    cx: &'t Ctx,
    slug: &'t str,
) -> BoxFuture<'t, Result<(u32, u32), Failure>> {
    Box::pin(async move {
        let tag = sqlx::query(
            "SELECT entity_key, version FROM crm.demo_record WHERE slug = $1 FOR UPDATE",
        )
        .bind(slug)
        .fetch_optional(&mut **tx)
        .await?;
        let Some(tag) = tag else {
            // Another remove took it.
            return Ok((0, 0));
        };
        let key: String = tag.try_get("entity_key")?;
        let tagged: i64 = tag.try_get("version")?;
        let number = match crate::repo::parse_key(wrapt_crm_api::COMPANY, &key) {
            Some(Which::Number(n)) => Some(n),
            _ => None,
        };
        let row = match number {
            Some(n) => {
                sqlx::query(
                    "SELECT id, version, deleted_at IS NOT NULL AS trashed FROM crm.company \
                     WHERE number = $1 FOR UPDATE",
                )
                .bind(n)
                .fetch_optional(&mut **tx)
                .await?
            }
            None => None,
        };
        let (Some(row), Some(number)) = (row, number) else {
            let kept = drop_tags(tx, &[slug.to_owned()]).await?;
            return Ok((0, kept));
        };
        let company: Uuid = row.try_get("id")?;
        let version: i64 = row.try_get("version")?;
        let trashed: bool = row.try_get("trashed")?;
        let deals = attached(
            &sqlx::query(
                "SELECT d.id, d.version, t.slug, t.version AS tagv, 0::bigint AS elsewhere \
                 FROM crm.deal d LEFT JOIN crm.demo_record t \
                   ON t.kind = 'deal' AND t.entity_key = 'D-' || d.number \
                 WHERE d.company_id = $1 AND d.deleted_at IS NULL AND d.status <> 'merged' \
                 ORDER BY d.id FOR UPDATE OF d",
            )
            .bind(company)
            .fetch_all(&mut **tx)
            .await?,
        )?;
        let people = attached(
            &sqlx::query(
                "SELECT p.id, p.version, t.slug, t.version AS tagv, \
                   (SELECT count(*) FROM crm.affiliation o \
                     WHERE o.person_id = p.id AND o.company_id <> $1) AS elsewhere \
                 FROM crm.affiliation a JOIN crm.person p ON p.id = a.person_id \
                 LEFT JOIN crm.demo_record t \
                   ON t.kind = 'person' AND t.entity_key = 'P-' || p.number \
                 WHERE a.company_id = $1 AND p.deleted_at IS NULL \
                 ORDER BY p.id FOR UPDATE OF p",
            )
            .bind(company)
            .fetch_all(&mut **tx)
            .await?,
        )?;
        let eligible = !trashed
            && version == tagged
            && deals.iter().all(Attached::pristine)
            && people.iter().all(Attached::pristine);
        let mut slugs: Vec<String> = vec![slug.to_owned()];
        slugs.extend(
            deals
                .iter()
                .chain(people.iter())
                .filter_map(|a| a.slug.clone()),
        );
        if !eligible {
            let kept = drop_tags(tx, &slugs).await?;
            return Ok((0, kept));
        }
        for person in &people {
            sqlx::query("DELETE FROM crm.affiliation WHERE person_id = $1 AND company_id = $2")
                .bind(person.id)
                .bind(company)
                .execute(&mut **tx)
                .await?;
            svc.sync_affiliation(tx, person.id, company, false).await?;
            let expected =
                Version::try_from(person.version).map_err(crate::service::unavailable)?;
            svc.delete_created_person_tx(tx, cx, Which::Id(person.id), expected)
                .await?;
        }
        let expected = Version::try_from(tagged).map_err(crate::service::unavailable)?;
        svc.lifecycle(tx, cx, Which::Number(number), Some(expected), true)
            .await?;
        let removed = drop_tags(tx, &slugs).await?;
        Ok((removed, 0))
    })
}

/// How many tags the module holds (every tagged record, whether or not it was later trashed or
/// edited).
///
/// # Errors
/// `Disabled` while the purge fence is set, or a store failure.
pub async fn demo_status(deps: &CrmDeps) -> Result<u64, CrmError> {
    let cx = Ctx::system("crm.demo", deps.clock.clone());
    let mut tx = begin(deps, &cx).await?;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM crm.demo_record")
        .fetch_one(&mut *tx)
        .await
        .map_err(crate::service::unavailable)?;
    tx.rollback().await.map_err(crate::service::unavailable)?;
    Ok(u64::try_from(n).unwrap_or(0))
}
