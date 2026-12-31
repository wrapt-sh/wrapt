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

use serde::Deserialize;
use sqlx::types::Json;
use sqlx::{query_as, query_scalar};
use uuid::Uuid;
use wrapt_core::refs::HumanKey;
use wrapt_db::Tx;

use crate::entity::{IN_USE, Lock};
use crate::{EntityState, Graph, GraphError, GraphEvent, MergeTrail};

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

/// What `entity_merge` returns.
#[derive(Deserialize)]
struct Merged {
    #[serde(flatten)]
    trail: MergeTrail,
    /// How many of the removed links came from the loser's own columns and texts.
    derived: u64,
}

impl Graph {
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
    /// [`unmerge`](Graph::unmerge), which takes nothing else: the database keeps a digest of the
    /// links, aliases and tombstones in it. Same checks, changes and events as `merge`.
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
        self.hold(tx, &[loser, winner], &[loser]).await?;
        self.lock_own(tx, &[loser, winner], Lock::None, &IN_USE, "")
            .await?;
        self.lock_own(
            tx,
            &[winner],
            Lock::None,
            &[EntityState::Active, EntityState::Archived],
            " and cannot win a merge",
        )
        .await?;
        let types: Vec<(String, bool)> = query_as(
            "SELECT e.entity_type, EXISTS (SELECT 1 FROM wrapt_api_v1.my_entity c \
             WHERE c.parent_id = e.id AND e.id = $1) \
             FROM wrapt_api_v1.source_resolve(ARRAY[$1, $2], 'none') e",
        )
        .bind(loser)
        .bind(winner)
        .fetch_all(&mut **tx)
        .await?;
        if types.iter().any(|t| t.0 != types[0].0) {
            return Err(GraphError::Invalid(format!(
                "entities {loser} and {winner} have different entity types"
            )));
        }
        if types.iter().any(|t| t.1) {
            return Err(GraphError::MergeHasChildren(loser));
        }
        let merged: Json<Merged> = query_scalar("SELECT wrapt_api_v1.entity_merge($1, $2, $3)")
            .bind(loser)
            .bind(winner)
            .bind(self.origin_if_told(tx)?)
            .fetch_one(&mut **tx)
            .await?;
        let Merged { trail, derived } = merged.0;
        for l in &trail.removed_links {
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
        self.emit(tx, GraphEvent::EntityMerged { loser, winner })
            .await?;
        let outcome = MergeOutcome {
            moved: trail.repointed.len() as u64,
            dropped: trail.removed_links.len() as u64 - derived,
            deleted: derived,
        };
        tracing::debug!(?outcome, "entities merged");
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
        self.lock_own(
            tx,
            &[entity],
            Lock::Update,
            &IN_USE,
            " and takes no aliases",
        )
        .await?;
        let AliasReason::Imported = reason;
        let created: bool = query_scalar("SELECT wrapt_api_v1.alias_add($1, $2)")
            .bind(alias.to_string())
            .bind(entity)
            .fetch_one(&mut **tx)
            .await?;
        if !created {
            return Err(GraphError::Conflict(format!(
                "alias {alias} already exists"
            )));
        }
        Ok(())
    }
}
