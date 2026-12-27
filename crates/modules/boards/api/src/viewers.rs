//! Viewer count history (plan BD7c1, PRD-11 section 4): five-minute buckets of the most people
//! and editors a board had open. Aggregates only: no user ids, names or per-person times.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::time::Timestamp;

/// The length of one stored bucket, in seconds.
pub const BUCKET_SECONDS: i64 = 300;

/// The most points a history answer holds.
pub const MAX_HISTORY_POINTS: u32 = 96;

/// How far back a history reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewerRange {
    /// The last 24 hours, in 15-minute points.
    Day,
    /// The last 7 days, in 105-minute points.
    Week,
    /// The last 30 days, in 7.5-hour points.
    Month,
}

impl ViewerRange {
    /// The wire text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
        }
    }

    /// Parses `day`, `week` or `month`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "day" => Some(Self::Day),
            "week" => Some(Self::Week),
            "month" => Some(Self::Month),
            _ => None,
        }
    }

    /// The span, in seconds.
    #[must_use]
    pub const fn seconds(self) -> i64 {
        match self {
            Self::Day => 86_400,
            Self::Week => 7 * 86_400,
            Self::Month => 30 * 86_400,
        }
    }

    /// The width of one point, in seconds: a whole number of buckets, so the range holds at most
    /// 96 points.
    #[must_use]
    pub const fn step_seconds(self) -> i64 {
        match self {
            Self::Day => BUCKET_SECONDS * 3,
            Self::Week => BUCKET_SECONDS * 21,
            Self::Month => BUCKET_SECONDS * 90,
        }
    }
}

/// One point of the history: the peak over its span.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ViewerPoint {
    /// The start of the point's span (UTC).
    pub at: Timestamp,
    /// The most people with the board open (each person once, across tabs).
    pub peak_viewers: i32,
    /// The most of them who could edit.
    pub peak_editors: i32,
}

/// The viewer history of a board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ViewerHistory {
    /// The range asked for.
    pub range: ViewerRange,
    /// The width of one point, in seconds.
    pub step_seconds: i64,
    /// The points, oldest first; spans with nobody are left out.
    pub items: Vec<ViewerPoint>,
}
