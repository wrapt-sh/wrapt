//! Payloads of the registry's events (ADR-0112, ADR-0006). The subject of every event is the
//! project, as the external reference `projects:<project id>`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// `projects.project.created`.
pub const PROJECT_CREATED: &str = "projects.project.created";
/// `projects.project.updated` (name, description, slug, currency).
pub const PROJECT_UPDATED: &str = "projects.project.updated";
/// `projects.project.archived` (also written when a project is restored, with `archived: false`).
pub const PROJECT_ARCHIVED: &str = "projects.project.archived";
/// `projects.member.added`.
pub const MEMBER_ADDED: &str = "projects.member.added";
/// `projects.member.removed`.
pub const MEMBER_REMOVED: &str = "projects.member.removed";
/// `projects.member.role_changed`.
pub const MEMBER_ROLE_CHANGED: &str = "projects.member.role_changed";
/// `projects.module.enabled`.
pub const MODULE_ENABLED: &str = "projects.module.enabled";
/// `projects.module.disabled`.
pub const MODULE_DISABLED: &str = "projects.module.disabled";

/// Payload of `projects.project.created` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectCreatedV1 {
    /// The project id.
    #[schemars(with = "String")]
    pub project_id: Uuid,
    /// The slug.
    pub slug: String,
    /// The currency.
    pub currency: String,
}

/// Payload of `projects.project.updated` (version 1): the fields that changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectUpdatedV1 {
    /// The project id.
    #[schemars(with = "String")]
    pub project_id: Uuid,
    /// The slug after the change.
    pub slug: String,
    /// The names of the fields that changed: `slug`, `name`, `description`, `currency`.
    pub changed: Vec<String>,
}

/// Payload of `projects.project.archived` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectArchivedV1 {
    /// The project id.
    #[schemars(with = "String")]
    pub project_id: Uuid,
    /// The slug.
    pub slug: String,
    /// `true` when archived, `false` when restored.
    pub archived: bool,
}

/// Payload of `projects.member.added` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemberAddedV1 {
    /// The project id.
    #[schemars(with = "String")]
    pub project_id: Uuid,
    /// The new member.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// `admin` or `member`.
    pub role: String,
}

/// Payload of `projects.member.removed` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemberRemovedV1 {
    /// The project id.
    #[schemars(with = "String")]
    pub project_id: Uuid,
    /// The removed member.
    #[schemars(with = "String")]
    pub user_id: Uuid,
}

/// Payload of `projects.member.role_changed` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemberRoleChangedV1 {
    /// The project id.
    #[schemars(with = "String")]
    pub project_id: Uuid,
    /// The member.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// The role before.
    pub from: String,
    /// The role after.
    pub to: String,
}

/// Payload of `projects.module.enabled` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModuleEnabledV1 {
    /// The project id.
    #[schemars(with = "String")]
    pub project_id: Uuid,
    /// The module id.
    pub module: String,
}

/// Payload of `projects.module.disabled` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ModuleDisabledV1 {
    /// The project id.
    #[schemars(with = "String")]
    pub project_id: Uuid,
    /// The module id.
    pub module: String,
}
