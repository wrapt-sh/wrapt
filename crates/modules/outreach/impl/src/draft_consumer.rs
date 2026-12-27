//! The `outreach.draft_closed` consumer (ADR-0090 events, plan Task 11): when a proposal of kind
//! `outreach.send` is rejected, withdrawn or expires, its draft closes (`rejected` or `expired`)
//! and the draft's body is cleared. A send that applied closes the draft in the apply
//! transaction, so it needs no event.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use wrapt_db::Tx;
use wrapt_events::{
    ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError, dedupe,
};
use wrapt_outreach_api::SEND_KIND;
use wrapt_shell_api::events::{
    PROPOSAL_EXPIRED, PROPOSAL_REJECTED, PROPOSAL_WITHDRAWN, ProposalEventV1,
};

use crate::fence;
use crate::service::Service;
use crate::{LateOutreach, SCHEMA, repo};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const DRAFT_CLOSED_CONSUMER: &str = "outreach.draft_closed";

/// The `outreach.draft_closed` consumer over the late-bound module handles.
#[must_use]
pub fn draft_consumer(late: LateOutreach) -> ConsumerSpec {
    ConsumerSpec::new(
        DRAFT_CLOSED_CONSUMER,
        EventFilter::Types(vec![
            PROPOSAL_REJECTED,
            PROPOSAL_WITHDRAWN,
            PROPOSAL_EXPIRED,
        ]),
        Arc::new(Closed(late)),
    )
}

struct Closed(LateOutreach);

fn retryable<E: std::fmt::Display>(error: E) -> HandlerError {
    tracing::warn!(%error, "outreach.draft_closed: the draft could not be closed");
    HandlerError::retryable("the Outreach drafts are unavailable")
}

impl EventHandler for Closed {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the proposal event version is unknown",
                ));
            }
            let deps = self
                .0
                .deps()
                .cloned()
                .ok_or_else(|| HandlerError::retryable("outreach is not wired yet"))?;
            let payload: ProposalEventV1 = serde_json::from_value(event.payload.clone())
                .map_err(|_| HandlerError::unsupported("the proposal payload is malformed"))?;
            if payload.kind != SEND_KIND {
                return Ok(());
            }
            let status = if event.event_type == PROPOSAL_EXPIRED {
                "expired"
            } else {
                "rejected"
            };
            let service = Service::new(deps);
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            // The purge fence: defer the event (cursor kept, no attempt burned) and write nothing.
            if fence::is_set(&mut tx).await.map_err(retryable)? {
                let _ = tx.rollback().await;
                return Err(HandlerError::defer("the purge fence is set"));
            }
            if !dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            let key = payload.key.to_string();
            if let Some(draft) = repo::draft_of_proposal(&mut tx, &key)
                .await
                .map_err(retryable)?
            {
                service
                    .close_draft(&mut tx, draft, status, event.occurred_at)
                    .await
                    .map_err(retryable)?;
            }
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}
