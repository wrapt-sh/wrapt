//! `merge` and `add_alias` (plan D6, "Merge" and "Aliases"; ADR-0008 "Deletes, merges and
//! erasure").
//!
//! Merge algorithm, all in the caller's transaction:
//!
//! 1. lock the source rows of the loser's incoming mention links, then both rows `FOR UPDATE`,
//!    each in one statement ordered by id (the order of `sync_mentions`), then validate;
//! 2. delete the loser's outgoing derived links (`fk:` and `mention:` sources);
//! 3. delete the links that cannot be repointed (a self-link after repointing, or a duplicate of
//!    an existing link on the unique key `(from_id, to_id, kind, source, anchor_key)`);
//! 4. repoint the rest with one `UPDATE` that keeps their ids and re-orders symmetric kinds. After
//!    step 3 no repointed link collides with another row, and two repointed links cannot collide
//!    with each other (they differ in kind, source, anchor or the endpoint that does not change),
//!    so the update never violates the unique key;
//! 5. move user mentions and aliases, add the loser's key as an alias, repoint the entities that
//!    were merged into the loser, and turn the loser into a `merged` tombstone.

use sqlx::{query, query_as, query_scalar};
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_core::refs::HumanKey;
use wrapt_db::Tx;

use crate::entity::{EntityRow, Lock, lock_entities_after_mention_sources, lock_entity};
use crate::{
    EntityState, Graph, GraphError, GraphEvent, MergeTrail, TrailLink, TrailMention, TrailRepointed,
};

/// Why an alias exists. `merged` is written by [`Graph::merge`] only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AliasReason {
    /// A key from a system the company migrated from (`ENG-123`).
    Imported,
}

impl AliasReason {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Imported => "imported",
        }
    }
}

/// What a merge did to the links.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MergeOutcome {
    /// Links repointed to the winner (ids kept).
    pub moved: u64,
    /// Links dropped because they became self-links or duplicates.
    pub dropped: u64,
    /// The loser's outgoing derived links (`fk:` and `mention:`), deleted.
    pub deleted: u64,
}

/// What [`Graph::merge_recorded`] returns: the counts of [`Graph::merge`] and the trail that
/// [`Graph::unmerge`] needs to reverse the merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeRecorded {
    /// The counts.
    pub outcome: MergeOutcome,
    /// Everything the merge changed, for [`Graph::unmerge`].
    pub trail: crate::MergeTrail,
}

fn is_gone(s: EntityState) -> bool {
    matches!(s, EntityState::Erased | EntityState::Purged)
}

impl Graph {
    async fn emit_deleted(&self, tx: &mut Tx, links: &[TrailLink]) -> Result<(), GraphError> {
        for l in links {
            self.emit(
                tx,
                GraphEvent::LinkDeleted {
                    link_id: l.id,
                    from: l.from_id,
                    to: l.to_id,
                    kind: l.kind.clone(),
                    source: l.source.clone(),
                },
            )
            .await?;
        }
        Ok(())
    }

    /// Merges `loser` into `winner`: both owned by the transaction's module, of one entity type,
    /// the winner active or archived, the loser active, archived or deleted and without child
    /// entities. Links, user mentions and aliases move to the winner, the loser's outgoing
    /// derived links are deleted (the merging module re-asserts the winner's columns and text
    /// with `set_fk_link` and `sync_mentions`), and the loser becomes a `merged` row with no
    /// title and no chip state. Emits [`GraphEvent::LinkDeleted`] for every dropped or deleted
    /// link and then [`GraphEvent::EntityMerged`].
    ///
    /// # Errors
    /// [`GraphError::Invalid`] for the same entity twice or different entity types;
    /// [`GraphError::NotFound`]; [`GraphError::NotOwner`]; [`GraphError::InvalidState`];
    /// [`GraphError::MergeHasChildren`].
    pub async fn merge(
        &self,
        tx: &mut Tx,
        loser: Uuid,
        winner: Uuid,
    ) -> Result<MergeOutcome, GraphError> {
        Ok(self.merge_recorded(tx, loser, winner).await?.outcome)
    }

    /// [`merge`](Graph::merge), and also returns the [`MergeTrail`]: the loser's state, title and
    /// chip state before the merge, every repointed link with its ends before and after, every
    /// deleted or dropped link as a full row, the aliases moved, the `merged` alias inserted,
    /// the tombstones redirected and the user mentions moved (with whether a copy was inserted
    /// on the winner). The caller stores it (it is JSON) and hands it to
    /// [`unmerge`](Graph::unmerge). Same checks, changes and events as `merge`.
    ///
    /// # Errors
    /// As [`merge`](Graph::merge).
    #[tracing::instrument(skip_all, fields(loser = %loser, winner = %winner))]
    pub async fn merge_recorded(
        &self,
        tx: &mut Tx,
        loser: Uuid,
        winner: Uuid,
    ) -> Result<MergeRecorded, GraphError> {
        if loser == winner {
            return Err(GraphError::Invalid(
                "an entity cannot merge into itself".into(),
            ));
        }
        let rows = lock_entities_after_mention_sources(tx, &[loser, winner], &[loser]).await?;
        let find = |id: Uuid| -> Result<&EntityRow, GraphError> {
            rows.iter().find(|r| r.id == id).ok_or(GraphError::NotFound)
        };
        let (l, w) = (find(loser)?, find(winner)?);
        self.require_row_owner(tx, l)?;
        self.require_row_owner(tx, w)?;
        if !w.state.is_live() {
            return Err(GraphError::InvalidState(format!(
                "winner {winner} is {}",
                w.state.as_str()
            )));
        }
        if !matches!(
            l.state,
            EntityState::Active | EntityState::Archived | EntityState::Deleted
        ) {
            return Err(GraphError::InvalidState(format!(
                "loser {loser} is {}",
                l.state.as_str()
            )));
        }
        if l.entity_type != w.entity_type {
            return Err(GraphError::Invalid(format!(
                "entities {loser} and {winner} have different entity types"
            )));
        }
        let has_children = query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM graph.entity WHERE parent_id = $1) AS "has!""#,
            loser
        )
        .fetch_one(&mut **tx)
        .await?;
        if has_children {
            return Err(GraphError::MergeHasChildren(loser));
        }
        let loser_key = match (&l.prefix, l.number) {
            (Some(p), Some(n)) => Some(format!("{p}-{n}")),
            _ => None,
        };

        let mut trail = MergeTrail {
            loser_state: l.state.as_str().to_owned(),
            loser_title: l.title.clone(),
            loser_chip_state: l.chip_state.clone(),
            merged_alias: loser_key.clone(),
            ..MergeTrail::default()
        };

        // 2. the loser's derived links mirror its own columns and text: deleted, not repointed
        let derived: Vec<TrailLink> = query_as(
            "DELETE FROM graph.link WHERE from_id = $1 \
             AND (source LIKE 'fk:%' OR source LIKE 'mention:%') \
             RETURNING id, from_id, to_id, kind, source, anchor, anchor_key, created_by, created_via, created_at",
        )
        .bind(loser)
        .fetch_all(&mut **tx)
        .await?;
        let deleted = derived.len() as u64;
        self.emit_deleted(tx, &derived).await?;
        trail.removed_links.extend(derived);

        // 3. links that would become self-links or duplicates are dropped
        let dropped_rows: Vec<TrailLink> = query_as(
            "WITH moved AS ( \
               SELECT l.id, l.kind, l.source, l.anchor_key, k.\"symmetric\" AS sym, \
                      CASE WHEN l.from_id = $1 THEN $2 ELSE l.from_id END AS f, \
                      CASE WHEN l.to_id = $1 THEN $2 ELSE l.to_id END AS t \
               FROM graph.link l JOIN graph.link_kind k ON k.kind = l.kind \
               WHERE l.from_id = $1 OR l.to_id = $1 \
             ), oriented AS ( \
               SELECT id, kind, source, anchor_key, \
                      CASE WHEN sym AND f > t THEN t ELSE f END AS nf, \
                      CASE WHEN sym AND f > t THEN f ELSE t END AS nt \
               FROM moved \
             ) \
             DELETE FROM graph.link WHERE id IN ( \
               SELECT o.id FROM oriented o WHERE o.nf = o.nt OR EXISTS ( \
                 SELECT 1 FROM graph.link x WHERE x.from_id = o.nf AND x.to_id = o.nt \
                 AND x.kind = o.kind AND x.source = o.source AND x.anchor_key = o.anchor_key \
                 AND x.id <> o.id)) \
             RETURNING id, from_id, to_id, kind, source, anchor, anchor_key, created_by, created_via, created_at",
        )
        .bind(loser)
        .bind(winner)
        .fetch_all(&mut **tx)
        .await?;
        let dropped = dropped_rows.len() as u64;
        self.emit_deleted(tx, &dropped_rows).await?;
        trail.removed_links.extend(dropped_rows);

        // 4. repoint what is left, keeping ids; symmetric kinds are re-ordered
        // `o` is read from the snapshot before the update, so it holds the ends before the merge
        let moved_rows: Vec<TrailRepointed> = query_as(
            "WITH moved AS ( \
               SELECT l.id, k.\"symmetric\" AS sym, \
                      CASE WHEN l.from_id = $1 THEN $2 ELSE l.from_id END AS f, \
                      CASE WHEN l.to_id = $1 THEN $2 ELSE l.to_id END AS t \
               FROM graph.link l JOIN graph.link_kind k ON k.kind = l.kind \
               WHERE l.from_id = $1 OR l.to_id = $1 \
             ) \
             UPDATE graph.link l SET \
               from_id = CASE WHEN m.sym AND m.f > m.t THEN m.t ELSE m.f END, \
               to_id = CASE WHEN m.sym AND m.f > m.t THEN m.f ELSE m.t END \
             FROM moved m, graph.link o WHERE l.id = m.id AND o.id = l.id \
             RETURNING l.id, o.from_id AS from_before, o.to_id AS to_before, \
                       l.from_id AS from_after, l.to_id AS to_after",
        )
        .bind(loser)
        .bind(winner)
        .fetch_all(&mut **tx)
        .await?;
        let moved = moved_rows.len() as u64;
        trail.repointed = moved_rows;

        // 5. user mentions, aliases, earlier merges, the loser itself
        let mentions: Vec<(Uuid, String, Timestamp)> = query_as(
            "DELETE FROM graph.user_mention WHERE entity_id = $1 \
             RETURNING user_id, field, created_at",
        )
        .bind(loser)
        .fetch_all(&mut **tx)
        .await?;
        for (user_id, field, created_at) in mentions {
            let copied = query(
                "INSERT INTO graph.user_mention (entity_id, user_id, field, created_at) \
                 VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
            )
            .bind(winner)
            .bind(user_id)
            .bind(&field)
            .bind(created_at)
            .execute(&mut **tx)
            .await?
            .rows_affected()
                == 1;
            trail.user_mentions.push(TrailMention {
                user_id,
                field,
                created_at,
                copied,
            });
        }
        trail.moved_aliases = query_scalar(
            "UPDATE graph.alias SET entity_id = $2 WHERE entity_id = $1 RETURNING alias",
        )
        .bind(loser)
        .bind(winner)
        .fetch_all(&mut **tx)
        .await?;
        if let Some(alias) = &loser_key {
            query!(
                "INSERT INTO graph.alias (alias, entity_id, reason) VALUES ($1, $2, 'merged')",
                alias,
                winner
            )
            .execute(&mut **tx)
            .await?;
        }
        trail.redirected = query_scalar(
            "UPDATE graph.entity SET merged_into = $2, updated_at = now() \
             WHERE merged_into = $1 RETURNING id",
        )
        .bind(loser)
        .bind(winner)
        .fetch_all(&mut **tx)
        .await?;
        query!(
            "UPDATE graph.entity SET state = 'merged', merged_into = $2, title = '', \
             chip_state = NULL, updated_at = now() WHERE id = $1",
            loser,
            winner
        )
        .execute(&mut **tx)
        .await?;
        self.emit(tx, GraphEvent::EntityMerged { loser, winner })
            .await?;
        let outcome = MergeOutcome {
            moved,
            dropped,
            deleted,
        };
        tracing::debug!(moved, dropped, deleted, "entities merged");
        Ok(MergeRecorded { outcome, trail })
    }

    /// Adds an alias key for an entity (an imported key such as `ENG-123`). The alias must not
    /// use a registered prefix, which would shadow a real key (the merge alias is written by
    /// [`merge`](Graph::merge) itself).
    ///
    /// # Errors
    /// [`GraphError::NotFound`]; [`GraphError::NotOwner`]; [`GraphError::InvalidState`] for a
    /// merged, erased or purged entity; [`GraphError::Conflict`] for a registered prefix or an
    /// alias that exists.
    #[tracing::instrument(skip_all, fields(alias = %alias, entity = %entity))]
    pub async fn add_alias(
        &self,
        tx: &mut Tx,
        alias: HumanKey,
        entity: Uuid,
        reason: AliasReason,
    ) -> Result<(), GraphError> {
        if self.registry().prefix(&alias.prefix()).is_some() {
            return Err(GraphError::Conflict(format!(
                "alias {alias} uses the registered prefix {}",
                alias.prefix()
            )));
        }
        let row = lock_entity(tx, entity, Lock::Update)
            .await?
            .ok_or(GraphError::NotFound)?;
        self.require_row_owner(tx, &row)?;
        if is_gone(row.state) || row.state == EntityState::Merged {
            return Err(GraphError::InvalidState(format!(
                "entity {entity} is {} and takes no aliases",
                row.state.as_str()
            )));
        }
        let text = alias.to_string();
        let reason = reason.as_str();
        let created = query_scalar!(
            "INSERT INTO graph.alias (alias, entity_id, reason) VALUES ($1, $2, $3) \
             ON CONFLICT DO NOTHING RETURNING alias",
            text,
            entity,
            reason
        )
        .fetch_optional(&mut **tx)
        .await?;
        if created.is_none() {
            return Err(GraphError::Conflict(format!(
                "alias {alias} already exists"
            )));
        }
        Ok(())
    }
}
