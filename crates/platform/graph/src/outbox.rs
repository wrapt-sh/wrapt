//! [`OutboxSink`]: graph events become outbox rows in the writing transaction (plan D13).

use futures_core::future::BoxFuture;
use wrapt_db::Tx;
use wrapt_events::Events;

use crate::GraphError;
use crate::events::{GraphEvent, GraphEventSink};

/// The [`GraphEventSink`] of the application: `graph.*` events go to the outbox (ADR-0006) in the
/// transaction of the graph write, so an event commits or rolls back with its change.
///
/// The database function that makes the change writes its event (crate `wrapt-plugin-db`), for the
/// server and for a plugin alike. This sink only says so.
#[derive(Debug, Clone, Copy)]
pub struct OutboxSink;

impl OutboxSink {
    /// The sink for a graph beside `events`, which must know
    /// [`module_events`](crate::events::module_events): it delivers them.
    #[must_use]
    pub fn new(_events: Events) -> Self {
        Self
    }
}

impl GraphEventSink for OutboxSink {
    fn in_database(&self) -> bool {
        true
    }

    fn record<'a>(
        &'a self,
        _tx: &'a mut Tx,
        _event: GraphEvent,
    ) -> BoxFuture<'a, Result<(), GraphError>> {
        Box::pin(async { Ok(()) })
    }
}
