//! The Overview and live reports (plan DT5 B1, B2): what `GET /web/properties/{property}/overview`
//! and `.../live` return, shaped for the mockup's Web analytics screen.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_analytics_api::LiveEvent;
use wrapt_core::{Date, Timestamp};

/// Days of a report, both ends included, in the property's time zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ReportRange {
    /// The first day.
    pub from: Date,
    /// The last day.
    pub to: Date,
    /// How many days the range holds.
    pub days: u32,
}

/// The comparison period: the days of the same length just before the range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ComparePeriod {
    /// The first day.
    pub from: Date,
    /// The last day.
    pub to: Date,
}

/// A whole-number tile with its value in the previous period.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CountTile {
    /// The value in the range.
    pub value: u64,
    /// The value in the comparison period; null when comparison is off.
    pub previous: Option<u64>,
}

/// A fraction tile (0 to 1) with its value in the previous period.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RateTile {
    /// The value in the range; null when there are no visitors.
    pub value: Option<f64>,
    /// The value in the comparison period; null when comparison is off or it had no visitors.
    pub previous: Option<f64>,
}

/// Whether the visitor count is an estimate (WEB-FR-26).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct VisitorsEstimate {
    /// A multi-day count that sums daily cookie-less keys is an estimate.
    pub estimate: bool,
    /// The cookie-less share behind the estimate.
    pub cookieless_share: Option<f64>,
}

/// The tiles of the Overview.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct OverviewTiles {
    /// Distinct visitors over the whole range.
    pub visitors: CountTile,
    /// Sessions that started in the range.
    pub sessions: CountTile,
    /// `signup_completed` events of the property's namespace.
    pub signups: CountTile,
    /// Signups over visitors.
    pub signup_rate: RateTile,
    /// Whether `visitors` is an estimate.
    pub visitors_estimate: VisitorsEstimate,
}

/// One day of the chart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OverviewDay {
    /// The day.
    pub day: Date,
    /// Distinct visitors that day.
    pub visitors: u64,
    /// Signups that day (for the tooltip).
    pub signups: u64,
}

/// A row of the Channels or Countries panel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct VisitorShare {
    /// The channel name or country code (`(none)` when empty).
    pub value: String,
    /// Distinct visitors.
    pub visitors: u64,
    /// Visitors over the Visitors tile, at most 1.
    pub share: f64,
}

/// A row of the Top pages panel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PageRow {
    /// The page path.
    pub path: String,
    /// Pageviews.
    pub pageviews: u64,
    /// Pageviews over all pageviews in the range.
    pub share: f64,
    /// Bounced sessions over sessions that entered on the page.
    pub bounce_rate: Option<f64>,
}

/// A row of the consent mix.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ConsentShare {
    /// `granted`, `exempt`, `not_required` or `unknown` (`denied` is never counted).
    pub state: String,
    /// Sessions in that state.
    pub sessions: u64,
    /// Sessions over all counted sessions; the shares sum to 1.
    pub share: f64,
}

/// `GET /web/properties/{property}/overview`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Overview {
    /// The property's slug.
    pub property: String,
    /// False while the property has no pageviews, sessions or signups in the range or its
    /// comparison period; the screen then keeps its empty state.
    pub has_data: bool,
    /// The range.
    pub range: ReportRange,
    /// The comparison period; null when comparison is off.
    pub compare: Option<ComparePeriod>,
    /// The filters applied to every panel, as sent.
    pub filters: Vec<String>,
    /// The tiles.
    pub tiles: OverviewTiles,
    /// Visitors and signups per day.
    pub series: Vec<OverviewDay>,
    /// Channels, most visitors first.
    pub channels: Vec<VisitorShare>,
    /// Top pages, most pageviews first.
    pub pages: Vec<PageRow>,
    /// Countries, most visitors first.
    pub countries: Vec<VisitorShare>,
    /// Sessions by consent state.
    pub consent_mix: Vec<ConsentShare>,
    /// Bot sessions over all sessions; null without sessions.
    pub bot_share: Option<f64>,
    /// The data is complete up to here.
    pub freshness: Timestamp,
}

/// The most visited page right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LiveTopPage {
    /// The page path.
    pub path: String,
    /// Distinct visitors on it in the last 5 minutes.
    pub visitors: u64,
}

/// `GET /web/properties/{property}/live`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Live {
    /// The property's slug.
    pub property: String,
    /// Distinct visitors with a pageview in the last 5 minutes.
    pub now: u64,
    /// The page they are on most; null when none.
    pub top_page: Option<LiveTopPage>,
    /// The newest events (at most 50), newest first. Ids of visitors and people only with
    /// `analytics.pii`.
    pub events: Vec<LiveEvent>,
    /// Pass it as `after` to get what came since.
    pub cursor: Option<String>,
    /// The data is complete up to here.
    pub freshness: Timestamp,
}

/// Sessions that reached one goal in a range (the `sessions` kind, dimension `goals`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GoalCount {
    /// The goal's slug.
    pub goal: String,
    /// Sessions that reached it; a session counts once per goal.
    pub sessions: u64,
}
