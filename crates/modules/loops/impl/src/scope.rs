//! The platform project of a request (ADR-0112 "Creating and listing"): one resolver for the loop
//! create, the loop list and a run's admission, so the rules (`project=all`, the default for a
//! caller with one project, `404` for what the caller cannot reach, `project.module_disabled`,
//! `project.archived`) are the registry's own.

use uuid::Uuid;
use wrapt_authz::{Action, ProjectDecision, ProjectFacts, Resource, Visibility};
use wrapt_core::principal::Principal;
use wrapt_loops_api::{LoopsError, MODULE};
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, ProjectChoice, ProjectStatus, ProjectsError, ResolvedProject,
    resolve_project, resolve_project_or_all,
};

use crate::service::{Service, unavailable};

/// The registry's failure as the Loops one.
pub(crate) fn from_projects_error(e: ProjectsError) -> LoopsError {
    match e {
        ProjectsError::NotFound => LoopsError::NotFound,
        ProjectsError::Required => LoopsError::ProjectRequired,
        ProjectsError::ModuleDisabled => LoopsError::ProjectModuleDisabled,
        ProjectsError::Archived => LoopsError::ProjectArchived,
        ProjectsError::Invalid(errors) => LoopsError::Invalid(errors),
        ProjectsError::Forbidden | ProjectsError::AgentUnsupported => LoopsError::Forbidden,
        other => unavailable(other),
    }
}

/// The write rule of a loop that is created in `project` (ADR-0112 "Decision order"): the caller
/// reaches the project, Loops is on there, the project is live, and the caller's scopes allow a
/// write. While isolation is off this is exactly the module's old check.
pub(crate) fn authorize_create(
    principal: &Principal,
    project: &ResolvedProject,
) -> Result<(), LoopsError> {
    let ghost = [principal.user_id.as_uuid()];
    let resource = Resource {
        id: Uuid::nil(),
        module: MODULE,
        visibility: Visibility::Org,
        acl_principals: &ghost,
        data_class: None,
    };
    let mut facts = ProjectFacts::in_project(project.project.id.as_uuid());
    facts.archived = project.project.status == ProjectStatus::Archived;
    match wrapt_authz::decide_in_project(principal, Action::Write, &resource, &facts) {
        ProjectDecision::Allow => Ok(()),
        // The synthetic resource stands for the module: not being able to write is `Forbidden`.
        ProjectDecision::NotFound | ProjectDecision::Forbidden(_) => Err(LoopsError::Forbidden),
        ProjectDecision::Conflict => Err(LoopsError::ProjectArchived),
    }
}

impl Service {
    /// The write rule for a loop that already exists (ADR-0112, PRJ-FR-02): an archived project is
    /// read-only, so editing, publishing, pausing, resuming or archiving a loop of it is `409
    /// project.archived`. Reads and the runs that already started are not touched; the system
    /// (queued promotion, finishing runs) never reaches this.
    pub(crate) async fn require_project_live(
        &self,
        principal: &Principal,
        project: Option<Uuid>,
    ) -> Result<(), LoopsError> {
        if principal.is_system() {
            return Ok(());
        }
        let id = project.unwrap_or(DEFAULT_PROJECT_ID);
        let found = self
            .deps
            .directory
            .find(&id.to_string())
            .await
            .map_err(from_projects_error)?;
        match found {
            Some(p) if p.project.status == ProjectStatus::Archived => {
                Err(LoopsError::ProjectArchived)
            }
            _ => Ok(()),
        }
    }

    /// The one platform project a request works in. `param` is the request's `project` (slug or
    /// id); absent takes the caller's only project, which is the first project while isolation is
    /// off. `write` is true for a create.
    ///
    /// # Errors
    /// `NotFound` (unknown or not reachable), `ProjectRequired`, `ProjectModuleDisabled`,
    /// `ProjectArchived` (a write), `Invalid` (`project=all`), `Unavailable`.
    pub(crate) async fn project_for(
        &self,
        principal: &Principal,
        param: Option<&str>,
        write: bool,
    ) -> Result<ResolvedProject, LoopsError> {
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
    /// `project` while isolation is off is no filter at all (the list stays what it was). A named
    /// project returns `(id, include loops with no project)`; the null arm is the first project's.
    ///
    /// # Errors
    /// As [`project_for`](Self::project_for).
    pub(crate) async fn project_filter(
        &self,
        principal: &Principal,
        param: Option<&str>,
    ) -> Result<Option<(Uuid, bool)>, LoopsError> {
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
