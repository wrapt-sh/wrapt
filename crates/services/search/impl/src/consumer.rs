//! The `search.indexer` consumer (plan D8): re-indexes an entity on each event its provider
//! declares and on `graph.entity.acl_changed`.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_graph::events::ENTITY_ACL_CHANGED;

use uuid::Uuid;
use wrapt_core::refs::Ref;
use wrapt_search_api::{ProviderError, SearchProvider};

use crate::indexer::{IndexError, Indexer};
use crate::providers::{Providers, union};

/// Entities indexed in one transaction (as in backfill).
const CHUNK: usize = 25;

/// The consumer's name.
pub const CONSUMER_NAME: &str = "search.indexer";

/// The consumer that keeps the index current.
///
/// It does not call `dedupe` (module author guide, dedupe rule): indexing always reads the
/// entity's current state and keeps an unchanged set as it is, so a redelivery is harmless, and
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
    /// Indexes `ids` with `provider` in bounded chunks: a chunk holds its row locks and
    /// documents in memory.
    async fn index(
        &self,
        cx: &HandlerCtx,
        indexer: &Indexer,
        provider: &Arc<dyn SearchProvider>,
        subject: &Ref,
        ids: &[Uuid],
    ) -> Result<(), HandlerError> {
        for chunk in ids.chunks(CHUNK) {
            let results = indexer
                .index_entities(cx.ctx(), provider.as_ref(), chunk)
                .await
                .map_err(handler_error)?;
            for (_, result) in results {
                match result {
                    Ok(outcome) => {
                        tracing::debug!(%subject, ?outcome, "search index updated");
                    }
                    Err(error) => return Err(handler_error(error)),
                }
            }
        }
        Ok(())
    }
}

fn provider_error(e: ProviderError) -> HandlerError {
    match e {
        ProviderError::Retryable(m) => HandlerError::Retryable(m),
        ProviderError::Permanent(m) => HandlerError::Permanent(m),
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
            let indexer = self.providers.indexer(cx.db());
            let also = provider
                .also_affected(cx.ctx(), &event.event_type, event.subject.id)
                .await
                .map_err(provider_error)?;
            // The subject first (it is read first), then what the event also changed, in
            // bounded chunks: a chunk holds its row locks and documents in memory.
            let ids: Vec<_> = std::iter::once(event.subject.id).chain(also).collect();
            self.index(cx, &indexer, provider, &event.subject.reference, &ids)
                .await?;
            // Another provider that declares the event a trigger may own entities the event
            // changes without naming them (a deal's stage is a facet of its company's document,
            // and the company belongs to the Directory's provider).
            for other in self.providers.triggered_by(&event.event_type) {
                if Arc::ptr_eq(other, provider) {
                    continue;
                }
                let ids = other
                    .also_affected(cx.ctx(), &event.event_type, event.subject.id)
                    .await
                    .map_err(provider_error)?;
                self.index(cx, &indexer, other, &event.subject.reference, &ids)
                    .await?;
            }
            Ok(())
        })
    }
}

fn handler_error(error: IndexError) -> HandlerError {
    match error {
        IndexError::Retryable(m) => HandlerError::Retryable(m),
        IndexError::Permanent(m) => HandlerError::Permanent(m),
    }
}
