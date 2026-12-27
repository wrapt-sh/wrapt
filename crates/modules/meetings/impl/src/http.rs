//! The Meetings REST routes (ADR-0004, plan D17): thin handlers over [`MeetingsService`]. Reads
//! carry the meeting's version as an `ETag`; writes take it as `If-Match` (agents must send it and
//! get no writes in M0). Authorization and every rule live in the service.

use axum::body::Bytes;
use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use std::sync::Arc;
use utoipa::IntoParams;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::page::{Cursor, Page};
use wrapt_core::{Date, ErrorCode, Problem};
use wrapt_http::{
    ApiError, ApiRouter, Ctx, IdempotencyKey, IfMatch, IfNoneMatch, Json, Versioned, precondition,
};
use wrapt_meetings_api::dto::{
    AcceptAllResult, ActionItemRow, ActionItemsQuery, AddToCrm, DismissCrmSuggestion,
    DismissDecision, ListMeetings, ListSeries, MediaManifest, MediaTimeline, MeetingDetail,
    MeetingShares, MeetingSummary, PatchActionItem, PatchDecision, PatchMeeting, PatchSeries,
    PatchSpeaker, PatchSummary, RecorderStatus, RegenerateRequest, RetryRequest, RunStarted,
    SeriesDetail, SeriesSummary, ShareRequest, SkipRequest, TranscriptQuery, TranscriptView,
};
use wrapt_meetings_api::{
    ActionItemId, ActionItemState, CaptureId, DecisionId, MeetingCategory, MeetingKind,
    MeetingPlatform, MeetingsError, MeetingsService, WhenFilter,
};

type Svc = Arc<dyn MeetingsService>;

/// A request body the platform's `Json` extractor accepts: the DTO itself validates by shape,
/// so there is nothing for `garde` to add.
#[derive(Debug, Deserialize, garde::Validate)]
#[serde(transparent)]
struct Body<T>(#[garde(skip)] T);

/// Maps a service error to its problem response.
fn problem(e: MeetingsError) -> ApiError {
    match e {
        MeetingsError::Invalid(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        ),
        MeetingsError::Disabled => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The meetings module is turned off."),
        MeetingsError::VersionConflict { current } => {
            ApiError::from_code(ErrorCode::VersionConflict)
                .with_detail("The meeting changed since you read it.")
                .with_extension("current_version", current.get())
        }
        MeetingsError::LegalHold => ApiError::from_code(ErrorCode::Conflict)
            .with_detail("A legal hold keeps this meeting. An admin must release the hold first.")
            .with_extension("reason", "legal_hold"),
        MeetingsError::Forbidden => ApiError::from_code(ErrorCode::Forbidden)
            .with_detail("This is not allowed. Agents read meetings; people change them."),
        other => ApiError::from(other),
    }
}

/// Query parameters, with a bad one answered as `invalid_query`.
struct Params<T>(T);

impl<S: Send + Sync, T: serde::de::DeserializeOwned> FromRequestParts<S> for Params<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        Query::<T>::from_request_parts(parts, state)
            .await
            .map(|Query(value)| Self(value))
            .map_err(|_| {
                ApiError::from_code(ErrorCode::InvalidQuery)
                    .with_detail("A query parameter is unknown or has an invalid value.")
            })
    }
}

fn versioned(detail: MeetingDetail) -> Versioned<MeetingDetail> {
    let id = detail.row.id;
    Versioned::new(detail.row.version, detail)
        .resource(id)
        .varies_with_access()
}

fn written(detail: MeetingDetail) -> Response {
    versioned(detail).respond(&IfNoneMatch::default())
}

/// The version a write expects: `If-Match`, required of agents.
fn expected(if_match: &IfMatch, cx: &Ctx) -> Result<Option<wrapt_core::Version>, ApiError> {
    let pre = precondition(if_match, None)?;
    pre.require_for(cx)?;
    Ok(pre.expected())
}

// ---- reads -----------------------------------------------------------------------------------

/// The calls list's filters.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(default, deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListParams {
    /// The project, a slug or id, or `all` (ADR-0112). Required unless the caller has exactly one
    /// project; ignored while project isolation is off.
    project: Option<String>,
    /// Internal or external.
    kind: Option<MeetingKind>,
    /// Categories, comma separated: `customer,prospect`.
    category: Option<String>,
    /// The video platform.
    platform: Option<MeetingPlatform>,
    /// `past` (default) or `upcoming`.
    #[param(inline)]
    when: Option<WhenFilter>,
    /// `me`, a user id or an address.
    participant: Option<String>,
    /// A CRM company key, such as `C-12`.
    company: Option<String>,
    /// A free topic slug.
    topic: Option<String>,
    /// A theme slug.
    theme: Option<String>,
    /// A series id.
    series: Option<Uuid>,
    /// Meetings on or after this day (UTC, `YYYY-MM-DD`).
    from: Option<Date>,
    /// Meetings on or before this day (UTC, `YYYY-MM-DD`).
    to: Option<Date>,
    /// The language of the meeting, such as `en`.
    language: Option<String>,
    /// `true`: with an open action item; `false`: without one.
    has_open_action_items: Option<bool>,
    /// The cursor of the previous page.
    cursor: Option<String>,
    /// The page size, 1 to 200 (default 50).
    limit: Option<u16>,
}

/// The categories of a comma list (`customer,prospect`); an unknown name is a field error.
fn categories(text: Option<&str>) -> Result<Vec<MeetingCategory>, MeetingsError> {
    let mut out = Vec::new();
    for part in text.unwrap_or_default().split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let category = MeetingCategory::parse(part).ok_or_else(|| {
            MeetingsError::Invalid(vec![wrapt_core::FieldError::new(
                "/category",
                "invalid_value",
                "Use a comma list of known categories.",
            )])
        })?;
        if !out.contains(&category) {
            out.push(category);
        }
    }
    Ok(out)
}

/// Lists the meetings the caller can see, newest first.
#[utoipa::path(get, path = "/meetings", operation_id = "meetings_list", tag = "meetings",
    params(ListParams),
    responses((status = 200, description = "A page of meetings", body = Page<MeetingSummary>)))]
async fn list(
    State(svc): State<Svc>,
    cx: Ctx,
    Params(p): Params<ListParams>,
) -> Result<Json<Page<MeetingSummary>>, ApiError> {
    let category = categories(p.category.as_deref()).map_err(problem)?;
    svc.list(
        &cx,
        ListMeetings {
            kind: p.kind,
            category,
            platform: p.platform,
            when: p.when,
            participant: p.participant,
            company: p.company,
            topic: p.topic,
            theme: p.theme,
            series: p.series,
            from: p.from,
            to: p.to,
            language: p.language,
            has_open_action_items: p.has_open_action_items,
            project: p.project,
            cursor: p.cursor.map(Cursor::new),
            limit: p.limit,
        },
    )
    .await
    .map(Json)
    .map_err(problem)
}

/// The filters of the action items across meetings.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(default, deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct ItemParams {
    /// The project, a slug or id, or `all` (ADR-0112). Required unless the caller has exactly one
    /// project; ignored while project isolation is off.
    project: Option<String>,
    /// Only this state.
    state: Option<ActionItemState>,
    /// `me` or a user id.
    owner: Option<String>,
    /// Only items of this meeting (`M-41`).
    meeting: Option<String>,
    /// Meetings from this date.
    from: Option<Date>,
    /// Meetings up to this date.
    to: Option<Date>,
    /// The cursor of the previous page.
    cursor: Option<String>,
    /// The page size, 1 to 200 (default 50).
    limit: Option<u16>,
}

/// Lists action items across meetings, the ones that are not tasks yet first.
#[utoipa::path(get, path = "/meetings/action-items", operation_id = "meetings_action_items",
    tag = "meetings", params(ItemParams),
    responses((status = 200, description = "A page of action items", body = Page<ActionItemRow>)))]
async fn action_items(
    State(svc): State<Svc>,
    cx: Ctx,
    Params(p): Params<ItemParams>,
) -> Result<Json<Page<ActionItemRow>>, ApiError> {
    svc.action_items(
        &cx,
        ActionItemsQuery {
            state: p.state,
            owner: p.owner,
            meeting: p.meeting,
            from: p.from,
            to: p.to,
            project: p.project,
            cursor: p.cursor.map(Cursor::new),
            limit: p.limit,
        },
    )
    .await
    .map(Json)
    .map_err(problem)
}

/// The recorder status' project.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(default, deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct RecorderParams {
    /// The project, a slug or id (ADR-0112). Required unless the caller has exactly one project;
    /// ignored while project isolation is off.
    project: Option<String>,
}

/// The recorder status: connections, import rules and the last 30 days, over one project.
#[utoipa::path(get, path = "/meetings/recorder", operation_id = "meetings_recorder",
    tag = "meetings", params(RecorderParams),
    responses((status = 200, description = "The recorder status", body = RecorderStatus)))]
async fn recorder(
    State(svc): State<Svc>,
    cx: Ctx,
    Params(p): Params<RecorderParams>,
) -> Result<Json<RecorderStatus>, ApiError> {
    svc.recorder(&cx, p.project)
        .await
        .map(Json)
        .map_err(problem)
}

/// The series list's paging.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(default, deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct SeriesParams {
    /// The project, a slug or id, or `all` (ADR-0112). Required unless the caller has exactly one
    /// project; ignored while project isolation is off.
    project: Option<String>,
    /// The cursor of the previous page.
    cursor: Option<String>,
    /// The page size, 1 to 200 (default 50).
    limit: Option<u16>,
}

/// The recurring series with at least one meeting the caller can see, by title.
#[utoipa::path(get, path = "/meetings/series", operation_id = "meetings_series_list",
    tag = "meetings", params(SeriesParams),
    responses((status = 200, description = "A page of series", body = Page<SeriesSummary>)))]
async fn series_list(
    State(svc): State<Svc>,
    cx: Ctx,
    Params(p): Params<SeriesParams>,
) -> Result<Json<Page<SeriesSummary>>, ApiError> {
    svc.list_series(
        &cx,
        ListSeries {
            project: p.project,
            cursor: p.cursor.map(Cursor::new),
            limit: p.limit,
        },
    )
    .await
    .map(Json)
    .map_err(problem)
}

fn series_versioned(detail: SeriesDetail) -> Versioned<SeriesDetail> {
    let id = detail.row.id;
    Versioned::new(detail.row.version, detail)
        .resource(id)
        .varies_with_access()
}

/// One series with the meetings of it the caller can see. Its `ETag` is the version for
/// `If-Match` on `PATCH`.
#[utoipa::path(get, path = "/meetings/series/{id}", operation_id = "meetings_series_get",
    tag = "meetings",
    params(("id" = Uuid, Path, description = "The series id.")),
    responses((status = 200, description = "The series", body = SeriesDetail,
        headers(("ETag" = String)))))]
async fn series_get(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let detail = svc.get_series(&cx, id).await.map_err(problem)?;
    Ok(series_versioned(detail).respond(&if_none))
}

/// Changes a series' settings: the organiser or an admin may change the import mode and the
/// one-to-one exception, an internal attendee may only make the import stricter, and only the
/// organiser may switch on automatic task creation (for a series of internal meetings).
#[utoipa::path(patch, path = "/meetings/series/{id}", operation_id = "meetings_series_update",
    tag = "meetings",
    params(("id" = Uuid, Path), ("If-Match" = Option<String>, Header)),
    request_body = PatchSeries,
    responses((status = 200, description = "The series", body = SeriesDetail,
        headers(("ETag" = String)))))]
async fn series_update(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_match: IfMatch,
    Json(Body(body)): Json<Body<PatchSeries>>,
) -> Result<Response, ApiError> {
    let version = expected(&if_match, &cx)?;
    svc.update_series(&cx, id, body, version)
        .await
        .map(|d| series_versioned(d).respond(&IfNoneMatch::default()))
        .map_err(problem)
}

/// A meeting in full. Its `ETag` is the version for `If-Match` on writes.
#[utoipa::path(get, path = "/meetings/{key}", operation_id = "meetings_get", tag = "meetings",
    params(("key" = String, Path, description = "The meeting key, `M-41`.")),
    responses((status = 200, description = "The meeting", body = MeetingDetail,
        headers(("ETag" = String)))))]
async fn get(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let detail = svc.get(&cx, &key).await.map_err(problem)?;
    Ok(versioned(detail).respond(&if_none))
}

/// Deletes a meeting (the meeting owner or an admin): the content, the recordings, the
/// participants and the links go; the row stays as a tombstone. A legal hold on the meeting or
/// one of its companies answers 409 with `reason: legal_hold`.
#[utoipa::path(delete, path = "/meetings/{key}", operation_id = "meetings_delete",
    tag = "meetings",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    responses((status = 204, description = "The meeting is deleted")))]
async fn delete_meeting(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
) -> Result<StatusCode, ApiError> {
    let version = expected(&if_match, &cx)?;
    svc.delete(&cx, &key, version)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(problem)
}

/// A window of the transcript.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(default, deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct TranscriptParams {
    /// An alternative capture (default: the primary).
    capture: Option<Uuid>,
    /// From this moment, in milliseconds.
    from_ms: Option<i64>,
    /// Up to this moment, in milliseconds.
    to_ms: Option<i64>,
    /// Only this speaker.
    speaker: Option<Uuid>,
    /// The most lines to return (default 500, at most 2000).
    limit: Option<u32>,
}

/// A window of the transcript. Reading a private meeting's transcript is audited.
#[utoipa::path(get, path = "/meetings/{key}/transcript", operation_id = "meetings_transcript",
    tag = "meetings",
    params(("key" = String, Path, description = "The meeting key."), TranscriptParams),
    responses((status = 200, description = "The transcript window", body = TranscriptView)))]
async fn transcript(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
    Params(p): Params<TranscriptParams>,
) -> Result<Json<TranscriptView>, ApiError> {
    svc.transcript(
        &cx,
        &key,
        TranscriptQuery {
            capture: p.capture.map(CaptureId::from_uuid),
            from_ms: p.from_ms,
            to_ms: p.to_ms,
            speaker: p.speaker,
            limit: p.limit,
        },
    )
    .await
    .map(Json)
    .map_err(problem)
}

/// The query of the transcript download.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct DownloadParams {
    /// `txt`, `md` or `vtt`.
    #[param(inline)]
    format: wrapt_meetings_api::TranscriptFormat,
}

/// The transcript as a file, with speaker names and times. Every download is audited; agents
/// are refused.
#[utoipa::path(get, path = "/meetings/{key}/transcript/download",
    operation_id = "meetings_transcript_download", tag = "meetings",
    params(("key" = String, Path, description = "The meeting key."), DownloadParams),
    responses((status = 200, description = "The transcript file", body = String, content_type = "text/plain"),
        (status = 403, description = "Agents get no downloads"),
        (status = 404, description = "No access, or no transcript")))]
async fn transcript_download(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
    Params(p): Params<DownloadParams>,
) -> Result<Response, ApiError> {
    let file = svc
        .transcript_download(&cx, &key, p.format)
        .await
        .map_err(problem)?;
    Ok(no_store(
        (
            [
                (
                    axum::http::header::CONTENT_TYPE,
                    file.content_type.to_owned(),
                ),
                (
                    axum::http::header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{}\"", file.filename),
                ),
            ],
            file.body,
        )
            .into_response(),
    ))
}

/// The playback manifest: parts, pauses, chapters, the clocks and a 4-hour grant per part. Every
/// grant is audited; agents are refused.
#[utoipa::path(get, path = "/meetings/{key}/media", operation_id = "meetings_media",
    tag = "meetings",
    params(("key" = String, Path, description = "The meeting key.")),
    responses((status = 200, description = "The media manifest", body = MediaManifest),
        (status = 403, description = "Agents get no media URLs"),
        (status = 404, description = "No access, or no stored recording")))]
async fn media(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    let manifest = svc.media(&cx, &key).await.map_err(problem)?;
    Ok(no_store(Json(manifest).into_response()))
}

/// The query of the captions track.
#[derive(Debug, Default, Deserialize, IntoParams)]
#[serde(default, deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct CaptionParams {
    /// The recording part (default: the first packaged part).
    part: Option<Uuid>,
}

/// WebVTT captions of one recording part, from the current transcript: cue times are relative
/// to the part, at most two lines of 42 characters and 7 seconds per cue.
#[utoipa::path(get, path = "/meetings/{key}/media/captions.vtt",
    operation_id = "meetings_media_captions", tag = "meetings",
    params(("key" = String, Path), CaptionParams),
    responses((status = 200, description = "WebVTT", body = String, content_type = "text/vtt")))]
async fn media_captions(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
    Params(p): Params<CaptionParams>,
) -> Result<Response, ApiError> {
    let vtt = svc.captions(&cx, &key, p.part).await.map_err(problem)?;
    Ok(no_store(
        (
            [(axum::http::header::CONTENT_TYPE, "text/vtt; charset=utf-8")],
            vtt,
        )
            .into_response(),
    ))
}

/// Who spoke when on the playback clock; `screen` and `presence` are empty in M1.
#[utoipa::path(get, path = "/meetings/{key}/media/timeline.json",
    operation_id = "meetings_media_timeline", tag = "meetings",
    params(("key" = String, Path)),
    responses((status = 200, description = "The speaker timeline", body = MediaTimeline)))]
async fn media_timeline(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    let timeline = svc.media_timeline(&cx, &key).await.map_err(problem)?;
    Ok(no_store(Json(timeline).into_response()))
}

/// Media answers carry grants or transcript text: never cached by a shared cache.
fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store"),
    );
    response
}

// ---- writes ----------------------------------------------------------------------------------

/// Changes the title, the category or the visibility (the meeting owner).
#[utoipa::path(patch, path = "/meetings/{key}", operation_id = "meetings_update", tag = "meetings",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header),
        ("Idempotency-Key" = Option<String>, Header)),
    request_body = PatchMeeting,
    responses((status = 200, description = "The meeting", body = MeetingDetail,
        headers(("ETag" = String)))))]
async fn update(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(Body(body)): Json<Body<PatchMeeting>>,
) -> Result<Response, ApiError> {
    let version = expected(&if_match, &cx)?;
    svc.update_meeting(&cx, &key, body, version)
        .await
        .map(written)
        .map_err(problem)
}

/// Replaces the summary with an edited version.
#[utoipa::path(patch, path = "/meetings/{key}/summary", operation_id = "meetings_edit_summary",
    tag = "meetings",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    request_body = PatchSummary,
    responses((status = 200, description = "The meeting", body = MeetingDetail,
        headers(("ETag" = String)))))]
async fn edit_summary(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(Body(body)): Json<Body<PatchSummary>>,
) -> Result<Response, ApiError> {
    let version = expected(&if_match, &cx)?;
    svc.edit_summary(&cx, &key, body, version)
        .await
        .map(written)
        .map_err(problem)
}

/// Renames an anonymous speaker label (the meeting owner).
#[utoipa::path(patch, path = "/meetings/{key}/speakers/{id}",
    operation_id = "meetings_rename_speaker", tag = "meetings",
    params(("key" = String, Path), ("id" = Uuid, Path), ("If-Match" = Option<String>, Header)),
    request_body = PatchSpeaker,
    responses((status = 200, description = "The meeting", body = MeetingDetail,
        headers(("ETag" = String)))))]
async fn rename_speaker(
    State(svc): State<Svc>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
    if_match: IfMatch,
    Json(Body(body)): Json<Body<PatchSpeaker>>,
) -> Result<Response, ApiError> {
    let version = expected(&if_match, &cx)?;
    svc.rename_speaker(&cx, &key, id, body, version)
        .await
        .map(written)
        .map_err(problem)
}

/// Corrects a decision.
#[utoipa::path(patch, path = "/meetings/{key}/decisions/{id}",
    operation_id = "meetings_edit_decision", tag = "meetings",
    params(("key" = String, Path), ("id" = Uuid, Path), ("If-Match" = Option<String>, Header)),
    request_body = PatchDecision,
    responses((status = 200, description = "The meeting", body = MeetingDetail,
        headers(("ETag" = String)))))]
async fn edit_decision(
    State(svc): State<Svc>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
    if_match: IfMatch,
    Json(Body(body)): Json<Body<PatchDecision>>,
) -> Result<Response, ApiError> {
    let version = expected(&if_match, &cx)?;
    svc.edit_decision(&cx, &key, DecisionId::from_uuid(id), body, version)
        .await
        .map(written)
        .map_err(problem)
}

/// Dismisses a decision, with an optional reason that is kept as feedback.
#[utoipa::path(post, path = "/meetings/{key}/decisions/{id}:dismiss",
    operation_id = "meetings_dismiss_decision", tag = "meetings",
    params(("key" = String, Path), ("id" = Uuid, Path), ("If-Match" = Option<String>, Header)),
    request_body = DismissDecision,
    responses((status = 200, description = "The meeting", body = MeetingDetail,
        headers(("ETag" = String)))))]
async fn dismiss_decision(
    State(svc): State<Svc>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
    if_match: IfMatch,
    Json(Body(body)): Json<Body<DismissDecision>>,
) -> Result<Response, ApiError> {
    let version = expected(&if_match, &cx)?;
    svc.dismiss_decision(&cx, &key, DecisionId::from_uuid(id), body.reason, version)
        .await
        .map(written)
        .map_err(problem)
}

/// Edits an action item before it is accepted: the person's own edit of the suggested task.
#[utoipa::path(patch, path = "/meetings/{key}/action-items/{id}",
    operation_id = "meetings_edit_action_item", tag = "meetings",
    params(("key" = String, Path), ("id" = Uuid, Path), ("If-Match" = Option<String>, Header)),
    request_body = PatchActionItem,
    responses((status = 200, description = "The meeting", body = MeetingDetail,
        headers(("ETag" = String)))))]
async fn edit_action_item(
    State(svc): State<Svc>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
    if_match: IfMatch,
    Json(Body(body)): Json<Body<PatchActionItem>>,
) -> Result<Response, ApiError> {
    let version = expected(&if_match, &cx)?;
    svc.edit_action_item(&cx, &key, ActionItemId::from_uuid(id), body, version)
        .await
        .map(written)
        .map_err(problem)
}

/// Accepts every untouched suggestion of the meeting, as the caller.
#[utoipa::path(post, path = "/meetings/{key}/action-items:acceptAll",
    operation_id = "meetings_accept_all", tag = "meetings",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    responses((status = 200, description = "What was accepted", body = AcceptAllResult)))]
async fn accept_all(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
) -> Result<Json<AcceptAllResult>, ApiError> {
    let version = expected(&if_match, &cx)?;
    svc.accept_all(&cx, &key, version)
        .await
        .map(Json)
        .map_err(problem)
}

/// "Don't import" or an objection: before the import any internal participant, after it the
/// meeting owner. After the import the content is purged.
#[utoipa::path(post, path = "/meetings/{key}:skip", operation_id = "meetings_skip",
    tag = "meetings",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    request_body = SkipRequest,
    responses((status = 200, description = "The meeting", body = MeetingDetail,
        headers(("ETag" = String)))))]
async fn skip(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(Body(body)): Json<Body<SkipRequest>>,
) -> Result<Response, ApiError> {
    let version = expected(&if_match, &cx)?;
    svc.skip(&cx, &key, body, version)
        .await
        .map(written)
        .map_err(problem)
}

/// Takes a skip back: the person who skipped, or the meeting owner.
#[utoipa::path(post, path = "/meetings/{key}:unskip", operation_id = "meetings_unskip",
    tag = "meetings",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    responses((status = 200, description = "The meeting", body = MeetingDetail,
        headers(("ETag" = String)))))]
async fn unskip(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let version = expected(&if_match, &cx)?;
    svc.unskip(&cx, &key, version)
        .await
        .map(written)
        .map_err(problem)
}

fn started(run: RunStarted) -> Response {
    let status = if run.started {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    // The meeting the response is about, so a replay is authorized against it (ADR-0004).
    (
        status,
        axum::Extension(wrapt_http::ResponseResources(vec![run.meeting_id])),
        Json(run),
    )
        .into_response()
}

/// Starts the next processing generation (the meeting owner, or an admin who can see it). The
/// `Idempotency-Key` header, or `idempotency_key` in the body, makes the request replayable.
#[utoipa::path(post, path = "/meetings/{key}:regenerate", operation_id = "meetings_regenerate",
    tag = "meetings",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = RegenerateRequest,
    responses((status = 202, description = "A new generation started", body = RunStarted),
        (status = 200, description = "The request was served before", body = RunStarted)))]
async fn regenerate(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
    header: IdempotencyKey,
    body: Bytes,
) -> Result<Response, ApiError> {
    let from_body = if body.is_empty() {
        RegenerateRequest::default()
    } else {
        serde_json::from_slice::<RegenerateRequest>(&body).map_err(|_| {
            ApiError::from_code(ErrorCode::MalformedRequest)
                .with_detail("The body must be a JSON object, or empty.")
        })?
    };
    let request_key = header.0.or(from_body.idempotency_key);
    svc.regenerate(&cx, &key, request_key)
        .await
        .map(started)
        .map_err(problem)
}

fn shares(done: wrapt_meetings_api::dto::MeetingShares) -> Response {
    // The meeting the response is about, so a replay is authorized against it (ADR-0004).
    (
        StatusCode::OK,
        axum::Extension(wrapt_http::ResponseResources(vec![done.id])),
        Json(done),
    )
        .into_response()
}

/// Shares the meeting with another project (PJ4S): the members of that project read it, it stays
/// owned by its home project. Needs write on the meeting and membership of the target. Repeating
/// the request changes nothing; the `Idempotency-Key` header replays the first answer.
#[utoipa::path(post, path = "/meetings/{key}:share", operation_id = "meetings_share",
    tag = "meetings",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = ShareRequest,
    responses((status = 200, description = "The projects the meeting is shared with",
        body = MeetingShares)))]
async fn share(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(Body(body)): Json<Body<ShareRequest>>,
) -> Result<Response, ApiError> {
    svc.share(&cx, &key, &body.project)
        .await
        .map(shares)
        .map_err(problem)
}

/// Takes the meeting's share from a project: by someone who may edit the meeting, or by an admin
/// of that project. Repeating the request changes nothing.
#[utoipa::path(post, path = "/meetings/{key}:unshare", operation_id = "meetings_unshare",
    tag = "meetings",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = ShareRequest,
    responses((status = 200, description = "The projects the meeting is still shared with",
        body = MeetingShares)))]
async fn unshare(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(Body(body)): Json<Body<ShareRequest>>,
) -> Result<Response, ApiError> {
    svc.unshare(&cx, &key, &body.project)
        .await
        .map(shares)
        .map_err(problem)
}

/// Restarts processing from a stage (`insights`, `topics`, `links`, `tasks` or `publish`).
#[utoipa::path(post, path = "/meetings/{key}:retry", operation_id = "meetings_retry",
    tag = "meetings", params(("key" = String, Path)),
    request_body = RetryRequest,
    responses((status = 202, description = "A new generation started", body = RunStarted)))]
async fn retry(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(Body(body)): Json<Body<RetryRequest>>,
) -> Result<Response, ApiError> {
    svc.retry(&cx, &key, &body.stage)
        .await
        .map(started)
        .map_err(problem)
}

/// "Add to CRM" (MTG-FR-64): creates the company for a suggested domain through the CRM as the
/// caller, then matches the meeting again.
#[utoipa::path(post, path = "/meetings/{key}:addToCrm", operation_id = "meetings_add_to_crm",
    tag = "meetings", params(("key" = String, Path)),
    request_body = AddToCrm,
    responses((status = 200, description = "The meeting", body = MeetingDetail,
        headers(("ETag" = String)))))]
async fn add_to_crm(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(Body(body)): Json<Body<AddToCrm>>,
) -> Result<Response, ApiError> {
    svc.add_to_crm(&cx, &key, body)
        .await
        .map(written)
        .map_err(problem)
}

/// Ignores a suggested domain for good, then matches the meeting again.
#[utoipa::path(post, path = "/meetings/{key}:dismissCrmSuggestion",
    operation_id = "meetings_dismiss_crm_suggestion", tag = "meetings",
    params(("key" = String, Path)), request_body = DismissCrmSuggestion,
    responses((status = 200, description = "The meeting", body = MeetingDetail,
        headers(("ETag" = String)))))]
async fn dismiss_crm_suggestion(
    State(svc): State<Svc>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(Body(body)): Json<Body<DismissCrmSuggestion>>,
) -> Result<Response, ApiError> {
    svc.dismiss_crm_suggestion(&cx, &key, body)
        .await
        .map(written)
        .map_err(problem)
}

/// The module's routes, mounted once under the standard API prefix.
pub(crate) fn routes(service: Svc) -> ApiRouter {
    let api = ApiRouter::<Svc>::new()
        .routes(routes!(list))
        .routes(routes!(action_items))
        .routes(routes!(recorder))
        .routes(routes!(series_list))
        .routes(routes!(series_get, series_update))
        .routes(routes!(get, update, delete_meeting))
        .routes(routes!(transcript))
        .routes(routes!(transcript_download))
        .routes(routes!(media))
        .routes(routes!(media_captions))
        .routes(routes!(media_timeline))
        .routes(routes!(edit_summary))
        .routes(routes!(rename_speaker))
        .routes(routes!(edit_decision))
        .routes(routes!(dismiss_decision))
        .routes(routes!(edit_action_item))
        .routes(routes!(accept_all))
        .routes(routes!(skip))
        .routes(routes!(unskip))
        .routes(routes!(regenerate))
        .routes(routes!(share))
        .routes(routes!(unshare))
        .routes(routes!(retry))
        .routes(routes!(add_to_crm))
        .routes(routes!(dismiss_crm_suggestion));
    ApiRouter::<Svc>::new()
        .nest("/api/v1", api)
        .with_state(service)
}
