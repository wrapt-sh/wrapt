//! The CRM's C12 provider (CC4 D14): one main document per live deal. Since release R2 (DR5b) the
//! Directory owns the people and company documents (ADR-0126 section 12): its provider indexes
//! them from its own rows, and the CRM only answers, through [`search_facets`], what it alone
//! knows about them (a role at a company, the stage of the first open deal, the account owner).
//! Deleted and merged deals have no documents. Reads bypass the module gate so the indexer can
//! reconcile while the CRM is turned off.

use std::sync::Arc;

use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, principal::DataClass};
use wrapt_crm_api::{DEAL, MODULE};
use wrapt_db::{Db, Tx};
use wrapt_directory_api::{
    DirectoryError, OrganizationSearchFacets, PersonSearchFacets, SearchFacets,
};
use wrapt_search_api::{DocAcl, EntityDocs, ProviderError, SearchDoc, SearchProvider};

use crate::SCHEMA;

const KINDS: &[&str] = &["deal"];
// `Prefix::as_str` is not const. The unit test pins these to the API's prefixes.
const PREFIXES: &[&str] = &["D"];
const TRIGGERS: &[&str] = &[
    "graph.entity.merged",
    "crm.deal.created",
    "crm.deal.updated",
    "crm.deal.stage_changed",
    "crm.deal.owner_changed",
    "crm.deal.closed",
    "crm.deal.reopened",
    "crm.deal.deleted",
    "crm.deal.restored",
];

/// The CRM's search provider, reading CRM rows in its own schema transaction.
#[must_use]
pub fn search_provider(db: Db) -> Arc<dyn SearchProvider> {
    Arc::new(CrmSearch { db })
}

struct CrmSearch {
    db: Db,
}

fn retryable<T>(_: T) -> ProviderError {
    ProviderError::Retryable("the crm search store is unavailable".into())
}
fn permanent<T>(_: T) -> ProviderError {
    ProviderError::Permanent("a crm search row has invalid metadata".into())
}

fn acl_of(row: &sqlx::postgres::PgRow) -> Result<DocAcl, ProviderError> {
    let visibility: String = row.try_get("visibility").map_err(retryable)?;
    let principals: Vec<Uuid> = row.try_get("acl_principals").map_err(retryable)?;
    let class: Option<String> = row.try_get("data_class").map_err(retryable)?;
    let acl = match visibility.as_str() {
        "org" => DocAcl::org(),
        "restricted" => DocAcl::restricted(principals),
        _ => return Err(permanent(())),
    };
    match class {
        Some(class) => Ok(acl.with_data_class(class.parse::<DataClass>().map_err(permanent)?)),
        None => Ok(acl),
    }
}

#[async_trait]
impl SearchProvider for CrmSearch {
    fn module(&self) -> &'static str {
        MODULE
    }
    fn kinds(&self) -> &'static [&'static str] {
        KINDS
    }
    fn prefixes(&self) -> &'static [&'static str] {
        PREFIXES
    }
    fn triggers(&self) -> &'static [&'static str] {
        TRIGGERS
    }

    async fn documents(
        &self,
        cx: &Ctx,
        entity_id: Uuid,
    ) -> Result<Option<EntityDocs>, ProviderError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(retryable)?;
        // While a plugin purge runs (or after it) nothing is indexed: a delayed index operation
        // must not rebuild the documents the purge deleted (ADR-0115).
        if crate::fence::is_set(&mut tx).await.map_err(retryable)? {
            tx.rollback().await.map_err(retryable)?;
            return Ok(None);
        }
        let found = deal(&mut tx, entity_id).await;
        tx.rollback().await.map_err(retryable)?;
        found
    }

    async fn list_ids(
        &self,
        cx: &Ctx,
        kind: &str,
        after: Option<Uuid>,
        limit: u32,
    ) -> Result<Vec<Uuid>, ProviderError> {
        let sql: &'static str = match kind {
            "deal" => {
                "SELECT d.id FROM crm.deal d JOIN crm.company c ON c.id = d.company_id \
                 WHERE d.deleted_at IS NULL AND c.deleted_at IS NULL AND d.status <> 'merged' \
                 AND ($1::uuid IS NULL OR d.id > $1) ORDER BY d.id LIMIT $2"
            }
            _ => return Ok(Vec::new()),
        };
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(retryable)?;
        if crate::fence::is_set(&mut tx).await.map_err(retryable)? {
            tx.rollback().await.map_err(retryable)?;
            return Ok(Vec::new());
        }
        let ids = sqlx::query_scalar(sql)
            .bind(after)
            .bind(i64::from(limit))
            .fetch_all(&mut *tx)
            .await
            .map_err(retryable)?;
        tx.rollback().await.map_err(retryable)?;
        Ok(ids)
    }
}

fn key(prefix: &str, number: i64) -> String {
    format!("{prefix}-{number}")
}

async fn deal(tx: &mut Tx, id: Uuid) -> Result<Option<EntityDocs>, ProviderError> {
    let Some(row) = sqlx::query(
        "SELECT d.number, d.version, d.updated_at, d.status, d.owner_id, d.visibility, \
                d.acl_principals, d.data_class, c.name AS company_name, s.name AS stage_name, \
                s.key AS stage_key \
         FROM crm.deal d JOIN crm.company c ON c.id = d.company_id \
         JOIN crm.stage s ON s.id = d.stage_id \
         WHERE d.id = $1 AND d.deleted_at IS NULL AND c.deleted_at IS NULL AND d.status <> 'merged'",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(retryable)?
    else {
        return Ok(None);
    };
    let number: i64 = row.try_get("number").map_err(retryable)?;
    let company_name: String = row.try_get("company_name").map_err(retryable)?;
    let stage_name: String = row.try_get("stage_name").map_err(retryable)?;
    let stage_key: String = row.try_get("stage_key").map_err(retryable)?;
    let status: String = row.try_get("status").map_err(retryable)?;
    let owner: Option<Uuid> = row.try_get("owner_id").map_err(retryable)?;
    let reference = key(DEAL.as_str(), number);
    let mut doc = SearchDoc::main(company_name, acl_of(&row)?)
        .with_subtitle(format!("Deal · {stage_name}"))
        .with_keywords([reference.clone()])
        .with_facet("stage", stage_key)
        .with_facet("status", status);
    if let Some(owner) = owner {
        doc = doc.with_affinity(vec![owner]);
    }
    Ok(Some(EntityDocs {
        reference: reference.parse().map_err(permanent)?,
        kind: "deal".into(),
        source_version: row.try_get("version").map_err(retryable)?,
        updated_at: row.try_get("updated_at").map_err(retryable)?,
        docs: vec![doc],
    }))
}

/// The CRM's facets for the Directory's people and company documents (the
/// [`SearchFacets`] port). Each is the answer today's documents were built from: the order of the
/// affiliations, the oldest open deal.
#[must_use]
pub fn search_facets(db: Db) -> Arc<dyn SearchFacets> {
    Arc::new(CrmFacets { db })
}

struct CrmFacets {
    db: Db,
}

fn unavailable(_: impl std::fmt::Debug) -> DirectoryError {
    DirectoryError::Unavailable
}

#[async_trait]
impl SearchFacets for CrmFacets {
    async fn purging(&self, cx: &Ctx) -> Result<bool, DirectoryError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(unavailable)?;
        let set = crate::fence::is_set(&mut tx).await.map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(set)
    }

    async fn person(&self, cx: &Ctx, id: Uuid) -> Result<PersonSearchFacets, DirectoryError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(unavailable)?;
        let row = sqlx::query(
            "SELECT pe.title, \
                (SELECT c.name FROM crm.affiliation a JOIN crm.company c ON c.id = a.company_id \
                   WHERE a.person_id = pe.id AND a.is_current AND c.deleted_at IS NULL \
                   ORDER BY a.is_primary_contact DESC, a.created_at, c.id LIMIT 1) AS company_name, \
                (SELECT a.title FROM crm.affiliation a JOIN crm.company c ON c.id = a.company_id \
                   WHERE a.person_id = pe.id AND a.is_current AND c.deleted_at IS NULL \
                   ORDER BY a.is_primary_contact DESC, a.created_at, c.id LIMIT 1) AS role_title \
             FROM crm.person pe WHERE pe.id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let Some(row) = row else {
            return Ok(PersonSearchFacets::default());
        };
        let role: Option<String> = row.try_get("role_title").map_err(unavailable)?;
        let own: Option<String> = row.try_get("title").map_err(unavailable)?;
        Ok(PersonSearchFacets {
            title: role.or(own),
            company_name: row.try_get("company_name").map_err(unavailable)?,
        })
    }

    async fn deal_organization(
        &self,
        cx: &Ctx,
        deal_id: Uuid,
    ) -> Result<Option<Uuid>, DirectoryError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(unavailable)?;
        let company = sqlx::query_scalar("SELECT company_id FROM crm.deal WHERE id = $1")
            .bind(deal_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(company)
    }

    async fn organization(
        &self,
        cx: &Ctx,
        id: Uuid,
    ) -> Result<OrganizationSearchFacets, DirectoryError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(unavailable)?;
        let row = sqlx::query(
            "SELECT c.owner_id, \
                (SELECT s.name FROM crm.deal d JOIN crm.stage s ON s.id = d.stage_id \
                   WHERE d.company_id = c.id AND d.status = 'open' AND d.deleted_at IS NULL \
                   ORDER BY d.created_at LIMIT 1) AS stage_name, \
                (SELECT s.key FROM crm.deal d JOIN crm.stage s ON s.id = d.stage_id \
                   WHERE d.company_id = c.id AND d.status = 'open' AND d.deleted_at IS NULL \
                   ORDER BY d.created_at LIMIT 1) AS stage_key \
             FROM crm.company c WHERE c.id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let Some(row) = row else {
            return Ok(OrganizationSearchFacets::default());
        };
        Ok(OrganizationSearchFacets {
            stage_name: row.try_get("stage_name").map_err(unavailable)?,
            stage_key: row.try_get("stage_key").map_err(unavailable)?,
            owner: row.try_get("owner_id").map_err(unavailable)?,
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_prefix_text_is_the_modules_prefixes() {
        assert_eq!(super::PREFIXES, [wrapt_crm_api::DEAL.as_str()]);
    }
}
