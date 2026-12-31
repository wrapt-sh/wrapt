//! Request and response DTOs of the Meetings REST API (plan D17, ADR-0004). Input objects refuse
//! unknown members. Nothing here carries a join URL: those never leave the module (plan D2).

use serde::{Deserialize, Deserializer, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::page::Cursor;
use wrapt_core::wire::Code;
use wrapt_core::{Date, Timestamp, Version};

use crate::{
    ActionItemState, ActionTaskStatus, CaptureStatus, DecisionReason, DecisionState,
    FollowUpStatus, InsightsState, MeetingCategory, MeetingKind, MeetingPlatform, MeetingStatus,
    MeetingVisibility, ParticipantResponse, ParticipantRole, RecordDecision, SeriesImportMode,
    SkipReason, SpeakerRule, StageState, SummarySource, TopicKind, WhenFilter,
};

/// A present member, even when it is `null`: distinguishes "clear it" from "leave it".
fn nullable<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// A person as the screens show them: a name and an avatar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PersonSummary {
    /// The display name.
    pub name: String,
    /// The user, when the person has an account.
    pub user_id: Option<UserId>,
    /// The avatar URL of a user.
    pub avatar_url: Option<String>,
    /// Whether the person is outside the company.
    pub external: bool,
}

/// The participants of a meeting in a list row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ParticipantsSummary {
    /// How many people took part or were invited, rooms excluded.
    pub total: u32,
    /// Whether anyone is outside the company.
    pub external: bool,
    /// The first few, internal people first.
    pub people: Vec<PersonSummary>,
}

/// What became of the import of a meeting (plan D6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ImportInfo {
    /// Where the meeting stands.
    pub status: MeetingStatus,
    /// What the rules decided.
    pub decision: RecordDecision,
    /// Why, when it is not a plain import.
    pub reason: Option<DecisionReason>,
}

/// The project a record belongs to, as the screens show it (ADR-0112). Only present while
/// `projects.isolation` is on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = MeetingsProjectChip)]
pub struct ProjectChip {
    /// The project id.
    pub id: Uuid,
    /// The slug.
    pub slug: String,
    /// The name.
    pub name: String,
}

/// One meeting in the calls list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MeetingSummary {
    /// The id.
    pub id: Uuid,
    /// The key, `M-41`.
    pub key: String,
    /// The title.
    pub title: String,
    /// The scheduled start.
    pub scheduled_start: Option<Timestamp>,
    /// The scheduled end.
    pub scheduled_end: Option<Timestamp>,
    /// When the meeting started, from the note.
    pub started_at: Option<Timestamp>,
    /// When it ended, from the note.
    pub ended_at: Option<Timestamp>,
    /// How long it lasted, in seconds.
    pub duration_seconds: Option<i64>,
    /// The video platform.
    pub platform: MeetingPlatform,
    /// Internal or external.
    pub kind: MeetingKind,
    /// The internal category.
    pub category: MeetingCategory,
    /// The lock: a private meeting.
    pub private: bool,
    /// The people.
    pub participants: ParticipantsSummary,
    /// The import state and its reason.
    pub import: ImportInfo,
    /// Where the insights stand.
    pub insights_state: InsightsState,
    /// The version for `If-Match`.
    pub version: Version,
    /// Whether a native video recording of the meeting is stored (CC1b D11). Optional in the
    /// schema, so older clients and fixtures stay valid.
    #[serde(default)]
    #[schema(required = false)]
    pub has_recording: bool,
    /// The names of the CRM companies the meeting is linked to, primary first (list chips; CC3
    /// D6). Optional in the schema, so older clients and fixtures stay valid.
    #[serde(default)]
    #[schema(required = false)]
    pub companies: Vec<String>,
    /// The recurring series the meeting belongs to (CC3 D12). Optional in the schema, so older
    /// clients and fixtures stay valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub series: Option<SeriesRef>,
    /// The meeting's project (ADR-0112); absent while project isolation is off. Optional in the
    /// schema, so older clients and fixtures stay valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub project: Option<ProjectChip>,
    /// The other projects the meeting is shared with (ADR-0112, PJ4S), only those the caller
    /// reaches; omitted when there are none. Optional in the schema, so older clients and fixtures
    /// stay valid.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub shared_projects: Vec<ProjectChip>,
}

/// The series of a meeting: its id and title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SeriesRef {
    /// The series id.
    pub id: Uuid,
    /// The series title.
    pub title: String,
}

/// What a series changes about its occurrences (CC3 D8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SeriesSettings {
    /// What the series does to the import of its occurrences.
    pub import_mode: SeriesImportMode,
    /// A one-to-one in this series is a standard meeting, not a private one (step 4 exception).
    pub one_on_one_standard: bool,
    /// Items with a clear owner become tasks without a suggestion step (MTG-FR-47).
    pub auto_create_tasks: bool,
}

/// One series in the series list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SeriesSummary {
    /// The id.
    pub id: Uuid,
    /// The title.
    pub title: String,
    /// The organiser, by name.
    pub organiser: Option<PersonSummary>,
    /// The latest occurrence the reader can see that has started.
    pub last_occurrence: Option<Timestamp>,
    /// The next occurrence the reader can see that has not started.
    pub next_occurrence: Option<Timestamp>,
    /// How many occurrences the reader can see.
    pub occurrences: u32,
    /// The settings.
    pub settings: SeriesSettings,
    /// The version for `If-Match`.
    pub version: Version,
    /// Whether the reader may change every setting: the organiser or an admin.
    pub can_edit: bool,
    /// Whether the reader may make the import stricter: an internal attendee.
    pub can_restrict: bool,
    /// The series' project, that of its first meeting (ADR-0112); absent while project isolation
    /// is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub project: Option<ProjectChip>,
}

/// One series with the occurrences the reader can see, newest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SeriesDetail {
    /// The list row's fields.
    #[serde(flatten)]
    pub row: SeriesSummary,
    /// The visible occurrences, newest first.
    pub meetings: Vec<MeetingSummary>,
}

/// `GET /meetings/series` paging.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSeries {
    /// The continuation.
    pub cursor: Option<Cursor>,
    /// The project: a slug, an id or `all` (ADR-0112). Required unless the caller has exactly one
    /// project; ignored while project isolation is off.
    pub project: Option<String>,
    /// The page size, 1 to 200 (default 50).
    pub limit: Option<u16>,
}

/// `PATCH /meetings/series/{id}`: only the members present change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchSeries {
    /// What the series does to the import of its occurrences.
    #[serde(default)]
    pub import_mode: Option<SeriesImportMode>,
    /// A one-to-one in this series is a standard meeting.
    #[serde(default)]
    pub one_on_one_standard: Option<bool>,
    /// Create tasks for clear items without a suggestion step (the organiser only).
    #[serde(default)]
    pub auto_create_tasks: Option<bool>,
}

/// An open action item of the previous occurrence of the series (CC3 D12; MTG-FR-36).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FollowUp {
    /// The previous occurrence's action item.
    pub action_item_id: crate::ActionItemId,
    /// The previous meeting's key.
    pub meeting: String,
    /// The text.
    pub text: String,
    /// The owner, by name.
    pub owner: Option<PersonSummary>,
    /// What the insights of this meeting say became of it; `None` without insights.
    pub ai_status: Option<FollowUpStatus>,
    /// The task Tasks holds for it (`T-n`).
    pub task_ref: Option<String>,
    /// The state of that task.
    pub task_status: Option<ActionTaskStatus>,
}

/// A CRM person a participant was matched to (CC3 D6). The key and the name, never the id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = MeetingPersonRef)]
pub struct PersonRef {
    /// The CRM key, `P-n`.
    #[serde(rename = "ref")]
    pub reference: String,
    /// The person's name as the CRM knows it.
    pub name: String,
}

/// A CRM company a meeting is linked to (CC3 D6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MeetingCompany {
    /// The CRM key, `C-n`.
    #[serde(rename = "ref")]
    pub reference: String,
    /// The company's name.
    pub name: String,
    /// The company's relationship; it decides the meeting's category when the company is primary.
    pub relationship: Option<MeetingCategory>,
    /// The company with most external participants.
    pub primary: bool,
}

/// A domain the CRM does not know, offered as a new company ("Add to CRM", MTG-FR-64).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CrmSuggestion {
    /// The registrable domain.
    pub domain: String,
    /// The name derived from the domain.
    pub derived_name: String,
}

/// `POST /meetings/{key}:addToCrm`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddToCrm {
    /// The suggested domain.
    pub domain: String,
    /// The company name; defaults to the name derived from the domain.
    #[serde(default)]
    pub name: Option<String>,
}

/// `POST /meetings/{key}:dismissCrmSuggestion`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DismissCrmSuggestion {
    /// The suggested domain to ignore for good.
    pub domain: String,
}

/// A participant in the details rail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Participant {
    /// The id of the row.
    pub id: Uuid,
    /// The display name.
    pub name: String,
    /// The address.
    pub email: Option<String>,
    /// The user, when the person has an account.
    pub user_id: Option<UserId>,
    /// The avatar URL of a user.
    pub avatar_url: Option<String>,
    /// Whether the person is inside the company.
    pub internal: bool,
    /// The role in the meeting.
    pub role: ParticipantRole,
    /// The answer to the invitation.
    pub response: ParticipantResponse,
    /// Whether the person spoke or joined.
    pub attended: bool,
    /// The CRM person the participant was matched to (external people only; CC3 D6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub person: Option<PersonRef>,
}

/// The summary of the primary capture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SummaryView {
    /// The Markdown text; absent when there is none (or it was purged).
    pub markdown: Option<String>,
    /// Granola's text, or an edited version.
    pub source: SummarySource,
    /// Who edited it.
    pub edited_by: Option<PersonSummary>,
    /// When it was edited.
    pub edited_at: Option<Timestamp>,
    /// Where the note lives in Granola.
    pub web_url: Option<String>,
}

/// A span of the transcript, in milliseconds from its start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Span {
    /// The start.
    pub start_ms: i64,
    /// The end.
    pub end_ms: i64,
}

/// A chapter of the transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ChapterView {
    /// The id.
    pub id: Uuid,
    /// The title.
    pub title: String,
    /// Where it starts.
    pub start_ms: i64,
    /// A line of summary.
    pub summary: Option<String>,
}

/// A decision taken in the meeting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DecisionView {
    /// The id.
    pub id: crate::DecisionId,
    /// The text.
    pub text: String,
    /// Active or dismissed.
    pub state: DecisionState,
    /// Whether a person edited it.
    pub edited: bool,
    /// Where in the transcript it was said.
    pub evidence: Vec<Span>,
    /// Why it was dismissed.
    pub dismiss_reason: Option<String>,
}

/// An action item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ActionItemView {
    /// The id.
    pub id: crate::ActionItemId,
    /// The text.
    pub text: String,
    /// The suggested owner.
    pub owner: Option<PersonSummary>,
    /// Whose commitment it is.
    pub owner_side: String,
    /// The due date.
    pub due_date: Option<Date>,
    /// The due date as said.
    pub due_phrase: Option<String>,
    /// Where it stands.
    pub state: ActionItemState,
    /// The task Tasks holds for it (`T-n`).
    pub task_ref: Option<String>,
    /// The fields a person changed.
    pub edited_fields: Vec<String>,
    /// Where in the transcript it was said.
    pub evidence: Vec<Span>,
    /// The first moment of the evidence, for the timestamp chip.
    pub evidence_ms: Option<i64>,
}

/// An action item with the meeting it came from, for the list across meetings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ActionItemRow {
    /// The item.
    #[serde(flatten)]
    pub item: ActionItemView,
    /// The meeting's key.
    pub meeting: String,
    /// The meeting's title.
    pub meeting_title: String,
    /// When the meeting took place.
    pub meeting_at: Option<Timestamp>,
    /// The meeting's project (ADR-0112); absent while project isolation is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub project: Option<ProjectChip>,
}

/// A topic of a meeting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TopicView {
    /// The stable slug.
    pub slug: String,
    /// The name.
    pub name: String,
    /// A seeded theme or a free topic.
    pub kind: TopicKind,
}

/// An entity the meeting was discussed with (`discussed_in`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DiscussedIn {
    /// The entity's key.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: String,
    /// Its title.
    pub title: String,
}

/// One note of the meeting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CaptureView {
    /// The id.
    pub id: crate::CaptureId,
    /// Granola's note id.
    pub note_id: String,
    /// Imported, failed, removed from Granola or skipped.
    pub status: CaptureStatus,
    /// Whether this is the capture the meeting shows.
    pub primary: bool,
    /// The note-taker.
    pub owner: Option<PersonSummary>,
    /// When the note was created.
    pub created_at: Option<Timestamp>,
    /// A stable failure code.
    pub failure_reason: Option<String>,
}

/// One native video recording (one Meet recording or one part of a Zoom cloud recording) of a
/// meeting (CC1b D11).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RecordingView {
    /// The id.
    pub id: Uuid,
    /// Where it comes from.
    pub provider: crate::RecordingProvider,
    /// Where it stands.
    pub status: crate::RecordingStatus,
    /// When this recording part started.
    pub started_at: Timestamp,
    /// When it ended.
    pub ended_at: Timestamp,
    /// How long the video runs, in milliseconds, when known.
    pub duration_ms: Option<i64>,
    /// The size of the stored original, when stored.
    pub size_bytes: Option<i64>,
    /// Why it was not stored (`manual_skip`, `objection`, `removed_at_source`, ...).
    pub skip_reason: Option<String>,
    /// A stable failure code, when fetching failed.
    pub failure_reason: Option<String>,
    /// Where the HLS packaging stands (`none`, `pending`, `processing`, `ready`, `failed` or
    /// `waiting_toolchain`; CC3 D4). Optional in the schema, so older clients stay valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub package_state: Option<String>,
}

/// What the Recording tab needs to know before it asks for the manifest (CC3 D5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MeetingMedia {
    /// `processing`, `ready`, `waiting_toolchain` or `failed`: the best state among the stored
    /// recordings (a ready part wins over a failed one).
    pub state: String,
}

/// The last run of the insights.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunProvenance {
    /// The model that answered.
    pub model: Option<String>,
    /// The prompt version.
    pub prompt_version: String,
    /// `running`, `succeeded` or `failed`.
    pub status: String,
    /// The processing generation.
    pub generation: i64,
    /// A stable failure code.
    pub error_code: Option<String>,
    /// When it finished.
    pub finished_at: Option<Timestamp>,
}

/// One stage of the pipeline (plan D20).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct StageStatus {
    /// `import`, `insights`, `topics`, `links`, `tasks` or `search`.
    pub stage: String,
    /// Where it stands.
    pub state: StageState,
}

/// What the viewer may do to the meeting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MeetingCapabilities {
    /// Edit the title, summary, decisions and action items.
    pub edit: bool,
    /// The meeting owner: change visibility, rename speakers.
    pub owner: bool,
    /// Skip the recording (or take the skip back).
    pub skip: bool,
    /// Regenerate and retry.
    pub regenerate: bool,
    /// Decide an "Add to CRM" suggestion: the meeting owner or an admin (CC3 D6).
    #[serde(default)]
    #[schema(required = false)]
    pub can_decide_crm: bool,
}

/// A meeting in full, as the page and its details rail show it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MeetingDetail {
    /// The list row's fields.
    #[serde(flatten)]
    pub row: MeetingSummary,
    /// The meeting owner.
    pub owner: Option<PersonSummary>,
    /// Whether the meeting is hosted by the company.
    pub hosted_by_us: bool,
    /// The category was set by a person.
    pub category_manual: bool,
    /// The IANA time zone of the invitation.
    pub timezone: Option<String>,
    /// The people, with their roles.
    pub people: Vec<Participant>,
    /// The CRM companies of the meeting, primary first (CC3 D6).
    #[serde(default)]
    #[schema(required = false)]
    pub companies: Vec<MeetingCompany>,
    /// Domains the CRM does not know yet, offered as new companies (CC3 D6).
    #[serde(default)]
    #[schema(required = false)]
    pub crm_suggestions: Vec<CrmSuggestion>,
    /// The summary of the primary capture.
    pub summary: Option<SummaryView>,
    /// The chapters.
    pub chapters: Vec<ChapterView>,
    /// The decisions that are not dismissed or superseded, then the dismissed ones.
    pub decisions: Vec<DecisionView>,
    /// The action items, not yet tasks first.
    pub action_items: Vec<ActionItemView>,
    /// The topics: themes, then free topics.
    pub topics: Vec<TopicView>,
    /// What the meeting was discussed with.
    pub discussed_in: Vec<DiscussedIn>,
    /// The notes of the meeting, the primary one first.
    pub captures: Vec<CaptureView>,
    /// The native video recordings of the meeting, oldest first (CC1b D11). Optional in the
    /// schema, so older clients and fixtures stay valid.
    #[serde(default)]
    #[schema(required = false)]
    pub recordings: Vec<RecordingView>,
    /// The state of the playable media, when the meeting has a stored recording (CC3 D5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub media: Option<MeetingMedia>,
    /// The previous occurrence's open items and what became of them (CC3 D12). Optional in the
    /// schema, so older clients and fixtures stay valid.
    #[serde(default)]
    #[schema(required = false)]
    pub follow_ups: Vec<FollowUp>,
    /// Set when the Granola note is no longer readable but its content was kept (CC3 D16,
    /// MTG-FR-89): the screen shows "Removed from Granola".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub source_removed: Option<SourceRemoved>,
    /// The follow-up drafts agents proposed and the owner accepted (CC3 D15). Optional in the
    /// schema, so older clients and fixtures stay valid.
    #[serde(default)]
    #[schema(required = false)]
    pub drafts: Vec<MeetingDraft>,
    /// The last run of the insights.
    pub last_run: Option<RunProvenance>,
    /// The pipeline, stage by stage.
    pub pipeline: Vec<StageStatus>,
    /// What the viewer may do.
    pub capabilities: MeetingCapabilities,
}

/// A follow-up draft attached to a meeting by an accepted `meetings.add_draft` proposal (CC3
/// D15). It carries the meeting's access rules and class.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MeetingDraft {
    /// The id.
    pub id: Uuid,
    /// The title.
    pub title: String,
    /// The draft, in Markdown.
    pub body_md: String,
    /// The accepted proposal that brought it.
    pub proposal_id: Uuid,
    /// Who the agent acted for.
    pub created_by: Option<PersonSummary>,
    /// When the draft was attached.
    pub created_at: Timestamp,
}

/// A note that left Granola after its content was imported (CC3 D16).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SourceRemoved {
    /// When Wrapt saw that the note was gone.
    pub at: Timestamp,
}

/// A transcript rendered as a file (CC3 D14): what `GET /meetings/{key}/transcript/download` sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptFile {
    /// The file name, `M-41-transcript.txt`.
    pub filename: String,
    /// The media type.
    #[serde(deserialize_with = "wrapt_core::wire::code")]
    pub content_type: Code,
    /// The text.
    pub body: String,
}

/// A speaker of a transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SpeakerView {
    /// The id.
    pub id: Uuid,
    /// The label in the note, such as `Speaker 2`.
    pub label: String,
    /// The name shown: an owner's rename, the participant, or the label.
    pub display_name: String,
    /// How the speaker was attributed.
    pub rule: SpeakerRule,
    /// The participant, when matched.
    pub participant_id: Option<Uuid>,
    /// Whether the meeting owner may rename it (an anonymous label).
    pub renamable: bool,
}

/// One line of a transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SegmentView {
    /// The line number.
    pub seq: i64,
    /// The speaker's id.
    pub speaker_id: Option<Uuid>,
    /// The speaker's name as shown.
    pub speaker: String,
    /// How the speaker was attributed.
    pub rule: SpeakerRule,
    /// The start.
    pub start_ms: i64,
    /// The end.
    pub end_ms: i64,
    /// The words.
    pub text: String,
}

/// A window of a transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TranscriptView {
    /// The capture it belongs to.
    pub capture_id: crate::CaptureId,
    /// The transcript version.
    pub version: i64,
    /// The lines in the window.
    pub segments: Vec<SegmentView>,
    /// Every speaker of the transcript.
    pub speakers: Vec<SpeakerView>,
    /// Set when the window was cut: ask again from here.
    pub next_from_ms: Option<i64>,
}

/// What `GET /meetings` accepts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListMeetings {
    /// Only this kind.
    pub kind: Option<MeetingKind>,
    /// Only these categories (a comma list on the wire); empty means any.
    pub category: Vec<MeetingCategory>,
    /// Only this platform.
    pub platform: Option<MeetingPlatform>,
    /// Past (default) or upcoming.
    pub when: Option<WhenFilter>,
    /// A participant: `me`, a user id or an address.
    pub participant: Option<String>,
    /// Only meetings of this CRM company (`C-12`) (CC3 D13).
    pub company: Option<String>,
    /// Only meetings with this free topic (slug).
    pub topic: Option<String>,
    /// Only meetings with this theme (slug).
    pub theme: Option<String>,
    /// Only occurrences of this series (its id).
    pub series: Option<Uuid>,
    /// Meetings on or after this day (UTC).
    pub from: Option<Date>,
    /// Meetings on or before this day (UTC).
    pub to: Option<Date>,
    /// Only meetings held in this language (a code such as `en`).
    pub language: Option<String>,
    /// `true`: only meetings with an open action item; `false`: only those without one.
    pub has_open_action_items: Option<bool>,
    /// The continuation.
    pub cursor: Option<Cursor>,
    /// The project: a slug, an id or `all` (ADR-0112). Required unless the caller has exactly one
    /// project; ignored while project isolation is off.
    pub project: Option<String>,
    /// The page size, 1 to 200 (default 50).
    pub limit: Option<u16>,
}

/// What `GET /meetings/{key}/transcript` accepts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptQuery {
    /// An alternative capture (default: the primary).
    pub capture: Option<crate::CaptureId>,
    /// From this moment.
    pub from_ms: Option<i64>,
    /// Up to this moment.
    pub to_ms: Option<i64>,
    /// Only this speaker.
    pub speaker: Option<Uuid>,
    /// The most lines to return (default 500, at most 2000).
    pub limit: Option<u32>,
}

/// What `GET /meetings/action-items` accepts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionItemsQuery {
    /// Only this state.
    pub state: Option<ActionItemState>,
    /// An owner: `me` or a user id.
    pub owner: Option<String>,
    /// Only items of this meeting.
    pub meeting: Option<String>,
    /// Meetings from this date.
    pub from: Option<Date>,
    /// Meetings up to this date.
    pub to: Option<Date>,
    /// The continuation.
    pub cursor: Option<Cursor>,
    /// The project: a slug, an id or `all` (ADR-0112). Required unless the caller has exactly one
    /// project; ignored while project isolation is off.
    pub project: Option<String>,
    /// The page size, 1 to 200 (default 50).
    pub limit: Option<u16>,
}

/// `PATCH /meetings/{key}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchMeeting {
    /// A new title, 1 to 255 characters.
    #[serde(default)]
    pub title: Option<String>,
    /// A new category, for internal meetings; it is kept across re-syncs.
    #[serde(default)]
    pub category: Option<MeetingCategory>,
    /// Standard or private; the meeting owner only.
    #[serde(default)]
    pub visibility: Option<MeetingVisibility>,
}

/// `PATCH /meetings/{key}/summary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchSummary {
    /// The edited Markdown.
    pub markdown: String,
}

/// `PATCH /meetings/{key}/speakers/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchSpeaker {
    /// The name to show; `null` or empty takes the rename back.
    #[serde(default, deserialize_with = "nullable")]
    pub display_name: Option<Option<String>>,
}

/// `PATCH /meetings/{key}/decisions/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchDecision {
    /// The corrected text.
    pub text: String,
}

/// `POST /meetings/{key}/decisions/{id}:dismiss`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DismissDecision {
    /// Why, in a few words; it helps the next prompt version.
    #[serde(default)]
    pub reason: Option<String>,
}

/// `PATCH /meetings/{key}/action-items/{id}`: an inline edit before acceptance.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchActionItem {
    /// The corrected text.
    #[serde(default)]
    pub text: Option<String>,
    /// The owner; `null` clears it.
    #[serde(default, deserialize_with = "nullable")]
    pub owner_id: Option<Option<UserId>>,
    /// The due date; `null` clears it.
    #[serde(default, deserialize_with = "nullable")]
    pub due_date: Option<Option<Date>>,
}

/// One suggestion `acceptAll` turned into work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AcceptedItem {
    /// The action item.
    pub item_id: crate::ActionItemId,
    /// Its task.
    pub task_ref: String,
}

/// The answer of `acceptAll`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AcceptAllResult {
    /// The suggestions accepted now.
    pub accepted: Vec<AcceptedItem>,
    /// Suggestions left alone: edited by a person, without a task, or refused by Tasks.
    pub skipped: u32,
}

/// `POST /meetings/{key}:skip`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SkipRequest {
    /// `manual_skip` or `objection`.
    pub reason: SkipReason,
    /// For an objection: the participant who objects. The consent record is about that
    /// participant's email; without it the record is about the meeting itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>)]
    pub objector_participant_id: Option<uuid::Uuid>,
}

/// `POST /meetings/{key}:regenerate`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RegenerateRequest {
    /// A key that makes the request replayable (the `Idempotency-Key` header does too).
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// `POST /meetings/{key}:share` and `:unshare` (ADR-0112, PJ4S).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ShareRequest {
    /// The project to share the meeting with, or to take the share from: a slug or an id.
    pub project: String,
}

/// The projects a meeting is shared with after a share or unshare (the caller may no longer read
/// the meeting itself after taking a share away from a project they administer).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MeetingShares {
    /// The meeting's id.
    pub id: Uuid,
    /// The meeting's key.
    pub meeting: String,
    /// The meeting's version after the change.
    pub version: Version,
    /// The projects it is shared with that the caller reaches.
    pub shared_projects: Vec<ProjectChip>,
    /// `false` when the request changed nothing (it had been done before).
    pub changed: bool,
}

/// `POST /meetings/{key}:retry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RetryRequest {
    /// `insights`, `topics`, `links`, `tasks` or `publish`.
    pub stage: String,
}

/// The processing generation a request started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunStarted {
    /// The meeting being processed.
    pub meeting_id: Uuid,
    /// The generation.
    pub generation: i64,
    /// `false` when the request had been served before and nothing new started.
    pub started: bool,
}

/// The health of one connection the recorder depends on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RecorderConnection {
    /// `granola`, `google` or `zoom`.
    pub provider: String,
    /// `connected`, `not_connected`, `attention` or `unknown`.
    pub status: String,
    /// Whether a connection of the provider exists at all (the Zoom organisation connection is
    /// declared from the server configuration). Absent from answers of older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured: Option<bool>,
    /// When the provider's last sync run finished successfully, when one has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = DateTime)]
    pub last_sync_at: Option<wrapt_core::Timestamp>,
}

/// The rule settings that decide what is imported (plan D6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RecorderRules {
    /// Words that mark a meeting as not to be recorded.
    pub opt_out_markers: Vec<String>,
    /// `private` or `skip`.
    pub opt_out_action: String,
    /// Whether meetings hosted outside the company are imported.
    pub import_hosted_by_others: bool,
}

/// How many calendar meetings of the last 30 days have a shared note in Wrapt (CC3 D16,
/// MTG-FR-86).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RecorderCoverage {
    /// The window in days.
    pub window_days: u32,
    /// Calendar meetings that ended 24 hours to 30 days ago and should have a note.
    pub eligible: u32,
    /// Of those, the ones whose Granola content was imported within 24 hours of their end.
    pub covered: u32,
    /// `covered / eligible`; `null` while nothing is eligible.
    pub share: Option<f64>,
}

/// The packaging toolchain the Recorder reports (CC3 D16).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RecorderToolchain {
    /// `none`, `process` or `docker`.
    pub mode: String,
    /// Whether packaging can be attempted.
    pub available: bool,
}

/// `GET /meetings/recorder`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RecorderStatus {
    /// Whether the module is on.
    pub enabled: bool,
    /// The connections.
    pub connections: Vec<RecorderConnection>,
    /// The rules.
    pub rules: RecorderRules,
    /// Meetings imported in the last 30 days.
    pub imported_30d: u32,
    /// Notes that failed to import in the last 30 days.
    pub failed_30d: u32,
    /// Meetings not imported because of a rule or a person in the last 30 days.
    pub skipped_30d: u32,
    /// The shared-note coverage of the last 30 days (CC3 D16). Optional in the schema, so older
    /// clients and fixtures stay valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub coverage: Option<RecorderCoverage>,
    /// The media toolchain (CC3 D16). Optional in the schema, like `coverage`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub media_toolchain: Option<RecorderToolchain>,
}

// ---- media manifest (CC3 D5, ADR-0041) ----------------------------------------------------------

/// Which streams the manifest can offer: `ready`, `processing` or `none`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaStatus {
    /// The video stream.
    pub video: String,
    /// The audio stream.
    pub audio: String,
    /// The captions (from the transcript).
    pub captions: String,
}

/// A caption track of one part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CaptionTrack {
    /// The language.
    pub lang: String,
    /// The WebVTT URL (cue times are part-local).
    pub url: String,
}

/// One recording part on the playback timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaPart {
    /// The recording id.
    pub recording_id: Uuid,
    /// When the part started (absolute).
    pub started_at: Timestamp,
    /// When the part ended (absolute).
    pub ended_at: Timestamp,
    /// Where the part starts on the playback timeline (parts are back to back).
    pub offset_ms: i64,
    /// How long the part plays.
    pub duration_ms: i64,
    /// The master playlist, under a 4-hour grant.
    pub hls: String,
    /// The thumbnails index (`thumbs.vtt`), when written.
    pub thumbnails: Option<String>,
    /// The waveform peaks (`peaks.json`), when written.
    pub waveform: Option<String>,
    /// The part has a video stream.
    pub has_video: bool,
    /// The part has an audio stream.
    pub has_audio: bool,
    /// Caption tracks of this part.
    pub captions: Vec<CaptionTrack>,
}

/// A pause between two parts: "Recording paused 11:20 to 11:23".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaGap {
    /// The recording that ended before the pause.
    pub after_part: Uuid,
    /// When the pause started.
    pub from: Timestamp,
    /// When the next part started.
    pub to: Timestamp,
}

/// A source the player can play (the ADR-0041 shape: the first part is the primary one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaSource {
    /// `primary`, or the part's recording id for the others.
    pub id: String,
    /// `primary` for the first part, `part` for the others.
    pub role: String,
    /// The part this source plays.
    pub recording_id: Uuid,
    /// The master playlist.
    pub hls: String,
    /// The source has audio.
    pub audio: bool,
}

/// A chapter on both clocks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaChapter {
    /// The title.
    pub title: String,
    /// The start on the transcript clock (what links and transcript lines use).
    pub start_ms: i64,
    /// The start on the playback clock; a chapter in a pause starts at the next part, and one
    /// outside the recording has none.
    pub playback_ms: Option<i64>,
}

/// One part's place on the clocks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ClockPart {
    /// The recording id.
    pub recording_id: Uuid,
    /// When the part started (absolute).
    pub started_at: Timestamp,
    /// When the part ended (absolute).
    pub ended_at: Timestamp,
    /// Where the part starts on the playback timeline.
    pub offset_ms: i64,
    /// How long the part plays.
    pub duration_ms: i64,
}

/// The three clocks of CC3 review M8: transcript, absolute and playback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaClock {
    /// The absolute time of transcript time 0 (the first line), when the meeting has a transcript.
    pub transcript_started_at: Option<Timestamp>,
    /// The parts with their playback offsets.
    pub parts: Vec<ClockPart>,
}

/// `GET /meetings/{key}/media`: what the player needs. It carries grants that expire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaManifest {
    /// The meeting key.
    #[serde(rename = "ref")]
    pub meeting: String,
    /// The playback length: the parts back to back.
    pub duration_ms: i64,
    /// What is ready.
    pub status: MediaStatus,
    /// The playable sources.
    pub sources: Vec<MediaSource>,
    /// The parts that are ready, by start.
    pub parts: Vec<MediaPart>,
    /// The pauses between parts.
    pub gaps: Vec<MediaGap>,
    /// The captions of the first part.
    pub captions: Vec<CaptionTrack>,
    /// The speaker timeline (`/media/timeline.json`).
    pub timeline: Option<String>,
    /// The waveform of the first part.
    pub waveform: Option<String>,
    /// The thumbnails of the first part.
    pub thumbnails: Option<String>,
    /// The chapters, on both clocks.
    pub chapters: Vec<MediaChapter>,
    /// The clocks.
    pub clock: MediaClock,
    /// When the grants stop working; ask again after that.
    pub expires_at: Option<Timestamp>,
}

/// One speaking interval on the playback clock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SpeakingInterval {
    /// The start.
    pub start_ms: i64,
    /// The end.
    pub end_ms: i64,
    /// The speaker's display name.
    pub speaker: String,
}

/// `GET /meetings/{key}/media/timeline.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MediaTimeline {
    /// Who spoke when, from the transcript.
    pub speaking: Vec<SpeakingInterval>,
    /// Screen-sharing intervals: no source in M1, always empty.
    pub screen: Vec<SpeakingInterval>,
    /// Presence intervals: no source in M1, always empty.
    pub presence: Vec<SpeakingInterval>,
}
