//! Names and payloads of the service's events (D8, D10, D12, D17). Connectors never emit
//! events: they return [`NormalizedItem`](crate::sdk::NormalizedItem)s and the core emits them.

use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::time::Timestamp;

use crate::dto::{ScopeKind, Status};

/// A connection was made or reconnected.
pub const CONNECTION_CONNECTED: &str = "integrations.connection.connected";
/// A connection needs a person to reconnect it; the Inbox listens (D8).
pub const CONNECTION_REAUTH_REQUIRED: &str = "integrations.connection.reauth_required";
/// A connection was revoked (disconnected, or the provider deleted the installation).
pub const CONNECTION_REVOKED: &str = "integrations.connection.revoked";
/// A connection changed status.
pub const CONNECTION_STATUS_CHANGED: &str = "integrations.connection.status_changed";
/// A provider's circuit breaker opened (D10).
pub const PROVIDER_DEGRADED: &str = "integrations.provider.degraded";
/// A GitHub pull request was synced (webhook, backfill or reconcile).
pub const GITHUB_PULL_REQUEST_SYNCED: &str = "integrations.github_pull_request.synced";
/// A GitHub branch was synced.
pub const GITHUB_BRANCH_SYNCED: &str = "integrations.github_branch.synced";
/// A GitHub check suite was synced (webhook, backfill or reconcile; threads-composer TC9b,
/// ADR-0035 "Amendment: the checks summary").
pub const GITHUB_CHECK_SUITE_SYNCED: &str = "integrations.github_check_suite.synced";
/// A Google Calendar event was synced (push, poll, backfill or resync; SV3b D12).
pub const GOOGLE_CALENDAR_EVENT_SYNCED: &str = "integrations.google_calendar_event.synced";
/// A full resync of one Google calendar finished (SV3b D12).
pub const GOOGLE_CALENDAR_RESYNCED: &str = "integrations.google_calendar.resynced";

/// A Google Meet recording became available in the owner's Drive (poll, backfill or reconcile;
/// CC1b D6).
pub const GOOGLE_MEET_RECORDING_SYNCED: &str = "integrations.google_meet_recording.synced";

/// A Zoom cloud recording is complete (every MP4 file `completed`; poll, backfill or reconcile;
/// CC1b D7).
pub const ZOOM_RECORDING_SYNCED: &str = "integrations.zoom_recording.synced";

/// A Granola note was synced (poll, backfill or reconcile).
pub const GRANOLA_NOTE_SYNCED: &str = "integrations.granola_note.synced";

/// One day of one ad object was read from an ad platform (CM6a, ADR-0108).
pub const AD_REPORT_DAY_SYNCED: &str = "integrations.ad_report_day.synced";
/// An ad-report run completed, or an account discovery finished (CM6a, ADR-0108).
pub const AD_REPORT_RUN_COMPLETED: &str = "integrations.ad_report_run.completed";

/// An outbound action was executed at the provider and its receipt stored (ML1a, ADR-0015,
/// ADR-0110 §3). Today: `kind = email`, `provider = google`.
pub const ACTION_EXECUTED: &str = "integrations.action.executed";
/// An outbound action failed at the provider or was refused; nothing was recorded as done.
pub const ACTION_FAILED: &str = "integrations.action.failed";

/// The fields every connection event carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConnectionFacts {
    /// The connection id.
    #[schemars(with = "String")]
    pub connection_id: Uuid,
    /// The provider id.
    pub provider: String,
    /// Organization or user connection.
    pub scope_kind: ScopeKind,
    /// The account's display name.
    pub display_name: String,
}

/// Payload of `integrations.connection.connected` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConnectionConnectedV1 {
    /// The connection.
    #[serde(flatten)]
    pub connection: ConnectionFacts,
}

/// Payload of `integrations.connection.reauth_required` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConnectionReauthRequiredV1 {
    /// The connection.
    #[serde(flatten)]
    pub connection: ConnectionFacts,
    /// Who is told: the owner of a user connection, the active admins for an org connection,
    /// computed when the event is emitted.
    #[schemars(with = "Vec<String>")]
    pub recipients: Vec<Uuid>,
}

/// Payload of `integrations.connection.revoked` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConnectionRevokedV1 {
    /// The connection.
    #[serde(flatten)]
    pub connection: ConnectionFacts,
}

/// Payload of `integrations.connection.status_changed` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConnectionStatusChangedV1 {
    /// The connection.
    #[serde(flatten)]
    pub connection: ConnectionFacts,
    /// The status before; `None` when the connection was just created.
    pub from: Option<Status>,
    /// The status after.
    pub to: Status,
    /// Why, for people.
    pub detail: Option<String>,
}

/// Payload of `integrations.provider.degraded` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProviderDegradedV1 {
    /// The provider id.
    pub provider: String,
    /// When the breaker lets calls through again.
    #[schemars(with = "String")]
    pub until: Timestamp,
    /// Consecutive failures that opened it.
    pub consecutive_failures: u32,
}

/// Where a synced item came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// A webhook delivery.
    Webhook,
    /// A backfill run after connecting.
    Backfill,
    /// The daily reconcile.
    Reconcile,
    /// A direct read through `GithubApi`: a manual link (WK3), or a linked head's check suites
    /// (threads-composer TC9b).
    Fetch,
}

/// A GitHub repository as the events name it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubRepository {
    /// GitHub's numeric repository id.
    pub id: u64,
    /// `owner/name`.
    pub full_name: String,
    /// The default branch.
    pub default_branch: String,
    /// Whether the repository is private.
    pub private: bool,
}

/// The repository a pull request's head branch is in (GitHub's `head.repo`): the base repository
/// itself, or a fork (TC9a).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubHeadRepository {
    /// GitHub's numeric repository id.
    pub id: u64,
    /// `owner/name`.
    pub full_name: String,
}

/// State of a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestState {
    /// Open.
    Open,
    /// Closed, merged or not (see `merged`).
    Closed,
}

/// Payload of `integrations.github_pull_request.synced` (version 1, D17): the provider's state
/// of one pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubPullRequestSyncedV1 {
    /// The connection the pull request was read through.
    #[schemars(with = "String")]
    pub connection_id: Uuid,
    /// The GitHub App installation id.
    pub installation_id: u64,
    /// The repository.
    pub repository: GithubRepository,
    /// The pull request number.
    pub number: u64,
    /// The pull request's web URL.
    pub url: String,
    /// The title.
    pub title: String,
    /// The description, cut to 32 KiB.
    pub body: String,
    /// Whether `body` was cut.
    pub body_truncated: bool,
    /// Open or closed.
    pub state: PullRequestState,
    /// Whether it is a draft.
    pub draft: bool,
    /// Whether it was merged.
    pub merged: bool,
    /// When it was merged.
    #[schemars(with = "Option<String>")]
    pub merged_at: Option<Timestamp>,
    /// When it was closed.
    #[schemars(with = "Option<String>")]
    pub closed_at: Option<Timestamp>,
    /// The head branch.
    pub head_ref: String,
    /// The head commit.
    pub head_sha: String,
    /// The repository the head branch is in: `repository` itself, or a fork when the ids differ.
    /// `None` when GitHub names none (the fork was deleted) and in events written before TC9a.
    pub head_repo: Option<GithubHeadRepository>,
    /// The base branch.
    pub base_ref: String,
    /// The author's GitHub login.
    pub author_login: String,
    /// GitHub's `updated_at`; the item's version (in milliseconds).
    #[schemars(with = "String")]
    pub updated_at: Timestamp,
    /// The delivery's action (`opened`, `closed`, ...); `None` for backfill and reconcile, so
    /// links are created without applying status rules (ADR-0035).
    pub action: Option<String>,
    /// Where this came from.
    pub origin: Origin,
    /// `X-GitHub-Delivery` for a webhook.
    pub delivery_id: Option<String>,
    /// The login of whoever caused a webhook.
    pub sender_login: Option<String>,
}

/// What happened to a branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BranchAction {
    /// The branch was created.
    Created,
    /// The branch was deleted.
    Deleted,
}

/// Payload of `integrations.github_branch.synced` (version 1, D17).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubBranchSyncedV1 {
    /// The connection the branch was read through.
    #[schemars(with = "String")]
    pub connection_id: Uuid,
    /// The GitHub App installation id.
    pub installation_id: u64,
    /// The repository.
    pub repository: GithubRepository,
    /// The branch name.
    pub branch: String,
    /// Whether the branch exists now.
    pub exists: bool,
    /// The head commit, when it exists.
    pub head_sha: Option<String>,
    /// The delivery's action; `None` for backfill and reconcile.
    pub action: Option<BranchAction>,
    /// Where this came from.
    pub origin: Origin,
    /// `X-GitHub-Delivery` for a webhook.
    pub delivery_id: Option<String>,
    /// The login of whoever caused a webhook.
    pub sender_login: Option<String>,
}

/// Payload of `integrations.github_check_suite.synced` (version 1, threads-composer TC9b): the
/// provider's state of one check suite on one commit. A delivery or a reconcile emits one event
/// for every suite of the commit, so a consumer also sees the suites GitHub does not announce to
/// this App (it hears only `completed` for other Apps' suites).
///
/// `status` and `conclusion` carry GitHub's values verbatim, so a value GitHub adds later passes
/// through instead of failing the sync.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GithubCheckSuiteSyncedV1 {
    /// The connection the suite was read through.
    #[schemars(with = "String")]
    pub connection_id: Uuid,
    /// The GitHub App installation id; `null` when the suite was read without an App
    /// installation (a personal token). A consumer must not need it.
    pub installation_id: Option<u64>,
    /// The repository.
    pub repository: GithubRepository,
    /// The commit the suite ran on.
    pub head_sha: String,
    /// GitHub's numeric check suite id. A rerun on the same commit keeps it.
    pub suite_id: u64,
    /// The slug of the GitHub App that owns the suite (`github-actions`, ...), when GitHub names
    /// one.
    pub app: Option<String>,
    /// `queued`, `in_progress`, `completed`, `waiting`, `requested` or `pending`; `queued` when
    /// GitHub gives none.
    pub status: String,
    /// Set once the suite is `completed`: `success`, `failure`, `neutral`, `cancelled`,
    /// `skipped`, `timed_out`, `action_required`, `startup_failure` or `stale`.
    pub conclusion: Option<String>,
    /// How many check runs the suite's latest run has. A suite with none (some Apps leave one
    /// `queued` on every push) holds no check of the commit.
    pub latest_check_runs_count: u64,
    /// GitHub's `updated_at` for the suite; the item's version (in milliseconds).
    #[schemars(with = "String")]
    pub updated_at: Timestamp,
    /// Where this came from.
    pub origin: Origin,
    /// `X-GitHub-Delivery` for a webhook.
    pub delivery_id: Option<String>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// A start or end of a Google Calendar event: a moment, or a date for an all-day event.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct GoogleEventTime {
    /// The moment, for a timed event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub date_time: Option<Timestamp>,
    /// `YYYY-MM-DD`, for an all-day event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    /// The IANA time zone the event is shown in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
}

/// An organizer or creator of a Google Calendar event.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct GooglePerson {
    /// The email address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// The display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Whether this is the connected account.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_self: bool,
}

impl fmt::Debug for GooglePerson {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GooglePerson")
            .field("is_self", &self.is_self)
            .finish_non_exhaustive()
    }
}

/// An attendee of a Google Calendar event.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct GoogleAttendee {
    /// The email address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// The display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// `needsAction`, `declined`, `tentative` or `accepted`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_status: Option<String>,
    /// Whether the attendee is the organizer.
    #[serde(default, skip_serializing_if = "is_false")]
    pub organizer: bool,
    /// Whether the attendee is a resource such as a room.
    #[serde(default, skip_serializing_if = "is_false")]
    pub resource: bool,
    /// Whether this is the connected account.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_self: bool,
    /// Whether attendance is optional.
    #[serde(default, skip_serializing_if = "is_false")]
    pub optional: bool,
}

impl fmt::Debug for GoogleAttendee {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleAttendee")
            .field("response_status", &self.response_status)
            .finish_non_exhaustive()
    }
}

/// One way to join a conference.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct GoogleEntryPoint {
    /// `video`, `phone`, `sip` or `more`.
    pub entry_point_type: String,
    /// The URI to join with.
    pub uri: String,
    /// The meeting code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting_code: Option<String>,
    /// The label to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl fmt::Debug for GoogleEntryPoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleEntryPoint")
            .field("entry_point_type", &self.entry_point_type)
            .finish_non_exhaustive()
    }
}

/// The conference of a Google Calendar event (Meet, Zoom add-on, ...).
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct GoogleConference {
    /// The solution type, for example `hangoutsMeet`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub solution_type: Option<String>,
    /// The conference id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conference_id: Option<String>,
    /// How to join.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entry_points: Vec<GoogleEntryPoint>,
}

impl fmt::Debug for GoogleConference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleConference")
            .field("entry_points", &self.entry_points.len())
            .finish_non_exhaustive()
    }
}

/// One Google Calendar event as the events carry it. A private event (or one the connector
/// minimises, D12) has only ids, times and visibility; content members are absent, not empty.
/// `Debug` prints no content.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GoogleCalendarEvent {
    /// Google's event id (an instance of a series has its own id).
    pub id: String,
    /// The iCalendar UID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ical_uid: Option<String>,
    /// The id of the series this event is an instance of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recurring_event_id: Option<String>,
    /// For an instance, its start in the series' schedule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_start: Option<GoogleEventTime>,
    /// `confirmed`, `tentative` or `cancelled`.
    pub status: String,
    /// `default`, `public`, `private` or `confidential`.
    pub visibility: String,
    /// Whether the content members were dropped (a private event, or by the oversize rule).
    #[serde(default, skip_serializing_if = "is_false")]
    pub minimized: bool,
    /// Whether the event was too large and its content was dropped.
    #[serde(default, skip_serializing_if = "is_false")]
    pub oversized: bool,
    /// The start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<GoogleEventTime>,
    /// The end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<GoogleEventTime>,
    /// The recurrence rules of a series (`RRULE:...`, `EXDATE:...`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recurrence: Vec<String>,
    /// Google's `updated`; the item's version (in milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub updated: Option<Timestamp>,
    /// Google's `etag`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    /// Google's `sequence`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence: Option<i64>,
    /// The title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// The description, cut to a limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Whether `description` was cut.
    #[serde(default, skip_serializing_if = "is_false")]
    pub description_truncated: bool,
    /// The location.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// The organizer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organizer: Option<GooglePerson>,
    /// The creator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator: Option<GooglePerson>,
    /// The attendees, up to a limit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attendees: Vec<GoogleAttendee>,
    /// Whether attendees beyond the limit were left out.
    #[serde(default, skip_serializing_if = "is_false")]
    pub attendees_omitted: bool,
    /// The conference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conference: Option<GoogleConference>,
    /// The classic Hangouts/Meet link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hangout_link: Option<String>,
    /// Google's `eventType` (`default`, `outOfOffice`, `focusTime`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_type: Option<String>,
    /// `opaque` (busy) or `transparent` (free).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transparency: Option<String>,
}

impl GoogleCalendarEvent {
    /// The same event reduced to ids, times, status, visibility, recurrence and version members,
    /// with `minimized` set (D12).
    #[must_use]
    pub fn minimized_from(full: &Self) -> Self {
        Self {
            id: full.id.clone(),
            ical_uid: full.ical_uid.clone(),
            recurring_event_id: full.recurring_event_id.clone(),
            original_start: full.original_start.clone(),
            status: full.status.clone(),
            visibility: full.visibility.clone(),
            minimized: true,
            oversized: false,
            start: full.start.clone(),
            end: full.end.clone(),
            recurrence: full.recurrence.clone(),
            updated: full.updated,
            etag: full.etag.clone(),
            sequence: full.sequence,
            summary: None,
            description: None,
            description_truncated: false,
            location: None,
            organizer: None,
            creator: None,
            attendees: Vec::new(),
            attendees_omitted: false,
            conference: None,
            hangout_link: None,
            event_type: None,
            transparency: None,
        }
    }
}

impl fmt::Debug for GoogleCalendarEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleCalendarEvent")
            .field("id", &self.id)
            .field("status", &self.status)
            .field("visibility", &self.visibility)
            .field("minimized", &self.minimized)
            .field("oversized", &self.oversized)
            .field("recurring", &self.recurring_event_id.is_some())
            .field("updated", &self.updated)
            .field("has_summary", &self.summary.is_some())
            .field("has_description", &self.description.is_some())
            .field("attendees", &self.attendees.len())
            .field("attendees_omitted", &self.attendees_omitted)
            .field("has_conference", &self.conference.is_some())
            .finish_non_exhaustive()
    }
}

/// Payload of `integrations.google_calendar_event.synced` (version 1, SV3b D12): the provider's
/// state of one event of one calendar of a user's connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GoogleCalendarEventSyncedV1 {
    /// The connection the event was read through.
    #[schemars(with = "String")]
    pub connection_id: Uuid,
    /// The user who owns the connection.
    #[schemars(with = "String")]
    pub owner_user_id: Uuid,
    /// The Google account's email address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_email: Option<String>,
    /// The calendar id (`primary` or an address).
    pub calendar_id: String,
    /// The calendar listing the event belongs to, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub listing_id: Option<Uuid>,
    /// The event.
    pub event: GoogleCalendarEvent,
}

/// Payload of `integrations.google_calendar.resynced` (version 1, SV3b D12): a full resync of
/// one calendar finished; events in the window that it did not report are gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GoogleCalendarResyncedV1 {
    /// The connection.
    #[schemars(with = "String")]
    pub connection_id: Uuid,
    /// The user who owns the connection.
    #[schemars(with = "String")]
    pub owner_user_id: Uuid,
    /// The calendar id.
    pub calendar_id: String,
    /// The calendar listing.
    #[schemars(with = "String")]
    pub listing_id: Uuid,
    /// When the resync started; the item's version (in milliseconds).
    #[schemars(with = "String")]
    pub started_at: Timestamp,
    /// The start of the window the resync covered.
    #[schemars(with = "String")]
    pub window_start: Timestamp,
    /// How many events the resync reported.
    pub item_count: u32,
}

/// One Google Meet recording as the event carries it: names, ids and times only. No meeting
/// title, participant name or email, and not the Drive file's name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GoogleMeetRecording {
    /// The recording's resource name (`conferenceRecords/{record}/recordings/{id}`).
    pub name: String,
    /// The conference record's resource name (`conferenceRecords/{record}`).
    pub conference_record: String,
    /// The meeting space's resource name (`spaces/{id}`).
    pub space: String,
    /// The space's meeting code (`abc-mnop-xyz`), when Google gave one; it keys the match with
    /// the calendar event's Meet link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting_code: Option<String>,
    /// When the conference started.
    #[schemars(with = "String")]
    pub conference_start: Timestamp,
    /// When the conference ended.
    #[schemars(with = "String")]
    pub conference_end: Timestamp,
    /// When the recording started.
    #[schemars(with = "String")]
    pub start: Timestamp,
    /// When the recording ended; the item's version (in milliseconds).
    #[schemars(with = "String")]
    pub end: Timestamp,
    /// The id of the recording's file in the owner's Drive.
    pub drive_file_id: String,
}

/// Payload of `integrations.google_meet_recording.synced` (version 1, CC1b D6): a Meet
/// recording is generated and in the connection owner's Drive. Meetings reads the file's
/// metadata and bytes through `GoogleMeetRecordings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GoogleMeetRecordingSyncedV1 {
    /// The connection the recording was found through.
    #[schemars(with = "String")]
    pub connection_id: Uuid,
    /// The user who owns the connection.
    #[schemars(with = "String")]
    pub owner_user_id: Uuid,
    /// The recording.
    pub recording: GoogleMeetRecording,
}

/// One file of a Zoom cloud recording as the event carries it: ids, types, sizes and times.
/// No download URL (Meetings reads a fresh one through `ZoomRecordings`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ZoomRecordingFileV1 {
    /// Zoom's file id.
    pub id: String,
    /// Zoom's `recording_type` (`shared_screen_with_speaker_view`, `audio_only`, ...), when
    /// Zoom says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_type: Option<String>,
    /// Zoom's `file_type` (`MP4`, `M4A`, `TRANSCRIPT`, ...).
    pub file_type: String,
    /// Zoom's `file_extension` (`MP4`, `VTT`, ...), when Zoom says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_extension: Option<String>,
    /// The size in bytes.
    pub file_size: u64,
    /// When the file's recording started, when Zoom says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub recording_start: Option<Timestamp>,
    /// When the file's recording ended, when Zoom says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub recording_end: Option<Timestamp>,
}

/// Payload of `integrations.zoom_recording.synced` (version 1, CC1b D7): one meeting instance of
/// the Zoom account whose MP4 files are all `completed`. Ids, sizes and times only: no topic, no
/// host id or email, no download URL. Meetings reads the details and the bytes through
/// `ZoomRecordings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ZoomRecordingSyncedV1 {
    /// The connection the recording was found through.
    #[schemars(with = "String")]
    pub connection_id: Uuid,
    /// The meeting instance's UUID (Zoom's `uuid`, case-sensitive; it may start with `/` or
    /// contain `//`).
    pub meeting_uuid: String,
    /// The meeting's numeric id, shared by the instances of a recurring meeting.
    pub meeting_id: i64,
    /// When the meeting instance started.
    #[schemars(with = "String")]
    pub start_time: Timestamp,
    /// The completed files of the instance.
    pub files: Vec<ZoomRecordingFileV1>,
}

/// Payload of `integrations.granola_note.synced` (version 1, ADR-0047): says only that a note in the
/// connection's Wrapt folder exists or changed. No title, names, emails, summary or
/// transcript; the Meetings module reads the note through `GranolaNotes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GranolaNoteSyncedV1 {
    /// The connection the note was listed through.
    #[schemars(with = "String")]
    pub connection_id: Uuid,
    /// Granola's note id (`not_...`).
    pub note_id: String,
    /// When the note was created.
    #[schemars(with = "String")]
    pub created_at: Timestamp,
    /// Granola's `updated_at`; the item's version (in milliseconds).
    #[schemars(with = "String")]
    pub updated_at: Timestamp,
    /// When the note was deleted, when Granola says.
    #[schemars(with = "Option<String>")]
    pub deleted_at: Option<Timestamp>,
}

/// The stored receipt an `integrations.action.executed` event names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActionReceiptRef {
    /// The receipt row id.
    #[schemars(with = "String")]
    pub id: Uuid,
    /// The provider's id of what was created (Gmail message id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
    /// The provider's thread id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

/// Payload of `integrations.action.executed` (version 1). The event's visibility is the
/// source's (ADR-0110 §11 B1): restricted to the sender and the source's readers, carrying the
/// source's data classes. Consumers (the CRM timeline, Campaigns partner history) resolve what
/// they show against the source at read time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActionExecutedV1 {
    /// The action kind (`email`).
    pub kind: String,
    /// The provider (`google`).
    pub provider: String,
    /// The stored receipt.
    pub receipt: ActionReceiptRef,
    /// The C8 proposal that authorized it (`PC-12`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal_ref: Option<String>,
    /// What it was drafted from, `{kind, ref}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<Value>,
    /// Recipients.
    pub to: Vec<String>,
    /// Copied recipients.
    pub cc: Vec<String>,
    /// The subject.
    pub subject: String,
    /// CRM keys the person sent from.
    pub subject_refs: Vec<String>,
}

/// Payload of `integrations.action.failed` (version 1): as [`ActionExecutedV1`] without a
/// receipt, with the stable failure code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActionFailedV1 {
    /// The action kind (`email`).
    pub kind: String,
    /// The provider (`google`).
    pub provider: String,
    /// The failure code (`mail_not_enabled`, `provider_rejected`, `unknown_outcome`, ...).
    pub error_code: String,
    /// The C8 proposal that authorized it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal_ref: Option<String>,
    /// What it was drafted from, `{kind, ref}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<Value>,
    /// Recipients.
    pub to: Vec<String>,
    /// Copied recipients.
    pub cc: Vec<String>,
    /// The subject.
    pub subject: String,
    /// CRM keys the person sent from.
    pub subject_refs: Vec<String>,
}

/// The event's JSON, for tests and for the core's generic emit path.
///
/// # Errors
/// Never for the payloads in this module.
pub fn to_value<T: Serialize>(payload: &T) -> Result<Value, serde_json::Error> {
    serde_json::to_value(payload)
}
