//! The project a CRM request works in (ADR-0112 "Creating and listing", PJ6 B2).
//!
//! Three paths, as the plan's review answer B2 fixes them:
//!
//! * a route addressed by a `PREFIX-n` key or a UUID derives the project from the row it reads
//!   (nothing here; `repo::visible` carries the project term);
//! * a project-local identifier (pipeline slug, custom field key) and a create use [`Service::project`],
//!   which is `resolve_project` with the CRM's module id;
//! * a collection uses [`Service::collection`], which is `resolve_project_or_all` turned into the
//!   [`Scope`] its SQL filters by.
//!
//! While isolation is off (`ProjectSet::Unscoped`) and no `project` is named, nothing is looked
//! up: the Default project is the answer and the collection filter is empty, so the statements
//! are the ones the CRM issued before projects.

use uuid::Uuid;
use wrapt_core::{Ctx, ErrorCode, principal::ProjectSet};
use wrapt_crm_api::{CrmError, MODULE};
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, ProjectChoice, ProjectStatus, ProjectsError, resolve_project,
    resolve_project_or_all,
};

use super::{Service, unavailable};
use crate::repo::Which;

/// The projects a collection query filters by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Scope {
    /// No project filter: isolation is off and no project was named, or an administrator asked
    /// for `project=all`.
    Any,
    /// One project.
    One(Uuid),
    /// These projects (`project=all` of a member: every project the caller reaches with the CRM on).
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

/// Maps a registry failure to the CRM's.
pub(crate) fn from_projects(e: ProjectsError) -> CrmError {
    match e {
        ProjectsError::NotFound => CrmError::NotFound,
        ProjectsError::Required => CrmError::Project(ErrorCode::ProjectRequired),
        ProjectsError::ModuleDisabled => CrmError::Project(ErrorCode::ProjectModuleDisabled),
        ProjectsError::Archived => CrmError::Project(ErrorCode::ProjectArchived),
        ProjectsError::Invalid(errors) => CrmError::Invalid(errors),
        other => unavailable(other),
    }
}

/// Reads a project's currency from the registry (ADR-0112 "Currency", PJ6 B1): the one place the
/// CRM gets its currency from. The Default project's row is read even while isolation is off, and
/// a project the registry does not know is an error, never the pipeline's old column.
#[derive(Clone)]
pub(crate) struct Currencies(
    Option<std::sync::Arc<dyn wrapt_projects_api::ProjectDirectory>>,
    bool,
);

impl Currencies {
    /// The ISO code of `project` (`None` is the Default project), upper case.
    pub(crate) async fn of(&self, project: Option<Uuid>) -> Result<String, CrmError> {
        let id = project.unwrap_or(DEFAULT_PROJECT_ID);
        // A request that asked the registry before its transaction began is answered from that
        // (for showing a value; a writer of money is `exact`).
        if self.1
            && let Some(currency) = ARCHIVED_HINT
                .try_with(|h| (h.project == id).then(|| h.currency.clone()))
                .ok()
                .flatten()
        {
            return Ok(currency);
        }
        let directory = self.0.as_deref().ok_or_else(|| unavailable("projects"))?;
        match directory
            .find(&id.to_string())
            .await
            .map_err(from_projects)?
        {
            Some(found) => Ok(found.project.currency),
            None => Err(unavailable("the project has no registry entry")),
        }
    }
}

impl Service {
    /// The registry's currencies, for the free functions that load pricing rules and views.
    pub(crate) fn currencies(&self) -> Currencies {
        Currencies(self.deps.projects.clone(), true)
    }

    /// As [`currencies`](Self::currencies), but always asks the registry: a writer of money reads
    /// the currency after it took the currency lock ([`lock_money`](Self::lock_money)), so a
    /// currency change cannot slip between a question asked earlier and the amount it writes.
    pub(crate) fn money_currencies(&self) -> Currencies {
        Currencies(self.deps.projects.clone(), false)
    }

    /// Takes the shared side of the project's currency lock for the pipeline's project, before
    /// the writer reads the currency or writes an amount (PJ6 M6): a currency change either
    /// waits for this transaction (and counts what it wrote) or finished before it started (and
    /// the writer reads the new currency).
    pub(crate) async fn lock_money(
        tx: &mut wrapt_db::Tx,
        pipeline_id: Uuid,
    ) -> Result<(), super::Failure> {
        let project: Option<Option<Uuid>> =
            sqlx::query_scalar("SELECT project_id FROM crm.pipeline WHERE id = $1")
                .bind(pipeline_id)
                .fetch_optional(&mut **tx)
                .await?;
        let name =
            wrapt_projects_api::currency_lock_name(project.flatten().unwrap_or(DEFAULT_PROJECT_ID));
        sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1, 0))")
            .bind(name)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    /// The same service working in the project `selector` names (a slug or id); `None` leaves the
    /// choice to the caller's principal.
    pub(crate) fn in_project(&self, selector: Option<String>) -> Self {
        let mut s = self.clone();
        s.selector = selector;
        s
    }

    /// [`in_project`](Self::in_project) for a project id (the in-process API's `project`).
    pub(crate) fn in_project_id(&self, id: Option<Uuid>) -> Self {
        self.in_project(id.map(|id| id.to_string()))
    }

    /// Nothing to resolve: no `project` named, and a principal that reaches every project without
    /// choosing one (isolation is off, or the system: feeds, consumers and jobs).
    fn defaulted(&self, p: &wrapt_core::principal::Principal) -> bool {
        self.named().is_none() && (!p.projects.is_scoped() || p.is_system())
    }

    /// The project a caller named explicitly, `None` for the default choice.
    pub(crate) fn named_project(&self) -> Option<&str> {
        self.named()
    }

    /// The project a feed's or consumer's lookup by a project-local name (a domain) works in: the
    /// one handed in as an id, else the Default project (ADR-0112: `None` is Default while
    /// isolation is off; other modules pass the subject's project as they adopt it).
    pub(crate) fn lookup_project(&self) -> Uuid {
        self.named()
            .and_then(|s| s.parse().ok())
            .unwrap_or(DEFAULT_PROJECT_ID)
    }

    fn named(&self) -> Option<&str> {
        self.selector
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// The one project a create, a write or a read of a project-local name works in.
    pub(crate) async fn project(&self, cx: &Ctx, write: bool) -> Result<Uuid, CrmError> {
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
    pub(crate) async fn collection(&self, cx: &Ctx) -> Result<Scope, CrmError> {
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
    /// isolation is off. A request that asked the registry before its transaction began
    /// ([`Service::archived_hint`] and [`hinted`]) is answered from that, so the registry is not
    /// asked for a second connection while the transaction holds the first.
    pub(crate) async fn writable(&self, cx: &Ctx, project: Option<Uuid>) -> Result<(), CrmError> {
        let (Some(project), true) = (project, cx.principal().projects.is_scoped()) else {
            return Ok(());
        };
        if let Some(archived) = ARCHIVED_HINT
            .try_with(|h| (h.project == project).then_some(h.archived))
            .ok()
            .flatten()
        {
            return if archived {
                Err(CrmError::Project(ErrorCode::ProjectArchived))
            } else {
                Ok(())
            };
        }
        let Some(directory) = self.deps.projects.as_deref() else {
            return Ok(());
        };
        let found = directory
            .find(&project.to_string())
            .await
            .map_err(from_projects)?;
        match found {
            Some(r) if r.project.status == ProjectStatus::Archived => {
                Err(CrmError::Project(ErrorCode::ProjectArchived))
            }
            _ => Ok(()),
        }
    }

    /// Asks the registry about `project` (archived? currency?), for a request about to open its
    /// transaction. `None` when nothing needs asking (isolation off, no registry) or the
    /// registry cannot answer; the transaction then asks as it always did. The answer is about
    /// the project the row was in when it was asked: [`writable`](Self::writable) uses it only
    /// for that project. A project archived in the moments between the question and the write
    /// is the same race a request that arrived a moment earlier would have had.
    pub(crate) async fn project_hint(&self, project: Option<Uuid>) -> Option<Hint> {
        let project = crate::repo::project_of(project);
        let directory = self.deps.projects.as_deref()?;
        let found = directory.find(&project.to_string()).await.ok()??;
        Some(Hint {
            project,
            archived: found.project.status == ProjectStatus::Archived,
            currency: found.project.currency,
        })
    }

    /// The hint for the project of the deal `which`: the row is read in a short transaction of
    /// its own, closed before the registry is asked.
    pub(crate) async fn deal_hint(&self, cx: &Ctx, which: Which) -> Option<Hint> {
        let mut tx = self.begin(cx).await.ok()?;
        // A merged deal's key still names its project (a merge never crosses projects), so the
        // read that follows the redirect is answered too.
        let row = crate::repo::read_deal_any(&mut tx, cx.principal(), which, false, false).await;
        let _ = tx.rollback().await;
        self.project_hint(row.ok()?.project_id).await
    }
}

/// What the registry said about one project before a request opened its transaction.
#[derive(Debug, Clone)]
pub(crate) struct Hint {
    pub(crate) project: Uuid,
    pub(crate) archived: bool,
    /// The project's currency, upper case.
    pub(crate) currency: String,
}

tokio::task_local! {
    static ARCHIVED_HINT: Hint;
}

/// Runs `work` with the archived-project answer asked before its transaction.
pub(crate) async fn hinted<F: std::future::Future>(hint: Option<Hint>, work: F) -> F::Output {
    match hint {
        Some(hint) => ARCHIVED_HINT.scope(hint, work).await,
        None => work.await,
    }
}
