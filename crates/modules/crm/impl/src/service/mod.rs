//! The CRM service: the module gate, pipelines and stages, companies and domains, deals and
//! their order, persons and contacts, provenance, the next action and its mirror, matching
//! (C4, C6), the Meetings feed and the company timeline. None of its methods panics.

pub(crate) mod agent;
mod board;
pub(crate) mod companies;
mod custom;
mod deals;
mod export;
pub(crate) mod exports;
mod mail;
mod maintenance;
pub(crate) use maintenance::MERGE_RECORD_DAYS;
pub(crate) mod matching;
mod meetings;
pub(crate) mod merge;
mod merge_people;
pub(crate) mod mirror;
mod names;
mod next;
mod next_action;
mod ordering;
mod people;
mod person_trash;
pub(crate) mod pipelines;
pub(crate) mod pricing;
pub(crate) mod privacy;
pub(crate) mod project;
pub(crate) mod provenance;
pub(crate) mod query;
pub(crate) mod replay;
mod seed_pack;
pub(crate) mod timeline;
mod trash;
pub(crate) mod unmerge;
mod view;

use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use serde::Serialize;
use serde_json::{Map, Value};
use uuid::Uuid;
use wrapt_authz::{
    Action, AuthzError, Resource, Visibility, WriteDecision, agent_write_policy, require,
};
use wrapt_core::{
    Ctx, FieldError, Timestamp, Version, actor::ActorKind, principal::PrincipalKind, refs::Ref,
};
use wrapt_crm_api::{
    AccountLink, AddContact, AddDomain, AddSuggestion, Board, BoardColumn, CloseDeal, Company,
    CompanyPatch, CompanyResolution, Contact, ContactPatch, CreateCompany, CreateDeal,
    CreatePerson, CreatePolicy, CrmError, CrmService, CustomFieldDefinition, Deal, DealPatch,
    EnsurePerson, EnsuredPerson, ExportEntity, FieldChange, FieldEntity, MODULE, MatchOverride,
    MatchRequest, Matches, MergeCompany, MergePerson, MergePreview, MoveDeal, PatchSignalRule,
    Person, PersonPatch, PersonResolution, Pipeline, PipelinePatch, RenameStage, ReopenDeal,
    Resolution, SetMatchOverride, SetNextAction, SignalRule, SignalRuleKey, Suggestion,
    TimelinePage,
};
use wrapt_crm_api::{
    CompanyBrief, CompanyRevenue, FollowUpSignal, LinkAccount, LinkDeals, LinkDealsResult,
    PipelineSummary, PricingPreview, PricingRule, Signal, SignalPage, SignalQuery, SignalState,
};
use wrapt_db::{Db, DbError, RetryPolicy, Transient, Tx};
use wrapt_events::{AclSnapshot, EventDraft, Subject};

use crate::{CrmDeps, ENABLED, SCHEMA, repo::Guard};
pub(crate) use companies::{CompanyPrep, origin_of};
pub(crate) use deals::ValueRestore;
pub(crate) use matching::SUGGESTED;
pub(crate) use merge::MERGE_ERASURE_LOCK;
pub(crate) use people::PersonPrep;

/// Dependency errors never log their supplied text, which can contain row content.
/// A company domain taken: the per-project unique (PJ8a) or the old global primary key.
pub(crate) fn is_domain_conflict(name: &str) -> bool {
    matches!(
        name,
        "company_domain_project_domain_key" | "company_domain_pkey"
    )
}

/// A person email taken: the per-project unique (PJ8a) or the old global primary key.
pub(crate) fn is_email_conflict(name: &str) -> bool {
    matches!(name, "person_email_project_email_key" | "person_email_pkey")
}

pub(crate) fn unavailable<T>(_error: T) -> CrmError {
    tracing::error!("crm dependency failed");
    CrmError::Unavailable
}

/// The `422` of a merge across projects (`crm.merge_cross_project`): two records
/// of different projects are never merged, so nothing moves.
pub(crate) fn cross_project() -> CrmError {
    CrmError::Invalid(vec![FieldError::new(
        "/into",
        "crm.merge_cross_project",
        "The two records belong to different projects and cannot be merged.",
    )])
}

/// A `422` for one field.
pub(crate) fn invalid(pointer: &str, message: &str) -> CrmError {
    CrmError::Invalid(vec![FieldError::new(pointer, "invalid_value", message)])
}

fn denied(e: AuthzError) -> CrmError {
    match e {
        AuthzError::NotFound => CrmError::NotFound,
        AuthzError::Forbidden(_) | AuthzError::StepUpRequired => CrmError::Forbidden,
        AuthzError::InvalidIdentifier => unavailable(e),
    }
}

/// Preserves database failures until `retry_tx` has classified them, and keeps the stale entity
/// for the `412` body.
#[derive(Debug)]
pub(crate) enum Failure {
    Error(CrmError),
    /// A stale `If-Match`: the current version and the entity as the caller may read it.
    Stale {
        expected: Version,
        current: Version,
        id: Uuid,
        body: Value,
    },
    Db(DbError),
    /// The Directory's write lost a deadlock or a serialization race (`40001` or `40P01`) inside
    /// this transaction: it is aborted, and `in_tx` runs the whole of it again.
    Transient(&'static str),
    /// Any other Directory error. Answered as `Unavailable`; whether it left the transaction
    /// usable is `DirectoryError::aborts_transaction`.
    Directory(wrapt_directory_api::DirectoryError),
    Restart,
    /// An identical MCP request already recorded its result (or the key belongs to a different
    /// request); this write changed nothing, and the tool call answers from the record.
    Replayed,
}

impl From<CrmError> for Failure {
    fn from(e: CrmError) -> Self {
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
            Self::Transient(code) => Some(code),
            _ => None,
        }
    }
}

impl From<Failure> for CrmError {
    fn from(e: Failure) -> Self {
        match e {
            Failure::Error(e) => e,
            Failure::Stale { current, .. } => Self::VersionConflict { current },
            Failure::Db(DbError::Conflict { .. }) | Failure::Restart | Failure::Replayed => {
                Self::Conflict { existing: None }
            }
            Failure::Db(e) => unavailable(e),
            Failure::Transient(code) => unavailable(code),
            Failure::Directory(e) => unavailable(e),
        }
    }
}

/// Runs `work` in a retried transaction. Rank uniqueness is a backstop: its first collision is
/// retried, the second is returned as a conflict. Deadlocks, serialization failures and a
/// changed pre-read column keep the normal retry policy. The purge fence (ADR-0115) is checked
/// first in every attempt: while a plugin purge runs, `work` is not called and the answer is
/// `Disabled`.
pub(crate) async fn in_tx<T, F>(db: &Db, cx: &Ctx, work: F) -> Result<T, Failure>
where
    T: Send + 'static,
    F: for<'t> FnMut(&'t mut Tx) -> futures_core::future::BoxFuture<'t, Result<T, Failure>> + Send,
{
    in_tx_with(db, cx, false, work).await
}

/// [`in_tx`] for privacy erasure and retention expiry: the purge fence does not stop it, so
/// personal data stays erasable and expirable while a failed purge leaves the plugin in
/// maintenance (the exemption is transaction-local, see [`crate::fence::exempt`]).
pub(crate) async fn in_tx_exempt<T, F>(db: &Db, cx: &Ctx, work: F) -> Result<T, Failure>
where
    T: Send + 'static,
    F: for<'t> FnMut(&'t mut Tx) -> futures_core::future::BoxFuture<'t, Result<T, Failure>> + Send,
{
    in_tx_with(db, cx, true, work).await
}

async fn in_tx_with<T, F>(db: &Db, cx: &Ctx, exempt: bool, mut work: F) -> Result<T, Failure>
where
    T: Send + 'static,
    F: for<'t> FnMut(&'t mut Tx) -> futures_core::future::BoxFuture<'t, Result<T, Failure>> + Send,
{
    // The loop of `wrapt_db::retry_tx`, with the purge fence read in each attempt's
    // transaction before `work` borrows it: `retry_tx` cannot do that for a closure that is
    // not `'static`.
    let policy = RetryPolicy::default();
    let mut collided = false;
    let mut attempt = 1_u32;
    loop {
        let outcome: Result<T, Failure> = async {
            let mut tx = Tx::begin(db, SCHEMA, cx).await?;
            if exempt {
                crate::fence::exempt(&mut tx).await?;
            } else {
                crate::fence::ensure_open(&mut tx).await?;
            }
            let value = match work(&mut tx).await {
                Err(Failure::Db(DbError::Conflict {
                    constraint: Some(ref name),
                    ..
                })) if name == "deal_stage_rank" && !std::mem::replace(&mut collided, true) => {
                    return Err(Failure::Restart);
                }
                other => other?,
            };
            tx.commit().await?;
            Ok(value)
        }
        .await;
        match outcome {
            Err(error) if attempt < policy.max_attempts && error.is_transient_conflict() => {
                let nanos = cx.now().as_jiff().subsec_nanosecond().unsigned_abs();
                let jitter = f64::from(nanos % 2000) / 1000.0 - 1.0;
                tokio::time::sleep(policy.delay(attempt, jitter)).await;
                attempt += 1;
            }
            other => return other,
        }
    }
}

pub(crate) fn is_agent(cx: &Ctx) -> bool {
    cx.principal().kind == PrincipalKind::Agent
        || cx.principal().plugin_id.is_some()
        || cx.principal().agent.is_some()
        || cx.actor().kind() == ActorKind::Agent
}

/// Authorizes `action` on a row: not readable is `NotFound`, readable but refused is `Forbidden`.
pub(crate) fn require_row(cx: &Ctx, action: Action, g: &Guard<'_>) -> Result<(), CrmError> {
    let visibility = Visibility::parse(g.visibility).ok_or_else(|| unavailable("visibility"))?;
    let data_class = g
        .data_class
        .map(str::parse::<wrapt_core::principal::DataClass>)
        .transpose()
        .map_err(unavailable)?;
    // The project rules (membership, module off, a row with no project) come first; the rest is
    // the module's own decision. Archived projects are refused where the write starts
    // (`Service::writable`), which needs the registry. An unscoped principal is `decide`.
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
        wrapt_authz::ProjectDecision::NotFound => Err(CrmError::NotFound),
        wrapt_authz::ProjectDecision::Forbidden(_) => Err(CrmError::Forbidden),
        wrapt_authz::ProjectDecision::Conflict => {
            Err(CrmError::Project(wrapt_core::ErrorCode::ProjectArchived))
        }
    }
}

pub(crate) fn acl_snapshot(g: &Guard<'_>) -> Result<AclSnapshot, CrmError> {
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
pub(crate) fn next_version(v: Version) -> Result<Version, CrmError> {
    v.next().ok_or_else(|| unavailable("version exhausted"))
}

/// Records `from -> to` under `key` when they differ.
pub(crate) fn diff<T: Serialize>(
    changes: &mut BTreeMap<String, FieldChange>,
    key: &str,
    from: &T,
    to: &T,
) -> Result<(), CrmError> {
    let from = serde_json::to_value(from).map_err(unavailable)?;
    let to = serde_json::to_value(to).map_err(unavailable)?;
    if from != to {
        changes.insert(key.to_owned(), FieldChange { from, to });
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct Service {
    pub(crate) deps: CrmDeps,
    /// The provenance of the fields this service writes, when it is not the acting context's
    /// (an approved proposal records its proposer: a loop run, its evidence and the proposal).
    source: Option<provenance::Source>,
    /// The `project` the request named, a slug or id (ADR-0112); see [`project`].
    selector: Option<String>,
    /// Set for the retention job (`crm.housekeeping`): it runs in `disabled` and `maintenance`
    /// and under the purge fence (privacy retention keeps working while a plugin is off).
    retention: bool,
}

impl Service {
    pub(crate) fn new(deps: CrmDeps) -> Self {
        Self {
            deps,
            source: None,
            selector: None,
            retention: false,
        }
    }

    /// The same service for the retention job: the plugin gate and the purge fence do not stop
    /// it (ADR-0115: retention keeps running while the plugin is `disabled` or in `maintenance`).
    pub(crate) fn for_retention(&self) -> Self {
        let mut s = self.clone();
        s.retention = true;
        s
    }

    /// The same service, recording `source` for every field it writes.
    pub(crate) fn sourced(&self, source: provenance::Source) -> Self {
        let mut s = self.clone();
        s.source = Some(source);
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

    /// Where a value written in `cx` came from.
    pub(crate) fn source(&self, cx: &Ctx) -> provenance::Source {
        self.source
            .clone()
            .unwrap_or_else(|| provenance::Source::of(cx))
    }

    /// [`require_row`] for a write, and the refusal of a write into an archived project
    /// (`409 project.archived`, ADR-0112): the row's project is looked up in the registry only for
    /// a principal with project scoping.
    pub(crate) async fn require_write(&self, cx: &Ctx, g: &Guard<'_>) -> Result<(), CrmError> {
        require_row(cx, Action::Write, g)?;
        self.writable(cx, g.project).await
    }

    /// The plugin gate (ADR-0115): `Disabled` while the CRM plugin is not enabled. Privacy and
    /// erasure reads do not call it, so they keep working on retained rows.
    pub(crate) fn available(&self) -> Result<(), CrmError> {
        if self.retention || self.deps.availability.enabled(MODULE) {
            Ok(())
        } else {
            Err(CrmError::Disabled)
        }
    }

    /// The kill switch and the plugin gate, checked first by every method.
    pub(crate) fn enabled(&self, cx: &Ctx) -> Result<(), CrmError> {
        self.available()?;
        if self.deps.settings.is_on(&ENABLED, cx.principal()) {
            Ok(())
        } else {
            Err(CrmError::Disabled)
        }
    }

    /// Module-level access for operations without a row (create, pipelines): a guest is
    /// refused, a PAT needs the scope for the action.
    pub(crate) fn module_access(&self, cx: &Ctx, action: Action) -> Result<(), CrmError> {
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
                CrmError::Forbidden
            } else {
                denied(e)
            }
        })
    }

    /// Agents name the version they overwrite and follow the grant's `crm:write` policy. Review
    /// floors and gating of agent writes arrive with group G.
    pub(crate) fn agent_write(&self, cx: &Ctx, expected: Option<Version>) -> Result<(), CrmError> {
        // A proposal's apply was decided by the gate or a reviewer (guide section 5).
        if self.source.is_some() {
            return Ok(());
        }
        if is_agent(cx) {
            loop_forbidden(cx)?;
            if expected.is_none() {
                return Err(CrmError::PreconditionRequired);
            }
            agent_create(cx)?;
        }
        Ok(())
    }

    pub(crate) async fn begin(&self, cx: &Ctx) -> Result<Tx, Failure> {
        Ok(Tx::begin(&self.deps.db, SCHEMA, cx).await?)
    }

    /// [`begin`](Self::begin) for a write: the purge fence is read in the transaction, and a set
    /// fence answers `Disabled` without any write (ADR-0115, plan T3 step 0).
    pub(crate) async fn begin_write(&self, cx: &Ctx) -> Result<Tx, Failure> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        if self.retention {
            crate::fence::exempt(&mut tx).await?;
        } else {
            crate::fence::ensure_open(&mut tx).await?;
        }
        Ok(tx)
    }

    /// A stale `If-Match`, with the entity as the caller may read it.
    pub(crate) fn stale<T: Serialize>(
        expected: Option<Version>,
        current: Version,
        id: Uuid,
        body: &T,
    ) -> Result<(), Failure> {
        match expected {
            Some(expected) if expected != current => Err(Failure::Stale {
                expected,
                current,
                id,
                body: serde_json::to_value(body).map_err(unavailable)?,
            }),
            _ => Ok(()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn emit<P: Serialize>(
        &self,
        tx: &mut Tx,
        kind: &str,
        reference: &str,
        id: Uuid,
        version: Version,
        payload: &P,
        acl: AclSnapshot,
        facets: Map<String, Value>,
    ) -> Result<(), Failure> {
        let subject = Subject {
            reference: reference.parse::<Ref>().map_err(unavailable)?,
            id,
            version: Some(version),
        };
        let draft = EventDraft::new(kind, subject, payload, acl)
            .map_err(unavailable)?
            .facets(facets);
        self.deps.events.emit(tx, draft).await?;
        Ok(())
    }
}

/// A loop run never writes the CRM directly: its changes are proposals a person reviews, and the
/// person's approval is what applies them (D16).
fn loop_forbidden(cx: &Ctx) -> Result<(), CrmError> {
    if matches!(
        cx.actor(),
        wrapt_core::Actor::Agent { agent, .. }
            if agent.kind == wrapt_core::actor::AgentKind::LoopRun
    ) {
        return Err(CrmError::Forbidden);
    }
    Ok(())
}

/// An agent's creates and updates follow its grant: only a direct grant writes without review
/// (group G adds the gate).
pub(crate) fn agent_create(cx: &Ctx) -> Result<(), CrmError> {
    loop_forbidden(cx)?;
    if is_agent(cx)
        && agent_write_policy(cx.principal(), "crm:write".parse().map_err(unavailable)?)
            != WriteDecision::Apply
    {
        return Err(CrmError::Forbidden);
    }
    Ok(())
}

pub(crate) fn service(deps: CrmDeps) -> Arc<dyn CrmService> {
    Arc::new(Service::new(deps))
}

#[async_trait]
impl CrmService for Service {
    async fn pipelines(&self, cx: &Ctx) -> Result<Vec<Pipeline>, CrmError> {
        Ok(self.list_pipelines(cx).await?)
    }

    async fn pipeline_currencies(
        &self,
        cx: &Ctx,
    ) -> Result<Vec<wrapt_crm_api::PipelineCurrency>, CrmError> {
        Ok(self.list_pipeline_currencies(cx).await?)
    }

    async fn pipeline(&self, cx: &Ctx, slug: &str) -> Result<Pipeline, CrmError> {
        Ok(self.get_pipeline(cx, slug).await?)
    }

    async fn update_pipeline(
        &self,
        cx: &Ctx,
        slug: &str,
        patch: PipelinePatch,
        expected: Option<Version>,
    ) -> Result<Pipeline, CrmError> {
        Ok(self.patch_pipeline(cx, slug, patch, expected).await?)
    }

    async fn apply_seed(
        &self,
        cx: &Ctx,
        seed: wrapt_crm_api::CrmSeed,
    ) -> Result<wrapt_crm_api::CrmSeedReport, CrmError> {
        Ok(self.apply_seed_in(cx, seed).await?)
    }

    async fn preview_pricing(
        &self,
        cx: &Ctx,
        slug: &str,
        rule: PricingRule,
    ) -> Result<PricingPreview, CrmError> {
        Ok(self.preview_pricing_in(cx, slug, rule).await?)
    }

    async fn stage_hints(
        &self,
        cx: &Ctx,
        slug: &str,
    ) -> Result<wrapt_crm_api::StageHints, CrmError> {
        Ok(self.stage_hints_in(cx, slug).await?)
    }

    async fn link_deals(
        &self,
        cx: &Ctx,
        slug: &str,
        input: LinkDeals,
    ) -> Result<LinkDealsResult, CrmError> {
        Ok(self.link_deals_in(cx, slug, input).await?)
    }

    async fn rename_stage(
        &self,
        cx: &Ctx,
        slug: &str,
        stage: &str,
        input: RenameStage,
    ) -> Result<Pipeline, CrmError> {
        Ok(self.rename_stage_in(cx, slug, stage, input).await?)
    }

    async fn board(
        &self,
        cx: &Ctx,
        slug: &str,
        q: Option<&str>,
        limit_per_stage: Option<u32>,
    ) -> Result<Board, CrmError> {
        self.enabled(cx)?;
        self.board_in(cx, slug, q, limit_per_stage)
            .await
            .map_err(|e| board::from_api(&e))
    }

    async fn pipeline_summary(&self, cx: &Ctx, slug: &str) -> Result<PipelineSummary, CrmError> {
        self.enabled(cx)?;
        self.pipeline_summary_in(cx, slug)
            .await
            .map_err(|e| board::from_api(&e))
    }

    async fn board_column(
        &self,
        cx: &Ctx,
        slug: &str,
        stage: &str,
        q: Option<&str>,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> Result<BoardColumn, CrmError> {
        self.enabled(cx)?;
        self.board_column_in(cx, slug, stage, q, cursor, limit)
            .await
            .map_err(|e| board::from_api(&e))
    }

    async fn fields(
        &self,
        cx: &Ctx,
        entity: Option<FieldEntity>,
    ) -> Result<Vec<CustomFieldDefinition>, CrmError> {
        Ok(self.list_fields(cx, entity).await?)
    }

    async fn create_company(&self, cx: &Ctx, input: CreateCompany) -> Result<Company, CrmError> {
        Ok(self.create_company_in(cx, input).await?)
    }

    async fn company(&self, cx: &Ctx, key: &str) -> Result<Company, CrmError> {
        Ok(self.get_company(cx, key).await?)
    }

    async fn company_names(
        &self,
        cx: &Ctx,
        keys: &[String],
    ) -> Result<Vec<CompanyBrief>, CrmError> {
        Ok(self.company_names_in(cx, keys).await?)
    }

    async fn update_company(
        &self,
        cx: &Ctx,
        key: &str,
        patch: CompanyPatch,
        expected: Option<Version>,
    ) -> Result<Company, CrmError> {
        Ok(self.update_company_in(cx, key, patch, expected).await?)
    }

    async fn delete_company(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<(), CrmError> {
        Ok(self.delete_company_in(cx, key, expected).await?)
    }

    async fn restore_company(&self, cx: &Ctx, key: &str) -> Result<Company, CrmError> {
        Ok(self.restore_company_in(cx, key).await?)
    }

    async fn merge_preview_company(
        &self,
        cx: &Ctx,
        key: &str,
        into: &str,
    ) -> Result<MergePreview, CrmError> {
        Ok(self.merge_preview_company_in(cx, key, into).await?)
    }

    async fn merge_company(
        &self,
        cx: &Ctx,
        key: &str,
        input: MergeCompany,
        expected: Option<Version>,
    ) -> Result<Company, CrmError> {
        Ok(self.merge_company_in(cx, key, input, expected).await?)
    }

    async fn merge_preview_person(
        &self,
        cx: &Ctx,
        key: &str,
        into: &str,
    ) -> Result<MergePreview, CrmError> {
        Ok(self.merge_preview_person_in(cx, key, into).await?)
    }

    async fn merge_person(
        &self,
        cx: &Ctx,
        key: &str,
        input: MergePerson,
        expected: Option<Version>,
    ) -> Result<Person, CrmError> {
        Ok(self.merge_person_in(cx, key, input, expected).await?)
    }

    async fn add_domain(
        &self,
        cx: &Ctx,
        key: &str,
        input: AddDomain,
        expected: Option<Version>,
    ) -> Result<Company, CrmError> {
        Ok(self.add_domain_in(cx, key, input, expected).await?)
    }

    async fn remove_domain(
        &self,
        cx: &Ctx,
        key: &str,
        domain: &str,
        expected: Option<Version>,
    ) -> Result<Company, CrmError> {
        Ok(self.remove_domain_in(cx, key, domain, expected).await?)
    }

    async fn add_contact(
        &self,
        cx: &Ctx,
        company: &str,
        input: AddContact,
    ) -> Result<Contact, CrmError> {
        Ok(self.add_contact_in(cx, company, input).await?)
    }

    async fn update_contact(
        &self,
        cx: &Ctx,
        company: &str,
        person: &str,
        patch: ContactPatch,
    ) -> Result<Contact, CrmError> {
        Ok(self.update_contact_in(cx, company, person, patch).await?)
    }

    async fn remove_contact(&self, cx: &Ctx, company: &str, person: &str) -> Result<(), CrmError> {
        Ok(self.remove_contact_in(cx, company, person).await?)
    }

    async fn timeline(
        &self,
        cx: &Ctx,
        company: &str,
        kinds: &[String],
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> Result<TimelinePage, CrmError> {
        Ok(self
            .company_timeline(cx, company, kinds, cursor, limit)
            .await?)
    }

    async fn timeline_since(
        &self,
        cx: &Ctx,
        since: Option<Timestamp>,
        kinds: &[String],
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> Result<TimelinePage, CrmError> {
        Ok(self
            .timeline_since_in(cx, since, kinds, cursor, limit)
            .await?)
    }

    async fn create_deal(&self, cx: &Ctx, input: CreateDeal) -> Result<Deal, CrmError> {
        Ok(self.create_deal_in(cx, input).await?)
    }

    async fn deal(&self, cx: &Ctx, key: &str) -> Result<Deal, CrmError> {
        Ok(self.get_deal(cx, key).await?)
    }

    async fn update_deal(
        &self,
        cx: &Ctx,
        key: &str,
        patch: DealPatch,
        expected: Option<Version>,
    ) -> Result<Deal, CrmError> {
        Ok(self.update_deal_in(cx, key, patch, expected).await?)
    }

    async fn move_deal(
        &self,
        cx: &Ctx,
        key: &str,
        input: MoveDeal,
        expected: Option<Version>,
    ) -> Result<Deal, CrmError> {
        Ok(self.move_deal_in(cx, key, input, expected).await?)
    }

    async fn close_deal(
        &self,
        cx: &Ctx,
        key: &str,
        input: CloseDeal,
        expected: Option<Version>,
    ) -> Result<Deal, CrmError> {
        Ok(self.close_deal_in(cx, key, input, expected).await?)
    }

    async fn reopen_deal(
        &self,
        cx: &Ctx,
        key: &str,
        input: ReopenDeal,
        expected: Option<Version>,
    ) -> Result<Deal, CrmError> {
        Ok(self.reopen_deal_in(cx, key, input, expected).await?)
    }

    async fn set_next_action(
        &self,
        cx: &Ctx,
        key: &str,
        input: SetNextAction,
    ) -> Result<Deal, CrmError> {
        Ok(self.set_next_action_in(cx, key, input).await?)
    }

    async fn create_person(&self, cx: &Ctx, input: CreatePerson) -> Result<Person, CrmError> {
        Ok(self.create_person_in(cx, input).await?)
    }

    async fn ensure_person(
        &self,
        cx: &Ctx,
        input: EnsurePerson,
    ) -> Result<EnsuredPerson, CrmError> {
        Ok(self.ensure_person_in(cx, input).await?)
    }

    async fn person(&self, cx: &Ctx, key: &str) -> Result<Person, CrmError> {
        Ok(self.get_person(cx, key).await?)
    }

    async fn update_person(
        &self,
        cx: &Ctx,
        key: &str,
        patch: PersonPatch,
        expected: Option<Version>,
    ) -> Result<Person, CrmError> {
        Ok(self.update_person_in(cx, key, patch, expected).await?)
    }

    async fn resolve(
        &self,
        cx: &Ctx,
        email: Option<&str>,
        domain: Option<&str>,
    ) -> Result<Resolution, CrmError> {
        Ok(self.resolve_rest(cx, email, domain).await?)
    }

    async fn resolve_in(
        &self,
        cx: &Ctx,
        email: Option<&str>,
        domain: Option<&str>,
        project: Option<Uuid>,
    ) -> Result<Resolution, CrmError> {
        Ok(self
            .in_project_id(project)
            .resolve_rest(cx, email, domain)
            .await?)
    }

    async fn resolve_company_in(
        &self,
        cx: &Ctx,
        domain_or_email: &str,
        project: Option<Uuid>,
    ) -> Result<CompanyResolution, CrmError> {
        self.enabled(cx)?;
        Ok(self
            .in_project_id(project)
            .resolve_company_in(cx, domain_or_email)
            .await?)
    }

    async fn resolve_person_in(
        &self,
        cx: &Ctx,
        email: &str,
        display_name: Option<&str>,
        create: CreatePolicy,
        project: Option<Uuid>,
    ) -> Result<PersonResolution, CrmError> {
        self.enabled(cx)?;
        Ok(self
            .in_project_id(project)
            .resolve_person_in(cx, email, display_name, create)
            .await?)
    }

    async fn ensure_person_in(
        &self,
        cx: &Ctx,
        input: EnsurePerson,
        project: Option<Uuid>,
    ) -> Result<EnsuredPerson, CrmError> {
        Ok(self
            .in_project_id(project)
            .ensure_person_in(cx, input)
            .await?)
    }

    async fn match_participants_in(
        &self,
        cx: &Ctx,
        request: MatchRequest,
        project: Option<Uuid>,
    ) -> Result<Matches, CrmError> {
        self.enabled(cx)?;
        Ok(self
            .in_project_id(project)
            .match_participants_in(cx, request)
            .await?)
    }

    async fn resolve_company(
        &self,
        cx: &Ctx,
        domain_or_email: &str,
    ) -> Result<CompanyResolution, CrmError> {
        self.enabled(cx)?;
        Ok(self.resolve_company_in(cx, domain_or_email).await?)
    }

    async fn resolve_person(
        &self,
        cx: &Ctx,
        email: &str,
        display_name: Option<&str>,
        create: CreatePolicy,
    ) -> Result<PersonResolution, CrmError> {
        self.enabled(cx)?;
        Ok(self
            .resolve_person_in(cx, email, display_name, create)
            .await?)
    }

    async fn match_participants(
        &self,
        cx: &Ctx,
        request: MatchRequest,
    ) -> Result<Matches, CrmError> {
        self.enabled(cx)?;
        Ok(self.match_participants_in(cx, request).await?)
    }

    async fn suggestions(&self, cx: &Ctx) -> Result<Vec<Suggestion>, CrmError> {
        self.enabled(cx)?;
        Ok(self.list_suggestions(cx).await?)
    }

    async fn add_suggestion(
        &self,
        cx: &Ctx,
        domain: &str,
        input: AddSuggestion,
    ) -> Result<Company, CrmError> {
        self.enabled(cx)?;
        Ok(self.add_suggestion_in(cx, domain, input).await?)
    }

    async fn ignore_suggestion(&self, cx: &Ctx, domain: &str) -> Result<(), CrmError> {
        self.enabled(cx)?;
        Ok(self.ignore_suggestion_in(cx, domain).await?)
    }

    async fn set_override(
        &self,
        cx: &Ctx,
        input: SetMatchOverride,
    ) -> Result<MatchOverride, CrmError> {
        self.enabled(cx)?;
        Ok(self.set_override_in(cx, input).await?)
    }

    async fn remove_override(&self, cx: &Ctx, id: Uuid) -> Result<(), CrmError> {
        self.enabled(cx)?;
        Ok(self.remove_override_in(cx, id).await?)
    }

    async fn export(&self, cx: &Ctx, entity: ExportEntity) -> Result<String, CrmError> {
        Ok(self.export_in(cx, entity).await?)
    }

    async fn signal_rules(&self, cx: &Ctx) -> Result<Vec<SignalRule>, CrmError> {
        Ok(self.list_signal_rules(cx).await?)
    }

    async fn update_signal_rule(
        &self,
        cx: &Ctx,
        key: SignalRuleKey,
        patch: PatchSignalRule,
        expected: Option<Version>,
    ) -> Result<SignalRule, CrmError> {
        Ok(self.patch_signal_rule(cx, key, patch, expected).await?)
    }

    async fn signals(&self, cx: &Ctx, query: SignalQuery) -> Result<SignalPage, CrmError> {
        Ok(self.list_signals(cx, query).await?)
    }

    async fn signal_count(
        &self,
        cx: &Ctx,
        state: SignalState,
        owner: Option<String>,
    ) -> Result<u64, CrmError> {
        Ok(self.count_signals_in(cx, state, owner).await?)
    }

    async fn acknowledge_signal(&self, cx: &Ctx, id: Uuid) -> Result<Signal, CrmError> {
        Ok(self.acknowledge_signal_in(cx, id).await?)
    }

    async fn follow_up_signal(
        &self,
        cx: &Ctx,
        id: Uuid,
        input: FollowUpSignal,
    ) -> Result<Signal, CrmError> {
        Ok(self.follow_up_signal_in(cx, id, input).await?)
    }

    async fn company_revenue(&self, cx: &Ctx, key: &str) -> Result<CompanyRevenue, CrmError> {
        Ok(self.company_revenue_in(cx, key).await?)
    }

    async fn company_accounts(&self, cx: &Ctx, key: &str) -> Result<Vec<AccountLink>, CrmError> {
        Ok(self.company_accounts_in(cx, key).await?)
    }

    async fn link_account(
        &self,
        cx: &Ctx,
        key: &str,
        input: LinkAccount,
    ) -> Result<AccountLink, CrmError> {
        Ok(self.link_account_in(cx, key, input).await?)
    }

    async fn unlink_account(&self, cx: &Ctx, key: &str, account_ref: &str) -> Result<(), CrmError> {
        Ok(self.unlink_account_in(cx, key, account_ref).await?)
    }
}
