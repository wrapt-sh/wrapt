//! What the service tier needs from the process once everything is built (PL8): the events handle
//! (to publish plugin events and to tell an admin), the authorization of a delivery, and which
//! event types are public. The plugins service is built before the events registry is complete
//! (its consumer is registered with the other consumers), so these arrive through one late
//! binding, [`Plugins::bind_service_runtime`]. Until it is bound nothing is delivered and nothing
//! is published: the service tier fails closed.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use wrapt_events::{Event, Events};
use wrapt_plugins_api::{PluginsError, ServiceAccountSpec};

use crate::service::Plugins;

/// Decides whether a plugin may be told about an event (PL8 D4, A7). The composition root
/// implements it with the current ACL of the event's object and the plugin's token reach.
#[async_trait]
pub trait WebhookAccess: Send + Sync {
    /// Whether a plugin holding exactly `grant` (its approved scopes, data classes and projects
    /// now) may read the object `event` is about **now**. A failure to decide is an error, never
    /// `true`.
    ///
    /// # Errors
    /// `Unavailable` or `Internal` when the ACL could not be read.
    async fn may_receive(
        &self,
        grant: &ServiceAccountSpec,
        event: &Event,
    ) -> Result<bool, PluginsError>;
}

/// The late-bound pieces. Build it with [`ServiceRuntime::new`].
#[derive(Clone)]
pub struct ServiceRuntime {
    pub(crate) events: Events,
    pub(crate) access: Arc<dyn WebhookAccess>,
    /// The event types registered `webhook_public`.
    pub(crate) public_types: BTreeSet<String>,
    /// Every registered event type: a plugin never publishes one of these.
    pub(crate) registered_types: BTreeSet<String>,
    /// Whether a committed delivery is attempted at once by a background task (the scheduled
    /// sweep still runs every minute); tests turn it off and call
    /// [`Plugins::deliver_due`] themselves.
    pub(crate) eager: bool,
    /// Admits an eager delivery task and holds it for its life (the move's admission barrier,
    /// OV4f D2 step 5); `None` admits everything.
    pub(crate) delivery_gate: Option<DeliveryGate>,
}

/// What an admitted eager delivery task holds until it ends.
pub type DeliveryHold = Box<dyn std::any::Any + Send + Sync>;

/// Admits one eager delivery task: `Some(hold)` to run it, `None` to leave the delivery to the
/// scheduled sweep (the instance is moving).
pub type DeliveryGate = Arc<dyn Fn() -> Option<DeliveryHold> + Send + Sync>;

impl ServiceRuntime {
    /// The runtime over a built `events` registry and an access decision.
    #[must_use]
    pub fn new(events: Events, access: Arc<dyn WebhookAccess>, eager: bool) -> Self {
        let catalog = events.catalog();
        Self {
            public_types: catalog
                .iter()
                .filter(|t| t.webhook_public)
                .map(|t| t.event_type.to_string())
                .collect(),
            registered_types: catalog.iter().map(|t| t.event_type.to_string()).collect(),
            events,
            access,
            eager,
            delivery_gate: None,
        }
    }

    /// Sets the gate every eager delivery task passes.
    #[must_use]
    pub fn with_delivery_gate(mut self, gate: DeliveryGate) -> Self {
        self.delivery_gate = Some(gate);
        self
    }
}

impl std::fmt::Debug for ServiceRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceRuntime")
            .field("eager", &self.eager)
            .finish_non_exhaustive()
    }
}

impl Plugins {
    /// Binds the runtime; the first binding wins. Returns whether this call bound it.
    pub fn bind_service_runtime(&self, runtime: ServiceRuntime) -> bool {
        self.runtime.set(runtime).is_ok()
    }

    pub(crate) fn service_runtime(&self) -> Option<&ServiceRuntime> {
        self.runtime.get()
    }
}
