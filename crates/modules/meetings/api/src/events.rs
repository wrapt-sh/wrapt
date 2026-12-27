//! Event payloads (`meetings.*`, version 1; plan D14, ADR-0006). Payloads carry refs, ids, times,
//! kind, category, visibility and counts. They never carry transcript or summary text, and a
//! title only for a standard meeting.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::time::Timestamp;

use crate::{DecisionReason, HeldEvidence, MeetingCategory, MeetingKind, MeetingVisibility};

/// A note was imported as a capture of a meeting (new, changed, or back after a failure).
pub const CAPTURE_IMPORTED: &str = "meetings.capture.imported";
/// Importing a note failed for good.
pub const CAPTURE_FAILED: &str = "meetings.capture.failed";
/// A meeting has a new current transcript.
pub const MEETING_TRANSCRIBED: &str = "meetings.meeting.transcribed";
/// A meeting is known to have taken place; emitted once per meeting.
pub const MEETING_HELD: &str = "meetings.meeting.held";
/// A meeting is not imported (rule or person), or what was imported was purged.
pub const MEETING_RECORDING_SKIPPED: &str = "meetings.meeting.recording_skipped";
/// The insights of a transcript are stored and the meeting is ready (search, activity).
pub const MEETING_SUMMARIZED: &str = "meetings.meeting.summarized";
/// An action item was extracted from a meeting.
pub const ACTION_ITEM_EXTRACTED: &str = "meetings.action_item.extracted";
/// A suggested action item was superseded by a newer run.
pub const ACTION_ITEM_SUPERSEDED: &str = "meetings.action_item.superseded";
/// A decision was recorded from a meeting.
pub const DECISION_RECORDED: &str = "meetings.decision.recorded";

// The version 1 shape of the category in every `meetings.*` payload. The DTO `MeetingCategory`
// gained the CRM relationship values; an event payload says `unknown` for them (ADR-0006: a
// changed enum needs a new payload version). The doc comments below are the v1 schema text.
/// The internal category of a meeting (plan D8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "MeetingCategory")]
pub enum EventMeetingCategory {
    /// Every active staff user is invited.
    #[serde(rename = "company_wide")]
    CompanyWide,
    /// Exactly two internal humans and nobody else.
    #[serde(rename = "one_on_one")]
    OneOnOne,
    /// Any other internal meeting.
    #[serde(rename = "team")]
    Team,
    /// A candidate interview (set by M1 rules).
    #[serde(rename = "candidate")]
    Candidate,
    /// An external meeting before CRM matching.
    #[serde(rename = "unknown")]
    Unknown,
}

impl From<MeetingCategory> for EventMeetingCategory {
    fn from(category: MeetingCategory) -> Self {
        match category {
            MeetingCategory::CompanyWide => Self::CompanyWide,
            MeetingCategory::OneOnOne => Self::OneOnOne,
            MeetingCategory::Team => Self::Team,
            MeetingCategory::Candidate => Self::Candidate,
            MeetingCategory::Unknown
            | MeetingCategory::Customer
            | MeetingCategory::Prospect
            | MeetingCategory::Partner
            | MeetingCategory::Vendor
            | MeetingCategory::Investor
            | MeetingCategory::Other => Self::Unknown,
        }
    }
}

// The version 1 values of the reason in `meetings.meeting.recording_skipped`.
/// Why a decision other than a plain import was taken (plan D2, D6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "DecisionReason")]
pub enum DecisionReasonV1 {
    /// The calendar event is private or confidential.
    #[serde(rename = "private_event")]
    PrivateEvent,
    /// The title or description holds an opt-out marker.
    #[serde(rename = "opt_out_marker")]
    OptOutMarker,
    /// An internal one-to-one.
    #[serde(rename = "one_on_one")]
    OneOnOne,
    /// A person chose "Don't import".
    #[serde(rename = "manual_skip")]
    ManualSkip,
    /// Every internal invitee declined.
    #[serde(rename = "declined")]
    Declined,
    /// A participant objected to the recording.
    #[serde(rename = "objection")]
    Objection,
    /// The meeting is hosted outside the company and importing those is off.
    #[serde(rename = "hosted_by_others")]
    HostedByOthers,
}

/// Payload of `meetings.capture.imported`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CaptureImportedV1 {
    /// The meeting's id.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key, `M-41`.
    pub meeting: String,
    /// The capture's id.
    #[schemars(with = "String")]
    pub capture_id: Uuid,
    /// Granola's note id.
    pub note_id: String,
    /// Whether this capture is the meeting's primary one.
    pub primary: bool,
    /// Internal or external.
    pub kind: MeetingKind,
    /// The internal category (`unknown` for external meetings).
    pub category: EventMeetingCategory,
    /// Standard or private.
    pub visibility: MeetingVisibility,
    /// The title, standard meetings only.
    #[serde(default)]
    pub title: Option<String>,
    /// The version of the capture's current transcript, when it has one.
    #[serde(default)]
    pub transcript_version: Option<i64>,
    /// The meeting owner, when known.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub owner_id: Option<Uuid>,
}

/// Payload of `meetings.capture.failed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CaptureFailedV1 {
    /// The meeting's id.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key.
    pub meeting: String,
    /// The capture's id.
    #[schemars(with = "String")]
    pub capture_id: Uuid,
    /// Granola's note id.
    pub note_id: String,
    /// A short stable code for the failure; never provider text.
    pub reason: String,
    /// The meeting owner, who gets the Inbox item.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub owner_id: Option<Uuid>,
    /// Standard or private.
    pub visibility: MeetingVisibility,
    /// The title, standard meetings only.
    #[serde(default)]
    pub title: Option<String>,
    /// What failed: `import` (the default) or `insights`.
    #[serde(default)]
    pub stage: Option<String>,
    /// Who is told, when not just the owner: the meeting owner and the admins for `insights`.
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub recipients: Vec<Uuid>,
    /// What failed, when it is not a note: `recording` for a native video recording (then
    /// `capture_id` is the recording's id and `note_id` is empty; CC1b D9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Payload of `meetings.meeting.transcribed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeetingTranscribedV1 {
    /// The meeting's id.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key.
    pub meeting: String,
    /// The capture the transcript belongs to.
    #[schemars(with = "String")]
    pub capture_id: Uuid,
    /// The transcript version's id.
    #[schemars(with = "String")]
    pub transcript_id: Uuid,
    /// The transcript version number within the capture.
    pub version: i64,
    /// Lines in the transcript.
    pub segments: u32,
    /// Speakers in the transcript.
    pub speakers: u32,
    /// Whether the capture is the meeting's primary one.
    pub primary: bool,
    /// Internal or external.
    pub kind: MeetingKind,
    /// The internal category.
    pub category: EventMeetingCategory,
    /// Standard or private.
    pub visibility: MeetingVisibility,
    /// The title, standard meetings only.
    #[serde(default)]
    pub title: Option<String>,
}

/// An invitee named in `meetings.meeting.held` when attendance is unknown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HeldInvitee {
    /// The lower-cased address.
    pub email: String,
    /// The workspace user, when the address belongs to one.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub user_id: Option<Uuid>,
    /// Whether the address is in a workspace domain.
    pub internal: bool,
    /// Whether the person accepted.
    pub accepted: bool,
}

/// Payload of `meetings.meeting.held`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeetingHeldV1 {
    /// The meeting's id.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key.
    pub meeting: String,
    /// What showed it took place.
    pub evidence: HeldEvidence,
    /// When it took place (the actual start, else the scheduled start, else the note's creation).
    #[schemars(with = "String")]
    pub held_at: Timestamp,
    /// With `calendar` evidence attendance is unknown, so the invitees stand in for it
    /// (ADR-0046 "Meeting held"); empty for `capture` evidence.
    #[serde(default)]
    pub invitees: Vec<HeldInvitee>,
    /// Internal or external.
    pub kind: MeetingKind,
    /// The internal category.
    pub category: EventMeetingCategory,
    /// Standard or private.
    pub visibility: MeetingVisibility,
    /// The title, standard meetings only.
    #[serde(default)]
    pub title: Option<String>,
}

/// Payload of `meetings.meeting.recording_skipped`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeetingRecordingSkippedV1 {
    /// The meeting's id.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key.
    pub meeting: String,
    /// Why it is not imported.
    pub reason: DecisionReasonV1,
    /// The skipped capture, when a note triggered the decision.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub capture_id: Option<Uuid>,
    /// Internal or external.
    pub kind: MeetingKind,
}

/// Payload of `meetings.meeting.recording_skipped`, version 2: the reason also says `keyword_rule` and `series_rule`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeetingRecordingSkippedV2 {
    /// The meeting's id.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key.
    pub meeting: String,
    /// Why it is not imported.
    pub reason: DecisionReason,
    /// The skipped capture, when a note triggered the decision.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub capture_id: Option<Uuid>,
    /// Internal or external.
    pub kind: MeetingKind,
}

/// Payload of `meetings.meeting.summarized`: counts only; the title for standard meetings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeetingSummarizedV1 {
    /// The meeting's id.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key.
    pub meeting: String,
    /// The transcript version's id the insights are about.
    #[schemars(with = "String")]
    pub transcript_id: Uuid,
    /// The processing generation.
    pub generation: i64,
    /// The language the model reported.
    pub language: String,
    /// Chapters stored.
    pub chapters: u32,
    /// Active decisions.
    pub decisions: u32,
    /// Action items that are not dismissed or superseded.
    pub action_items: u32,
    /// Of those, how many are linked to a task.
    pub linked_tasks: u32,
    /// Entities the meeting is linked to.
    pub mentions: u32,
    /// Topics (themes and free) the meeting carries.
    pub topics: u32,
    /// Entity keys the model named that did not resolve or were not visible.
    pub dropped_refs: u32,
    /// Internal or external.
    pub kind: MeetingKind,
    /// The internal category.
    pub category: EventMeetingCategory,
    /// Standard or private.
    pub visibility: MeetingVisibility,
    /// The title, standard meetings only.
    #[serde(default)]
    pub title: Option<String>,
}

/// Payload of `meetings.action_item.extracted`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActionItemExtractedV1 {
    /// The meeting's id.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key.
    pub meeting: String,
    /// The action item's id.
    #[schemars(with = "String")]
    pub action_item_id: Uuid,
    /// `suggested` for our side, `external` for a customer's commitment.
    pub state: String,
    /// The suggested owner, when known.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub owner_id: Option<Uuid>,
    /// The due date, `2026-10-23`.
    #[serde(default)]
    pub due_date: Option<String>,
    /// The text, standard meetings only.
    #[serde(default)]
    pub text: Option<String>,
    /// Internal or external.
    pub kind: MeetingKind,
    /// Standard or private.
    pub visibility: MeetingVisibility,
}

/// Payload of `meetings.action_item.superseded`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ActionItemSupersededV1 {
    /// The meeting's id.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key.
    pub meeting: String,
    /// The action item's id.
    #[schemars(with = "String")]
    pub action_item_id: Uuid,
    /// The task Tasks holds for it, when one was suggested.
    #[serde(default)]
    pub task_ref: Option<String>,
    /// Standard or private.
    pub visibility: MeetingVisibility,
}

/// Payload of `meetings.decision.recorded`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DecisionRecordedV1 {
    /// The meeting's id.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key.
    pub meeting: String,
    /// The decision's id.
    #[schemars(with = "String")]
    pub decision_id: Uuid,
    /// The decision text, standard meetings only.
    #[serde(default)]
    pub text: Option<String>,
    /// Internal or external.
    pub kind: MeetingKind,
    /// Standard or private.
    pub visibility: MeetingVisibility,
}

/// A native video recording of a meeting is stored (CC1b D11); one per recording part.
pub const MEETING_RECORDED: &str = "meetings.meeting.recorded";

/// Payload of `meetings.meeting.recorded`: ids, provider, counts and times. It never carries a
/// title; a private meeting's event is restricted to its participants (the ACL snapshot).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeetingRecordedV1 {
    /// The meeting's id.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key.
    pub meeting: String,
    /// The recording part that was stored.
    #[schemars(with = "String")]
    pub recording_id: Uuid,
    /// `meet_native` or `zoom_cloud`.
    pub provider: crate::RecordingProvider,
    /// How many recording parts of the meeting are stored now, this one included.
    pub parts: u32,
    /// The video's duration in milliseconds, when known.
    #[serde(default)]
    pub duration_ms: Option<i64>,
    /// Internal or external.
    pub kind: MeetingKind,
    /// The internal category.
    pub category: EventMeetingCategory,
    /// Standard or private.
    pub visibility: MeetingVisibility,
}

/// A meeting changed in a way search and activity care about (plan D16): names of the changed
/// fields, never their content.
pub const MEETING_UPDATED: &str = "meetings.meeting.updated";
/// Who can see a meeting changed.
pub const MEETING_ACL_CHANGED: &str = "meetings.meeting.acl_changed";
/// A calendar event made a new meeting known (plan G6).
pub const MEETING_SCHEDULED: &str = "meetings.meeting.scheduled";
/// The calendar cancelled a meeting that has no imported content (plan G6).
pub const MEETING_CANCELLED: &str = "meetings.meeting.cancelled";
/// An internal invitee of an imported meeting has no connected Google calendar (plan G6 7).
pub const CALENDAR_CONNECT_NEEDED: &str = "meetings.calendar.connect_needed";
/// A meeting was deleted by its owner or an admin, or for a privacy request (CC3 D10).
pub const MEETING_DELETED: &str = "meetings.meeting.deleted";
/// A participant objected to a recording (plan D12).
pub const CONSENT_OBJECTED: &str = "meetings.consent.objected";

/// Payload of `meetings.meeting.updated`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeetingUpdatedV1 {
    /// The meeting's id.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key.
    pub meeting: String,
    /// What changed: `title`, `category`, `summary`, `speaker`, `decision`, `action_item`,
    /// `participants`, `expired` and the like. Names only.
    pub fields: Vec<String>,
    /// Internal or external.
    pub kind: MeetingKind,
    /// The internal category.
    pub category: EventMeetingCategory,
    /// Standard or private.
    pub visibility: MeetingVisibility,
    /// The title, standard meetings only.
    #[serde(default)]
    pub title: Option<String>,
    /// The held evidence, when the change is a stronger one than the first (ADR-0046 "Meeting
    /// held": `capture` after `calendar`).
    #[serde(default)]
    pub evidence: Option<HeldEvidence>,
}

/// Payload of `meetings.meeting.scheduled`: ids, times and kinds; the title only for a meeting
/// everyone may see (never a calendar-only one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeetingScheduledV1 {
    /// The meeting's id.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key.
    pub meeting: String,
    /// The scheduled start.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub scheduled_start: Option<Timestamp>,
    /// The scheduled end.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub scheduled_end: Option<Timestamp>,
    /// `meet` or `zoom`.
    pub platform: String,
    /// The series, when the meeting is an occurrence of one.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub series_id: Option<Uuid>,
    /// Internal or external.
    pub kind: MeetingKind,
    /// The internal category.
    pub category: EventMeetingCategory,
    /// Standard or private.
    pub visibility: MeetingVisibility,
    /// The title, standard meetings only.
    #[serde(default)]
    pub title: Option<String>,
}

/// Payload of `meetings.meeting.cancelled`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeetingCancelledV1 {
    /// The meeting's id.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key.
    pub meeting: String,
    /// The scheduled start it had.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub scheduled_start: Option<Timestamp>,
    /// Internal or external.
    pub kind: MeetingKind,
    /// Standard or private.
    pub visibility: MeetingVisibility,
    /// The title, standard meetings only.
    #[serde(default)]
    pub title: Option<String>,
}

/// Payload of `meetings.calendar.connect_needed`: the person to prompt; the Inbox describer
/// turns it into one `meetings.connect_calendar` item per person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CalendarConnectNeededV1 {
    /// The meeting that shows the gap.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key.
    pub meeting: String,
    /// The person without a connected Google calendar.
    #[schemars(with = "String")]
    pub user_id: Uuid,
}

/// Payload of `meetings.meeting.acl_changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeetingAclChangedV1 {
    /// The meeting's id.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key.
    pub meeting: String,
    /// The visibility before.
    pub from: MeetingVisibility,
    /// The visibility now.
    pub to: MeetingVisibility,
    /// Who changed it.
    #[schemars(with = "String")]
    pub changed_by: Uuid,
    /// Internal or external.
    pub kind: MeetingKind,
}

/// Payload of `meetings.meeting.deleted`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MeetingDeletedV1 {
    /// The meeting's id.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key; it stays reserved.
    #[serde(rename = "ref")]
    pub meeting_ref: String,
    /// Who deleted it.
    #[schemars(with = "String")]
    pub deleted_by: Uuid,
    /// `owner`, `admin` or `privacy_request`.
    pub reason: String,
}

/// Payload of `meetings.consent.objected`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ConsentObjectedV1 {
    /// The meeting's id.
    #[schemars(with = "String")]
    pub meeting_id: Uuid,
    /// The meeting's key.
    pub meeting: String,
    /// The person who objected.
    #[schemars(with = "String")]
    pub objected_by: Uuid,
    /// Whether the content had been imported and was purged.
    pub purged: bool,
    /// Internal or external.
    pub kind: MeetingKind,
}
