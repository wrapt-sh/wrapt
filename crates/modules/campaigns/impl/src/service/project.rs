//! The project a Campaigns request works in (ADR-0112 "Creating and listing", PJ6 B2).
//!
//! Three paths, as the plan's review answer B2 fixes them:
//!
//! * a route addressed by an `MC-n` key or a UUID derives the project from the campaign it reads
//!   (nothing here; `repo::visible` carries the project term);
//! * a create uses [`Service::project`], which is `resolve_project` with the module id;
//! * a collection (list, calendar, portfolio, active campaigns) uses [`Service::collection`], which
//!   is `resolve_project_or_all` turned into the [`Scope`] its SQL filters by.
//!
//! While isolation is off (`ProjectSet::Unscoped`) and no `project` is named, nothing is looked
//! up: the Default project is the answer and the collection filter is empty, so the statements
//! are the ones Campaigns issued before projects.

use uuid::Uuid;
use wrapt_campaigns_api::{CampaignsError, MODULE};
use wrapt_core::{Ctx, ErrorCode, principal::ProjectSet};
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, ProjectChoice, ProjectStatus, ProjectsError, resolve_project,
    resolve_project_or_all,
};

use super::{Service, unavailable};

/// The projects a collection query filters by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Scope {
    /// No project filter: isolation is off and no project was named, or an administrator asked
    /// for `project=all`.
    Any,
    /// One project.
    One(Uuid),
    /// These projects (`project=all` of a member: every project the caller reaches with the module on).
    Many(Vec<Uuid>),
}

impl Scope {
    /// Pushes ` AND <column> ...` for this scope. A row the backfill has not reached has no
    /// project and counts as the Default project's.
    pub(crate) fn push(&self, q: &mut sqlx::QueryBuilder<sqlx::Postgres>, column: &str) {
        match self {
            Self::Any => {}
            Self::One(id) => {
                q.push(" AND ");
                crate::repo::push_in_project(q, column, *id);
            }
            Self::Many(ids) => {
                q.push(format!(" AND ({column} = ANY("))
                    .push_bind(ids.clone());
                q.push(")");
                if ids.contains(&DEFAULT_PROJECT_ID) {
                    q.push(format!(" OR {column} IS NULL"));
                }
                q.push(")");
            }
        }
    }
}

/// Maps a registry failure to the module's.
pub(crate) fn from_projects(e: ProjectsError) -> CampaignsError {
    match e {
        ProjectsError::NotFound => CampaignsError::NotFound,
        ProjectsError::Required => CampaignsError::Project(ErrorCode::ProjectRequired),
        ProjectsError::ModuleDisabled => CampaignsError::Project(ErrorCode::ProjectModuleDisabled),
        ProjectsError::Archived => CampaignsError::Project(ErrorCode::ProjectArchived),
        ProjectsError::Invalid(errors) => CampaignsError::Invalid(errors),
        other => unavailable(other),
    }
}

impl Service {
    /// The same service working in the project `selector` names (a slug or id); `None` leaves the
    /// choice to the caller's principal.
    pub(crate) fn in_project(&self, selector: Option<String>) -> Self {
        let mut s = self.clone();
        s.selector = selector;
        s
    }

    /// The service working in the project of a create: the one the request named (query
    /// parameter), else the body's `project`, else the caller's own choice.
    pub(crate) fn for_create(&self, body: Option<&str>) -> Self {
        if self.selector.is_some() {
            self.clone()
        } else {
            self.in_project(body.map(str::to_owned))
        }
    }

    fn named(&self) -> Option<&str> {
        self.selector
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Nothing to resolve: no `project` named, and a principal that reaches every project without
    /// choosing one (isolation is off, or the system: consumers and jobs).
    fn defaulted(&self, p: &wrapt_core::principal::Principal) -> bool {
        self.named().is_none() && (!p.projects.is_scoped() || p.is_system())
    }

    /// The one project a create works in.
    pub(crate) async fn project(&self, cx: &Ctx, write: bool) -> Result<Uuid, CampaignsError> {
        let p = cx.principal();
        if self.defaulted(p) {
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

    /// What a collection read filters by.
    pub(crate) async fn collection(&self, cx: &Ctx) -> Result<Scope, CampaignsError> {
        let p = cx.principal();
        if self.defaulted(p) {
            return Ok(Scope::Any);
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
            ProjectChoice::One(r) => Scope::One(r.project.id.as_uuid()),
            ProjectChoice::All => match &p.projects {
                ProjectSet::Unscoped | ProjectSet::All => Scope::Any,
                ProjectSet::List(ids) => Scope::Many(
                    ids.iter()
                        .copied()
                        .filter(|id| {
                            !p.modules_off
                                .iter()
                                .any(|o| o.project == *id && o.module == MODULE)
                        })
                        .collect(),
                ),
            },
        })
    }

    /// Refuses a write into an archived project (`409 project.archived`). Looks nothing up while
    /// isolation is off.
    pub(crate) async fn project_writable(
        &self,
        cx: &Ctx,
        project: Option<Uuid>,
    ) -> Result<(), CampaignsError> {
        let (Some(project), true) = (project, cx.principal().projects.is_scoped()) else {
            return Ok(());
        };
        let Some(directory) = self.deps.projects.as_deref() else {
            return Ok(());
        };
        let found = directory
            .find(&project.to_string())
            .await
            .map_err(from_projects)?;
        match found {
            Some(r) if r.project.status == ProjectStatus::Archived => {
                Err(CampaignsError::Project(ErrorCode::ProjectArchived))
            }
            _ => Ok(()),
        }
    }
}
