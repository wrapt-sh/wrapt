//! The `crm.prices` consumer (ADR-0111): when Revenue reports a Stripe price as changed
//! (`revenue.price.changed`), every deal that carries the price gets its snapshot refreshed, and
//! open, non-overridden deals are recomputed. An archived price changes only its flag. The event is
//! the only trigger; `dedupe` makes a repeated delivery a no-op. It runs while `crm.enabled` is
//! off, so a cursor never skips a change.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_revenue_api::PriceChangedV1;

use crate::{LateCrm, SCHEMA, service::Service};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const PRICES_CONSUMER: &str = "crm.prices";

const TYPES: &[&str] = &["revenue.price.changed"];

/// The `crm.prices` consumer over the late-bound CRM handles.
#[must_use]
pub fn prices_consumer(late: LateCrm) -> ConsumerSpec {
    ConsumerSpec::new(
        PRICES_CONSUMER,
        EventFilter::Types(TYPES.to_vec()),
        Arc::new(Prices(late)),
    )
}

struct Prices(LateCrm);

fn retryable<T>(_: T) -> HandlerError {
    HandlerError::retryable("the crm price refresh is unavailable")
}

impl EventHandler for Prices {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the price event version is unknown",
                ));
            }
            let payload: PriceChangedV1 = serde_json::from_value(event.payload.clone())
                .map_err(|_| HandlerError::unsupported("the price event payload is invalid"))?;
            let deps = self
                .0
                .deps()
                .ok_or_else(|| HandlerError::retryable("the crm is not wired yet"))?;
            let service = Service::new(deps.clone());
            let system = Ctx::system(PRICES_CONSUMER, deps.clock.clone());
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
                .refresh_price(
                    &mut tx,
                    &system,
                    payload.source_id,
                    &payload.source_key,
                    &payload.price_id,
                )
                .await
                .map_err(|_| retryable(()))?;
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}
