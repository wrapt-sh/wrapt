//! The reverse lookup of resource bindings (ADR-0112 "Integrations per project", PJ1b): which
//! projects bind a provider resource. Inbound webhooks and polls call it to stamp the project on the
//! events they emit.

use async_trait::async_trait;

use crate::dto::ProjectId;
use crate::error::ProjectsError;

/// Which projects bind a resource. A system-level read: it takes no caller, because the inbound
/// event has none; what the event then shows to whom is decided by the project stamp.
#[wrapt_core::contract]
#[async_trait]
pub trait ResourceRouter: Send + Sync {
    /// The active projects that bind `(kind, external_id)`, for example `("github_repo",
    /// "acme/web")`, ordered by id. Empty when no project binds it, and always empty while
    /// isolation is off (nothing changes until it is on). A repo may be bound by several projects
    /// (the caller then emits one event per project); a Stripe account by one. Archived projects
    /// take no inbound writes and are left out.
    ///
    /// # Errors
    /// `Unavailable` or `Internal` when the registry cannot answer; the caller retries rather than
    /// emitting an unstamped event.
    async fn projects_for(
        &self,
        kind: &str,
        external_id: &str,
    ) -> Result<Vec<ProjectId>, ProjectsError>;
}
