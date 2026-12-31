//! The Meetings service. Every method takes the caller's `Ctx`, authorizes itself and checks the
//! `meetings.enabled` kill switch first.

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::page::Page;
use wrapt_core::{Ctx, Version};

use crate::dto::{
    AcceptAllResult, ActionItemRow, ActionItemsQuery, AddToCrm, DismissCrmSuggestion, ListMeetings,
    ListSeries, MediaManifest, MediaTimeline, MeetingDetail, MeetingShares, MeetingSummary,
    PatchActionItem, PatchDecision, PatchMeeting, PatchSeries, PatchSpeaker, PatchSummary,
    RecorderStatus, RunStarted, SeriesDetail, SeriesSummary, SkipRequest, TranscriptQuery,
    TranscriptView,
};
use crate::{ActionItemId, DecisionId, MeetingsError};

/// The Meetings service. Every call can return `Disabled` (kill switch) or `Unavailable`
/// (dependency). Missing and unreadable meetings have the same `NotFound` result. Writes take
/// the meeting's version as `expected` (`None` skips the check; the HTTP layer requires it of
/// agents, which get no writes in M0 and are refused with `Forbidden`).
#[wrapt_core::contract]
#[async_trait]
pub trait MeetingsService: Send + Sync {
    /// Whether the module is enabled for the caller; `Err(Disabled)` when the kill switch is off.
    ///
    /// # Errors
    /// `Disabled`, `Unavailable`.
    async fn ensure_enabled(&self, cx: &Ctx) -> Result<(), MeetingsError>;

    /// The meetings the caller can see, newest first (upcoming ones soonest first).
    ///
    /// # Errors
    /// `Disabled`, `Invalid` for a bad cursor or limit, `Unavailable`.
    async fn list(
        &self,
        cx: &Ctx,
        query: ListMeetings,
    ) -> Result<Page<MeetingSummary>, MeetingsError>;

    /// One meeting in full.
    ///
    /// # Errors
    /// `Disabled`, `NotFound` for a missing or unreadable meeting, `Unavailable`.
    async fn get(&self, cx: &Ctx, key: &str) -> Result<MeetingDetail, MeetingsError>;

    /// A window of a transcript. Reading a private meeting's transcript is audited.
    ///
    /// # Errors
    /// `Disabled`, `NotFound`, `Unavailable`.
    async fn transcript(
        &self,
        cx: &Ctx,
        key: &str,
        query: TranscriptQuery,
    ) -> Result<TranscriptView, MeetingsError>;

    /// The transcript as a file in `format` (CC3 D14): speaker names and times on the transcript
    /// clock. ACL as the transcript; agents are refused, like the captions. Every download is
    /// audited.
    ///
    /// # Errors
    /// `Disabled`, `NotFound`, `Forbidden` for an agent, `Unavailable`.
    async fn transcript_download(
        &self,
        cx: &Ctx,
        key: &str,
        format: crate::TranscriptFormat,
    ) -> Result<crate::dto::TranscriptFile, MeetingsError>;

    /// The playback manifest of a meeting: parts, gaps, grants, chapters and clocks (CC3 D5). Every
    /// grant is audited. Agents are refused.
    ///
    /// # Errors
    /// `Disabled`, `NotFound` for an unreadable meeting or one without a stored recording,
    /// `Forbidden` for an agent, `Unavailable`.
    async fn media(&self, cx: &Ctx, key: &str) -> Result<MediaManifest, MeetingsError>;

    /// WebVTT captions of one recording part, generated from the current transcript; cue times
    /// are part-local. `part` defaults to the first packaged part.
    ///
    /// # Errors
    /// As [`media`](Self::media).
    async fn captions(
        &self,
        cx: &Ctx,
        key: &str,
        part: Option<Uuid>,
    ) -> Result<String, MeetingsError>;

    /// Who spoke when on the playback clock, from the current transcript.
    ///
    /// # Errors
    /// As [`media`](Self::media).
    async fn media_timeline(&self, cx: &Ctx, key: &str) -> Result<MediaTimeline, MeetingsError>;

    /// Action items across the meetings the caller can see, not yet tasks first.
    ///
    /// # Errors
    /// `Disabled`, `Invalid`, `NotFound` for an unreadable `meeting` filter, `Unavailable`.
    async fn action_items(
        &self,
        cx: &Ctx,
        query: ActionItemsQuery,
    ) -> Result<Page<ActionItemRow>, MeetingsError>;

    /// The recorder status: connection health, rule settings and the last 30 days. The counts
    /// cover the meetings of one project: `project` (slug or id), else the caller's only project
    /// (ADR-0112); ignored while project isolation is off.
    ///
    /// # Errors
    /// `Disabled`, `ProjectRequired`, `ProjectModuleDisabled`, `NotFound` for a project the
    /// caller does not reach, `Invalid` for `all`, `Unavailable`.
    async fn recorder(
        &self,
        cx: &Ctx,
        project: Option<String>,
    ) -> Result<RecorderStatus, MeetingsError>;

    /// Changes the title, the category or the visibility.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden` (agents; visibility for anyone but the meeting owner),
    /// `VersionConflict`, `Invalid`, `Disabled`, `Unavailable`.
    async fn update_meeting(
        &self,
        cx: &Ctx,
        key: &str,
        patch: PatchMeeting,
        expected: Option<Version>,
    ) -> Result<MeetingDetail, MeetingsError>;

    /// Replaces the summary with an edited version.
    ///
    /// # Errors
    /// As [`update_meeting`](Self::update_meeting); `Conflict` when there is no summary to edit.
    async fn edit_summary(
        &self,
        cx: &Ctx,
        key: &str,
        patch: PatchSummary,
        expected: Option<Version>,
    ) -> Result<MeetingDetail, MeetingsError>;

    /// Renames an anonymous speaker label (the meeting owner).
    ///
    /// # Errors
    /// As [`update_meeting`](Self::update_meeting); `Conflict` for a speaker that is a person.
    async fn rename_speaker(
        &self,
        cx: &Ctx,
        key: &str,
        speaker: Uuid,
        patch: PatchSpeaker,
        expected: Option<Version>,
    ) -> Result<MeetingDetail, MeetingsError>;

    /// Corrects a decision.
    ///
    /// # Errors
    /// As [`update_meeting`](Self::update_meeting); `NotFound` for an unknown decision.
    async fn edit_decision(
        &self,
        cx: &Ctx,
        key: &str,
        decision: DecisionId,
        patch: PatchDecision,
        expected: Option<Version>,
    ) -> Result<MeetingDetail, MeetingsError>;

    /// Dismisses a decision, with an optional reason that is kept as feedback.
    ///
    /// # Errors
    /// As [`edit_decision`](Self::edit_decision).
    async fn dismiss_decision(
        &self,
        cx: &Ctx,
        key: &str,
        decision: DecisionId,
        reason: Option<String>,
        expected: Option<Version>,
    ) -> Result<MeetingDetail, MeetingsError>;

    /// Edits an action item before it is accepted: the person's own edit of the task through
    /// Tasks, then the item's `edited_fields`.
    ///
    /// # Errors
    /// As [`edit_decision`](Self::edit_decision); `Conflict` for an item that is no longer a
    /// suggestion.
    async fn edit_action_item(
        &self,
        cx: &Ctx,
        key: &str,
        item: ActionItemId,
        patch: PatchActionItem,
        expected: Option<Version>,
    ) -> Result<MeetingDetail, MeetingsError>;

    /// Accepts every untouched suggestion of the meeting through Tasks, as the caller.
    ///
    /// # Errors
    /// As [`update_meeting`](Self::update_meeting).
    async fn accept_all(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<AcceptAllResult, MeetingsError>;

    /// "Don't import" or an objection: before the import any internal participant, after it the
    /// meeting owner. After the import the content is purged (plan D12).
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `VersionConflict`, `Disabled`, `Unavailable`.
    async fn skip(
        &self,
        cx: &Ctx,
        key: &str,
        request: SkipRequest,
        expected: Option<Version>,
    ) -> Result<MeetingDetail, MeetingsError>;

    /// Deletes a meeting (CC3 D10): the meeting owner or an admin. The content, the recordings,
    /// the participants and the links go; the row stays as a tombstone with its key, title and
    /// date. `LegalHold` while the meeting or one of its companies is held.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `VersionConflict`, `LegalHold`, `Disabled`, `Unavailable`.
    async fn delete(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<(), MeetingsError>;

    /// Takes a skip back: the person who skipped, or the meeting owner.
    ///
    /// # Errors
    /// As [`skip`](Self::skip); `Conflict` when the meeting is not skipped.
    async fn unskip(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<MeetingDetail, MeetingsError>;

    /// Starts the next processing generation (the meeting owner, or an admin who can see it).
    /// A request key makes the call replayable.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Conflict`, `Disabled`, `Unavailable`.
    async fn regenerate(
        &self,
        cx: &Ctx,
        key: &str,
        request_key: Option<String>,
    ) -> Result<RunStarted, MeetingsError>;

    /// Shares the meeting with another project (ADR-0112, PJ4S): its members read it, the meeting
    /// stays owned by its home project. Repeating a share changes nothing.
    ///
    /// # Errors
    /// `NotFound` (also for a target project the caller is not in), `Forbidden`,
    /// `ShareModuleOff`, `ShareRestricted`, `ShareHome`, `ProjectArchived`, `Disabled`,
    /// `Unavailable`.
    async fn share(
        &self,
        cx: &Ctx,
        key: &str,
        project: &str,
    ) -> Result<MeetingShares, MeetingsError>;

    /// Takes the meeting's share from a project: by someone who may edit the meeting, or by an
    /// admin of that project. Repeating it changes nothing.
    ///
    /// # Errors
    /// As [`share`](Self::share), without the module and restricted conflicts.
    async fn unshare(
        &self,
        cx: &Ctx,
        key: &str,
        project: &str,
    ) -> Result<MeetingShares, MeetingsError>;

    /// Restarts processing from a stage.
    ///
    /// # Errors
    /// As [`regenerate`](Self::regenerate); `Invalid` for an unknown stage.
    async fn retry(&self, cx: &Ctx, key: &str, stage: &str) -> Result<RunStarted, MeetingsError>;

    /// "Add to CRM" (MTG-FR-64): creates the company for a suggested domain through the CRM as
    /// the caller, then matches the meeting again. Only the meeting owner (the CRM's Inbox
    /// recipient) or an admin may decide.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden` (the CRM refused the caller), `Conflict` (no open suggestion for
    /// the domain, or the domain belongs to another company), `Invalid`, `Disabled`,
    /// `Unavailable` (also while the CRM is off).
    async fn add_to_crm(
        &self,
        cx: &Ctx,
        key: &str,
        request: AddToCrm,
    ) -> Result<MeetingDetail, MeetingsError>;

    /// Ignores a suggested domain for good and matches the meeting again.
    ///
    /// # Errors
    /// As [`add_to_crm`](Self::add_to_crm).
    async fn dismiss_crm_suggestion(
        &self,
        cx: &Ctx,
        key: &str,
        request: DismissCrmSuggestion,
    ) -> Result<MeetingDetail, MeetingsError>;

    /// The series that have at least one occurrence the caller can see (CC3 D12).
    ///
    /// # Errors
    /// `Disabled`, `Invalid` for a bad cursor or limit, `Unavailable`.
    async fn list_series(
        &self,
        cx: &Ctx,
        query: ListSeries,
    ) -> Result<Page<SeriesSummary>, MeetingsError>;

    /// One series with the occurrences the caller can see.
    ///
    /// # Errors
    /// `Disabled`, `NotFound` for a missing series or one without a visible occurrence,
    /// `Unavailable`.
    async fn get_series(&self, cx: &Ctx, id: Uuid) -> Result<SeriesDetail, MeetingsError>;

    /// Changes a series' settings (CC3 D8). The organiser or an admin may change anything; an
    /// internal attendee may only make `import_mode` stricter. `auto_create_tasks` is the
    /// organiser's, for a series whose occurrences are internal.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `VersionConflict`, `Invalid` (auto-create for a series with an
    /// external occurrence, an empty patch), `Disabled`, `Unavailable`.
    async fn update_series(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: PatchSeries,
        expected: Option<Version>,
    ) -> Result<SeriesDetail, MeetingsError>;
}
