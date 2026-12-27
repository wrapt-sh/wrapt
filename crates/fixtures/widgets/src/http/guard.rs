//! `WidgetReplayGuard`: an idempotent replay of a widget response is allowed only while every
//! widget or gadget it carries is still readable by the current caller (ADR-0004 D10).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use uuid::Uuid;
use wrapt_core::ErrorCode;
use wrapt_core::auth::Authenticated;
use wrapt_db::Tx;
use wrapt_http::ApiError;
use wrapt_http::idempotency::{ReplayGuard, StoredOutcome};

use super::WidgetsHttp;
use super::service::{readable, visible_gadgets};
use crate::SCHEMA;

/// The replay guard of the widgets resource. The access fingerprint (principal-level changes)
/// is checked by the layer first; this checks the part the fingerprint cannot see: a widget's own
/// ACL narrowing, or the widget going to the trash.
#[derive(Debug, Clone)]
pub struct WidgetReplayGuard {
    state: WidgetsHttp,
}

impl WidgetReplayGuard {
    /// A guard that reads through `state`'s database and the current caller's principal.
    #[must_use]
    pub fn new(state: WidgetsHttp) -> Self {
        Self { state }
    }
}

impl ReplayGuard for WidgetReplayGuard {
    fn may_replay<'a>(
        &'a self,
        current: &'a Authenticated,
        stored: &'a StoredOutcome,
    ) -> Pin<Box<dyn Future<Output = Result<bool, ApiError>> + Send + 'a>> {
        Box::pin(async move {
            let mut ids: Vec<Uuid> = stored.resource_ids.clone();
            ids.sort_unstable();
            ids.dedup();
            if ids.is_empty() {
                return Ok(true);
            }
            let ctx = wrapt_core::Ctx::builder(
                current.actor(),
                Arc::clone(&current.principal),
                self.state.clock.clone(),
            )
            .build()
            .map_err(|_| ApiError::from_code(ErrorCode::Internal))?;
            let principal = ctx.principal();
            let mut tx = Tx::begin(&self.state.db, SCHEMA, &ctx).await?;
            // Ids are unique across entities: each declared id is a live readable widget or a
            // gadget the caller may know exists (the check that shows a gadget key at all).
            let widgets = readable(&mut tx, principal, &ids).await?;
            let rest: Vec<Uuid> = ids
                .iter()
                .copied()
                .filter(|id| !widgets.contains(id))
                .collect();
            if rest.is_empty() {
                return Ok(true);
            }
            let gadgets = visible_gadgets(&mut tx, principal, &rest).await?;
            Ok(rest.iter().all(|id| gadgets.contains(id)))
        })
    }
}
