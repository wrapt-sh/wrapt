//! Projects in the A/B tests module (ADR-0112, PJ7 plan decisions 1, 2, 13, 17).
//!
//! `experiments.experiment.project_id`, `experiments.flag.project_id` and
//! `experiments.layer.project_id` are the scope keys; everything keyed by `experiment_id`,
//! `flag_id` or `layer_id` inherits through its parent. While `projects.isolation` is off
//! (`ProjectSet::Unscoped`) every read emits the legacy SQL and every authorization is the old
//! one; a create stores the first project. With isolation on a request resolves its project
//! (`resolve_project`), a read keeps the rows of the projects the caller reaches (and where the
//! module is on), and a change is decided against the target's own project (`decide_in_project`:
//! not a member or module off is `404`, an archived project is `409 project.archived`).

use std::collections::HashMap;

use uuid::Uuid;
use wrapt_ab_api::{AbError, ProjectRef};
use wrapt_authz::{Action, ProjectDecision, ProjectFacts, Resource, Visibility, decide_in_project};
use wrapt_core::Ctx;
use wrapt_core::principal::{Principal, ProjectSet};
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, ProjectChoice, ProjectStatus, ProjectsError, ResolvedProject,
    resolve_project, resolve_project_or_all,
};

use crate::service::{Service, unavailable};

/// The module id of the manifest.
pub(crate) const AB: &str = "ab";

/// The project condition of a read over a project column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Term {
    /// No project term: isolation is off, or the caller is the system principal. The SQL is the
    /// legacy text.
    Legacy,
    /// The row's project is one of these.
    In(Vec<Uuid>),
    /// The row has a project and it is none of these (a workspace admin: every project except
    /// those where the module is off).
    NotIn(Vec<Uuid>),
}

impl Term {
    /// Whether a row of `project` passes (for rows already read).
    pub(crate) fn allows(&self, project: Option<Uuid>) -> bool {
        match (self, project) {
            (Self::Legacy, _) => true,
            (Self::In(ids), Some(p)) => ids.contains(&p),
            (Self::NotIn(ids), Some(p)) => !ids.contains(&p),
            (_, None) => false,
        }
    }
}

/// The projects the caller reaches for the module, as a read term.
fn reach(principal: &Principal) -> Term {
    if principal.is_system() {
        return Term::Legacy;
    }
    let off: Vec<Uuid> = principal
        .modules_off
        .iter()
        .filter(|o| o.module == AB)
        .map(|o| o.project)
        .collect();
    match &principal.projects {
        ProjectSet::Unscoped => Term::Legacy,
        ProjectSet::All => Term::NotIn(off),
        ProjectSet::List(ids) => {
            Term::In(ids.iter().copied().filter(|i| !off.contains(i)).collect())
        }
    }
}

fn map(error: ProjectsError) -> AbError {
    match error {
        ProjectsError::NotFound => AbError::NotFound,
        ProjectsError::Required => AbError::ProjectRequired,
        ProjectsError::ModuleDisabled => AbError::ProjectModuleDisabled,
        ProjectsError::Archived => AbError::ProjectArchived,
        ProjectsError::Invalid(errors) => AbError::Invalid(errors),
        other => unavailable(other),
    }
}

impl Service {
    /// Whether project rules apply to this caller: isolation is on for them and they are not the
    /// system principal.
    pub(crate) fn scoped(cx: &Ctx) -> bool {
        let p = cx.principal();
        !p.is_system() && p.projects.is_scoped()
    }

    /// The read term (legacy while isolation is off).
    pub(crate) fn read_term(cx: &Ctx) -> Term {
        reach(cx.principal())
    }

    /// The project a create works in: the `project` parameter, else the caller's only project,
    /// else the first project while isolation is off. `None` when the service has no directory
    /// (rows then carry no project, as before).
    ///
    /// # Errors
    /// `ProjectRequired`, `NotFound`, `ProjectModuleDisabled`, `ProjectArchived`.
    pub(crate) async fn resolve_write(
        &self,
        cx: &Ctx,
        param: Option<&str>,
    ) -> Result<Option<ResolvedProject>, AbError> {
        let Some(directory) = &self.deps.projects else {
            return Ok(None);
        };
        resolve_project(directory.as_ref(), cx.principal(), param, AB, true)
            .await
            .map(Some)
            .map_err(map)
    }

    /// The project id a create stamps: [`Self::resolve_write`]'s project, else the first project
    /// (also with no project directory: the column is contracted in PJ8b, so no row is null).
    ///
    /// # Errors
    /// As [`Self::resolve_write`].
    pub(crate) async fn write_project(
        &self,
        cx: &Ctx,
        param: Option<&str>,
    ) -> Result<Option<Uuid>, AbError> {
        Ok(Some(
            self.resolve_write(cx, param)
                .await?
                .map_or(DEFAULT_PROJECT_ID, |r| r.project.id.as_uuid()),
        ))
    }

    /// The read term of a list and the one project it is narrowed to: `project=all` (no
    /// narrowing), one project, or (isolation off) no narrowing.
    ///
    /// # Errors
    /// As [`Self::resolve_write`], without the archived case.
    pub(crate) async fn resolve_read(
        &self,
        cx: &Ctx,
        param: Option<&str>,
    ) -> Result<(Term, Option<Uuid>), AbError> {
        let term = Self::read_term(cx);
        let Some(directory) = self.deps.projects.as_ref().filter(|_| Self::scoped(cx)) else {
            return Ok((term, None));
        };
        let choice = resolve_project_or_all(directory.as_ref(), cx.principal(), param, AB, false)
            .await
            .map_err(map)?;
        Ok(match choice {
            ProjectChoice::All => (term, None),
            ProjectChoice::One(project) => {
                let id = project.project.id.as_uuid();
                (Term::In(vec![id]), Some(id))
            }
        })
    }

    /// The condition that narrows a registry list to the project the `project` parameter names;
    /// `None` for `all`, for no parameter and while isolation is off (the legacy list).
    ///
    /// # Errors
    /// As [`Self::resolve_read`].
    pub(crate) async fn project_filter(
        &self,
        cx: &Ctx,
        param: Option<&str>,
    ) -> Result<Option<wrapt_core::query::Filter>, AbError> {
        use wrapt_core::query::{Condition, Filter, Op, Value};
        Ok(self.resolve_read(cx, param).await?.1.map(|id| {
            Filter::Condition(Condition {
                field: "project".to_owned(),
                op: Op::Eq,
                value: Value::String(id.to_string()),
            })
        }))
    }

    /// Whether a property (or any row) of `owner` belongs to `project`: a null reads as the
    /// first project until the contract step. Only checked while isolation is on for the caller.
    pub(crate) fn same_project(cx: &Ctx, owner: Option<Uuid>, project: Option<Uuid>) -> bool {
        !Self::scoped(cx)
            || owner.unwrap_or(DEFAULT_PROJECT_ID) == project.unwrap_or(DEFAULT_PROJECT_ID)
    }

    /// Fails `NotFound` when the caller does not reach the row's project (or the module is off
    /// there): a row of another project is never confirmed.
    pub(crate) fn check_visible(cx: &Ctx, project: Option<Uuid>) -> Result<(), AbError> {
        if Self::read_term(cx).allows(project) {
            Ok(())
        } else {
            Err(AbError::NotFound)
        }
    }

    /// Decides `action` on a row of `project` for the caller (ADR-0112 decision 13). While
    /// isolation is off this is a no-op. `NotFound` for a project the caller does not reach or
    /// where the module is off (also for a row with no project once isolation is on), `Forbidden`
    /// for a refused action, `ProjectArchived` while the project is read-only.
    ///
    /// # Errors
    /// The refusals above, or a store failure.
    pub(crate) async fn authorize_in_project(
        &self,
        cx: &Ctx,
        action: Action,
        project: Option<Uuid>,
    ) -> Result<(), AbError> {
        if !Self::scoped(cx) {
            return Ok(());
        }
        let archived = match (project, &self.deps.projects) {
            (Some(id), Some(directory)) => directory
                .find(&id.to_string())
                .await
                .map_err(map)?
                .is_some_and(|p| p.project.status == ProjectStatus::Archived),
            _ => false,
        };
        let resource = Resource {
            id: Uuid::nil(),
            module: AB,
            visibility: Visibility::Org,
            acl_principals: &[],
            data_class: None,
        };
        let facts = ProjectFacts {
            project,
            archived,
            ..ProjectFacts::in_project(project.unwrap_or_else(Uuid::nil))
        };
        match decide_in_project(cx.principal(), action, &resource, &facts) {
            ProjectDecision::Allow => Ok(()),
            ProjectDecision::NotFound => Err(AbError::NotFound),
            ProjectDecision::Forbidden(_) => Err(AbError::Forbidden),
            ProjectDecision::Conflict => Err(AbError::ProjectArchived),
        }
    }

    /// The `{id, slug, name}` of these projects, for responses; empty while isolation is off for
    /// the caller or without a directory.
    pub(crate) async fn project_refs(
        &self,
        cx: &Ctx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, ProjectRef>, AbError> {
        let Some(directory) = self.deps.projects.as_ref().filter(|_| Self::scoped(cx)) else {
            return Ok(HashMap::new());
        };
        let mut unique = ids.to_vec();
        unique.sort_unstable();
        unique.dedup();
        if unique.is_empty() {
            return Ok(HashMap::new());
        }
        Ok(directory
            .find_many(&unique)
            .await
            .map_err(map)?
            .into_iter()
            .map(|r| {
                let id = r.project.id.as_uuid();
                (
                    id,
                    ProjectRef {
                        id,
                        slug: r.project.slug,
                        name: r.project.name,
                    },
                )
            })
            .collect())
    }

    /// Fills `project` on responses for a caller with isolation on.
    pub(crate) async fn attach<T>(
        &self,
        cx: &Ctx,
        items: &mut [T],
        project_id: impl Fn(&T) -> Option<Uuid> + Send,
        set: impl Fn(&mut T, Option<ProjectRef>) + Send,
    ) -> Result<(), AbError>
    where
        T: Send,
    {
        let ids: Vec<Uuid> = items.iter().filter_map(&project_id).collect();
        let refs = self.project_refs(cx, &ids).await?;
        if refs.is_empty() {
            return Ok(());
        }
        for item in items {
            let project = project_id(item).and_then(|id| refs.get(&id).cloned());
            set(item, project);
        }
        Ok(())
    }
}
