//! The `revenue.connections` consumer (plan DT7c D5): a new Stripe connection becomes a source,
//! and a reconnected one resumes the source that waited for new credentials. It runs while
//! `revenue.enabled` is off, so a cursor never skips a connection; the backfill job it enqueues is
//! what the gate holds back.

use std::sync::{Arc, OnceLock};

use futures_core::future::BoxFuture;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_integrations_api::events::{CONNECTION_CONNECTED, ConnectionConnectedV1};
use wrapt_revenue_api::RevenueError;

use crate::RevenueDeps;

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const CONNECTIONS_CONSUMER: &str = "revenue.connections";

/// The module's dependencies, filled once by the composition root after the platform exists;
/// consumers are registered before it does.
#[derive(Clone, Default)]
pub struct LateRevenue(Arc<OnceLock<RevenueDeps>>);

impl std::fmt::Debug for LateRevenue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateRevenue")
            .field("filled", &self.0.get().is_some())
            .finish()
    }
}

impl LateRevenue {
    /// An empty handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs the dependencies once; returns whether this call installed them.
    pub fn set(&self, deps: RevenueDeps) -> bool {
        self.0.set(deps).is_ok()
    }

    /// The dependencies, once installed.
    #[must_use]
    pub fn get(&self) -> Option<&RevenueDeps> {
        self.0.get()
    }
}

/// The `revenue.connections` consumer over the late-bound dependencies.
#[must_use]
pub fn connection_consumer(late: LateRevenue) -> ConsumerSpec {
    ConsumerSpec::new(
        CONNECTIONS_CONSUMER,
        EventFilter::Types(vec![CONNECTION_CONNECTED]),
        Arc::new(Connections(late)),
    )
}

struct Connections(LateRevenue);

impl EventHandler for Connections {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the connection event version is unknown",
                ));
            }
            let payload: ConnectionConnectedV1 = serde_json::from_value(event.payload.clone())
                .map_err(|_| HandlerError::permanent("the connection event does not decode"))?;
            if payload.connection.provider != "stripe" {
                return Ok(());
            }
            let deps = self
                .0
                .get()
                .ok_or_else(|| HandlerError::retryable("revenue is not wired yet"))?;
            let service = crate::service(deps.clone());
            // The source starts its backfill in the night window (ADR-0074 section 4).
            match service
                .connect_source(
                    cx.ctx(),
                    payload.connection.connection_id,
                    None,
                    None,
                    false,
                    true,
                    None,
                )
                .await
            {
                Ok(_) => Ok(()),
                // The purge fence is set: nothing is written and the event is acknowledged (a
                // purge deletes what it would have made).
                Err(RevenueError::Disabled) => Ok(()),
                // The connection is gone, or not an active Stripe connection, or its key clashes
                // with another source: retrying cannot change that. An admin connects it by hand.
                Err(RevenueError::NotFound | RevenueError::Invalid(_)) => {
                    tracing::warn!("revenue: a Stripe connection could not become a source");
                    Ok(())
                }
                Err(_) => Err(HandlerError::retryable("the revenue store is unavailable")),
            }
        })
    }
}
