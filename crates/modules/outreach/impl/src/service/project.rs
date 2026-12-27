//! The project an Outreach row belongs to (ADR-0112, PJ6 T6). Outreach is not switchable and has
//! no project of its own: a draft or a send request lives in the project of what it was written
//! from, else in the project the caller names, else the caller's only project.
//!
//! While isolation is off (`ProjectSet::Unscoped`, or the system) and no `project` is named, no
//! lookup happens and the answer is the Default project.

use uuid::Uuid;
use wrapt_core::principal::ProjectSet;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_outreach_api::{MODULE, OutreachError, SourceInfo};
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, ProjectChoice, ProjectStatus, ProjectsError, resolve_project,
    resolve_project_or_all,
};

use super::{Service, unavailable};

fn from_projects(e: ProjectsError) -> OutreachError {
    match e {
        ProjectsError::NotFound => OutreachError::NotFound,
        ProjectsError::Required => OutreachError::Project(ErrorCode::ProjectRequired),
        ProjectsError::ModuleDisabled => OutreachError::Project(ErrorCode::ProjectModuleDisabled),
        ProjectsError::Archived => OutreachError::Project(ErrorCode::ProjectArchived),
        ProjectsError::Invalid(errors) => OutreachError::Invalid(errors),
        other => unavailable(other),
    }
}

impl Service {
    fn named(&self) -> Option<&str> {
        self.selector
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// The project of a new draft or send request: the home project of the entity the mail is
    /// written from (`info.visibility_entity_id`, in the graph), else the one the caller named or
    /// has. A source whose entity has no project yet counts as no source.
    pub(crate) async fn row_project(
        &self,
        cx: &Ctx,
        info: &SourceInfo,
        write: bool,
    ) -> Result<Uuid, OutreachError> {
        if let Some(entity) = info.visibility_entity_id {
            let mut tx = self.begin_read(cx).await?;
            let found = self
                .deps
                .graph
                .project_of(&mut tx, entity)
                .await
                .map_err(unavailable)?;
            tx.rollback().await.map_err(unavailable)?;
            if let Some(project) = found {
                self.writable(project).await?;
                return Ok(project);
            }
        }
        let p = cx.principal();
        if self.named().is_none() && (!p.projects.is_scoped() || p.is_system()) {
            return Ok(DEFAULT_PROJECT_ID);
        }
        let directory = self
            .deps
            .projects
            .as_deref()
            .ok_or_else(|| unavailable("projects"))?;
        resolve_project(directory, p, self.selector.as_deref(), MODULE, write)
            .await
            .map(|r| r.project.id.as_uuid())
            .map_err(from_projects)
    }

    /// Refuses a write into an archived project (`409 project.archived`, ADR-0112). Nothing is
    /// looked up for the Default project, so with isolation off (only the Default project) or
    /// without a directory the answer is always yes.
    pub(crate) async fn writable(&self, project: Uuid) -> Result<(), OutreachError> {
        if project == DEFAULT_PROJECT_ID {
            return Ok(());
        }
        let Some(directory) = self.deps.projects.as_deref() else {
            return Ok(());
        };
        match directory
            .find(&project.to_string())
            .await
            .map_err(from_projects)?
        {
            Some(r) if r.project.status == ProjectStatus::Archived => {
                Err(OutreachError::Project(ErrorCode::ProjectArchived))
            }
            _ => Ok(()),
        }
    }

    /// The projects a list filters by: `None` while isolation is off and none is named, the
    /// named project, or with `project=all` every project the caller reaches.
    pub(crate) async fn scope(&self, cx: &Ctx) -> Result<Option<Vec<Uuid>>, OutreachError> {
        let p = cx.principal();
        if self.named().is_none() && (!p.projects.is_scoped() || p.is_system()) {
            return Ok(None);
        }
        let directory = self
            .deps
            .projects
            .as_deref()
            .ok_or_else(|| unavailable("projects"))?;
        let choice = resolve_project_or_all(directory, p, self.selector.as_deref(), MODULE, false)
            .await
            .map_err(from_projects)?;
        Ok(match choice {
            ProjectChoice::One(r) => Some(vec![r.project.id.as_uuid()]),
            ProjectChoice::All => match &p.projects {
                ProjectSet::Unscoped | ProjectSet::All => None,
                ProjectSet::List(ids) => Some(ids.clone()),
            },
        })
    }

    /// Whether a row of `project` (`None`: the Default project's) is in the caller's projects.
    /// Everything is while isolation is off.
    pub(crate) fn reaches(cx: &Ctx, project: Option<Uuid>) -> bool {
        let p = cx.principal();
        !p.projects.is_scoped()
            || p.is_system()
            || p.projects.contains(project.unwrap_or(DEFAULT_PROJECT_ID))
    }
}
