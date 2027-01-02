//! The search contract (ADR-0011, contract C12): what a module hands the platform
//! index and what a caller gets back.
//!
//! * [`SearchProvider`] is implemented by a module's implementation crate. Per entity it returns
//!   the full set of documents ([`EntityDocs`] of [`SearchDoc`]s); the platform indexer
//!   (`wrapt-search`) is the only writer of the index.
//! * [`SearchService`] runs a query as the calling principal: [`SearchRequest`] in,
//!   [`SearchResults`] out, [`SearchError`] when it fails.
//!
//! The crate has no IO dependencies (ADR-0002): no sqlx, axum or tokio.

#![warn(missing_docs)]

mod dto;
mod error;
mod provider;
mod request;

pub use dto::{Chip, Highlights, SearchGroup, SearchHit, SearchResults};
pub use error::{ProviderError, SearchError};
pub use provider::{
    Anchor, DocAcl, EntityDocs, IndexHold, Lang, Part, RemoteSearchProvider, SearchDoc,
    SearchProvider, Visibility, serve_search_provider,
};
pub use request::{
    FacetCondition, FacetFilter, FacetOp, Group, Mode, SearchRequest, ValidatedRequest, bounds,
};

use async_trait::async_trait;
use wrapt_core::Ctx;

/// Runs searches as the caller (ADR-0011, ADR-0009).
#[wrapt_core::contract(remote = "search")]
#[async_trait]
pub trait SearchService: Send + Sync {
    /// Runs one query. The caller's visibility is applied in the retrieval and again against the
    /// link graph; a hit the caller cannot see is never returned, counted or ranked.
    async fn query(&self, cx: &Ctx, req: SearchRequest) -> Result<SearchResults, SearchError>;

    /// Deletes every search document of `module` (the `module` the provider reports; the
    /// entity-state rows of those documents go with them) and returns how many documents went.
    /// For uninstalling a module's data. Idempotent: a second call returns 0. The default does
    /// nothing and returns 0, for fakes that have no index.
    ///
    /// # Errors
    /// [`SearchError::Internal`] on a database failure.
    async fn purge_module(&self, _cx: &Ctx, _module: &str) -> Result<u64, SearchError> {
        Ok(0)
    }
}
