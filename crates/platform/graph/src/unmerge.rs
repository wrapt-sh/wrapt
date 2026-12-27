//! `unmerge`: reverses a merge from its trail (ADR-0008 as amended by ADR-0126).

use serde::{Deserialize, Serialize};
use sqlx::{FromRow, query, query_scalar};
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;

use crate::entity::{EntityRow, lock_entities_after_mention_sources};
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
        let state = EntityState::parse(&trail.loser_state)
            .filter(|s| {
                !matches!(
                    s,
                    EntityState::Merged | EntityState::Erased | EntityState::Purged
                )
            })
            .ok_or_else(|| {
                GraphError::Invalid(format!("trail has state `{}`", trail.loser_state))
            })?;
        let rows = lock_entities_after_mention_sources(tx, &[loser, winner], &[winner]).await?;
        let find = |id: Uuid| -> Result<&EntityRow, GraphError> {
            rows.iter().find(|r| r.id == id).ok_or(GraphError::NotFound)
        };
        let (l, w) = (find(loser)?, find(winner)?);
        self.require_row_owner(tx, l)?;
        self.require_row_owner(tx, w)?;
        let merged_into: Option<Uuid> =
            query_scalar("SELECT merged_into FROM graph.entity WHERE id = $1")
                .bind(loser)
                .fetch_one(&mut **tx)
                .await?;
        if l.state != EntityState::Merged || merged_into != Some(winner) {
            return Err(GraphError::UnmergeConflict(format!(
                "{loser} is not merged into {winner}"
            )));
        }
        if !w.state.is_live() {
            return Err(GraphError::UnmergeConflict(format!(
                "{winner} is {}; undo the later merge first",
                w.state.as_str()
            )));
        }
        let mut out = UnmergeOutcome::default();

        // the loser, its aliases and the tombstones that were redirected
        query(
            "UPDATE graph.entity SET state = $2, title = $3, chip_state = $4, merged_into = NULL, \
             updated_at = now() WHERE id = $1",
        )
        .bind(loser)
        .bind(state.as_str())
        .bind(&trail.loser_title)
        .bind(&trail.loser_chip_state)
        .execute(&mut **tx)
        .await?;
        if let Some(alias) = &trail.merged_alias {
            out.merged_alias_removed = query(
                "DELETE FROM graph.alias WHERE alias = $1 AND entity_id = $2 AND reason = 'merged'",
            )
            .bind(alias)
            .bind(winner)
            .execute(&mut **tx)
            .await?
            .rows_affected()
                == 1;
        }
        out.aliases = query_scalar(
            "UPDATE graph.alias SET entity_id = $1 WHERE alias = ANY($3) AND entity_id = $2 \
             RETURNING alias",
        )
        .bind(loser)
        .bind(winner)
        .bind(&trail.moved_aliases)
        .fetch_all(&mut **tx)
        .await?;
        query(
            "UPDATE graph.entity SET merged_into = $1, updated_at = now() \
             WHERE id = ANY($3) AND merged_into = $2",
        )
        .bind(loser)
        .bind(winner)
        .bind(&trail.redirected)
        .execute(&mut **tx)
        .await?;

        // links that were repointed move back while they are as the merge left them
        for r in &trail.repointed {
            let moved: Option<Uuid> = query_scalar(
                "UPDATE graph.link l SET from_id = $2, to_id = $3 \
                 WHERE l.id = $1 AND l.from_id = $4 AND l.to_id = $5 AND $2 <> $3 \
                 AND NOT EXISTS (SELECT 1 FROM graph.link x WHERE x.from_id = $2 \
                   AND x.to_id = $3 AND x.kind = l.kind AND x.source = l.source \
                   AND x.anchor_key = l.anchor_key AND x.id <> l.id) \
                 RETURNING l.id",
            )
            .bind(r.id)
            .bind(r.from_before)
            .bind(r.to_before)
            .bind(r.from_after)
            .bind(r.to_after)
            .fetch_optional(&mut **tx)
            .await?;
            if moved.is_some() {
                out.restored_links.push(r.id);
            } else {
                out.kept_links.push(r.id);
                let exists: bool =
                    query_scalar("SELECT EXISTS (SELECT 1 FROM graph.link WHERE id = $1)")
                        .bind(r.id)
                        .fetch_one(&mut **tx)
                        .await?;
                if !exists {
                    out.kept_deleted.push(r.id);
                }
            }
        }

        // links the merge deleted or dropped come back unless their id or key is taken
        let mut created = Vec::new();
        for l in &trail.removed_links {
            let inserted: Option<Uuid> = query_scalar(
                "INSERT INTO graph.link (id, from_id, to_id, kind, source, anchor, anchor_key, \
                 created_by, created_via, created_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
                 ON CONFLICT DO NOTHING RETURNING id",
            )
            .bind(l.id)
            .bind(l.from_id)
            .bind(l.to_id)
            .bind(&l.kind)
            .bind(&l.source)
            .bind(&l.anchor)
            .bind(&l.anchor_key)
            .bind(l.created_by)
            .bind(&l.created_via)
            .bind(l.created_at)
            .fetch_optional(&mut **tx)
            .await?;
            if inserted.is_some() {
                out.recreated_links.push(l.id);
                created.push(GraphEvent::LinkCreated {
                    link_id: l.id,
                    from: l.from_id,
                    to: l.to_id,
                    kind: l.kind.clone(),
                    source: l.source.clone(),
                });
            } else {
                out.kept_links.push(l.id);
            }
        }

        // user mentions: only the copies the merge inserted leave the winner
        for m in &trail.user_mentions {
            if m.copied {
                query(
                    "DELETE FROM graph.user_mention \
                     WHERE entity_id = $1 AND user_id = $2 AND field = $3",
                )
                .bind(winner)
                .bind(m.user_id)
                .bind(&m.field)
                .execute(&mut **tx)
                .await?;
            }
            query(
                "INSERT INTO graph.user_mention (entity_id, user_id, field, created_at) \
                 VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
            )
            .bind(loser)
            .bind(m.user_id)
            .bind(&m.field)
            .bind(m.created_at)
            .execute(&mut **tx)
            .await?;
        }

        created.push(GraphEvent::EntityUnmerged { loser, winner });
        self.emit_many(tx, created).await?;
        tracing::debug!(
            restored = out.restored_links.len(),
            recreated = out.recreated_links.len(),
            kept = out.kept_links.len(),
            "merge undone"
        );
        Ok(out)
    }
}
