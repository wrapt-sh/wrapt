//! The configuration snapshot the ingestion edge pulls from the monolith (plan DT3 D2): the
//! properties with their hosts, keys and expanded consent policies, the daily salts, the trailing
//! peak rates and the forward goals. The edge never reads Postgres; this document is all it knows.
//! Browser keys are public; server write keys appear only as SHA-256 hashes; salts are secret and
//! short-lived.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::Timestamp;

use crate::property::{ConsentMode, HostEntry, PropertyKind};
use crate::registry::{EventStatus, PiiClass, PiiRule, PropertyType};

/// The version of this document's shape. The edge refuses a newer one. Version 2 added
/// `registry` (DT6b I2); a version 1 document reads as an empty registry.
pub const SNAPSHOT_SCHEMA_VERSION: u32 = 2;

/// The whole snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollectSnapshot {
    /// The shape version ([`SNAPSHOT_SCHEMA_VERSION`]).
    pub schema_version: u32,
    /// When the snapshot was built.
    pub generated_at: Timestamp,
    /// Every property.
    pub properties: Vec<SnapshotProperty>,
    /// The daily salts of the cookieless visitor hash.
    pub salts: Vec<SnapshotSalt>,
    /// The trailing seven-day peak rates.
    pub peak_rates: Vec<SnapshotPeakRate>,
    /// Conversion goals that may be forwarded to ad platforms (empty until destinations exist).
    pub forward_goals: Vec<ForwardGoal>,
    /// The event registry of every namespace that has one (PA-FR-09). A namespace without
    /// definitions is absent: its events are all `unplanned`.
    #[serde(default)]
    pub registry: Vec<SnapshotRegistry>,
    /// Whether the edge should keep accepting events. False once an Analytics purge has begun
    /// (the edge flushes its sinks and reports `quiesced`); true otherwise and in any snapshot
    /// that does not carry the field (PL7, ADR-0115).
    #[serde(default = "accepting_default")]
    pub accepting: bool,
}

const fn accepting_default() -> bool {
    true
}

/// One namespace's event registry as the edge needs it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SnapshotRegistry {
    /// The identity namespace.
    pub namespace: String,
    /// In strict mode the edge drops unplanned events and violations.
    pub strict: bool,
    /// The newest tracking plan version.
    pub version: u32,
    /// The definitions.
    pub events: Vec<RegistryEvent>,
}

/// An event definition as the edge checks events against it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RegistryEvent {
    /// The event name.
    pub name: String,
    /// The status.
    pub status: EventStatus,
    /// A deprecated event is blocked from this time on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_after: Option<Timestamp>,
    /// The declared properties.
    #[serde(default)]
    pub properties: Vec<RegistryProperty>,
}

/// A declared property as the edge checks it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RegistryProperty {
    /// The property name.
    pub name: String,
    /// The type a value must have.
    pub value_type: PropertyType,
    /// A missing or `null` value is a violation.
    #[serde(default)]
    pub required: bool,
    /// When not empty, the only values allowed.
    #[serde(default)]
    pub allowed_values: Vec<String>,
    /// The PII class.
    #[serde(default)]
    pub pii_class: PiiClass,
    /// What to do with a `pii` value.
    #[serde(default)]
    pub pii_rule: PiiRule,
}

/// A property as the edge needs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotProperty {
    /// The numeric property id.
    pub id: u16,
    /// The slug.
    pub slug: String,
    /// The kind of source.
    pub kind: PropertyKind,
    /// The identity namespace.
    pub namespace: String,
    /// The IANA time zone that defines the property's day.
    pub timezone: String,
    /// The cookie domain, if any.
    pub cookie_domain: Option<String>,
    /// The accepted hosts with their environments.
    pub hosts: Vec<HostEntry>,
    /// The browser keys valid now; an expired overlap key is not listed.
    pub browser_keys: Vec<SnapshotBrowserKey>,
    /// SHA-256 of each active server write key, as lower-case hex.
    pub write_key_hashes: Vec<String>,
    /// CIDR ranges of internal traffic.
    pub internal_networks: Vec<String>,
    /// The current consent policy with its regions expanded.
    pub consent_policy: SnapshotConsentPolicy,
}

/// A browser key valid now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotBrowserKey {
    /// The key.
    pub key: String,
    /// When it stops being valid; absent for the current key.
    pub expires_at: Option<Timestamp>,
}

/// A consent policy with groups expanded to countries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotConsentPolicy {
    /// The policy version.
    pub version: u32,
    /// The mode for a region no entry covers.
    pub default_mode: ConsentMode,
    /// Modes by country code (`DE`) and subdivision code (`US-CA`). The lookup order is
    /// subdivision, country, then `default_mode`; an explicit country entry wins over a group.
    pub modes: BTreeMap<String, ConsentMode>,
}

/// A daily salt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotSalt {
    /// The property the salt belongs to.
    pub property_id: u16,
    /// The local day (in the property's time zone), `YYYY-MM-DD`.
    pub day: String,
    /// The 128-bit salt, base64.
    pub salt: String,
}

/// A property's trailing seven-day peak rate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotPeakRate {
    /// The property.
    pub property_id: u16,
    /// The highest per-minute event count of the last seven days, per second.
    pub events_per_second: f64,
}

/// What a forward goal matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwardGoalKind {
    /// An event name.
    Event,
    /// A `$pageview` path pattern.
    Path,
}

/// A conversion that may be forwarded to an ad platform when the visitor consented.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardGoal {
    /// The property the goal belongs to.
    pub property_id: u16,
    /// What `pattern` matches.
    pub kind: ForwardGoalKind,
    /// The event name or path pattern.
    pub pattern: String,
}
