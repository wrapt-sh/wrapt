//! Projects in the Revenue module (ADR-0112, PJ7 plan decisions 1, 2, 6, 7, 13, 14, 15).
//!
//! `revenue.source.project_id` is the scope key; every `revenue.*` child row inherits through
//! `source_id`. While `projects.isolation` is off (`ProjectSet::Unscoped`) every read emits the
//! legacy SQL and every authorization is the old one; a create stores the first project. With
//! isolation on a request resolves its project (`resolve_project`), a read keeps the sources of
//! the projects the caller reaches (and where the module is on), and a change is decided against
//! the source's own project (`decide_in_project`: not a member or module off is `404`, an
//! archived project is `409 project.archived`). A null project reads as the first project until
//! the contract step.

use std::collections::HashMap;

use uuid::Uuid;
use wrapt_authz::{Action, ProjectDecision, ProjectFacts, Resource, Visibility, decide_in_project};
use wrapt_core::principal::{Principal, ProjectSet};
use wrapt_core::{Ctx, FieldError};
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, ProjectChoice, ProjectStatus, ProjectsError, ResolvedProject,
    resolve_project, resolve_project_or_all,
};
use wrapt_revenue_api::{MODULE, ProjectRef, RevenueError};

use crate::service::{Service, unavailable};

/// The workspace's `projects.isolation` setting, read here (the projects service owns and
/// registers it).
const ISOLATION: wrapt_settings::SettingKey<bool> =
    wrapt_settings::SettingKey::new("projects.isolation", || false);

/// The project condition of a read over a source's project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Term {
    /// No project term: isolation is off, or the caller is the system principal. The SQL is the
    /// legacy text.
    Legacy,
    /// The source's project is one of these.
    In(Vec<Uuid>),
    /// The source's project is none of these (a workspace admin: every project except those
    /// where the module is off).
    NotIn(Vec<Uuid>),
}

impl Term {
    /// Whether a source of `project` passes; a null reads as the first project.
    pub(crate) fn allows(&self, project: Option<Uuid>) -> bool {
        let project = project.unwrap_or(DEFAULT_PROJECT_ID);
        match self {
            Self::Legacy => true,
            Self::In(ids) => ids.contains(&project),
            Self::NotIn(ids) => !ids.contains(&project),
        }
    }
}

fn reach(principal: &Principal) -> Term {
    if principal.is_system() {
        return Term::Legacy;
    }
    let off: Vec<Uuid> = principal
        .modules_off
        .iter()
        .filter(|o| o.module == MODULE)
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

fn map(error: ProjectsError) -> RevenueError {
    match error {
        ProjectsError::NotFound => RevenueError::NotFound,
        ProjectsError::Required => RevenueError::ProjectRequired,
        ProjectsError::ModuleDisabled => RevenueError::ProjectModuleDisabled,
        ProjectsError::Archived => RevenueError::ProjectArchived,
        ProjectsError::Invalid(errors) => RevenueError::Invalid(errors),
        other => unavailable(other),
    }
}

/// A source as a read sees it.
#[derive(Debug, Clone)]
pub(crate) struct Visible {
    pub id: Uuid,
    /// The project-local key, the public name of the source.
    pub key: String,
    /// What people call it.
    pub label: String,
    /// The immutable warehouse identity (ADR-0112 "PJ8h notes"): ClickHouse `source_id`. Read
    /// by the warehouse-identity switch (PJ8h T3).
    #[allow(dead_code)]
    pub warehouse_id: String,
    pub currency: String,
}

/// The sources a read covers, after the project term.
#[derive(Debug, Clone)]
pub(crate) struct Sources {
    /// The sources that pass, by key.
    pub list: Vec<Visible>,
    /// Whether some source was left out: the ClickHouse reads then restrict to `list`.
    pub restricted: bool,
}

/// How a request names the project of a source key (PJ8h, ADR-0112 "Per-project uniqueness"):
/// the key is unique per project, so a lookup is `(project, key)`.
///
/// With a project named (the `project` parameter) the source is that project's. With none named,
/// the sources the caller reaches decide: one match is the source (so a request of the previous
/// client, which sends no project, keeps working while a key is unique), several matches are
/// `409 revenue.source_key_ambiguous`; a caller with isolation off gets the first project's source.
#[derive(Debug, Clone)]
pub(crate) struct KeyScope {
    term: Term,
    project: Option<Uuid>,
}

impl KeyScope {
    /// No project named: the sources the caller reaches.
    pub(crate) fn visible(cx: &Ctx) -> Self {
        Self {
            term: Service::read_term(cx),
            project: None,
        }
    }

    /// Whether a source of `project` is one this scope covers: reached by the caller and, when a
    /// project is named, that one.
    pub(crate) fn reaches(&self, project: Uuid) -> bool {
        self.term.allows(Some(project)) && self.project.is_none_or(|p| p == project)
    }

    /// Picks the one source of `rows` (`(value, project)` of every source that has the key): those
    /// the caller reaches, in the named project. A null project reads as the first project.
    ///
    /// # Errors
    /// `NotFound` when none passes (a hidden source is never confirmed), `SourceKeyAmbiguous` when
    /// several do and the first project cannot decide.
    pub(crate) fn pick<T>(&self, rows: Vec<(T, Option<Uuid>)>) -> Result<T, RevenueError> {
        let mut hits: Vec<(T, Uuid)> = rows
            .into_iter()
            .map(|(value, project)| (value, project.unwrap_or(DEFAULT_PROJECT_ID)))
            .filter(|(_, project)| {
                self.term.allows(Some(*project)) && self.project.is_none_or(|p| p == *project)
            })
            .collect();
        match hits.len() {
            0 => Err(RevenueError::NotFound),
            1 => Ok(hits.remove(0).0),
            _ => {
                // Isolation off: the first project's source is the one every old path meant.
                if self.term == Term::Legacy
                    && let Some(i) = hits.iter().position(|(_, p)| *p == DEFAULT_PROJECT_ID)
                {
                    return Ok(hits.remove(i).0);
                }
                Err(RevenueError::SourceKeyAmbiguous)
            }
        }
    }
}

/// The id of the source named `key` that `scope` selects.
///
/// # Errors
/// As [`KeyScope::pick`], or a store failure.
pub(crate) async fn source_id_by_key(
    tx: &mut wrapt_db::Tx,
    key: &str,
    scope: &KeyScope,
) -> Result<Uuid, RevenueError> {
    let rows: Vec<(Uuid, Option<Uuid>)> =
        sqlx::query_as("SELECT id, project_id FROM revenue.source WHERE key = $1 ORDER BY id")
            .bind(key)
            .fetch_all(&mut **tx)
            .await
            .map_err(unavailable)?;
    scope.pick(rows)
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

    /// The key scope of a request: the `project` parameter when it names one (checked against the
    /// caller's projects: a project the caller does not reach is `404`), else every project the
    /// caller reaches. `all` or an empty parameter name none.
    ///
    /// # Errors
    /// `NotFound` for an unknown or unreached project, or the project errors of
    /// [`Self::resolve_read`].
    pub(crate) async fn key_scope(
        &self,
        cx: &Ctx,
        param: Option<&str>,
    ) -> Result<KeyScope, RevenueError> {
        let scope = KeyScope::visible(cx);
        let Some(param) = param
            .map(str::trim)
            .filter(|p| !p.is_empty() && *p != "all")
        else {
            return Ok(scope);
        };
        let id = match &self.deps.projects {
            Some(_) if Self::scoped(cx) => self
                .resolve_read(cx, Some(param))
                .await?
                .1
                .ok_or(RevenueError::NotFound)?,
            Some(directory) => match directory.find(param).await.map_err(map)? {
                Some(found) => found.project.id.as_uuid(),
                // Isolation off: a `project` that names nothing is ignored (the first project).
                None if !cx.principal().is_system() => return Ok(scope),
                None => return Err(RevenueError::NotFound),
            },
            // No directory (a service built without one): the id itself.
            None => Uuid::parse_str(param).map_err(|_| RevenueError::NotFound)?,
        };
        if !scope.term.allows(Some(id)) {
            return Err(RevenueError::NotFound);
        }
        Ok(KeyScope {
            project: Some(id),
            ..scope
        })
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
    ) -> Result<Option<ResolvedProject>, RevenueError> {
        let Some(directory) = &self.deps.projects else {
            return Ok(None);
        };
        resolve_project(directory.as_ref(), cx.principal(), param, MODULE, true)
            .await
            .map(Some)
            .map_err(map)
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
    ) -> Result<(Term, Option<Uuid>), RevenueError> {
        let term = Self::read_term(cx);
        let Some(directory) = self.deps.projects.as_ref().filter(|_| Self::scoped(cx)) else {
            return Ok((term, None));
        };
        let choice =
            resolve_project_or_all(directory.as_ref(), cx.principal(), param, MODULE, false)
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

    /// The read term of a source list or status: with isolation on the project the request names
    /// (`all` widens to every project the caller reaches); with none named, every project the
    /// caller reaches (a caller with no project at hand, such as an agent or the CRM admin list,
    /// is not made to pick one); with isolation off, no narrowing.
    ///
    /// # Errors
    /// The project errors of [`Self::resolve_read`].
    pub(crate) async fn list_term(
        &self,
        cx: &Ctx,
        param: Option<&str>,
    ) -> Result<Term, RevenueError> {
        if !Self::scoped(cx) {
            return Ok(Term::Legacy);
        }
        if param.is_some_and(|p| !p.trim().is_empty()) {
            Ok(self.resolve_read(cx, param).await?.0)
        } else {
            Ok(Self::read_term(cx))
        }
    }

    /// The project a system caller (a consumer or a job) names: it reaches every project, so the
    /// project parameter is the only narrowing it has (PJ8h: the CRM resolves a snapshot's key in
    /// the deal's project). `None` for any other caller, or when no project is named.
    async fn system_project(
        &self,
        cx: &Ctx,
        param: Option<&str>,
    ) -> Result<Option<Uuid>, RevenueError> {
        let Some(param) = param
            .map(str::trim)
            .filter(|p| !p.is_empty() && *p != "all")
            .filter(|_| cx.principal().is_system())
        else {
            return Ok(None);
        };
        match &self.deps.projects {
            Some(directory) => Ok(Some(
                directory
                    .find(param)
                    .await
                    .map_err(map)?
                    .ok_or(RevenueError::NotFound)?
                    .project
                    .id
                    .as_uuid(),
            )),
            None => Uuid::parse_str(param)
                .map(Some)
                .map_err(|_| RevenueError::NotFound),
        }
    }

    /// The sources a read covers. With isolation off every source (no extra query beyond the
    /// list). With it on, those of the projects the caller reaches, narrowed by `param` when
    /// `resolve` is set (a request that names no source), else by the term alone.
    ///
    /// # Errors
    /// The project errors of [`Self::resolve_read`], or a store failure.
    pub(crate) async fn visible_sources(
        &self,
        cx: &Ctx,
        param: Option<&str>,
        resolve: bool,
    ) -> Result<Sources, RevenueError> {
        let mut tx = self.begin(cx).await?;
        let rows: Vec<(Uuid, String, String, String, String, Option<Uuid>)> = sqlx::query_as(
            "SELECT id, key, label, warehouse_id, currency, project_id FROM revenue.source \
             ORDER BY key, id",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let term = if Self::scoped(cx) {
            if resolve || param.is_some_and(|p| !p.trim().is_empty()) {
                self.resolve_read(cx, param).await?.0
            } else {
                Self::read_term(cx)
            }
        } else if let Some(project) = self.system_project(cx, param).await? {
            Term::In(vec![project])
        } else {
            Term::Legacy
        };
        let total = rows.len();
        let list: Vec<Visible> = rows
            .into_iter()
            .filter(|(_, _, _, _, _, project)| term.allows(*project))
            .map(|(id, key, label, warehouse_id, currency, _)| Visible {
                id,
                key,
                label,
                warehouse_id,
                currency,
            })
            .collect();
        let restricted = list.len() != total;
        Ok(Sources { list, restricted })
    }

    /// Fails `NotFound` when the caller does not reach the project of source `key` (or the module
    /// is off there): a source of another project is never confirmed.
    ///
    /// # Errors
    /// `NotFound` for a hidden source (an unknown key is `NotFound` too), or a store failure.
    pub(crate) async fn check_source_visible(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<(), RevenueError> {
        self.check_source_visible_in(cx, key, &KeyScope::visible(cx))
            .await
    }

    /// [`Self::check_source_visible`] with the project the request names.
    ///
    /// # Errors
    /// As [`KeyScope::pick`], or a store failure.
    pub(crate) async fn check_source_visible_in(
        &self,
        cx: &Ctx,
        key: &str,
        scope: &KeyScope,
    ) -> Result<(), RevenueError> {
        if !Self::scoped(cx) {
            return Ok(());
        }
        let mut tx = self.begin(cx).await?;
        let found = source_id_by_key(&mut tx, key, scope).await;
        tx.rollback().await.map_err(unavailable)?;
        found.map(|_| ())
    }

    /// Decides `action` on a source of `project` for the caller (ADR-0112 decision 13). While
    /// isolation is off this is a no-op. `NotFound` for a project the caller does not reach or
    /// where the module is off, `Forbidden` for a refused action, `ProjectArchived` while the
    /// project is read-only. A null project reads as the first project.
    ///
    /// # Errors
    /// The refusals above, or a store failure.
    pub(crate) async fn authorize_in_project(
        &self,
        cx: &Ctx,
        action: Action,
        project: Option<Uuid>,
    ) -> Result<(), RevenueError> {
        if !Self::scoped(cx) {
            return Ok(());
        }
        let project = project.unwrap_or(DEFAULT_PROJECT_ID);
        let archived = match &self.deps.projects {
            Some(directory) => directory
                .find(&project.to_string())
                .await
                .map_err(map)?
                .is_some_and(|p| p.project.status == ProjectStatus::Archived),
            None => false,
        };
        let resource = Resource {
            id: Uuid::nil(),
            module: MODULE,
            visibility: Visibility::Org,
            acl_principals: &[],
            data_class: None,
        };
        let facts = ProjectFacts {
            project: Some(project),
            archived,
            ..ProjectFacts::in_project(project)
        };
        match decide_in_project(cx.principal(), action, &resource, &facts) {
            ProjectDecision::Allow => Ok(()),
            ProjectDecision::NotFound => Err(RevenueError::NotFound),
            ProjectDecision::Forbidden(_) => Err(RevenueError::Forbidden),
            ProjectDecision::Conflict => Err(RevenueError::ProjectArchived),
        }
    }

    /// Authorizes `action` on the source named `key` (`NotFound` for an unknown key, as every
    /// source lookup does). No query while isolation is off.
    ///
    /// # Errors
    /// As [`Self::authorize_in_project`].
    pub(crate) async fn authorize_source_key(
        &self,
        cx: &Ctx,
        action: Action,
        key: &str,
    ) -> Result<(), RevenueError> {
        self.authorize_source_key_in(cx, action, key, &KeyScope::visible(cx))
            .await
    }

    /// [`Self::authorize_source_key`] with the project the request names.
    ///
    /// # Errors
    /// As [`Self::authorize_in_project`] and [`KeyScope::pick`].
    pub(crate) async fn authorize_source_key_in(
        &self,
        cx: &Ctx,
        action: Action,
        key: &str,
        scope: &KeyScope,
    ) -> Result<(), RevenueError> {
        if !Self::scoped(cx) {
            return Ok(());
        }
        let project = self.source_project_of_key(cx, key, scope).await?;
        self.authorize_in_project(cx, action, project).await
    }

    /// The stored project of the source the key and scope select.
    async fn source_project_of_key(
        &self,
        cx: &Ctx,
        key: &str,
        scope: &KeyScope,
    ) -> Result<Option<Uuid>, RevenueError> {
        let mut tx = self.begin(cx).await?;
        let rows: Result<Vec<Option<Uuid>>, _> =
            sqlx::query_scalar("SELECT project_id FROM revenue.source WHERE key = $1 ORDER BY id")
                .bind(key)
                .fetch_all(&mut *tx)
                .await;
        tx.rollback().await.map_err(unavailable)?;
        scope.pick(
            rows.map_err(unavailable)?
                .into_iter()
                .map(|p| (p, p))
                .collect(),
        )
    }

    /// The project of the source named `key`, authorized for `Write` (ADR-0112, Projects FU2): what
    /// a proposal that names the source declares as its destination. `None` while isolation is off
    /// (the shell decides); `NotFound` for an unknown key or a project the caller does not reach.
    ///
    /// # Errors
    /// As [`Self::authorize_in_project`].
    pub(crate) async fn source_destination(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Option<Uuid>, RevenueError> {
        if !Self::scoped(cx) {
            return Ok(None);
        }
        let project = self
            .source_project_of_key(cx, key, &KeyScope::visible(cx))
            .await?;
        self.authorize_in_project(cx, Action::Write, project)
            .await?;
        Ok(Some(project.unwrap_or(DEFAULT_PROJECT_ID)))
    }

    /// Authorizes `action` on the source behind row `id` of a child table: `price_override`,
    /// `mrr_override` or `exclusion`. An unknown row is `NotFound`.
    ///
    /// # Errors
    /// As [`Self::authorize_in_project`].
    pub(crate) async fn authorize_child(
        &self,
        cx: &Ctx,
        action: Action,
        table: ChildTable,
        id: Uuid,
    ) -> Result<(), RevenueError> {
        if !Self::scoped(cx) {
            return Ok(());
        }
        let mut tx = self.begin(cx).await?;
        let project: Option<Option<Uuid>> = sqlx::query_scalar(table.sql())
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let project = project.ok_or(RevenueError::NotFound)?;
        self.authorize_in_project(cx, action, project).await
    }

    /// Fills `project` on source summaries for a caller with isolation on.
    pub(crate) async fn attach_projects(
        &self,
        cx: &Ctx,
        items: &mut [wrapt_revenue_api::SourceSummary],
    ) -> Result<(), RevenueError> {
        let Some(directory) = self.deps.projects.as_ref().filter(|_| Self::scoped(cx)) else {
            return Ok(());
        };
        let mut ids: Vec<Uuid> = items
            .iter()
            .map(|s| s.project_id.unwrap_or(DEFAULT_PROJECT_ID))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return Ok(());
        }
        let refs: HashMap<Uuid, ProjectRef> = directory
            .find_many(&ids)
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
            .collect();
        for item in items {
            item.project = refs
                .get(&item.project_id.unwrap_or(DEFAULT_PROJECT_ID))
                .cloned();
        }
        Ok(())
    }

    /// The source ids a configuration list is limited to (`None`: no limit, the SQL already names
    /// the source or isolation is off). A named source must resolve in `scope` (`NotFound`
    /// otherwise); else the project parameter narrows (`project=all` or none: every source the
    /// caller reaches). Ids, not keys: two projects may share a key.
    ///
    /// # Errors
    /// `NotFound` for a hidden source, the project errors, or a store failure.
    pub(crate) async fn allowed_source_ids(
        &self,
        cx: &Ctx,
        source: Option<&str>,
        project: Option<&str>,
        scope: &KeyScope,
    ) -> Result<Option<std::collections::HashSet<Uuid>>, RevenueError> {
        if !Self::scoped(cx) {
            return Ok(None);
        }
        if let Some(key) = source {
            self.check_source_visible_in(cx, key, scope).await?;
            return Ok(None);
        }
        let sources = self.visible_sources(cx, project, true).await?;
        Ok(Some(sources.list.into_iter().map(|s| s.id).collect()))
    }

    /// The `(key, project id)` of the source whose warehouse id is `warehouse_id`, when the caller
    /// reaches its project (and it is the project the request names, if one is named).
    ///
    /// # Errors
    /// `NotFound` for an unreached named project, or a store failure.
    pub(crate) async fn source_of_warehouse(
        &self,
        cx: &Ctx,
        warehouse_id: &str,
        project: Option<&str>,
    ) -> Result<Option<(String, String)>, RevenueError> {
        let scope = self.key_scope(cx, project).await?;
        let mut tx = self.begin(cx).await?;
        let row: Option<(String, Option<Uuid>)> =
            sqlx::query_as("SELECT key, project_id FROM revenue.source WHERE warehouse_id = $1")
                .bind(warehouse_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        Ok(row.and_then(|(key, project_id)| {
            let project_id = project_id.unwrap_or(DEFAULT_PROJECT_ID);
            scope
                .reaches(project_id)
                .then(|| (key, project_id.to_string()))
        }))
    }

    /// Whether a saved segment may be seen: one that names a source needs that source visible.
    pub(crate) async fn segment_allowed(
        &self,
        cx: &Ctx,
        filter: &wrapt_revenue_api::SegmentFilter,
    ) -> Result<(), RevenueError> {
        match filter.source.as_deref() {
            Some(key) if key != "all" => self.check_source_visible(cx, key).await,
            _ => Ok(()),
        }
    }

    /// One source summary with its project named (isolation on).
    pub(crate) async fn attach_one(
        &self,
        cx: &Ctx,
        summary: wrapt_revenue_api::SourceSummary,
    ) -> Result<wrapt_revenue_api::SourceSummary, RevenueError> {
        let mut one = [summary];
        self.attach_projects(cx, &mut one).await?;
        let [summary] = one;
        Ok(summary)
    }

    /// The project of a source for events: the stored one. A null (a source the backfill has not
    /// reached) leaves the event unstamped.
    pub(crate) async fn source_project(
        tx: &mut wrapt_db::Tx,
        source_id: Uuid,
    ) -> Result<Option<Uuid>, RevenueError> {
        let project: Option<Option<Uuid>> =
            sqlx::query_scalar("SELECT project_id FROM revenue.source WHERE id = $1")
                .bind(source_id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(unavailable)?;
        Ok(project.flatten())
    }

    /// The project a new source gets (decision 6): the request's project (checked against the
    /// caller's rights and, with isolation on, the Stripe account's binding); for a caller that is
    /// the platform (the connect event) the account's binding when exactly one project binds it,
    /// else the first project. With no project directory the first project too: the column is
    /// contracted (PJ8b) and no source may carry a null.
    ///
    /// # Errors
    /// The project errors of [`Self::resolve_write`], `NotFound` when the caller does not reach
    /// the project, `Invalid(revenue.account_not_bound)`, or `Unavailable` when the router fails.
    pub(crate) async fn source_project_for_create(
        &self,
        cx: &Ctx,
        param: Option<&str>,
        account: &str,
    ) -> Result<Uuid, RevenueError> {
        if cx.principal().is_system() && param.is_none() {
            if let Some(router) = &self.deps.router {
                let bound = router
                    .projects_for("stripe_account", account)
                    .await
                    .map_err(unavailable)?;
                if let [only] = bound.as_slice() {
                    return Ok(only.as_uuid());
                }
            }
            if self.deps.projects.is_none() {
                return Ok(DEFAULT_PROJECT_ID);
            }
            // With isolation on an unbound account makes no source here: the Default project
            // would take it, and the binding guard would then refuse binding the account to the
            // project it belongs to. The explicit connect (`POST /revenue/sources` with
            // `project`) checks the binding and creates it.
            if self.deps.settings.get(&ISOLATION) {
                tracing::warn!(
                    "revenue: a Stripe connection is not made a source, its account is bound to no single project; bind the account in Admin, Projects, then connect it"
                );
                return Err(RevenueError::Invalid(vec![FieldError::new(
                    "/project",
                    "revenue.account_not_bound",
                    "The Stripe account is not bound to exactly one project. Bind it in Admin, Projects first.",
                )]));
            }
            return Ok(DEFAULT_PROJECT_ID);
        }
        let Some(resolved) = self.resolve_write(cx, param).await? else {
            return Ok(DEFAULT_PROJECT_ID);
        };
        let id = resolved.project.id.as_uuid();
        self.authorize_in_project(cx, Action::Write, Some(id))
            .await?;
        self.check_account_bound(cx, account, id).await?;
        Ok(id)
    }

    /// Whether the Stripe account is bound to `project` (`ResourceRouter::projects_for`). With no
    /// router, or while isolation is off (the router answers nothing), no check is made.
    ///
    /// # Errors
    /// `Unavailable` when the router fails; `Invalid(revenue.account_not_bound)` when the account
    /// is not bound to the project.
    pub(crate) async fn check_account_bound(
        &self,
        cx: &Ctx,
        account: &str,
        project: Uuid,
    ) -> Result<(), RevenueError> {
        if !Self::scoped(cx) {
            return Ok(());
        }
        let Some(router) = &self.deps.router else {
            return Ok(());
        };
        let bound = router
            .projects_for("stripe_account", account)
            .await
            .map_err(unavailable)?;
        if bound.iter().any(|p| p.as_uuid() == project) {
            Ok(())
        } else {
            Err(RevenueError::Invalid(vec![FieldError::new(
                "/project",
                "revenue.account_not_bound",
                "The Stripe account is not bound to this project. Bind it in Admin, Projects first.",
            )]))
        }
    }
}

/// The child tables whose rows name a source.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ChildTable {
    PriceOverride,
    MrrOverride,
    Exclusion,
}

impl ChildTable {
    fn sql(self) -> &'static str {
        match self {
            Self::PriceOverride => {
                "SELECT s.project_id FROM revenue.price_override t JOIN revenue.source s ON s.id = t.source_id
                 WHERE t.id = $1"
            }
            Self::MrrOverride => {
                "SELECT s.project_id FROM revenue.mrr_override t JOIN revenue.source s ON s.id = t.source_id
                 WHERE t.id = $1"
            }
            Self::Exclusion => {
                "SELECT s.project_id FROM revenue.exclusion t JOIN revenue.source s ON s.id = t.source_id
                 WHERE t.id = $1"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_null_project_reads_as_the_first_project() {
        let other = Uuid::now_v7();
        assert!(Term::In(vec![DEFAULT_PROJECT_ID]).allows(None));
        assert!(!Term::In(vec![other]).allows(None));
        assert!(Term::NotIn(vec![other]).allows(None));
        assert!(!Term::NotIn(vec![DEFAULT_PROJECT_ID]).allows(None));
        assert!(Term::Legacy.allows(Some(other)));
    }
}
