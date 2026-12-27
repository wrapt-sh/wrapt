//! The platform project of a request (ADR-0112 "Creating and listing"): one resolver for the
//! thread create, the thread list and the skillsets, so the rules (`project=all`, the default for
//! a caller with one project, `404` for what the caller cannot reach, `project.module_disabled`,
//! `project.archived`) are the registry's own. A legacy Threads project name or id names nothing
//! since PJ8e (ADR-0112 "N+2"): it answers `404`.

use uuid::Uuid;
use wrapt_authz::{Action, ProjectDecision, ProjectFacts, Resource, Visibility};
use wrapt_core::Ctx;
use wrapt_core::principal::Principal;
use wrapt_projects_api::{
    ProjectChoice, ProjectsError, ResolvedProject, resolve_project, resolve_project_or_all,
};
use wrapt_threads_api::{MODULE, ThreadProjectRef, ThreadsError};

use super::{Service, denied, unavailable};

/// The registry's failure as the Threads one.
pub(crate) fn from_projects_error(e: ProjectsError) -> ThreadsError {
    match e {
        ProjectsError::NotFound => ThreadsError::NotFound,
        ProjectsError::Required => ThreadsError::ProjectRequired,
        ProjectsError::ModuleDisabled => ThreadsError::ProjectModuleDisabled,
        ProjectsError::Archived => ThreadsError::ProjectArchived,
        ProjectsError::Invalid(errors) => ThreadsError::Invalid(errors),
        ProjectsError::Forbidden | ProjectsError::AgentUnsupported => ThreadsError::Forbidden,
        other => unavailable(other),
    }
}

/// The reference a thread view shows for a registry project.
pub(crate) fn project_ref(p: &ResolvedProject) -> ThreadProjectRef {
    ThreadProjectRef {
        id: wrapt_threads_api::ProjectId::from_uuid(p.project.id.as_uuid()),
        slug: p.project.slug.clone(),
        name: p.project.name.clone(),
    }
}

/// The write rule of a thread that starts in `project` (ADR-0112 "Decision order"): the caller
/// reaches the project, Threads is on there, the project is live, and the caller's scopes allow a
/// write. While isolation is off this is exactly the module's old check.
pub(crate) fn authorize_start(
    principal: &Principal,
    project: &ResolvedProject,
) -> Result<(), ThreadsError> {
    let ghost = [principal.user_id.as_uuid()];
    let resource = Resource {
        id: Uuid::nil(),
        module: MODULE,
        visibility: Visibility::Org,
        acl_principals: &ghost,
        data_class: None,
    };
    let mut facts = ProjectFacts::in_project(project.project.id.as_uuid());
    facts.archived = project.project.status == wrapt_projects_api::ProjectStatus::Archived;
    match wrapt_authz::decide_in_project(principal, Action::Write, &resource, &facts) {
        ProjectDecision::Allow => Ok(()),
        // The synthetic resource stands for the module: not being able to write is `Forbidden`.
        ProjectDecision::NotFound => Err(ThreadsError::Forbidden),
        ProjectDecision::Forbidden(reason) => {
            Err(denied(wrapt_authz::AuthzError::Forbidden(reason)))
        }
        ProjectDecision::Conflict => Err(ThreadsError::ProjectArchived),
    }
}

/// The write rule for a row that already exists in its project: its own writes continue in an
/// archived project (a started run, ADR-0112), but a caller outside the project or with Threads
/// off there never gets this far (the read predicate hid the row).
pub(crate) fn authorize_row(
    principal: &Principal,
    action: Action,
    resource: &Resource<'_>,
    project: Uuid,
) -> Result<(), ThreadsError> {
    let mut facts = ProjectFacts::in_project(project);
    facts.started_run = true;
    match wrapt_authz::decide_in_project(principal, action, resource, &facts) {
        ProjectDecision::Allow => Ok(()),
        ProjectDecision::NotFound => Err(ThreadsError::NotFound),
        ProjectDecision::Forbidden(reason) => {
            Err(denied(wrapt_authz::AuthzError::Forbidden(reason)))
        }
        ProjectDecision::Conflict => Err(ThreadsError::ProjectArchived),
    }
}

impl Service {
    fn directory(&self) -> &dyn wrapt_projects_api::ProjectDirectory {
        self.deps.directory.as_ref()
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
    ) -> Result<ResolvedProject, ThreadsError> {
        resolve_project(self.directory(), principal, param, MODULE, write)
            .await
            .map_err(from_projects_error)
    }

    /// As [`project_for`](Self::project_for) for a list: `project=all` is accepted, and an absent
    /// `project` while isolation is off is no filter at all (the list stays what it was).
    ///
    /// # Errors
    /// As [`project_for`](Self::project_for).
    pub(crate) async fn project_filter(
        &self,
        cx: &Ctx,
        param: Option<&str>,
    ) -> Result<Option<Uuid>, ThreadsError> {
        let principal = cx.principal();
        if !principal.projects.is_scoped() && param.is_none_or(|p| p.trim().is_empty()) {
            return Ok(None);
        }
        match resolve_project_or_all(self.directory(), principal, param, MODULE, false).await {
            Ok(ProjectChoice::All) => Ok(None),
            Ok(ProjectChoice::One(p)) => Ok(Some(p.project.id.as_uuid())),
            Err(e) => Err(from_projects_error(e)),
        }
    }
}

/// The `project` ref of each id, by id (an id the registry does not know is absent).
pub(crate) async fn project_refs(
    deps: &crate::ThreadsDeps,
    ids: &[Uuid],
) -> Result<std::collections::HashMap<Uuid, ThreadProjectRef>, ThreadsError> {
    if ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let mut unique = ids.to_vec();
    unique.sort_unstable();
    unique.dedup();
    let found = deps
        .directory
        .find_many(&unique)
        .await
        .map_err(from_projects_error)?;
    Ok(found
        .iter()
        .map(|p| (p.project.id.as_uuid(), project_ref(p)))
        .collect())
}
