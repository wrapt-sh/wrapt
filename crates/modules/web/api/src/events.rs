//! Payloads of the web domain events (plan DT5 D2).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A goal was created.
pub const GOAL_CREATED: &str = "web.goal.created";
/// A goal changed.
pub const GOAL_UPDATED: &str = "web.goal.updated";
/// A goal was archived.
pub const GOAL_ARCHIVED: &str = "web.goal.archived";

/// A goal or key event fell below a third of its usual level (tracking health, WEB-FR-57).
pub const TRACKING_ANOMALY_DETECTED: &str = "web.tracking.anomaly_detected";

/// Payload of the three goal events (version 1): the goal after the change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GoalEventV1 {
    /// The property's slug.
    pub property: String,
    /// The goal's slug.
    pub slug: String,
    /// The goal's name.
    pub name: String,
    /// `event`, `path` or `virtual_event`.
    pub kind: String,
    /// The definition for the `event` and `path` kinds.
    #[serde(default)]
    pub definition: Option<serde_json::Value>,
    /// The virtual event's slug for the `virtual_event` kind.
    #[serde(default)]
    pub virtual_event: Option<String>,
    /// The goal's row version.
    pub version: i64,
}

/// Payload of `web.tracking.anomaly_detected` (version 1): a goal or key event whose count in the
/// last two complete hours is under 30% of the mean of the same two hours on the same weekday
/// of the previous four weeks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TrackingAnomalyV1 {
    /// The property's slug.
    pub property: String,
    /// The property's display name.
    pub property_name: String,
    /// `goal` or `event`.
    pub subject_kind: String,
    /// The goal's slug, or the event's name.
    pub subject: String,
    /// The goal's name, or the event's name.
    pub subject_name: String,
    /// The count in the window.
    pub current: u64,
    /// The mean of the same window on the same weekday over the previous four weeks.
    pub baseline: f64,
    /// The window's start (RFC 3339, UTC).
    pub window_start: String,
    /// The window's end, exclusive (RFC 3339, UTC).
    pub window_end: String,
    /// The people to tell: the administrators (properties have no owner field).
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub recipients: Vec<uuid::Uuid>,
}

/// A visitor was identified by a sign-up or a form (WEB-FR-45, DT5c D8). Subject
/// `web:visitor:<namespace>:<person_id>`.
pub const VISITOR_IDENTIFIED: &str = "web.visitor.identified";
/// A company visited a property on a UTC day (WEB-FR-42, DT5c D9). Subject the company ref
/// (`C-n`) or `web:company-domain:<domain>`.
pub const COMPANY_VISITED: &str = "web.company.visited";
/// A company read buying pages (WEB-FR-40, DT5c D10). Same subjects as `web.company.visited`.
pub const COMPANY_BUYING_SIGNAL: &str = "web.company.buying_signal";

/// A CRM company named in a company event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EventCompany {
    /// The company id.
    #[schemars(with = "String")]
    pub id: uuid::Uuid,
    /// The key, `C-n`.
    pub key: String,
}

/// One touch (a first or last non-direct touch) in `web.visitor.identified`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VisitorTouchV1 {
    /// The channel, for example `Paid Search`.
    pub channel: String,
    /// The source.
    pub source: String,
    /// The medium.
    pub medium: String,
    /// The campaign.
    pub campaign: String,
    /// The landing path.
    pub landing_path: String,
    /// When (RFC 3339, UTC).
    pub at: String,
}

/// Payload of `web.visitor.identified` (version 1). It carries **no email and no name**: a
/// consumer that needs them reads the analytics `PersonDirectory` with `dc:analytics.pii`, so
/// the outbox holds no contact details (ADR-0019).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VisitorIdentifiedV1 {
    /// The identity namespace.
    pub namespace: String,
    /// The person.
    #[schemars(with = "String")]
    pub person_id: uuid::Uuid,
    /// `signup` or `form`.
    pub via: String,
    /// The email's domain, when known.
    #[serde(default)]
    pub email_domain: Option<String>,
    /// The `company` trait the visitor gave, when any.
    #[serde(default)]
    pub company_hint: Option<String>,
    /// The first touch.
    #[serde(default)]
    pub first_touch: Option<VisitorTouchV1>,
    /// The last non-direct touch.
    #[serde(default)]
    pub last_touch: Option<VisitorTouchV1>,
    /// When the identification happened (RFC 3339, UTC).
    pub occurred_at: String,
}

/// Payload of `web.company.visited` (version 1): one company on one UTC day across every web
/// property.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CompanyVisitedV1 {
    /// The CRM company; null for an unknown business domain.
    #[serde(default)]
    pub company: Option<EventCompany>,
    /// The company's domain (empty for a company found only by account).
    pub domain: String,
    /// The UTC day, `YYYY-MM-DD`.
    pub date: String,
    /// Distinct people.
    pub people: u32,
    /// Pageviews.
    pub pageviews: u32,
    /// The most viewed paths, at most 10.
    pub key_pages: Vec<String>,
    /// How the people were found: `identified`, `account`.
    pub sources: Vec<String>,
    /// The property slugs the company visited.
    pub properties: Vec<String>,
}

/// Payload of `web.company.buying_signal` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CompanyBuyingSignalV1 {
    /// The CRM company; null for an unknown business domain.
    #[serde(default)]
    pub company: Option<EventCompany>,
    /// The company's domain (empty for a company found only by account).
    pub domain: String,
    /// The property's slug.
    pub property: String,
    /// When the rule matched (RFC 3339, UTC).
    pub detected_at: String,
    /// `intent_pages` or `pricing_views`.
    pub rule: String,
    /// The pages read.
    pub pages: Vec<String>,
    /// Distinct people.
    pub people: u32,
    /// Pageviews.
    pub views: u32,
    /// The window in days.
    pub period_days: u32,
    /// `identified` or `account`.
    pub source: String,
    /// Always `high` in MVP.
    pub confidence: String,
}
