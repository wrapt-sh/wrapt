//! Version-one event payloads (ADR-0006, DT7c D20, PRD-09 section 10). All carry the data class
//! `revenue`. No payload carries a customer name, email or address; customers are identified by
//! `source_id` and the Stripe customer id, accounts and companies by reference.
//!
//! New fields added to a published version must be optional or `#[serde(default)]`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Timestamp;

/// Every event type this module emits and its payload version, for the registry and its tests.
pub const EVENT_TYPES: &[(&str, u16)] = &[
    ("revenue.source.connected", 1),
    ("revenue.source.paused", 1),
    ("revenue.source.resumed", 1),
    ("revenue.backfill.completed", 1),
    ("revenue.sync.failed", 1),
    ("revenue.build.published", 1),
    ("revenue.build.failed", 1),
    ("revenue.tests.failed", 1),
    ("revenue.movement.recorded", 1),
    ("revenue.movement.restated", 1),
    ("revenue.customer.mrr_changed", 1),
    ("revenue.customer.mapped", 1),
    ("revenue.override.created", 1),
    ("revenue.override.changed", 1),
    ("revenue.override.deleted", 1),
    ("revenue.methodology.changed", 1),
    ("revenue.price.changed", 1),
];

/// The kind of a customer-level MRR movement (PRD-09 section 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MovementType {
    /// First paid subscription.
    New,
    /// MRR went up.
    Expansion,
    /// MRR went down.
    Contraction,
    /// MRR went to zero.
    Churn,
    /// Paying again after a churn.
    Reactivation,
}

/// The billing interval of the subscription behind a movement or a customer state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BillingInterval {
    /// Monthly.
    Month,
    /// Quarterly.
    Quarter,
    /// Yearly.
    Year,
}

/// How a restated movement differs from what was reported (D14).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RestatementChange {
    /// A movement in the past that was not known before.
    Added,
    /// A known movement changed its kind, time or amounts.
    Corrected,
    /// A known movement is no longer in the build.
    Retracted,
}

/// Payload of `revenue.source.connected`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourceConnectedV1 {
    /// Row id.
    #[schemars(with = "String")]
    pub source_id: Uuid,
    /// Short key.
    pub key: String,
    /// Label.
    pub label: String,
    /// Stripe account id.
    pub stripe_account_id: String,
    /// Reporting currency.
    pub currency: String,
}

/// Payload of `revenue.source.paused`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourcePausedV1 {
    /// Row id.
    #[schemars(with = "String")]
    pub source_id: Uuid,
    /// Short key.
    pub key: String,
    /// `admin`, `invalid_credentials` or `failures`.
    pub cause: String,
    /// Free text from an admin.
    #[serde(default)]
    pub reason: Option<String>,
}

/// Payload of `revenue.source.resumed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourceResumedV1 {
    /// Row id.
    #[schemars(with = "String")]
    pub source_id: Uuid,
    /// Short key.
    pub key: String,
}

/// Payload of `revenue.backfill.completed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BackfillCompletedV1 {
    /// Row id.
    #[schemars(with = "String")]
    pub source_id: Uuid,
    /// Short key.
    pub key: String,
    /// The object kinds that were backfilled.
    pub object_kinds: Vec<String>,
    /// Objects written.
    pub objects: i64,
    /// When the backfill started.
    #[schemars(with = "String")]
    pub started_at: Timestamp,
}

/// Payload of `revenue.sync.failed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SyncFailedV1 {
    /// Row id.
    #[schemars(with = "String")]
    pub source_id: Uuid,
    /// Short key.
    pub key: String,
    /// `webhook`, `cursor`, `credentials` or `drift`.
    pub kind: String,
    /// Failures since the last success.
    pub consecutive_failures: i32,
    /// Drift ratio, for `drift`.
    #[serde(default)]
    pub drift_ratio: Option<f64>,
    /// Since when it fails.
    #[schemars(with = "String")]
    pub since: Timestamp,
}

/// Payload of `revenue.build.published`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BuildPublishedV1 {
    /// Row id.
    #[schemars(with = "String")]
    pub build_id: Uuid,
    /// Build number.
    pub number: i64,
    /// `incremental`, `nightly` or `manual`.
    pub kind: String,
    /// Raw data up to this instant is in the build.
    #[schemars(with = "String")]
    pub data_through: Timestamp,
    /// Models that ran.
    pub models_ok: i32,
    /// Passed tests.
    pub tests_passed: i32,
    /// Tests that warned.
    pub tests_warned: i32,
}

/// Payload of `revenue.build.failed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BuildFailedV1 {
    /// Row id.
    #[schemars(with = "String")]
    pub build_id: Uuid,
    /// Build number.
    pub number: i64,
    /// `runner_unavailable`, `dbt_run_failed`, `tests_failed`, `publish_failed` or `timeout`.
    pub error_code: String,
    /// A short summary, never customer data.
    pub error_summary: String,
}

/// Payload of `revenue.tests.failed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TestsFailedV1 {
    /// Row id.
    #[schemars(with = "String")]
    pub build_id: Uuid,
    /// Build number.
    pub number: i64,
    /// Failed tests.
    pub tests_failed: i32,
    /// Names of the failed tests (at most 20).
    pub failed: Vec<String>,
}

/// Payload of `revenue.movement.recorded`: a movement effective within the recorded window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MovementRecordedV1 {
    /// Row id of the source.
    #[schemars(with = "String")]
    pub source_id: Uuid,
    /// Stripe customer id.
    pub stripe_customer_id: String,
    /// `<namespace>:<account_id>` when mapped.
    #[serde(default)]
    pub account_ref: Option<String>,
    /// CRM company id (UUID text) when mapped.
    #[serde(default)]
    pub company_ref: Option<String>,
    /// Stable id of what caused the movement (D14).
    pub movement_id: String,
    /// The kind.
    pub movement_type: MovementType,
    /// MRR change in minor units.
    pub mrr_delta_cents: i64,
    /// Customer MRR before, minor units.
    pub mrr_before_cents: i64,
    /// Customer MRR after, minor units.
    pub mrr_after_cents: i64,
    /// Currency.
    pub currency: String,
    /// When it took effect.
    #[schemars(with = "String")]
    pub effective_at: Timestamp,
    /// Interval of the subscription.
    #[serde(default)]
    pub billing_interval: Option<BillingInterval>,
    /// True for revenue-stopped churn inferred from missing payments.
    pub inferred: bool,
    /// Ledger revision, monotonic per customer (D15 `as_of`).
    #[schemars(with = "String")]
    pub revision_at: Timestamp,
    /// Contraction threshold the CRM rule L-8 applies, minor units (`revenue.l8_threshold_cents`).
    #[serde(default)]
    pub l8_threshold_cents: Option<i64>,
}

/// Payload of `revenue.movement.restated`: history changed; never alerts (REV-FR-29).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MovementRestatedV1 {
    /// How it differs from what was reported.
    pub change: RestatementChange,
    /// Row id of the source.
    #[schemars(with = "String")]
    pub source_id: Uuid,
    /// Stripe customer id.
    pub stripe_customer_id: String,
    /// `<namespace>:<account_id>` when mapped.
    #[serde(default)]
    pub account_ref: Option<String>,
    /// CRM company id (UUID text) when mapped.
    #[serde(default)]
    pub company_ref: Option<String>,
    /// Stable id of what caused the movement (D14).
    pub movement_id: String,
    /// The kind.
    pub movement_type: MovementType,
    /// MRR change in minor units (zero for a retraction).
    pub mrr_delta_cents: i64,
    /// Customer MRR before, minor units.
    pub mrr_before_cents: i64,
    /// Customer MRR after, minor units.
    pub mrr_after_cents: i64,
    /// Currency.
    pub currency: String,
    /// When it took effect.
    #[schemars(with = "String")]
    pub effective_at: Timestamp,
    /// Interval of the subscription.
    #[serde(default)]
    pub billing_interval: Option<BillingInterval>,
    /// True for inferred churn.
    pub inferred: bool,
    /// Ledger revision, monotonic per customer.
    #[schemars(with = "String")]
    pub revision_at: Timestamp,
}

/// Payload of `revenue.customer.mrr_changed`: a customer's current state changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CustomerMrrChangedV1 {
    /// Row id of the source.
    #[schemars(with = "String")]
    pub source_id: Uuid,
    /// Stripe customer id.
    pub stripe_customer_id: String,
    /// `<namespace>:<account_id>` when mapped.
    #[serde(default)]
    pub account_ref: Option<String>,
    /// CRM company id (UUID text) when mapped.
    #[serde(default)]
    pub company_ref: Option<String>,
    /// MRR before, minor units.
    pub mrr_before_cents: i64,
    /// MRR after, minor units.
    pub mrr_after_cents: i64,
    /// Currency.
    pub currency: String,
    /// `active`, `trialing`, `past_due`, `churned` and so on.
    pub status: String,
    /// Plan key.
    #[serde(default)]
    pub plan: Option<String>,
    /// Interval of the subscription.
    #[serde(default)]
    pub billing_interval: Option<BillingInterval>,
    /// Paid seats.
    #[serde(default)]
    pub seats: Option<i64>,
    /// First paid instant.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub paying_since: Option<Timestamp>,
    /// Revision of the customer state, monotonic (D15 `as_of`).
    #[schemars(with = "String")]
    pub revision_at: Timestamp,
}

/// Payload of `revenue.customer.mapped` (OR-3): a customer link changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CustomerMappedV1 {
    /// Row id of the source.
    #[schemars(with = "String")]
    pub source_id: Uuid,
    /// Stripe customer id.
    pub stripe_customer_id: String,
    /// Account reference before.
    #[serde(default)]
    pub old_account_ref: Option<String>,
    /// Account reference after.
    #[serde(default)]
    pub new_account_ref: Option<String>,
    /// CRM company id (UUID text) before.
    #[serde(default)]
    pub old_company_ref: Option<String>,
    /// CRM company id (UUID text) after.
    #[serde(default)]
    pub new_company_ref: Option<String>,
    /// Method of the new account link.
    #[serde(default)]
    pub account_method: Option<String>,
    /// Method of the new company link.
    #[serde(default)]
    pub company_method: Option<String>,
    /// Revision of the customer state (D15 `as_of`).
    #[schemars(with = "String")]
    pub revision_at: Timestamp,
}

/// What an override overrides (PRD-09 REV-FR-23, D17).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OverrideKind {
    /// A per-price classification override.
    Price,
    /// An effective-dated MRR override of one subscription.
    Mrr,
}

/// Payload of `revenue.override.created`: a price or an MRR override. `price_id` is set for
/// `price`; `stripe_subscription_id` and the MRR fields for `mrr`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OverrideCreatedV1 {
    /// Which kind of override.
    pub kind: OverrideKind,
    /// Row id of the source.
    #[schemars(with = "String")]
    pub source_id: Uuid,
    /// Stripe price id (`price`).
    #[serde(default)]
    pub price_id: Option<String>,
    /// Stripe subscription id (`mrr`).
    #[serde(default)]
    pub stripe_subscription_id: Option<String>,
    /// Stripe customer id (`mrr`).
    #[serde(default)]
    pub stripe_customer_id: Option<String>,
    /// Overridden MRR in minor units (`mrr`).
    #[serde(default)]
    pub mrr_cents: Option<i64>,
    /// Currency (`mrr`).
    #[serde(default)]
    pub currency: Option<String>,
    /// First instant the override applies (`mrr`).
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub effective_from: Option<Timestamp>,
    /// Exclusive end, open when absent (`mrr`).
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub effective_to: Option<Timestamp>,
    /// Category set by the override.
    #[serde(default)]
    pub override_category: Option<String>,
    /// Kind set by the override.
    #[serde(default)]
    pub override_kind: Option<String>,
    /// Unlimited flag set by the override.
    #[serde(default)]
    pub override_unlimited: Option<bool>,
}

/// One changed field of an override: `{from, to}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OverrideChange {
    /// Before.
    #[serde(default)]
    pub from: Option<String>,
    /// After.
    #[serde(default)]
    pub to: Option<String>,
}

/// Payload of `revenue.override.changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OverrideChangedV1 {
    /// Which kind of override.
    pub kind: OverrideKind,
    /// Row id of the source.
    #[schemars(with = "String")]
    pub source_id: Uuid,
    /// Stripe price id (`price`).
    #[serde(default)]
    pub price_id: Option<String>,
    /// Stripe subscription id (`mrr`).
    #[serde(default)]
    pub stripe_subscription_id: Option<String>,
    /// Changed fields by name (`override_category`, `override_kind`, `override_unlimited` for a
    /// price; `mrr_cents`, `effective_from`, `effective_to`, `reason` for an MRR override).
    pub changes: std::collections::BTreeMap<String, OverrideChange>,
}

/// Payload of `revenue.override.deleted`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OverrideDeletedV1 {
    /// Which kind of override.
    pub kind: OverrideKind,
    /// Row id of the source.
    #[schemars(with = "String")]
    pub source_id: Uuid,
    /// Stripe price id (`price`).
    #[serde(default)]
    pub price_id: Option<String>,
    /// Stripe subscription id (`mrr`).
    #[serde(default)]
    pub stripe_subscription_id: Option<String>,
}

/// Payload of `revenue.methodology.changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MethodologyChangedV1 {
    /// Row id of the change.
    #[schemars(with = "String")]
    pub change_id: Uuid,
    /// A one-line summary.
    pub summary: String,
    /// Hash of the dbt vars after the change, when it changed them.
    #[serde(default)]
    pub dbt_vars_hash: Option<String>,
}

/// What happened to a catalog price (`revenue.price.changed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PriceChange {
    /// The price appeared in the catalog.
    Created,
    /// The price or its product changed (nickname, currency options, product name or unit label).
    Updated,
    /// The price was archived in Stripe.
    Archived,
}

/// Payload of `revenue.price.changed`: one price of one source changed. Carries ids and a hash,
/// never a customer; consumers re-read the price through `RevenueCatalog`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PriceChangedV1 {
    /// Row id of the source.
    #[schemars(with = "String")]
    pub source_id: Uuid,
    /// Short key of the source.
    pub source_key: String,
    /// Stripe price id.
    pub price_id: String,
    /// Stripe product id.
    pub product_id: String,
    /// What happened.
    pub change: PriceChange,
    /// Hash of the price's current snapshot fields.
    pub snapshot_hash: String,
}
