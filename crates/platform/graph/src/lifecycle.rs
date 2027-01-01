//! `archive`, `delete`, `restore`, `purge` and `erase` (plan D6, "Lifecycle"; ADR-0008 "Deletes,
//! merges and erasure").
//!
//! Each function locks the row `FOR UPDATE` first (`purge` and `erase`, which delete links, lock
//! the source rows of the entity's incoming mention links before it), checks the owner and only
//! then the state, so a concurrent change is either fully before it or fully after it. Children
//! do not follow their parent: the owning module changes them in the same transaction.

use uuid::Uuid;
use wrapt_db::Tx;

use crate::entity::Lock;
use crate::links::LinkRow;
use crate::{EntityState, Graph, GraphError, GraphEvent};

impl Graph {
    /// Moves own records to another state (`entity_state`) and returns how many links went with
    /// that.
    async fn set_state(
        &self,
        tx: &mut Tx,
        ids: &[Uuid],
        to: EntityState,
    ) -> Result<usize, GraphError> {
        if ids.is_empty() {
            return Ok(0);
        }
        use EntityState::{Active, Archived, Deleted, Erased, Merged, Purged};
        let (from, refusal): (&[EntityState], _) = match to {
            Archived => (&[Active], " and cannot be archived"),
            Deleted => (&[Active, Archived], " and cannot be deleted"),
            Purged => (&[Deleted], " and cannot be purged"),
            Erased => (
                &[Active, Archived, Deleted, Merged],
                " and cannot be erased",
            ),
            Active | Merged => (&[Archived, Deleted], " and cannot be restored"),
        };
        if matches!(to, Purged | Erased) {
            self.hold(tx, ids, ids).await?;
        }
        self.lock_own(tx, ids, Lock::Update, from, refusal).await?;
        let gone: Vec<LinkRow> =
            sqlx::query_as("SELECT * FROM wrapt_api_v1.entity_state($1, $2, $3)")
                .bind(ids)
                .bind(to.as_str())
                .bind(self.origin_if_told(tx)?)
                .fetch_all(&mut **tx)
                .await?;
        let links = gone.len();
        for link in gone {
            self.emit(tx, link.deleted()).await?;
        }
        Ok(links)
    }

    /// [`delete`](Graph::delete) for many entities with the same validation: the rows are
    /// locked in ascending id order by one statement and changed by one more. An empty `ids`
    /// does nothing.
    ///
    /// # Errors
    /// As [`archive`](Graph::archive), for the first entity (in id order) that fails.
    #[tracing::instrument(skip_all, fields(entities = ids.len()))]
    pub async fn delete_many(&self, tx: &mut Tx, ids: &[Uuid]) -> Result<(), GraphError> {
        self.set_state(tx, ids, EntityState::Deleted).await?;
        Ok(())
    }

    /// [`restore`](Graph::restore) for many entities, as [`delete_many`](Graph::delete_many).
    ///
    /// # Errors
    /// As [`archive`](Graph::archive), for the first entity (in id order) that fails.
    #[tracing::instrument(skip_all, fields(entities = ids.len()))]
    pub async fn restore_many(&self, tx: &mut Tx, ids: &[Uuid]) -> Result<(), GraphError> {
        self.set_state(tx, ids, EntityState::Active).await?;
        Ok(())
    }

    /// active to archived.
    ///
    /// # Errors
    /// [`GraphError::NotFound`], [`GraphError::NotOwner`], [`GraphError::InvalidState`].
    #[tracing::instrument(skip_all, fields(entity = %id))]
    pub async fn archive(&self, tx: &mut Tx, id: Uuid) -> Result<(), GraphError> {
        self.set_state(tx, &[id], EntityState::Archived).await?;
        Ok(())
    }

    /// active or archived to deleted. Links are kept (hidden by readers).
    ///
    /// # Errors
    /// As [`archive`](Graph::archive).
    #[tracing::instrument(skip_all, fields(entity = %id))]
    pub async fn delete(&self, tx: &mut Tx, id: Uuid) -> Result<(), GraphError> {
        self.delete_many(tx, &[id]).await
    }

    /// archived or deleted to active.
    ///
    /// # Errors
    /// As [`archive`](Graph::archive).
    #[tracing::instrument(skip_all, fields(entity = %id))]
    pub async fn restore(&self, tx: &mut Tx, id: Uuid) -> Result<(), GraphError> {
        self.restore_many(tx, &[id]).await
    }

    /// deleted to purged: the title and chip state are cleared and the links (both directions)
    /// and user mentions are deleted, with one [`GraphEvent::LinkDeleted`] per link, then one
    /// [`GraphEvent::EntityPurged`], on which the activity consumer deletes the entity's activity
    /// entries (ADR-0006 "Activity"). The ACL and the aliases stay and the key stays reserved.
    ///
    /// # Errors
    /// As [`archive`](Graph::archive).
    #[tracing::instrument(skip_all, fields(entity = %id))]
    pub async fn purge(&self, tx: &mut Tx, id: Uuid) -> Result<(), GraphError> {
        let links = self.set_state(tx, &[id], EntityState::Purged).await?;
        self.emit(tx, GraphEvent::EntityPurged { entity_id: id })
            .await?;
        tracing::debug!(links, "entity purged");
        Ok(())
    }

    /// Any state except erased and purged (a merged row included) to erased: `merged_into`, the
    /// title and chip state are cleared and the links, user mentions and aliases pointing at the
    /// entity are deleted, with one [`GraphEvent::LinkDeleted`] per link. The ACL stays and the
    /// key stays reserved.
    ///
    /// # Errors
    /// As [`archive`](Graph::archive).
    #[tracing::instrument(skip_all, fields(entity = %id))]
    pub async fn erase(&self, tx: &mut Tx, id: Uuid) -> Result<(), GraphError> {
        let links = self.set_state(tx, &[id], EntityState::Erased).await?;
        tracing::debug!(links, "entity erased");
        Ok(())
    }

    /// One page of a module's plugin purge (ADR-0115): every entity of `module` with an id after
    /// `after`, up to `limit`, that is not yet purged or erased, is taken to purged (deleted, then
    /// purged; a merged row is erased instead). Returns the last id of the page, or `None` when
    /// there is no entity left after `after`. Idempotent: purged and erased rows are skipped. The
    /// caller commits each page and passes the returned id as the next `after`.
    ///
    /// # Errors
    /// [`GraphError::NotOwner`] when the transaction's schema is not `module`'s; a database error.
    #[tracing::instrument(skip_all, fields(module))]
    pub async fn purge_module_page(
        &self,
        tx: &mut Tx,
        module: &str,
        after: Uuid,
        limit: i64,
    ) -> Result<Option<Uuid>, GraphError> {
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, state::text FROM graph.entity \
             WHERE module = $1 AND id > $2 AND state::text NOT IN ('purged', 'erased') \
             ORDER BY id LIMIT $3",
        )
        .bind(module)
        .bind(after)
        .bind(limit)
        .fetch_all(&mut **tx)
        .await?;
        let Some(last) = rows.last().map(|r| r.0) else {
            return Ok(None);
        };
        for (id, state) in rows {
            let done = if EntityState::parse(&state) == Some(EntityState::Merged) {
                self.erase(tx, id).await
            } else {
                match self.delete(tx, id).await {
                    Ok(()) | Err(GraphError::InvalidState(_)) => self.purge(tx, id).await,
                    Err(e) => Err(e),
                }
            };
            match done {
                // Gone or in another state meanwhile: nothing left to do for this row.
                Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(Some(last))
    }

    /// One page of the purge of a plugin that runs as a program of its own: the server does it, and
    /// does not know the plugin's module. Every record of `module` after `after`, up to `limit`, is
    /// taken to its last state: the title and the links go, the key stays taken, so an old `T-12`
    /// never means something else. Returns the last id of the page, or `None` at the end. The
    /// caller commits each page. Idempotent.
    ///
    /// # Errors
    /// A database error.
    #[tracing::instrument(skip_all, fields(module))]
    pub async fn purge_plugin_page(
        &self,
        tx: &mut Tx,
        module: &str,
        after: Uuid,
        limit: i64,
    ) -> Result<Option<Uuid>, GraphError> {
        let page: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, state::text FROM wrapt_api_v1.my_entity \
             WHERE module = $1 AND id > $2 AND state NOT IN ('purged', 'erased') \
             ORDER BY id LIMIT $3",
        )
        .bind(module)
        .bind(after)
        .bind(limit)
        .fetch_all(&mut **tx)
        .await?;
        let origin = self.origin(tx)?;
        let ids = |keep: &dyn Fn(&str) -> bool| -> Vec<Uuid> {
            page.iter()
                .filter(|(_, state)| keep(state))
                .map(|(id, _)| *id)
                .collect()
        };
        for (chosen, state) in [
            (
                ids(&|s| matches!(s, "active" | "archived")),
                EntityState::Deleted,
            ),
            (ids(&|s| s != "merged"), EntityState::Purged),
            // A record that was merged into another keeps no key of its own.
            (ids(&|s| s == "merged"), EntityState::Erased),
        ] {
            if !chosen.is_empty() {
                sqlx::query("SELECT count(*) FROM wrapt_api_v1.entity_state($1, $2, $3)")
                    .bind(chosen)
                    .bind(state.as_str())
                    .bind(&origin)
                    .execute(&mut **tx)
                    .await?;
            }
        }
        Ok(page.last().map(|(id, _)| *id))
    }
}
