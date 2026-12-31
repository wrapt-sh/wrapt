//! The metric catalog: commands, views and the service trait (plan DT4 D4, D5, D14).

use async_trait::async_trait;
use garde::Validate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp, Version};

use crate::AnalyticsError;
use crate::metric::{Direction, MetricFormat, MetricSource, MetricSpec};

/// The display status of a metric.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MetricStatus {
    /// Never certified.
    Draft,
    /// A version is certified.
    Certified,
    /// No longer recommended; queries still answer.
    Deprecated,
}

impl MetricStatus {
    /// The wire and database text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Certified => "certified",
            Self::Deprecated => "deprecated",
        }
    }
}

/// `POST /analytics/catalog/metrics`: a spec, or YAML (exactly one).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct CreateMetric {
    /// The definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub spec: Option<MetricSpec>,
    /// The definition as YAML.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub yaml: Option<String>,
}

/// `POST /analytics/catalog/metrics/{key}/versions`: a new definition, as a spec or YAML.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct NewMetricVersion {
    /// The definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub spec: Option<MetricSpec>,
    /// The definition as YAML.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub yaml: Option<String>,
}

/// `PATCH /analytics/catalog/metrics/{key}`: display fields and `precompute_segments` only.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, ToSchema, Validate)]
#[serde(deny_unknown_fields)]
pub struct UpdateMetric {
    /// New display name.
    #[serde(default)]
    #[garde(skip)]
    pub name: Option<String>,
    /// New description.
    #[serde(default)]
    #[garde(skip)]
    pub description: Option<String>,
    /// New display format.
    #[serde(default)]
    #[garde(skip)]
    pub format: Option<MetricFormat>,
    /// New owner: a user id or `@handle`.
    #[serde(default)]
    #[garde(skip)]
    pub owner: Option<String>,
    /// New tags (at most 20).
    #[serde(default)]
    #[garde(skip)]
    pub tags: Option<Vec<String>>,
    /// Fields precomputed for certified series (at most 20, DT4b).
    #[serde(default)]
    #[garde(skip)]
    pub precompute_segments: Option<Vec<String>>,
}

/// `GET /analytics/catalog/metrics` filters.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ListMetrics {
    /// Text search over key, slug, name and description.
    #[serde(default)]
    pub q: Option<String>,
    /// One namespace.
    #[serde(default)]
    pub namespace: Option<String>,
    /// One source.
    #[serde(default)]
    pub source: Option<MetricSource>,
    /// One status.
    #[serde(default)]
    pub status: Option<MetricStatus>,
    /// One tag.
    #[serde(default)]
    pub tag: Option<String>,
    /// Keyset cursor.
    #[serde(default)]
    pub cursor: Option<String>,
    /// At most 100.
    #[serde(default)]
    pub limit: Option<u32>,
}

/// One approval of a version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CertificationRecord {
    /// The version approved.
    pub version: u32,
    /// Who approved.
    pub user_id: Uuid,
    /// `owner` or `certifier`.
    pub role: String,
    /// When.
    pub at: Timestamp,
}

/// A metric as the catalog shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MetricView {
    /// The graph entity id.
    pub id: Uuid,
    /// `MET-n`.
    pub key: String,
    /// The slug.
    pub slug: String,
    /// The namespace.
    pub namespace: String,
    /// The source.
    pub source: MetricSource,
    /// Display name.
    pub name: String,
    /// Display description.
    pub description: String,
    /// Display status.
    pub status: MetricStatus,
    /// Which direction is good.
    pub direction: Direction,
    /// The newest version.
    pub current_version: u32,
    /// The certified version, queries serve it by default.
    pub certified_version: Option<u32>,
    /// True when the current version is newer than the certified one.
    pub pending_version: bool,
    /// The owner's user id.
    pub owner_id: Option<Uuid>,
    /// Tags.
    pub tags: Vec<String>,
    /// Fields precomputed for certified series.
    pub precompute_segments: Vec<String>,
    /// The current definition.
    pub spec: MetricSpec,
    /// The same as YAML.
    pub yaml: String,
    /// A one-sentence description of what it computes.
    pub sentence: String,
    /// Approvals of the current version.
    pub certifications: Vec<CertificationRecord>,
    /// The row version, the `ETag` (ADR-0004).
    pub version: Version,
    /// Created.
    pub created_at: Timestamp,
    /// Last changed.
    pub updated_at: Timestamp,
    /// Deprecated.
    pub deprecated_at: Option<Timestamp>,
    /// Things to know before relying on the metric, such as a deprecated event it reads
    /// (PA-FR-13).
    #[serde(default)]
    pub warnings: Vec<MetricWarning>,
}

/// A warning on a metric.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MetricWarning {
    /// `event_deprecated` or `event_blocked`.
    pub code: String,
    /// The event concerned.
    pub event: String,
    /// What to tell the reader.
    pub message: String,
}

/// An event of the catalog: what the registry says about it and what the last seven days show
/// (`GET /analytics/catalog/events`, PA-FR-08).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CatalogEvent {
    /// The identity namespace.
    pub namespace: String,
    /// The event name.
    pub event: String,
    /// Whether the registry has a definition.
    pub registered: bool,
    /// The definition's status; absent for an event the registry does not know.
    pub status: Option<crate::registry::EventStatus>,
    /// What the event means.
    pub description: String,
    /// The owner's user id.
    pub owner_id: Option<Uuid>,
    /// Declared properties.
    pub property_count: u32,
    /// Occurrences in the last seven days (production, no bots, consent not denied).
    pub volume_7d: u64,
    /// Occurrences in the last seven days; the same figure as `volume_7d`.
    pub count: u64,
    /// First seen in that window; absent when not seen in it.
    pub first_seen: Option<Timestamp>,
    /// Last seen in that window; absent when not seen in it.
    pub last_seen: Option<Timestamp>,
}

/// A catalog list row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MetricSummary {
    /// `MET-n`.
    pub key: String,
    /// The slug.
    pub slug: String,
    /// The namespace.
    pub namespace: String,
    /// The source.
    pub source: MetricSource,
    /// Display name.
    pub name: String,
    /// Display status.
    pub status: MetricStatus,
    /// The newest version.
    pub current_version: u32,
    /// The certified version.
    pub certified_version: Option<u32>,
    /// The owner's user id.
    pub owner_id: Option<Uuid>,
    /// Tags.
    pub tags: Vec<String>,
    /// Last changed.
    pub updated_at: Timestamp,
    /// How many entities the caller may see that link to the metric (the length of
    /// `GET …/{key}/usages`, which lists at most 200); 0 for an older client's payload.
    #[serde(default)]
    pub usage_count: u32,
}

/// A page of the catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MetricList {
    /// The rows.
    pub items: Vec<MetricSummary>,
    /// The cursor of the next page.
    pub next_cursor: Option<String>,
}

/// One thing that links to a metric: an experiment, dashboard, tile, alert, loop or any other
/// entity the caller may see.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MetricUsage {
    /// The key of the linking entity, such as `AB-3`.
    pub key: String,
    /// Its title.
    pub title: String,
    /// The module that owns it, such as `ab`.
    pub module: String,
    /// What it is, such as `experiment`.
    pub entity_type: String,
    /// The module's state label for it, when it has one.
    pub state: Option<String>,
    /// The link kind, such as `about`.
    pub kind: String,
    /// When the link was made.
    pub linked_at: String,
}

/// The usages of a metric.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MetricUsages {
    /// Newest link first.
    pub items: Vec<MetricUsage>,
    /// Whether more links exist than the 200 listed.
    pub truncated: bool,
}

/// One stored version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MetricVersionView {
    /// `MET-n`.
    pub key: String,
    /// The version number.
    pub version: u32,
    /// The definition as stored.
    pub spec: MetricSpec,
    /// SHA-256 of its computation fields, lower-case hex.
    pub computation_hash: String,
    /// Who made it.
    pub created_by: Option<Uuid>,
    /// When.
    pub created_at: Timestamp,
}

/// An event name seen recently (`GET /analytics/catalog/events`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SeenEvent {
    /// The event.
    pub event: String,
    /// Occurrences in the last seven days.
    pub count: u64,
    /// First seen in that window.
    pub first_seen: Timestamp,
    /// Last seen.
    pub last_seen: Timestamp,
}

/// One field of the dimension catalog (`GET /analytics/catalog/dimensions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Dimension {
    /// The name to use in a filter or breakdown; `properties.*` stands for any property path.
    pub name: String,
    /// `event`, `property`, `account`, `company` or `person`.
    pub kind: String,
    /// `string`, `number`, `bool`, `date` or `any`.
    pub value_type: String,
    /// What the field holds.
    pub description: String,
}

/// The dimension catalog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DimensionList {
    /// Every field, fixed ones first.
    pub items: Vec<Dimension>,
}

/// The catalog of metric definitions (ADR-0065).
#[wrapt_core::contract]
#[async_trait]
pub trait CatalogService: Send + Sync {
    /// Creates a metric at version 1, `draft`.
    ///
    /// # Errors
    /// Disabled, forbidden, `agent_write_unavailable`, invalid input or a store failure.
    async fn create(&self, cx: &Ctx, command: CreateMetric) -> Result<MetricView, AnalyticsError>;

    /// Adds a version; refused with `no_computation_change` when the computation is the same.
    ///
    /// # Errors
    /// As [`CatalogService::create`], plus not found and a version conflict.
    async fn new_version(
        &self,
        cx: &Ctx,
        key: &str,
        command: NewMetricVersion,
        expected: Version,
    ) -> Result<MetricView, AnalyticsError>;

    /// Changes display fields.
    ///
    /// # Errors
    /// As [`CatalogService::new_version`].
    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: UpdateMetric,
        expected: Version,
    ) -> Result<MetricView, AnalyticsError>;

    /// Records the caller's approval of the current version.
    ///
    /// # Errors
    /// Forbidden, `certifiers_not_configured`, not found, a version conflict or a store failure.
    async fn certify(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Version,
    ) -> Result<MetricView, AnalyticsError>;

    /// Deprecates a metric (its owner or an admin).
    ///
    /// # Errors
    /// Forbidden, not found, a version conflict or a store failure.
    async fn deprecate(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Version,
    ) -> Result<MetricView, AnalyticsError>;

    /// One metric.
    ///
    /// # Errors
    /// Disabled, forbidden, not found or a store failure.
    async fn get(&self, cx: &Ctx, key: &str) -> Result<MetricView, AnalyticsError>;

    /// A page of the catalog.
    ///
    /// # Errors
    /// Disabled, forbidden, invalid filters or a store failure.
    async fn list(&self, cx: &Ctx, filters: ListMetrics) -> Result<MetricList, AnalyticsError>;

    /// Every version of a metric, oldest first.
    ///
    /// # Errors
    /// Disabled, forbidden, not found or a store failure.
    async fn versions(&self, cx: &Ctx, key: &str)
    -> Result<Vec<MetricVersionView>, AnalyticsError>;

    /// One version.
    ///
    /// # Errors
    /// Disabled, forbidden, not found or a store failure.
    async fn version(
        &self,
        cx: &Ctx,
        key: &str,
        version: u32,
    ) -> Result<MetricVersionView, AnalyticsError>;
}
