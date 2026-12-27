//! The platform tools (plan D14): `wrapt.whoami`, `wrapt.get` and `links.list`. They are the
//! core toolset every agent has; they read the link graph and identity through those crates'
//! public functions and never touch a module's tables.

mod get;
mod internet;
mod links;
mod whoami;

pub use internet::{
    FetchFailure, FetchRecorder, FetchReport, FetchRequest, Fetched, Fetcher, HttpFetcher,
    InternetDeps, NameLookup, SearchBackend, SearchError, SearchHit, SystemLookup, internet_tools,
};
use wrapt_db::{Db, Tx};
use wrapt_graph::Graph;
use wrapt_identity::Identity;
use wrapt_mcp_api::{ToolCall, ToolError, ToolSpec};

/// What the platform tools need: the database for graph reads, the graph, and identity.
#[derive(Clone)]
pub struct PlatformDeps {
    /// The database (graph reads run in a transaction of the graph schema, rolled back).
    pub db: Db,
    /// The link graph (`resolve`, `links`).
    pub graph: Graph,
    /// Identity (`me`).
    pub identity: Identity,
}

impl std::fmt::Debug for PlatformDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlatformDeps").finish_non_exhaustive()
    }
}

/// The three platform tools, in the core toolset, always loaded: `wrapt.whoami`,
/// `wrapt.get` and `links.list`.
#[must_use]
pub fn platform_tools(deps: &PlatformDeps) -> Vec<ToolSpec> {
    platform_tools_with(deps, None)
}

/// [`platform_tools`] whose `wrapt.whoami` also shows the projects the caller reaches and the
/// modules switched off in them (ADR-0112), read through `projects`.
#[must_use]
pub fn platform_tools_with(
    deps: &PlatformDeps,
    projects: Option<std::sync::Arc<dyn crate::projects::ProjectsInfo>>,
) -> Vec<ToolSpec> {
    vec![
        whoami::spec(deps, projects),
        get::spec(deps),
        links::spec(deps),
    ]
}

/// Parses the arguments of a call that already passed the input schema.
fn parse_args<T: serde::de::DeserializeOwned>(call: &ToolCall) -> Result<T, ToolError> {
    serde_json::from_value(call.args.clone()).map_err(|_| {
        ToolError::new(
            wrapt_core::ErrorCode::ValidationFailed,
            "the arguments do not match the input schema",
        )
    })
}

/// Runs `work` in a read transaction of the graph schema and rolls it back afterwards.
async fn read_graph<T>(
    db: &Db,
    call: &ToolCall,
    work: impl AsyncFnOnce(&mut Tx) -> Result<T, ToolError>,
) -> Result<T, ToolError> {
    let mut tx = Tx::begin(db, wrapt_graph::SCHEMA, &call.cx).await?;
    let out = work(&mut tx).await;
    // A failed rollback of a read-only transaction changes nothing for the caller.
    let _ = tx.rollback().await;
    out
}

fn validation(message: impl Into<String>) -> ToolError {
    ToolError::new(wrapt_core::ErrorCode::ValidationFailed, message)
}
