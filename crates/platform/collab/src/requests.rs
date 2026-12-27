//! The leader's side of the request queue (plan D10): finds `doc_request` rows that have no
//! result and a deadline in the future, hands each to its document's actor, and records
//! definitive refusals.
//!
//! The actor writes the effect and the result in one fenced transaction after claiming the row,
//! so a request is applied at most once and never after its caller abandoned it. When the actor
//! reports an uncertain commit or is unavailable, nothing is written; the row stays until a retry
//! succeeds, the caller abandons it, or its deadline passes.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;

use crate::caller::Caller;
use crate::error::CollabError;
use crate::leader::CollabRuntime;
use crate::ops::{self, DocRequest, OpError};
use crate::registry::OpenError;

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

fn system(runtime: &CollabRuntime) -> Ctx {
    let deps = runtime.deps();
    Ctx::system(
        format!("{}.requests", deps.store.schema()),
        Arc::clone(&deps.clock),
    )
}

async fn pending(runtime: &CollabRuntime) -> Result<Vec<Uuid>, CollabError> {
    let deps = runtime.deps();
    let mut tx = Tx::begin(&deps.db, deps.store.schema(), &system(runtime)).await?;
    let ids = deps.store.pending_requests(&mut tx, BATCH).await;
    let _ = tx.rollback().await;
    ids
}

async fn serve(runtime: &CollabRuntime, id: Uuid) {
    let Some(queued) = load(runtime, id).await else {
        return;
    };
    let Some(caller) = Caller::from_json(&queued.caller) else {
        ops::refuse(
            runtime,
            id,
            &OpError::Refused {
                message: "the request cannot be read".to_owned(),
            },
        )
        .await;
        return;
    };
    let handle = match runtime.registry().open(queued.doc).await {
        Ok(handle) => handle,
        Err(OpenError::NotFound) => {
            ops::refuse(runtime, id, &OpError::NotFound).await;
            return;
        }
        // Not leading any more, or temporarily unable: the next poll retries until the deadline.
        Err(OpenError::NotLeader | OpenError::Capacity | OpenError::Unavailable) => return,
    };
    let request = DocRequest::new(queued.kind, queued.body);
    match handle.exec(request, caller, Some(id)).await {
        Ok(_) => {}
        // Nothing to write: abandoned (the row is settled), or the outcome is unknown.
        Err(OpError::Abandoned | OpError::Uncertain | OpError::Unavailable) => {}
        Err(error) => ops::refuse(runtime, id, &error).await,
    }
}

async fn load(runtime: &CollabRuntime, id: Uuid) -> Option<crate::store::QueuedRequest> {
    let deps = runtime.deps();
    let mut tx = Tx::begin(&deps.db, deps.store.schema(), &system(runtime))
        .await
        .ok()?;
    let queued = deps.store.load_request(&mut tx, id).await.ok().flatten();
    let _ = tx.rollback().await;
    queued
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::testing::null_deps;

    #[tokio::test]
    async fn a_standby_does_not_touch_the_queue_and_the_dispatcher_stops_on_cancel() {
        // The database is not there: a leader would log a failed read; a standby never reads.
        let runtime = CollabRuntime::new(null_deps());
        let token = CancellationToken::new();
        let wake = Arc::new(Notify::new());
        let task = tokio::spawn(run(runtime.clone(), Arc::clone(&wake), token.clone()));
        wake.notify_one();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!runtime.is_leader());
        token.cancel();
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the dispatcher stops")
            .unwrap();
    }

    #[tokio::test]
    async fn a_request_that_cannot_be_read_is_not_served() {
        let runtime = CollabRuntime::new(null_deps());
        runtime.fence().lead(1);
        // No database: `load` yields nothing and `serve` returns without panicking.
        serve(&runtime, Uuid::now_v7()).await;
    }
}
