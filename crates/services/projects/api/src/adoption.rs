//! The rollout gate's contracts (ADR-0112 "Rollout gate"). Isolation is switched on only when
//! every module of the registry reports that it has adopted projects and the platform tables are
//! done; until a module reports, `:activateIsolation` lists it as not ready.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// The platform tables that must carry their project column before activation.
pub const PLATFORM_TABLES: &[&str] = &[
    "graph.entity",
    "search.document",
    "events.activity",
    "identity.agent_grant",
    "shell.inbox_item",
    "shell.proposal",
];

/// A module's report to the gate. Implemented by each module's own service.
#[wrapt_core::contract]
#[async_trait]
pub trait ModuleAdoption: Send + Sync {
    /// The module id of the manifest.
    fn module(&self) -> &str;

    /// Whether the module's expand and migrate steps are complete.
    ///
    /// # Errors
    /// A failure to read the state; the gate treats the module as not ready.
    async fn project_adopted(&self) -> Result<bool, String>;

    /// How many of the module's rows still have no project.
    ///
    /// # Errors
    /// A failure to count; the gate treats the module as not ready.
    async fn count_unscoped(&self) -> Result<i64, String>;
}

/// The platform tables' readiness: the graph, search, activity, agent grants, inbox and proposals.
#[wrapt_core::contract]
#[async_trait]
pub trait PlatformReadiness: Send + Sync {
    /// The entries of [`PLATFORM_TABLES`] that are not done yet (empty when all are).
    ///
    /// # Errors
    /// A failure to read the state.
    async fn not_ready(&self) -> Result<Vec<String>, String>;
}

/// One thing that blocks activation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NotReady {
    /// A module id, or a platform table such as `graph.entity`.
    pub what: String,
    /// Why: `not_reported`, `not_adopted`, `unscoped_rows` or `check_failed`.
    pub reason: String,
}

/// What `:activateIsolation` answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ActivationReport {
    /// Whether isolation is on now.
    pub isolation_on: bool,
    /// Whether this call switched it on (false when it was already on).
    pub activated_now: bool,
}
