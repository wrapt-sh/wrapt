//! The `search.indexer` consumer (plan D8): puts an entity into the queue on each event its
//! provider declares and on `graph.entity.acl_changed`, and indexes it at once when its documents
//! are in this process.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_graph::events::ENTITY_ACL_CHANGED;

use sqlx::query;
use wrapt_db::Tx;
use wrapt_search_api::SearchProvider;

use crate::SCHEMA;
use crate::providers::{Providers, union};
use crate::queue::{self, Queue};

/// The consumer's name.
pub const CONSUMER_NAME: &str = "search.indexer";

/// The consumer that keeps the index current.
///
/// It does not call `dedupe` (module author guide, dedupe rule): an entity waits in the queue once,
/// indexing always reads its current state and keeps an unchanged set as it is, so a redelivery is
/// harmless, and
/// skipping the dedupe write keeps the lag low (ADR-0011: lexical lag p95 under 5 s).
#[must_use]
pub fn indexer_consumer(providers: Providers) -> ConsumerSpec {
    let types = union(
        providers
            .trigger_types()
            .into_iter()
            .chain([ENTITY_ACL_CHANGED]),
    );
    ConsumerSpec::new(
        CONSUMER_NAME,
        EventFilter::Types(types),
        Arc::new(IndexerHandler { providers }),
    )
}

struct IndexerHandler {
    providers: Providers,
}

impl IndexerHandler {
    /// Puts the event's subject into the queue of its provider, and of every other provider that
    /// declares the event a trigger: it may own entities the event changes without naming them (a
    /// deal's stage is a facet of its company's document, and the company belongs to the
    /// Directory's provider). Returns those whose documents are here.
    async fn queue(
        &self,
        cx: &HandlerCtx,
        event: &Event,
        provider: &Arc<dyn SearchProvider>,
    ) -> Result<Vec<Arc<dyn SearchProvider>>, wrapt_db::DbError> {
        let others = self
            .providers
            .triggered_by(&event.event_type)
            .into_iter()
            .filter(|other| !Arc::ptr_eq(other, provider))
            .map(|other| (other, false));
        let mut here = Vec::new();
        let mut elsewhere = false;
        let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx()).await?;
        for (provider, itself) in std::iter::once((provider, true)).chain(others) {
            let ids = [event.subject.id];
            let event_type = Some(&*event.event_type);
            queue::put(&mut tx, provider.module(), &ids, event_type, itself).await?;
            if provider.remote() {
                elsewhere = true;
            } else {
                here.push(provider.clone());
            }
        }
        if elsewhere {
            query("SELECT pg_notify($1, $2)")
                .bind(wrapt_jobs::WAKE_CHANNEL)
                .bind(queue::QUEUE_WAKE)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(here)
    }
}

impl EventHandler for IndexerHandler {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(format!(
                    "event type `{}` is not known to this binary",
                    event.event_type
                )));
            }
            let Some(provider) = self.providers.for_ref(&event.subject.reference) else {
                // An entity no provider indexes, such as an ACL change of a task.
                return Ok(());
            };
            let here = self
                .queue(cx, event, &provider)
                .await
                .map_err(|e| HandlerError::retryable(e.to_string()))?;
            // What is in this process is indexed at once. A record that fails waits in the queue,
            // where `QueueRunner` tries it again; the events behind it go on.
            let queue = Queue::new(self.providers.clone(), cx.db().clone(), cx.ctx().clone());
            for provider in here {
                queue
                    .work_off(provider.as_ref(), || Some(Box::new(())))
                    .await
                    .map_err(|e| HandlerError::retryable(e.to_string()))?;
            }
            Ok(())
        })
    }
}
