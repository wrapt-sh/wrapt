//! The catalog's [`SearchProvider`] (ADR-0011, contract C12, plan DT6 I1): one `main` document per
//! metric, kind `metric`, reference `MET-n`, so ⌘K and `/search` find a metric by name, key,
//! description or tag. The document's access follows the catalog's own read rule: the whole
//! organisation for `product` and `web` metrics (the module scope gates the module's results),
//! and the `revenue` data class for revenue metrics, exactly as `GET /analytics/catalog/metrics`
//! lists them. Drafts and deprecated metrics are indexed because that list shows them too; a
//! metric's definition is never part of the document, only its name, description and tags.

use std::sync::Arc;

use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Db, DbError, Tx};
use wrapt_search_api::{DocAcl, EntityDocs, IndexHold, ProviderError, SearchDoc, SearchProvider};

use crate::SCHEMA;
use crate::events::{
    METRIC_CERTIFIED, METRIC_CREATED, METRIC_DEPRECATED, METRIC_UPDATED, METRIC_VERSIONED,
};

const KIND: &str = "metric";
/// `MET`, pinned to the graph's prefix by a unit test.
const PREFIXES: &[&str] = &["MET"];

struct CatalogSearch {
    db: Db,
}

/// The catalog's search provider over the application pool.
#[must_use]
pub fn search_provider(db: Db) -> Arc<dyn SearchProvider> {
    Arc::new(CatalogSearch { db })
}

fn retryable(error: impl Into<DbError>) -> ProviderError {
    ProviderError::Retryable(error.into().to_string())
}

fn permanent(what: &str) -> ProviderError {
    ProviderError::Permanent(format!("a metric row has {what}"))
}

#[async_trait]
impl SearchProvider for CatalogSearch {
    fn module(&self) -> &'static str {
        crate::GRAPH_MODULE
    }

    fn kinds(&self) -> &'static [&'static str] {
        &[KIND]
    }

    fn prefixes(&self) -> &'static [&'static str] {
        PREFIXES
    }

    fn triggers(&self) -> &'static [&'static str] {
        &[
            METRIC_CREATED,
            METRIC_VERSIONED,
            METRIC_UPDATED,
            METRIC_CERTIFIED,
            METRIC_DEPRECATED,
        ]
    }

    async fn documents(
        &self,
        cx: &Ctx,
        entity_id: Uuid,
    ) -> Result<Option<EntityDocs>, ProviderError> {
        Ok(self.read(cx, entity_id, false).await?.0)
    }

    /// The read that keeps its transaction (and so the fence row `FOR SHARE`) until the indexer
    /// has committed: a purge sets the fence only after every indexing that read a metric has
    /// finished, so a first-time indexed metric cannot be committed after the purge (PL7).
    async fn documents_held(
        &self,
        cx: &Ctx,
        entity_id: Uuid,
    ) -> Result<(Option<EntityDocs>, Option<IndexHold>), ProviderError> {
        self.read(cx, entity_id, true).await
    }

    async fn list_ids(
        &self,
        cx: &Ctx,
        kind: &str,
        after: Option<Uuid>,
        limit: u32,
    ) -> Result<Vec<Uuid>, ProviderError> {
        if kind != KIND {
            return Ok(Vec::new());
        }
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(retryable)?;
        if crate::fence::is_set(&mut tx).await.map_err(retryable)? {
            tx.rollback().await.map_err(retryable)?;
            return Ok(Vec::new());
        }
        let rows = sqlx::query(
            "SELECT id FROM analytics.metric \
             WHERE ($1::uuid IS NULL OR id > $1) ORDER BY id LIMIT $2",
        )
        .bind(after)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await
        .map_err(retryable)?;
        tx.rollback().await.map_err(retryable)?;
        rows.iter()
            .map(|r| r.try_get("id").map_err(retryable))
            .collect()
    }
}

impl CatalogSearch {
    async fn read(
        &self,
        cx: &Ctx,
        entity_id: Uuid,
        hold: bool,
    ) -> Result<(Option<EntityDocs>, Option<IndexHold>), ProviderError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(retryable)?;
        // A set purge fence: nothing is indexed, so a delayed operation cannot rebuild a document.
        if crate::fence::is_set(&mut tx).await.map_err(retryable)? {
            tx.rollback().await.map_err(retryable)?;
            return Ok((None, None));
        }
        let row = sqlx::query(
            "SELECT key, name, description, source, status, namespace, tags, owner_id, \
                    row_version, updated_at \
             FROM analytics.metric WHERE id = $1",
        )
        .bind(entity_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(retryable)?;
        // Kept open for the indexer when asked: dropping it rolls it back.
        let hold: Option<IndexHold> = if hold {
            Some(Box::new(tx))
        } else {
            tx.rollback().await.map_err(retryable)?;
            None
        };
        let Some(row) = row else {
            return Ok((None, hold));
        };
        let key: String = row.try_get("key").map_err(retryable)?;
        let name: String = row.try_get("name").map_err(retryable)?;
        let description: String = row.try_get("description").map_err(retryable)?;
        let source: String = row.try_get("source").map_err(retryable)?;
        let status: String = row.try_get("status").map_err(retryable)?;
        let namespace: String = row.try_get("namespace").map_err(retryable)?;
        let tags: Vec<String> = row.try_get("tags").map_err(retryable)?;
        let owner: Option<Uuid> = row.try_get("owner_id").map_err(retryable)?;
        let version: i64 = row.try_get("row_version").map_err(retryable)?;
        let updated_at: Timestamp = row.try_get("updated_at").map_err(retryable)?;
        let reference = key.parse::<Ref>().map_err(|_| permanent("a bad key"))?;
        let acl = DocAcl {
            data_classes: if source == "revenue" {
                vec![DataClass::Revenue]
            } else {
                Vec::new()
            },
            ..DocAcl::org()
        };
        let mut doc = SearchDoc::main(name, acl)
            .with_facet("status", status)
            .with_facet("source", source)
            .with_facet("namespace", namespace)
            .with_keywords(tags);
        if !description.is_empty() {
            doc = doc.with_body(description);
        }
        if let Some(owner) = owner {
            doc = doc
                .with_facet("owner", owner.to_string())
                .with_affinity(vec![owner]);
        }
        Ok((
            Some(EntityDocs {
                reference,
                kind: KIND.to_owned(),
                source_version: version,
                updated_at,
                docs: vec![doc],
            }),
            hold,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prefix_text_is_the_graphs_metric_prefix() {
        assert_eq!(PREFIXES, ["MET"]);
        assert!("MET-1".parse::<Ref>().is_ok());
    }
}
