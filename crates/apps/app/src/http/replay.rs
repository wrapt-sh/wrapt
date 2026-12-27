//! The general idempotency [`ReplayGuard`] (plan KR10b D10; ADR-0004 "Replays never outlive
//! access").
//!
//! The layer has already matched the caller's access fingerprint when it asks. The part the
//! fingerprint cannot see is the entity's own state: its ACL narrowing, a data class, the trash.
//! Every id a stored response declared must be an entity the graph knows and the caller may read
//! now ([`Graph::filter_visible`]); an id the graph does not know refuses.

use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use uuid::Uuid;
use wrapt_core::ErrorCode;
use wrapt_core::auth::Authenticated;
use wrapt_core::time::Clock;
use wrapt_db::Db;
use wrapt_graph::Graph;
use wrapt_http::ApiError;
use wrapt_http::idempotency::{ReplayGuard, StoredOutcome};

/// Allows a replay only while every declared resource is still readable by the caller.
#[derive(Clone)]
pub(crate) struct GraphReplayGuard {
    db: Db,
    graph: Graph,
    clock: Arc<dyn Clock>,
}

impl GraphReplayGuard {
    pub(crate) fn new(db: Db, graph: Graph, clock: Arc<dyn Clock>) -> Self {
        Self { db, graph, clock }
    }
}

impl std::fmt::Debug for GraphReplayGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GraphReplayGuard").finish_non_exhaustive()
    }
}

impl ReplayGuard for GraphReplayGuard {
    fn may_replay<'a>(
        &'a self,
        current: &'a Authenticated,
        stored: &'a StoredOutcome,
    ) -> Pin<Box<dyn Future<Output = Result<bool, ApiError>> + Send + 'a>> {
        Box::pin(async move {
            let declared: HashSet<Uuid> = stored.resource_ids.iter().copied().collect();
            if declared.is_empty() {
                return Ok(true);
            }
            let ids: Vec<Uuid> = declared.iter().copied().collect();
            let cx = wrapt_core::Ctx::builder(
                current.actor(),
                Arc::clone(&current.principal),
                self.clock.clone(),
            )
            .build()
            .map_err(|_| ApiError::from_code(ErrorCode::Internal))?;
            let mut tx = wrapt_db::Tx::begin(&self.db, wrapt_graph::SCHEMA, &cx).await?;
            let visible = self
                .graph
                .filter_visible(&mut tx, cx.principal(), &ids)
                .await
                .map_err(|_| ApiError::from_code(ErrorCode::Internal))?;
            Ok(visible.len() == declared.len())
        })
    }
}
