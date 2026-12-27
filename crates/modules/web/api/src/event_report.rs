//! The Events tab (plan DT5 B3): what `GET /web/properties/{property}/events` returns, shaped
//! for the mockup's Events screen ("Events" table and "Where this data goes").

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_analytics_api::EventMatch;
use wrapt_core::Timestamp;

use crate::{GoalKind, VirtualEventBase, VirtualEventRule};

/// Where an event comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EventRowKind {
    /// An autocapture event (the name starts with `$`).
    Auto,
    /// A tracked custom event.
    Custom,
    /// A virtual event of the property.
    Virtual,
}

/// What a virtual event fires on: its autocapture event and rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VirtualMatch {
    /// The autocapture event it refines.
    pub event: VirtualEventBase,
    /// The rules (AND).
    pub rules: Vec<VirtualEventRule>,
}

/// One row of the Events table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EventsTabEvent {
    /// The event name; a virtual event's slug.
    pub name: String,
    /// The display name (a virtual event's name; the event name otherwise).
    pub title: String,
    /// Where it comes from.
    pub kind: EventRowKind,
    /// A virtual event's description (empty otherwise).
    pub description: String,
    /// What a virtual event fires on; null for tracked events.
    #[serde(rename = "match")]
    pub matches: Option<VirtualMatch>,
    /// Occurrences in the last 7 days.
    pub count_7d: u64,
    /// First seen in the last 7 days; null when not seen (virtual events, goal-only events).
    pub first_seen: Option<Timestamp>,
    /// Last seen; null when not seen.
    pub last_seen: Option<Timestamp>,
    /// Slugs of the non-archived goals that count exactly this event.
    pub goals: Vec<String>,
}

/// A catalog entity that uses a goal's metric.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MetricUsageRef {
    /// The entity key, such as `AB-3`.
    pub key: String,
    /// Its title.
    pub title: String,
    /// The link kind, such as `about`.
    pub kind: String,
    /// What the entity is, such as `experiment`.
    pub entity_type: String,
}

/// A catalog metric of a goal and what uses it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GoalMetricRef {
    /// The metric key, `MET-n`.
    pub key: String,
    /// The metric's name.
    pub title: String,
    /// `visitor` or `session`.
    pub unit: String,
    /// The metric version that follows the goal's current match.
    pub version: u32,
    /// The entities the caller may see that use the metric.
    pub usages: Vec<MetricUsageRef>,
}

/// One goal of the Events tab.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct EventsTabGoal {
    /// The goal's slug.
    pub slug: String,
    /// Its name.
    pub name: String,
    /// What kind of definition it has.
    pub kind: GoalKind,
    /// The event match the definition resolves to.
    #[serde(rename = "match")]
    pub matches: EventMatch,
    /// Sessions that reached it in the last 7 days.
    pub sessions_7d: u64,
    /// Its catalog metrics, with their usages.
    pub metrics: Vec<GoalMetricRef>,
}

/// `GET /web/properties/{property}/events`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct EventsTab {
    /// The property's slug.
    pub property: String,
    /// Events seen in the last 7 days, virtual events and goal events; most occurrences first.
    pub events: Vec<EventsTabEvent>,
    /// The non-archived goals.
    pub goals: Vec<EventsTabGoal>,
}
