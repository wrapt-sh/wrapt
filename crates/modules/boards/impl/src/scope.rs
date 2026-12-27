//! The platform project of a request (ADR-0112 "Creating and listing"): one resolver for the
//! board and folder create and list, so the rules (`project=all`, the default for a caller with
//! one project, `404` for what the caller cannot reach, `project.module_disabled`,
//! `project.archived`) are the registry's own, and one test for a row that exists (a board or a
//! folder), shared by the service, the collaboration authority and the agent tools.
//!
//! Boards is a per-project module: every row has a project, and a row the backfill has not
//! reached (a null) is read as the first project while isolation is off and is hidden from
//! everyone but the system once it is on, which is why the rollout gate waits for the backfill.
//! Company board templates are boards like any other (the project they were saved in); the ten
//! built-in templates are code and stay workspace-level.

use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_authz::{ProjectFacts, ProjectScope, ProjectSet, ProjectTerm, project_visible};
use wrapt_boards_api::{BoardsError, MODULE};
use wrapt_core::principal::Principal;
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, ProjectChoice, ProjectsError, ResolvedProject, resolve_project,
    resolve_project_or_all,
};

use crate::service::Service;

/// Where a board keeps its project: one project per board, no workspace-level rows.
pub(crate) const PROJECT_TERM: ProjectTerm<'static> =
    ProjectTerm::own("project_id", ProjectScope::PerProject);

/// The registry's failure as the Boards one.
pub(crate) fn from_projects_error(e: ProjectsError) -> BoardsError {
    match e {
        ProjectsError::NotFound => BoardsError::NotFound,
        ProjectsError::Required => BoardsError::ProjectRequired,
        ProjectsError::ModuleDisabled => BoardsError::ProjectModuleDisabled,
        ProjectsError::Archived => BoardsError::ProjectArchived,
        ProjectsError::Invalid(errors) => BoardsError::Invalid(errors),
        ProjectsError::Forbidden | ProjectsError::AgentUnsupported => BoardsError::Forbidden,
        other => {
            tracing::error!(error = %other, "the projects registry failed");
            BoardsError::Unavailable
        }
    }
}

/// Whether `principal` reaches a row of `project` and Boards is on there. Always true while
/// isolation is off and for the system principal; a row with no project is hidden once isolation
/// is on (the backfill has not reached it).
pub(crate) fn reaches(principal: &Principal, project: Option<Uuid>) -> bool {
    let mut facts = ProjectFacts::in_project(Uuid::nil());
    facts.project = project;
    project_visible(principal, MODULE, &facts)
}

/// The ids among `projects` (a null reads as the first project) that are archived: an archived
/// project is read-only (ADR-0112, PRJ-FR-02). One lookup for the whole batch.
///
/// # Errors
/// [`ProjectsError`] when the registry cannot answer.
pub(crate) async fn archived_among(
    directory: &dyn wrapt_projects_api::ProjectDirectory,
    projects: &[Option<Uuid>],
) -> Result<Vec<Uuid>, ProjectsError> {
    let mut ids: Vec<Uuid> = projects.iter().map(|p| effective(*p)).collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(directory
        .find_many(&ids)
        .await?
        .into_iter()
        .filter(|p| p.project.status == wrapt_projects_api::ProjectStatus::Archived)
        .map(|p| p.project.id.as_uuid())
        .collect())
}

/// The project of a row as the API shows it: a null reads as the first project.
pub(crate) fn effective(project: Option<Uuid>) -> Uuid {
    project.unwrap_or(DEFAULT_PROJECT_ID)
}

/// Adds the project term of a folder row aliased `alias` to `qb` (the folder table has no
/// visibility columns, so the board predicate does not apply): membership of a reachable project
/// and Boards on there, nothing at all while isolation is off.
pub(crate) fn push_folder_scope(
    qb: &mut QueryBuilder<Postgres>,
    principal: &Principal,
    alias: &str,
) {
    match &principal.projects {
        ProjectSet::Unscoped => return,
        ProjectSet::All => {
            qb.push(format!(" AND {alias}.project_id IS NOT NULL"));
        }
        ProjectSet::List(ids) => {
            qb.push(format!(" AND {alias}.project_id = ANY("))
                .push_bind(ids.clone())
                .push(")");
        }
    }
    let off: Vec<Uuid> = principal
        .modules_off
        .iter()
        .filter(|o| o.module == MODULE)
        .map(|o| o.project)
        .collect();
    if !off.is_empty() {
        qb.push(format!(" AND {alias}.project_id <> ALL("))
            .push_bind(off)
            .push(")");
    }
}

impl Service {
    /// The one platform project a request works in. `param` is the request's `project` (slug or
    /// id); absent takes the caller's only project, which is the first project while isolation
    /// is off. `write` is true for a create.
    ///
    /// # Errors
    /// `NotFound` (unknown or not reachable), `ProjectRequired`, `ProjectModuleDisabled`,
    /// `ProjectArchived` (a write), `Invalid` (`project=all`), `Unavailable`.
    pub(crate) async fn project_for(
        &self,
        principal: &Principal,
        param: Option<&str>,
        write: bool,
    ) -> Result<ResolvedProject, BoardsError> {
        resolve_project(
            self.deps.directory.as_ref(),
            principal,
            param,
            MODULE,
            write,
        )
        .await
        .map_err(from_projects_error)
    }

    /// As [`project_for`](Self::project_for) for a list: `project=all` is accepted, and an absent
    /// `project` while isolation is off is no filter at all (the list stays what it was). A
    /// named project returns `(id, include rows with no project)`; the null arm is the first
    /// project's.
    ///
    /// # Errors
    /// As [`project_for`](Self::project_for).
    pub(crate) async fn project_filter(
        &self,
        principal: &Principal,
        param: Option<&str>,
    ) -> Result<Option<(Uuid, bool)>, BoardsError> {
        if !principal.projects.is_scoped() && param.is_none_or(|p| p.trim().is_empty()) {
            return Ok(None);
        }
        match resolve_project_or_all(
            self.deps.directory.as_ref(),
            principal,
            param,
            MODULE,
            false,
        )
        .await
        .map_err(from_projects_error)?
        {
            ProjectChoice::All => Ok(None),
            ProjectChoice::One(p) => {
                let id = p.project.id.as_uuid();
                Ok(Some((id, id == DEFAULT_PROJECT_ID)))
            }
        }
    }
}

/// Adds `AND alias.project_id = $project` for a named project.
pub(crate) fn push_project_filter(
    qb: &mut QueryBuilder<Postgres>,
    alias: &str,
    only: Option<(Uuid, bool)>,
) {
    if let Some((project, _)) = only {
        qb.push(format!(" AND {alias}.project_id = "))
            .push_bind(project);
    }
}
