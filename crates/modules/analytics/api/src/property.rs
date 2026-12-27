//! Properties and their admin API bodies (WEB-FR-01 to 03, ADR-0068): a property is a website, an
//! app or a server source with its hosts, keys, internal networks and versioned consent policy.

use std::collections::BTreeMap;

use garde::Validate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Timestamp, Version};

/// What kind of source a property is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PropertyKind {
    /// A website measured by the first-party tracker.
    Web,
    /// A mobile or desktop app.
    App,
    /// A server-side source writing with a write key.
    Server,
}

impl PropertyKind {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::App => "app",
            Self::Server => "server",
        }
    }

    /// Parses the stored value.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "web" => Some(Self::Web),
            "app" => Some(Self::App),
            "server" => Some(Self::Server),
            _ => None,
        }
    }
}

/// How a region treats measurement before consent (ADR-0068).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConsentMode {
    /// Stored only when the visitor granted analytics consent.
    ConsentRequired,
    /// Cookieless, exempt measurement without identifiers.
    ExemptMeasurement,
    /// Stored with identifiers; consent is recorded but not required.
    Full,
}

impl ConsentMode {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ConsentRequired => "consent_required",
            Self::ExemptMeasurement => "exempt_measurement",
            Self::Full => "full",
        }
    }

    /// Parses the stored value.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "consent_required" => Some(Self::ConsentRequired),
            "exempt_measurement" => Some(Self::ExemptMeasurement),
            "full" => Some(Self::Full),
            _ => None,
        }
    }
}

/// A host a property accepts events from. A leading `*.` is a wildcard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HostEntry {
    /// The lower-case host name, such as `www.shop.example` or `*.shop.example`.
    pub host: String,
    /// The environment events from this host belong to (`production` when omitted).
    #[serde(default = "default_environment")]
    pub environment: String,
}

fn default_environment() -> String {
    "production".to_owned()
}

/// A browser key: public, sent by the tracker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BrowserKeyInfo {
    /// The key.
    pub key: String,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it stops being accepted; absent for the current key.
    pub expires_at: Option<Timestamp>,
}

/// A server write key. The secret is shown once, at creation ([`NewWriteKey`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WriteKeyInfo {
    /// The key's id.
    pub id: Uuid,
    /// What the key is for.
    pub label: String,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it was revoked, if it was.
    pub revoked_at: Option<Timestamp>,
}

/// One version of a property's consent policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ConsentPolicy {
    /// The version, from 1.
    pub version: u32,
    /// The mode for a region that no entry covers.
    pub default_mode: ConsentMode,
    /// Region entries as written: country codes (`DE`), subdivisions (`US-CA`) and the groups
    /// `EEA`, `UK` and `CH`.
    pub modes: BTreeMap<String, ConsentMode>,
    /// When this version was set.
    pub created_at: Timestamp,
}

/// The project a row belongs to (ADR-0112): id, slug and name. Shown only while projects are
/// isolated; while isolation is off the field is absent and nothing else changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = AnalyticsProjectRef)]
pub struct ProjectRef {
    /// The project's id.
    pub id: Uuid,
    /// The project's slug.
    pub slug: String,
    /// The project's name.
    pub name: String,
}

/// A property with everything the admin API shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Property {
    /// The numeric id (the ClickHouse `property_id`).
    pub id: u16,
    /// The unique slug used in URLs.
    pub slug: String,
    /// The display name.
    pub name: String,
    /// The kind of source.
    pub kind: PropertyKind,
    /// The identity namespace (person ids are derived inside it).
    pub namespace: String,
    /// The home project (ADR-0112); absent while project isolation is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectRef>,
    /// The home project's id for in-process callers (events stamp it); never serialized, so the
    /// API does not change while project isolation is off. `None` for a row with no project.
    #[serde(skip)]
    pub project_id: Option<Uuid>,
    /// The IANA time zone that defines the property's day.
    pub timezone: String,
    /// The cookie domain, if cookies are set on a parent domain.
    pub cookie_domain: Option<String>,
    /// The hosts events are accepted from.
    pub hosts: Vec<HostEntry>,
    /// The current browser key and any previous key still in its overlap.
    pub browser_keys: Vec<BrowserKeyInfo>,
    /// The server write keys (never their secrets).
    pub write_keys: Vec<WriteKeyInfo>,
    /// CIDR ranges whose traffic is marked internal.
    pub internal_networks: Vec<String>,
    /// The current consent policy.
    pub consent_policy: ConsentPolicy,
    /// The row version (`ETag`).
    pub version: Version,
    /// When the property was created.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
}

/// The properties, by slug.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PropertyList {
    /// The properties.
    pub items: Vec<Property>,
}

/// A write key with its secret, returned once when the key is created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NewWriteKey {
    /// The key's id.
    pub id: Uuid,
    /// What the key is for.
    pub label: String,
    /// The secret. It cannot be shown again.
    pub secret: String,
    /// When it was created.
    pub created_at: Timestamp,
}

/// A created property with its first server write key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CreatedProperty {
    /// The property.
    pub property: Property,
    /// The first write key; its secret is shown only here.
    pub write_key: NewWriteKey,
}

/// The body of `POST /api/v1/analytics/properties`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateProperty {
    /// The slug: lower-case letters, digits and hyphens, at most 63 characters.
    #[garde(length(min = 1, max = 63))]
    pub slug: String,
    /// The display name, 1 to 200 characters.
    #[garde(length(min = 1, max = 200))]
    pub name: String,
    /// The kind of source.
    #[garde(skip)]
    pub kind: PropertyKind,
    /// The identity namespace; the slug when omitted.
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 100)))]
    pub namespace: Option<String>,
    /// The IANA time zone; `UTC` when omitted.
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 64)))]
    pub timezone: Option<String>,
    /// The cookie domain.
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 253)))]
    pub cookie_domain: Option<String>,
    /// The hosts events are accepted from.
    #[serde(default)]
    #[garde(length(max = 100))]
    pub hosts: Vec<HostEntry>,
    /// CIDR ranges of internal traffic.
    #[serde(default)]
    #[garde(length(max = 100))]
    pub internal_networks: Vec<String>,
    /// The label of the first write key; `default` when omitted.
    #[serde(default)]
    #[garde(inner(length(min = 1, max = 200)))]
    pub write_key_label: Option<String>,
}

/// The body of `PATCH /api/v1/analytics/properties/{slug}` (a JSON merge patch). The slug, kind
/// and namespace never change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateProperty {
    /// A new display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(inner(length(min = 1, max = 200)))]
    pub name: Option<String>,
    /// A new IANA time zone. It applies to days that have not started yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(inner(length(min = 1, max = 64)))]
    pub timezone: Option<String>,
    /// A new cookie domain; `null` clears it.
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    #[garde(skip)]
    pub cookie_domain: Option<Option<String>>,
    /// The complete new host list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(inner(length(max = 100)))]
    pub hosts: Option<Vec<HostEntry>>,
    /// The complete new list of internal CIDR ranges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[garde(inner(length(max = 100)))]
    pub internal_networks: Option<Vec<String>>,
}

fn double_option<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// The body of `POST /api/v1/analytics/properties/{slug}/write-keys`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateWriteKey {
    /// What the key is for, 1 to 200 characters.
    #[garde(length(min = 1, max = 200))]
    pub label: String,
}

/// The body of `POST /api/v1/analytics/properties/{slug}/consent-policies`: sets the next
/// version of the policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetConsentPolicy {
    /// The mode for a region that no entry covers. May instead be given as the `default` entry
    /// of `modes`.
    #[serde(default)]
    #[garde(skip)]
    pub default_mode: Option<ConsentMode>,
    /// Region entries: country codes, `CC-SUB` subdivisions, the groups `EEA`, `UK` and `CH`.
    #[serde(default)]
    #[garde(length(max = 500))]
    pub modes: BTreeMap<String, ConsentMode>,
}
