//! `unmerge`: reverses a merge from its trail (ADR-0008 as amended by ADR-0126).

use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{FromRow, query_scalar};
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;

use crate::entity::{EntityRow, Lock, read_entities};
use crate::{EntityState, Graph, GraphError, GraphEvent};

/// A link the merge repointed: its id and its ends before and after the merge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, FromRow)]
pub struct TrailRepointed {
    /// The link.
    pub id: Uuid,
    /// Its source before the merge.
    pub from_before: Uuid,
    /// Its target before the merge.
    pub to_before: Uuid,
    /// Its source after the merge (symmetric kinds are re-ordered).
    pub from_after: Uuid,
    /// Its target after the merge.
    pub to_after: Uuid,
}

/// A link row the merge deleted or dropped, in full.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, FromRow)]
pub struct TrailLink {
    /// The link id.
    pub id: Uuid,
    /// Source entity.
    pub from_id: Uuid,
    /// Target entity.
    pub to_id: Uuid,
    /// Kind.
    pub kind: String,
    /// Source.
    pub source: String,
    /// The anchor.
    pub anchor: Option<serde_json::Value>,
    /// The anchor key.
    pub anchor_key: String,
    /// Creator.
    pub created_by: Uuid,
    /// Creation channel.
    pub created_via: serde_json::Value,
    /// Creation time.
    pub created_at: Timestamp,
}

/// A user mention of the loser, moved to the winner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrailMention {
    /// The mentioned user.
    pub user_id: Uuid,
    /// The field.
    pub field: String,
    /// When it was created on the loser.
    pub created_at: Timestamp,
    /// Whether the merge inserted a copy on the winner.
    pub copied: bool,
}

/// Everything one merge changed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MergeTrail {
    /// The loser's state before the merge.
    pub loser_state: String,
    /// The loser's title before the merge.
    pub loser_title: String,
    /// The loser's chip state before the merge.
    pub loser_chip_state: Option<String>,
    /// Links repointed to the winner.
    pub repointed: Vec<TrailRepointed>,
    /// Links deleted or dropped.
    pub removed_links: Vec<TrailLink>,
    /// Aliases moved to the winner.
    pub moved_aliases: Vec<String>,
    /// The `merged` alias the merge inserted.
    pub merged_alias: Option<String>,
    /// Tombstones redirected from the loser to the winner.
    pub redirected: Vec<Uuid>,
    /// User mentions moved.
    pub user_mentions: Vec<TrailMention>,
}

/// The input of [`Graph::unmerge`].
#[derive(Debug, Clone, Copy)]
pub struct Unmerge<'a> {
    /// The merged (losing) entity.
    pub loser: Uuid,
    /// The survivor.
    pub winner: Uuid,
    /// The trail [`Graph::merge_recorded`] returned.
    pub trail: &'a MergeTrail,
    /// The end of the undo window.
    pub undo_until: Timestamp,
}

/// What [`Graph::unmerge`] did.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UnmergeOutcome {
    /// Repointed links moved back.
    pub restored_links: Vec<Uuid>,
    /// Deleted or dropped links re-inserted.
    pub recreated_links: Vec<Uuid>,
    /// Links left as they are now.
    pub kept_links: Vec<Uuid>,
    /// The kept links among the repointed ones that no longer exist (deleted since the merge).
    pub kept_deleted: Vec<Uuid>,
    /// Aliases moved back to the loser.
    pub aliases: Vec<String>,
    /// Whether the `merged` alias was removed.
    pub merged_alias_removed: bool,
}

impl Graph {
    /// Reverses one merge, from the [`MergeTrail`] that [`merge_recorded`](Graph::merge_recorded)
    /// returned, in the caller's transaction. The transaction's module owns both entities (the
    /// same rule as [`merge`](Graph::merge), the owner group included).
    ///
    /// Only what the merge changed is reversed; anything edited, moved or deleted since keeps
    /// its newer state and is listed in [`UnmergeOutcome::kept_links`]:
    ///
    /// - the loser gets its state, title and chip state back and `merged_into` is cleared; the
    ///   `merged` alias the merge inserted is removed, the moved aliases and the redirected
    ///   tombstones go back to the loser while they still point at the winner;
    /// - a repointed link moves back to its ends before the merge, only while it still exists
    ///   with the ends the merge gave it and the move violates neither the unique key nor the
    ///   self-link check;
    /// - a deleted or dropped link is re-inserted with its original id and columns unless its
    ///   id or its unique key `(from_id, to_id, kind, source, anchor_key)` exists now;
    /// - the user mention copies the merge inserted on the winner are deleted and the loser's
    ///   rows are re-inserted.
    ///
    /// Emits [`GraphEvent::LinkCreated`] for every re-inserted link, then
    /// [`GraphEvent::EntityUnmerged`]. Moving a link back emits nothing, as repointing does not.
    ///
    /// # Errors
    /// [`GraphError::UnmergeWindowClosed`] when the database's `now()` is past `undo_until`;
    /// [`GraphError::UnmergeConflict`] when the loser is not `merged` into the winner or the
    /// winner is not live (merged again, erased or purged: undo the later merge first);
    /// [`GraphError::NotFound`]; [`GraphError::NotOwner`]; [`GraphError::Invalid`] for a trail
    /// with an unknown state.
    #[tracing::instrument(skip_all, fields(loser = %req.loser, winner = %req.winner))]
    pub async fn unmerge(
        &self,
        tx: &mut Tx,
        req: &Unmerge<'_>,
    ) -> Result<UnmergeOutcome, GraphError> {
        let (loser, winner, trail) = (req.loser, req.winner, req.trail);
        if loser == winner {
            return Err(GraphError::Invalid(
                "an entity cannot be unmerged from itself".into(),
            ));
        }
        let closed: bool = query_scalar("SELECT now() > $1")
            .bind(req.undo_until)
            .fetch_one(&mut **tx)
            .await?;
        if closed {
            return Err(GraphError::UnmergeWindowClosed);
        }
        EntityState::parse(&trail.loser_state)
            .filter(|s| {
                !matches!(
                    s,
                    EntityState::Merged | EntityState::Erased | EntityState::Purged
                )
            })
            .ok_or_else(|| {
                GraphError::Invalid(format!("trail has state `{}`", trail.loser_state))
            })?;
        self.hold(tx, &[loser, winner], &[winner]).await?;
        let rows = read_entities(tx, &[loser, winner], Lock::None).await?;
        let find = |id: Uuid| -> Result<&EntityRow, GraphError> {
            rows.iter().find(|r| r.id == id).ok_or(GraphError::NotFound)
        };
        let (l, w) = (find(loser)?, find(winner)?);
        self.require_row_owner(tx, l)?;
        self.require_row_owner(tx, w)?;
        if l.state()? != EntityState::Merged || l.merged_into != Some(winner) {
            return Err(GraphError::UnmergeConflict(format!(
                "{loser} is not merged into {winner}"
            )));
        }
        if !w.state()?.is_live() {
            return Err(GraphError::UnmergeConflict(format!(
                "{winner} is {}; undo the later merge first",
                w.state()?.as_str()
            )));
        }
        let out: Json<UnmergeOutcome> =
            query_scalar("SELECT wrapt_api_v1.entity_unmerge($1, $2, $3, $4, $5)")
                .bind(loser)
                .bind(winner)
                .bind(Json(trail))
                .bind(req.undo_until)
                .bind(self.origin_if_told(tx)?)
                .fetch_one(&mut **tx)
                .await?;
        let out = out.0;
        for l in &trail.removed_links {
            if out.recreated_links.contains(&l.id) {
                self.emit(
                    tx,
                    GraphEvent::LinkCreated {
                        link_id: l.id,
                        from: l.from_id,
                        to: l.to_id,
                        kind: l.kind.clone(),
                        source: l.source.clone(),
                    },
                )
                .await?;
            }
        }
        self.emit(tx, GraphEvent::EntityUnmerged { loser, winner })
            .await?;
        tracing::debug!(
            restored = out.restored_links.len(),
            recreated = out.recreated_links.len(),
            kept = out.kept_links.len(),
            "merge undone"
        );
        Ok(out)
    }
}
