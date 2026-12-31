//! Saved insights (plan DT6 D9): a named C3 ad hoc query that dashboards embed as a card.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Timestamp, Version};

use crate::ProjectRef;

/// The kind of a saved insight; it is the `kind` of its `AdHocQuery`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum InsightKind {
    /// A trend.
    Trend,
    /// A breakdown.
    Breakdown,
    /// A funnel.
    Funnel,
    /// A retention table.
    Retention,
}

impl InsightKind {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trend => "trend",
            Self::Breakdown => "breakdown",
            Self::Funnel => "funnel",
            Self::Retention => "retention",
        }
    }

    /// Parses the stored value.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "trend" => Some(Self::Trend),
            "breakdown" => Some(Self::Breakdown),
            "funnel" => Some(Self::Funnel),
            "retention" => Some(Self::Retention),
            _ => None,
        }
    }
}

/// A saved insight.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SavedInsight {
    /// The id.
    pub id: Uuid,
    /// The display name.
    pub name: String,
    /// The kind; immutable.
    pub kind: InsightKind,
    /// The query, a C3 `AdHocQuery` object of this kind (`kind` included).
    #[schema(value_type = Object)]
    pub query: serde_json::Value,
    /// The analytics namespace.
    pub namespace: String,
    /// The home project (ADR-0112); absent while project isolation is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectRef>,
    /// The home project's id for in-process callers; never serialized, so the API does not
    /// change while project isolation is off. `None` for a row with no project.
    #[serde(skip)]
    pub project_id: Option<Uuid>,
    /// The owner's user id.
    pub owner_id: Uuid,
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

/// The insights, by name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct InsightList {
    /// The insights.
    pub items: Vec<SavedInsight>,
}

/// The filters of `GET /product/insights`.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, utoipa::IntoParams, Serialize,
)]
#[into_params(parameter_in = Query)]
pub struct ListInsights {
    /// Only this kind.
    #[serde(default)]
    pub kind: Option<InsightKind>,
    /// `true` lists archived insights, `false` (the default) the others.
    #[serde(default)]
    pub archived: bool,
}

/// The body of `POST /product/insights`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, garde::Validate, ToSchema)]
#[garde(allow_unvalidated)]
#[serde(deny_unknown_fields)]
pub struct CreateInsight {
    /// The display name, 1 to 120 characters.
    pub name: String,
    /// The kind; the query must be of this kind.
    pub kind: InsightKind,
    /// The query, a C3 `AdHocQuery` of `kind`.
    #[schema(value_type = Object)]
    pub query: serde_json::Value,
    /// The analytics namespace (`^[a-z][a-z0-9_-]{0,63}$`).
    pub namespace: String,
}

/// The body of `PATCH /product/insights/{id}` (a merge patch). The kind is immutable.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, garde::Validate, ToSchema)]
#[garde(allow_unvalidated)]
#[serde(deny_unknown_fields)]
pub struct UpdateInsight {
    /// Refused unless it equals the current kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<InsightKind>,
    /// A new name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A new query of the insight's kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<Object>)]
    pub query: Option<serde_json::Value>,
    /// A new namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}
