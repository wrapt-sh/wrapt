//! `DirectoryWriter`: the write side of the Directory (ADR-0126 sections 2 to 4).
//!
//! A writer is bound to one plugin by the [`Delegation`] it is built from: `source_plugin` of
//! every assertion is `delegation.dependent()`, and no method takes a namespace. Each method
//! downcasts the caller's transaction to `wrapt_db::Tx` and calls a function of
//! `directory_api_v1` in it: the rules are there. Only what decides by reading the Directory's
//! tables (`ensure_person`, a back-fill) opens a delegated scope for it.

use std::any::Any;

use serde_json::json;
use sqlx::PgConnection;
use sqlx::types::Json;
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::HumanKey;
use wrapt_core::{HasErrorCode, Timestamp};
use wrapt_db::{DbError, Delegation, Tx};
use wrapt_directory_api::{
    AccountUpsert, AssertIdentifier, AssertOutcome, AssertRelation, DirectoryError,
    DirectoryWrites, DomainRule, EntityKind, IdentifierKind, MatchOverride, MergeMirror,
    OrganizationUpsert, PersonUpsert, RegisterEntity, RegisteredEntity, RelationKind,
    RetractIdentifier, RetractRelation, RuleSet, SourceEntity, SourceKind,
};
use wrapt_events::Events;
use wrapt_graph::Graph;
use wrapt_plugin_sdk::directory::{CreatedRecord, ProvidesDirectory};

use crate::functions::call;

/// Writes into the Directory for one plugin.
#[derive(Clone)]
pub struct DirectoryWriter {
    pub(crate) delegation: Delegation,
    pub(crate) graph: Option<Graph>,
    pub(crate) events: Option<Events>,
    resolver: Option<std::sync::Arc<crate::resolver::ResolverConfig>>,
    declared: std::sync::Arc<ProvidesDirectory>,
    plugins: Option<std::sync::Arc<dyn crate::extensions::ExtensionCatalog>>,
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
        }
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

/// The failure as the contract reports it: the error code only, never a value from a row.
pub(crate) fn finish(fail: Fail) -> DirectoryError {
    match fail {
        Fail::Dir(error) => error,
        Fail::Db(DbError::Delegation { .. } | DbError::RoleSwitch { .. }) => {
            DirectoryError::Unavailable
        }
        Fail::Db(error) => db_error(&error),
    }
}

/// Who writes: the plugin of the writer, and whether it writes events.
pub(crate) struct Who<'a> {
    pub(crate) source: &'a str,
    pub(crate) emit: bool,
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

/// Opens the delegated scope on the caller's transaction and runs `$body` in it, unless the purge
/// fence is set: `$tx` is the transaction with the Directory's role, `$who` the writer's identity.
/// For what reads the Directory's tables to decide; the writes are the functions' alone.
macro_rules! scoped {
    ($self:ident, $any:ident, |$tx:ident, $who:ident| $body:expr) => {{
        let outer = tx_of($any)?;
        outer
            .delegated(&$self.delegation, async |$tx: &mut Tx| -> Result<_, Fail> {
                let $who = Who {
                    source: $self.delegation.dependent(),
                    emit: $self.events.is_some(),
                };
                ensure_open($tx).await?;
                $body
            })
            .await
            .map_err(finish)
    }};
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
        if self.graph.is_none() {
            return Err(DirectoryError::Unavailable);
        }
        let any: &mut (dyn Any + Send) = tx;
        if !self.plugin_on(any, Plugins::Wait).await? {
            return Ok(crate::backfill::Met::Off);
        }
        if !list.still_listed(cx, any, step.candidate).await? {
            return self.backfill_pass(tx, step).await;
        }
        erasure_shared(any).await?;
        scoped!(self, any, |scope, who| crate::backfill::one(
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
        scoped!(self, any, |scope, _who| crate::backfill::count(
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
        if self.graph.is_none() {
            return Err(DirectoryError::Unavailable);
        }
        let number: i64 = call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.register_entity($1, $2)",
            entity_json(entity)
        )?;
        key_of(entity.kind, number).map(|key| RegisteredEntity { key })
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
        if self.graph.is_none() {
            return Err(DirectoryError::Unavailable);
        }
        if let wrapt_directory_api::CreationPolicy::IfSourceEnabled { source, .. } = &request.policy
        {
            crate::creation::declared(&self.declared, source, CreatedRecord::Person)
                .map_err(finish)?;
            if !self.plugin_on(tx, Plugins::Now).await? {
                return Ok(crate::ensure::NOBODY_OFF);
            }
        }
        erasure_shared(tx).await?;
        scoped!(self, tx, |scope, who| crate::ensure::run(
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
        if self.graph.is_none() {
            return Err(DirectoryError::Unavailable);
        }
        crate::creation::declared(&self.declared, &request.source, CreatedRecord::Organization)
            .map_err(finish)?;
        if !self.plugin_on(tx, Plugins::Now).await? {
            return Ok(crate::ensure::NOTHING_OFF);
        }
        scoped!(self, tx, |scope, who| {
            crate::ensure::organization(config, &self.declared, scope, &who, request).await
        })
    }

    async fn source_made(
        &self,
        tx: &mut (dyn Any + Send),
        ids: &[Uuid],
    ) -> Result<std::collections::BTreeMap<Uuid, String>, DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.source_made($1, $2)",
            ids
        )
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
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.source_on_since($1, $2, $3)",
            &source.id,
            source.statement_version()
        )
    }

    async fn claim_source_made(
        &self,
        tx: &mut (dyn Any + Send),
        claim: &wrapt_directory_api::ClaimRecord,
    ) -> Result<Option<wrapt_directory_api::ClaimedRecord>, DirectoryError> {
        if self.graph.is_none() {
            return Err(DirectoryError::Unavailable);
        }
        call!(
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
        )
    }

    async fn take_over(&self, tx: &mut (dyn Any + Send), id: Uuid) -> Result<(), DirectoryError> {
        if self.graph.is_none() {
            return Err(DirectoryError::Unavailable);
        }
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.take_over($1, $2)",
            id
        )
    }

    async fn upsert_person(
        &self,
        tx: &mut (dyn Any + Send),
        person: &PersonUpsert,
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.upsert_person($1, $2)",
            Json(person)
        )
    }

    async fn upsert_organization(
        &self,
        tx: &mut (dyn Any + Send),
        organization: &OrganizationUpsert,
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.upsert_organization($1, $2)",
            Json(organization)
        )
    }

    async fn upsert_account(
        &self,
        tx: &mut (dyn Any + Send),
        account: &AccountUpsert,
    ) -> Result<Uuid, DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.upsert_account($1, $2)",
            Json(account)
        )
    }

    async fn assert_identifier(
        &self,
        tx: &mut (dyn Any + Send),
        assertion: &AssertIdentifier,
    ) -> Result<AssertOutcome, DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.assert_identifier($1, $2)",
            Json(assertion)
        )
    }

    async fn retract_identifier(
        &self,
        tx: &mut (dyn Any + Send),
        retraction: &RetractIdentifier,
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.retract_identifier($1, $2, $3, $4)",
            retraction.project_id,
            retraction.kind.as_str(),
            &retraction.value
        )
    }

    async fn assert_relation(
        &self,
        tx: &mut (dyn Any + Send),
        assertion: &AssertRelation,
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.assert_relation($1, $2)",
            Json(assertion)
        )
    }

    async fn retract_relation(
        &self,
        tx: &mut (dyn Any + Send),
        retraction: &RetractRelation,
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.retract_relation($1, $2, $3, $4, $5, $6)",
            retraction.project_id,
            retraction.kind.as_str(),
            retraction.from_id,
            retraction.to_id,
            retraction.valid_to
        )
    }

    async fn record_closed_relation(
        &self,
        tx: &mut (dyn Any + Send),
        relation: &AssertRelation,
        ended: Timestamp,
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.record_closed_relation($1, $2, $3)",
            Json(relation),
            ended
        )
    }

    async fn sync_identifiers(
        &self,
        tx: &mut (dyn Any + Send),
        entity: Uuid,
        kind: IdentifierKind,
        values: &[AssertIdentifier],
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.sync_identifiers($1, $2, $3, $4)",
            entity,
            kind.as_str(),
            Json(values)
        )
    }

    async fn place_identifiers(
        &self,
        tx: &mut (dyn Any + Send),
        placements: &[wrapt_directory_api::PlaceIdentifier],
    ) -> Result<u64, DirectoryError> {
        let (items, kinds) = crate::extensions::placements(&self.declared, placements);
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.place_identifiers($1, $2, $3)",
            items,
            kinds
        )
    }

    async fn forget_identifiers(
        &self,
        tx: &mut (dyn Any + Send),
        kind: &str,
        values: &[String],
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.forget_identifiers($1, $2, $3)",
            kind,
            values
        )
    }

    async fn source_statements_after(
        &self,
        tx: &mut (dyn Any + Send),
        after: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<wrapt_directory_api::SourceStatement>, DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.source_statements_after($1, $2, $3)",
            after,
            limit
        )
    }

    async fn end_source_statements(
        &self,
        tx: &mut (dyn Any + Send),
        ids: &[Uuid],
    ) -> Result<u64, DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.end_source_statements($1, $2)",
            ids
        )
    }

    async fn identified_after(
        &self,
        tx: &mut (dyn Any + Send),
        kind: &str,
        after: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<wrapt_directory_api::IdentifiedEntity>, DirectoryError> {
        let entity = crate::extensions::entity_with(&self.declared, kind).map_err(finish)?;
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.identified_after($1, $2, $3, $4, $5)",
            kind,
            entity,
            after,
            limit
        )
    }

    async fn identifier_values_after(
        &self,
        tx: &mut (dyn Any + Send),
        kind: &str,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<String>, DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.identifier_values_after($1, $2, $3, $4)",
            kind,
            after,
            limit
        )
    }

    async fn write_attributes(
        &self,
        tx: &mut (dyn Any + Send),
        entity: Uuid,
        values: &std::collections::BTreeMap<String, serde_json::Value>,
    ) -> Result<bool, DirectoryError> {
        let fields = crate::extensions::fields_by_record(&self.declared, values);
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.write_attributes($1, $2, $3, $4)",
            entity,
            Json(values),
            fields
        )
    }

    async fn sync_relations(
        &self,
        tx: &mut (dyn Any + Send),
        from: Uuid,
        kind: RelationKind,
        targets: &[AssertRelation],
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.sync_relations($1, $2, $3, $4)",
            from,
            kind.as_str(),
            Json(targets)
        )
    }

    async fn merge(
        &self,
        tx: &mut (dyn Any + Send),
        merge: &wrapt_directory_api::MergeEntities,
    ) -> Result<wrapt_directory_api::MergeDone, DirectoryError> {
        if self.graph.is_none() {
            return Err(DirectoryError::Unavailable);
        }
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.merge($1, $2)",
            Json(merge)
        )
    }

    async fn mirror_merge(
        &self,
        tx: &mut (dyn Any + Send),
        merge: &MergeMirror,
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.mirror_merge($1, $2)",
            Json(merge)
        )
    }

    async fn mark_erased(
        &self,
        tx: &mut (dyn Any + Send),
        entity: Uuid,
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.mark_erased($1, $2)",
            entity
        )
    }

    async fn purge_entity(
        &self,
        tx: &mut (dyn Any + Send),
        entity: Uuid,
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.purge_entity($1, $2)",
            entity
        )
    }

    async fn purge_source(&self, tx: &mut (dyn Any + Send)) -> Result<(), DirectoryError> {
        call!(self, tx_of(tx)?, "SELECT directory_api_v1.purge_source($1)")
    }

    async fn present_entities(
        &self,
        tx: &mut (dyn Any + Send),
        ids: &[Uuid],
    ) -> Result<Vec<Uuid>, DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.present_entities($1, $2)",
            ids
        )
    }

    async fn trash_person(
        &self,
        tx: &mut (dyn Any + Send),
        person: &PersonUpsert,
    ) -> Result<wrapt_directory_api::TrashOutcome, DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.trash_person($1, $2)",
            Json(person)
        )
    }

    async fn trash_organization(
        &self,
        tx: &mut (dyn Any + Send),
        organization: &OrganizationUpsert,
    ) -> Result<wrapt_directory_api::TrashOutcome, DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.trash_organization($1, $2)",
            Json(organization)
        )
    }

    async fn mark_backfill_complete(
        &self,
        tx: &mut (dyn Any + Send),
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.mark_backfill_complete($1)"
        )
    }

    async fn backfill_needed(&self, tx: &mut (dyn Any + Send)) -> Result<bool, DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.backfill_needed($1)"
        )
    }

    async fn source_entities_after(
        &self,
        tx: &mut (dyn Any + Send),
        kind: SourceKind,
        after: Option<Uuid>,
        limit: i64,
    ) -> Result<Vec<SourceEntity>, DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.source_entities_after($1, $2, $3, $4)",
            kind.as_str(),
            after,
            limit
        )
    }

    async fn upsert_domain_rule(
        &self,
        tx: &mut (dyn Any + Send),
        rule: &DomainRule,
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.upsert_domain_rule($1, $2)",
            Json(rule)
        )
    }

    async fn delete_domain_rule(
        &self,
        tx: &mut (dyn Any + Send),
        pattern: &str,
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.delete_domain_rule($1, $2)",
            pattern
        )
    }

    async fn upsert_match_override(
        &self,
        tx: &mut (dyn Any + Send),
        row: &MatchOverride,
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.upsert_match_override($1, $2)",
            Json(row)
        )
    }

    async fn delete_match_override(
        &self,
        tx: &mut (dyn Any + Send),
        id: Uuid,
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.delete_match_override($1, $2)",
            id
        )
    }

    async fn copy_rules(
        &self,
        tx: &mut (dyn Any + Send),
        rules: &RuleSet,
    ) -> Result<(), DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.copy_rules($1, $2)",
            Json(rules)
        )
    }

    async fn rules_copy_needed(&self, tx: &mut (dyn Any + Send)) -> Result<bool, DirectoryError> {
        call!(
            self,
            tx_of(tx)?,
            "SELECT directory_api_v1.rules_copy_needed($1)"
        )
    }
}

pub(crate) type Done<T> = Result<T, Fail>;

pub(crate) fn invalid<T>(text: &str) -> Done<T> {
    Err(Fail::Dir(DirectoryError::Invalid(text.to_owned())))
}

/// The plugin whose rules the Directory holds in DR4 (the CRM, the only writer of rules).
pub(crate) const RULE_SOURCE: &str = "crm";

/// Refuses while the purge fence is set.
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
