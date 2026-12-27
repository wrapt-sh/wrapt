//! Threads' C12 provider: one document per live thread (title, goal, result), carrying the
//! thread's own ACL, so a private thread is found only by its members. Reads bypass the module
//! gate so the indexer can reconcile existing threads while Threads is turned off.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx};
use wrapt_search_api::{DocAcl, EntityDocs, ProviderError, SearchDoc, SearchProvider};
use wrapt_threads_api::{MODULE, ThreadsError};

use crate::SCHEMA;
use crate::repo::{self, Which};

const KIND: &str = "thread";
// Prefix::as_str is not const. The unit test pins this to the API's prefix.
const PREFIXES: &[&str] = &["TH"];
/// What changes a document: the text and status (`updated`, `status_changed`, `finished`,
/// `failed`), the ACL (`updated` after a member or visibility change, `handed_over`) and the
/// thread's birth.
const TRIGGERS: &[&str] = &[
    "threads.thread.created",
    "threads.thread.updated",
    "threads.thread.status_changed",
    "threads.thread.finished",
    "threads.thread.failed",
    "threads.thread.handed_over",
];
/// The most of the goal and result the index keeps.
const BODY_CHARS: usize = 16 * 1024;

/// The module's search provider, reading Threads rows in its own schema transaction.
#[must_use]
pub fn search_provider(db: Db) -> Arc<dyn SearchProvider> {
    Arc::new(ThreadsSearch { db })
}

struct ThreadsSearch {
    db: Db,
}

fn retryable<T>(_: T) -> ProviderError {
    ProviderError::Retryable("the threads search store is unavailable".into())
}

fn permanent<T>(_: T) -> ProviderError {
    ProviderError::Permanent("a thread search row has invalid metadata".into())
}

#[async_trait]
impl SearchProvider for ThreadsSearch {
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
        TRIGGERS
    }

    async fn documents(
        &self,
        cx: &Ctx,
        entity_id: Uuid,
    ) -> Result<Option<EntityDocs>, ProviderError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(retryable)?;
        let row = match repo::read_system(&mut tx, Which::Id(entity_id), false).await {
            Ok(row) => row,
            Err(ThreadsError::NotFound) => {
                let _ = tx.rollback().await;
                return Ok(None);
            }
            Err(_) => return Err(retryable(())),
        };
        // The owner first, then the collaborators in the order they joined.
        let people: Vec<Uuid> = sqlx::query_scalar(
            "SELECT user_id FROM threads.thread_member
             WHERE thread_id = $1 AND role IN ('owner', 'collaborator')
             ORDER BY (role = 'owner') DESC, added_at, user_id",
        )
        .bind(row.id)
        .fetch_all(&mut *tx)
        .await
        .map_err(retryable)?;
        tx.rollback().await.map_err(retryable)?;
        let acl = row.acl().map_err(permanent)?;
        let mut body = row.goal.clone();
        if let Some(result) = row.result.as_deref().filter(|r| !r.trim().is_empty()) {
            body.push_str("\n\n");
            body.push_str(result);
        }
        let end = body
            .char_indices()
            .nth(BODY_CHARS)
            .map_or(body.len(), |(i, _)| i);
        body.truncate(end);
        let doc = SearchDoc::main(
            row.title.clone(),
            DocAcl {
                visibility: match acl.visibility {
                    wrapt_authz::Visibility::Org => wrapt_search_api::Visibility::Org,
                    wrapt_authz::Visibility::Restricted => wrapt_search_api::Visibility::Restricted,
                },
                principals: acl.principals,
                // Every class, so the platform's multi-class predicate (ADR-0009 SV1) needs all.
                data_classes: acl.classes,
            },
        )
        .with_body(body)
        .with_keywords([row.key()])
        .with_facet("status", row.status.as_str())
        .with_facet("agent", row.agent.as_str())
        .with_facet("kind", row.kind.as_str())
        .with_affinity(people);
        Ok(Some(EntityDocs {
            reference: row.key().parse().map_err(permanent)?,
            kind: KIND.into(),
            source_version: row.version.get(),
            updated_at: row.updated_at,
            docs: vec![doc],
        }))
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
        let ids = sqlx::query_scalar(
            "SELECT id FROM threads.thread WHERE deleted_at IS NULL AND ($1::uuid IS NULL OR id > $1)
             ORDER BY id LIMIT $2",
        )
        .bind(after)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await
        .map_err(retryable)?;
        tx.rollback().await.map_err(retryable)?;
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_prefix_text_is_the_modules_prefix() {
        assert_eq!(super::PREFIXES, [wrapt_threads_api::PREFIX.as_str()]);
    }
}
