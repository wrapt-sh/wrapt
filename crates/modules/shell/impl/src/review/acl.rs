//! D12: proposals and their content-free PC entities copy the target's current ACL.
//!
//! ACL sync preserves proposal versions, so it does not invalidate a reviewer's ETag. A real
//! ACL change advances `updated_at` for the registry source and retention; a replay does not.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_db::Tx;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, dedupe,
};
use wrapt_graph::EntityMetaPatch;
use wrapt_graph::events::ENTITY_ACL_CHANGED;
use wrapt_shell_api::ShellError;

use crate::inbox::internal;
use crate::{LateDeps, ShellDeps};

/// The consumer's name.
pub const REVIEW_ACL: &str = "review.acl";

/// Copies target ACL changes onto proposals and their PC entities in one shell transaction.
#[must_use]
pub fn review_acl_consumer(late: LateDeps) -> ConsumerSpec {
    ConsumerSpec::new(
        REVIEW_ACL,
        EventFilter::Types(vec![ENTITY_ACL_CHANGED]),
        Arc::new(SyncAcl { late }),
    )
}

struct SyncAcl {
    late: LateDeps,
}

impl EventHandler for SyncAcl {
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
            sync(deps, cx, event).await.map_err(|error| match error {
                ShellError::Unavailable(message) | ShellError::Internal(message) => {
                    HandlerError::retryable(message)
                }
                other => HandlerError::permanent(other.to_string()),
            })
        })
    }
}

async fn sync(deps: &ShellDeps, cx: &HandlerCtx, event: &Event) -> Result<(), ShellError> {
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx.ctx())
        .await
        .map_err(internal)?;
    if !dedupe(&mut tx, REVIEW_ACL, event.id)
        .await
        .map_err(internal)?
    {
        tx.commit().await.map_err(internal)?;
        return Ok(());
    }
    // Lock the proposals before reading the current ACL: after waiting on another sync or
    // decision, use a fresh snapshot. Retention cannot remove their PC entities underneath us.
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM shell.proposal WHERE target_id = $1 ORDER BY id FOR UPDATE",
    )
    .bind(event.subject.id)
    .fetch_all(&mut *tx)
    .await
    .map_err(internal)?;
    if !ids.is_empty() {
        let acl = deps
            .graph
            .entity_acl_any(&mut tx, &[event.subject.id])
            .await
            .map_err(internal)?
            .remove(&event.subject.id)
            .ok_or_else(|| internal("proposal target missing from graph"))?
            .acl;
        sqlx::query(
            "UPDATE shell.proposal SET visibility = $2, acl_principals = $3, data_class = $4, \
             updated_at = $5 WHERE id = ANY($1) AND \
             (visibility, acl_principals, data_class) IS DISTINCT FROM ($2, $3, $4)",
        )
        .bind(&ids)
        .bind(acl.visibility.as_str())
        .bind(&acl.principals)
        .bind(acl.data_class.map(DataClass::as_str))
        .bind(deps.clock.now())
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
        for id in ids {
            deps.graph
                .update_entity(
                    &mut tx,
                    id,
                    EntityMetaPatch {
                        acl: Some(acl.clone()),
                        ..Default::default()
                    },
                )
                .await
                .map_err(internal)?;
        }
    }
    // A PC's own ACL event has no proposals targeting it, so it ends here without emitting.
    tx.commit().await.map_err(internal)
}
