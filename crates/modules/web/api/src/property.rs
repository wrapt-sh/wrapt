//! Member-readable property summaries for the frame (plan DT5 D8): never write keys
//! or internal networks.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_analytics_api::{ConsentMode, HostEntry, PropertyKind};

/// The consent policy as the frame shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WebConsentPolicy {
    /// The policy version.
    pub version: u32,
    /// The mode for a region no entry covers.
    pub default_mode: ConsentMode,
    /// Region entries as written.
    pub modes: BTreeMap<String, ConsentMode>,
}

/// A property summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WebProperty {
    /// The slug.
    pub slug: String,
    /// The display name.
    pub name: String,
    /// The kind of source.
    pub kind: PropertyKind,
    /// The identity namespace.
    pub namespace: String,
    /// The IANA time zone of the property's day.
    pub timezone: String,
    /// The hosts with their environments.
    pub hosts: Vec<HostEntry>,
    /// The current browser key (public: the tracker sends it).
    pub browser_key: Option<String>,
    /// The current consent policy.
    pub consent_policy: WebConsentPolicy,
}

/// Whose data the countries of visits come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CountrySource {
    /// A table of DB-IP. Pages that show its countries link to db-ip.com.
    DbIp,
    /// Another table.
    Other,
    /// This server looks up no countries.
    None,
}

/// The properties, by slug.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WebPropertyList {
    /// The properties.
    pub items: Vec<WebProperty>,
    /// Whose data the countries come from; `db_ip` asks for a link to its source.
    pub country_source: CountrySource,
}
