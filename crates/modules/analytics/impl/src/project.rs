//! Projects in the analytics module (ADR-0112, PJ7 plan decisions 1, 2, 4, 12, 13).
//!
//! `analytics.property.project_id` is the anchor: everything keyed by `property_id` or by
//! `namespace` inherits it. While `projects.isolation` is off (`ProjectSet::Unscoped`) every read
//! emits the legacy SQL and every authorization is the old one; a create stores the first
//! project. With isolation on a request resolves its project (`resolve_project`), a read keeps
//! the rows of the projects the caller reaches (and where the module is on), and a change is
//! decided against the target's own project (`decide_in_project`: not a member or module off is
//! `404`, an archived project is `409 project.archived`).
//!
//! Module ids: properties, annotations, the tracking plan and identities belong to Web Analytics
//! (`web`); the metric catalog belongs to `product` (the metric graph module). `analytics` itself
//! is not switchable (`NON_SWITCHABLE`), so it is never "off" in a project.

use std::collections::HashMap;
use std::sync::Arc;

use sqlx::postgres::PgConnection;
use uuid::Uuid;
use wrapt_analytics_api::{AnalyticsError, ProjectRef};
use wrapt_authz::{Action, ProjectDecision, ProjectFacts, Resource, Visibility, decide_in_project};
use wrapt_core::Ctx;
use wrapt_core::principal::{Principal, ProjectSet};
use wrapt_projects_api::{
    ProjectChoice, ProjectDirectory, ProjectStatus, ProjectsError, ResolvedProject,
    resolve_project, resolve_project_or_all,
};

use crate::service::{Service, unavailable};

/// The workspace's `projects.isolation` setting, read here (the projects service owns and
/// registers it).
const ISOLATION: wrapt_settings::SettingKey<bool> =
    wrapt_settings::SettingKey::new("projects.isolation", || false);

/// Whether `projects.isolation` is on. Jobs and ingest-side SQL have no principal, so they read
/// the setting itself: off (or not registered) keeps every legacy workspace-wide lookup.
pub(crate) fn isolation_on(settings: &wrapt_settings::Settings) -> bool {
    settings.registry().get(ISOLATION.name()).is_some() && settings.get(&ISOLATION)
}

/// The module id of properties, annotations, the tracking plan and identities.
pub(crate) const WEB: &str = "web";
/// The module id of the shared query layer: reads by namespace or property go through it. It is not
/// switchable, so only membership matters (Product and Web gate their own screens).
pub(crate) const ANALYTICS: &str = "analytics";
/// The module id of the metric catalog.
pub(crate) const PRODUCT: &str = "product";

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
    /// The SQL condition on `col`, `$n` being the placeholder of the id list; `None` for the
    /// legacy read.
    pub(crate) fn clause(&self, col: &str, n: usize) -> Option<String> {
        match self {
            Self::Legacy => None,
            Self::In(_) => Some(format!("{col} = ANY(${n})")),
            Self::NotIn(_) => Some(format!("({col} IS NOT NULL AND {col} <> ALL(${n}))")),
        }
    }

    /// The SQL condition on a namespace column `col`: the namespace's owning project passes the
    /// term, or no property owns it yet (decision 12). `$n` is the placeholder of the id list.
    pub(crate) fn namespace_clause(&self, col: &str, n: usize) -> Option<String> {
        let clause = self.clause("project_id", n)?;
        Some(format!(
            "({col} NOT IN (SELECT namespace FROM analytics.property WHERE project_id IS NOT NULL) \
             OR {col} IN (SELECT namespace FROM analytics.property WHERE {clause}))"
        ))
    }

    /// The ids to bind to the placeholder.
    pub(crate) fn ids(&self) -> Vec<Uuid> {
        match self {
            Self::Legacy => Vec::new(),
            Self::In(ids) | Self::NotIn(ids) => ids.clone(),
        }
    }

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

/// What a list request resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Narrow {
    /// Every project the caller reaches.
    All,
    /// One project.
    One(Uuid),
}

/// The projects the caller reaches for `module`, as a read term, whatever `narrow` says.
fn reach(principal: &Principal, module: &str) -> Term {
    if principal.is_system() {
        return Term::Legacy;
    }
    let off: Vec<Uuid> = principal
        .modules_off
        .iter()
        .filter(|o| o.module == module)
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

fn map(error: ProjectsError) -> AnalyticsError {
    match error {
        ProjectsError::NotFound => AnalyticsError::NotFound,
        ProjectsError::Required => AnalyticsError::ProjectRequired,
        ProjectsError::ModuleDisabled => AnalyticsError::ProjectModuleDisabled,
        ProjectsError::Archived => AnalyticsError::ProjectArchived,
        ProjectsError::Invalid(errors) => AnalyticsError::Invalid(errors),
        other => unavailable(other),
    }
}

impl Service {
    /// The service with the project registry's directory: creates resolve their project and
    /// responses name it. Without one every row is stored with no project (the previous
    /// behaviour).
    #[must_use]
    pub fn with_projects(self, directory: Arc<dyn ProjectDirectory>) -> Self {
        Self {
            projects: Some(directory),
            ..self
        }
    }

    /// Whether project rules apply to this caller: isolation is on for them and they are not the
    /// system principal.
    pub(crate) fn scoped(cx: &Ctx) -> bool {
        let p = cx.principal();
        !p.is_system() && p.projects.is_scoped()
    }

    /// The read term for `module` (legacy while isolation is off).
    pub(crate) fn read_term(cx: &Ctx, module: &str) -> Term {
        reach(cx.principal(), module)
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
        module: &str,
        param: Option<&str>,
    ) -> Result<Option<ResolvedProject>, AnalyticsError> {
        let Some(directory) = &self.projects else {
            return Ok(None);
        };
        resolve_project(directory.as_ref(), cx.principal(), param, module, true)
            .await
            .map(Some)
            .map_err(map)
    }

    /// The narrowing of a list: `project=all`, one project, or (isolation off) no narrowing.
    ///
    /// # Errors
    /// As [`Self::resolve_write`], without the archived case.
    pub(crate) async fn resolve_read(
        &self,
        cx: &Ctx,
        module: &str,
        param: Option<&str>,
    ) -> Result<(Term, Narrow), AnalyticsError> {
        let term = Self::read_term(cx, module);
        let Some(directory) = self.projects.as_ref().filter(|_| Self::scoped(cx)) else {
            return Ok((term, Narrow::All));
        };
        let choice =
            resolve_project_or_all(directory.as_ref(), cx.principal(), param, module, false)
                .await
                .map_err(map)?;
        Ok(match choice {
            ProjectChoice::All => (term, Narrow::All),
            ProjectChoice::One(project) => {
                let id = project.project.id.as_uuid();
                (Term::In(vec![id]), Narrow::One(id))
            }
        })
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
        module: &'static str,
        action: Action,
        project: Option<Uuid>,
    ) -> Result<(), AnalyticsError> {
        if !Self::scoped(cx) {
            return Ok(());
        }
        let archived = match (project, &self.projects) {
            (Some(id), Some(directory)) => directory
                .find(&id.to_string())
                .await
                .map_err(map)?
                .is_some_and(|p| p.project.status == ProjectStatus::Archived),
            _ => false,
        };
        let resource = Resource {
            id: Uuid::nil(),
            module,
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
            ProjectDecision::NotFound => Err(AnalyticsError::NotFound),
            ProjectDecision::Forbidden(_) => Err(AnalyticsError::Forbidden),
            ProjectDecision::Conflict => Err(AnalyticsError::ProjectArchived),
        }
    }

    /// The `{id, slug, name}` of these projects, for responses; empty while isolation is off for
    /// the caller or without a directory.
    pub(crate) async fn project_refs(
        &self,
        cx: &Ctx,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, ProjectRef>, AnalyticsError> {
        let Some(directory) = self.projects.as_ref().filter(|_| Self::scoped(cx)) else {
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
}

/// The project that owns `namespace`: the project of its properties (decision 12: a namespace
/// belongs to exactly one project). `None` when no property has the namespace or the properties
/// have no project yet; a namespace without an owner is not scoped.
///
/// # Errors
/// A store failure.
pub(crate) async fn namespace_project(
    conn: &mut PgConnection,
    namespace: &str,
) -> Result<Option<Uuid>, AnalyticsError> {
    sqlx::query_scalar(
        "SELECT project_id FROM analytics.property WHERE namespace = $1 AND project_id IS NOT NULL
         ORDER BY id LIMIT 1",
    )
    .bind(namespace)
    .fetch_optional(conn)
    .await
    .map_err(unavailable)
}

/// The owning project of each of `namespaces` in one query: the lowest property id with a
/// project wins, as in [`namespace_project`]. A namespace nobody owns is absent from the map.
///
/// # Errors
/// A store failure.
pub(crate) async fn namespace_projects(
    conn: &mut PgConnection,
    namespaces: &[String],
) -> Result<std::collections::HashMap<String, Uuid>, AnalyticsError> {
    if namespaces.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let rows: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT DISTINCT ON (namespace) namespace, project_id FROM analytics.property
          WHERE namespace = ANY($1) AND project_id IS NOT NULL
          ORDER BY namespace, id",
    )
    .bind(namespaces)
    .fetch_all(conn)
    .await
    .map_err(unavailable)?;
    Ok(rows.into_iter().collect())
}

impl Service {
    /// Authorizes `action` on everything keyed by `namespace`: the namespace's owning project
    /// decides (decisions 12 and 13). A namespace nobody owns is open, as before.
    ///
    /// # Errors
    /// As [`Self::authorize_in_project`].
    pub(crate) async fn authorize_namespace(
        &self,
        cx: &Ctx,
        conn: &mut PgConnection,
        module: &'static str,
        action: Action,
        namespace: &str,
    ) -> Result<(), AnalyticsError> {
        if !Self::scoped(cx) {
            return Ok(());
        }
        let project = namespace_project(conn, namespace).await?;
        if project.is_none() {
            return Ok(());
        }
        self.authorize_in_project(cx, module, action, project).await
    }
}

/// Serializes the namespace's owner check with other creates in it and refuses a namespace that
/// belongs to another project (decision 12). A property with no project counts as the first
/// project's: a null reads as the first project until the contract step.
///
/// # Errors
/// `NamespaceOtherProject`, or a store failure.
pub(crate) async fn lock_namespace(
    conn: &mut PgConnection,
    namespace: &str,
    project: Uuid,
) -> Result<(), AnalyticsError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('analytics.namespace:' || $1, 0))")
        .bind(namespace)
        .execute(&mut *conn)
        .await
        .map_err(unavailable)?;
    let other: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM analytics.property WHERE namespace = $1
                         AND coalesce(project_id, $3) <> $2)",
    )
    .bind(namespace)
    .bind(project)
    .bind(wrapt_projects_api::DEFAULT_PROJECT_ID)
    .fetch_one(&mut *conn)
    .await
    .map_err(unavailable)?;
    if other {
        return Err(AnalyticsError::NamespaceOtherProject);
    }
    Ok(())
}
