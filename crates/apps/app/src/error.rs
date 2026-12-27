//! [`BuildError`]: why [`build`](crate::build) refused.

use wrapt_db::DbError;
use wrapt_db::migrate::PlanError;
use wrapt_identity::IdentityError;

/// A composition that cannot be built. Errors name the item and, for a duplicate, both sides;
/// none carries a configuration value.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    /// The registrations collide or are incomplete. Every collision is listed.
    #[error("the registrations conflict:\n{}", list(problems))]
    Registration {
        /// One line per problem.
        problems: Vec<String>,
    },
    /// The migrators cannot be put in the declared order.
    #[error("the migrators cannot be planned: {0}")]
    Plan(#[from] PlanError),
    /// The graph registry is invalid (duplicate prefixes, namespaces or link kinds, bad routes).
    #[error("the graph registry is invalid: {0}")]
    Graph(#[from] wrapt_graph::RegistryError),
    /// The event registry is invalid (duplicate types, modules or consumers).
    #[error("the event registry is invalid: {0}")]
    Events(#[from] wrapt_events::RegistryError),
    /// The jobs registry is invalid (duplicate kinds, queues or schedules, bad cron).
    #[error("the jobs registry is invalid: {0}")]
    Jobs(#[from] wrapt_jobs::RegistryError),
    /// Identity refused its configuration or the development sign-in guard refused the process.
    #[error("identity cannot start: {0}")]
    Identity(#[from] IdentityError),
    /// Mail refused its configuration. The underlying error names only the invalid field.
    #[error("mail cannot start: {0}")]
    Mail(#[from] wrapt_mail::MailBuildError),
    /// The HTTP routes conflict (a duplicate route or `operationId`) or cannot be routed.
    #[error("the HTTP routes are invalid: {0}")]
    Routes(#[from] wrapt_http::RouterError),
    /// The MCP tool registry refused a tool (a bad name, a duplicate, a rule of ADR-0012).
    #[error("the MCP tool registry is invalid: {0}")]
    Mcp(#[from] wrapt_mcp::RegistryError),
    /// The realtime layer refused its configuration or a collection.
    #[error("the realtime layer cannot be built: {0}")]
    Realtime(#[from] wrapt_realtime::BuildError),
    /// A pool could not be opened or a connection URL could not be used.
    #[error("the database is not usable: {0}")]
    Database(#[from] DbError),
}

fn list(problems: &[String]) -> String {
    problems
        .iter()
        .map(|p| format!("  - {p}"))
        .collect::<Vec<_>>()
        .join("\n")
}
