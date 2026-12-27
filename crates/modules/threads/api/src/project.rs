//! Projects as Threads shows them (ADR-0112): the platform project of a thread, its repositories
//! and skillset. The registry owns the projects; the legacy Threads project DTOs and service were
//! retired in PJ8f.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::Version;

use crate::ProjectId;

fn default_true() -> bool {
    true
}

/// A repository of a project and the branch new work starts from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct ProjectRepo {
    /// The repository, one of `[threads] repos` (`acme/app`).
    pub repo: String,
    /// The branch new work starts from.
    pub base_branch: String,
}

/// A repository an administrator may put in a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RepoOption {
    /// The repository, `acme/app`.
    pub repo: String,
    /// With `?project=`: whether the project already binds the repo.
    #[serde(default)]
    pub bound: bool,
    /// With `?project=`: the bound repo's base branch.
    #[serde(default)]
    pub base_branch: Option<String>,
}

/// Where [`RepoPage`] took its repositories from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RepoSource {
    /// The GitHub connection (the App installations), plus the allow-list entries they lack.
    Github,
    /// `[threads] repos`: no GitHub connection.
    AllowList,
}

/// A repository an administrator may bind, as `GET /threads/repos/available` lists it (OV4h).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RepoCandidate {
    /// The repository, `acme/app`, as GitHub spells it (the allow-list's spelling for an entry
    /// the installation lacks).
    pub repo: String,
    /// Whether it is private. Absent (`null`) for an allow-list entry the installation lacks.
    pub private: Option<bool>,
    /// Its default branch. `null` for an allow-list entry the installation lacks.
    pub default_branch: Option<String>,
    /// The GitHub connection that lists it: the binding carries it. `null` for an allow-list
    /// entry the installation lacks.
    pub connection_id: Option<Uuid>,
    /// With `?project=`: whether the project already binds it (names compare case-insensitively).
    #[serde(default)]
    pub bound: bool,
    /// With `?project=`: the bound repo's base branch.
    #[serde(default)]
    pub base_branch: Option<String>,
}

/// A page of [`RepoCandidate`] (ADR-0004).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RepoPage {
    /// Where the list comes from.
    pub source: RepoSource,
    /// The page, sorted by repository name, case-insensitively.
    pub items: Vec<RepoCandidate>,
    /// Opaque cursor of the next page; `null` after the last.
    pub next_cursor: Option<String>,
}

/// The platform project of a thread (ADR-0112): what the project switcher and the chips show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ThreadProjectRef {
    /// The platform project id.
    pub id: ProjectId,
    /// The URL slug.
    pub slug: String,
    /// The display name.
    pub name: String,
}

/// One skill of a project's skillset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkillsetSkill {
    /// The library skill id.
    pub id: Uuid,
    /// Its name.
    pub name: String,
}

/// The skills threads of a project start with (`GET /threads/skillsets/{project-slug}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Skillset {
    /// The platform project.
    pub project: ThreadProjectRef,
    /// The live library skills, in order (at most 20).
    pub skills: Vec<SkillsetSkill>,
    /// Whether a thread lists the built-in image skills.
    pub include_builtins: bool,
    /// The version (`If-Match`; 1 before the first edit).
    pub version: Version,
}

/// `PATCH /threads/skillsets/{project-slug}` (a merge patch: absent fields stay).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateSkillset {
    /// The new ordered library skill ids (live, at most 20, no duplicates); replaces the set.
    #[serde(default)]
    pub skills: Option<Vec<Uuid>>,
    /// Whether threads list the built-in skills.
    #[serde(default)]
    pub include_builtins: Option<bool>,
}

/// `threads.skillset.updated`: the skillset of a project as it is after an edit. A skillset holds
/// no content, so the event is organisation-visible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SkillsetUpdatedV1 {
    /// The platform project id.
    #[schemars(with = "String")]
    pub project_id: Uuid,
    /// The skill ids, in order.
    #[schemars(with = "Vec<String>")]
    pub skills: Vec<Uuid>,
    /// Whether threads list the built-in skills.
    pub include_builtins: bool,
    /// The skillset's version after the edit.
    pub version: i64,
    /// Who made the change.
    #[schemars(with = "String")]
    pub actor: Uuid,
}

/// A project to choose in the start dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ProjectOption {
    /// The platform project id.
    pub id: ProjectId,
    /// The URL slug.
    #[serde(default)]
    pub slug: String,
    /// The name.
    pub name: String,
    /// What the project is for.
    pub description: String,
    /// The repositories a thread in it gets.
    pub repos: Vec<ProjectRepo>,
    /// The library skills a thread in it starts with, by name, in order.
    #[serde(default)]
    pub skills: Vec<String>,
    /// Whether a thread lists the built-in image skills (default true).
    #[serde(default = "default_true")]
    pub include_builtins: bool,
    /// The project's default runner as the viewer sees it, whatever its state; `null` when the
    /// project has none (OV4e).
    #[serde(default)]
    pub default_runner: Option<crate::RunnerRef>,
}
