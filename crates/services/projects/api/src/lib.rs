//! Contract of the projects registry (ADR-0112, PJ1a): the workspace-level scope that owns
//! modules, data, currency and integration resources.
//!
//! * [`dto`]: projects, members, module switches, resource bindings and their requests;
//! * [`error`]: [`ProjectsError`] and its mapping to ADR-0004 codes;
//! * [`events`]: payloads of the `projects.*` events;
//! * [`guard`]: the [`CurrencyGuard`] contract a module that stores amounts registers;
//! * [`adoption`]: the [`ModuleAdoption`] contract the rollout gate reads, and the readiness
//!   report of `:activateIsolation`;
//! * [`currency`]: the [`FirstProjectCurrencySource`] contract for the start-up initialization of
//!   the first project's currency;
//! * [`resolve`]: the `project` parameter convention modules call from their handlers;
//! * [`router`]: the [`ResourceRouter`] reverse lookup (which projects bind a provider resource);
//! * [`rules`]: the pure rules (slug shape, reserved words, currency).
#![warn(missing_docs)]

pub mod adoption;
pub mod currency;
pub mod dto;
pub mod error;
pub mod events;
pub mod guard;
pub mod resolve;
pub mod router;
pub mod rules;
mod service;

use uuid::Uuid;

pub use adoption::{
    ActivationReport, ModuleAdoption, NotReady, PLATFORM_TABLES, PlatformReadiness,
};
pub use currency::FirstProjectCurrencySource;
pub use dto::{
    ChangeCurrency, Member, ModuleSetup, ModuleState, NewProject, NewResource, Project, ProjectId,
    ProjectPatch, ProjectRole, ProjectStatus, ProjectView, ResolvedProject, ResourceBinding,
    ResourceId, ResourcePatch,
};
pub use error::ProjectsError;
pub use events::{
    MemberAddedV1, MemberRemovedV1, MemberRoleChangedV1, ModuleDisabledV1, ModuleEnabledV1,
    ProjectArchivedV1, ProjectCreatedV1, ProjectUpdatedV1,
};
pub use guard::{
    BindingGuard, BindingGuards, CurrencyGuard, CurrencyGuards, GuardReason, currency_lock_name,
};
pub use resolve::{
    ALL, ProjectChoice, ProjectDirectory, RemoteProjectDirectory, UserProjects, resolve_project,
    resolve_project_or_all, serve_project_directory,
};
pub use router::ResourceRouter;
pub use service::{BindOutcome, ProjectsService, ResourceBindings};

/// The module name: the first segment of the service's event types and the schema name.
pub const MODULE: &str = "projects";

/// The id of the "Default" project, created by the registry's first migration (slug `default`,
/// currency USD). Every existing user is its member and every pre-projects row belongs to it.
pub const DEFAULT_PROJECT_ID: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_de01);

/// The slug of the "Default" project when it is created.
pub const DEFAULT_PROJECT_SLUG: &str = "default";
