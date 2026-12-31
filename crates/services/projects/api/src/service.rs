//! The registry's service contract. Every method authorizes the caller itself.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Version};

use crate::adoption::ActivationReport;
use crate::dto::{
    ChangeCurrency, Member, ModuleSetup, ModuleState, NewProject, NewResource, Project, ProjectId,
    ProjectPatch, ProjectRole, ProjectView, ResolvedProject, ResourceBinding, ResourceId,
    ResourcePatch,
};
use crate::error::ProjectsError;

/// The projects registry. Agent principals are refused on every method (`agent_unsupported`);
/// reads take a member of the project or a workspace admin; most writes a project admin or a
/// workspace admin; creating and archiving a workspace admin.
#[wrapt_core::contract]
#[async_trait]
pub trait ProjectsService: Send + Sync {
    /// The caller's projects with their role; with `all` (workspace admins only) every project
    /// including archived ones.
    ///
    /// # Errors
    /// `AgentUnsupported`, `Forbidden` (`all` by a non-admin).
    async fn list(&self, cx: &Ctx, all: bool) -> Result<Vec<ProjectView>, ProjectsError>;

    /// A project by slug or id, following old slugs.
    ///
    /// # Errors
    /// `AgentUnsupported`, `NotFound` (unknown or not visible to the caller).
    async fn resolve(&self, cx: &Ctx, key: &str) -> Result<ResolvedProject, ProjectsError>;

    /// Creates a project (workspace admin). While isolation is off only the first project exists.
    ///
    /// # Errors
    /// `AgentUnsupported`, `Forbidden`, `Invalid`, `Taken`, `IsolationOff`.
    async fn create(&self, cx: &Ctx, req: NewProject) -> Result<Project, ProjectsError>;

    /// Edits name, description or slug (project admin or workspace admin); a renamed slug keeps
    /// redirecting.
    ///
    /// # Errors
    /// `AgentUnsupported`, `NotFound`, `Forbidden`, `Invalid`, `Taken`, `Archived`,
    /// `VersionConflict`.
    async fn update(
        &self,
        cx: &Ctx,
        project: ProjectId,
        expected: Option<Version>,
        patch: ProjectPatch,
    ) -> Result<Project, ProjectsError>;

    /// Archives a project (workspace admin).
    ///
    /// # Errors
    /// `AgentUnsupported`, `NotFound`, `Forbidden`, `IsolationOff` (the only project).
    async fn archive(&self, cx: &Ctx, project: ProjectId) -> Result<Project, ProjectsError>;

    /// Restores an archived project (workspace admin).
    ///
    /// # Errors
    /// `AgentUnsupported`, `NotFound`, `Forbidden`.
    async fn restore(&self, cx: &Ctx, project: ProjectId) -> Result<Project, ProjectsError>;

    /// The members of a project.
    ///
    /// # Errors
    /// `AgentUnsupported`, `NotFound`.
    async fn members(&self, cx: &Ctx, project: ProjectId) -> Result<Vec<Member>, ProjectsError>;

    /// Adds a member; a guest of the workspace may be a member. While isolation is off only
    /// Default takes member changes.
    ///
    /// # Errors
    /// `AgentUnsupported`, `NotFound`, `Forbidden`, `Archived`, `AlreadyMember`, `IsolationOff`.
    async fn add_member(
        &self,
        cx: &Ctx,
        project: ProjectId,
        user: UserId,
        role: ProjectRole,
    ) -> Result<Member, ProjectsError>;

    /// Changes a member's role; the last admin cannot be demoted.
    ///
    /// # Errors
    /// As `add_member`, `LastAdmin`, `NotFound` (not a member).
    async fn set_member_role(
        &self,
        cx: &Ctx,
        project: ProjectId,
        user: UserId,
        role: ProjectRole,
    ) -> Result<Member, ProjectsError>;

    /// Removes a member; the last admin cannot be removed.
    ///
    /// # Errors
    /// As `set_member_role`.
    async fn remove_member(
        &self,
        cx: &Ctx,
        project: ProjectId,
        user: UserId,
    ) -> Result<(), ProjectsError>;

    /// Every switchable module of the project with its state (a module with no row is on).
    ///
    /// # Errors
    /// `AgentUnsupported`, `NotFound`.
    async fn modules(
        &self,
        cx: &Ctx,
        project: ProjectId,
    ) -> Result<Vec<ModuleState>, ProjectsError>;

    /// Switches a module on or off; data is never touched.
    ///
    /// # Errors
    /// `AgentUnsupported`, `NotFound` (project or unknown module), `Forbidden`, `Archived`,
    /// `IsolationOff`, `ModuleNotSwitchable`.
    async fn set_module(
        &self,
        cx: &Ctx,
        project: ProjectId,
        module: &str,
        enabled: bool,
    ) -> Result<ModuleState, ProjectsError>;

    /// Records how the setup of a module ended, so that it is not offered by itself again. A
    /// finished setup stays finished: skipping it later changes nothing.
    ///
    /// # Errors
    /// `AgentUnsupported`, `NotFound` (project or unknown module), `Forbidden`, `Archived`,
    /// `ModuleNotSwitchable`.
    async fn finish_module_setup(
        &self,
        cx: &Ctx,
        project: ProjectId,
        module: &str,
        outcome: ModuleSetup,
    ) -> Result<ModuleState, ProjectsError>;

    /// The project's resource bindings.
    ///
    /// # Errors
    /// `AgentUnsupported`, `NotFound`.
    async fn resources(
        &self,
        cx: &Ctx,
        project: ProjectId,
    ) -> Result<Vec<ResourceBinding>, ProjectsError>;

    /// Binds an integration resource.
    ///
    /// # Errors
    /// `AgentUnsupported`, `NotFound`, `Forbidden`, `Invalid`, `Archived`, `ResourceExists`,
    /// `ResourceInUse`.
    async fn bind_resource(
        &self,
        cx: &Ctx,
        project: ProjectId,
        req: NewResource,
    ) -> Result<ResourceBinding, ProjectsError>;

    /// Edits a binding: only `config.base_branch` (project admin or workspace admin, audited).
    /// `expected` is the version read (`If-Match`).
    ///
    /// # Errors
    /// `AgentUnsupported`, `NotFound`, `Forbidden`, `Archived`, `Invalid` (any other field),
    /// `VersionConflict`.
    async fn update_resource(
        &self,
        cx: &Ctx,
        project: ProjectId,
        id: ResourceId,
        expected: Option<Version>,
        patch: ResourcePatch,
    ) -> Result<ResourceBinding, ProjectsError>;

    /// Removes a binding.
    ///
    /// # Errors
    /// `AgentUnsupported`, `NotFound`, `Forbidden`, `Archived`.
    async fn unbind_resource(
        &self,
        cx: &Ctx,
        project: ProjectId,
        id: ResourceId,
    ) -> Result<(), ProjectsError>;

    /// Changes the currency (project admin or workspace admin), audited. Refused while a module
    /// that stores amounts has no guard, and while a guard blocks unless
    /// `acknowledge_relabel` is set (no amount is converted).
    ///
    /// # Errors
    /// `AgentUnsupported`, `NotFound`, `Forbidden`, `Invalid`, `Archived`,
    /// `CurrencyGuardsMissing`, `CurrencyHasAmounts`.
    async fn change_currency(
        &self,
        cx: &Ctx,
        project: ProjectId,
        req: ChangeCurrency,
    ) -> Result<Project, ProjectsError>;

    /// Switches project isolation on (workspace admin, step-up, audited), only when every module
    /// of the registry reports adoption and the platform tables are done. Safe to run again.
    ///
    /// # Errors
    /// `AgentUnsupported`, `Forbidden`, `StepUpRequired`, `IsolationNotReady`.
    async fn activate_isolation(&self, cx: &Ctx) -> Result<ActivationReport, ProjectsError>;
}

/// The read side of the resource bindings for other modules (ADR-0112 "Repos are bindings"):
/// Threads reads a project's repo list here, never from the table (ADR-0002).
#[wrapt_core::contract]
#[async_trait]
pub trait ResourceBindings: Send + Sync {
    /// The project's bindings, oldest first, only of `kind` when given. The caller must be a
    /// member of the project or a workspace admin (or the system principal).
    ///
    /// # Errors
    /// `NotFound` (unknown project or not visible to the caller).
    async fn list(
        &self,
        cx: &Ctx,
        project: ProjectId,
        kind: Option<&str>,
    ) -> Result<Vec<ResourceBinding>, ProjectsError>;

    /// Binds an integration resource unless it is already bound to the project, so a job that
    /// stops half way converges when it runs again (the Threads merge job, ADR-0112 "Absorbing
    /// the Threads projects"). An existing binding is returned untouched (its base branch and
    /// label are kept); otherwise the checks and the audit of [`ProjectsService::bind_resource`]
    /// apply, with `config` as given. The caller must administer the project, or be the system
    /// principal.
    ///
    /// # Errors
    /// As [`ProjectsService::bind_resource`]: `AgentUnsupported`, `NotFound`, `Forbidden`,
    /// `Invalid`, `Archived`, `ResourceInUse`.
    async fn bind_idempotent(
        &self,
        cx: &Ctx,
        project: ProjectId,
        kind: &str,
        external_id: &str,
        config: serde_json::Value,
    ) -> Result<BindOutcome, ProjectsError>;
}

/// What [`ResourceBindings::bind_idempotent`] did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindOutcome {
    /// The binding was created by this call.
    Bound(ResourceBinding),
    /// The project already had the binding; it is returned as it was.
    AlreadyBound(ResourceBinding),
}

impl BindOutcome {
    /// The binding, whichever way it came to exist.
    #[must_use]
    pub const fn binding(&self) -> &ResourceBinding {
        match self {
            Self::Bound(b) | Self::AlreadyBound(b) => b,
        }
    }
}
