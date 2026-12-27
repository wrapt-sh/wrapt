//! `internet.fetch` and `internet.search` (ADR-0012 item 6, AG3 plan D13 and D14).
//!
//! Both tools are for agent principals only. The policy comes from the egress directory
//! ([`EgressDirectory::policy_for_subject`]) for the thread or loop run the agent works on, so the
//! tools and the sandbox's forward proxy answer from one [`EffectivePolicy`]. The network part of
//! `internet.fetch` sits behind the [`Fetcher`] trait so it can move to an isolated role (ADR-0016,
//! production) without touching the tool; the development implementation, [`HttpFetcher`], runs in
//! the server process with the same address guard as the proxy.
//!
//! * `fetch.rs` is the tool: one record per fetch, the `egress.access` event, denials to the
//!   providers, HTML to Markdown and the untrusted result.
//! * `http.rs` is the in-process [`Fetcher`]: manual redirects, a guarded resolver, size and time
//!   limits.
//! * `search.rs` is the tool over a [`SearchBackend`]; it is registered only when one exists.

mod fetch;
mod http;
mod search;

use std::sync::Arc;

use wrapt_core::Ctx;
use wrapt_egress_api::EgressDirectory;
use wrapt_egress_api::internal::EgressRecord;
use wrapt_mcp_api::ToolSpec;

pub use fetch::{FetchFailure, FetchReport, FetchRequest, Fetched, Fetcher};
pub use http::{HttpFetcher, NameLookup, SystemLookup};
pub use search::{SearchBackend, SearchError, SearchHit};

/// Where the audit row of a fetch goes. `wrapt-app` writes it as a platform audit row attributed
/// to the calling agent (the same row shape as the sandbox proxy's records, channel `fetch`).
pub trait FetchRecorder: Send + Sync {
    /// Records one fetch, allowed or denied. Must not block.
    fn record(&self, cx: &Ctx, record: EgressRecord);
}

/// What the internet tools need.
#[derive(Clone)]
pub struct InternetDeps {
    /// The egress directory (the composite of every provider).
    pub egress: Arc<dyn EgressDirectory>,
    /// The network part of `internet.fetch`.
    pub fetcher: Arc<dyn Fetcher>,
    /// The audit sink of fetches.
    pub recorder: Arc<dyn FetchRecorder>,
    /// The search backend; `internet.search` exists only when this is set.
    pub search: Option<Arc<dyn SearchBackend>>,
}

impl std::fmt::Debug for InternetDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InternetDeps")
            .field("search", &self.search.is_some())
            .finish_non_exhaustive()
    }
}

/// The internet tools: `internet.fetch` always, `internet.search` only with a backend.
#[must_use]
pub fn internet_tools(deps: &InternetDeps) -> Vec<ToolSpec> {
    let mut tools = vec![fetch::spec(deps)];
    if let Some(search) = search::spec(deps) {
        tools.push(search);
    }
    tools
}
