//! `DirectoryWriter`: the write side of the Directory (ADR-0126 sections 2 to 4).
//!
//! A writer is bound to one plugin by the [`Delegation`] it is built from: `source_plugin` of
//! every assertion is `delegation.dependent()`, and no method takes a namespace. Each method
//! downcasts the caller's transaction to `wrapt_db::Tx`, opens the delegated scope itself and
//! runs its statements as the Directory's role inside the caller's transaction.

use std::any::Any;
use std::collections::BTreeSet;
use std::sync::Mutex;

use serde::Serialize;
use serde_json::json;
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, PgConnection, Row};
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::{HumanKey, Ref};
use wrapt_core::{HasErrorCode, Timestamp, Version};
use wrapt_db::{DbError, Delegation, Tx};
use wrapt_directory_api::{
    AccountUpsert, AssertIdentifier, AssertOutcome, AssertRelation, DirectoryError,
    DirectoryWrites, DomainRule, EntityCreatedV1, EntityErasedV1, EntityKind, EntityUpdatedV1,
    IdentifierAssertedV1, IdentifierKind, IdentifierRetractedV1, MatchOverride, MergeMirror,
    OrganizationUpsert, PersonUpsert, RegisterEntity, RegisteredEntity, RelationAssertedV1,
    RelationKind, RelationRetractedV1, RetractIdentifier, RetractRelation, RuleSet, SourceEntity,
    SourceKind, StandardColumns, Visibility,
};
use wrapt_events::{AclSnapshot, EventDraft, Events, EventsError, Subject as EventSubject};
use wrapt_graph::{Acl, Graph, GraphError, NewEntity};
use wrapt_plugin_sdk::directory::{CreatedRecord, ProvidesDirectory};

use crate::functions::call;
use crate::openers::settle;

/// Writes into the Directory for one plugin.
#[derive(Clone)]
pub struct DirectoryWriter {
    pub(crate) delegation: Delegation,
    pub(crate) graph: Option<Graph>,
    pub(crate) events: Option<Events>,
    resolver: Option<std::sync::Arc<crate::resolver::ResolverConfig>>,
    declared: std::sync::Arc<ProvidesDirectory>,
    plugins: Option<std::sync::Arc<dyn crate::extensions::ExtensionCatalog>>,
    /// Runs the rules as they were before `directory_api_v1`, for the comparison of both.
    before: bool,
}

impl std::fmt::Debug for DirectoryWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryWriter")
            .field("plugin", &self.plugin())
            .finish_non_exhaustive()
    }
}

impl DirectoryWriter {
    /// A writer for the plugin the delegation was issued to. The composition root builds the
    /// delegation from the plugin catalog. Without [`with_graph`](Self::with_graph) it cannot
    /// register entities, and without [`with_events`](Self::with_events) it writes no events.
    #[must_use]
    pub fn new(delegation: Delegation) -> Self {
        Self {
            delegation,
            graph: None,
            events: None,
            resolver: None,
            declared: std::sync::Arc::default(),
            plugins: None,
            before: false,
        }
    }

    /// The rules as the server had them before `directory_api_v1`, for the comparison of both.
    #[doc(hidden)]
    #[must_use]
    pub fn before_functions(mut self) -> Self {
        self.before = true;
        self
    }

    /// Gives the writer what its plugin's manifest adds to the Directory (`provides.directory`).
    /// Without it the plugin can write no identifier kind or field of its own.
    #[must_use]
    pub fn with_declared(mut self, provides: ProvidesDirectory) -> Self {
        self.declared = std::sync::Arc::new(provides);
        self
    }

    /// Gives the writer the state of the plugins: a creation source makes records only while its
    /// plugin is enabled. Without it a source creates nothing and answers `Unavailable`.
    #[must_use]
    pub fn with_plugins(
        mut self,
        plugins: std::sync::Arc<dyn crate::extensions::ExtensionCatalog>,
    ) -> Self {
        self.plugins = Some(plugins);
        self
    }

    /// Gives the writer the resolver configuration (workspace domains, the ledgers of erased
    /// addresses), so [`ensure_person`](DirectoryWrites::ensure_person) can apply the CRM's rules
    /// without the CRM. Without it `ensure_person` answers `Unavailable`.
    #[must_use]
    pub fn with_resolver(mut self, config: crate::resolver::ResolverConfig) -> Self {
        self.resolver = Some(std::sync::Arc::new(config));
        self
    }

    /// Gives the writer the platform's graph, so [`register_entity`](DirectoryWrites::register_entity)
    /// can draw `P` and `C` keys (the Directory's registry owns those prefixes).
    #[must_use]
    pub fn with_graph(mut self, graph: Graph) -> Self {
        self.graph = Some(graph);
        self
    }

    /// Gives the writer the platform's events, so every write that changes the Directory emits its
    /// `directory.*` event inside the same transaction, in the Directory's scope.
    #[must_use]
    pub fn with_events(mut self, events: Events) -> Self {
        self.events = Some(events);
        self
    }

    /// The plugin this writer asserts for.
    #[must_use]
    pub fn plugin(&self) -> &str {
        self.delegation.dependent()
    }
}

/// What an operation inside the scope can fail with.
pub(crate) enum Fail {
    Dir(DirectoryError),
    Db(DbError),
    Graph(GraphError),
    Events(EventsError),
}

impl From<GraphError> for Fail {
    fn from(error: GraphError) -> Self {
        Self::Graph(error)
    }
}

impl From<EventsError> for Fail {
    fn from(error: EventsError) -> Self {
        Self::Events(error)
    }
}

impl From<DbError> for Fail {
    fn from(error: DbError) -> Self {
        Self::Db(error)
    }
}

impl From<sqlx::Error> for Fail {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(DbError::from_sqlx(error))
    }
}

impl From<DirectoryError> for Fail {
    fn from(error: DirectoryError) -> Self {
        Self::Dir(error)
    }
}

/// A database error as the contract reports it: the SQLSTATE of a transient conflict, the error
/// code otherwise.
pub(crate) fn db_error(error: &DbError) -> DirectoryError {
    use wrapt_db::Transient;
    match error.transient_sqlstate() {
        Some(sqlstate) => DirectoryError::Transient(sqlstate.to_owned()),
        None => DirectoryError::Internal(error.error_code().as_str().to_owned()),
    }
}

/// The contract's error for a transient conflict in any of the platform's error types.
fn transient_of(error: &impl wrapt_db::Transient) -> Option<DirectoryError> {
    error
        .transient_sqlstate()
        .map(|sqlstate| DirectoryError::Transient(sqlstate.to_owned()))
}

/// The failure as the contract reports it: the error code only, never a value from a row.
pub(crate) fn finish(fail: Fail) -> DirectoryError {
    match fail {
        Fail::Dir(error) => error,
        Fail::Db(DbError::Delegation { .. } | DbError::RoleSwitch { .. }) => {
            DirectoryError::Unavailable
        }
        Fail::Db(error) => db_error(&error),
        Fail::Graph(GraphError::Invalid(_)) => {
            DirectoryError::Invalid("the graph refused the entity".to_owned())
        }
        Fail::Graph(error) => transient_of(&error)
            .unwrap_or_else(|| DirectoryError::Internal(error.error_code().as_str().to_owned())),
        Fail::Events(error) => transient_of(&error)
            .unwrap_or_else(|| DirectoryError::Internal(error.error_code().as_str().to_owned())),
    }
}

/// Who writes: the plugin and the actor of the caller's transaction, the events the statements of
/// one call decided to emit and the contacts whose sources or statements they changed. The
/// statements run on a plain connection; the macro below settles both through the transaction
/// once they are done ([`settle`]), still inside the delegated scope, so the events come from the
/// Directory's schema.
pub(crate) struct Who<'a> {
    pub(crate) source: &'a str,
    pub(crate) actor: Option<Uuid>,
    /// Whether events are wired (a statement skips the lookups for a draft nobody will emit).
    pub(crate) emit: bool,
    /// See [`DirectoryWriter::before_functions`].
    pub(crate) before: bool,
    /// The drafts, each with the contacts it is about.
    out: Mutex<Vec<(EventDraft, Vec<Uuid>)>>,
    touched: Mutex<BTreeSet<Uuid>>,
}

impl<'a> Who<'a> {
    pub(crate) const fn new(source: &'a str, actor: Option<Uuid>, emit: bool) -> Self {
        Self {
            source,
            actor,
            emit,
            before: false,
            out: Mutex::new(Vec::new()),
            touched: Mutex::new(BTreeSet::new()),
        }
    }

    /// Queues a draft about its subject.
    pub(crate) fn push(&self, draft: Option<EventDraft>) {
        let subject = draft.as_ref().map(|d| d.subject.id);
        self.push_about(draft, subject);
    }

    /// Queues a draft that is about every one of `contacts`: it reaches who may see them all.
    pub(crate) fn push_about(
        &self,
        draft: Option<EventDraft>,
        contacts: impl IntoIterator<Item = Uuid>,
    ) {
        if let Some(draft) = draft
            && let Ok(mut out) = self.out.lock()
        {
            out.push((draft, contacts.into_iter().collect()));
        }
    }

    /// Records that who may open `entity` may have changed: its sources, its class, or what a
    /// plugin states about it. The transaction then holds the contact to its end, so a call that
    /// changed none of them does not say so.
    pub(crate) fn touch(&self, entity: Uuid) {
        if let Ok(mut touched) = self.touched.lock() {
            touched.insert(entity);
        }
    }

    /// Records that the plugin states something else about `entity` now. What the CRM states
    /// opens nothing beyond what it opens as a source.
    pub(crate) fn restated(&self, entity: Uuid) {
        if self.source != RULE_SOURCE {
            self.touch(entity);
        }
    }

    /// The touched entities, which are taken.
    pub(crate) fn touched(&self) -> Vec<Uuid> {
        self.touched
            .lock()
            .map(|mut touched| std::mem::take(&mut *touched).into_iter().collect())
            .unwrap_or_default()
    }

    pub(crate) fn take(&self) -> Vec<(EventDraft, Vec<Uuid>)> {
        self.out
            .lock()
            .map(|mut out| std::mem::take(&mut *out))
            .unwrap_or_default()
    }
}

/// `RegisterEntity` as the functions read it.
pub(crate) fn entity_json(entity: &RegisterEntity) -> serde_json::Value {
    serde_json::json!({
        "id": entity.id,
        "kind": entity.kind,
        "title": entity.title,
        "chip_state": entity.chip_state,
        "project_id": entity.project_id,
        "visibility": entity.visibility,
        "acl_principals": entity.acl_principals,
        "data_class": entity.data_class.map(DataClass::as_str),
    })
}

/// The key of a new person or organization.
fn key_of(kind: EntityKind, number: i64) -> Result<HumanKey, DirectoryError> {
    let prefix = match kind {
        EntityKind::Person => crate::registration::PERSON_PREFIX,
        EntityKind::Organization => crate::registration::ORGANIZATION_PREFIX,
    };
    u64::try_from(number)
        .ok()
        .and_then(|n| HumanKey::new(prefix, n).ok())
        .ok_or_else(|| DirectoryError::Internal("key".to_owned()))
}

fn tx_of(any: &mut (dyn Any + Send)) -> Result<&mut Tx, DirectoryError> {
    any.downcast_mut::<Tx>()
        .ok_or(DirectoryError::NotATransaction)
}

/// Takes the shared erasure lock, before anything else: a running erasure holds it exclusively.
async fn erasure_shared(any: &mut (dyn Any + Send)) -> Result<(), DirectoryError> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(wrapt_directory_api::MERGE_ERASURE_LOCK)
        .execute(&mut **tx_of(any)?)
        .await
        .map_err(|e| db_error(&DbError::from_sqlx(e)))?;
    Ok(())
}

/// Whether a creation waits for a change of the plugins that is under way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plugins {
    /// It waits: its transaction holds nothing yet, and nobody waits for the caller.
    Wait,
    /// It does not: the caller may hold its own purge fence in another transaction, and the purge
    /// that waits for that fence holds the plugins.
    Now,
}

/// Opens the delegated scope on the caller's transaction and runs `$body` in it with `$c` the
/// connection (the Directory's role) and `$who` the writer's identity. `$fenced` refuses the
/// write while the purge fence is set. What the body collected is settled before the scope
/// closes. The long form also names the scoped transaction (`$tx`), for a body
/// that calls a platform handle (the graph) instead of running statements.
macro_rules! scoped {
    ($self:ident, $any:ident, $fenced:expr, |$c:ident, $who:ident| $body:expr) => {
        scoped!($self, $any, $fenced, |tx, $c, $who| $body)
    };
    ($self:ident, $any:ident, $fenced:expr, |$tx:ident, $c:ident, $who:ident| $body:expr) => {{
        let outer = tx_of($any)?;
        outer
            .delegated(&$self.delegation, async |$tx: &mut Tx| -> Result<_, Fail> {
                let mut $who = Who::new(
                    $self.delegation.dependent(),
                    $tx.actor().map(|a| a.user_id().as_uuid()),
                    $self.events.is_some(),
                );
                $who.before = $self.before;
                let value = {
                    let $c: &mut PgConnection = &mut **$tx;
                    if $fenced {
                        ensure_open($c).await?;
                    }
                    $body?
                };
                settle($self.graph.as_ref(), $self.events.as_ref(), $tx, &$who).await?;
                Ok(value)
            })
            .await
            .map_err(finish)
    }};
}

/// Runs `call`, which writes several rows, and emits its events. When either fails, the rows are
/// taken back, so a caller that goes on with its transaction commits none without its event.
async fn whole<T>(
    tx: &mut Tx,
    who: &Who<'_>,
    graph: Option<&Graph>,
    events: Option<&Events>,
    call: impl AsyncFnOnce(&mut PgConnection) -> Done<T>,
) -> Done<T> {
    sqlx::query("SAVEPOINT directory_call")
        .execute(&mut **tx)
        .await?;
    let done = async {
        let value = call(&mut **tx).await?;
        settle(graph, events, tx, who).await?;
        Ok(value)
    }
    .await;
    if done.is_err() {
        sqlx::query("ROLLBACK TO SAVEPOINT directory_call")
            .execute(&mut **tx)
            .await?;
    }
    sqlx::query("RELEASE SAVEPOINT directory_call")
        .execute(&mut **tx)
        .await?;
    done
}

/// The plugin's creation sources (ADR-0126 section 6).
impl DirectoryWriter {
    /// Whether the plugin is enabled, which then stays so until `any` ends: a switch-off waits for
    /// the creations that saw the plugin on, and one that starts after it sees the plugin off.
    /// Comes before any row lock.
    async fn plugin_on(
        &self,
        any: &mut (dyn Any + Send),
        change: Plugins,
    ) -> Result<bool, DirectoryError> {
        let plugins = self.plugins.as_ref().ok_or(DirectoryError::Unavailable)?;
        let tx = tx_of(any)?;
        if change == Plugins::Wait {
            plugins.hold(tx).await?;
        } else if !plugins.try_hold(tx).await? {
            // `lock_not_available`: the caller's next try may find the change done.
            return Err(DirectoryError::Transient("55P03".to_owned()));
        }
        let cx = wrapt_core::Ctx::system(
            "directory.creation_source",
            std::sync::Arc::new(wrapt_core::time::SystemClock),
        );
        Ok(plugins
            .installed(&cx)
            .await?
            .iter()
            .any(|p| p.enabled && p.plugin == self.plugin()))
    }

    /// What a record of the plugin's list would meet now, read in a transaction of the
    /// Directory.
    pub(crate) async fn outlook(
        &self,
        c: &mut PgConnection,
        request: &wrapt_directory_api::BackfillRequest,
    ) -> Result<crate::backfill::Met, DirectoryError> {
        let config = self
            .resolver
            .as_deref()
            .ok_or(DirectoryError::Unavailable)?;
        crate::ensure::outlook(config, c, request)
            .await
            .map_err(finish)
    }

    /// Creates one record of a run, if `list` still has it, and moves the run on, in the plugin's
    /// transaction `tx`.
    pub(crate) async fn backfill_one(
        &self,
        cx: &wrapt_core::Ctx,
        tx: &mut Tx,
        list: &dyn wrapt_directory_api::BackfillCandidates,
        step: &crate::backfill::Step<'_>,
    ) -> Result<crate::backfill::Met, DirectoryError> {
        let config = self
            .resolver
            .as_deref()
            .ok_or(DirectoryError::Unavailable)?;
        let graph = self.graph.as_ref().ok_or(DirectoryError::Unavailable)?;
        let any: &mut (dyn Any + Send) = tx;
        if !self.plugin_on(any, Plugins::Wait).await? {
            return Ok(crate::backfill::Met::Off);
        }
        if !list.still_listed(cx, any, step.candidate).await? {
            return self.backfill_pass(tx, step).await;
        }
        erasure_shared(any).await?;
        scoped!(self, any, true, |scope, _c, who| crate::backfill::one(
            graph,
            config,
            &self.declared,
            scope,
            &who,
            step
        )
        .await)
    }

    /// Counts one record of a run as kept out and moves the run on.
    pub(crate) async fn backfill_pass(
        &self,
        tx: &mut Tx,
        step: &crate::backfill::Step<'_>,
    ) -> Result<crate::backfill::Met, DirectoryError> {
        let any: &mut (dyn Any + Send) = tx;
        scoped!(self, any, true, |scope, _c, _who| crate::backfill::count(
            scope,
            step,
            crate::backfill::Met::Excluded
        )
        .await)
    }
}

#[async_trait::async_trait]
impl DirectoryWrites for DirectoryWriter {
    async fn register_entity(
        &self,
        tx: &mut (dyn Any + Send),
        entity: &RegisterEntity,
    ) -> Result<RegisteredEntity, DirectoryError> {
        if !self.before {
            if self.graph.is_none() {
                return Err(DirectoryError::Unavailable);
            }
            let number: i64 = call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.register_entity($1, $2)",
                entity_json(entity)
            )?;
            return key_of(entity.kind, number).map(|key| RegisteredEntity { key });
        }
        let graph = self.graph.as_ref().ok_or(DirectoryError::Unavailable)?;
        scoped!(self, tx, true, |scope, _c, _who| register(
            graph, scope, entity
        )
        .await)
    }

    async fn ensure_person(
        &self,
        tx: &mut (dyn Any + Send),
        request: &wrapt_directory_api::EnsurePerson,
    ) -> Result<wrapt_directory_api::Ensured, DirectoryError> {
        let config = self
            .resolver
            .as_deref()
            .ok_or(DirectoryError::Unavailable)?;
        let graph = self.graph.as_ref().ok_or(DirectoryError::Unavailable)?;
        if let wrapt_directory_api::CreationPolicy::IfSourceEnabled { source, .. } = &request.policy
        {
            crate::creation::declared(&self.declared, source, CreatedRecord::Person)
                .map_err(finish)?;
            if !self.plugin_on(tx, Plugins::Now).await? {
                return Ok(crate::ensure::NOBODY_OFF);
            }
        }
        erasure_shared(tx).await?;
        scoped!(self, tx, true, |scope, _c, who| crate::ensure::run(
            graph,
            config,
            &self.declared,
            scope,
            &who,
            request
        )
        .await)
    }

    async fn ensure_organization(
        &self,
        tx: &mut (dyn Any + Send),
        request: &wrapt_directory_api::EnsureOrganization,
    ) -> Result<wrapt_directory_api::EnsuredOrganization, DirectoryError> {
        let config = self
            .resolver
            .as_deref()
            .ok_or(DirectoryError::Unavailable)?;
        let graph = self.graph.as_ref().ok_or(DirectoryError::Unavailable)?;
        crate::creation::declared(&self.declared, &request.source, CreatedRecord::Organization)
            .map_err(finish)?;
        if !self.plugin_on(tx, Plugins::Now).await? {
            return Ok(crate::ensure::NOTHING_OFF);
        }
        scoped!(self, tx, true, |scope, _c, who| {
            crate::ensure::organization(graph, config, &self.declared, scope, &who, request).await
        })
    }

    async fn source_made(
        &self,
        tx: &mut (dyn Any + Send),
        ids: &[Uuid],
    ) -> Result<std::collections::BTreeMap<Uuid, String>, DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.source_made($1, $2)",
                ids
            );
        }
        scoped!(self, tx, false, |c, _who| crate::creation::source_made_of(
            c, ids
        )
        .await
        .map_err(Fail::from))
    }

    async fn source_on_since(
        &self,
        tx: &mut (dyn Any + Send),
        source: &str,
    ) -> Result<Option<Timestamp>, DirectoryError> {
        let source = self
            .declared
            .sources
            .iter()
            .find(|s| s.id == source)
            .ok_or_else(|| {
                DirectoryError::Invalid("the plugin declares no such creation source".to_owned())
            })?;
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.source_on_since($1, $2, $3)",
                &source.id,
                source.statement_version()
            );
        }
        scoped!(self, tx, false, |c, _who| crate::creation::on_since(
            c, source
        )
        .await)
    }

    async fn claim_source_made(
        &self,
        tx: &mut (dyn Any + Send),
        claim: &wrapt_directory_api::ClaimRecord,
    ) -> Result<Option<wrapt_directory_api::ClaimedRecord>, DirectoryError> {
        if !self.before {
            if self.graph.is_none() {
                return Err(DirectoryError::Unavailable);
            }
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.claim_source_made($1, $2)",
                json!({
                    "project": claim.project,
                    "kind": claim.kind,
                    "title": claim.title,
                    "values": claim.values,
                    "match_keys": claim.match_keys,
                }),
            );
        }
        let graph = self.graph.as_ref().ok_or(DirectoryError::Unavailable)?;
        scoped!(self, tx, true, |scope, _c, who| crate::creation::claim(
            graph, scope, &who, claim
        )
        .await)
    }

    async fn take_over(&self, tx: &mut (dyn Any + Send), id: Uuid) -> Result<(), DirectoryError> {
        if !self.before {
            if self.graph.is_none() {
                return Err(DirectoryError::Unavailable);
            }
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.take_over($1, $2)",
                id
            );
        }
        let graph = self.graph.as_ref().ok_or(DirectoryError::Unavailable)?;
        scoped!(self, tx, true, |scope, _c, who| crate::creation::take_over(
            graph, scope, &who, id
        )
        .await)
    }

    async fn upsert_person(
        &self,
        tx: &mut (dyn Any + Send),
        person: &PersonUpsert,
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.upsert_person($1, $2)",
                Json(person)
            );
        }
        scoped!(self, tx, true, |c, who| upsert_person(c, &who, person)
            .await)
    }

    async fn upsert_organization(
        &self,
        tx: &mut (dyn Any + Send),
        organization: &OrganizationUpsert,
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.upsert_organization($1, $2)",
                Json(organization)
            );
        }
        scoped!(self, tx, true, |c, who| upsert_organization(
            c,
            &who,
            organization
        )
        .await)
    }

    async fn upsert_account(
        &self,
        tx: &mut (dyn Any + Send),
        account: &AccountUpsert,
    ) -> Result<Uuid, DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.upsert_account($1, $2)",
                Json(account)
            );
        }
        scoped!(self, tx, true, |c, who| upsert_account(c, &who, account)
            .await)
    }

    async fn assert_identifier(
        &self,
        tx: &mut (dyn Any + Send),
        assertion: &AssertIdentifier,
    ) -> Result<AssertOutcome, DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.assert_identifier($1, $2)",
                Json(assertion)
            );
        }
        scoped!(self, tx, true, |c, who| assert_identifier(
            c, &who, assertion
        )
        .await)
    }

    async fn retract_identifier(
        &self,
        tx: &mut (dyn Any + Send),
        retraction: &RetractIdentifier,
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.retract_identifier($1, $2, $3, $4)",
                retraction.project_id,
                retraction.kind.as_str(),
                &retraction.value
            );
        }
        scoped!(self, tx, true, |c, who| retract_identifier(
            c, &who, retraction
        )
        .await)
    }

    async fn assert_relation(
        &self,
        tx: &mut (dyn Any + Send),
        assertion: &AssertRelation,
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.assert_relation($1, $2)",
                Json(assertion)
            );
        }
        scoped!(self, tx, true, |c, who| assert_relation(c, &who, assertion)
            .await)
    }

    async fn retract_relation(
        &self,
        tx: &mut (dyn Any + Send),
        retraction: &RetractRelation,
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.retract_relation($1, $2, $3, $4, $5, $6)",
                retraction.project_id,
                retraction.kind.as_str(),
                retraction.from_id,
                retraction.to_id,
                retraction.valid_to
            );
        }
        scoped!(self, tx, true, |c, who| retract_relation(
            c, &who, retraction
        )
        .await)
    }

    async fn record_closed_relation(
        &self,
        tx: &mut (dyn Any + Send),
        relation: &AssertRelation,
        ended: Timestamp,
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.record_closed_relation($1, $2, $3)",
                Json(relation),
                ended
            );
        }
        scoped!(self, tx, true, |c, who| record_closed_relation(
            c, &who, relation, ended
        )
        .await)
    }

    async fn sync_identifiers(
        &self,
        tx: &mut (dyn Any + Send),
        entity: Uuid,
        kind: IdentifierKind,
        values: &[AssertIdentifier],
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.sync_identifiers($1, $2, $3, $4)",
                entity,
                kind.as_str(),
                Json(values)
            );
        }
        scoped!(self, tx, true, |c, who| sync_identifiers(
            c, &who, entity, kind, values
        )
        .await)
    }

    async fn place_identifiers(
        &self,
        tx: &mut (dyn Any + Send),
        placements: &[wrapt_directory_api::PlaceIdentifier],
    ) -> Result<u64, DirectoryError> {
        if !self.before {
            let (items, kinds) = crate::extensions::placements(&self.declared, placements);
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.place_identifiers($1, $2, $3)",
                items,
                kinds
            );
        }
        scoped!(self, tx, true, |tx, c, who| {
            whole(
                tx,
                &who,
                self.graph.as_ref(),
                self.events.as_ref(),
                async |c| crate::extensions::place(c, &who, &self.declared, placements).await,
            )
            .await
        })
    }

    async fn forget_identifiers(
        &self,
        tx: &mut (dyn Any + Send),
        kind: &str,
        values: &[String],
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.forget_identifiers($1, $2, $3)",
                kind,
                values
            );
        }
        scoped!(self, tx, false, |tx, c, who| {
            whole(
                tx,
                &who,
                self.graph.as_ref(),
                self.events.as_ref(),
                async |c| crate::extensions::forget(c, &who, &self.declared, kind, values).await,
            )
            .await
        })
    }

    async fn source_statements_after(
        &self,
        tx: &mut (dyn Any + Send),
        after: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<wrapt_directory_api::SourceStatement>, DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.source_statements_after($1, $2, $3)",
                after,
                limit
            );
        }
        erasure_shared(tx).await?;
        scoped!(self, tx, true, |c, who| crate::source_statements::after(
            c, &who, after, limit
        )
        .await)
    }

    async fn end_source_statements(
        &self,
        tx: &mut (dyn Any + Send),
        ids: &[Uuid],
    ) -> Result<u64, DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.end_source_statements($1, $2)",
                ids
            );
        }
        erasure_shared(tx).await?;
        scoped!(self, tx, true, |c, who| crate::source_statements::end(
            c, &who, ids
        )
        .await)
    }

    async fn identified_after(
        &self,
        tx: &mut (dyn Any + Send),
        kind: &str,
        after: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<wrapt_directory_api::IdentifiedEntity>, DirectoryError> {
        if !self.before {
            let entity = crate::extensions::entity_with(&self.declared, kind).map_err(finish)?;
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.identified_after($1, $2, $3, $4, $5)",
                kind,
                entity,
                after,
                limit
            );
        }
        scoped!(self, tx, true, |c, _who| {
            crate::extensions::identified_after(c, &self.declared, kind, after, limit).await
        })
    }

    async fn identifier_values_after(
        &self,
        tx: &mut (dyn Any + Send),
        kind: &str,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<String>, DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.identifier_values_after($1, $2, $3, $4)",
                kind,
                after,
                limit
            );
        }
        scoped!(self, tx, true, |c, _who| {
            crate::extensions::values_after(c, &self.declared, kind, after, limit).await
        })
    }

    async fn write_attributes(
        &self,
        tx: &mut (dyn Any + Send),
        entity: Uuid,
        values: &std::collections::BTreeMap<String, serde_json::Value>,
    ) -> Result<bool, DirectoryError> {
        if !self.before {
            let fields = crate::extensions::fields_by_record(&self.declared, values);
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.write_attributes($1, $2, $3, $4)",
                entity,
                Json(values),
                fields
            );
        }
        scoped!(self, tx, true, |tx, c, who| {
            whole(
                tx,
                &who,
                self.graph.as_ref(),
                self.events.as_ref(),
                async |c| {
                    crate::extensions::write_attributes(c, &who, &self.declared, entity, values)
                        .await
                },
            )
            .await
        })
    }

    async fn sync_relations(
        &self,
        tx: &mut (dyn Any + Send),
        from: Uuid,
        kind: RelationKind,
        targets: &[AssertRelation],
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.sync_relations($1, $2, $3, $4)",
                from,
                kind.as_str(),
                Json(targets)
            );
        }
        scoped!(self, tx, true, |c, who| sync_relations(
            c, &who, from, kind, targets
        )
        .await)
    }

    async fn merge(
        &self,
        tx: &mut (dyn Any + Send),
        merge: &wrapt_directory_api::MergeEntities,
    ) -> Result<wrapt_directory_api::MergeDone, DirectoryError> {
        if !self.before {
            if self.graph.is_none() {
                return Err(DirectoryError::Unavailable);
            }
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.merge($1, $2)",
                Json(merge)
            );
        }
        let graph = self.graph.as_ref().ok_or(DirectoryError::Unavailable)?;
        scoped!(self, tx, true, |scope, _c, who| crate::merge::run(
            graph, scope, &who, merge
        )
        .await)
    }

    async fn mirror_merge(
        &self,
        tx: &mut (dyn Any + Send),
        merge: &MergeMirror,
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.mirror_merge($1, $2)",
                Json(merge)
            );
        }
        scoped!(self, tx, true, |c, who| mirror_merge(c, &who, merge).await)
    }

    async fn mark_erased(
        &self,
        tx: &mut (dyn Any + Send),
        entity: Uuid,
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.mark_erased($1, $2)",
                entity
            );
        }
        scoped!(self, tx, false, |c, who| mark_erased(c, &who, entity).await)
    }

    async fn purge_entity(
        &self,
        tx: &mut (dyn Any + Send),
        entity: Uuid,
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.purge_entity($1, $2)",
                entity
            );
        }
        scoped!(self, tx, false, |scope, _c, who| purge_entity(
            self.graph.as_ref(),
            scope,
            &who,
            entity
        )
        .await)
    }

    async fn purge_source(&self, tx: &mut (dyn Any + Send)) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(self, tx_of(tx)?, "SELECT directory_api_v1.purge_source($1)");
        }
        erasure_shared(tx).await?;
        scoped!(self, tx, false, |scope, _c, who| purge_source(
            self.graph.as_ref(),
            scope,
            &who
        )
        .await)
    }

    async fn present_entities(
        &self,
        tx: &mut (dyn Any + Send),
        ids: &[Uuid],
    ) -> Result<Vec<Uuid>, DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.present_entities($1, $2)",
                ids
            );
        }
        scoped!(self, tx, false, |c, _who| present_entities(c, ids).await)
    }

    async fn trash_person(
        &self,
        tx: &mut (dyn Any + Send),
        person: &PersonUpsert,
    ) -> Result<wrapt_directory_api::TrashOutcome, DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.trash_person($1, $2)",
                Json(person)
            );
        }
        scoped!(self, tx, true, |c, who| trash_person(c, &who, person).await)
    }

    async fn trash_organization(
        &self,
        tx: &mut (dyn Any + Send),
        organization: &OrganizationUpsert,
    ) -> Result<wrapt_directory_api::TrashOutcome, DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.trash_organization($1, $2)",
                Json(organization)
            );
        }
        scoped!(self, tx, true, |scope, _c, who| trash_organization(
            self.graph.as_ref(),
            scope,
            &who,
            organization
        )
        .await)
    }

    async fn mark_backfill_complete(
        &self,
        tx: &mut (dyn Any + Send),
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.mark_backfill_complete($1)"
            );
        }
        scoped!(self, tx, true, |c, _who| mark_backfill_complete(c).await)
    }

    async fn backfill_needed(&self, tx: &mut (dyn Any + Send)) -> Result<bool, DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.backfill_needed($1)"
            );
        }
        scoped!(self, tx, false, |c, _who| backfill_needed(c).await)
    }

    async fn source_entities_after(
        &self,
        tx: &mut (dyn Any + Send),
        kind: SourceKind,
        after: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<SourceEntity>, DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.source_entities_after($1, $2, $3, $4)",
                kind.as_str(),
                after,
                limit
            );
        }
        scoped!(self, tx, false, |c, who| source_entities_after(
            c, &who, kind, after, limit
        )
        .await)
    }

    async fn upsert_domain_rule(
        &self,
        tx: &mut (dyn Any + Send),
        rule: &DomainRule,
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.upsert_domain_rule($1, $2)",
                Json(rule)
            );
        }
        scoped!(self, tx, true, |c, _who| upsert_domain_rule(c, rule).await)
    }

    async fn delete_domain_rule(
        &self,
        tx: &mut (dyn Any + Send),
        pattern: &str,
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.delete_domain_rule($1, $2)",
                pattern
            );
        }
        scoped!(self, tx, false, |c, _who| delete_domain_rule(c, pattern)
            .await)
    }

    async fn upsert_match_override(
        &self,
        tx: &mut (dyn Any + Send),
        row: &MatchOverride,
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.upsert_match_override($1, $2)",
                Json(row)
            );
        }
        scoped!(self, tx, true, |c, _who| upsert_match_override(c, row)
            .await)
    }

    async fn delete_match_override(
        &self,
        tx: &mut (dyn Any + Send),
        id: Uuid,
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.delete_match_override($1, $2)",
                id
            );
        }
        scoped!(self, tx, false, |c, _who| delete_match_override(c, id)
            .await)
    }

    async fn copy_rules(
        &self,
        tx: &mut (dyn Any + Send),
        rules: &RuleSet,
    ) -> Result<(), DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.copy_rules($1, $2)",
                Json(rules)
            );
        }
        scoped!(self, tx, true, |c, _who| copy_rules(c, rules).await)
    }

    async fn rules_copy_needed(&self, tx: &mut (dyn Any + Send)) -> Result<bool, DirectoryError> {
        if !self.before {
            return call!(
                self,
                tx_of(tx)?,
                "SELECT directory_api_v1.rules_copy_needed($1)"
            );
        }
        scoped!(self, tx, false, |c, _who| rules_copy_needed(c).await)
    }
}

// ---- statements, all run as the Directory's role -------------------------------------------

pub(crate) type Done<T> = Result<T, Fail>;

/// Registers the entity with the graph; the transaction's schema is the Directory's (the scope),
/// so the graph accepts the `P`/`C` prefixes and writes module `directory`.
pub(crate) async fn register(
    graph: &Graph,
    tx: &mut Tx,
    e: &RegisterEntity,
) -> Done<RegisteredEntity> {
    let prefix = match e.kind {
        EntityKind::Person => crate::registration::PERSON_PREFIX,
        EntityKind::Organization => crate::registration::ORGANIZATION_PREFIX,
    };
    let acl = Acl {
        visibility: match e.visibility {
            Visibility::Org => wrapt_graph::Visibility::Org,
            Visibility::Restricted => wrapt_graph::Visibility::Restricted,
        },
        principals: e.acl_principals.clone(),
        data_class: e.data_class,
    };
    let key = graph
        .register_entity_in_project(
            tx,
            NewEntity {
                id: e.id,
                prefix,
                title: e.title.clone(),
                chip_state: e.chip_state.clone(),
                acl,
            },
            e.project_id,
        )
        .await?;
    Ok(RegisteredEntity { key })
}

// ---- events ---------------------------------------------------------------------------------

/// What an event is about: the entity's reference and visibility snapshot.
pub(crate) struct About {
    pub(crate) id: Uuid,
    pub(crate) reference: String,
    pub(crate) version: Option<Version>,
    pub(crate) acl: AclSnapshot,
}

fn snapshot(
    visibility: &str,
    principals: Vec<Uuid>,
    data_class: Option<String>,
    project: Option<Uuid>,
) -> AclSnapshot {
    let mut acl = AclSnapshot::org();
    if visibility == Visibility::Restricted.as_str() {
        acl.visibility = wrapt_events::Visibility::Restricted;
    }
    acl.principals = principals;
    acl.data_class = data_class;
    acl.in_project(project)
}

fn snapshot_of(standard: &StandardColumns, project: Option<Uuid>) -> AclSnapshot {
    snapshot(
        standard.visibility.as_str(),
        standard.acl_principals.clone(),
        standard.data_class.clone(),
        project,
    )
}

/// The draft of `event_type` about `about`. `None` (and a warning) when the reference is not a
/// valid one: a missing event must never fail the write it describes.
pub(crate) fn draft<P: Serialize>(
    event_type: &str,
    about: &About,
    payload: &P,
) -> Option<EventDraft> {
    let Ok(reference) = about.reference.parse::<Ref>() else {
        tracing::warn!(
            event_type,
            "directory: no valid reference for the event subject"
        );
        return None;
    };
    let subject = EventSubject {
        reference,
        id: about.id,
        version: about.version,
    };
    match EventDraft::new(event_type, subject, payload, about.acl.clone()) {
        Ok(draft) => Some(draft),
        Err(error) => {
            tracing::warn!(event_type, %error, "directory: event payload not serialisable");
            None
        }
    }
}

/// The entity an identifier or relation hangs on, as an event subject: a person, an organization
/// or an account. `None` when no row of the three tables has the id.
pub(crate) async fn about(c: &mut PgConnection, id: Uuid) -> Done<Option<About>> {
    let row = sqlx::query(
        "SELECT 'P-' || number AS reference, version, visibility, acl_principals, data_class, \
                project_id FROM directory.person WHERE id = $1 \
         UNION ALL \
         SELECT 'C-' || number, version, visibility, acl_principals, data_class, project_id \
         FROM directory.organization WHERE id = $1 \
         UNION ALL \
         SELECT external_key, NULL::bigint, 'org', '{}'::uuid[], NULL::text, project_id \
         FROM directory.account WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(c)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let version: Option<i64> = row.try_get("version")?;
    Ok(Some(About {
        id,
        reference: row.try_get("reference")?,
        version: version.and_then(|v| Version::try_from(v).ok()),
        acl: snapshot(
            &row.try_get::<String, _>("visibility")?,
            row.try_get("acl_principals")?,
            row.try_get("data_class")?,
            row.try_get("project_id")?,
        ),
    }))
}

/// The event types of one entity kind: created, updated, erased.
const fn kind_events(kind: EntityKind) -> [&'static str; 3] {
    match kind {
        EntityKind::Person => [
            "directory.person.created",
            "directory.person.updated",
            "directory.person.erased",
        ],
        EntityKind::Organization => [
            "directory.organization.created",
            "directory.organization.updated",
            "directory.organization.erased",
        ],
    }
}

/// What one entity upsert changed, for its event.
struct Upserted<'a> {
    kind: EntityKind,
    id: Uuid,
    number: i64,
    version: i64,
    acl: AclSnapshot,
    project: Uuid,
    /// The status the row had; `None` for a new row.
    before: Option<&'a str>,
    status: &'a str,
}

fn upsert_event(who: &Who<'_>, u: Upserted<'_>) {
    let [created, updated, erased] = kind_events(u.kind);
    let prefix = match u.kind {
        EntityKind::Person => "P",
        EntityKind::Organization => "C",
    };
    let about = About {
        id: u.id,
        reference: format!("{prefix}-{}", u.number),
        version: Version::try_from(u.version).ok(),
        acl: u.acl.in_project(Some(u.project)),
    };
    let (id, reference, source_plugin) = (u.id, about.reference.clone(), who.source.to_owned());
    who.push(match u.before {
        None => draft(
            created,
            &about,
            &EntityCreatedV1 {
                id,
                reference,
                number: Some(u.number),
                source_plugin,
            },
        ),
        Some(old) if u.status == "erased" && old != "erased" => draft(
            erased,
            &about,
            &EntityErasedV1 {
                id,
                reference,
                source_plugin,
            },
        ),
        Some(_) => draft(
            updated,
            &about,
            &EntityUpdatedV1 {
                id,
                reference,
                source_plugin,
            },
        ),
    });
}

pub(crate) fn invalid<T>(text: &str) -> Done<T> {
    Err(Fail::Dir(DirectoryError::Invalid(text.to_owned())))
}

/// The plugin whose rules the Directory holds in DR4 (the CRM, the only writer of rules).
pub(crate) const RULE_SOURCE: &str = "crm";

/// The plugin with a trash of its own: a trashed organization it is a source of stands in its
/// trash (the CRM, the only plugin that deletes organizations and restores them).
const TRASH_SOURCE: &str = "crm";

/// The base tables that hold entities, with the table name used in statements.
const ENTITY_TABLES: [&str; 3] = ["person", "organization", "account"];

pub(crate) async fn ensure_open(c: &mut PgConnection) -> Done<()> {
    let fenced: bool =
        sqlx::query_scalar("SELECT purging_since IS NOT NULL FROM directory.purge_fence FOR SHARE")
            .fetch_one(c)
            .await?;
    if fenced {
        return Err(Fail::Dir(DirectoryError::Fenced));
    }
    Ok(())
}

/// Whether the plugin holds one of the entities in its own trash while another plugin keeps it
/// (`organization.trashed_by`): until it restores the organization it says nothing about it, also
/// not that a person works there.
async fn in_own_trash(c: &mut PgConnection, who: &Who<'_>, ids: [Uuid; 2]) -> Done<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM directory.organization WHERE id = ANY($1) \
         AND $2 = ANY(trashed_by) AND NOT ($2 = ANY(sources)))",
    )
    .bind(ids.as_slice())
    .bind(who.source)
    .fetch_one(c)
    .await?)
}

/// Adds the plugin to the `sources` of the entity (it can live in any of the three tables), which
/// it states something about.
pub(crate) async fn add_source(c: &mut PgConnection, who: &Who<'_>, entity: Uuid) -> Done<()> {
    for table in ENTITY_TABLES {
        let added = sqlx::query(AssertSqlSafe(format!(
            "UPDATE directory.{table} SET sources = \
             (SELECT array_agg(DISTINCT s ORDER BY s) FROM unnest(array_append(sources, $2)) s) \
             WHERE id = $1 AND NOT ($2 = ANY(sources))"
        )))
        .bind(entity)
        .bind(who.source)
        .execute(&mut *c)
        .await?
        .rows_affected();
        if added > 0 {
            who.touch(entity);
        }
    }
    Ok(())
}

/// The columns both entity upserts copy from the writer's standard columns, bound from `$4`.
fn bind_standard<'q>(
    q: sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>,
    s: &'q StandardColumns,
) -> sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments> {
    q.bind(s.version)
        .bind(s.visibility.as_str())
        .bind(&s.acl_principals)
        .bind(&s.data_class)
        .bind(s.created_at)
        .bind(s.updated_at)
        .bind(s.created_by)
        .bind(s.updated_by)
        .bind(&s.created_via)
        .bind(&s.updated_via)
        .bind(s.archived_at)
        .bind(s.deleted_at)
}

pub(crate) async fn upsert_person(
    c: &mut PgConnection,
    who: &Who<'_>,
    p: &PersonUpsert,
) -> Done<()> {
    let before: Option<String> = if who.emit {
        sqlx::query_scalar("SELECT status FROM directory.person WHERE id = $1")
            .bind(p.id)
            .fetch_optional(&mut *c)
            .await?
    } else {
        None
    };
    let q = sqlx::query(
        "INSERT INTO directory.person AS t (id, number, project_id, version, visibility, \
         acl_principals, data_class, created_at, updated_at, created_by, updated_by, created_via, \
         updated_via, archived_at, deleted_at, display_name, status, merged_into, sources) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, \
                 ARRAY[$19::text]) \
         ON CONFLICT (id) DO UPDATE SET number = EXCLUDED.number, project_id = EXCLUDED.project_id, \
           version = EXCLUDED.version, visibility = EXCLUDED.visibility, \
           acl_principals = EXCLUDED.acl_principals, data_class = EXCLUDED.data_class, \
           created_at = EXCLUDED.created_at, updated_at = EXCLUDED.updated_at, \
           created_by = EXCLUDED.created_by, updated_by = EXCLUDED.updated_by, \
           created_via = EXCLUDED.created_via, updated_via = EXCLUDED.updated_via, \
           archived_at = EXCLUDED.archived_at, deleted_at = EXCLUDED.deleted_at, \
           display_name = EXCLUDED.display_name, status = EXCLUDED.status, \
           merged_into = EXCLUDED.merged_into, \
           sources = (SELECT array_agg(DISTINCT s ORDER BY s) FROM unnest(array_append(t.sources, $19::text)) s) \
         WHERE (t.number, t.project_id, t.version, t.visibility, t.acl_principals, t.data_class, \
                t.created_at, t.updated_at, t.created_by, t.updated_by, t.created_via, \
                t.updated_via, t.archived_at, t.deleted_at, t.display_name, t.status, t.merged_into) \
               IS DISTINCT FROM \
               (EXCLUDED.number, EXCLUDED.project_id, EXCLUDED.version, EXCLUDED.visibility, \
                EXCLUDED.acl_principals, EXCLUDED.data_class, EXCLUDED.created_at, \
                EXCLUDED.updated_at, EXCLUDED.created_by, EXCLUDED.updated_by, \
                EXCLUDED.created_via, EXCLUDED.updated_via, EXCLUDED.archived_at, \
                EXCLUDED.deleted_at, EXCLUDED.display_name, EXCLUDED.status, EXCLUDED.merged_into) \
            OR NOT ($19::text = ANY(t.sources)) \
         RETURNING 1",
    );
    // The standard columns sit between `project_id` ($3) and `display_name`, in table order.
    let q = bind_standard(q.bind(p.id).bind(p.number).bind(p.project_id), &p.standard);
    let changed = q
        .bind(&p.display_name)
        .bind(p.status.as_str())
        .bind(p.merged_into)
        .bind(who.source)
        .fetch_optional(c)
        .await?;
    if changed.is_some() {
        who.touch(p.id);
    }
    if changed.is_some() && who.emit {
        upsert_event(
            who,
            Upserted {
                kind: EntityKind::Person,
                id: p.id,
                number: p.number,
                version: p.standard.version,
                acl: snapshot_of(&p.standard, None),
                project: p.project_id,
                before: before.as_deref(),
                status: p.status.as_str(),
            },
        );
    }
    Ok(())
}

pub(crate) async fn upsert_organization(
    c: &mut PgConnection,
    who: &Who<'_>,
    o: &OrganizationUpsert,
) -> Done<()> {
    let before: Option<String> = if who.emit {
        sqlx::query_scalar("SELECT status FROM directory.organization WHERE id = $1")
            .bind(o.id)
            .fetch_optional(&mut *c)
            .await?
    } else {
        None
    };
    let q = sqlx::query(
        "INSERT INTO directory.organization AS t (id, number, project_id, version, visibility, \
         acl_principals, data_class, created_at, updated_at, created_by, updated_by, created_via, \
         updated_via, archived_at, deleted_at, name, website, status, merged_into, sources) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, \
                 $19, ARRAY[$20::text]) \
         ON CONFLICT (id) DO UPDATE SET number = EXCLUDED.number, project_id = EXCLUDED.project_id, \
           version = EXCLUDED.version, visibility = EXCLUDED.visibility, \
           acl_principals = EXCLUDED.acl_principals, data_class = EXCLUDED.data_class, \
           created_at = EXCLUDED.created_at, updated_at = EXCLUDED.updated_at, \
           created_by = EXCLUDED.created_by, updated_by = EXCLUDED.updated_by, \
           created_via = EXCLUDED.created_via, updated_via = EXCLUDED.updated_via, \
           archived_at = EXCLUDED.archived_at, deleted_at = EXCLUDED.deleted_at, \
           name = EXCLUDED.name, website = EXCLUDED.website, status = EXCLUDED.status, \
           merged_into = EXCLUDED.merged_into, \
           trashed_by = array_remove(t.trashed_by, $20::text), \
           sources = (SELECT array_agg(DISTINCT s ORDER BY s) FROM unnest(array_append(t.sources, $20::text)) s) \
         WHERE (t.number, t.project_id, t.version, t.visibility, t.acl_principals, t.data_class, \
                t.created_at, t.updated_at, t.created_by, t.updated_by, t.created_via, \
                t.updated_via, t.archived_at, t.deleted_at, t.name, t.website, t.status, t.merged_into) \
               IS DISTINCT FROM \
               (EXCLUDED.number, EXCLUDED.project_id, EXCLUDED.version, EXCLUDED.visibility, \
                EXCLUDED.acl_principals, EXCLUDED.data_class, EXCLUDED.created_at, \
                EXCLUDED.updated_at, EXCLUDED.created_by, EXCLUDED.updated_by, \
                EXCLUDED.created_via, EXCLUDED.updated_via, EXCLUDED.archived_at, \
                EXCLUDED.deleted_at, EXCLUDED.name, EXCLUDED.website, EXCLUDED.status, \
                EXCLUDED.merged_into) \
            OR NOT ($20::text = ANY(t.sources)) \
         RETURNING 1",
    );
    let q = bind_standard(q.bind(o.id).bind(o.number).bind(o.project_id), &o.standard);
    let changed = q
        .bind(&o.name)
        .bind(&o.website)
        .bind(o.status.as_str())
        .bind(o.merged_into)
        .bind(who.source)
        .fetch_optional(c)
        .await?;
    if changed.is_some() {
        who.touch(o.id);
    }
    if changed.is_some() && who.emit {
        upsert_event(
            who,
            Upserted {
                kind: EntityKind::Organization,
                id: o.id,
                number: o.number,
                version: o.standard.version,
                acl: snapshot_of(&o.standard, None),
                project: o.project_id,
                before: before.as_deref(),
                status: o.status.as_str(),
            },
        );
    }
    Ok(())
}

async fn upsert_account(c: &mut PgConnection, who: &Who<'_>, a: &AccountUpsert) -> Done<Uuid> {
    if a.namespace.is_empty() || a.account_id.is_empty() {
        return invalid("an account needs a namespace and an id");
    }
    let key = format!("{}:{}", a.namespace, a.account_id);
    let inserted = sqlx::query(
        "INSERT INTO directory.account (id, project_id, namespace, external_key, name, sources) \
         VALUES ($1, $2, $3, $4, $5, ARRAY[$6::text]) ON CONFLICT (external_key) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(a.project_id)
    .bind(&a.namespace)
    .bind(&key)
    .bind(&a.name)
    .bind(who.source)
    .execute(&mut *c)
    .await?
    .rows_affected()
        == 1;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM directory.account WHERE external_key = $1")
        .bind(&key)
        .fetch_one(&mut *c)
        .await?;
    let changed = sqlx::query(
        "UPDATE directory.account SET project_id = $2, name = $3, updated_at = now(), \
         sources = (SELECT array_agg(DISTINCT s ORDER BY s) FROM unnest(array_append(sources, $4::text)) s) \
         WHERE id = $1 AND ((project_id, name) IS DISTINCT FROM ($2, $3) OR NOT ($4::text = ANY(sources)))",
    )
    .bind(id)
    .bind(a.project_id)
    .bind(&a.name)
    .bind(who.source)
    .execute(&mut *c)
    .await?
    .rows_affected()
        > 0;
    if who.emit && (inserted || changed) {
        let about = About {
            id,
            reference: key.clone(),
            version: None,
            acl: snapshot("org", Vec::new(), None, a.project_id),
        };
        let source_plugin = who.source.to_owned();
        who.push(if inserted {
            draft(
                "directory.account.created",
                &about,
                &EntityCreatedV1 {
                    id,
                    reference: key,
                    number: None,
                    source_plugin,
                },
            )
        } else {
            draft(
                "directory.account.updated",
                &about,
                &EntityUpdatedV1 {
                    id,
                    reference: key,
                    source_plugin,
                },
            )
        });
    }
    Ok(id)
}

/// Which assertion table a call touches.
#[derive(Clone, Copy)]
pub(crate) enum Subject {
    Identifier,
    Relation,
}

impl Subject {
    pub(crate) const fn table(self) -> &'static str {
        match self {
            Self::Identifier => "identifier_assertion",
            Self::Relation => "relation_assertion",
        }
    }
    pub(crate) const fn column(self) -> &'static str {
        match self {
            Self::Identifier => "identifier_id",
            Self::Relation => "relation_id",
        }
    }
}

/// The fields of an assertion row that callers choose.
pub(crate) struct Claim<'a> {
    pub(crate) project: Uuid,
    pub(crate) method: &'a str,
    pub(crate) confidence: Option<f32>,
    pub(crate) evidence: &'a serde_json::Value,
    pub(crate) data_class: &'a Option<String>,
    pub(crate) valid_from: Option<wrapt_core::time::Timestamp>,
}

/// What [`support`] did to the plugin's assertion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Support {
    /// The plugin had no current one.
    New,
    /// It has another data class now.
    Reclassed,
    /// It says what it said, perhaps with other evidence.
    Same,
}

/// Adds or refreshes this plugin's current assertion of a subject. A manual assertion is never
/// replaced by an automatic one; manual replaces automatic.
pub(crate) async fn support(
    c: &mut PgConnection,
    who: &Who<'_>,
    kind: Subject,
    subject: Uuid,
    claim: &Claim<'_>,
) -> Done<Support> {
    let (table, column) = (kind.table(), kind.column());
    let existing: Option<(Uuid, String, Option<String>)> = sqlx::query_as(AssertSqlSafe(format!(
        "SELECT id, method, data_class FROM directory.{table} \
         WHERE {column} = $1 AND source_plugin = $2 AND valid_to IS NULL FOR UPDATE"
    )))
    .bind(subject)
    .bind(who.source)
    .fetch_optional(&mut *c)
    .await?;
    match existing {
        None => {
            sqlx::query(AssertSqlSafe(format!(
                "INSERT INTO directory.{table} (id, {column}, project_id, source_plugin, method, \
                 confidence, evidence, asserted_by, data_class, valid_from) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, COALESCE($10, now()))"
            )))
            .bind(Uuid::now_v7())
            .bind(subject)
            .bind(claim.project)
            .bind(who.source)
            .bind(claim.method)
            .bind(claim.confidence)
            .bind(claim.evidence)
            .bind(who.actor)
            .bind(claim.data_class)
            .bind(claim.valid_from)
            .execute(c)
            .await?;
            Ok(Support::New)
        }
        Some((_, current, _)) if current == "manual" && claim.method != "manual" => {
            Ok(Support::Same)
        }
        Some((id, _, class)) => {
            sqlx::query(AssertSqlSafe(format!(
                "UPDATE directory.{table} SET method = $2, confidence = $3, evidence = $4, \
                 asserted_by = $5, data_class = $6 WHERE id = $1 AND \
                 (method, confidence, evidence, asserted_by, data_class) IS DISTINCT FROM \
                 ($2, $3::real, $4::jsonb, $5::uuid, $6::text)"
            )))
            .bind(id)
            .bind(claim.method)
            .bind(claim.confidence)
            .bind(claim.evidence)
            .bind(who.actor)
            .bind(claim.data_class)
            .execute(c)
            .await?;
            Ok(if class == *claim.data_class {
                Support::Same
            } else {
                Support::Reclassed
            })
        }
    }
}

/// Closes this plugin's current assertion of the subject and returns whether it had one and how
/// many current assertions (of any plugin) remain.
pub(crate) async fn withdraw(
    c: &mut PgConnection,
    who: &Who<'_>,
    kind: Subject,
    subject: Uuid,
) -> Done<(bool, i64)> {
    let (table, column) = (kind.table(), kind.column());
    let had = sqlx::query(AssertSqlSafe(format!(
        "UPDATE directory.{table} SET valid_to = now() \
         WHERE {column} = $1 AND source_plugin = $2 AND valid_to IS NULL"
    )))
    .bind(subject)
    .bind(who.source)
    .execute(&mut *c)
    .await?
    .rows_affected()
        > 0;
    let left = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM directory.{table} WHERE {column} = $1 AND valid_to IS NULL"
    )))
    .bind(subject)
    .fetch_one(c)
    .await?;
    Ok((had, left))
}

pub(crate) async fn assert_identifier(
    c: &mut PgConnection,
    who: &Who<'_>,
    a: &AssertIdentifier,
) -> Done<AssertOutcome> {
    if a.value.is_empty() || a.value.chars().count() > 500 {
        return invalid("an identifier value is 1 to 500 characters");
    }
    let owner: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, entity_id FROM directory.identifier \
         WHERE project_id = $1 AND kind = $2 AND value_norm = $3 AND valid_to IS NULL FOR UPDATE",
    )
    .bind(a.project_id)
    .bind(a.kind.as_str())
    .bind(&a.value)
    .fetch_optional(&mut *c)
    .await?;
    let claim = Claim {
        project: a.project_id,
        method: a.method.as_str(),
        confidence: a.confidence,
        evidence: &a.evidence,
        data_class: &a.data_class,
        valid_from: None,
    };
    let outcome = match owner {
        Some((id, entity)) if entity != a.entity_id => {
            // The value belongs to another entity: it stays there. The decision names the
            // identifier row, never the value.
            sqlx::query(
                "INSERT INTO directory.decision (id, project_id, subject_kind, subject_key, caller, \
                 caller_ref, result_ref, rule) VALUES ($1, $2, $3, $4, $5, $6, $7, 'identifier_conflict')",
            )
            .bind(Uuid::now_v7())
            .bind(a.project_id)
            .bind(a.kind.as_str())
            .bind(id.to_string())
            .bind(who.source)
            .bind(a.entity_id.to_string())
            .bind(entity.to_string())
            .execute(&mut *c)
            .await?;
            return Ok(AssertOutcome::Conflict { owner: entity });
        }
        Some((id, _)) => {
            sqlx::query(
                "UPDATE directory.identifier SET is_primary = $2, match_key = $3 \
                 WHERE id = $1 AND (is_primary, match_key) IS DISTINCT FROM ($2, $3::text)",
            )
            .bind(id)
            .bind(a.is_primary)
            .bind(&a.match_key)
            .execute(&mut *c)
            .await?;
            let said = support(c, who, Subject::Identifier, id, &claim).await?;
            if said != Support::Same {
                who.restated(a.entity_id);
            }
            if said == Support::New {
                identifier_asserted(
                    c,
                    who,
                    a.entity_id,
                    a.kind.as_str(),
                    claim.method,
                    id,
                    "supported",
                )
                .await?;
            }
            AssertOutcome::Supported
        }
        None => {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO directory.identifier (id, project_id, kind, value_norm, match_key, \
                 entity_id, is_primary) VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(id)
            .bind(a.project_id)
            .bind(a.kind.as_str())
            .bind(&a.value)
            .bind(&a.match_key)
            .bind(a.entity_id)
            .bind(a.is_primary)
            .execute(&mut *c)
            .await?;
            support(c, who, Subject::Identifier, id, &claim).await?;
            who.restated(a.entity_id);
            identifier_asserted(
                c,
                who,
                a.entity_id,
                a.kind.as_str(),
                claim.method,
                id,
                "added",
            )
            .await?;
            AssertOutcome::Added
        }
    };
    add_source(c, who, a.entity_id).await?;
    Ok(outcome)
}

/// `directory.identifier.asserted` for an assertion the call added.
pub(crate) async fn identifier_asserted(
    c: &mut PgConnection,
    who: &Who<'_>,
    entity: Uuid,
    kind: &str,
    method: &str,
    id: Uuid,
    outcome: &str,
) -> Done<()> {
    if !who.emit {
        return Ok(());
    }
    if let Some(about) = about(c, entity).await? {
        who.push(draft(
            "directory.identifier.asserted",
            &about,
            &IdentifierAssertedV1 {
                identifier_id: id,
                entity_id: entity,
                entity_ref: about.reference.clone(),
                kind: kind.to_owned(),
                source_plugin: who.source.to_owned(),
                method: method.to_owned(),
                outcome: outcome.to_owned(),
            },
        ));
    }
    Ok(())
}

/// `directory.identifier.retracted`; `closed` when no plugin asserts the value any more.
pub(crate) async fn identifier_retracted(
    c: &mut PgConnection,
    who: &Who<'_>,
    entity: Uuid,
    kind: &str,
    id: Uuid,
    closed: bool,
) -> Done<()> {
    if !who.emit {
        return Ok(());
    }
    if let Some(about) = about(c, entity).await? {
        who.push(draft(
            "directory.identifier.retracted",
            &about,
            &IdentifierRetractedV1 {
                identifier_id: id,
                entity_id: entity,
                entity_ref: about.reference.clone(),
                kind: kind.to_owned(),
                source_plugin: who.source.to_owned(),
                closed,
            },
        ));
    }
    Ok(())
}

async fn retract_identifier(
    c: &mut PgConnection,
    who: &Who<'_>,
    r: &RetractIdentifier,
) -> Done<()> {
    let owner: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, entity_id FROM directory.identifier \
         WHERE project_id = $1 AND kind = $2 AND value_norm = $3 AND valid_to IS NULL FOR UPDATE",
    )
    .bind(r.project_id)
    .bind(r.kind.as_str())
    .bind(&r.value)
    .fetch_optional(&mut *c)
    .await?;
    let Some((id, entity)) = owner else {
        return Ok(());
    };
    let (had, left) = withdraw(c, who, Subject::Identifier, id).await?;
    if left == 0 {
        sqlx::query("UPDATE directory.identifier SET valid_to = now() WHERE id = $1")
            .bind(id)
            .execute(&mut *c)
            .await?;
    }
    if had {
        who.restated(entity);
        identifier_retracted(c, who, entity, r.kind.as_str(), id, left == 0).await?;
    }
    Ok(())
}

pub(crate) async fn assert_relation(
    c: &mut PgConnection,
    who: &Who<'_>,
    a: &AssertRelation,
) -> Done<()> {
    if in_own_trash(c, who, [a.from_id, a.to_id]).await? {
        return Ok(());
    }
    let existing: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM directory.relation WHERE project_id = $1 AND kind = $2 AND from_id = $3 \
         AND to_id = $4 AND valid_to IS NULL FOR UPDATE",
    )
    .bind(a.project_id)
    .bind(a.kind.as_str())
    .bind(a.from_id)
    .bind(a.to_id)
    .fetch_optional(&mut *c)
    .await?;
    let id = if let Some(id) = existing {
        id
    } else {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO directory.relation (id, project_id, kind, from_id, to_id, valid_from) \
             VALUES ($1, $2, $3, $4, $5, COALESCE($6, now()))",
        )
        .bind(id)
        .bind(a.project_id)
        .bind(a.kind.as_str())
        .bind(a.from_id)
        .bind(a.to_id)
        .bind(a.valid_from)
        .execute(&mut *c)
        .await?;
        id
    };
    let claim = Claim {
        project: a.project_id,
        method: a.method.as_str(),
        confidence: a.confidence,
        evidence: &a.evidence,
        data_class: &a.data_class,
        valid_from: a.valid_from,
    };
    let said = support(c, who, Subject::Relation, id, &claim).await?;
    if said != Support::Same {
        who.restated(a.from_id);
        who.restated(a.to_id);
    }
    if said == Support::New
        && who.emit
        && let Some(about) = about(c, a.from_id).await?
    {
        who.push_about(
            draft(
                "directory.relation.asserted",
                &about,
                &RelationAssertedV1 {
                    relation_id: id,
                    kind: a.kind.as_str().to_owned(),
                    from_id: a.from_id,
                    to_id: a.to_id,
                    source_plugin: who.source.to_owned(),
                    method: a.method.as_str().to_owned(),
                },
            ),
            [a.from_id, a.to_id],
        );
    }
    add_source(c, who, a.from_id).await?;
    add_source(c, who, a.to_id).await
}

async fn retract_relation(c: &mut PgConnection, who: &Who<'_>, r: &RetractRelation) -> Done<()> {
    let existing: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM directory.relation WHERE project_id = $1 AND kind = $2 AND from_id = $3 \
         AND to_id = $4 AND valid_to IS NULL FOR UPDATE",
    )
    .bind(r.project_id)
    .bind(r.kind.as_str())
    .bind(r.from_id)
    .bind(r.to_id)
    .fetch_optional(&mut *c)
    .await?;
    let Some(id) = existing else { return Ok(()) };
    let (had, left) = withdraw(c, who, Subject::Relation, id).await?;
    if had {
        who.restated(r.from_id);
        who.restated(r.to_id);
    }
    if left == 0 {
        sqlx::query("UPDATE directory.relation SET valid_to = COALESCE($2, now()) WHERE id = $1")
            .bind(id)
            .bind(r.valid_to)
            .execute(&mut *c)
            .await?;
    }
    if had
        && who.emit
        && let Some(about) = about(c, r.from_id).await?
    {
        who.push_about(
            draft(
                "directory.relation.retracted",
                &about,
                &RelationRetractedV1 {
                    relation_id: id,
                    kind: r.kind.as_str().to_owned(),
                    from_id: r.from_id,
                    to_id: r.to_id,
                    source_plugin: who.source.to_owned(),
                    closed: left == 0,
                },
            ),
            [r.from_id, r.to_id],
        );
    }
    Ok(())
}

/// A relation that ended before the Directory heard of it: one closed relation with this
/// plugin's closed assertion, unless any relation between the two entities exists.
async fn record_closed_relation(
    c: &mut PgConnection,
    who: &Who<'_>,
    a: &AssertRelation,
    ended: Timestamp,
) -> Done<()> {
    let known: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM directory.relation WHERE project_id = $1 AND kind = $2 \
         AND from_id = $3 AND to_id = $4)",
    )
    .bind(a.project_id)
    .bind(a.kind.as_str())
    .bind(a.from_id)
    .bind(a.to_id)
    .fetch_one(&mut *c)
    .await?;
    if known {
        return Ok(());
    }
    let id = Uuid::now_v7();
    let began = a.valid_from.map_or(ended, |t| t.min(ended));
    sqlx::query(
        "INSERT INTO directory.relation (id, project_id, kind, from_id, to_id, valid_from, valid_to) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(id)
    .bind(a.project_id)
    .bind(a.kind.as_str())
    .bind(a.from_id)
    .bind(a.to_id)
    .bind(began)
    .bind(ended)
    .execute(&mut *c)
    .await?;
    sqlx::query(
        "INSERT INTO directory.relation_assertion (id, relation_id, project_id, source_plugin, \
         method, confidence, evidence, asserted_by, data_class, valid_from, valid_to) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(a.project_id)
    .bind(who.source)
    .bind(a.method.as_str())
    .bind(a.confidence)
    .bind(&a.evidence)
    .bind(who.actor)
    .bind(&a.data_class)
    .bind(began)
    .bind(ended)
    .execute(&mut *c)
    .await?;
    add_source(c, who, a.from_id).await?;
    add_source(c, who, a.to_id).await
}

async fn sync_identifiers(
    c: &mut PgConnection,
    who: &Who<'_>,
    entity: Uuid,
    kind: IdentifierKind,
    values: &[AssertIdentifier],
) -> Done<()> {
    if values
        .iter()
        .any(|v| v.entity_id != entity || v.kind != kind)
    {
        return invalid("every synced value names the same entity and kind");
    }
    for v in values {
        assert_identifier(c, who, v).await?;
    }
    let keep: Vec<&str> = values.iter().map(|v| v.value.as_str()).collect();
    let stale: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT i.id, i.project_id, i.value_norm FROM directory.identifier i \
         JOIN directory.identifier_assertion a ON a.identifier_id = i.id AND a.valid_to IS NULL \
         WHERE i.entity_id = $1 AND i.kind = $2 AND i.valid_to IS NULL AND a.source_plugin = $3 \
           AND NOT (i.value_norm = ANY($4))",
    )
    .bind(entity)
    .bind(kind.as_str())
    .bind(who.source)
    .bind(&keep)
    .fetch_all(&mut *c)
    .await?;
    for (_, project_id, value) in stale {
        retract_identifier(
            c,
            who,
            &RetractIdentifier {
                project_id,
                kind,
                value,
            },
        )
        .await?;
    }
    Ok(())
}

async fn sync_relations(
    c: &mut PgConnection,
    who: &Who<'_>,
    from: Uuid,
    kind: RelationKind,
    targets: &[AssertRelation],
) -> Done<()> {
    if targets.iter().any(|t| t.from_id != from || t.kind != kind) {
        return invalid("every synced relation names the same source entity and kind");
    }
    for t in targets {
        assert_relation(c, who, t).await?;
    }
    let keep: Vec<Uuid> = targets.iter().map(|t| t.to_id).collect();
    let stale: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT r.project_id, r.to_id FROM directory.relation r \
         JOIN directory.relation_assertion a ON a.relation_id = r.id AND a.valid_to IS NULL \
         WHERE r.from_id = $1 AND r.kind = $2 AND r.valid_to IS NULL AND a.source_plugin = $3 \
           AND NOT (r.to_id = ANY($4))",
    )
    .bind(from)
    .bind(kind.as_str())
    .bind(who.source)
    .bind(&keep)
    .fetch_all(&mut *c)
    .await?;
    for (project_id, to_id) in stale {
        let r = RetractRelation {
            project_id,
            kind,
            from_id: from,
            to_id,
            valid_to: None,
        };
        retract_relation(c, who, &r).await?;
    }
    Ok(())
}

/// Records the merge and nothing else: the entities' status and redirects come from their own
/// snapshots (`upsert_person` / `upsert_organization`), so replaying merge history can never
/// move a current redirect (a chain A to B, then B to C, leaves A pointing at C).
async fn mirror_merge(c: &mut PgConnection, _who: &Who<'_>, m: &MergeMirror) -> Done<()> {
    // ADR-0126 section 8: a merge can be undone for 90 days (the undo itself is a later phase).
    sqlx::query(
        "INSERT INTO directory.merge_record (id, project_id, entity, from_id, into_id, snapshot, \
         moved, choices, actor, at, undo_until) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, COALESCE($11, now() + interval '90 days')) \
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(m.id)
    .bind(m.project_id)
    .bind(match m.entity {
        EntityKind::Person => "person",
        EntityKind::Organization => "organization",
    })
    .bind(m.from_id)
    .bind(m.into_id)
    .bind(&m.snapshot)
    .bind(&m.moved)
    .bind(&m.choices)
    .bind(m.actor)
    .bind(m.at)
    .bind(m.undo_until)
    .execute(c)
    .await?;
    Ok(())
}

/// Values go; the row stays as a marker (ADR-0126 section 10). Idempotent.
async fn mark_erased(c: &mut PgConnection, who: &Who<'_>, entity: Uuid) -> Done<()> {
    let changed = erase_values(c, entity).await?;
    if changed
        && who.emit
        && let Some(about) = about(c, entity).await?
    {
        let kind = if about.reference.starts_with("C-") {
            "directory.organization.erased"
        } else {
            "directory.person.erased"
        };
        who.push(draft(
            kind,
            &about,
            &EntityErasedV1 {
                id: entity,
                reference: about.reference.clone(),
                source_plugin: who.source.to_owned(),
            },
        ));
    }
    Ok(())
}

/// The erasure itself, for the callers that are not a delegated writer too (the privacy handler
/// runs it in the Directory's own transaction). Plain statements, so a failure is a database one.
/// Returns whether a person or organization row changed (the writer emits the `erased` event only
/// then; the privacy handler runs outside the delegated scope and never emits).
pub(crate) async fn erase_values(c: &mut PgConnection, entity: Uuid) -> Result<bool, sqlx::Error> {
    let person = sqlx::query(
        "UPDATE directory.person SET status = 'erased', display_name = NULL \
         WHERE id = $1 AND (status <> 'erased' OR display_name IS NOT NULL)",
    )
    .bind(entity)
    .execute(&mut *c)
    .await?
    .rows_affected();
    let organization = sqlx::query(
        "UPDATE directory.organization SET status = 'erased', name = '[erased]', website = NULL \
         WHERE id = $1 AND (status <> 'erased' OR name <> '[erased]' OR website IS NOT NULL)",
    )
    .bind(entity)
    .execute(&mut *c)
    .await?
    .rows_affected();
    sqlx::query("DELETE FROM directory.identifier WHERE entity_id = $1")
        .bind(entity)
        .execute(&mut *c)
        .await?;
    sqlx::query("DELETE FROM directory.attribute WHERE entity_id = $1")
        .bind(entity)
        .execute(&mut *c)
        .await?;
    // A merge snapshot holds both rows' values.
    sqlx::query(
        "UPDATE directory.merge_record SET snapshot = '{\"redacted\": true}', moved = '{}', \
         choices = '{}' WHERE (from_id = $1 OR into_id = $1) AND snapshot <> '{\"redacted\": true}'",
    )
    .bind(entity)
    .execute(c)
    .await?;
    Ok(person + organization > 0)
}

/// Removes the rows that hang on entities that no longer exist. Returns the entities at the other
/// end of their relations, about which less is stated now.
pub(crate) async fn delete_entity_rows(c: &mut PgConnection, ids: &[Uuid]) -> Done<Vec<Uuid>> {
    let ends: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "DELETE FROM directory.relation WHERE from_id = ANY($1) OR to_id = ANY($1) \
         RETURNING from_id, to_id",
    )
    .bind(ids)
    .fetch_all(&mut *c)
    .await?;
    let mut others: Vec<Uuid> = ends
        .into_iter()
        .flat_map(|(from, to)| [from, to])
        .filter(|id| !ids.contains(id))
        .collect();
    others.sort_unstable();
    others.dedup();
    for sql in [
        "DELETE FROM directory.identifier WHERE entity_id = ANY($1)",
        "DELETE FROM directory.attribute WHERE entity_id = ANY($1)",
        "DELETE FROM directory.merge_record WHERE from_id = ANY($1) OR into_id = ANY($1)",
    ] {
        sqlx::query(sql).bind(ids).execute(&mut *c).await?;
    }
    for table in ["person", "organization"] {
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE directory.{table} SET merged_into = NULL WHERE merged_into = ANY($1)"
        )))
        .bind(ids)
        .execute(&mut *c)
        .await?;
    }
    for table in ENTITY_TABLES {
        sqlx::query(AssertSqlSafe(format!(
            "DELETE FROM directory.{table} WHERE id = ANY($1)"
        )))
        .bind(ids)
        .execute(&mut *c)
        .await?;
    }
    Ok(others)
}

/// Closes owner rows whose last current assertion is gone.
async fn close_unsupported(c: &mut PgConnection) -> Done<()> {
    sqlx::query(
        "UPDATE directory.identifier i SET valid_to = now() WHERE i.valid_to IS NULL AND NOT EXISTS \
         (SELECT 1 FROM directory.identifier_assertion a WHERE a.identifier_id = i.id AND a.valid_to IS NULL)",
    )
    .execute(&mut *c)
    .await?;
    sqlx::query(
        "UPDATE directory.relation r SET valid_to = now() WHERE r.valid_to IS NULL AND NOT EXISTS \
         (SELECT 1 FROM directory.relation_assertion a WHERE a.relation_id = r.id AND a.valid_to IS NULL)",
    )
    .execute(c)
    .await?;
    Ok(())
}

async fn purge_entity(graph: Option<&Graph>, tx: &mut Tx, who: &Who<'_>, entity: Uuid) -> Done<()> {
    let c: &mut PgConnection = tx;
    who.touch(entity);
    // The plugin's own trash is over as well.
    sqlx::query(
        "UPDATE directory.organization SET trashed_by = array_remove(trashed_by, $2) \
         WHERE id = $1 AND $2 = ANY(trashed_by)",
    )
    .bind(entity)
    .bind(who.source)
    .execute(&mut *c)
    .await?;
    sqlx::query(
        "UPDATE directory.identifier_assertion a SET valid_to = now() FROM directory.identifier i \
         WHERE a.identifier_id = i.id AND i.entity_id = $1 AND a.source_plugin = $2 AND a.valid_to IS NULL",
    )
    .bind(entity)
    .bind(who.source)
    .execute(&mut *c)
    .await?;
    let ends: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "UPDATE directory.relation_assertion a SET valid_to = now() FROM directory.relation r \
         WHERE a.relation_id = r.id AND (r.from_id = $1 OR r.to_id = $1) AND a.source_plugin = $2 \
           AND a.valid_to IS NULL RETURNING r.from_id, r.to_id",
    )
    .bind(entity)
    .bind(who.source)
    .fetch_all(&mut *c)
    .await?;
    for (from, to) in ends {
        who.restated(from);
        who.restated(to);
    }
    close_unsupported(c).await?;
    let mut gone = false;
    for table in ENTITY_TABLES {
        let left: Option<i32> = sqlx::query_scalar(AssertSqlSafe(format!(
            "UPDATE directory.{table} SET sources = array_remove(sources, $2) \
             WHERE id = $1 RETURNING cardinality(sources)"
        )))
        .bind(entity)
        .bind(who.source)
        .fetch_optional(&mut *c)
        .await?;
        gone |= left == Some(0);
    }
    if gone {
        for other in delete_entity_rows(c, &[entity]).await? {
            who.touch(other);
        }
        return Ok(());
    }
    revive(graph, tx, who, entity).await
}

/// Deletes what the caller asserted (see [`DirectoryWrites::purge_source`]). An entity left with no
/// source goes with its rows: its graph entity is deleted and purged in the Directory's scope
/// and the unadopted legacy CRM rows the Directory wrote for it are deleted too (the CRM's own
/// rows, which carry another origin, are never touched).
pub(crate) async fn purge_source(graph: Option<&Graph>, tx: &mut Tx, who: &Who<'_>) -> Done<()> {
    let c: &mut PgConnection = tx;
    // The switches go first: this waits for the creations that read one as on, so the rows below
    // are all there are, and a creation that starts later finds its source off.
    crate::creation::forget_plugin(&mut *c, who.source).await?;
    for sql in [
        "DELETE FROM directory.identifier_assertion WHERE source_plugin = $1",
        "DELETE FROM directory.relation_assertion WHERE source_plugin = $1",
        "DELETE FROM directory.attribute WHERE source_plugin = $1",
        "DELETE FROM directory.decision WHERE caller = $1",
    ] {
        sqlx::query(sql).bind(who.source).execute(&mut *c).await?;
    }
    close_unsupported(c).await?;
    if who.source == RULE_SOURCE {
        // The match overrides were hand-made in this plugin and can name addresses: they go
        // with its other rows. The domain rules stay: they classify domains (free mail,
        // disposable, internal, ignored), hold no personal data and are the resolution rules of
        // every creator, so a Web form lead from a disposable domain still creates no person.
        // The marker is cleared, so a CRM installed again copies its rules again (the copy makes
        // the rule tables exactly the CRM's set, `copy_rules`).
        for sql in [
            "DELETE FROM directory.match_override",
            "UPDATE directory.sync_state SET rules_copied_at = NULL",
        ] {
            sqlx::query(sql).execute(&mut *c).await?;
        }
    }
    // Owner rows with no assertion at all (current or past) have nothing left to explain them.
    sqlx::query(
        "DELETE FROM directory.identifier i WHERE NOT EXISTS \
         (SELECT 1 FROM directory.identifier_assertion a WHERE a.identifier_id = i.id)",
    )
    .execute(&mut *c)
    .await?;
    sqlx::query(
        "DELETE FROM directory.relation r WHERE NOT EXISTS \
         (SELECT 1 FROM directory.relation_assertion a WHERE a.relation_id = r.id)",
    )
    .execute(&mut *c)
    .await?;
    // The undo data of merges keeps the sources the rows held before the merge: the plugin's
    // ownership is removed from it too, so an undo cannot bring it back (a merged-away row's
    // own `sources` is cleared by the survival rule below like any other row's).
    scrub_merge_records(&mut *c, who.source).await?;
    // The survival rule: `DirectoryReads::purge_counts` reads the same predicate ahead (an entity
    // whose `sources` is empty once `array_remove(sources, source)` is applied is deleted).
    let mut gone: Vec<Uuid> = Vec::new();
    // The plugin's own trash goes with it: an organization it held there and nobody asserts has
    // nothing left.
    let mut held: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE directory.organization SET trashed_by = array_remove(trashed_by, $1) \
         WHERE $1 = ANY(trashed_by) RETURNING id",
    )
    .bind(who.source)
    .fetch_all(&mut *c)
    .await?;
    gone.extend(
        sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM directory.organization WHERE id = ANY($1) AND sources = '{}'",
        )
        .bind(&held)
        .fetch_all(&mut *c)
        .await?,
    );
    // An organization only this plugin asserts, while another one holds it in its trash, goes to
    // that trash: the state it would have had without this plugin, restorable as long.
    let handed: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE directory.organization SET status = 'trashed', deleted_at = now(), \
           updated_at = now(), sources = trashed_by, trashed_by = '{}' \
         WHERE sources = ARRAY[$1::text] AND trashed_by <> '{}' \
           AND status IN ('active', 'hidden') RETURNING id",
    )
    .bind(who.source)
    .fetch_all(&mut *c)
    .await?;
    for table in ENTITY_TABLES {
        let rows = sqlx::query(AssertSqlSafe(format!(
            "UPDATE directory.{table} SET sources = array_remove(sources, $1) \
             WHERE $1 = ANY(sources) RETURNING id, cardinality(sources) AS left_over"
        )))
        .bind(who.source)
        .fetch_all(&mut *c)
        .await?;
        for row in rows {
            let id = row.try_get("id")?;
            who.touch(id);
            if row.try_get::<i32, _>("left_over")? == 0 {
                gone.push(id);
            } else {
                held.push(id);
            }
        }
    }
    for id in &handed {
        who.touch(*id);
    }
    if let Some(graph) = graph {
        for id in &handed {
            settled(graph.delete(tx, *id).await)?;
        }
        for id in &gone {
            // Deleted goes to purged; an entity that is already purged, erased or has no graph row
            // has nothing left to take (a second purge, or the CRM's own step).
            settled(graph.delete(tx, *id).await)?;
            settled(graph.purge(tx, *id).await)?;
        }
    }
    // What stands in the trash although another plugin asserts it comes back for that plugin.
    let trashed: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM directory.organization WHERE id = ANY($1) AND status = 'trashed' ORDER BY id",
    )
    .bind(&held)
    .fetch_all(&mut **tx)
    .await?;
    for id in trashed {
        revive(graph, tx, who, id).await?;
    }
    if !gone.is_empty() {
        let c: &mut PgConnection = tx;
        crate::legacy::delete_unadopted(c, &gone).await?;
        for other in delete_entity_rows(c, &gone).await? {
            who.touch(other);
        }
    }
    Ok(())
}

/// Removes `source` from the sources the merge records keep for an undo: the two rows' sources in
/// `snapshot` and `moved.into_sources_before`. A record an erasure emptied has none of them.
async fn scrub_merge_records(c: &mut PgConnection, source: &str) -> Done<()> {
    let rows = sqlx::query(
        "SELECT id, snapshot, moved FROM directory.merge_record \
         WHERE snapshot::text LIKE '%' || $1 || '%' OR moved::text LIKE '%' || $1 || '%' \
         FOR UPDATE",
    )
    .bind(source)
    .fetch_all(&mut *c)
    .await?;
    for row in rows {
        let id: Uuid = row.try_get("id")?;
        let mut snapshot: serde_json::Value = row.try_get("snapshot")?;
        let mut moved: serde_json::Value = row.try_get("moved")?;
        let drop_source = |doc: &mut serde_json::Value, path: &str| {
            if let Some(items) = doc.pointer_mut(path).and_then(|v| v.as_array_mut()) {
                let before = items.len();
                items.retain(|v| v.as_str() != Some(source));
                return items.len() != before;
            }
            false
        };
        let mut touched = drop_source(&mut snapshot, "/from/entity/sources");
        touched |= drop_source(&mut snapshot, "/into/entity/sources");
        touched |= drop_source(&mut moved, "/into_sources_before");
        if touched {
            sqlx::query(
                "UPDATE directory.merge_record SET snapshot = $2, moved = $3 WHERE id = $1",
            )
            .bind(id)
            .bind(&snapshot)
            .bind(&moved)
            .execute(&mut *c)
            .await?;
        }
    }
    Ok(())
}

/// The ids among `ids` that a person, organization or account row still holds.
async fn present_entities(c: &mut PgConnection, ids: &[Uuid]) -> Done<Vec<Uuid>> {
    let present = sqlx::query_scalar(
        "SELECT id FROM directory.person WHERE id = ANY($1) \
         UNION SELECT id FROM directory.organization WHERE id = ANY($1) \
         UNION SELECT id FROM directory.account WHERE id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(c)
    .await?;
    Ok(present)
}

/// A plugin deleted a person (see [`DirectoryWrites::trash_person`]).
async fn trash_person(
    c: &mut PgConnection,
    who: &Who<'_>,
    p: &PersonUpsert,
) -> Done<wrapt_directory_api::TrashOutcome> {
    use wrapt_directory_api::TrashOutcome;
    let held: Option<Vec<String>> =
        sqlx::query_scalar("SELECT sources FROM directory.person WHERE id = $1 FOR UPDATE")
            .bind(p.id)
            .fetch_optional(&mut *c)
            .await?;
    // Whatever another plugin asserts holds the person, also an identifier or a field it added.
    let others = held.map_or(0, |sources| {
        sources.iter().filter(|s| s.as_str() != who.source).count()
    });
    if others == 0 {
        // Nobody else asserts the person (or the Directory has no row yet): the row is trashed
        // with this plugin as its source and keeps its assertions until the trash rule purges it.
        upsert_person(c, who, p).await?;
        return Ok(TrashOutcome::Trashed);
    }
    // Another plugin asserts the person: this plugin's facet goes, the person stays as it is.
    release(c, who, p.id).await?;
    Ok(TrashOutcome::Kept)
}

/// A plugin deleted an organization (see [`DirectoryWrites::trash_organization`]).
async fn trash_organization(
    graph: Option<&Graph>,
    tx: &mut Tx,
    who: &Who<'_>,
    o: &OrganizationUpsert,
) -> Done<wrapt_directory_api::TrashOutcome> {
    use wrapt_directory_api::TrashOutcome;
    let held: Option<(Vec<String>, bool)> = sqlx::query_as(
        "SELECT sources, $2 = ANY(trashed_by) FROM directory.organization WHERE id = $1 FOR UPDATE",
    )
    .bind(o.id)
    .bind(who.source)
    .fetch_optional(&mut **tx)
    .await?;
    let (sources, released) = held.unwrap_or_default();
    let mine = sources.iter().any(|s| s == who.source);
    if released && !mine {
        // The plugin's part went when it deleted the organization; nothing is left to take.
        return Ok(TrashOutcome::Kept);
    }
    if !sources.iter().any(|s| s != who.source) {
        upsert_organization(tx, who, o).await?;
        return Ok(TrashOutcome::Trashed);
    }
    release(tx, who, o.id).await?;
    sqlx::query(
        "UPDATE directory.organization SET trashed_by = array_append(array_remove(trashed_by, $2), $2) \
         WHERE id = $1",
    )
    .bind(o.id)
    .bind(who.source)
    .execute(&mut **tx)
    .await?;
    revive(graph, tx, who, o.id).await?;
    Ok(TrashOutcome::Kept)
}

/// Brings an organization that stands in the trash back for the plugins that still assert it
/// (deleted by a release that did not keep it, or asserted by another plugin since): the row and
/// its graph entity are active again. Does nothing to an organization that is not in the trash,
/// that nobody asserts or that [`TRASH_SOURCE`] still has in its own.
async fn revive(graph: Option<&Graph>, tx: &mut Tx, who: &Who<'_>, id: Uuid) -> Done<()> {
    let revived: bool = sqlx::query(
        "UPDATE directory.organization SET status = 'active', deleted_at = NULL, updated_at = now() \
         WHERE id = $1 AND status = 'trashed' AND cardinality(sources) > 0 \
           AND NOT ($2 = ANY(sources))",
    )
    .bind(id)
    .bind(TRASH_SOURCE)
    .execute(&mut **tx)
    .await?
    .rows_affected()
        > 0;
    if !revived {
        return Ok(());
    }
    if let Some(graph) = graph {
        settled(graph.restore(tx, id).await)?;
    }
    if who.emit
        && let Some(about) = about(tx, id).await?
    {
        who.push(draft(
            "directory.organization.updated",
            &about,
            &EntityUpdatedV1 {
                id,
                reference: about.reference.clone(),
                source_plugin: who.source.to_owned(),
            },
        ));
    }
    Ok(())
}

/// A graph change that another step made already (or an entity without a graph row) is no error.
pub(crate) fn settled(done: Result<(), GraphError>) -> Done<()> {
    match done {
        Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Ends everything the plugin says about an entity another plugin asserts too: its identifiers,
/// relations and fields, and the plugin among its sources. Each retraction goes through the
/// ordinary path, so its event is emitted (design D5).
async fn release(c: &mut PgConnection, who: &Who<'_>, entity: Uuid) -> Done<()> {
    who.touch(entity);
    let identifiers: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT i.project_id, i.kind, i.value_norm FROM directory.identifier i \
         JOIN directory.identifier_assertion a ON a.identifier_id = i.id \
         WHERE i.entity_id = $1 AND a.source_plugin = $2 AND a.valid_to IS NULL ORDER BY i.id",
    )
    .bind(entity)
    .bind(who.source)
    .fetch_all(&mut *c)
    .await?;
    for (project_id, kind, value) in identifiers {
        if let Some(kind) = IdentifierKind::parse(&kind) {
            retract_identifier(
                c,
                who,
                &RetractIdentifier {
                    project_id,
                    kind,
                    value,
                },
            )
            .await?;
        }
    }
    let relations: Vec<(Uuid, String, Uuid, Uuid)> = sqlx::query_as(
        "SELECT r.project_id, r.kind, r.from_id, r.to_id FROM directory.relation r \
         JOIN directory.relation_assertion a ON a.relation_id = r.id \
         WHERE (r.from_id = $1 OR r.to_id = $1) AND a.source_plugin = $2 AND a.valid_to IS NULL \
         ORDER BY r.id",
    )
    .bind(entity)
    .bind(who.source)
    .fetch_all(&mut *c)
    .await?;
    for (project_id, kind, from_id, to_id) in relations {
        who.restated(from_id);
        who.restated(to_id);
        if let Some(kind) = RelationKind::parse(&kind) {
            retract_relation(
                c,
                who,
                &RetractRelation {
                    project_id,
                    kind,
                    from_id,
                    to_id,
                    valid_to: None,
                },
            )
            .await?;
        }
    }
    // Whatever the loops did not reach (a kind this build does not know) and the attributes.
    for sql in [
        "UPDATE directory.identifier_assertion a SET valid_to = now() FROM directory.identifier i \
         WHERE a.identifier_id = i.id AND i.entity_id = $1 AND a.source_plugin = $2 \
           AND a.valid_to IS NULL",
        "UPDATE directory.relation_assertion a SET valid_to = now() FROM directory.relation r \
         WHERE a.relation_id = r.id AND (r.from_id = $1 OR r.to_id = $1) AND a.source_plugin = $2 \
           AND a.valid_to IS NULL",
        "UPDATE directory.attribute SET valid_to = now() \
         WHERE entity_id = $1 AND source_plugin = $2 AND valid_to IS NULL",
    ] {
        sqlx::query(sql)
            .bind(entity)
            .bind(who.source)
            .execute(&mut *c)
            .await?;
    }
    close_unsupported(c).await?;
    for table in ENTITY_TABLES {
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE directory.{table} SET sources = array_remove(sources, $2) WHERE id = $1"
        )))
        .bind(entity)
        .bind(who.source)
        .execute(&mut *c)
        .await?;
    }
    Ok(())
}

/// Inserts the one `directory.sync_state` row as the migration seeds it, unless it is there. The
/// plugin purge deletes it with the other rows, so a Directory enabled again starts without it:
/// its readers take a missing row for the seeded one and its writers call this first (as
/// Revenue's `build_state`, ADR-0115 "PL7 Revenue as built").
pub(crate) async fn seed_sync_state(c: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO directory.sync_state (id) VALUES (true) ON CONFLICT (id) DO NOTHING")
        .execute(c)
        .await?;
    Ok(())
}

async fn mark_backfill_complete(c: &mut PgConnection) -> Done<()> {
    seed_sync_state(c).await?;
    sqlx::query("UPDATE directory.sync_state SET backfill_completed_at = now()")
        .execute(c)
        .await?;
    Ok(())
}

/// The copy has to run when it never completed or a full drift check after its completion found
/// differences. No row (see [`seed_sync_state`]) means it never completed.
async fn backfill_needed(c: &mut PgConnection) -> Done<bool> {
    let needed: Option<bool> = sqlx::query_scalar(
        "SELECT backfill_completed_at IS NULL \
         OR (last_drift_full_at > backfill_completed_at AND COALESCE(last_drift_count, 0) > 0) \
         FROM directory.sync_state",
    )
    .fetch_optional(c)
    .await?;
    Ok(needed.unwrap_or(true))
}

/// The entities of `kind` that `who.source` asserts, after `after` in id order.
async fn source_entities_after(
    c: &mut PgConnection,
    who: &Who<'_>,
    kind: SourceKind,
    after: Option<Uuid>,
    limit: i64,
) -> Done<Vec<SourceEntity>> {
    let (table, key) = match kind {
        SourceKind::Person => ("person", "NULL::text"),
        SourceKind::Organization => ("organization", "NULL::text"),
        SourceKind::Account => ("account", "external_key"),
    };
    let rows = sqlx::query(AssertSqlSafe(format!(
        "SELECT id, {key} AS external_key FROM directory.{table} \
         WHERE $1 = ANY(sources) AND ($2::uuid IS NULL OR id > $2) ORDER BY id LIMIT $3"
    )))
    .bind(who.source)
    .bind(after)
    .bind(limit)
    .fetch_all(c)
    .await?;
    rows.iter()
        .map(|row| {
            Ok(SourceEntity {
                id: row.try_get("id")?,
                external_key: row.try_get("external_key")?,
            })
        })
        .collect()
}

async fn upsert_domain_rule(c: &mut PgConnection, r: &DomainRule) -> Done<()> {
    sqlx::query(
        "INSERT INTO directory.domain_rule (pattern, project_id, kind, source, created_at, created_by) \
         VALUES ($1, $2, $3, $4, $5, $6) \
         ON CONFLICT (pattern) DO UPDATE SET project_id = EXCLUDED.project_id, kind = EXCLUDED.kind, \
           source = EXCLUDED.source, created_at = EXCLUDED.created_at, created_by = EXCLUDED.created_by",
    )
    .bind(&r.pattern)
    .bind(r.project_id)
    .bind(r.kind.as_str())
    .bind(&r.source)
    .bind(r.created_at)
    .bind(r.created_by)
    .execute(c)
    .await?;
    Ok(())
}

async fn delete_domain_rule(c: &mut PgConnection, pattern: &str) -> Done<()> {
    sqlx::query("DELETE FROM directory.domain_rule WHERE pattern = $1")
        .bind(pattern)
        .execute(c)
        .await?;
    Ok(())
}

async fn upsert_match_override(c: &mut PgConnection, r: &MatchOverride) -> Done<()> {
    // The subject is unique within a project: a row of another id for it makes way.
    sqlx::query(
        "DELETE FROM directory.match_override \
         WHERE project_id = $2 AND subject_kind = $3 AND subject_key = $4 AND id <> $1",
    )
    .bind(r.id)
    .bind(r.project_id)
    .bind(&r.subject_kind)
    .bind(&r.subject_key)
    .execute(&mut *c)
    .await?;
    sqlx::query(
        "INSERT INTO directory.match_override \
           (id, project_id, subject_kind, subject_key, target_ref, created_by, created_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) \
         ON CONFLICT (id) DO UPDATE SET project_id = EXCLUDED.project_id, \
           subject_kind = EXCLUDED.subject_kind, subject_key = EXCLUDED.subject_key, \
           target_ref = EXCLUDED.target_ref, created_by = EXCLUDED.created_by, \
           created_at = EXCLUDED.created_at",
    )
    .bind(r.id)
    .bind(r.project_id)
    .bind(&r.subject_kind)
    .bind(&r.subject_key)
    .bind(&r.target_ref)
    .bind(r.created_by)
    .bind(r.created_at)
    .execute(c)
    .await?;
    Ok(())
}

async fn delete_match_override(c: &mut PgConnection, id: Uuid) -> Done<()> {
    sqlx::query("DELETE FROM directory.match_override WHERE id = $1")
        .bind(id)
        .execute(c)
        .await?;
    Ok(())
}

/// Makes the rule tables exactly `rules` and records the copy. Rows already equal are not
/// written again (an unchanged table stays untouched).
async fn copy_rules(c: &mut PgConnection, rules: &RuleSet) -> Done<()> {
    let patterns: Vec<String> = rules
        .domain_rules
        .iter()
        .map(|r| r.pattern.clone())
        .collect();
    sqlx::query("DELETE FROM directory.domain_rule WHERE pattern <> ALL($1)")
        .bind(&patterns)
        .execute(&mut *c)
        .await?;
    for r in &rules.domain_rules {
        upsert_domain_rule(c, r).await?;
    }
    let ids: Vec<Uuid> = rules.overrides.iter().map(|r| r.id).collect();
    sqlx::query("DELETE FROM directory.match_override WHERE id <> ALL($1)")
        .bind(&ids)
        .execute(&mut *c)
        .await?;
    for r in &rules.overrides {
        upsert_match_override(c, r).await?;
    }
    seed_sync_state(c).await?;
    sqlx::query("UPDATE directory.sync_state SET rules_copied_at = now()")
        .execute(c)
        .await?;
    Ok(())
}

/// The copy has to run when it never ran or a full drift check after it found differences. No
/// row (see [`seed_sync_state`]) means it never ran.
async fn rules_copy_needed(c: &mut PgConnection) -> Done<bool> {
    let needed: Option<bool> = sqlx::query_scalar(
        "SELECT rules_copied_at IS NULL \
         OR (last_drift_full_at > rules_copied_at AND COALESCE(last_drift_count, 0) > 0) \
         FROM directory.sync_state",
    )
    .fetch_optional(c)
    .await?;
    Ok(needed.unwrap_or(true))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    async fn raised(sqlstate: &str) -> DbError {
        let test = wrapt_testkit::TestDb::empty().await.unwrap();
        let sql = format!("DO $$ BEGIN RAISE EXCEPTION USING ERRCODE = '{sqlstate}'; END $$");
        let error = sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(test.admin())
            .await
            .unwrap_err();
        DbError::from_sqlx(error)
    }

    #[tokio::test]
    async fn db_error_keeps_the_sqlstate() {
        assert_eq!(
            db_error(&raised("40P01").await),
            DirectoryError::Transient("40P01".to_owned())
        );
        assert_eq!(
            db_error(&raised("40001").await),
            DirectoryError::Transient("40001".to_owned())
        );
        assert!(matches!(
            db_error(&raised("XX000").await),
            DirectoryError::Internal(_)
        ));
    }
}
