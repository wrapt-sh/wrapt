//! Channel rule sets (plan DT5 D4) as the REST API shows them.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_analytics_api::ChannelRule;
use wrapt_core::Timestamp;

/// A channel rule set with its version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ChannelRules {
    /// The version (`ETag`); 1 is the built-in default.
    pub version: u32,
    /// Whether this is the built-in default (version 1).
    pub is_default: bool,
    /// The rules, in order; a session matching none is `Other`.
    pub rules: Vec<ChannelRule>,
    /// When the version was saved; absent for the built-in default.
    pub created_at: Option<Timestamp>,
    /// Who saved it; absent for the built-in default.
    pub created_by: Option<Uuid>,
}

/// One saved version in the history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ChannelRuleVersion {
    /// The version.
    #[serde(flatten)]
    pub rules: ChannelRules,
    /// Whether it is the active version.
    pub active: bool,
}

/// The versions, newest first, at most 50.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ChannelRuleVersions {
    /// The versions.
    pub items: Vec<ChannelRuleVersion>,
}

/// The body of `POST /web/properties/{property}/channel-rules/versions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate, ToSchema)]
#[garde(allow_unvalidated)]
#[serde(deny_unknown_fields)]
pub struct SaveChannelRules {
    /// The complete new rule list.
    pub rules: Vec<ChannelRule>,
}
