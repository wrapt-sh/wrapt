//! The `crm.timeline` consumer (CC4 D11): turns the CRM's own events and note links into
//! timeline items. Each event is applied once (`dedupe`), and every item has its own
//! `dedupe_key`, so a replay of the feed changes nothing. It runs while `crm.enabled` is off, so
//! a cursor never skips events.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use wrapt_db::Tx;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};

use crate::{LateCrm, SCHEMA, service::Service};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const TIMELINE_CONSUMER: &str = "crm.timeline";

const TYPES: &[&str] = &[
    "crm.company.created",
    "crm.company.updated",
    "crm.company.deleted",
    "crm.company.restored",
    "crm.deal.created",
    "crm.deal.stage_changed",
    "crm.deal.owner_changed",
    "crm.deal.closed",
    "crm.deal.reopened",
    // The back-fill triggers (CC5 D12): they write no item.
    "crm.company.domain_added",
    "crm.company_account.linked",
    "graph.link.created",
    "graph.link.deleted",
];

/// The `crm.timeline` consumer over the late-bound CRM handles.
#[must_use]
pub fn timeline_consumer(late: LateCrm) -> ConsumerSpec {
    ConsumerSpec::new(
        TIMELINE_CONSUMER,
        EventFilter::Types(TYPES.to_vec()),
        Arc::new(Timeline(late)),
    )
}

struct Timeline(LateCrm);

fn retryable<T>(_: T) -> HandlerError {
    HandlerError::retryable("the crm timeline is unavailable")
}

impl EventHandler for Timeline {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the timeline event version is unknown",
                ));
            }
            let deps = self
                .0
                .deps()
                .ok_or_else(|| HandlerError::retryable("the crm is not wired yet"))?;
            let service = Service::new(deps.clone());
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            if !crate::fence::dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            service
                .record_event(&mut tx, event)
                .await
                .map_err(retryable)?;
            if matches!(
                event.event_type.as_str(),
                "crm.company.domain_added" | "crm.company_account.linked"
            ) {
                service
                    .enqueue_backfill(&mut tx, event.subject.id, event.id)
                    .await
                    .map_err(retryable)?;
            }
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}
