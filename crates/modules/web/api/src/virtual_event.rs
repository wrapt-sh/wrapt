//! Virtual events (plan DT5 D3): an event defined by rules over autocapture properties,
//! computed at query time.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_analytics_api::{EventMatch, MatchOp};
use wrapt_core::{Timestamp, Version};

/// The autocapture event a virtual event refines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
pub enum VirtualEventBase {
    /// A click.
    #[serde(rename = "$click")]
    Click,
    /// A form submission.
    #[serde(rename = "$form_submit")]
    FormSubmit,
}

impl VirtualEventBase {
    /// The stored and tracked event name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Click => "$click",
            Self::FormSubmit => "$form_submit",
        }
    }

    /// Parses the stored value.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "$click" => Some(Self::Click),
            "$form_submit" => Some(Self::FormSubmit),
            _ => None,
        }
    }
}

/// What a rule reads: an autocapture property, or the page path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuleField {
    /// The `data-track` attribute.
    DataTrack,
    /// The element id.
    ElId,
    /// The element text.
    Text,
    /// The form id.
    FormId,
    /// The host of a clicked link.
    LinkHost,
    /// The path of a clicked link.
    LinkPath,
    /// The page path.
    Path,
}

impl RuleField {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DataTrack => "data_track",
            Self::ElId => "el_id",
            Self::Text => "text",
            Self::FormId => "form_id",
            Self::LinkHost => "link_host",
            Self::LinkPath => "link_path",
            Self::Path => "path",
        }
    }

    /// The field name in an event match: `path`, or `properties.<name>`.
    #[must_use]
    pub fn match_field(self) -> String {
        match self {
            Self::Path => "path".to_owned(),
            other => format!("properties.{}", other.as_str()),
        }
    }
}

/// One rule of a virtual event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VirtualEventRule {
    /// What the rule reads.
    pub field: RuleField,
    /// The comparison.
    pub op: MatchOp,
    /// The value, 1 to 200 characters.
    pub value: String,
}

/// A virtual event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VirtualEvent {
    /// The slug, unique within the property and immutable.
    pub slug: String,
    /// The display name.
    pub name: String,
    /// A description (empty when none).
    pub description: String,
    /// The autocapture event it refines.
    pub event: VirtualEventBase,
    /// The rules (AND), 1 to 10.
    pub rules: Vec<VirtualEventRule>,
    /// The event match the rules resolve to.
    pub matches: EventMatch,
    /// The row version (`ETag`).
    pub version: Version,
    /// When it was created.
    pub created_at: Timestamp,
    /// The user who created it.
    pub created_by: Uuid,
    /// When it last changed.
    pub updated_at: Timestamp,
    /// The user who last changed it.
    pub updated_by: Uuid,
    /// When it was archived, if it was.
    pub archived_at: Option<Timestamp>,
}

/// The virtual events of a property.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VirtualEventList {
    /// The virtual events, by name.
    pub items: Vec<VirtualEvent>,
}

/// The body of `POST /web/properties/{property}/virtual-events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate, ToSchema)]
#[garde(allow_unvalidated)]
#[serde(deny_unknown_fields)]
pub struct CreateVirtualEvent {
    /// The slug (`^[a-z][a-z0-9_]{0,63}$`, never starting with `$`).
    pub slug: String,
    /// The display name, 1 to 120 characters.
    pub name: String,
    /// A description, at most 500 characters.
    #[serde(default)]
    pub description: String,
    /// The autocapture event it refines.
    pub event: VirtualEventBase,
    /// The rules, 1 to 10.
    pub rules: Vec<VirtualEventRule>,
}

/// The body of `PATCH /web/properties/{property}/virtual-events/{slug}` (a merge patch). The
/// slug is immutable: naming it is refused.
#[derive(
    Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, garde::Validate, ToSchema,
)]
#[garde(allow_unvalidated)]
#[serde(deny_unknown_fields)]
pub struct UpdateVirtualEvent {
    /// Refused: the slug never changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// A new name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A new description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// A new base event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<VirtualEventBase>,
    /// The complete new rule list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<Vec<VirtualEventRule>>,
}
