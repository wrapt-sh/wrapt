//! The Meetings feed (C6, CRM-FR-18, 22, 23). Meetings is not built yet, so the CRM exposes an
//! interface; a thin consumer in Meetings maps its `meetings.meeting.*` payloads to
//! [`MeetingFact`] later.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};

use crate::{CrmError, Participant};

/// What happened to the meeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MeetingFactKind {
    /// The meeting was scheduled.
    Scheduled,
    /// Its time, title or participants changed.
    Updated,
    /// It was cancelled.
    Cancelled,
    /// It took place.
    Held,
    /// Its summary is ready.
    Summarized,
}

/// One fact about a meeting. Facts are idempotent on `event_id` and ordered by `version`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MeetingFact {
    /// The event that carried the fact; the dedupe key.
    pub event_id: Uuid,
    /// What happened.
    pub kind: MeetingFactKind,
    /// The meeting key, for example `M-41`; also the visibility reference.
    pub meeting_ref: String,
    /// The meeting id, the key of the per-meeting state.
    pub meeting_id: Uuid,
    /// The meeting's version after the change; a fact that is not newer than the stored one is ignored.
    pub version: i64,
    /// Start of the meeting.
    pub starts_at: Option<Timestamp>,
    /// End of the meeting.
    pub ended_at: Option<Timestamp>,
    /// The title; dropped for a private meeting.
    #[serde(default)]
    pub title: Option<String>,
    /// The first line of the summary; dropped for a private meeting.
    #[serde(default)]
    pub summary_first_line: Option<String>,
    /// The external participants, for person bookkeeping.
    #[serde(default)]
    pub participants: Vec<Participant>,
    /// A private meeting renders as "Private meeting" and stores neither title nor summary (OR-25).
    #[serde(default)]
    pub private: bool,
    /// Companies matched by Meetings, as `C-n` keys.
    #[serde(default)]
    pub company_refs: Vec<String>,
}

/// What `apply` did with a fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FeedOutcome {
    /// The fact changed the timeline or the meeting state.
    Applied,
    /// The event was seen before.
    Duplicate,
    /// A newer version is stored, or the meeting was cancelled.
    Stale,
    /// The company is not in the CRM, or it was deleted (signals feed, ADR-0081): the fact is
    /// dropped and nothing is written.
    Unmatched,
}

/// The CRM side of the meetings feed. Runs as the system actor; while the module is off it still
/// records items but completes nothing.
#[wrapt_core::contract]
#[async_trait]
pub trait MeetingFeed: Send + Sync {
    /// Applies one fact in a CRM transaction.
    ///
    /// # Errors
    /// `Unavailable` when the store fails; the caller retries (the fact is idempotent).
    async fn apply(&self, cx: &Ctx, fact: MeetingFact) -> Result<FeedOutcome, CrmError>;

    /// [`apply`](Self::apply) inside one project (`None`: the Default project while isolation is
    /// off). An implementation that does not know projects answers `Unavailable` to a `Some`.
    ///
    /// # Errors
    /// As `apply`.
    async fn apply_in(
        &self,
        cx: &Ctx,
        fact: MeetingFact,
        project: Option<uuid::Uuid>,
    ) -> Result<FeedOutcome, CrmError> {
        match project {
            None => self.apply(cx, fact).await,
            Some(_) => Err(CrmError::Unavailable),
        }
    }
}
