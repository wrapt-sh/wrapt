//! The event registry (PRD-07 PA-FR-07 to PA-FR-13, plan DT6 I2): definitions with typed
//! properties per namespace, the tracking plan history, strict mode, the registry check of
//! metric definitions and the `product.event_definition.*` events.

pub(crate) mod snapshot;
mod store;

use std::collections::BTreeMap;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_analytics_api::events::{
    EVENT_DEFINITION_CREATED, EVENT_DEFINITION_DEPRECATED, EVENT_DEFINITION_UPDATED,
    EventDefinitionCreatedV1, EventDefinitionDeprecatedV1, EventDefinitionUpdatedV1,
};
use wrapt_analytics_api::{
    AnalyticsError, DependentMetric, DeprecateEvent, EventDefinitionView, EventPropertyDef,
    EventStatus, ListEventDefinitions, MAX_EVENT_PROPERTIES, MetricSource, MetricSpec,
    MetricWarning, NewEventDefinition, RegistryService, SetStrict, TrackingPlan,
    TrackingPlanVersion, UpdateEventDefinition, is_reserved_event, valid_event_name,
};
use wrapt_authz::Action;
use wrapt_core::principal::Role;
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_core::{Ctx, FieldError, Version};
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_graph::{Acl, EntityMetaPatch, NewExternal};

use self::store::DefRow;
use crate::EVENT_DEFINITION_NAMESPACE;
use crate::apply_ledger::{self, LedgerSlot, Ledgered};
use crate::catalog::{is_agent, may_read_module, may_write};
use crate::identity::events::{EVENTS_MODULE, sanitize};
use crate::project::{Term, WEB, namespace_project};
use crate::service::{Service, unavailable};

fn invalid(pointer: &str, code: &str, message: &str) -> AnalyticsError {
    AnalyticsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

fn version_u32(n: i64) -> Result<u32, AnalyticsError> {
    u32::try_from(n).map_err(unavailable)
}

/// The external graph reference of a definition: `event_definition:<id>`.
pub(crate) fn definition_entity(id: Uuid) -> Result<ExternalRef, AnalyticsError> {
    ExternalRef::new(EVENT_DEFINITION_NAMESPACE, &id.to_string()).map_err(unavailable)
}

/// `T-n`.
fn valid_task(task: &str) -> bool {
    task.strip_prefix("T-")
        .is_some_and(|n| !n.is_empty() && n.len() <= 12 && n.bytes().all(|b| b.is_ascii_digit()))
}

fn is_admin(cx: &Ctx) -> bool {
    cx.principal().role == Role::Admin || cx.principal().is_system()
}

/// Checks a property list: its length, every property and duplicate names.
pub(crate) fn check_properties(list: &[EventPropertyDef], errors: &mut Vec<FieldError>) {
    if list.len() > MAX_EVENT_PROPERTIES {
        errors.push(FieldError::new(
            "/properties",
            "too_many",
            "an event declares at most 100 properties",
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for (i, p) in list.iter().enumerate() {
        p.check(&format!("/properties/{i}"), errors);
        if !seen.insert(p.name.as_str()) {
            errors.push(FieldError::new(
                format!("/properties/{i}/name"),
                "duplicate_property",
                "a property is declared once",
            ));
        }
    }
}

impl Service {
    /// Reads: the kill switch, then guests, then `product:read` or `web:read`.
    pub(crate) fn registry_read_gate(&self, cx: &Ctx) -> Result<(), AnalyticsError> {
        self.enabled(cx)?;
        if may_read_module(cx, "product") || may_read_module(cx, "web") {
            Ok(())
        } else {
            Err(AnalyticsError::Forbidden)
        }
    }

    /// Writes: the kill switch, then agents (they propose through C8), then `product:write` or
    /// `web:write`.
    fn registry_write_gate(&self, cx: &Ctx) -> Result<(), AnalyticsError> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(AnalyticsError::AgentWriteUnavailable);
        }
        if may_write(cx, MetricSource::Product) || may_write(cx, MetricSource::Web) {
            Ok(())
        } else {
            Err(AnalyticsError::Forbidden)
        }
    }

    async fn locked_definition(
        &self,
        tx: &mut wrapt_db::Tx,
        namespace: &str,
        name: &str,
        expected: Version,
    ) -> Result<DefRow, AnalyticsError> {
        let row = store::fetch(tx, namespace, name, true)
            .await?
            .ok_or(AnalyticsError::NotFound)?;
        if expected != row.row_version {
            return Err(AnalyticsError::VersionConflict {
                current: row.row_version,
            });
        }
        Ok(row)
    }

    /// Writes the next plan version of the namespace (the whole plan as it now is) and returns
    /// its number. `strict` carries a change of the flag; otherwise the flag stays.
    async fn append_plan_version(
        &self,
        tx: &mut wrapt_db::Tx,
        cx: &Ctx,
        namespace: &str,
        change: &str,
        strict: Option<bool>,
    ) -> Result<u32, AnalyticsError> {
        store::lock_plan(tx, namespace).await?;
        let (version, current) = store::latest(tx, namespace).await?;
        let next = version.checked_add(1).ok_or(AnalyticsError::Internal)?;
        let events = store::plan_events(tx, namespace).await?;
        store::insert_version(
            tx,
            &store::NewVersion {
                namespace,
                version: next,
                strict: strict.unwrap_or(current),
                change,
                events: &events,
                created_by: Some(cx.actor().user_id().as_uuid()),
                created_at: cx.now(),
            },
        )
        .await?;
        version_u32(next)
    }

    fn definition_subject(row: &DefRow) -> Result<Subject, AnalyticsError> {
        let key = format!("event_definition:{}:{}", row.namespace, row.name);
        let reference = ExternalRef::new(EVENTS_MODULE, &sanitize(&key))
            .map(Ref::External)
            .map_err(unavailable)?;
        Ok(Subject {
            reference,
            id: row.id,
            version: Some(row.row_version),
        })
    }

    async fn emit_definition(
        &self,
        tx: &mut wrapt_db::Tx,
        kind: &'static str,
        row: &DefRow,
        plan_version: u32,
    ) -> Result<(), AnalyticsError> {
        let project = namespace_project(tx, &row.namespace).await?;
        macro_rules! payload {
            ($ty:ident) => {
                EventDraft::new(
                    kind,
                    Self::definition_subject(row)?,
                    &$ty {
                        id: row.id.to_string(),
                        namespace: row.namespace.clone(),
                        name: row.name.clone(),
                        status: row.status,
                        owner_id: row.owner_id.map(|o| o.to_string()),
                        plan_version,
                    },
                    AclSnapshot::org(),
                )
            };
        }
        let draft = match kind {
            EVENT_DEFINITION_CREATED => payload!(EventDefinitionCreatedV1),
            EVENT_DEFINITION_UPDATED => payload!(EventDefinitionUpdatedV1),
            EVENT_DEFINITION_DEPRECATED => payload!(EventDefinitionDeprecatedV1),
            _ => return Err(AnalyticsError::Internal),
        }
        .map_err(unavailable)?
        .in_project(project);
        self.deps
            .events
            .emit(tx, draft)
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    async fn definition_view(
        &self,
        tx: &mut wrapt_db::Tx,
        row: DefRow,
        with_dependents: bool,
    ) -> Result<EventDefinitionView, AnalyticsError> {
        let mut props = store::properties(tx, &[row.id]).await?;
        let (plan_version, _) = store::latest(tx, &row.namespace).await?;
        let dependent_metrics = if with_dependents {
            dependent_metrics(tx, &row.namespace, &row.name).await?
        } else {
            Vec::new()
        };
        Ok(EventDefinitionView {
            id: row.id,
            properties: props.remove(&row.id).unwrap_or_default(),
            namespace: row.namespace,
            name: row.name,
            description: row.description,
            status: row.status,
            owner_id: row.owner_id,
            source: row.source,
            task: row.task_key,
            block_after: row.block_after,
            dependent_metrics,
            plan_version: version_u32(plan_version)?,
            version: row.row_version,
            created_at: row.created_at,
            updated_at: row.updated_at,
            deprecated_at: row.deprecated_at,
        })
    }

    /// Saves a changed definition (and its properties when given), writes the plan version and
    /// the event, and returns the view.
    async fn finish_change(
        &self,
        tx: wrapt_db::Tx,
        cx: &Ctx,
        row: DefRow,
        properties: Option<&[EventPropertyDef]>,
        kind: &'static str,
    ) -> Result<EventDefinitionView, AnalyticsError> {
        self.finish_change_ledgered(tx, cx, row, properties, kind, None)
            .await
    }

    /// [`Service::finish_change`] that also records the result under the proposal ledger slot,
    /// in the same transaction.
    async fn finish_change_ledgered(
        &self,
        mut tx: wrapt_db::Tx,
        cx: &Ctx,
        mut row: DefRow,
        properties: Option<&[EventPropertyDef]>,
        kind: &'static str,
        slot: Option<&LedgerSlot>,
    ) -> Result<EventDefinitionView, AnalyticsError> {
        row.updated_at = cx.now();
        row.row_version = store::save_definition(&mut tx, &row).await?;
        // Keep the chip state current; definitions made before the graph entity existed have none.
        match self
            .deps
            .graph
            .update_entity(
                &mut tx,
                row.id,
                EntityMetaPatch {
                    chip_state: Some(Some(row.status.as_str().to_owned())),
                    ..EntityMetaPatch::default()
                },
            )
            .await
        {
            Ok(_) | Err(wrapt_graph::GraphError::NotFound) => {}
            Err(other) => return Err(unavailable(other)),
        }
        if let Some(list) = properties {
            store::replace_properties(&mut tx, row.id, list).await?;
        }
        let change = match kind {
            EVENT_DEFINITION_DEPRECATED => format!("event_deprecated:{}", row.name),
            _ => format!("event_updated:{}", row.name),
        };
        let plan = self
            .append_plan_version(&mut tx, cx, &row.namespace, &change, None)
            .await?;
        self.emit_definition(&mut tx, kind, &row, plan).await?;
        let view = self.definition_view(&mut tx, row, false).await?;
        if let Some(slot) = slot {
            record_result(&mut tx, slot, &view, cx).await?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(view)
    }

    /// Creates a definition; under a ledger `slot` (a C8 apply) the proposal's row is locked first
    /// in the same transaction, a recorded result is returned unchanged, a fenced generation
    /// writes nothing, and the result is recorded with the change.
    pub(crate) async fn create_definition_ledgered(
        &self,
        cx: &Ctx,
        command: NewEventDefinition,
        slot: Option<&LedgerSlot>,
    ) -> Result<Ledgered<EventDefinitionView>, AnalyticsError> {
        self.registry_write_gate(cx)?;
        let mut errors = Vec::new();
        if !valid_event_name(&command.name) {
            errors.push(FieldError::new(
                "/name",
                "invalid_event_name",
                "an event name is lower snake case `object_action` (at least two parts, at most 64 characters)",
            ));
        } else if is_reserved_event(&command.name) {
            errors.push(FieldError::new(
                "/name",
                "reserved_event",
                "this event name belongs to the platform",
            ));
        }
        if command.namespace.trim().is_empty() || command.namespace.chars().count() > 100 {
            errors.push(FieldError::new(
                "/namespace",
                "invalid_namespace",
                "a namespace is 1 to 100 characters",
            ));
        }
        if command.description.chars().count() > 4000 {
            errors.push(FieldError::new(
                "/description",
                "too_long",
                "a description is at most 4000 characters",
            ));
        }
        let status = command.status.unwrap_or(EventStatus::Draft);
        if !matches!(status, EventStatus::Draft | EventStatus::Active) {
            errors.push(FieldError::new(
                "/status",
                "invalid_status",
                "a new definition is `draft` or `active`",
            ));
        }
        if command.task.as_deref().is_some_and(|t| !valid_task(t)) {
            errors.push(FieldError::new(
                "/task",
                "invalid_task",
                "the introducing task is a key such as `T-42`",
            ));
        }
        check_properties(&command.properties, &mut errors);
        if !errors.is_empty() {
            return Err(AnalyticsError::Invalid(errors));
        }
        let caller = cx.actor().user_id().as_uuid();
        let owner = self.owner_input(command.owner.as_deref(), caller).await?;
        let now = cx.now();
        let mut tx = self.begin_write(cx).await?;
        self.authorize_namespace(cx, &mut tx, WEB, Action::Write, &command.namespace)
            .await?;
        if let Some(slot) = slot
            && let Some(early) = apply_ledger::enter(&mut tx, slot)
                .await
                .map_err(unavailable)?
        {
            return Ok(match early {
                Ledgered::Replayed(value) => Ledgered::Replayed(value),
                _ => Ledgered::Fenced,
            });
        }
        if !store::namespace_exists(&mut tx, &command.namespace).await? {
            return Err(invalid(
                "/namespace",
                "unknown_namespace",
                "no analytics property uses this namespace",
            ));
        }
        let row = DefRow {
            id: Uuid::now_v7(),
            namespace: command.namespace,
            name: command.name,
            description: command.description,
            status,
            owner_id: Some(owner),
            source: command.source,
            task_key: command.task,
            block_after: None,
            created_by: Some(caller),
            created_at: now,
            updated_at: now,
            deprecated_at: None,
            row_version: Version::INITIAL,
        };
        store::insert_definition(&mut tx, &row).await?;
        store::replace_properties(&mut tx, row.id, &command.properties).await?;
        // A graph entity (`event_definition:<id>`), so a C8 proposal that creates a definition
        // can bind to it and links, chips and the review queue can name it.
        let project = namespace_project(&mut tx, &row.namespace).await?;
        self.deps
            .graph
            .register_external_in_project(
                &mut tx,
                NewExternal {
                    id: row.id,
                    external: definition_entity(row.id)?,
                    title: row.name.clone(),
                    chip_state: Some(row.status.as_str().to_owned()),
                    acl: Acl::org(),
                },
                project,
            )
            .await
            .map_err(unavailable)?;
        let plan = self
            .append_plan_version(
                &mut tx,
                cx,
                &row.namespace,
                &format!("event_created:{}", row.name),
                None,
            )
            .await?;
        self.emit_definition(&mut tx, EVENT_DEFINITION_CREATED, &row, plan)
            .await?;
        let view = self.definition_view(&mut tx, row, false).await?;
        if let Some(slot) = slot {
            record_result(&mut tx, slot, &view, cx).await?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(Ledgered::Done(view))
    }

    /// Deprecates a definition; under a ledger `slot` (a C8 revert) the proposal's row is locked
    /// first, so a revert that committed before returns its recorded result instead of meeting
    /// the moved version, and a fenced generation writes nothing.
    pub(crate) async fn deprecate_definition_ledgered(
        &self,
        cx: &Ctx,
        namespace: &str,
        name: &str,
        command: DeprecateEvent,
        expected: Version,
        slot: Option<&LedgerSlot>,
    ) -> Result<Ledgered<EventDefinitionView>, AnalyticsError> {
        self.registry_write_gate(cx)?;
        if command.block_after.is_some_and(|t| t <= cx.now()) {
            return Err(invalid(
                "/block_after",
                "block_after_in_the_past",
                "the block date must be in the future",
            ));
        }
        let caller = cx.actor().user_id().as_uuid();
        let mut tx = self.begin_write(cx).await?;
        self.authorize_namespace(cx, &mut tx, WEB, Action::Write, namespace)
            .await?;
        if let Some(slot) = slot
            && let Some(early) = apply_ledger::enter(&mut tx, slot)
                .await
                .map_err(unavailable)?
        {
            return Ok(match early {
                Ledgered::Replayed(value) => Ledgered::Replayed(value),
                _ => Ledgered::Fenced,
            });
        }
        let mut row = self
            .locked_definition(&mut tx, namespace, name, expected)
            .await?;
        if row.owner_id != Some(caller) && !is_admin(cx) {
            return Err(AnalyticsError::Forbidden);
        }
        if row.status == EventStatus::Blocked {
            return Err(AnalyticsError::Conflict(
                "a blocked event cannot be deprecated; activate it first".to_owned(),
            ));
        }
        if row.status == EventStatus::Deprecated && command.block_after.is_none() {
            let view = self.definition_view(&mut tx, row, false).await?;
            if let Some(slot) = slot {
                record_result(&mut tx, slot, &view, cx).await?;
                tx.commit().await.map_err(unavailable)?;
            }
            return Ok(Ledgered::Done(view));
        }
        row.status = EventStatus::Deprecated;
        row.deprecated_at.get_or_insert(cx.now());
        row.block_after = command.block_after.or(row.block_after);
        self.finish_change_ledgered(tx, cx, row, None, EVENT_DEFINITION_DEPRECATED, slot)
            .await
            .map(Ledgered::Done)
    }

    /// The registry check of a metric definition (PA-FR-13, DT4a "As built" follow-up): a
    /// namespace that has a registry refuses event names it does not define, and blocked ones.
    /// System events (`$`-prefixed and `experiment_exposure`) are always accepted.
    pub(crate) async fn registry_check(
        &self,
        tx: &mut wrapt_db::Tx,
        spec: &MetricSpec,
    ) -> Result<(), AnalyticsError> {
        let refs: Vec<_> = spec
            .event_references()
            .into_iter()
            .filter(|r| !is_reserved_event(&r.name))
            .collect();
        if refs.is_empty() {
            return Ok(());
        }
        let known = store::statuses(tx, &spec.namespace).await?;
        if known.is_empty() {
            return Ok(());
        }
        let mut errors = Vec::new();
        for r in refs {
            match known.get(&r.name) {
                None => errors.push(FieldError::new(
                    r.pointer,
                    "unknown_event",
                    format!(
                        "`{}` is not in the event registry of `{}`; define the event first",
                        r.name, spec.namespace
                    ),
                )),
                Some(EventStatus::Blocked) => errors.push(FieldError::new(
                    r.pointer,
                    "event_blocked",
                    format!(
                        "`{}` is blocked: its events are dropped at the edge",
                        r.name
                    ),
                )),
                Some(_) => {}
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(AnalyticsError::Invalid(errors))
        }
    }

    /// Warnings for the events a metric reads that are deprecated or blocked (PA-FR-13).
    pub(crate) async fn registry_warnings(
        &self,
        tx: &mut wrapt_db::Tx,
        spec: &MetricSpec,
    ) -> Result<Vec<MetricWarning>, AnalyticsError> {
        let refs = spec.event_references();
        if refs.is_empty() {
            return Ok(Vec::new());
        }
        let known = store::statuses(tx, &spec.namespace).await?;
        let mut out = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for r in refs {
            if !seen.insert(r.name.clone()) {
                continue;
            }
            match known.get(&r.name) {
                Some(EventStatus::Deprecated) => out.push(MetricWarning {
                    code: "event_deprecated".to_owned(),
                    message: format!(
                        "The event `{}` is deprecated; its numbers may stop growing.",
                        r.name
                    ),
                    event: r.name,
                }),
                Some(EventStatus::Blocked) => out.push(MetricWarning {
                    code: "event_blocked".to_owned(),
                    message: format!(
                        "The event `{}` is blocked: new events are dropped at the edge.",
                        r.name
                    ),
                    event: r.name,
                }),
                _ => {}
            }
        }
        Ok(out)
    }
}

/// Metrics (not deprecated) of the namespace whose current version reads `event`.
async fn dependent_metrics(
    tx: &mut wrapt_db::Tx,
    namespace: &str,
    event: &str,
) -> Result<Vec<DependentMetric>, AnalyticsError> {
    use sqlx::Row as _;
    let rows = sqlx::query(
        "SELECT m.key, m.name, v.spec
           FROM analytics.metric m
           JOIN analytics.metric_version v
             ON v.metric_id = m.id AND v.version = m.current_version
          WHERE m.namespace = $1 AND m.status <> 'deprecated'
          ORDER BY m.id",
    )
    .bind(namespace)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut out = Vec::new();
    for r in &rows {
        let spec: sqlx::types::Json<MetricSpec> = r.try_get("spec").map_err(unavailable)?;
        if spec.0.event_references().iter().any(|e| e.name == event) {
            out.push(DependentMetric {
                key: r.try_get("key").map_err(unavailable)?,
                name: r.try_get("name").map_err(unavailable)?,
            });
        }
    }
    Ok(out)
}

/// Records what a ledgered operation produced: the definition and the commit's logical time (the
/// handler builds `Applied` or `Reverted` from it, also when it replays or settles).
async fn record_result(
    tx: &mut wrapt_db::Tx,
    slot: &LedgerSlot,
    view: &EventDefinitionView,
    cx: &Ctx,
) -> Result<(), AnalyticsError> {
    let value = serde_json::json!({"view": view, "at": cx.now()});
    apply_ledger::record(tx, slot, &value)
        .await
        .map_err(unavailable)
}

#[async_trait]
impl RegistryService for Service {
    async fn create_definition(
        &self,
        cx: &Ctx,
        command: NewEventDefinition,
    ) -> Result<EventDefinitionView, AnalyticsError> {
        match self.create_definition_ledgered(cx, command, None).await? {
            Ledgered::Done(view) => Ok(view),
            // Without a slot nothing is replayed or fenced.
            Ledgered::Replayed(_) | Ledgered::Fenced => Err(AnalyticsError::Internal),
        }
    }

    async fn update_definition(
        &self,
        cx: &Ctx,
        namespace: &str,
        name: &str,
        patch: UpdateEventDefinition,
        expected: Version,
    ) -> Result<EventDefinitionView, AnalyticsError> {
        self.registry_write_gate(cx)?;
        let mut errors = Vec::new();
        if patch
            .description
            .as_deref()
            .is_some_and(|d| d.chars().count() > 4000)
        {
            errors.push(FieldError::new(
                "/description",
                "too_long",
                "a description is at most 4000 characters",
            ));
        }
        if patch
            .task
            .as_deref()
            .is_some_and(|t| !t.is_empty() && !valid_task(t))
        {
            errors.push(FieldError::new(
                "/task",
                "invalid_task",
                "the introducing task is a key such as `T-42`",
            ));
        }
        if let Some(list) = &patch.properties {
            check_properties(list, &mut errors);
        }
        if patch.status == Some(EventStatus::Deprecated) {
            errors.push(FieldError::new(
                "/status",
                "use_deprecate",
                "POST :deprecate to deprecate an event",
            ));
        }
        if patch.status == Some(EventStatus::Draft) {
            errors.push(FieldError::new(
                "/status",
                "invalid_status",
                "a definition is activated or blocked; it never goes back to draft",
            ));
        }
        if !errors.is_empty() {
            return Err(AnalyticsError::Invalid(errors));
        }
        let caller = cx.actor().user_id().as_uuid();
        let owner = match patch.owner.as_deref() {
            Some(text) => Some(self.owner_input(Some(text), caller).await?),
            None => None,
        };
        let mut tx = self.begin_write(cx).await?;
        self.authorize_namespace(cx, &mut tx, WEB, Action::Write, namespace)
            .await?;
        let mut row = self
            .locked_definition(&mut tx, namespace, name, expected)
            .await?;
        if patch.status == Some(EventStatus::Blocked)
            && row.status != EventStatus::Blocked
            && row.owner_id != Some(caller)
            && !is_admin(cx)
        {
            return Err(AnalyticsError::Forbidden);
        }
        if let Some(description) = patch.description {
            row.description = description;
        }
        if let Some(status) = patch.status
            && status != row.status
        {
            row.status = status;
            if status == EventStatus::Active {
                row.deprecated_at = None;
                row.block_after = None;
            }
        }
        if owner.is_some() {
            row.owner_id = owner;
        }
        if let Some(source) = patch.source {
            row.source = source;
        }
        if let Some(task) = patch.task {
            row.task_key = (!task.is_empty()).then_some(task);
        }
        self.finish_change(
            tx,
            cx,
            row,
            patch.properties.as_deref(),
            EVENT_DEFINITION_UPDATED,
        )
        .await
    }

    async fn put_property(
        &self,
        cx: &Ctx,
        namespace: &str,
        name: &str,
        property: EventPropertyDef,
        expected: Version,
    ) -> Result<EventDefinitionView, AnalyticsError> {
        self.registry_write_gate(cx)?;
        let mut errors = Vec::new();
        property.check("", &mut errors);
        if !errors.is_empty() {
            return Err(AnalyticsError::Invalid(errors));
        }
        let mut tx = self.begin_write(cx).await?;
        self.authorize_namespace(cx, &mut tx, WEB, Action::Write, namespace)
            .await?;
        let row = self
            .locked_definition(&mut tx, namespace, name, expected)
            .await?;
        let mut list = store::properties(&mut tx, &[row.id])
            .await?
            .remove(&row.id)
            .unwrap_or_default();
        match list.iter_mut().find(|p| p.name == property.name) {
            Some(slot) => *slot = property,
            None => list.push(property),
        }
        check_properties(&list, &mut errors);
        if !errors.is_empty() {
            return Err(AnalyticsError::Invalid(errors));
        }
        self.finish_change(tx, cx, row, Some(&list), EVENT_DEFINITION_UPDATED)
            .await
    }

    async fn delete_property(
        &self,
        cx: &Ctx,
        namespace: &str,
        name: &str,
        property: &str,
        expected: Version,
    ) -> Result<EventDefinitionView, AnalyticsError> {
        self.registry_write_gate(cx)?;
        let mut tx = self.begin_write(cx).await?;
        self.authorize_namespace(cx, &mut tx, WEB, Action::Write, namespace)
            .await?;
        let row = self
            .locked_definition(&mut tx, namespace, name, expected)
            .await?;
        let mut list = store::properties(&mut tx, &[row.id])
            .await?
            .remove(&row.id)
            .unwrap_or_default();
        let before = list.len();
        list.retain(|p| p.name != property);
        if list.len() == before {
            return Err(AnalyticsError::NotFound);
        }
        self.finish_change(tx, cx, row, Some(&list), EVENT_DEFINITION_UPDATED)
            .await
    }

    async fn deprecate_definition(
        &self,
        cx: &Ctx,
        namespace: &str,
        name: &str,
        command: DeprecateEvent,
        expected: Version,
    ) -> Result<EventDefinitionView, AnalyticsError> {
        match self
            .deprecate_definition_ledgered(cx, namespace, name, command, expected, None)
            .await?
        {
            Ledgered::Done(view) => Ok(view),
            Ledgered::Replayed(_) | Ledgered::Fenced => Err(AnalyticsError::Internal),
        }
    }

    async fn get_definition(
        &self,
        cx: &Ctx,
        namespace: &str,
        name: &str,
    ) -> Result<EventDefinitionView, AnalyticsError> {
        self.registry_read_gate(cx)?;
        let mut tx = self.begin_write(cx).await?;
        self.authorize_namespace(cx, &mut tx, WEB, Action::Read, namespace)
            .await?;
        let row = store::fetch(&mut tx, namespace, name, false)
            .await?
            .ok_or(AnalyticsError::NotFound)?;
        self.definition_view(&mut tx, row, true).await
    }

    async fn list_definitions(
        &self,
        cx: &Ctx,
        filters: ListEventDefinitions,
    ) -> Result<Vec<EventDefinitionView>, AnalyticsError> {
        self.registry_read_gate(cx)?;
        let mut tx = self.begin(cx).await?;
        let mut rows = store::list(&mut tx, filters.namespace.as_deref(), filters.status).await?;
        // Decision 12: a definition is visible with its namespace's project.
        let term = Self::read_term(cx, WEB);
        if term != Term::Legacy {
            let mut allowed: BTreeMap<String, bool> = BTreeMap::new();
            for row in &rows {
                if !allowed.contains_key(&row.namespace) {
                    let project = namespace_project(&mut tx, &row.namespace).await?;
                    allowed.insert(
                        row.namespace.clone(),
                        project.is_none() || term.allows(project),
                    );
                }
            }
            rows.retain(|r| allowed.get(&r.namespace).copied().unwrap_or(false));
        }
        let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        let mut props = store::properties(&mut tx, &ids).await?;
        let mut plan_versions: BTreeMap<String, u32> = BTreeMap::new();
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let plan_version = match plan_versions.get(&row.namespace) {
                Some(v) => *v,
                None => {
                    let (v, _) = store::latest(&mut tx, &row.namespace).await?;
                    let v = version_u32(v)?;
                    plan_versions.insert(row.namespace.clone(), v);
                    v
                }
            };
            out.push(EventDefinitionView {
                id: row.id,
                properties: props.remove(&row.id).unwrap_or_default(),
                namespace: row.namespace,
                name: row.name,
                description: row.description,
                status: row.status,
                owner_id: row.owner_id,
                source: row.source,
                task: row.task_key,
                block_after: row.block_after,
                dependent_metrics: Vec::new(),
                plan_version,
                version: row.row_version,
                created_at: row.created_at,
                updated_at: row.updated_at,
                deprecated_at: row.deprecated_at,
            });
        }
        Ok(out)
    }

    async fn plan(&self, cx: &Ctx, namespace: &str) -> Result<TrackingPlan, AnalyticsError> {
        self.registry_read_gate(cx)?;
        let mut tx = self.begin(cx).await?;
        self.authorize_namespace(cx, &mut tx, WEB, Action::Read, namespace)
            .await?;
        plan_state(&mut tx, namespace).await
    }

    async fn set_strict(
        &self,
        cx: &Ctx,
        namespace: &str,
        command: SetStrict,
    ) -> Result<TrackingPlan, AnalyticsError> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(AnalyticsError::AgentWriteUnavailable);
        }
        if !is_admin(cx) {
            return Err(AnalyticsError::Forbidden);
        }
        let mut tx = self.begin_write(cx).await?;
        self.authorize_namespace(cx, &mut tx, WEB, Action::Write, namespace)
            .await?;
        store::lock_plan(&mut tx, namespace).await?;
        let state = plan_state(&mut tx, namespace).await?;
        if state.events == 0 {
            return Err(AnalyticsError::Conflict(
                "the namespace has no event definitions to be strict about".to_owned(),
            ));
        }
        if state.strict == command.strict {
            return Ok(state);
        }
        self.append_plan_version(
            &mut tx,
            cx,
            namespace,
            if command.strict {
                "strict_on"
            } else {
                "strict_off"
            },
            Some(command.strict),
        )
        .await?;
        let state = plan_state(&mut tx, namespace).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(state)
    }

    async fn plan_versions(
        &self,
        cx: &Ctx,
        namespace: &str,
    ) -> Result<Vec<TrackingPlanVersion>, AnalyticsError> {
        self.registry_read_gate(cx)?;
        let mut tx = self.begin(cx).await?;
        self.authorize_namespace(cx, &mut tx, WEB, Action::Read, namespace)
            .await?;
        store::versions(&mut tx, namespace)
            .await?
            .into_iter()
            .map(version_view)
            .collect()
    }

    async fn plan_version(
        &self,
        cx: &Ctx,
        namespace: &str,
        version: u32,
    ) -> Result<TrackingPlanVersion, AnalyticsError> {
        self.registry_read_gate(cx)?;
        let mut tx = self.begin(cx).await?;
        self.authorize_namespace(cx, &mut tx, WEB, Action::Read, namespace)
            .await?;
        let row = store::version(&mut tx, namespace, i64::from(version))
            .await?
            .ok_or(AnalyticsError::NotFound)?;
        version_view(row)
    }
}

fn version_view(row: store::VersionRow) -> Result<TrackingPlanVersion, AnalyticsError> {
    Ok(TrackingPlanVersion {
        namespace: row.namespace,
        version: version_u32(row.version)?,
        change: row.change,
        strict: row.strict,
        created_by: row.created_by,
        created_at: row.created_at,
        events: row.events,
    })
}

async fn plan_state(
    tx: &mut wrapt_db::Tx,
    namespace: &str,
) -> Result<TrackingPlan, AnalyticsError> {
    let (version, strict) = store::latest(tx, namespace).await?;
    let events = store::statuses(tx, namespace).await?.len();
    Ok(TrackingPlan {
        namespace: namespace.to_owned(),
        strict,
        version: version_u32(version)?,
        events: u32::try_from(events).map_err(unavailable)?,
    })
}
