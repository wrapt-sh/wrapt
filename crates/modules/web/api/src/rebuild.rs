//! Session rebuild requests (plan DT5 D7) as the REST API shows them.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Date, Timestamp};

/// Where a rebuild is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RebuildStatus {
    /// Waiting for a worker.
    Queued,
    /// A worker is rebuilding days.
    Running,
    /// Every day was rebuilt.
    Done,
    /// A day failed; the days before it stay rebuilt.
    Failed,
    /// Stopped by an administrator.
    Cancelled,
}

impl RebuildStatus {
    /// The stored text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parses the stored text.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => return None,
        })
    }

    /// Whether the rebuild can still change.
    #[must_use]
    pub const fn is_open(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

/// The body of `POST /web/properties/{property}/session-rebuilds`: the reporting days (in the
/// property's time zone) to re-materialise under the rules active now, both ends included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, garde::Validate, ToSchema)]
#[garde(allow_unvalidated)]
#[serde(deny_unknown_fields)]
pub struct RequestSessionRebuild {
    /// The first day, `YYYY-MM-DD`; no older than 25 months.
    pub from: Date,
    /// The last day, `YYYY-MM-DD`; not after today in the property's time zone.
    pub to: Date,
}

/// A session rebuild request and its progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SessionRebuild {
    /// The rebuild's id.
    pub id: Uuid,
    /// The first day.
    pub from: Date,
    /// The last day.
    pub to: Date,
    /// Where it is.
    pub status: RebuildStatus,
    /// Days rebuilt so far, counted from `from`.
    pub days_done: u32,
    /// Days in the range.
    pub days_total: u32,
    /// Why it failed (a short message), when it did.
    pub error: Option<String>,
    /// When it was requested.
    pub created_at: Timestamp,
    /// Who requested it.
    pub created_by: Uuid,
    /// When it finished (done, failed or cancelled).
    pub finished_at: Option<Timestamp>,
}

/// The newest rebuilds of a property, at most 20.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SessionRebuildList {
    /// The rebuilds, newest first.
    pub items: Vec<SessionRebuild>,
}
