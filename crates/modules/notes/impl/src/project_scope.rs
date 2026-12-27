//! Projects in Notes (ADR-0112, PJ3): where a new space goes, whether a project takes writes, and
//! the names of the projects a result mentions. Reads are scoped by the predicate in `page_sql`
//! (pages) and by the project check in `spaces::role_in` (spaces).
use std::collections::HashMap;

use serde_json::Value;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_notes_api::{MODULE, NotesError, ProjectRef};
use wrapt_projects_api::{
    ALL, ProjectChoice, ProjectStatus, ProjectsError, resolve_project, resolve_project_or_all,
};

use crate::service::{Service, unavailable};

pub(crate) use wrapt_projects_api::DEFAULT_PROJECT_ID;

/// A directory or resolver failure as a Notes error.
pub(crate) fn mapped(error: ProjectsError) -> NotesError {
    match error {
        ProjectsError::NotFound => NotesError::ProjectNotFound,
        ProjectsError::Required => NotesError::ProjectRequired,
        ProjectsError::ModuleDisabled => NotesError::ProjectModuleDisabled,
        ProjectsError::Archived => NotesError::ProjectArchived,
        ProjectsError::Invalid(errors) => NotesError::Invalid(errors),
        other => unavailable(other),
    }
}

/// A row with no project counts as the first project until the backfill has reached it.
pub(crate) fn same_project(a: Option<Uuid>, b: Option<Uuid>) -> bool {
    a.unwrap_or(DEFAULT_PROJECT_ID) == b.unwrap_or(DEFAULT_PROJECT_ID)
}

/// `409 notes.cross_project_move`: the in-space move never changes a page's project.
pub(crate) fn cross_project_move() -> NotesError {
    NotesError::CodedConflict(vec![wrapt_core::FieldError::new(
        "/space_id",
        "notes.cross_project_move",
        "The space belongs to another project; move the page with :moveToProject.",
    )])
}

/// `409 notes.private_space_other_project`: until the contract step (PJ8) swaps the global unique
/// index, a person's private space exists in one project only.
pub(crate) fn private_space_other_project() -> NotesError {
    NotesError::CodedConflict(vec![wrapt_core::FieldError::new(
        "/project",
        "notes.private_space_other_project",
        "Your private space already exists in another project.",
    )])
}

/// `422 notes.space_other_project`: a page belongs to its space's project.
pub(crate) fn space_other_project() -> NotesError {
    NotesError::Invalid(vec![wrapt_core::FieldError::new(
        "/project",
        "notes.space_other_project",
        "A page belongs to the project of its space.",
    )])
}

impl Service {
    /// Whether `projects.isolation` is on. Read from the settings snapshot without registering the
    /// key (Notes does not own it); absent means off.
    pub(crate) fn isolation_on(&self) -> bool {
        self.deps
            .settings
            .entry("projects.isolation")
            .is_some_and(|entry| entry.effective == Value::Bool(true))
    }

    /// The project a new space goes to: the parameter wins; absent it is the caller's only project
    /// (the Default project while isolation is off); a system or all-projects caller with no
    /// project gets the Default project while isolation is off (producers keep working),
    /// `422 project.required` once it is on.
    pub(crate) async fn create_project(
        &self,
        cx: &Ctx,
        explicit: Option<&str>,
    ) -> Result<Uuid, NotesError> {
        let principal = cx.principal();
        let blank = explicit.map(str::trim).is_none_or(str::is_empty);
        let directory = &*self.deps.directory;
        match resolve_project(directory, principal, explicit, MODULE, true).await {
            Ok(found) => Ok(found.project.id.as_uuid()),
            Err(ProjectsError::Required)
                if blank
                    && principal.projects == wrapt_core::principal::ProjectSet::All
                    && !self.isolation_on() =>
            {
                let open = principal
                    .clone()
                    .with_projects(wrapt_core::principal::ProjectSet::Unscoped);
                resolve_project(directory, &open, None, MODULE, true)
                    .await
                    .map(|found| found.project.id.as_uuid())
                    .map_err(mapped)
            }
            Err(error) => Err(mapped(error)),
        }
    }

    /// Whether a scoped caller may write in `project`: an archived project is read-only
    /// (`409 project.archived`). Nothing is checked for the system principal and while isolation
    /// is off, so those paths never pay a lookup. Membership and the module switch are the
    /// predicate's and `decide_in_project`'s.
    pub(crate) async fn project_writable(
        &self,
        cx: &Ctx,
        project: Option<Uuid>,
    ) -> Result<(), NotesError> {
        let principal = cx.principal();
        let Some(id) = project else {
            return Ok(());
        };
        if wrapt_authz::is_system(principal) || !principal.projects.is_scoped() {
            return Ok(());
        }
        match self.deps.directory.find(&id.to_string()).await {
            Ok(Some(found)) if found.project.status == ProjectStatus::Archived => {
                Err(NotesError::ProjectArchived)
            }
            Ok(_) => Ok(()),
            Err(error) => Err(mapped(error)),
        }
    }

    /// The project a list asks for: `None` for `all` and for no parameter while isolation is off (the predicate alone
    /// scopes the rows), the id of one named project the caller reaches otherwise. Unknown and
    /// unreachable are the same `404`.
    pub(crate) async fn list_project(
        &self,
        cx: &Ctx,
        param: Option<&str>,
    ) -> Result<Option<Uuid>, NotesError> {
        let param = param.map(str::trim).filter(|p| !p.is_empty());
        if param == Some(ALL) {
            return Ok(None);
        }
        // No parameter: unchanged while isolation is off and for the system principal; otherwise
        // the caller's only project, and `422 project.required` for a caller of several.
        if param.is_none()
            && (wrapt_authz::is_system(cx.principal()) || !cx.principal().projects.is_scoped())
        {
            return Ok(None);
        }
        match resolve_project_or_all(&*self.deps.directory, cx.principal(), param, MODULE, false)
            .await
            .map_err(mapped)?
        {
            ProjectChoice::All => Ok(None),
            ProjectChoice::One(found) => Ok(Some(found.project.id.as_uuid())),
        }
    }

    /// The slug and name of each project, with one lookup. A project the directory no longer
    /// knows is absent from the map.
    pub(crate) async fn project_names(
        &self,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, ProjectRef>, NotesError> {
        let mut ids: Vec<Uuid> = ids.to_vec();
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        Ok(self
            .deps
            .directory
            .find_many(&ids)
            .await
            .map_err(mapped)?
            .into_iter()
            .map(|p| {
                let id = p.project.id.as_uuid();
                (
                    id,
                    ProjectRef {
                        id,
                        slug: p.project.slug,
                        name: p.project.name,
                    },
                )
            })
            .collect())
    }
}
