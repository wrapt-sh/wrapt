//! Goals (plan DT5 D2): a named outcome of a visit, defined by an event, a path or a virtual
//! event, archived rather than deleted.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_analytics_api::{EventMatch, MatchFilter};
use wrapt_core::{Timestamp, Version};

/// What kind of definition a goal has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GoalKind {
    /// A tracked event with optional filters.
    Event,
    /// A page path or path prefix.
    Path,
    /// A virtual event of the same property.
    VirtualEvent,
}

impl GoalKind {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Event => "event",
            Self::Path => "path",
            Self::VirtualEvent => "virtual_event",
        }
    }

    /// Parses the stored value.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "event" => Some(Self::Event),
            "path" => Some(Self::Path),
            "virtual_event" => Some(Self::VirtualEvent),
            _ => None,
        }
    }
}

/// The definition of a goal; its shape follows the goal's `kind`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum GoalDefinition {
    /// `kind = event`.
    Event(EventDefinition),
    /// `kind = path`.
    Path(PathDefinition),
    /// `kind = virtual_event`.
    VirtualEvent(VirtualEventDefinition),
}

impl GoalDefinition {
    /// The kind this definition belongs to.
    #[must_use]
    pub const fn kind(&self) -> GoalKind {
        match self {
            Self::Event(_) => GoalKind::Event,
            Self::Path(_) => GoalKind::Path,
            Self::VirtualEvent(_) => GoalKind::VirtualEvent,
        }
    }
}

/// An event goal: a tracked event name and up to ten filters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EventDefinition {
    /// The tracked event name (`^[$a-z][a-z0-9_]{0,63}$`).
    pub event: String,
    /// The conditions (AND), at most 10.
    #[serde(default)]
    pub filters: Vec<MatchFilter>,
}

/// A path goal: an exact path (`/pricing`) or a prefix with one trailing `*` (`/docs/*`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PathDefinition {
    /// The pattern.
    pub pattern: String,
}

/// A goal on a virtual event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VirtualEventDefinition {
    /// The slug of a non-archived virtual event of the same property.
    pub virtual_event: String,
}

/// A goal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Goal {
    /// The slug, unique within the property and immutable.
    pub slug: String,
    /// The display name.
    pub name: String,
    /// A description (empty when none).
    pub description: String,
    /// The kind of definition.
    pub kind: GoalKind,
    /// The definition.
    pub definition: GoalDefinition,
    /// The event match the definition resolves to (what the session job counts).
    pub matches: EventMatch,
    /// The row version (`ETag`).
    pub version: Version,
    /// When the goal was created.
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

/// The goals of a property.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GoalList {
    /// The goals, by name.
    pub items: Vec<Goal>,
}

/// The body of `POST /web/properties/{property}/goals`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate, ToSchema)]
#[garde(allow_unvalidated)]
#[serde(deny_unknown_fields)]
pub struct CreateGoal {
    /// The slug (`^[a-z][a-z0-9_]{0,63}$`).
    pub slug: String,
    /// The display name, 1 to 120 characters.
    pub name: String,
    /// A description, at most 500 characters.
    #[serde(default)]
    pub description: String,
    /// The kind of definition.
    pub kind: GoalKind,
    /// The definition; its shape follows `kind`.
    pub definition: GoalDefinition,
}

/// The body of `PATCH /web/properties/{property}/goals/{slug}` (a merge patch). The slug is
/// immutable: naming it is refused.
#[derive(
    Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, garde::Validate, ToSchema,
)]
#[garde(allow_unvalidated)]
#[serde(deny_unknown_fields)]
pub struct UpdateGoal {
    /// Refused: the slug never changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// A new name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A new description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// A new kind; with `definition`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<GoalKind>,
    /// A new definition, of the goal's kind (or of `kind` when it is named).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<GoalDefinition>,
}
