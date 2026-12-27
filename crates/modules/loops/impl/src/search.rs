//! The Loops [`SearchProvider`] (ADR-0011, contract C12): one `main` document per loop, built
//! from the row the indexer asks about: the name as title, the instructions of the current (else
//! the draft) version as body, and the status, class and owner as facets.
//!
//! Runs are not indexed. A run's content (summary, result, log) is restricted to what the
//! loop's owner could see (D15) and often copies tool output, so a search hit would leak it; the
//! run is reachable from its loop, and the graph post-filter shows run children of visible loops.

use std::str::FromStr;
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::Ref;
use wrapt_db::{Db, DbError, Tx};
use wrapt_loops_api::MODULE;
use wrapt_search_api::{DocAcl, EntityDocs, ProviderError, SearchDoc, SearchProvider, Visibility};

use crate::SCHEMA;
use crate::events::{
    LOOP_ARCHIVED, LOOP_CREATED, LOOP_PAUSED, LOOP_RESUMED, LOOP_UPDATED, LOOP_VERSION_PUBLISHED,
};
use crate::repo::{LOOP_COLS, LoopRow, loop_row_of};

const KIND: &str = "loop";
/// `PREFIX` as text (`Prefix::as_str` is not `const`; a test pins the two together).
const PREFIXES: &[&str] = &["L"];

struct LoopsSearch {
    db: Db,
}

/// The module's search provider over the application pool.
#[must_use]
pub fn search_provider(db: Db) -> Arc<dyn SearchProvider> {
    Arc::new(LoopsSearch { db })
}

fn retryable(error: impl Into<DbError>) -> ProviderError {
    ProviderError::Retryable(error.into().to_string())
}

fn permanent(what: &str) -> ProviderError {
    ProviderError::Permanent(format!("a loop row has {what}"))
}

fn docs_of(row: &LoopRow, instructions: Option<String>) -> Result<EntityDocs, ProviderError> {
    let reference = row
        .key()
        .parse::<Ref>()
        .map_err(|_| permanent("a bad number"))?;
    let visibility = match row.visibility.as_str() {
        "org" => Visibility::Org,
        "restricted" => Visibility::Restricted,
        _ => return Err(permanent("a bad visibility")),
    };
    let data_classes = row
        .data_class
        .as_deref()
        .map(DataClass::from_str)
        .transpose()
        .map_err(|_| permanent("a bad data class"))?
        .into_iter()
        .collect();
    let acl = DocAcl {
        visibility,
        principals: row.acl_principals.clone(),
        data_classes,
    };
    let mut doc = SearchDoc::main(row.name.clone(), acl)
        .with_facet("status", row.status.clone())
        .with_facet("owner", row.owner_id.to_string())
        .with_affinity(vec![row.owner_id]);
    if let Some(class) = &row.newest_class {
        doc = doc.with_facet("class", class.clone());
    }
    if let Some(body) = instructions.filter(|b| !b.is_empty()) {
        doc = doc.with_body(body);
    }
    Ok(EntityDocs {
        reference,
        kind: KIND.to_owned(),
        source_version: row.version.get(),
        updated_at: row.updated_at,
        docs: vec![doc],
    })
}

#[async_trait]
impl SearchProvider for LoopsSearch {
    fn module(&self) -> &'static str {
        MODULE
    }

    fn kinds(&self) -> &'static [&'static str] {
        &[KIND]
    }

    fn prefixes(&self) -> &'static [&'static str] {
        PREFIXES
    }

    fn triggers(&self) -> &'static [&'static str] {
        &[
            LOOP_CREATED,
            LOOP_UPDATED,
            LOOP_VERSION_PUBLISHED,
            LOOP_PAUSED,
            LOOP_RESUMED,
            LOOP_ARCHIVED,
        ]
    }

    async fn documents(
        &self,
        cx: &Ctx,
        entity_id: Uuid,
    ) -> Result<Option<EntityDocs>, ProviderError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(retryable)?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {LOOP_COLS} FROM loops.loop l WHERE l.id = $1 AND l.deleted_at IS NULL"
        )))
        .bind(entity_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(retryable)?;
        let Some(row) = row else {
            tx.rollback().await.map_err(retryable)?;
            return Ok(None);
        };
        let row = loop_row_of(&row).map_err(retryable)?;
        let instructions: Option<String> = sqlx::query_scalar(
            "SELECT instructions FROM loops.loop_version
             WHERE id = COALESCE($1, $2)",
        )
        .bind(row.current_version_id)
        .bind(row.draft_version_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(retryable)?;
        tx.rollback().await.map_err(retryable)?;
        docs_of(&row, instructions).map(Some)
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
        let rows = sqlx::query(
            "SELECT l.id FROM loops.loop l \
             WHERE l.deleted_at IS NULL AND ($1::uuid IS NULL OR l.id > $1) \
             ORDER BY l.id LIMIT $2",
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

#[cfg(test)]
mod tests {
    use wrapt_loops_api::PREFIX;

    use super::*;

    #[test]
    fn the_prefix_text_is_the_modules_prefix() {
        assert_eq!(PREFIXES, [PREFIX.as_str()]);
    }
}
