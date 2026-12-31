//! Request and response bodies of the project endpoints. Wire names are snake_case.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{Timestamp, Version};

wrapt_core::id!(
    /// Id of a project (`projects.project`).
    pub ProjectId
);

wrapt_core::id!(
    /// Id of a resource binding (`projects.resource_binding`).
    pub ResourceId
);

/// Whether a project takes writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectStatus {
    /// Normal.
    Active,
    /// Read-only; hidden from the switcher until restored.
    Archived,
}

impl ProjectStatus {
    /// The database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Archived => "archived",
        }
    }

    /// Reads the database string.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "active" => Some(Self::Active),
            "archived" => Some(Self::Archived),
            _ => None,
        }
    }
}

/// A person's role in one project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectRole {
    /// Configures modules, pipelines, pricing and integration resources.
    Admin,
    /// Works in the project.
    Member,
}

impl ProjectRole {
    /// The database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Member => "member",
        }
    }

    /// Reads the database string.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "admin" => Some(Self::Admin),
            "member" => Some(Self::Member),
            _ => None,
        }
    }
}

/// A project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = WorkspaceProject)]
pub struct Project {
    /// The id.
    pub id: ProjectId,
    /// The URL slug, unique, `^[a-z][a-z0-9-]{1,39}$`.
    pub slug: String,
    /// The display name, unique ignoring case.
    pub name: String,
    /// A free description.
    pub description: String,
    /// The project's currency, three capital letters.
    pub currency: String,
    /// Active or archived.
    pub status: ProjectStatus,
    /// When it was archived.
    pub archived_at: Option<Timestamp>,
    /// The row version (`If-Match`).
    pub version: Version,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
}

/// A project with what the caller needs to draw the switcher: their role in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = ProjectListEntry)]
pub struct ProjectView {
    /// The project.
    pub project: Project,
    /// The caller's role; `None` for a workspace admin who is not a member.
    pub role: Option<ProjectRole>,
    /// The module ids switched off in the project.
    pub modules_off: Vec<String>,
}

/// A project found by slug or id; `renamed_from` is set when the key was an old slug.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = ResolvedWorkspaceProject)]
pub struct ResolvedProject {
    /// The project.
    pub project: Project,
    /// The old slug that was followed, when the lookup used one (the web redirects).
    pub renamed_from: Option<String>,
}

/// A project member.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = ProjectMember)]
pub struct Member {
    /// The project.
    pub project_id: ProjectId,
    /// The user.
    pub user_id: UserId,
    /// The role.
    pub role: ProjectRole,
    /// Who added them (none for the migration's members).
    pub added_by: Option<UserId>,
    /// When.
    pub added_at: Timestamp,
}

/// How the setup of a module in a project ended. A module that needs choices asks an administrator
/// when they first open it in the project, and once only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[schema(as = ProjectModuleSetup)]
#[serde(rename_all = "snake_case")]
pub enum ModuleSetup {
    /// The questions were answered, or the module was in use already.
    Done,
    /// An administrator skipped the questions.
    Skipped,
}

impl ModuleSetup {
    /// The database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Skipped => "skipped",
        }
    }

    /// Parses the database string.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "done" => Some(Self::Done),
            "skipped" => Some(Self::Skipped),
            _ => None,
        }
    }
}

/// The switch of one module in one project. A module with no row is on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = ProjectModuleState)]
pub struct ModuleState {
    /// The project.
    pub project_id: ProjectId,
    /// The module id of the manifest.
    pub module: String,
    /// Whether the module is on.
    pub enabled: bool,
    /// Who last switched it.
    pub changed_by: Option<UserId>,
    /// When.
    pub changed_at: Timestamp,
    /// How its setup ended; absent while nobody finished or skipped it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<ModuleSetup>,
}

/// A project's binding to an integration resource (a repo, a Stripe account, a site, ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = ProjectResourceBinding)]
pub struct ResourceBinding {
    /// The id.
    pub id: ResourceId,
    /// The project.
    pub project_id: ProjectId,
    /// The connection, a soft reference to `integrations.connection`.
    pub connection_id: Option<Uuid>,
    /// `github_repo`, `stripe_account`, `web_property`, `event_source`, `ad_account`, ...
    pub kind: String,
    /// The provider's id of the resource.
    pub external_id: String,
    /// An optional human label.
    pub label: Option<String>,
    /// Non-secret configuration.
    #[schema(value_type = Object)]
    pub config: serde_json::Value,
    /// Who bound it.
    pub created_by: Option<UserId>,
    /// When.
    pub created_at: Timestamp,
    /// The row version (`If-Match` of `PATCH`), bumped on every edit.
    pub version: Version,
}

/// The edit of a binding: only `config.base_branch` may change (ADR-0112 "Repos are bindings").
/// The REST layer collects the names of any other field it was sent in `unsupported_fields`, and
/// the service answers them with a field error.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourcePatch {
    /// The new configuration: an object whose only key is `base_branch`.
    pub config: Option<serde_json::Value>,
    /// Names of fields the request carried that cannot be edited.
    pub unsupported_fields: Vec<String>,
}

/// `POST /projects`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NewProject {
    /// The slug.
    pub slug: String,
    /// The name.
    pub name: String,
    /// A description.
    #[serde(default)]
    pub description: String,
    /// The currency; `USD` when omitted.
    #[serde(default)]
    pub currency: Option<String>,
}

/// `PATCH /projects/{slug}` (RFC 7396 shape: absent fields stay).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProjectPatch {
    /// A new slug; the old one redirects.
    #[serde(default)]
    pub slug: Option<String>,
    /// A new name.
    #[serde(default)]
    pub name: Option<String>,
    /// A new description.
    #[serde(default)]
    pub description: Option<String>,
}

/// `POST /projects/{slug}:changeCurrency`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ChangeCurrency {
    /// The new currency, three capital letters.
    pub currency: String,
    /// Proceed although a module holds amounts: no amount is converted, only the label changes.
    #[serde(default)]
    pub acknowledge_relabel: bool,
}

/// `POST /projects/{slug}/resources`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NewResource {
    /// The kind, `[a-z][a-z0-9_]{1,39}`.
    pub kind: String,
    /// The provider's id of the resource.
    pub external_id: String,
    /// The connection, when the resource is read through one.
    #[serde(default)]
    pub connection_id: Option<Uuid>,
    /// An optional human label.
    #[serde(default)]
    pub label: Option<String>,
    /// Non-secret configuration.
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    pub config: Option<serde_json::Value>,
}
