//! The subject's lifecycle (plan D10): a merge repoints comments and Inbox items to the
//! survivor; retention deletes the comments of purged and erased subjects. Soft delete and
//! restore of the subject need nothing: reads already hide comments while the subject is
//! unreadable.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, dedupe,
};
use wrapt_graph::events::{ENTITY_MERGED, EntityMergedV1};
use wrapt_graph::{Access, EntityState, GraphError};
use wrapt_shell_api::ShellError;

use crate::inbox::internal;
use crate::{LateDeps, ShellDeps};

/// The consumer's name.
pub const COMMENTS_MERGED: &str = "comments.merged";

/// The consumer `comments.merged`: on `graph.entity.merged` it moves the loser's comments and
/// Inbox items to the winner and writes the comments' `[[REF]]` links again from the winner
/// (a merge drops the loser's `mention:` links, ADR-0008).
#[must_use]
pub fn comments_merged_consumer(late: LateDeps) -> ConsumerSpec {
    ConsumerSpec::new(
        COMMENTS_MERGED,
        EventFilter::Types(vec![ENTITY_MERGED]),
        Arc::new(Merged { late }),
    )
}

struct Merged {
    late: LateDeps,
}

impl EventHandler for Merged {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            let Some(deps) = self.late.get() else {
                return Err(HandlerError::retryable("the shell is not wired yet"));
            };
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the event type or version is unknown to this binary",
                ));
            }
            let merged: EntityMergedV1 = serde_json::from_value(event.payload.clone())
                .map_err(|e| HandlerError::permanent(format!("bad merge payload: {e}")))?;
            repoint(deps, cx, event, &merged)
                .await
                .map_err(|e| match e {
                    ShellError::Unavailable(m) | ShellError::Internal(m) => {
                        HandlerError::retryable(m)
                    }
                    other => HandlerError::permanent(other.to_string()),
                })
        })
    }
}

async fn repoint(
    deps: &ShellDeps,
    cx: &HandlerCtx,
    event: &Event,
    merged: &EntityMergedV1,
) -> Result<(), ShellError> {
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx.ctx())
        .await
        .map_err(internal)?;
    if !dedupe(&mut tx, COMMENTS_MERGED, event.id)
        .await
        .map_err(internal)?
    {
        tx.commit().await.map_err(internal)?;
        return Ok(());
    }
    let (loser, winner) = (merged.loser.id, merged.winner.id);
    let winner_ref = merged.winner.reference.as_str();
    let moved: Vec<(Uuid, String)> = sqlx::query_as(
        "UPDATE shell.comment SET subject_id = $2, subject_ref = $3 WHERE subject_id = $1 \
         RETURNING id, body_md",
    )
    .bind(loser)
    .bind(winner)
    .bind(winner_ref)
    .fetch_all(&mut *tx)
    .await
    .map_err(internal)?;
    sqlx::query(
        "UPDATE shell.inbox_item SET subject_id = $2, subject_ref = $3 WHERE subject_id = $1",
    )
    .bind(loser)
    .bind(winner)
    .bind(winner_ref)
    .execute(&mut *tx)
    .await
    .map_err(internal)?;
    sqlx::query("UPDATE shell.inbox_occurrence SET subject_id = $2 WHERE subject_id = $1")
        .bind(loser)
        .bind(winner)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    for (id, body) in moved {
        let field = format!("comment:{id}");
        match deps
            .graph
            .sync_mentions_in_markdown(&mut tx, Access::System, winner, &field, &body)
            .await
        {
            Ok(_) => {}
            // The survivor was erased or purged meanwhile; retention removes the comments.
            Err(GraphError::InvalidState(_) | GraphError::NotFound) => {
                tracing::warn!(comment = %id, "the merge survivor is gone; links not rewritten");
            }
            Err(other) => return Err(internal(other)),
        }
    }
    tx.commit().await.map_err(internal)?;
    Ok(())
}

/// How many subjects one retention round looks at.
const BATCH: i64 = 500;

/// Deletes the comments (roots and replies) whose subject is purged or erased (plan D10,
/// ADR-0019). Run by `ShellPrivacy::expire` (the sweeper). Returns how many comments it deleted.
///
/// # Errors
/// [`ShellError::Internal`] for a storage failure.
pub async fn delete_comments_of_gone_subjects(
    deps: &ShellDeps,
    cx: &Ctx,
) -> Result<u64, ShellError> {
    let mut deleted = 0;
    let mut after = Uuid::nil();
    loop {
        let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
            .await
            .map_err(internal)?;
        let subjects: Vec<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT subject_id FROM shell.comment WHERE subject_id > $1 \
             ORDER BY subject_id LIMIT $2",
        )
        .bind(after)
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await
        .map_err(internal)?;
        let Some(last) = subjects.last().copied() else {
            tx.rollback().await.map_err(internal)?;
            return Ok(deleted);
        };
        let states = deps
            .graph
            .entity_states(&mut tx, &subjects)
            .await
            .map_err(internal)?;
        let gone: Vec<Uuid> = subjects
            .iter()
            .copied()
            .filter(|id| {
                matches!(
                    states.get(id),
                    Some(EntityState::Purged | EntityState::Erased)
                )
            })
            .collect();
        if !gone.is_empty() {
            let done = sqlx::query("DELETE FROM shell.comment WHERE subject_id = ANY($1)")
                .bind(&gone)
                .execute(&mut *tx)
                .await
                .map_err(internal)?;
            deleted += done.rows_affected();
        }
        tx.commit().await.map_err(internal)?;
        after = last;
    }
}
