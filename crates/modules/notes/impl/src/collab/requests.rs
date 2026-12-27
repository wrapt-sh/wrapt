//! The leader's side of the request queue (plan D10): finds `notes.doc_request` rows that have
//! no result and a deadline in the future, hands each to its document's actor, and records
//! definitive refusals.
//!
//! The actor writes the effect and the result in one fenced transaction after locking the row
//! (`result IS NULL AND deadline > now()`), so a request is applied at most once and never after
//! its caller abandoned it. When the actor reports an uncertain commit or is unavailable, nothing
//! is written; the row stays until a retry succeeds, the caller abandons it, or its deadline
//! passes.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;

use super::leader::CollabRuntime;
use super::ops::{self, Caller, DocRequest, OpError};
use super::registry::{OpenError, OpenPurpose};
use crate::SCHEMA;

const BATCH: i64 = 64;

/// Serves queued requests while this process leads, until `token` is cancelled.
pub(crate) async fn run(runtime: CollabRuntime, wake: Arc<Notify>, token: CancellationToken) {
    let in_flight: Arc<Mutex<HashSet<Uuid>>> = Arc::default();
    let poll = runtime.config().request_poll_interval;
    // Requests being served; they end with the leadership (aborted, never left running).
    let mut serving: JoinSet<()> = JoinSet::new();
    loop {
        tokio::select! {
            () = token.cancelled() => {
                serving.shutdown().await;
                return;
            }
            () = wake.notified() => {}
            () = tokio::time::sleep(poll) => {}
        }
        while serving.try_join_next().is_some() {}
        if !runtime.is_leader() {
            continue;
        }
        let ids = match pending(&runtime).await {
            Ok(ids) => ids,
            Err(error) => {
                tracing::warn!(%error, "the request queue cannot be read");
                continue;
            }
        };
        for id in ids {
            let fresh = in_flight
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(id);
            if !fresh {
                continue;
            }
            let (runtime, in_flight) = (runtime.clone(), Arc::clone(&in_flight));
            serving.spawn(async move {
                serve(&runtime, id).await;
                in_flight
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&id);
            });
        }
    }
}

async fn pending(runtime: &CollabRuntime) -> Result<Vec<Uuid>, wrapt_db::DbError> {
    let cx = Ctx::system("notes.requests", Arc::clone(&runtime.deps().clock));
    let mut tx = Tx::begin(&runtime.deps().db, SCHEMA, &cx).await?;
    let ids = sqlx::query_scalar(
        "SELECT id FROM notes.doc_request
         WHERE result IS NULL AND deadline > now() ORDER BY created_at LIMIT $1",
    )
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await
    .map_err(wrapt_db::DbError::from)?;
    tx.rollback().await?;
    Ok(ids)
}

async fn serve(runtime: &CollabRuntime, id: Uuid) {
    let Some((note, request, caller)) = load(runtime, id).await else {
        return;
    };
    let (Some(request), Some(caller)) = (request, caller) else {
        refuse(
            runtime,
            id,
            &OpError::Refused {
                message: "the request cannot be read".to_owned(),
            },
        )
        .await;
        return;
    };
    // While Notes is not enabled only a system caller (privacy maintenance) is served; the
    // others expire at their deadline.
    let purpose = if caller.principal().is_system() {
        OpenPurpose::Maintenance
    } else {
        OpenPurpose::Editor
    };
    let handle = match runtime.registry().open_for(note, purpose).await {
        Ok(handle) => handle,
        Err(OpenError::NotFound) => {
            refuse(runtime, id, &OpError::NotFound).await;
            return;
        }
        // Not leading any more, not enabled, or temporarily unable: the next poll retries until
        // the deadline.
        Err(
            OpenError::NotLeader
            | OpenError::Capacity
            | OpenError::Unavailable
            | OpenError::Disabled,
        ) => return,
    };
    let r = handle.exec(request, caller, Some(id)).await;
    match r {
        Ok(_) => {}
        // Nothing to write: abandoned (the row is settled), or the outcome is unknown.
        Err(OpError::Abandoned | OpError::Uncertain | OpError::Unavailable) => {}
        Err(error) => refuse(runtime, id, &error).await,
    }
}

type Loaded = (Uuid, Option<DocRequest>, Option<Caller>);

async fn load(runtime: &CollabRuntime, id: Uuid) -> Option<Loaded> {
    let cx = Ctx::system("notes.requests", Arc::clone(&runtime.deps().clock));
    let mut tx = Tx::begin(&runtime.deps().db, SCHEMA, &cx).await.ok()?;
    let row: Option<(Uuid, Value, Value)> = sqlx::query_as(
        "SELECT note_id, body, caller FROM notes.doc_request
         WHERE id = $1 AND result IS NULL AND deadline > now()",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .ok()?;
    let _ = tx.rollback().await;
    let (note, body, caller) = row?;
    Some((
        note,
        serde_json::from_value(body).ok(),
        Caller::from_json(&caller),
    ))
}

/// Records a definitive refusal as the request's result (only while it has none; a refusal
/// applies nothing, so the deadline does not matter).
async fn refuse(runtime: &CollabRuntime, id: Uuid, error: &OpError) {
    let Ok(result) = serde_json::to_value(error) else {
        return;
    };
    let Ok(mut tx) = runtime.fence().begin().await else {
        return;
    };
    // A refusal only records a result; it must land under a purge fence too.
    if crate::fence::exempt(&mut tx).await.is_err() {
        let _ = tx.rollback().await;
        return;
    }
    if ops::write_result(&mut tx, id, &result).await.is_err() {
        let _ = tx.rollback().await;
        return;
    }
    let _ = tx.commit().await;
}
