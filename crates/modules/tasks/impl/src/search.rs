//! Tasks' C12 provider: one document per live, unarchived task. Reads bypass the module
//! gate so the indexer can reconcile existing work while Tasks is turned off.
use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx};
use wrapt_search_api::{DocAcl, EntityDocs, IndexHold, ProviderError, SearchDoc, SearchProvider};
use wrapt_tasks_api::{MODULE, Priority};

use crate::{
    SCHEMA,
    repo::{COLUMNS, row_of},
    service::acl,
};

const KIND: &str = "task";
// Prefix::as_str is not const. The unit test pins this to the API's prefix.
const PREFIXES: &[&str] = &["T"];
const TRIGGERS: &[&str] = &[
    "tasks.task.created",
    "tasks.task.suggested",
    "tasks.task.updated",
    "tasks.task.status_changed",
    "tasks.task.assigned",
    "tasks.task.suggestion_accepted",
    "tasks.task.suggestion_dismissed",
    "tasks.task.suggestion_rerouted",
    "tasks.task.visibility_changed",
    "tasks.task.archived",
    "tasks.task.unarchived",
    "tasks.task.deleted",
    "tasks.task.restored",
    "tasks.task.suggestion_reminder_due",
    "tasks.task.suggestion_escalation_due",
    "tasks.task.due_soon",
    "tasks.task.overdue",
    "tasks.task.due_cleared",
    "tasks.task.parent_changed",
];

/// The module's search provider, reading Tasks rows in its own schema transaction.
#[must_use]
pub fn search_provider(db: Db) -> Arc<dyn SearchProvider> {
    Arc::new(TasksSearch { db })
}
struct TasksSearch {
    db: Db,
}
fn retryable<T>(_: T) -> ProviderError {
    ProviderError::Retryable("the tasks search store is unavailable".into())
}
fn permanent<T>(_: T) -> ProviderError {
    ProviderError::Permanent("a task search row has invalid metadata".into())
}

impl TasksSearch {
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
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM tasks.task t WHERE t.id=$1 AND t.deleted_at IS NULL AND t.archived_at IS NULL"
        ))).bind(entity_id).fetch_optional(&mut *tx).await.map_err(retryable)?;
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
        let row = row_of(&row).map_err(retryable)?;
        let acl = acl(&row).map_err(permanent)?;
        let priority = Priority::from_i64(row.priority).ok_or_else(|| permanent(()))?;
        let mut end = row.description_md.len().min(16 * 1024);
        while !row.description_md.is_char_boundary(end) {
            end -= 1;
        }
        let mut affinity = vec![row.created_by];
        if let Some(user) = row.assignee_id.filter(|id| *id != row.created_by) {
            affinity.push(user);
        }
        let doc = SearchDoc::main(
            row.title.clone(),
            DocAcl {
                visibility: match acl.visibility {
                    wrapt_authz::Visibility::Org => wrapt_search_api::Visibility::Org,
                    wrapt_authz::Visibility::Restricted => wrapt_search_api::Visibility::Restricted,
                },
                principals: acl.principals,
                data_classes: acl.data_class.into_iter().collect(),
            },
        )
        .with_body(&row.description_md[..end])
        .with_keywords([row.key()])
        .with_facet("type", row.type_key.clone())
        .with_facet("status", row.status.clone())
        .with_facet("priority", priority.as_str())
        .with_affinity(affinity);
        Ok((
            Some(EntityDocs {
                reference: row.key().parse().map_err(permanent)?,
                kind: KIND.into(),
                source_version: row.version.get(),
                updated_at: row.updated_at,
                docs: vec![doc],
            }),
            hold,
        ))
    }
}

#[async_trait]
impl SearchProvider for TasksSearch {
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
        Ok(self.read(cx, entity_id, false).await?.0)
    }

    /// The read that keeps its transaction (and so the fence row `FOR SHARE`) until the indexer
    /// has committed: a purge sets the fence only after every indexing that read a task has
    /// finished, so a first-time indexed task cannot be committed after the purge (PL7).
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
        let ids = sqlx::query_scalar(
            "SELECT id FROM tasks.task WHERE deleted_at IS NULL AND archived_at IS NULL AND ($1::uuid IS NULL OR id>$1) ORDER BY id LIMIT $2"
        ).bind(after).bind(i64::from(limit)).fetch_all(&mut *tx).await.map_err(retryable)?;
        tx.rollback().await.map_err(retryable)?;
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_prefix_text_is_the_modules_prefix() {
        assert_eq!(super::PREFIXES, [wrapt_tasks_api::PREFIX.as_str()]);
    }
}
