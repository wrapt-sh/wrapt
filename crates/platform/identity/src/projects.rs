//! The projects provider (ADR-0112): which projects a user belongs to and which modules are
//! switched off in them. Identity sits below the projects service, so the service implements this
//! trait and registers it with [`Identity::set_projects_provider`](crate::Identity); with no
//! provider every principal is [`ProjectSet::Unscoped`](wrapt_core::principal::ProjectSet).

use std::collections::HashMap;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::ModuleOff;
use wrapt_db::Tx;

use crate::IdentityError;

/// A person's role in one project.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectMemberRole {
    /// Manages the project.
    Admin,
    /// Works in the project.
    Member,
}

/// What the projects service knows about one user, for principal construction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectsView {
    /// Whether `projects.isolation` is on. When off the principal stays `Unscoped` and the rest of
    /// the view is ignored.
    pub isolation_on: bool,
    /// The ids of the projects the user is a member of.
    pub member_projects: Vec<Uuid>,
    /// The `(module, project)` pairs switched off, for the projects the principal reaches (all
    /// projects for a workspace admin).
    pub off: Vec<ModuleOff>,
}

/// Implemented by the projects service; resolved whenever a principal is built.
pub trait ProjectsProvider: Send + Sync {
    /// The view of every user in `users`, one lookup for all (a user in no project maps to an
    /// empty view; a missing key is read as one).
    fn projects_for_many<'a>(
        &'a self,
        users: &'a [UserId],
    ) -> BoxFuture<'a, Result<HashMap<UserId, ProjectsView>, IdentityError>>;

    /// The view of one user; by default one call of
    /// [`projects_for_many`](Self::projects_for_many).
    fn projects_for(&self, user: UserId) -> BoxFuture<'_, Result<ProjectsView, IdentityError>> {
        Box::pin(async move {
            Ok(self
                .projects_for_many(&[user])
                .await?
                .remove(&user)
                .unwrap_or_default())
        })
    }

    /// The project a `prj:` scope slug names, if any. An unknown slug narrows a token to nothing.
    fn resolve_slug<'a>(
        &'a self,
        slug: &'a str,
    ) -> BoxFuture<'a, Result<Option<Uuid>, IdentityError>>;

    /// Called in the transaction that creates `user` (first sign-in, invite, review decision).
    /// While isolation is off the provider adds the user to Default; once on it adds `requested`,
    /// or Default as a member when nothing is requested. An error rolls the creation back.
    fn on_user_created<'a>(
        &'a self,
        tx: &'a mut Tx,
        user: UserId,
        requested: &'a [(Uuid, ProjectMemberRole)],
    ) -> BoxFuture<'a, Result<(), IdentityError>>;
}
