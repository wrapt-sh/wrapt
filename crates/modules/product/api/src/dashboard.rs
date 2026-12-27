//! Dashboards (plan DT6 D9, PRD-07 PA-FR-27): a named, ordered list of metric and insight cards.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Timestamp, Version};

/// The most cards one dashboard holds.
pub const MAX_CARDS: usize = 24;

/// One card of a dashboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DashboardCard {
    /// A catalog metric.
    Metric {
        /// The metric key, `MET-n`; it must exist in the catalog for the caller.
        metric_key: String,
    },
    /// A saved insight.
    Insight {
        /// The id of a non-archived saved insight.
        insight_id: Uuid,
    },
}

/// The project a row belongs to (ADR-0112): id, slug and name. Shown only while projects are
/// isolated; while isolation is off the field is absent and nothing else changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = ProductProjectRef)]
pub struct ProjectRef {
    /// The project's id.
    pub id: Uuid,
    /// The project's slug.
    pub slug: String,
    /// The project's name.
    pub name: String,
}

/// A dashboard.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Dashboard {
    /// The slug, unique and immutable; the graph entity is `dashboard:<slug>`.
    pub slug: String,
    /// The display name.
    pub name: String,
    /// A description (empty when none).
    pub description: String,
    /// Free Markdown notes shown with the dashboard (empty when none).
    pub notes_md: String,
    /// The analytics namespace the dashboard reads.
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
    /// The cards in display order.
    pub cards: Vec<DashboardCard>,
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

/// The dashboards, by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DashboardList {
    /// The dashboards.
    pub items: Vec<Dashboard>,
    /// The slug of the dashboard the Product screen opens first (setting
    /// `product.default_dashboard`); it may name a dashboard that does not exist.
    pub default_slug: String,
}

/// The body of `POST /product/dashboards`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate, ToSchema)]
#[garde(allow_unvalidated)]
#[serde(deny_unknown_fields)]
pub struct CreateDashboard {
    /// The slug (`^[a-z][a-z0-9-]{0,63}$`); derived from the name when absent.
    #[serde(default)]
    pub slug: Option<String>,
    /// The display name, 1 to 120 characters.
    pub name: String,
    /// A description, at most 500 characters.
    #[serde(default)]
    pub description: String,
    /// Markdown notes, at most 20000 characters.
    #[serde(default)]
    pub notes_md: String,
    /// The analytics namespace (`^[a-z][a-z0-9_-]{0,63}$`).
    pub namespace: String,
    /// The cards, at most 24.
    #[serde(default)]
    pub cards: Vec<DashboardCard>,
}

/// The body of `PATCH /product/dashboards/{slug}` (a merge patch). The slug is immutable: naming
/// it is refused. `cards` replaces the whole ordered list.
#[derive(
    Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, garde::Validate, ToSchema,
)]
#[garde(allow_unvalidated)]
#[serde(deny_unknown_fields)]
pub struct UpdateDashboard {
    /// Refused: the slug never changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// A new name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A new description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// New notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes_md: Option<String>,
    /// A new namespace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// The new ordered card list, at most 24.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cards: Option<Vec<DashboardCard>>,
}
