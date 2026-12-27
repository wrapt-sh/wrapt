//! `archive`, `delete`, `restore`, `purge` and `erase` (plan D6, "Lifecycle"; ADR-0008 "Deletes,
//! merges and erasure").
//!
//! Each function locks the row `FOR UPDATE` first (`purge` and `erase`, which delete links, lock
//! the source rows of the entity's incoming mention links before it), checks the owner and only
//! then the state, so a concurrent change is either fully before it or fully after it. Children
//! do not follow their parent: the owning module changes them in the same transaction.

use sqlx::query;
use uuid::Uuid;
use wrapt_db::Tx;

use crate::entity::{
    EntityRow, Lock, lock_entities_after_mention_sources, lock_entities_for_update, lock_entity,
};
use crate::{EntityState, Graph, GraphError, GraphEvent};

impl Graph {
    /// Locks `id`, checks the owner and that its state is one of `from`.
    async fn lock_for_transition(
        &self,
        tx: &mut Tx,
        id: Uuid,
        from: &[EntityState],
        verb: &str,
    ) -> Result<EntityRow, GraphError> {
        let row = lock_entity(tx, id, Lock::Update)
            .await?
            .ok_or(GraphError::NotFound)?;
        self.check_transition(tx, row, id, from, verb)
    }

    /// As [`lock_for_transition`](Self::lock_for_transition) for a function that deletes the
    /// entity's links: the source rows of its incoming mention links are locked first, in the
    /// order `sync_mentions` uses, so a concurrent sync of one of them cannot work on a stale
    /// view of the links this call removes.
    async fn lock_for_link_removal(
        &self,
        tx: &mut Tx,
        id: Uuid,
        from: &[EntityState],
        verb: &str,
    ) -> Result<EntityRow, GraphError> {
        let row = lock_entities_after_mention_sources(tx, &[id], &[id])
            .await?
            .into_iter()
            .next()
            .ok_or(GraphError::NotFound)?;
        self.check_transition(tx, row, id, from, verb)
    }

    fn check_transition(
        &self,
        tx: &Tx,
        row: EntityRow,
        id: Uuid,
        from: &[EntityState],
        verb: &str,
    ) -> Result<EntityRow, GraphError> {
        self.require_row_owner(tx, &row)?;
        if from.contains(&row.state) {
            Ok(row)
        } else {
            Err(GraphError::InvalidState(format!(
                "entity {id} is {} and cannot be {verb}",
                row.state.as_str()
            )))
        }
    }

    /// As [`lock_for_transition`](Self::lock_for_transition) for several entities: one statement
    /// locks them in ascending id order, then each is checked in that order.
    async fn lock_many_for_transition(
        &self,
        tx: &mut Tx,
        ids: &[Uuid],
        from: &[EntityState],
        verb: &str,
    ) -> Result<Vec<Uuid>, GraphError> {
        let mut ids = ids.to_vec();
        ids.sort_unstable();
        ids.dedup();
        let rows = lock_entities_for_update(tx, &ids).await?;
        if rows.len() != ids.len() {
            return Err(GraphError::NotFound);
        }
        for row in rows {
            let id = row.id;
            self.check_transition(tx, row, id, from, verb)?;
        }
        Ok(ids)
    }

    async fn set_state_many(
        &self,
        tx: &mut Tx,
        ids: &[Uuid],
        to: EntityState,
    ) -> Result<(), GraphError> {
        sqlx::query("UPDATE graph.entity SET state = $2, updated_at = now() WHERE id = ANY($1)")
            .bind(ids)
            .bind(to.as_str())
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    /// [`delete`](Graph::delete) for many entities with the same validation: the rows are
    /// locked in ascending id order by one statement and changed by one more. An empty `ids`
    /// does nothing.
    ///
    /// # Errors
    /// As [`archive`](Graph::archive), for the first entity (in id order) that fails.
    #[tracing::instrument(skip_all, fields(entities = ids.len()))]
    pub async fn delete_many(&self, tx: &mut Tx, ids: &[Uuid]) -> Result<(), GraphError> {
        if ids.is_empty() {
            return Ok(());
        }
        let ids = self
            .lock_many_for_transition(
                tx,
                ids,
                &[EntityState::Active, EntityState::Archived],
                "deleted",
            )
            .await?;
        self.set_state_many(tx, &ids, EntityState::Deleted).await
    }

    /// [`restore`](Graph::restore) for many entities, as [`delete_many`](Graph::delete_many).
    ///
    /// # Errors
    /// As [`archive`](Graph::archive), for the first entity (in id order) that fails.
    #[tracing::instrument(skip_all, fields(entities = ids.len()))]
    pub async fn restore_many(&self, tx: &mut Tx, ids: &[Uuid]) -> Result<(), GraphError> {
        if ids.is_empty() {
            return Ok(());
        }
        let ids = self
            .lock_many_for_transition(
                tx,
                ids,
                &[EntityState::Archived, EntityState::Deleted],
                "restored",
            )
            .await?;
        self.set_state_many(tx, &ids, EntityState::Active).await
    }

    async fn set_state(&self, tx: &mut Tx, id: Uuid, to: EntityState) -> Result<(), GraphError> {
        let to = to.as_str();
        query!(
            "UPDATE graph.entity SET state = $2, updated_at = now() WHERE id = $1",
            id,
            to
        )
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Deletes every link that touches `id`, in both directions, emitting
    /// [`GraphEvent::LinkDeleted`] for each. Returns how many.
    async fn delete_links_of(&self, tx: &mut Tx, id: Uuid) -> Result<usize, GraphError> {
        let gone = query!(
            "DELETE FROM graph.link WHERE from_id = $1 OR to_id = $1 \
             RETURNING id, from_id, to_id, kind, source",
            id
        )
        .fetch_all(&mut **tx)
        .await?;
        let n = gone.len();
        for l in gone {
            self.emit(
                tx,
                GraphEvent::LinkDeleted {
                    link_id: l.id,
                    from: l.from_id,
                    to: l.to_id,
                    kind: l.kind,
                    source: l.source,
                },
            )
            .await?;
        }
        Ok(n)
    }

    /// active to archived.
    ///
    /// # Errors
    /// [`GraphError::NotFound`], [`GraphError::NotOwner`], [`GraphError::InvalidState`].
    #[tracing::instrument(skip_all, fields(entity = %id))]
    pub async fn archive(&self, tx: &mut Tx, id: Uuid) -> Result<(), GraphError> {
        self.lock_for_transition(tx, id, &[EntityState::Active], "archived")
            .await?;
        self.set_state(tx, id, EntityState::Archived).await
    }

    /// active or archived to deleted. Links are kept (hidden by readers).
    ///
    /// # Errors
    /// As [`archive`](Graph::archive).
    #[tracing::instrument(skip_all, fields(entity = %id))]
    pub async fn delete(&self, tx: &mut Tx, id: Uuid) -> Result<(), GraphError> {
        self.lock_for_transition(
            tx,
            id,
            &[EntityState::Active, EntityState::Archived],
            "deleted",
        )
        .await?;
        self.set_state(tx, id, EntityState::Deleted).await
    }

    /// archived or deleted to active.
    ///
    /// # Errors
    /// As [`archive`](Graph::archive).
    #[tracing::instrument(skip_all, fields(entity = %id))]
    pub async fn restore(&self, tx: &mut Tx, id: Uuid) -> Result<(), GraphError> {
        self.lock_for_transition(
            tx,
            id,
            &[EntityState::Archived, EntityState::Deleted],
            "restored",
        )
        .await?;
        self.set_state(tx, id, EntityState::Active).await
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
        self.lock_for_link_removal(tx, id, &[EntityState::Deleted], "purged")
            .await?;
        let links = self.delete_links_of(tx, id).await?;
        query!("DELETE FROM graph.user_mention WHERE entity_id = $1", id)
            .execute(&mut **tx)
            .await?;
        query!(
            "UPDATE graph.entity SET state = 'purged', title = '', chip_state = NULL, \
             updated_at = now() WHERE id = $1",
            id
        )
        .execute(&mut **tx)
        .await?;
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
        self.lock_for_link_removal(
            tx,
            id,
            &[
                EntityState::Active,
                EntityState::Archived,
                EntityState::Deleted,
                EntityState::Merged,
            ],
            "erased",
        )
        .await?;
        let links = self.delete_links_of(tx, id).await?;
        query!("DELETE FROM graph.user_mention WHERE entity_id = $1", id)
            .execute(&mut **tx)
            .await?;
        query!("DELETE FROM graph.alias WHERE entity_id = $1", id)
            .execute(&mut **tx)
            .await?;
        query!(
            "UPDATE graph.entity SET state = 'erased', merged_into = NULL, title = '', \
             chip_state = NULL, updated_at = now() WHERE id = $1",
            id
        )
        .execute(&mut **tx)
        .await?;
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
}
