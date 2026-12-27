//! The late-bound [`StripeEvents`] (plan DT7c D4): the connector is built before the Revenue
//! module, so the composition root hands it this handle and the Revenue adapter binds its
//! implementation into it afterwards.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::StripeEvents;
use wrapt_integrations_api::sdk::ConnectionInfo;
use wrapt_integrations_api::stripe::{EventVia, StripeEventEnvelope};

/// A [`StripeEvents`] that forwards to the implementation bound later. Until one is bound every
/// call is [`IntegrationsError::Unavailable`], so a webhook delivery is retried rather than lost.
#[derive(Default)]
pub struct LateStripeEvents {
    inner: OnceLock<Arc<dyn StripeEvents>>,
}

impl std::fmt::Debug for LateStripeEvents {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateStripeEvents")
            .field("bound", &self.is_bound())
            .finish()
    }
}

impl LateStripeEvents {
    /// An unbound handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the implementation. A second call keeps the first.
    pub fn bind(&self, events: Arc<dyn StripeEvents>) {
        let _ = self.inner.set(events);
    }

    /// Whether an implementation is bound.
    #[must_use]
    pub fn is_bound(&self) -> bool {
        self.inner.get().is_some()
    }
}

#[async_trait]
impl StripeEvents for LateStripeEvents {
    async fn event(
        &self,
        cx: &Ctx,
        connection: &ConnectionInfo,
        event: StripeEventEnvelope,
        via: EventVia,
    ) -> Result<(), IntegrationsError> {
        match self.inner.get() {
            Some(events) => events.event(cx, connection, event, via).await,
            None => Err(IntegrationsError::Unavailable),
        }
    }

    async fn gap_exceeded(
        &self,
        cx: &Ctx,
        connection: &ConnectionInfo,
        since: Timestamp,
    ) -> Result<(), IntegrationsError> {
        match self.inner.get() {
            Some(events) => events.gap_exceeded(cx, connection, since).await,
            None => Err(IntegrationsError::Unavailable),
        }
    }
}
