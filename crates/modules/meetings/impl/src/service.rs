//! The `MeetingsService` implementation: thin delegation to the read, write, skip and control
//! modules (ADR-0002: the contract is the `-api` crate's trait).

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::page::Page;
use wrapt_core::{Ctx, Version};
use wrapt_meetings_api::dto::{
    AcceptAllResult, ActionItemRow, ActionItemsQuery, AddToCrm, DismissCrmSuggestion, ListMeetings,
    ListSeries, MediaManifest, MediaTimeline, MeetingDetail, MeetingShares, MeetingSummary,
    PatchActionItem, PatchDecision, PatchMeeting, PatchSeries, PatchSpeaker, PatchSummary,
    RecorderStatus, RunStarted, SeriesDetail, SeriesSummary, SkipRequest, TranscriptQuery,
    TranscriptView,
};
use wrapt_meetings_api::{ActionItemId, DecisionId, MeetingsError, MeetingsService};

use crate::control::{self, RunStart};
use crate::deps::MeetingsDeps;
use crate::settings::ensure_enabled;
use crate::{purge, read, recorder, series, share, write};

/// The Meetings service over the module's tables.
#[derive(Clone)]
pub struct Service {
    deps: MeetingsDeps,
}

impl Service {
    pub(crate) fn new(deps: MeetingsDeps) -> Self {
        Self { deps }
    }
}

/// The service behind `Arc<dyn MeetingsService>`, for the composition root and other modules.
#[must_use]
pub fn service(deps: MeetingsDeps) -> Arc<dyn MeetingsService> {
    Arc::new(Service::new(deps))
}

fn started(start: RunStart) -> RunStarted {
    RunStarted {
        meeting_id: start.meeting_id,
        generation: start.generation,
        started: start.started,
    }
}

#[async_trait]
impl MeetingsService for Service {
    async fn ensure_enabled(&self, cx: &Ctx) -> Result<(), MeetingsError> {
        ensure_enabled(&self.deps.settings, cx.principal())
    }

    async fn list(
        &self,
        cx: &Ctx,
        query: ListMeetings,
    ) -> Result<Page<MeetingSummary>, MeetingsError> {
        read::list(&self.deps, cx, query).await
    }

    async fn get(&self, cx: &Ctx, key: &str) -> Result<MeetingDetail, MeetingsError> {
        read::get(&self.deps, cx, key).await
    }

    async fn transcript(
        &self,
        cx: &Ctx,
        key: &str,
        query: TranscriptQuery,
    ) -> Result<TranscriptView, MeetingsError> {
        read::transcript(&self.deps, cx, key, query).await
    }

    async fn transcript_download(
        &self,
        cx: &Ctx,
        key: &str,
        format: wrapt_meetings_api::TranscriptFormat,
    ) -> Result<wrapt_meetings_api::dto::TranscriptFile, MeetingsError> {
        crate::download::transcript_download(&self.deps, cx, key, format).await
    }

    async fn media(&self, cx: &Ctx, key: &str) -> Result<MediaManifest, MeetingsError> {
        crate::media::manifest(&self.deps, cx, key).await
    }

    async fn captions(
        &self,
        cx: &Ctx,
        key: &str,
        part: Option<Uuid>,
    ) -> Result<String, MeetingsError> {
        crate::media::captions(&self.deps, cx, key, part).await
    }

    async fn media_timeline(&self, cx: &Ctx, key: &str) -> Result<MediaTimeline, MeetingsError> {
        crate::media::timeline(&self.deps, cx, key).await
    }

    async fn action_items(
        &self,
        cx: &Ctx,
        query: ActionItemsQuery,
    ) -> Result<Page<ActionItemRow>, MeetingsError> {
        read::action_items(&self.deps, cx, query).await
    }

    async fn recorder(
        &self,
        cx: &Ctx,
        project: Option<String>,
    ) -> Result<RecorderStatus, MeetingsError> {
        recorder::recorder(&self.deps, cx, project.as_deref()).await
    }

    async fn update_meeting(
        &self,
        cx: &Ctx,
        key: &str,
        patch: PatchMeeting,
        expected: Option<Version>,
    ) -> Result<MeetingDetail, MeetingsError> {
        write::update_meeting(&self.deps, cx, key, patch, expected).await
    }

    async fn edit_summary(
        &self,
        cx: &Ctx,
        key: &str,
        patch: PatchSummary,
        expected: Option<Version>,
    ) -> Result<MeetingDetail, MeetingsError> {
        write::edit_summary(&self.deps, cx, key, patch, expected).await
    }

    async fn rename_speaker(
        &self,
        cx: &Ctx,
        key: &str,
        speaker: Uuid,
        patch: PatchSpeaker,
        expected: Option<Version>,
    ) -> Result<MeetingDetail, MeetingsError> {
        write::rename_speaker(&self.deps, cx, key, speaker, patch, expected).await
    }

    async fn edit_decision(
        &self,
        cx: &Ctx,
        key: &str,
        decision: DecisionId,
        patch: PatchDecision,
        expected: Option<Version>,
    ) -> Result<MeetingDetail, MeetingsError> {
        write::edit_decision(&self.deps, cx, key, decision, patch, expected).await
    }

    async fn dismiss_decision(
        &self,
        cx: &Ctx,
        key: &str,
        decision: DecisionId,
        reason: Option<String>,
        expected: Option<Version>,
    ) -> Result<MeetingDetail, MeetingsError> {
        write::dismiss_decision(&self.deps, cx, key, decision, reason, expected).await
    }

    async fn edit_action_item(
        &self,
        cx: &Ctx,
        key: &str,
        item: ActionItemId,
        patch: PatchActionItem,
        expected: Option<Version>,
    ) -> Result<MeetingDetail, MeetingsError> {
        write::edit_action_item(&self.deps, cx, key, item, patch, expected).await
    }

    async fn accept_all(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<AcceptAllResult, MeetingsError> {
        write::accept_all(&self.deps, cx, key, expected).await
    }

    async fn skip(
        &self,
        cx: &Ctx,
        key: &str,
        request: SkipRequest,
        expected: Option<Version>,
    ) -> Result<MeetingDetail, MeetingsError> {
        purge::skip(&self.deps, cx, key, request, expected).await
    }

    async fn delete(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<(), MeetingsError> {
        crate::delete::delete(&self.deps, cx, key, expected).await
    }

    async fn unskip(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<MeetingDetail, MeetingsError> {
        purge::unskip(&self.deps, cx, key, expected).await
    }

    async fn regenerate(
        &self,
        cx: &Ctx,
        key: &str,
        request_key: Option<String>,
    ) -> Result<RunStarted, MeetingsError> {
        // A request without a key is a new request every time.
        let request_key = request_key.unwrap_or_else(|| Uuid::now_v7().to_string());
        control::regenerate(&self.deps, cx, key, &request_key)
            .await
            .map(started)
    }

    async fn share(
        &self,
        cx: &Ctx,
        key: &str,
        project: &str,
    ) -> Result<MeetingShares, MeetingsError> {
        share::share(&self.deps, cx, key, project).await
    }

    async fn unshare(
        &self,
        cx: &Ctx,
        key: &str,
        project: &str,
    ) -> Result<MeetingShares, MeetingsError> {
        share::unshare(&self.deps, cx, key, project).await
    }

    async fn retry(&self, cx: &Ctx, key: &str, stage: &str) -> Result<RunStarted, MeetingsError> {
        control::retry(&self.deps, cx, key, stage)
            .await
            .map(started)
    }

    async fn add_to_crm(
        &self,
        cx: &Ctx,
        key: &str,
        request: AddToCrm,
    ) -> Result<MeetingDetail, MeetingsError> {
        crate::crm::decide::add_to_crm(&self.deps, cx, key, request).await
    }

    async fn dismiss_crm_suggestion(
        &self,
        cx: &Ctx,
        key: &str,
        request: DismissCrmSuggestion,
    ) -> Result<MeetingDetail, MeetingsError> {
        crate::crm::decide::dismiss(&self.deps, cx, key, request).await
    }

    async fn list_series(
        &self,
        cx: &Ctx,
        query: ListSeries,
    ) -> Result<Page<SeriesSummary>, MeetingsError> {
        series::settings::list(&self.deps, cx, query).await
    }

    async fn get_series(&self, cx: &Ctx, id: Uuid) -> Result<SeriesDetail, MeetingsError> {
        series::settings::get(&self.deps, cx, id).await
    }

    async fn update_series(
        &self,
        cx: &Ctx,
        id: Uuid,
        patch: PatchSeries,
        expected: Option<Version>,
    ) -> Result<SeriesDetail, MeetingsError> {
        series::settings::update(&self.deps, cx, id, patch, expected).await
    }
}
