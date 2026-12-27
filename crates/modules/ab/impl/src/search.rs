//! The A/B tests C12 provider (plan D27, ABT-FR-39): one main document per live experiment
//! (title, hypothesis, metric names, decision rationale) and per live flag (key, description).
//! Reads bypass the module gate so the indexer can reconcile while the module is off.

use std::sync::Arc;

use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;
use wrapt_ab_api::{EXPERIMENT, FLAG, MODULE};
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;
use wrapt_db::{Db, Tx};
use wrapt_search_api::{DocAcl, EntityDocs, IndexHold, ProviderError, SearchDoc, SearchProvider};

use crate::SCHEMA;

const KINDS: &[&str] = &["experiment", "flag"];
// `Prefix::as_str` is not const. The unit test pins these to the API's prefixes.
const PREFIXES: &[&str] = &["AB", "FF"];
const TRIGGERS: &[&str] = &[
    "ab.experiment.created",
    "ab.experiment.updated",
    "ab.experiment.submitted",
    "ab.experiment.approved",
    "ab.experiment.rejected",
    "ab.experiment.started",
    "ab.experiment.extended",
    "ab.experiment.replanned",
    "ab.experiment.phase_started",
    "ab.experiment.stopped",
    "ab.experiment.decided",
    "ab.experiment.archived",
    "ab.flag.created",
    "ab.flag.changed",
    "ab.flag.killed",
    "ab.flag.archived",
];

/// The provider over the module's tables, reading in its own schema transaction.
#[must_use]
pub fn search_provider(db: Db) -> Arc<dyn SearchProvider> {
    Arc::new(AbSearch { db })
}

struct AbSearch {
    db: Db,
}

impl AbSearch {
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
        let found = match experiment(&mut tx, entity_id).await {
            Ok(None) => flag(&mut tx, entity_id).await,
            other => other,
        };
        // Kept open for the indexer when asked: dropping it rolls it back.
        if hold && found.is_ok() {
            sqlx::query("SET LOCAL idle_in_transaction_session_timeout = 0")
                .execute(&mut *tx)
                .await
                .map_err(retryable)?;
            return Ok((found?, Some(Box::new(tx))));
        }
        tx.rollback().await.map_err(retryable)?;
        Ok((found?, None))
    }
}

fn retryable<T>(_: T) -> ProviderError {
    ProviderError::Retryable("the ab search store is unavailable".into())
}
fn permanent<T>(_: T) -> ProviderError {
    ProviderError::Permanent("an ab search row has invalid metadata".into())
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
impl SearchProvider for AbSearch {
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
        Ok(self.read(cx, entity_id, false).await?.0)
    }

    /// The read that keeps its transaction (and so the fence row `FOR SHARE`) until the indexer
    /// has committed: a purge sets the fence only after every indexing that read an entity has
    /// finished, so a document cannot be written after the purge removed them (PL7).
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
        let sql: &'static str = match kind {
            "experiment" => {
                "SELECT id FROM experiments.experiment WHERE deleted_at IS NULL \
                 AND ($1::uuid IS NULL OR id > $1) ORDER BY id LIMIT $2"
            }
            "flag" => {
                "SELECT id FROM experiments.flag WHERE deleted_at IS NULL \
                 AND ($1::uuid IS NULL OR id > $1) ORDER BY id LIMIT $2"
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

async fn experiment(tx: &mut Tx, id: Uuid) -> Result<Option<EntityDocs>, ProviderError> {
    let Some(row) = sqlx::query(
        "SELECT e.number, e.version, e.updated_at, e.title, e.hypothesis, e.status, e.surface, \
                e.owner_id, e.visibility, e.acl_principals, e.data_class, \
                ARRAY(SELECT m.metric_name FROM experiments.experiment_metric m \
                   WHERE m.experiment_id = e.id ORDER BY m.position, m.id) AS metrics, \
                ARRAY(SELECT d.rationale FROM experiments.decision d \
                   WHERE d.experiment_id = e.id ORDER BY d.decided_at, d.id) AS rationales \
         FROM experiments.experiment e WHERE e.id = $1 AND e.deleted_at IS NULL",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(retryable)?
    else {
        return Ok(None);
    };
    let number: i64 = row.try_get("number").map_err(retryable)?;
    let title: String = row.try_get("title").map_err(retryable)?;
    let hypothesis: String = row.try_get("hypothesis").map_err(retryable)?;
    let status: String = row.try_get("status").map_err(retryable)?;
    let surface: String = row.try_get("surface").map_err(retryable)?;
    let owner: Uuid = row.try_get("owner_id").map_err(retryable)?;
    let metrics: Vec<String> = row.try_get("metrics").map_err(retryable)?;
    let rationales: Vec<String> = row.try_get("rationales").map_err(retryable)?;
    let reference = format!("{}-{number}", EXPERIMENT.as_str());
    let mut body = vec![hypothesis];
    if !metrics.is_empty() {
        body.push(format!("Metrics: {}", metrics.join(", ")));
    }
    body.extend(rationales);
    let doc = SearchDoc::main(title, acl_of(&row)?)
        .with_subtitle(format!("A/B test · {status}"))
        .with_body(body.join("\n"))
        .with_keywords([reference.clone()])
        .with_facet("status", status)
        .with_facet("surface", surface)
        .with_affinity(vec![owner]);
    Ok(Some(EntityDocs {
        reference: reference.parse().map_err(permanent)?,
        kind: "experiment".into(),
        source_version: row.try_get("version").map_err(retryable)?,
        updated_at: row.try_get("updated_at").map_err(retryable)?,
        docs: vec![doc],
    }))
}

async fn flag(tx: &mut Tx, id: Uuid) -> Result<Option<EntityDocs>, ProviderError> {
    let Some(row) = sqlx::query(
        "SELECT f.number, f.version, f.updated_at, f.key, f.description, f.state, f.owner_id, \
                f.visibility, f.acl_principals, f.data_class \
         FROM experiments.flag f WHERE f.id = $1 AND f.deleted_at IS NULL",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(retryable)?
    else {
        return Ok(None);
    };
    let number: i64 = row.try_get("number").map_err(retryable)?;
    let key: String = row.try_get("key").map_err(retryable)?;
    let description: String = row.try_get("description").map_err(retryable)?;
    let state: String = row.try_get("state").map_err(retryable)?;
    let owner: Option<Uuid> = row.try_get("owner_id").map_err(retryable)?;
    let reference = format!("{}-{number}", FLAG.as_str());
    let mut doc = SearchDoc::main(key.clone(), acl_of(&row)?)
        .with_subtitle(format!("Feature flag · {state}"))
        .with_body(description)
        .with_keywords([reference.clone(), key])
        .with_facet("state", state);
    if let Some(owner) = owner {
        doc = doc.with_affinity(vec![owner]);
    }
    Ok(Some(EntityDocs {
        reference: reference.parse().map_err(permanent)?,
        kind: "flag".into(),
        source_version: row.try_get("version").map_err(retryable)?,
        updated_at: row.try_get("updated_at").map_err(retryable)?,
        docs: vec![doc],
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_prefix_text_is_the_modules_prefixes() {
        assert_eq!(
            super::PREFIXES,
            [
                wrapt_ab_api::EXPERIMENT.as_str(),
                wrapt_ab_api::FLAG.as_str()
            ]
        );
    }
}
