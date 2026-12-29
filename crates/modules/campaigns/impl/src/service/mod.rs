//! The Campaigns service: the module gate, campaign CRUD, the team, the lifecycle actions and
//! the reads that build the DTOs. None of its methods panics.

mod act;
mod aliases;
pub(crate) mod attendees;
mod batch;
mod calendar;
mod currency;
mod experiment;
mod gate;
mod goals;
mod headline;
mod leads;
mod links;
pub(crate) mod list;
pub(crate) mod measurement;
pub(crate) mod partner_access;
mod partner_feedback;
mod partner_mail;
pub(crate) mod partners;
pub(crate) mod plan;
mod portfolio;
pub(crate) mod project;
mod readouts;
pub(crate) mod reads;
pub(crate) mod request;
pub(crate) mod spend;
mod tasks;
mod templates;
mod view;
mod write;

use std::sync::Arc;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::{Map, Value};
use uuid::Uuid;
use wrapt_authz::{Action, AuthzError, Resource, Visibility, require};
use wrapt_campaigns_api::{
    Campaign, CampaignChangeCurrency, CampaignCurrency, CampaignPatch, CampaignTaskCreated,
    CampaignTemplateEditable, CampaignTemplateInput, CampaignTemplatePatch, CampaignsError,
    CampaignsService, CreateCampaign, Goal, LifecycleCommand, MODULE, NewCampaignTask,
    NewLinkResult, NewSpend, NewTrackedLink, Readout, ReadoutWindow, SetGoal, SpendEntry,
    SpendPatch, SpendSummary, TakeReadout, TaskIndexRow, TrackedLink, UtmRequest, UtmResult,
    WaiveReadout, WindowKey, WriteOutcome,
};
use wrapt_core::{
    Ctx, FieldError, Version, actor::ActorKind, id::UserId, principal::PrincipalKind,
};
use wrapt_db::{Db, DbError, RetryPolicy, Transient, Tx, retry_tx};
use wrapt_events::{AclSnapshot, EventDraft, Subject};

pub(crate) use goals::clean_reason;
pub(crate) use readouts::windows_of;
pub(crate) use write::{check_version, goal_defaults};

use self::gate::AuditOutcome;
use crate::lifecycle::Role;
use crate::repo::{CampaignRow, Guard};
use crate::{CampaignsDeps, ENABLED, SCHEMA};

/// Dependency errors never log their supplied text, which can contain row content.
pub(crate) fn unavailable<T>(_error: T) -> CampaignsError {
    tracing::error!("campaigns dependency failed");
    CampaignsError::Unavailable
}

/// `Err(CrmUnavailable)` while the CRM plugin is not enabled: the write needs a CRM entity.
pub(crate) fn crm_gate(keys: &dyn crate::ports::KeyDirectory) -> Result<(), CampaignsError> {
    if keys.crm_enabled() {
        Ok(())
    } else {
        Err(CampaignsError::CrmUnavailable)
    }
}

/// As [`crm_gate`] for a path that only reads people by exact email: it also passes while the CRM
/// is not enabled when the people lookup answers without it (the Directory serves).
pub(crate) async fn people_lookup_gate(
    keys: &dyn crate::ports::KeyDirectory,
    lookup: &dyn crate::ports::PersonByEmail,
    cx: &Ctx,
) -> Result<(), CampaignsError> {
    if keys.crm_enabled() || lookup.serves(cx).await {
        Ok(())
    } else {
        Err(CampaignsError::CrmUnavailable)
    }
}

/// A `422` for one field.
pub(crate) fn invalid(pointer: &str, message: &str) -> CampaignsError {
    CampaignsError::Invalid(vec![FieldError::new(pointer, "invalid_value", message)])
}

fn denied(e: AuthzError) -> CampaignsError {
    match e {
        AuthzError::NotFound => CampaignsError::NotFound,
        AuthzError::Forbidden(_) | AuthzError::StepUpRequired => CampaignsError::Forbidden,
        AuthzError::InvalidIdentifier => unavailable(e),
    }
}

/// Preserves database failures until `retry_tx` has classified them.
#[derive(Debug)]
pub(crate) enum Failure {
    Error(CampaignsError),
    Db(DbError),
    Restart,
}

impl From<CampaignsError> for Failure {
    fn from(e: CampaignsError) -> Self {
        Self::Error(e)
    }
}
impl From<DbError> for Failure {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}
impl From<sqlx::Error> for Failure {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e.into())
    }
}
impl From<wrapt_events::EventsError> for Failure {
    fn from(e: wrapt_events::EventsError) -> Self {
        match e {
            wrapt_events::EventsError::Db(e) => Self::Db(e),
            other => Self::Error(unavailable(other)),
        }
    }
}
impl From<wrapt_graph::GraphError> for Failure {
    fn from(e: wrapt_graph::GraphError) -> Self {
        match e {
            wrapt_graph::GraphError::Db(e) => Self::Db(e),
            wrapt_graph::GraphError::Events(e) => e.into(),
            other => Self::Error(unavailable(other)),
        }
    }
}

impl Transient for Failure {
    fn transient_sqlstate(&self) -> Option<&str> {
        match self {
            Self::Db(e) => e.transient_sqlstate(),
            Self::Restart => Some("40001"),
            Self::Error(_) => None,
        }
    }
}

impl From<Failure> for CampaignsError {
    fn from(e: Failure) -> Self {
        match e {
            Failure::Error(e) => e,
            Failure::Db(DbError::Conflict { .. }) | Failure::Restart => Self::Conflict,
            Failure::Db(e) => unavailable(e),
        }
    }
}

/// Runs `work` in a retried transaction. A derived slug that collides with a concurrent insert
/// is retried once (the next candidate is then free); any other conflict is returned.
pub(crate) async fn in_tx<T, F>(db: &Db, cx: &Ctx, work: F) -> Result<T, Failure>
where
    T: Send + 'static,
    F: for<'t> FnMut(&'t mut Tx) -> futures_core::future::BoxFuture<'t, Result<T, Failure>>
        + Send
        + 'static,
{
    let collided = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let work = Arc::new(std::sync::Mutex::new(work));
    retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), move |tx| {
        let work = work.clone();
        let collided = collided.clone();
        Box::pin(async move {
            // The purge fence, in this transaction (`FOR SHARE`: a purge waits for it).
            crate::fence::ensure_open(tx).await?;
            let outcome = {
                let mut work = work
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                (*work)(tx)
            };
            match outcome.await {
                Err(Failure::Db(DbError::Conflict {
                    constraint: Some(ref name),
                    ..
                })) if matches!(name.as_str(), "campaign_slug" | "campaign_project_slug_key")
                    && !collided.swap(true, std::sync::atomic::Ordering::Relaxed) =>
                {
                    Err(Failure::Restart)
                }
                other => other,
            }
        })
    })
    .await
}

/// A closed campaign refuses every ordinary mutation (amendment A4).
pub(crate) fn require_open(row: &CampaignRow) -> Result<(), CampaignsError> {
    let status = wrapt_campaigns_api::CampaignStatus::parse(&row.status)
        .ok_or_else(|| unavailable("status"))?;
    if crate::lifecycle::closed_refuses(status, None) {
        return Err(CampaignsError::Closed);
    }
    Ok(())
}

pub(crate) fn is_agent(cx: &Ctx) -> bool {
    crate::agent::Caller::of(cx).is_agent()
        || cx.principal().plugin_id.is_some()
        || cx.principal().kind == PrincipalKind::Agent
        || cx.actor().kind() == ActorKind::Agent
}

/// Whether the caller is an administrator (never an agent).
pub(crate) fn is_admin(cx: &Ctx) -> bool {
    !is_agent(cx) && wrapt_authz::require_admin(cx.principal()).is_ok()
}

/// Authorizes `action` on a row: not readable is `NotFound`, readable but refused is `Forbidden`.
pub(crate) fn require_row(cx: &Ctx, action: Action, g: &Guard<'_>) -> Result<(), CampaignsError> {
    let visibility = Visibility::parse(g.visibility).ok_or_else(|| unavailable("visibility"))?;
    let data_class = g
        .data_class
        .map(str::parse::<wrapt_core::principal::DataClass>)
        .transpose()
        .map_err(unavailable)?;
    // The project rules (membership, module off, a row with no project) come first; the rest is
    // the module's own decision. Archived projects are refused where the write starts
    // (`Service::project_writable`), which needs the registry. An unscoped principal is `decide`.
    let facts = wrapt_authz::ProjectFacts {
        project: g.project,
        ..wrapt_authz::ProjectFacts::in_project(Uuid::nil())
    };
    match wrapt_authz::decide_in_project(
        cx.principal(),
        action,
        &Resource {
            id: g.id,
            module: MODULE,
            visibility,
            acl_principals: g.acl_principals,
            data_class,
        },
        &facts,
    ) {
        wrapt_authz::ProjectDecision::Allow => Ok(()),
        wrapt_authz::ProjectDecision::NotFound => Err(CampaignsError::NotFound),
        wrapt_authz::ProjectDecision::Forbidden(_) => Err(CampaignsError::Forbidden),
        wrapt_authz::ProjectDecision::Conflict => Err(CampaignsError::Project(
            wrapt_core::ErrorCode::ProjectArchived,
        )),
    }
}

pub(crate) fn acl_snapshot(g: &Guard<'_>) -> Result<AclSnapshot, CampaignsError> {
    Ok(AclSnapshot {
        project_id: g.project,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        besides_contacts: None,
        data_classes: Vec::new(),
        visibility: match Visibility::parse(g.visibility)
            .ok_or_else(|| unavailable("visibility"))?
        {
            Visibility::Org => wrapt_events::Visibility::Org,
            Visibility::Restricted => wrapt_events::Visibility::Restricted,
        },
        principals: g.acl_principals.to_vec(),
        data_class: g.data_class.map(str::to_owned),
    })
}

/// The next version of a changed row.
pub(crate) fn next_version(v: Version) -> Result<Version, CampaignsError> {
    v.next().ok_or_else(|| unavailable("version exhausted"))
}

/// The caller's part on a locked row.
pub(crate) fn role_of(cx: &Ctx, row: &CampaignRow, team: &[Uuid]) -> Role {
    let me = cx.principal().user_id.as_uuid();
    if is_admin(cx) {
        Role::Admin
    } else if row.owner_id == me {
        Role::Owner
    } else if team.contains(&me) {
        Role::Team
    } else {
        Role::Viewer
    }
}

#[derive(Clone)]
pub(crate) struct Service {
    pub(crate) deps: CampaignsDeps,
    /// The `project` the request named, a slug or id (ADR-0112); see [`project`].
    selector: Option<String>,
}

impl Service {
    pub(crate) fn new(deps: CampaignsDeps) -> Self {
        Self {
            deps,
            selector: None,
        }
    }

    /// The kill switch, checked first by every method.
    pub(crate) fn enabled(&self, cx: &Ctx) -> Result<(), CampaignsError> {
        if self.deps.settings.is_on(&ENABLED, cx.principal()) {
            Ok(())
        } else {
            Err(CampaignsError::Disabled)
        }
    }

    /// Module-level access for operations without a row (create): a guest is refused, a PAT
    /// needs the scope for the action.
    pub(crate) fn module_access(&self, cx: &Ctx, action: Action) -> Result<(), CampaignsError> {
        self.enabled(cx)?;
        require(
            cx.principal(),
            action,
            &Resource {
                id: Uuid::nil(),
                module: MODULE,
                visibility: Visibility::Org,
                acl_principals: &[],
                data_class: None,
            },
        )
        .map_err(|e| {
            if e == AuthzError::NotFound {
                CampaignsError::Forbidden
            } else {
                denied(e)
            }
        })
    }

    /// Reads and locks a campaign for a change by its owner, team or an administrator: not
    /// readable is `NotFound`, readable but not editable is `Forbidden`, closed is `Closed`.
    pub(crate) async fn writable(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
    ) -> Result<(CampaignRow, Vec<Uuid>), Failure> {
        let (row, team) = self.writable_in_any_state(tx, cx, key).await?;
        require_open(&row)?;
        Ok((row, team))
    }

    /// As [`Self::writable`] but a closed campaign passes: the caller decides whether a closed
    /// campaign may take this edit (the admin's currency alignment).
    pub(crate) async fn writable_in_any_state(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
    ) -> Result<(CampaignRow, Vec<Uuid>), Failure> {
        let which = crate::repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let row = crate::repo::read_campaign(tx, cx.principal(), which, true).await?;
        require_row(cx, Action::Write, &row.guard())?;
        self.project_writable(cx, row.guard().project).await?;
        let team = crate::repo::team(tx, row.id).await?;
        if !role_of(cx, &row, &team).edits() {
            return Err(CampaignsError::Forbidden.into());
        }
        Ok((row, team))
    }

    /// The company currency of `project` (`None` is the Default project): the registry's
    /// currency of the project (ADR-0112, PJ6 B1), read even while isolation is off. A project
    /// the registry does not know is an error, never the old `campaigns.currency` setting.
    pub(crate) async fn company_currency(
        &self,
        project: Option<Uuid>,
    ) -> Result<String, CampaignsError> {
        let directory = self
            .deps
            .projects
            .as_deref()
            .ok_or_else(|| unavailable("projects"))?;
        let id = project.unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID);
        match directory
            .find(&id.to_string())
            .await
            .map_err(project::from_projects)?
        {
            Some(found) => Ok(found.project.currency),
            None => Err(unavailable("the project has no registry entry")),
        }
    }

    /// Refuses `currency` unless it is the company currency of `project`; `pointer` is the
    /// field's pointer.
    pub(crate) async fn require_company_currency(
        &self,
        project: Option<Uuid>,
        currency: &str,
        pointer: &str,
    ) -> Result<(), CampaignsError> {
        if currency == self.company_currency(project).await? {
            return Ok(());
        }
        Err(CampaignsError::CurrencyMismatch {
            pointer: pointer.to_owned(),
        })
    }

    /// Enqueues a per-campaign job in the writing transaction (amendments A3 and A6). At most one
    /// is pending or running; the jobs re-read the campaign, so a change made while one runs is
    /// picked up by its own re-check.
    pub(crate) async fn enqueue_job(
        &self,
        tx: &mut Tx,
        kind: &'static str,
        row: &CampaignRow,
    ) -> Result<(), Failure> {
        let jobs = self
            .deps
            .jobs
            .get()
            .ok_or_else(|| unavailable("the jobs registry is not bound"))?;
        let args = crate::jobs::CampaignJobArgs { key: row.key() };
        jobs.enqueue(
            tx,
            wrapt_jobs::JobDraft::new(kind, &args).unique_key(&format!("{kind}:{}", row.id)),
        )
        .await
        .map_err(unavailable)?;
        Ok(())
    }

    /// Enqueues the job that copies the campaign's access onto its tasks. The key names the
    /// access generation (and the task, when one task asked), so a change made while an earlier
    /// job runs always gets a job of its own: nothing is deduplicated against work that has
    /// already looked at the access.
    pub(crate) async fn enqueue_acl_job(
        &self,
        tx: &mut Tx,
        row: &CampaignRow,
        generation: i64,
        task: Option<&str>,
    ) -> Result<(), Failure> {
        let jobs = self
            .deps
            .jobs
            .get()
            .ok_or_else(|| unavailable("the jobs registry is not bound"))?;
        let args = crate::jobs::CampaignJobArgs { key: row.key() };
        let kind = crate::jobs::PROPAGATE_ACL;
        let unique = match task {
            Some(task) => format!("{kind}:{}:{generation}:{task}", row.id),
            None => format!("{kind}:{}:{generation}", row.id),
        };
        jobs.enqueue(
            tx,
            wrapt_jobs::JobDraft::new(kind, &args).unique_key(&unique),
        )
        .await
        .map_err(unavailable)?;
        Ok(())
    }

    /// A transaction for a write: it checks the purge fence in itself and fails with `Disabled`
    /// while it is set (see [`crate::fence`]).
    pub(crate) async fn begin(&self, cx: &Ctx) -> Result<Tx, Failure> {
        crate::fence::begin(&self.deps.db, cx).await
    }

    /// A transaction for a read: the purge fence does not stop reads.
    pub(crate) async fn begin_read(&self, cx: &Ctx) -> Result<Tx, Failure> {
        // fence-ok: a read.
        Ok(Tx::begin(&self.deps.db, SCHEMA, cx).await?)
    }

    /// Opens a fence hold for a write into another module that is made outside a Campaigns
    /// transaction: the purge waits for the call to end, and a call that starts after the fence
    /// was set never starts (`Disabled`).
    pub(crate) async fn hold(&self, cx: &Ctx) -> Result<crate::fence::Hold, Failure> {
        crate::fence::hold(&self.deps.db, cx).await
    }

    /// An owner or team member must be an active, non-system user.
    pub(crate) async fn check_user(&self, id: UserId, pointer: &str) -> Result<(), CampaignsError> {
        let user = self
            .deps
            .identity
            .user(id)
            .await
            .map_err(unavailable)?
            .filter(|u| u.status == wrapt_identity::UserStatus::Active && !u.is_system);
        if user.is_none() {
            return Err(invalid(
                pointer,
                "The person must be an active, non-system user.",
            ));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn emit<P: Serialize>(
        &self,
        tx: &mut Tx,
        kind: &str,
        row: &CampaignRow,
        payload: &P,
        facets: Map<String, Value>,
    ) -> Result<(), Failure> {
        let subject = Subject {
            reference: row.key().parse().map_err(unavailable)?,
            id: row.id,
            version: Some(row.version),
        };
        let draft = EventDraft::new(kind, subject, payload, acl_snapshot(&row.guard())?)
            .map_err(unavailable)?
            .facets(facets);
        self.deps.events.emit(tx, draft).await?;
        Ok(())
    }
}

#[async_trait]
impl CampaignsService for Service {
    async fn create(&self, cx: &Ctx, input: CreateCampaign) -> Result<Campaign, CampaignsError> {
        let r = self
            .create_in(cx, input)
            .await
            .map_err(CampaignsError::from);
        let key = r.as_ref().ok().map(|c| c.key.clone());
        self.audit_agent(cx, "create", key.as_deref(), AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn campaign(&self, cx: &Ctx, key: &str) -> Result<Campaign, CampaignsError> {
        Ok(self.get_in(cx, key).await?)
    }

    async fn list(
        &self,
        cx: &Ctx,
        request: wrapt_campaigns_api::ListCampaigns,
    ) -> Result<wrapt_core::page::Page<Campaign>, CampaignsError> {
        self.list_page_in(cx, request).await
    }

    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: CampaignPatch,
        expected: Option<Version>,
    ) -> Result<WriteOutcome<Campaign>, CampaignsError> {
        let r = self
            .update_in(cx, key, patch, expected)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "update", Some(key), AuditOutcome::of(&r))
            .await;
        r
    }

    async fn delete(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<(), CampaignsError> {
        let r = self
            .delete_in(cx, key, expected)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "delete", Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn act(
        &self,
        cx: &Ctx,
        key: &str,
        command: LifecycleCommand,
        expected: Option<Version>,
    ) -> Result<WriteOutcome<Campaign>, CampaignsError> {
        let name = format!("act:{}", command.action());
        let r = self
            .act_in(cx, key, command, expected)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, &name, Some(key), AuditOutcome::of(&r))
            .await;
        r
    }

    async fn set_goal(
        &self,
        cx: &Ctx,
        key: &str,
        goal: SetGoal,
        expected: Option<Version>,
    ) -> Result<WriteOutcome<Goal>, CampaignsError> {
        let r = self
            .set_goal_in(cx, key, goal, expected)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "set_goal", Some(key), AuditOutcome::of(&r))
            .await;
        r
    }

    async fn import_attendees(
        &self,
        cx: &Ctx,
        key: &str,
        input: wrapt_campaigns_api::CampaignImportAttendees,
    ) -> Result<wrapt_campaigns_api::CampaignAttendeeImport, CampaignsError> {
        let r = self
            .import_attendees_in(cx, key, input)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "import_attendees", Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn experiment(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<wrapt_campaigns_api::CampaignExperiment, CampaignsError> {
        Ok(self.experiment_in(cx, key).await?)
    }

    async fn set_experiment(
        &self,
        cx: &Ctx,
        key: &str,
        input: wrapt_campaigns_api::CampaignSetExperiment,
        expected: Option<Version>,
    ) -> Result<(wrapt_campaigns_api::CampaignExperiment, Version), CampaignsError> {
        let r = self
            .set_experiment_in(cx, key, input, expected)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "set_experiment", Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn goals(&self, cx: &Ctx, key: &str) -> Result<Vec<Goal>, CampaignsError> {
        Ok(self.goals_in(cx, key).await?)
    }

    async fn links(&self, cx: &Ctx, key: &str) -> Result<Vec<TrackedLink>, CampaignsError> {
        Ok(self.links_in(cx, key).await?)
    }

    async fn add_link(
        &self,
        cx: &Ctx,
        key: &str,
        link: NewTrackedLink,
    ) -> Result<NewLinkResult, CampaignsError> {
        let r = self
            .add_link_in(cx, key, link)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "add_link", Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn archive_link(
        &self,
        cx: &Ctx,
        key: &str,
        code: &str,
    ) -> Result<TrackedLink, CampaignsError> {
        let r = self
            .archive_link_in(cx, key, code)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "archive_link", Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn utm(&self, cx: &Ctx, request: UtmRequest) -> Result<UtmResult, CampaignsError> {
        self.utm_in(cx, &request)
    }

    async fn currency(
        &self,
        cx: &Ctx,
        preview: Option<String>,
    ) -> Result<CampaignCurrency, CampaignsError> {
        Ok(self.currency_in(cx, preview).await?)
    }

    async fn change_currency(
        &self,
        cx: &Ctx,
        input: CampaignChangeCurrency,
    ) -> Result<CampaignCurrency, CampaignsError> {
        Ok(self.change_currency_in(cx, input).await?)
    }

    async fn calendar(
        &self,
        cx: &Ctx,
        query: wrapt_campaigns_api::CampaignRangeQuery,
    ) -> Result<wrapt_campaigns_api::CampaignCalendar, CampaignsError> {
        Ok(self.calendar_in(cx, query).await?)
    }

    async fn portfolio(
        &self,
        cx: &Ctx,
        query: wrapt_campaigns_api::CampaignRangeQuery,
    ) -> Result<wrapt_campaigns_api::CampaignPortfolio, CampaignsError> {
        Ok(self.portfolio_in(cx, query).await?)
    }

    async fn spend(&self, cx: &Ctx, key: &str) -> Result<SpendSummary, CampaignsError> {
        Ok(self.spend_in(cx, key).await?)
    }

    async fn add_spend(
        &self,
        cx: &Ctx,
        key: &str,
        entry: NewSpend,
    ) -> Result<SpendEntry, CampaignsError> {
        let r = self
            .add_spend_in(cx, key, entry)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "add_spend", Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn edit_spend(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        patch: SpendPatch,
        expected: Option<Version>,
    ) -> Result<SpendEntry, CampaignsError> {
        let r = self
            .edit_spend_in(cx, key, id, patch, expected)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "edit_spend", Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn delete_spend(&self, cx: &Ctx, key: &str, id: Uuid) -> Result<(), CampaignsError> {
        let r = self
            .delete_spend_in(cx, key, id)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "delete_spend", Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn readouts(&self, cx: &Ctx, key: &str) -> Result<Vec<ReadoutWindow>, CampaignsError> {
        Ok(self.readouts_in(cx, key).await?)
    }

    async fn take_readout(
        &self,
        cx: &Ctx,
        key: &str,
        window: WindowKey,
        input: TakeReadout,
    ) -> Result<Readout, CampaignsError> {
        let r = self
            .take_readout_in(cx, key, window, input)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "take_readout", Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn waive_readout(
        &self,
        cx: &Ctx,
        key: &str,
        window: WindowKey,
        input: WaiveReadout,
    ) -> Result<Readout, CampaignsError> {
        let r = self
            .waive_readout_in(cx, key, window, input)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "waive_readout", Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn templates(&self, cx: &Ctx) -> Result<Vec<CampaignTemplateEditable>, CampaignsError> {
        Ok(self.templates_in(cx).await?)
    }

    async fn create_template(
        &self,
        cx: &Ctx,
        input: CampaignTemplateInput,
    ) -> Result<CampaignTemplateEditable, CampaignsError> {
        Ok(self.create_template_in(cx, input).await?)
    }

    async fn update_template(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: CampaignTemplatePatch,
        expected: Option<Version>,
    ) -> Result<CampaignTemplateEditable, CampaignsError> {
        Ok(self.update_template_in(cx, id, patch, expected).await?)
    }

    async fn delete_template(
        &self,
        cx: &Ctx,
        id: Uuid,
        expected: Option<Version>,
    ) -> Result<(), CampaignsError> {
        Ok(self.delete_template_in(cx, id, expected).await?)
    }

    async fn tasks(&self, cx: &Ctx, key: &str) -> Result<Vec<TaskIndexRow>, CampaignsError> {
        Ok(self.tasks_in(cx, key).await?)
    }

    async fn add_task(
        &self,
        cx: &Ctx,
        key: &str,
        task: NewCampaignTask,
    ) -> Result<CampaignTaskCreated, CampaignsError> {
        let r = self
            .add_task_in(cx, key, task)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "add_task", Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn measurement(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<wrapt_campaigns_api::Measurement, CampaignsError> {
        Ok(self.measurement_in(cx, key).await?)
    }

    async fn pacing(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Option<wrapt_campaigns_api::Pacing>, CampaignsError> {
        Ok(self.pacing_in(cx, key).await?)
    }

    async fn funnel(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<wrapt_campaigns_api::Funnel, CampaignsError> {
        Ok(self.funnel_in(cx, key).await?)
    }

    async fn leads(
        &self,
        cx: &Ctx,
        key: &str,
        query: wrapt_campaigns_api::LeadsQuery,
    ) -> Result<wrapt_core::page::Page<wrapt_campaigns_api::Lead>, CampaignsError> {
        Ok(self.leads_in(cx, key, query).await?)
    }

    async fn add_lead(
        &self,
        cx: &Ctx,
        key: &str,
        input: wrapt_campaigns_api::NewLead,
    ) -> Result<wrapt_campaigns_api::Lead, CampaignsError> {
        let r = self
            .add_lead_in(cx, key, input)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "add_lead", Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn retract_lead(
        &self,
        cx: &Ctx,
        key: &str,
        input: wrapt_campaigns_api::RetractLead,
    ) -> Result<wrapt_campaigns_api::Lead, CampaignsError> {
        let r = self
            .retract_lead_in(cx, key, input)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "retract_lead", Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn aliases(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Vec<wrapt_campaigns_api::Alias>, CampaignsError> {
        Ok(self.aliases_in(cx, key).await?)
    }

    async fn add_alias(
        &self,
        cx: &Ctx,
        key: &str,
        input: wrapt_campaigns_api::NewAlias,
    ) -> Result<wrapt_campaigns_api::Alias, CampaignsError> {
        let r = self
            .add_alias_in(cx, key, input)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "add_alias", Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn remove_alias(&self, cx: &Ctx, key: &str, answer: &str) -> Result<(), CampaignsError> {
        let r = self
            .remove_alias_in(cx, key, answer)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "remove_alias", Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn unmapped_answers(
        &self,
        cx: &Ctx,
    ) -> Result<Vec<wrapt_campaigns_api::UnmappedAnswer>, CampaignsError> {
        Ok(self.unmapped_in(cx).await?)
    }

    async fn map_unmapped(
        &self,
        cx: &Ctx,
        input: wrapt_campaigns_api::MapAnswer,
    ) -> Result<wrapt_campaigns_api::Alias, CampaignsError> {
        let key = input.campaign.clone();
        let r = self
            .map_unmapped_in(cx, input)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "map_unmapped", Some(&key), AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn dismiss_unmapped(
        &self,
        cx: &Ctx,
        input: wrapt_campaigns_api::DismissAnswer,
    ) -> Result<(), CampaignsError> {
        let r = self
            .dismiss_unmapped_in(cx, input)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "dismiss_unmapped", None, AuditOutcome::plain(&r))
            .await;
        r
    }

    async fn draft_readout(
        &self,
        cx: &Ctx,
        key: &str,
        input: wrapt_campaigns_api::DraftReadout,
    ) -> Result<wrapt_campaigns_api::Readout, CampaignsError> {
        let r = self
            .draft_readout_in(cx, key, input)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(cx, "draft_readout", Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }
}
