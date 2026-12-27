//! Projects in Tasks (ADR-0112, PJ3): where a new task goes, whether a project takes writes, and
//! the names of the projects a result mentions. Reads are scoped by the predicate in `repo`.
use super::*;
use wrapt_projects_api::{
    ALL, DEFAULT_PROJECT_ID, ProjectChoice, ProjectStatus, ProjectsError, resolve_project,
    resolve_project_or_all,
};

/// A directory or resolver failure as a Tasks error.
pub(crate) fn mapped(error: ProjectsError) -> TasksError {
    match error {
        ProjectsError::NotFound => TasksError::ProjectNotFound,
        ProjectsError::Required => TasksError::ProjectRequired,
        ProjectsError::ModuleDisabled => TasksError::ProjectModuleDisabled,
        ProjectsError::Archived => TasksError::ProjectArchived,
        ProjectsError::Invalid(errors) => TasksError::Invalid(errors),
        other => unavailable(other),
    }
}

/// A row with no project counts as the first project until the backfill has reached it.
pub(crate) fn same_project(a: Option<Uuid>, b: Option<Uuid>) -> bool {
    a.unwrap_or(DEFAULT_PROJECT_ID) == b.unwrap_or(DEFAULT_PROJECT_ID)
}

pub(crate) fn parent_other_project() -> TasksError {
    TasksError::Invalid(vec![FieldError::new(
        "/parent",
        "tasks.parent_other_project",
        "A sub-task belongs to its parent's project.",
    )])
}

/// Which projects a catalog read covers (ADR-0112, PJ3 T3).
pub(crate) enum CatalogScope {
    /// Every project: a workspace admin, or `project=all` while isolation is off.
    Any,
    /// Exactly these projects; a row with no project counts as the first project.
    In(Vec<Uuid>),
    /// Every project except these (the ones where the module is off, for `project=all`).
    Except(Vec<Uuid>),
}

impl CatalogScope {
    /// Whether `project` (null is the first project) is covered.
    pub(crate) fn covers(&self, project: Option<Uuid>) -> bool {
        match self {
            Self::Any => true,
            Self::In(ids) => ids.contains(&project.unwrap_or(DEFAULT_PROJECT_ID)),
            Self::Except(ids) => !ids.contains(&project.unwrap_or(DEFAULT_PROJECT_ID)),
        }
    }
}

impl Service {
    /// The projects a catalog read covers: `?project=` names one the caller reaches (unknown and
    /// unreachable are the same `404`); no parameter is the first project while isolation is off,
    /// the caller's only project otherwise (`422 project.required` for several); `all` is every
    /// project the caller reaches with the module on.
    pub(crate) async fn catalog_scope(
        &self,
        cx: &Ctx,
        param: Option<&str>,
    ) -> Result<CatalogScope, TasksError> {
        use wrapt_core::principal::ProjectSet;
        let param = param.map(str::trim).filter(|p| !p.is_empty());
        let principal = cx.principal();
        if let Some(named) = param.filter(|p| *p != ALL) {
            return match resolve_project_or_all(
                &*self.deps.directory,
                principal,
                Some(named),
                MODULE,
                false,
            )
            .await
            .map_err(mapped)?
            {
                ProjectChoice::All => Ok(CatalogScope::Any),
                ProjectChoice::One(found) => Ok(CatalogScope::In(vec![found.project.id.as_uuid()])),
            };
        }
        let off: Vec<Uuid> = principal
            .modules_off
            .iter()
            .filter(|off| off.module == MODULE)
            .map(|off| off.project)
            .collect();
        if param.is_none() {
            // No parameter: while isolation is off the first project; otherwise the caller's
            // only project, and `422 project.required` for a caller of several (ADR-0112).
            if wrapt_authz::is_system(principal) {
                return Ok(CatalogScope::Any);
            }
            if !principal.projects.is_scoped() {
                return Ok(CatalogScope::In(vec![DEFAULT_PROJECT_ID]));
            }
            let found = resolve_project(&*self.deps.directory, principal, None, MODULE, false)
                .await
                .map_err(mapped)?;
            return Ok(CatalogScope::In(vec![found.project.id.as_uuid()]));
        }
        // `all`: every project the caller reaches with the module on; the system principal alone
        // is not narrowed.
        Ok(match &principal.projects {
            _ if wrapt_authz::is_system(principal) => CatalogScope::Any,
            ProjectSet::Unscoped => CatalogScope::Any,
            ProjectSet::All => CatalogScope::Except(off),
            ProjectSet::List(ids) => {
                CatalogScope::In(ids.iter().copied().filter(|id| !off.contains(id)).collect())
            }
        })
    }

    /// Whether the caller reaches the project of a catalog row (null is the first project) with
    /// the module on; an unreachable project is the same `404` as a missing row.
    pub(crate) fn catalog_reach(&self, cx: &Ctx, project: Option<Uuid>) -> Result<(), TasksError> {
        let principal = cx.principal();
        if wrapt_authz::is_system(principal) {
            return Ok(());
        }
        let id = project.unwrap_or(DEFAULT_PROJECT_ID);
        if !principal.projects.contains(id) {
            return Err(TasksError::NotFound);
        }
        if principal
            .modules_off
            .iter()
            .any(|off| off.project == id && off.module == MODULE)
        {
            return Err(TasksError::ProjectModuleDisabled);
        }
        Ok(())
    }

    /// Whether `projects.isolation` is on. Read from the settings snapshot without registering
    /// the key (Tasks does not own it); absent means off.
    pub(crate) fn isolation_on(&self) -> bool {
        self.deps
            .settings
            .entry("projects.isolation")
            .is_some_and(|entry| entry.effective == Value::Bool(true))
    }

    /// The project a new task goes to when the request names one or none: the parameter wins;
    /// absent it is the caller's only project (the Default project while isolation is off); a
    /// system or all-projects caller with no project gets the Default project while isolation is
    /// off (producers keep working), `422 project.required` once it is on.
    pub(crate) async fn create_project(
        &self,
        cx: &Ctx,
        explicit: Option<&str>,
    ) -> Result<Uuid, TasksError> {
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
    /// (`409 project.archived`). Nothing is checked for the system principal and while
    /// isolation is off, so those paths never pay a lookup.
    pub(crate) async fn project_writable(
        &self,
        cx: &Ctx,
        project: Option<Uuid>,
    ) -> Result<(), TasksError> {
        let principal = cx.principal();
        let Some(id) = project else {
            return Ok(());
        };
        if wrapt_authz::is_system(principal) || !principal.projects.is_scoped() {
            return Ok(());
        }
        match self.deps.directory.find(&id.to_string()).await {
            Ok(Some(found)) if found.project.status == ProjectStatus::Archived => {
                Err(TasksError::ProjectArchived)
            }
            Ok(_) => Ok(()),
            Err(error) => Err(mapped(error)),
        }
    }

    /// The project a list asks for: `None` for `all` and for no parameter while isolation is off
    /// (the predicate alone scopes the rows), the id of one named project the caller reaches otherwise. Unknown and
    /// unreachable are the same `404`.
    pub(crate) async fn list_project(
        &self,
        cx: &Ctx,
        param: Option<&str>,
    ) -> Result<Option<Uuid>, TasksError> {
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
    ) -> Result<HashMap<Uuid, ProjectRef>, TasksError> {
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

    /// Names the project of a task read from the row of `project`.
    pub(crate) async fn name_task(
        &self,
        task: &mut Task,
        project: Option<Uuid>,
    ) -> Result<(), TasksError> {
        if let Some(id) = project {
            task.project = self.project_names(&[id]).await?.remove(&id);
        }
        Ok(())
    }

    /// Names the project of a finished operation's task.
    pub(crate) async fn named(&self, mut done: repo::Done) -> Result<repo::Done, TasksError> {
        let project = done.project;
        self.name_task(&mut done.task, project).await?;
        Ok(done)
    }
}
