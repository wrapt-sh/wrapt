//! The configuration contract of Revenue (plan DT7c D17, D12a): seat settings, price and MRR
//! overrides, exclusions, saved segments and the methodology view. Names, never raw ids: rows are
//! addressed by source key; the Stripe ids are secondary detail. Merge-patch bodies leave absent
//! members alone; for a nullable member `null` clears it.

use serde::{Deserialize, Deserializer, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;
use wrapt_core::Timestamp;

use crate::SourceSummary;

/// Deserialises a merge-patch member of a nullable field: absent keeps the value, `null` clears
/// it, a value sets it.
fn clearable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// The connected sources, for the settings screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SourceList {
    /// By key.
    pub items: Vec<SourceSummary>,
}

/// Which rows a configuration list covers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ConfigQuery {
    /// The project (slug or id; ADR-0112) the read is narrowed to; `all` covers every project the
    /// caller reaches. Ignored while project isolation is off.
    pub project: Option<String>,
    /// Only this source (its key).
    pub source: Option<String>,
    /// Only this Stripe subscription (MRR overrides).
    pub subscription: Option<String>,
}

/// How a source's seats are classified (the dbt `seat_settings` dictionary). Its `ETag` is the
/// `version`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SeatSettings {
    /// The source key.
    pub source: String,
    /// The price metadata key that names a seat category (default `product_name`).
    pub seat_metadata_key: String,
    /// Quantities at or above this count as an unlimited line.
    pub unlimited_free_threshold: i64,
    /// Row version, also the `ETag`.
    pub version: i64,
    /// Last change.
    pub updated_at: Timestamp,
}

/// `PATCH /revenue/seat-settings/{source}` (JSON merge patch). `If-Match` is required.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SeatSettingsPatch {
    /// The price metadata key (1 to 100 characters); `null` is treated as absent.
    #[serde(default)]
    pub seat_metadata_key: Option<String>,
    /// The unlimited threshold (at least 0); `null` is treated as absent.
    #[serde(default)]
    pub unlimited_free_threshold: Option<i64>,
}

/// A per-price classification override.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PriceOverride {
    /// Row id.
    pub id: Uuid,
    /// The source key.
    pub source: String,
    /// The Stripe price id.
    pub price_id: String,
    /// The seat category to use instead of the metadata ('' = none).
    pub override_category: String,
    /// The line kind to use (`paid_seat`, `free_seat`, `metered`, `other`; '' = none).
    pub override_kind: String,
    /// Force (`true`) or deny (`false`) the unlimited reading; absent = no override.
    pub override_unlimited: Option<bool>,
    /// Row version, also the `ETag`.
    pub version: i64,
    /// Created.
    pub created_at: Timestamp,
    /// Last change.
    pub updated_at: Timestamp,
}

/// The price overrides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PriceOverrideList {
    /// By source and price.
    pub items: Vec<PriceOverride>,
}

/// `POST /revenue/price-overrides`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreatePriceOverride {
    /// The source key.
    pub source: String,
    /// The Stripe price id.
    pub price_id: String,
    /// See [`PriceOverride::override_category`].
    #[serde(default)]
    pub override_category: Option<String>,
    /// See [`PriceOverride::override_kind`].
    #[serde(default)]
    pub override_kind: Option<String>,
    /// See [`PriceOverride::override_unlimited`].
    #[serde(default)]
    pub override_unlimited: Option<bool>,
}

/// `PATCH /revenue/price-overrides/{id}` (JSON merge patch).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PriceOverridePatch {
    /// The category; `null` clears it.
    #[serde(default, deserialize_with = "clearable")]
    #[schema(value_type = Option<String>)]
    pub override_category: Option<Option<String>>,
    /// The kind; `null` clears it.
    #[serde(default, deserialize_with = "clearable")]
    #[schema(value_type = Option<String>)]
    pub override_kind: Option<Option<String>>,
    /// The unlimited reading; `null` clears it.
    #[serde(default, deserialize_with = "clearable")]
    #[schema(value_type = Option<bool>)]
    pub override_unlimited: Option<Option<bool>>,
}

/// An effective-dated MRR override of one subscription (REV-FR-23): from `effective_from`
/// (inclusive) to `effective_to` (exclusive, open when absent) the subscription's MRR is
/// `mrr_cents`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MrrOverride {
    /// Row id.
    pub id: Uuid,
    /// The source key.
    pub source: String,
    /// The Stripe subscription (secondary detail).
    pub stripe_subscription_id: String,
    /// The Stripe customer of the subscription.
    pub stripe_customer_id: String,
    /// The overriding MRR in minor units.
    pub mrr_cents: i64,
    /// Currency (lower case as Stripe sends it).
    pub currency: String,
    /// First instant the override applies.
    pub effective_from: Timestamp,
    /// First instant it no longer applies; open when absent.
    pub effective_to: Option<Timestamp>,
    /// Why (1 to 500 characters).
    pub reason: String,
    /// A link or note that backs the reason.
    pub evidence: Option<String>,
    /// `api`, `proposal` or `system`.
    pub created_via: String,
    /// Row version, also the `ETag`.
    pub version: i64,
    /// Created.
    pub created_at: Timestamp,
    /// Last change.
    pub updated_at: Timestamp,
}

/// The MRR overrides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MrrOverrideList {
    /// By source, subscription and start.
    pub items: Vec<MrrOverride>,
}

/// `POST /revenue/mrr-overrides`. The customer and, unless given, the currency come from the
/// subscription in `revenue_raw`; a subscription Stripe never reported is `422`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateMrrOverride {
    /// The source key.
    pub source: String,
    /// The Stripe subscription id.
    pub stripe_subscription_id: String,
    /// The overriding MRR in minor units (at least 0).
    pub mrr_cents: i64,
    /// Currency; defaults to the source's.
    #[serde(default)]
    pub currency: Option<String>,
    /// First instant the override applies.
    pub effective_from: Timestamp,
    /// First instant it no longer applies; open when absent. After `effective_from`.
    #[serde(default)]
    pub effective_to: Option<Timestamp>,
    /// Why (1 to 500 characters).
    pub reason: String,
    /// A link or note that backs the reason.
    #[serde(default)]
    pub evidence: Option<String>,
}

/// `PATCH /revenue/mrr-overrides/{id}` (JSON merge patch). The subscription is fixed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MrrOverridePatch {
    /// The overriding MRR in minor units; `null` is treated as absent.
    #[serde(default)]
    pub mrr_cents: Option<i64>,
    /// The start; `null` is treated as absent.
    #[serde(default)]
    pub effective_from: Option<Timestamp>,
    /// The end; `null` opens the range.
    #[serde(default, deserialize_with = "clearable")]
    #[schema(value_type = Option<Timestamp>)]
    pub effective_to: Option<Option<Timestamp>>,
    /// The reason; `null` is treated as absent.
    #[serde(default)]
    pub reason: Option<String>,
    /// The evidence; `null` clears it.
    #[serde(default, deserialize_with = "clearable")]
    #[schema(value_type = Option<String>)]
    pub evidence: Option<Option<String>>,
}

/// A customer-email pattern that is left out of every MRR figure of a source (SQL `LIKE`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Exclusion {
    /// Row id.
    pub id: Uuid,
    /// The source key.
    pub source: String,
    /// The `LIKE` pattern (`%@internal.example`).
    pub pattern: String,
    /// Why.
    pub note: Option<String>,
    /// Row version, also the `ETag`.
    pub version: i64,
    /// Created.
    pub created_at: Timestamp,
    /// Last change.
    pub updated_at: Timestamp,
}

/// The exclusions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ExclusionList {
    /// By source and pattern.
    pub items: Vec<Exclusion>,
}

/// `POST /revenue/exclusions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateExclusion {
    /// The source key.
    pub source: String,
    /// The `LIKE` pattern (1 to 200 characters).
    pub pattern: String,
    /// Why.
    #[serde(default)]
    pub note: Option<String>,
}

/// `PATCH /revenue/exclusions/{id}` (JSON merge patch).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ExclusionPatch {
    /// The pattern; `null` is treated as absent.
    #[serde(default)]
    pub pattern: Option<String>,
    /// The note; `null` clears it.
    #[serde(default, deserialize_with = "clearable")]
    #[schema(value_type = Option<String>)]
    pub note: Option<Option<String>>,
}

/// The filters of a saved segment (plan D17): the customer list's own filters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SegmentFilter {
    /// A source key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// A plan name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// `month`, `quarter` or `year`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval: Option<String>,
    /// Smallest seat count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seats_min: Option<i64>,
    /// Largest seat count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seats_max: Option<i64>,
    /// Smallest MRR in minor units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mrr_min: Option<i64>,
    /// Largest MRR in minor units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mrr_max: Option<i64>,
    /// First day of the first-payment month (`YYYY-MM-DD`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cohort: Option<String>,
    /// Only linked (`true`) or unlinked (`false`) customers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mapped: Option<bool>,
}

/// A saved filter of the customer and movement lists (`segment=<id>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Segment {
    /// Row id.
    pub id: Uuid,
    /// The name (1 to 100 characters).
    pub name: String,
    /// The filters.
    pub filter: SegmentFilter,
    /// Whether the caller created it (only its creator or an admin changes it).
    pub mine: bool,
    /// Row version, also the `ETag`.
    pub version: i64,
    /// Created.
    pub created_at: Timestamp,
    /// Last change.
    pub updated_at: Timestamp,
}

/// The segments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SegmentList {
    /// By name.
    pub items: Vec<Segment>,
}

/// `POST /revenue/segments`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSegment {
    /// The name.
    pub name: String,
    /// The filters.
    #[serde(default)]
    pub filter: SegmentFilter,
}

/// `PATCH /revenue/segments/{id}` (JSON merge patch; `filter` is replaced as a whole).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SegmentPatch {
    /// The name; `null` is treated as absent.
    #[serde(default)]
    pub name: Option<String>,
    /// The filters; `null` is treated as absent.
    #[serde(default)]
    pub filter: Option<SegmentFilter>,
}

/// One variable of the dbt project, as the build passes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MethodologyVar {
    /// The variable.
    pub name: String,
    /// Its value (text, number, boolean or a list of text).
    #[schema(value_type = Value)]
    pub value: serde_json::Value,
}

/// A recorded change of the methodology (REV-FR-09).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MethodologyChange {
    /// Row id.
    pub id: Uuid,
    /// One line.
    pub summary: String,
    /// Free structured detail.
    #[schema(value_type = Object)]
    pub details: serde_json::Value,
    /// Hash of the dbt variables when it was recorded.
    pub dbt_vars_hash: Option<String>,
    /// When.
    pub created_at: Timestamp,
}

/// The methodology: what the build computes with and how it changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Methodology {
    /// The variables of the dbt project.
    pub vars: Vec<MethodologyVar>,
    /// Hash of the variables (SHA-256, hex).
    pub vars_hash: String,
    /// The tests that gate a publish.
    pub critical_tests: Vec<String>,
    /// Recorded changes, newest first.
    pub changes: Vec<MethodologyChange>,
}

/// `POST /revenue/methodology/changes` (admin).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RecordMethodologyChange {
    /// One line (1 to 300 characters).
    pub summary: String,
    /// Free structured detail.
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    pub details: Option<serde_json::Value>,
}
