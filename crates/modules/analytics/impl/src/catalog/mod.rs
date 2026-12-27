//! The metric catalog (plan DT4 D4 to D6, D15, tasks A3 and A4): versioned definitions, the
//! two-person certification rule, graph registration and the `analytics.metric.*` events.

pub(crate) mod describe;
pub mod seed;
mod store;
pub(crate) mod validate;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;
use wrapt_analytics_api::{
    AnalyticsError, CatalogService, CreateMetric, Dimension, DimensionList, ListMetrics,
    MetricCertifiedV1, MetricCreatedV1, MetricDeprecatedV1, MetricList, MetricSource, MetricSpec,
    MetricStatus, MetricSummary, MetricUsage, MetricUsages, MetricVersionView, MetricVersionedV1,
    MetricView, NewMetricVersion, UpdateMetric,
};
use wrapt_authz::{Action, Decision, Resource, Visibility, decide};
use wrapt_core::actor::ActorKind;
use wrapt_core::principal::{DataClass, PrincipalKind, Role};
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, FieldError, Version};
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_graph::{Acl, EntityMetaPatch, NewEntity};

use self::store::{MetricRow, StoredVersion};
use crate::METRIC_CERTIFIERS;
use crate::fields::FieldResolver;
use crate::project::{PRODUCT, namespace_project};
use crate::service::{Service, unavailable};

const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 100;

fn invalid(pointer: &str, code: &str, message: &str) -> AnalyticsError {
    AnalyticsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

/// Whether the caller is an agent of any kind (a thread or a loop run).
pub(crate) fn is_agent(cx: &Ctx) -> bool {
    let p = cx.principal();
    cx.actor().kind() == ActorKind::Agent
        || p.agent.is_some()
        || p.kind == PrincipalKind::Agent
        || p.plugin_id.is_some()
}

/// The platform module whose scope governs `source`.
const fn module_of(source: MetricSource) -> &'static str {
    match source {
        MetricSource::Product => "product",
        MetricSource::Web => "web",
        MetricSource::Revenue => "revenue",
    }
}

/// Reads need the source's read scope (`web` metrics: `web:read` or `product:read`); revenue
/// metrics also need `dc:revenue` (plan D15). Guests never read the catalog.
pub(crate) fn may_read(cx: &Ctx, source: MetricSource) -> bool {
    let p = cx.principal();
    if p.role == Role::Guest && !p.is_system() {
        return false;
    }
    let allows = |module: &str, class: Option<DataClass>| {
        let resource = Resource {
            id: Uuid::nil(),
            module,
            visibility: Visibility::Org,
            acl_principals: &[],
            data_class: class,
        };
        decide(p, Action::Read, &resource) == Decision::Allow
    };
    match source {
        MetricSource::Product => allows("product", None),
        MetricSource::Web => allows("web", None) || allows("product", None),
        MetricSource::Revenue => allows("revenue", Some(DataClass::Revenue)),
    }
}

/// Whether the caller may read the data of platform module `module` (`product`, `web`, `ab`).
/// Guests never do.
pub(crate) fn may_read_module(cx: &Ctx, module: &str) -> bool {
    let p = cx.principal();
    if p.role == Role::Guest && !p.is_system() {
        return false;
    }
    let resource = Resource {
        id: Uuid::nil(),
        module,
        visibility: Visibility::Org,
        acl_principals: &[],
        data_class: None,
    };
    decide(p, Action::Read, &resource) == Decision::Allow
}

/// A metric version loaded for a query, already authorized for reading.
#[derive(Debug, Clone)]
pub(crate) struct LoadedMetric {
    pub key: String,
    pub source: MetricSource,
    /// The version's definition with the metric's current display fields laid over it.
    pub spec: MetricSpec,
    /// The version served.
    pub version: u32,
    /// Every version and when it was made (empty unless asked for).
    pub versions: Vec<(u32, wrapt_core::Timestamp)>,
    pub deprecated: bool,
    /// The version served is the certified one (precomputed values exist only for it).
    pub certified: bool,
    /// The fields whose values are precomputed besides the total (plan DT4 D19).
    pub precompute_segments: Vec<String>,
}

/// Writes need the source's write scope (`product:write`, `web:write`, `revenue:write`).
pub(crate) fn may_write(cx: &Ctx, source: MetricSource) -> bool {
    let p = cx.principal();
    if p.role == Role::Guest && !p.is_system() {
        return false;
    }
    let resource = Resource {
        id: Uuid::nil(),
        module: module_of(source),
        visibility: Visibility::Org,
        acl_principals: &[],
        data_class: None,
    };
    decide(p, Action::Write, &resource) == Decision::Allow
}

fn parse_text<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, AnalyticsError> {
    serde_json::from_value(Value::String(text.to_owned())).map_err(unavailable)
}

fn source_of(text: &str) -> Result<MetricSource, AnalyticsError> {
    parse_text(text)
}

fn status_of(text: &str) -> Result<MetricStatus, AnalyticsError> {
    parse_text(text)
}

fn number_of(key: &str) -> Result<i64, AnalyticsError> {
    key.strip_prefix("MET-")
        .and_then(|n| n.parse().ok())
        .ok_or(AnalyticsError::NotFound)
}

fn version_u32(version: i32) -> Result<u32, AnalyticsError> {
    u32::try_from(version).map_err(unavailable)
}

/// The spec input of a create or a new version: exactly one of `spec` and `yaml`.
fn spec_input(
    spec: Option<MetricSpec>,
    yaml: Option<String>,
) -> Result<MetricSpec, AnalyticsError> {
    match (spec, yaml) {
        (Some(spec), None) => Ok(spec),
        (None, Some(yaml)) => MetricSpec::from_yaml(&yaml)
            .map_err(|message| invalid("/yaml", "invalid_yaml", &message)),
        _ => Err(invalid(
            "/spec",
            "exactly_one",
            "send either `spec` or `yaml`, not both and not neither",
        )),
    }
}

impl Service {
    /// Resolves the `owner` of a spec to a user id; absent means the caller. A user id passes
    /// through; `@handle` (with or without the `@`) resolves through the identity directory.
    pub(crate) async fn owner_input(
        &self,
        owner: Option<&str>,
        caller: Uuid,
    ) -> Result<Uuid, AnalyticsError> {
        let Some(text) = owner else {
            return Ok(caller);
        };
        if let Ok(id) = text.parse::<Uuid>() {
            return Ok(id);
        }
        let found = self
            .deps
            .identity
            .users_by_handle(&[text])
            .await
            .map_err(unavailable)?;
        found
            .get(text)
            .map(wrapt_core::id::UserId::as_uuid)
            .ok_or_else(|| {
                invalid(
                    "/owner",
                    "invalid_owner",
                    "the owner is not a known user id or active handle",
                )
            })
    }
}

/// The stored spec with the row's display fields laid over it.
fn overlay(mut spec: MetricSpec, row: &MetricRow) -> Result<MetricSpec, AnalyticsError> {
    spec.name.clone_from(&row.name);
    spec.description.clone_from(&row.description);
    spec.format = parse_text(&row.format)?;
    spec.owner = row.owner_id.map(|id| id.to_string());
    spec.tags.clone_from(&row.tags);
    Ok(spec)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn subject(row: &MetricRow) -> Result<Subject, AnalyticsError> {
    Ok(Subject {
        reference: row.key.parse::<Ref>().map_err(unavailable)?,
        id: row.id,
        version: Some(row.row_version),
    })
}

impl Service {
    /// Kill switch, then agents (every mutation refuses them, plan D5/B1), then guests.
    fn mutation_gate(&self, cx: &Ctx) -> Result<(), AnalyticsError> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(AnalyticsError::AgentWriteUnavailable);
        }
        if cx.principal().role == Role::Guest && !cx.principal().is_system() {
            return Err(AnalyticsError::Forbidden);
        }
        Ok(())
    }

    fn certifiers(&self, namespace: &str) -> Vec<Uuid> {
        self.deps
            .settings
            .get(&METRIC_CERTIFIERS)
            .group(namespace)
            .to_vec()
    }

    async fn emit(
        &self,
        tx: &mut wrapt_db::Tx,
        kind: &str,
        row: &MetricRow,
        payload: impl Serialize,
    ) -> Result<(), AnalyticsError> {
        // Decision 14: the event carries the namespace's project, so only that project's members
        // are delivered it.
        let project = namespace_project(tx, &row.namespace).await?;
        let draft = EventDraft::new(kind, subject(row)?, &payload, AclSnapshot::org())
            .map_err(unavailable)?
            .in_project(project);
        self.deps
            .events
            .emit(tx, draft)
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    fn payload<T>(
        row: &MetricRow,
        build: impl FnOnce(String, String, String, MetricSource, u32, MetricStatus, String) -> T,
    ) -> Result<T, AnalyticsError> {
        Ok(build(
            row.key.clone(),
            row.slug.clone(),
            row.namespace.clone(),
            source_of(&row.source)?,
            version_u32(row.current_version)?,
            status_of(&row.status)?,
            row.name.clone(),
        ))
    }

    async fn sync_graph(
        &self,
        tx: &mut wrapt_db::Tx,
        row: &MetricRow,
        title: bool,
    ) -> Result<(), AnalyticsError> {
        self.deps
            .graph
            .update_entity(
                tx,
                row.id,
                EntityMetaPatch {
                    title: title.then(|| row.name.clone()),
                    chip_state: Some(Some(row.status.clone())),
                    acl: None,
                },
            )
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    async fn view(
        &self,
        tx: &mut wrapt_db::Tx,
        row: &MetricRow,
    ) -> Result<MetricView, AnalyticsError> {
        let current = store::version(tx, row.id, row.current_version)
            .await?
            .ok_or_else(|| unavailable("a metric has no current version"))?;
        let spec = overlay(current.spec, row)?;
        let certifications = store::approvals(tx, row.id, row.current_version).await?;
        let warnings = self.registry_warnings(tx, &spec).await?;
        Ok(MetricView {
            id: row.id,
            key: row.key.clone(),
            slug: row.slug.clone(),
            namespace: row.namespace.clone(),
            source: source_of(&row.source)?,
            name: row.name.clone(),
            description: row.description.clone(),
            status: status_of(&row.status)?,
            direction: parse_text(&row.direction)?,
            current_version: version_u32(row.current_version)?,
            certified_version: row.certified_version.map(version_u32).transpose()?,
            pending_version: row
                .certified_version
                .is_some_and(|certified| certified != row.current_version),
            owner_id: row.owner_id,
            tags: row.tags.clone(),
            precompute_segments: row.precompute_segments.clone(),
            sentence: describe::sentence(&spec),
            yaml: describe::yaml(&spec),
            spec,
            certifications,
            version: row.row_version,
            created_at: row.created_at,
            updated_at: row.updated_at,
            deprecated_at: row.deprecated_at,
            warnings,
        })
    }

    /// Loads and locks a metric for a mutation: authorizes the write against its source and
    /// checks the version the caller read.
    async fn locked(
        &self,
        tx: &mut wrapt_db::Tx,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<MetricRow, AnalyticsError> {
        number_of(key)?;
        let row = store::fetch(tx, key, true)
            .await?
            .ok_or(AnalyticsError::NotFound)?;
        // Decision 13: the namespace's own project decides before anything is read or changed.
        self.authorize_namespace(cx, tx, PRODUCT, Action::Write, &row.namespace)
            .await?;
        if !may_write(cx, source_of(&row.source)?) {
            return Err(AnalyticsError::Forbidden);
        }
        if let Some(expected) = expected
            && expected != row.row_version
        {
            return Err(AnalyticsError::VersionConflict {
                current: row.row_version,
            });
        }
        Ok(row)
    }

    /// Loads a metric for a query and authorizes the read (plan D15): guests and callers without
    /// the source's scope (and the data class of revenue metrics) are refused with `Forbidden`.
    /// The version is `pinned`, else the certified one, else the current one.
    pub(crate) async fn load_metric(
        &self,
        tx: &mut wrapt_db::Tx,
        cx: &Ctx,
        key: &str,
        pinned: Option<u32>,
        with_versions: bool,
    ) -> Result<LoadedMetric, AnalyticsError> {
        let p = cx.principal();
        if p.role == Role::Guest && !p.is_system() {
            return Err(AnalyticsError::Forbidden);
        }
        number_of(key)?;
        let row = store::fetch(tx, key, false)
            .await?
            .ok_or(AnalyticsError::NotFound)?;
        self.authorize_namespace(cx, tx, PRODUCT, Action::Read, &row.namespace)
            .await?;
        let source = source_of(&row.source)?;
        if !may_read(cx, source) {
            return Err(AnalyticsError::Forbidden);
        }
        let number = match pinned {
            Some(n) => i32::try_from(n).map_err(|_| AnalyticsError::NotFound)?,
            None => row.certified_version.unwrap_or(row.current_version),
        };
        let stored = store::version(tx, row.id, number)
            .await?
            .ok_or(AnalyticsError::NotFound)?;
        let versions = if with_versions {
            store::versions(tx, row.id)
                .await?
                .into_iter()
                .map(|v| Ok((version_u32(v.version)?, v.created_at)))
                .collect::<Result<Vec<_>, AnalyticsError>>()?
        } else {
            Vec::new()
        };
        Ok(LoadedMetric {
            key: row.key.clone(),
            source,
            version: version_u32(stored.version)?,
            spec: overlay(stored.spec, &row)?,
            versions,
            deprecated: status_of(&row.status)? == MetricStatus::Deprecated,
            certified: row.certified_version == Some(stored.version),
            precompute_segments: row.precompute_segments.clone(),
        })
    }

    /// The ADR-0012 hint for a caller refused a revenue metric: which scope or data class they
    /// lack. `None` for any other refusal, and for callers who may read neither product nor web
    /// data (they learn nothing about the key).
    pub(crate) async fn revenue_hint(&self, cx: &Ctx, key: &str) -> Option<String> {
        if number_of(key).is_err()
            || !(may_read_module(cx, "product") || may_read_module(cx, "web"))
        {
            return None;
        }
        let mut tx = self.begin(cx).await.ok()?;
        let row = store::fetch(&mut tx, key, false).await.ok()??;
        if source_of(&row.source).ok()? != MetricSource::Revenue {
            return None;
        }
        let mut missing = Vec::new();
        if !may_read_module(cx, "revenue") {
            missing.push("`revenue:read`");
        }
        if !cx.principal().data_classes.contains(DataClass::Revenue) {
            missing.push("`dc:revenue`");
        }
        (!missing.is_empty())
            .then(|| format!("requires {}; ask the thread owner", missing.join(" and ")))
    }

    /// What links to a metric (`GET /analytics/catalog/metrics/{key}/usages`): the graph's own
    /// backlinks, which already leave out every entity the caller may not read.
    ///
    /// # Errors
    /// Disabled, forbidden, not found or a store failure.
    pub async fn usages(&self, cx: &Ctx, key: &str) -> Result<MetricUsages, AnalyticsError> {
        self.enabled(cx)?;
        number_of(key)?;
        let mut tx = self.begin(cx).await?;
        let row = store::fetch(&mut tx, key, false)
            .await?
            .ok_or(AnalyticsError::NotFound)?;
        self.authorize_namespace(cx, &mut tx, PRODUCT, Action::Read, &row.namespace)
            .await?;
        if !may_read(cx, source_of(&row.source)?) {
            return Err(AnalyticsError::Forbidden);
        }
        let query = wrapt_graph::LinksQuery {
            direction: wrapt_graph::LinkDirection::In,
            limit: wrapt_graph::LinksQuery::MAX_LIMIT,
            ..wrapt_graph::LinksQuery::default()
        };
        let page = match self
            .deps
            .graph
            .links(&mut tx, cx.principal(), row.id, &query)
            .await
        {
            Ok(page) => page,
            Err(wrapt_graph::GraphError::NotFound) => return Err(AnalyticsError::NotFound),
            Err(other) => return Err(unavailable(other)),
        };
        Ok(MetricUsages {
            truncated: page.next.is_some(),
            items: page
                .items
                .into_iter()
                .map(|item| MetricUsage {
                    key: item.other.canonical_ref.to_string(),
                    title: item.other.title,
                    module: item.other.module,
                    entity_type: item.other.entity_type,
                    state: item.other.chip_state,
                    kind: item.kind,
                    linked_at: item.created_at.to_string(),
                })
                .collect(),
        })
    }

    /// The dimension catalog (`GET /analytics/catalog/dimensions`).
    ///
    /// # Errors
    /// Disabled or forbidden.
    pub fn dimensions(&self, cx: &Ctx) -> Result<DimensionList, AnalyticsError> {
        self.enabled(cx)?;
        let readable = [
            MetricSource::Product,
            MetricSource::Web,
            MetricSource::Revenue,
        ]
        .into_iter()
        .any(|source| may_read(cx, source));
        if !readable {
            return Err(AnalyticsError::Forbidden);
        }
        let mut items: Vec<Dimension> = FieldResolver::fixed()
            .map(|f| Dimension {
                name: f.name.to_owned(),
                kind: f.kind.as_str().to_owned(),
                value_type: f.value_type.as_str().to_owned(),
                description: f.description.to_owned(),
            })
            .collect();
        for (name, kind, description) in [
            ("properties.*", "property", "Any event property path"),
            (
                "account.properties.*",
                "account",
                "Any account property path",
            ),
            ("person.properties.*", "person", "Any person property path"),
        ] {
            items.push(Dimension {
                name: name.to_owned(),
                kind: kind.to_owned(),
                value_type: "any".to_owned(),
                description: description.to_owned(),
            });
        }
        Ok(DimensionList { items })
    }
}

#[async_trait]
impl CatalogService for Service {
    async fn create(&self, cx: &Ctx, command: CreateMetric) -> Result<MetricView, AnalyticsError> {
        self.mutation_gate(cx)?;
        let mut spec = spec_input(command.spec, command.yaml)?;
        if !may_write(cx, spec.source) {
            return Err(AnalyticsError::Forbidden);
        }
        self.person_gate(cx, &spec)?;
        validate::validate(&spec)?;
        let caller = cx.actor().user_id().as_uuid();
        let owner = self.owner_input(spec.owner.as_deref(), caller).await?;
        spec.owner = Some(owner.to_string());
        let hash = spec.computation_hash();
        let now = cx.now();
        let id = Uuid::now_v7();
        let mut tx = self.begin_write(cx).await?;
        self.registry_check(&mut tx, &spec).await?;
        // ADR-0112 decision 4: a metric belongs to its namespace's project (a namespace nobody
        // owns yet has none), and creating one needs `Write` there.
        let project = namespace_project(&mut tx, &spec.namespace).await?;
        self.authorize_namespace(cx, &mut tx, PRODUCT, Action::Write, &spec.namespace)
            .await?;
        let key = self
            .deps
            .graph
            .register_entity_in_project(
                &mut tx,
                NewEntity {
                    id,
                    prefix: wrapt_analytics_api::METRIC,
                    title: spec.name.clone(),
                    chip_state: Some(MetricStatus::Draft.as_str().to_owned()),
                    acl: Acl::org(),
                },
                project,
            )
            .await
            .map_err(unavailable)?;
        let row = MetricRow {
            id,
            key: key.to_string(),
            namespace: spec.namespace.clone(),
            slug: spec.slug.clone(),
            source: spec.source.as_str().to_owned(),
            name: spec.name.clone(),
            description: spec.description.clone(),
            format: spec.format.as_str().to_owned(),
            direction: spec.direction.as_str().to_owned(),
            owner_id: Some(owner),
            tags: spec.tags.clone(),
            status: MetricStatus::Draft.as_str().to_owned(),
            current_version: 1,
            certified_version: None,
            precompute_segments: Vec::new(),
            created_by: Some(caller),
            created_at: now,
            updated_at: now,
            deprecated_at: None,
            row_version: Version::INITIAL,
        };
        store::insert_metric(&mut tx, &row).await?;
        store::insert_version(&mut tx, id, 1, &spec, &hash, Some(caller), now).await?;
        let payload = Self::payload(
            &row,
            |key, slug, namespace, source, version, status, name| MetricCreatedV1 {
                key,
                slug,
                namespace,
                source,
                version,
                status,
                name,
            },
        )?;
        self.emit(&mut tx, "analytics.metric.created", &row, payload)
            .await?;
        let view = self.view(&mut tx, &row).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(view)
    }

    async fn new_version(
        &self,
        cx: &Ctx,
        key: &str,
        command: NewMetricVersion,
        expected: Version,
    ) -> Result<MetricView, AnalyticsError> {
        self.mutation_gate(cx)?;
        let mut spec = spec_input(command.spec, command.yaml)?;
        self.person_gate(cx, &spec)?;
        validate::validate(&spec)?;
        let caller = cx.actor().user_id().as_uuid();
        let now = cx.now();
        let mut tx = self.begin_write(cx).await?;
        let mut row = self.locked(&mut tx, cx, key, Some(expected)).await?;
        if row.status == MetricStatus::Deprecated.as_str() {
            return Err(AnalyticsError::Conflict(
                "a deprecated metric takes no new versions".to_owned(),
            ));
        }
        if spec.namespace == row.namespace {
            self.registry_check(&mut tx, &spec).await?;
        }
        let mut errors = Vec::new();
        for (pointer, same) in [
            ("/slug", spec.slug == row.slug),
            ("/namespace", spec.namespace == row.namespace),
            ("/source", spec.source.as_str() == row.source),
        ] {
            if !same {
                errors.push(FieldError::new(
                    pointer,
                    "immutable_field",
                    "this field cannot change between versions of a metric",
                ));
            }
        }
        if !errors.is_empty() {
            return Err(AnalyticsError::Invalid(errors));
        }
        let owner = match spec.owner.as_deref() {
            Some(text) => self.owner_input(Some(text), caller).await?,
            None => row.owner_id.unwrap_or(caller),
        };
        spec.owner = Some(owner.to_string());
        let hash = spec.computation_hash();
        let current = store::version(&mut tx, row.id, row.current_version)
            .await?
            .ok_or_else(|| unavailable("a metric has no current version"))?;
        if current.hash == hash {
            return Err(AnalyticsError::NoComputationChange);
        }
        let next = row
            .current_version
            .checked_add(1)
            .ok_or(AnalyticsError::Internal)?;
        store::insert_version(&mut tx, row.id, next, &spec, &hash, Some(caller), now).await?;
        let title_changed = row.name != spec.name;
        row.current_version = next;
        row.name.clone_from(&spec.name);
        row.description.clone_from(&spec.description);
        row.format = spec.format.as_str().to_owned();
        row.direction = spec.direction.as_str().to_owned();
        row.owner_id = Some(owner);
        row.tags.clone_from(&spec.tags);
        row.updated_at = now;
        row.row_version = store::save_metric(&mut tx, &row).await?;
        if title_changed {
            self.sync_graph(&mut tx, &row, true).await?;
        }
        let payload = Self::payload(
            &row,
            |key, slug, namespace, source, version, status, name| MetricVersionedV1 {
                key,
                slug,
                namespace,
                source,
                version,
                status,
                name,
            },
        )?;
        self.emit(&mut tx, "analytics.metric.versioned", &row, payload)
            .await?;
        let view = self.view(&mut tx, &row).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(view)
    }

    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: UpdateMetric,
        expected: Version,
    ) -> Result<MetricView, AnalyticsError> {
        self.mutation_gate(cx)?;
        let mut errors = Vec::new();
        validate::check_display(
            &mut errors,
            patch.name.as_deref(),
            patch.description.as_deref(),
            patch.tags.as_deref(),
            patch.precompute_segments.as_deref(),
        );
        if !errors.is_empty() {
            return Err(AnalyticsError::Invalid(errors));
        }
        let caller = cx.actor().user_id().as_uuid();
        let owner = match patch.owner.as_deref() {
            Some(text) => Some(self.owner_input(Some(text), caller).await?),
            None => None,
        };
        let mut tx = self.begin_write(cx).await?;
        let mut row = self.locked(&mut tx, cx, key, Some(expected)).await?;
        let title_changed = patch.name.as_ref().is_some_and(|name| *name != row.name);
        if let Some(name) = patch.name {
            row.name = name;
        }
        if let Some(description) = patch.description {
            row.description = description;
        }
        if let Some(format) = patch.format {
            row.format = format.as_str().to_owned();
        }
        if let Some(owner) = owner {
            row.owner_id = Some(owner);
        }
        if let Some(tags) = patch.tags {
            row.tags = tags;
        }
        if let Some(segments) = patch.precompute_segments {
            row.precompute_segments = segments;
        }
        row.updated_at = cx.now();
        row.row_version = store::save_metric(&mut tx, &row).await?;
        if title_changed {
            self.sync_graph(&mut tx, &row, true).await?;
        }
        // Search indexes the name, description and tags: tell it they changed.
        let payload = Self::payload(
            &row,
            |key, slug, namespace, source, version, status, name| MetricVersionedV1 {
                key,
                slug,
                namespace,
                source,
                version,
                status,
                name,
            },
        )?;
        self.emit(&mut tx, "analytics.metric.updated", &row, payload)
            .await?;
        let view = self.view(&mut tx, &row).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(view)
    }

    async fn certify(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Version,
    ) -> Result<MetricView, AnalyticsError> {
        self.mutation_gate(cx)?;
        let caller = cx.actor().user_id().as_uuid();
        let now = cx.now();
        let mut tx = self.begin_write(cx).await?;
        let mut row = self.locked(&mut tx, cx, key, Some(expected)).await?;
        let group = self.certifiers(&row.namespace);
        if group.is_empty() {
            return Err(AnalyticsError::CertifiersNotConfigured);
        }
        if row.status == MetricStatus::Deprecated.as_str() {
            return Err(AnalyticsError::Conflict(
                "a deprecated metric cannot be certified".to_owned(),
            ));
        }
        // The owner approves as the owner even when also in the group: one person cannot be
        // both approvals.
        let role = if row.owner_id == Some(caller) {
            "owner"
        } else if group.contains(&caller) {
            "certifier"
        } else {
            return Err(AnalyticsError::Forbidden);
        };
        let version = row.current_version;
        let fresh = store::add_approval(&mut tx, row.id, version, caller, role, now).await?;
        if fresh {
            let approvals = store::approvals(&mut tx, row.id, version).await?;
            let owner_ok = approvals
                .iter()
                .any(|a| a.role == "owner" && Some(a.user_id) == row.owner_id);
            let certifier_ok = approvals
                .iter()
                .any(|a| a.role == "certifier" && Some(a.user_id) != row.owner_id);
            let certify_now = owner_ok && certifier_ok && row.certified_version != Some(version);
            if certify_now {
                row.certified_version = Some(version);
                row.status = MetricStatus::Certified.as_str().to_owned();
            }
            row.updated_at = now;
            row.row_version = store::save_metric(&mut tx, &row).await?;
            if certify_now {
                self.sync_graph(&mut tx, &row, false).await?;
                let payload = Self::payload(
                    &row,
                    |key, slug, namespace, source, version, status, name| MetricCertifiedV1 {
                        key,
                        slug,
                        namespace,
                        source,
                        version,
                        status,
                        name,
                    },
                )?;
                self.emit(&mut tx, "analytics.metric.certified", &row, payload)
                    .await?;
                // D19: the stored values of the new version are filled in the background.
                if let Some(jobs) = self.deps.jobs.get() {
                    jobs.enqueue(
                        &mut tx,
                        crate::precompute::backfill_draft(&row.key, version_u32(version)?),
                    )
                    .await
                    .map_err(unavailable)?;
                }
            }
        }
        let view = self.view(&mut tx, &row).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(view)
    }

    async fn deprecate(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Version,
    ) -> Result<MetricView, AnalyticsError> {
        self.mutation_gate(cx)?;
        let caller = cx.actor().user_id().as_uuid();
        let now = cx.now();
        let mut tx = self.begin_write(cx).await?;
        let mut row = self.locked(&mut tx, cx, key, Some(expected)).await?;
        let is_owner = row.owner_id == Some(caller);
        if !is_owner && cx.principal().role != Role::Admin && !cx.principal().is_system() {
            return Err(AnalyticsError::Forbidden);
        }
        if row.status != MetricStatus::Deprecated.as_str() {
            row.status = MetricStatus::Deprecated.as_str().to_owned();
            row.deprecated_at = Some(now);
            row.updated_at = now;
            row.row_version = store::save_metric(&mut tx, &row).await?;
            self.sync_graph(&mut tx, &row, false).await?;
            let payload = Self::payload(
                &row,
                |key, slug, namespace, source, version, status, name| MetricDeprecatedV1 {
                    key,
                    slug,
                    namespace,
                    source,
                    version,
                    status,
                    name,
                },
            )?;
            self.emit(&mut tx, "analytics.metric.deprecated", &row, payload)
                .await?;
        }
        let view = self.view(&mut tx, &row).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(view)
    }

    async fn get(&self, cx: &Ctx, key: &str) -> Result<MetricView, AnalyticsError> {
        self.enabled(cx)?;
        number_of(key)?;
        let mut tx = self.begin(cx).await?;
        let row = store::fetch(&mut tx, key, false)
            .await?
            .ok_or(AnalyticsError::NotFound)?;
        self.authorize_namespace(cx, &mut tx, PRODUCT, Action::Read, &row.namespace)
            .await?;
        if !may_read(cx, source_of(&row.source)?) {
            return Err(AnalyticsError::Forbidden);
        }
        self.view(&mut tx, &row).await
    }

    async fn list(&self, cx: &Ctx, filters: ListMetrics) -> Result<MetricList, AnalyticsError> {
        self.enabled(cx)?;
        let limit = filters.limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(invalid("/limit", "invalid_limit", "limit is 1 to 100"));
        }
        let after = match &filters.cursor {
            None => 0,
            Some(cursor) => URL_SAFE_NO_PAD
                .decode(cursor)
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .and_then(|text| text.parse::<i64>().ok())
                .ok_or_else(|| invalid("/cursor", "invalid_cursor", "the cursor is not valid"))?,
        };
        let all = [
            MetricSource::Product,
            MetricSource::Web,
            MetricSource::Revenue,
        ];
        let allowed: Vec<MetricSource> = all
            .into_iter()
            .filter(|source| may_read(cx, *source))
            .collect();
        if allowed.is_empty() {
            return Err(AnalyticsError::Forbidden);
        }
        let sources: Vec<String> = allowed
            .into_iter()
            .filter(|source| filters.source.is_none_or(|wanted| wanted == *source))
            .map(|source| source.as_str().to_owned())
            .collect();
        let pattern = filters
            .q
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(|q| {
                let escaped = q
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_");
                format!("%{escaped}%")
            });
        let query = store::ListQuery {
            namespace: filters.namespace.as_deref(),
            sources,
            status: filters.status.map(MetricStatus::as_str),
            tag: filters.tag.as_deref(),
            pattern,
            after,
            limit: i64::from(limit) + 1,
            term: Self::read_term(cx, PRODUCT),
        };
        let mut tx = self.begin(cx).await?;
        let mut rows = store::list(&mut tx, &query).await?;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let next_cursor = if more {
            rows.last()
                .map(|(number, _)| URL_SAFE_NO_PAD.encode(number.to_string()))
        } else {
            None
        };
        // The caller's own view of the backlinks, like `usages`: what the graph hides from them
        // is not counted.
        let links = wrapt_graph::LinksQuery {
            direction: wrapt_graph::LinkDirection::In,
            limit: wrapt_graph::LinksQuery::MAX_LIMIT,
            ..wrapt_graph::LinksQuery::default()
        };
        // One batched read for the page: a metric the viewer cannot read is absent from the map,
        // which counts as no backlinks (the single-target read answers `NotFound`).
        let ids: Vec<Uuid> = rows.iter().map(|(_, row)| row.id).collect();
        let by_target = self
            .deps
            .graph
            .links_for_many(&mut tx, cx.principal(), &ids, &links)
            .await
            .map_err(unavailable)?;
        let counts: Vec<u32> = rows
            .iter()
            .map(|(_, row)| {
                let count = by_target.get(&row.id).map_or(0, Vec::len);
                u32::try_from(count).unwrap_or(u32::MAX)
            })
            .collect();
        let items = rows
            .into_iter()
            .zip(counts)
            .map(|((_, row), usage_count)| {
                Ok(MetricSummary {
                    key: row.key,
                    slug: row.slug,
                    namespace: row.namespace,
                    source: source_of(&row.source)?,
                    name: row.name,
                    status: status_of(&row.status)?,
                    current_version: version_u32(row.current_version)?,
                    certified_version: row.certified_version.map(version_u32).transpose()?,
                    owner_id: row.owner_id,
                    tags: row.tags,
                    updated_at: row.updated_at,
                    usage_count,
                })
            })
            .collect::<Result<Vec<_>, AnalyticsError>>()?;
        Ok(MetricList { items, next_cursor })
    }

    async fn versions(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Vec<MetricVersionView>, AnalyticsError> {
        self.enabled(cx)?;
        number_of(key)?;
        let mut tx = self.begin(cx).await?;
        let row = store::fetch(&mut tx, key, false)
            .await?
            .ok_or(AnalyticsError::NotFound)?;
        self.authorize_namespace(cx, &mut tx, PRODUCT, Action::Read, &row.namespace)
            .await?;
        if !may_read(cx, source_of(&row.source)?) {
            return Err(AnalyticsError::Forbidden);
        }
        store::versions(&mut tx, row.id)
            .await?
            .into_iter()
            .map(|v| version_view(&row, v))
            .collect()
    }

    async fn version(
        &self,
        cx: &Ctx,
        key: &str,
        version: u32,
    ) -> Result<MetricVersionView, AnalyticsError> {
        self.enabled(cx)?;
        number_of(key)?;
        let mut tx = self.begin(cx).await?;
        let row = store::fetch(&mut tx, key, false)
            .await?
            .ok_or(AnalyticsError::NotFound)?;
        self.authorize_namespace(cx, &mut tx, PRODUCT, Action::Read, &row.namespace)
            .await?;
        if !may_read(cx, source_of(&row.source)?) {
            return Err(AnalyticsError::Forbidden);
        }
        let n = i32::try_from(version).map_err(|_| AnalyticsError::NotFound)?;
        let stored = store::version(&mut tx, row.id, n)
            .await?
            .ok_or(AnalyticsError::NotFound)?;
        version_view(&row, stored)
    }
}

fn version_view(row: &MetricRow, v: StoredVersion) -> Result<MetricVersionView, AnalyticsError> {
    Ok(MetricVersionView {
        key: row.key.clone(),
        version: version_u32(v.version)?,
        spec: v.spec,
        computation_hash: hex(&v.hash),
        created_by: v.created_by,
        created_at: v.created_at,
    })
}
