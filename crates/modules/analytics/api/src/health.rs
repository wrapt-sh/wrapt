//! Ingestion health (PRD-07 PA-FR-55, plan DT6 I4): what the edge counted for a namespace and
//! what the stored events say about lateness, duplicates and SDK versions. Counts only: no event
//! content and no ids of people.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use wrapt_core::Timestamp;

/// The shortest window of the health page, in hours.
pub const HEALTH_HOURS_MIN: u32 = 1;
/// The longest window of the health page, in hours (the counters are kept 90 days; a week is
/// what the page shows).
pub const HEALTH_HOURS_MAX: u32 = 168;
/// The default window, in hours.
pub const HEALTH_HOURS_DEFAULT: u32 = 24;
/// An event is late when it was received more than this many seconds after its own timestamp
/// (an SDK that was offline and sent its queue later).
pub const LATE_AFTER_SECS: u32 = 3600;
/// The most SDK versions the page lists.
pub const SDK_VERSIONS_MAX: usize = 20;

/// A count with the reason it is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct ReasonCount {
    /// The refusal, drop, personal-data kind or violated rule (`rule:property`).
    pub reason: String,
    /// How many.
    pub count: u64,
}

/// Events of one SDK and version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct SdkVersionCount {
    /// The SDK (`web-sdk`, `node`); empty when the event named none.
    pub lib: String,
    /// Its version.
    pub version: String,
    /// Stored events in the window.
    pub events: u64,
}

/// `GET /analytics/health`: the ingestion health of one identity namespace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct IngestHealth {
    /// The identity namespace.
    pub namespace: String,
    /// The window starts here (the end less `hours`).
    pub from: Timestamp,
    /// The window ends here (now).
    pub to: Timestamp,
    /// The window's length in hours.
    pub hours: u32,
    /// Stored events per second over the window.
    pub events_per_second: f64,
    /// Messages the edge received.
    pub received: u64,
    /// Messages the edge did not refuse (dropped ones count).
    pub accepted: u64,
    /// Refused messages by reason, most first.
    pub rejected: Vec<ReasonCount>,
    /// Messages dropped without being stored, by reason (consent among them), most first.
    pub dropped: Vec<ReasonCount>,
    /// Events that broke their registry entry, by `rule:property`, most first.
    pub violations: Vec<ReasonCount>,
    /// Events the edge stamped `violation` over the events it checked, 0 to 1; absent when it
    /// checked none.
    pub violation_rate: Option<f64>,
    /// Personal data removed by kind, registry `pii` properties included, most first.
    pub pii_removals: Vec<ReasonCount>,
    /// Requests answered 429.
    pub rate_limited: u64,
    /// Stored events received more than [`LATE_AFTER_SECS`] after their timestamp.
    pub late_events: u64,
    /// Share of stored events that are late, 0 to 1; absent without events.
    pub late_rate: Option<f64>,
    /// Duplicate rows over rows of the complete days in the window (the daily `dedupe_rate`
    /// job); absent while no day is measured.
    pub duplicate_rate: Option<f64>,
    /// The latest day that was measured, `YYYY-MM-DD`.
    pub duplicate_day: Option<String>,
    /// SDKs and versions that sent events, most events first.
    pub sdk_versions: Vec<SdkVersionCount>,
}

/// The kind of a tracking-health alert.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthKind {
    /// A key event fell below 30 % of its same-weekday baseline for two hours.
    Volume,
    /// More than 5 % of an event's stored messages break its registry entry.
    Violations,
}

impl HealthKind {
    /// The database and wire text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Volume => "volume",
            Self::Violations => "violations",
        }
    }
}
