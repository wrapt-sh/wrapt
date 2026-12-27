//! Thin Loops REST handlers and validated request bodies (ADR-0004, AG7 plan D14 to D16). The
//! service authorizes and mutates; these handlers extract, call it and shape the response.
mod list;
mod runs;

use crate::service::Service;
use axum::{
    extract::{FromRequestParts, Path, Query, State},
    http::request::Parts,
    response::Response,
};
use garde::Validate;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use utoipa::ToSchema;
use utoipa_axum::routes;
use wrapt_core::{ErrorCode, HasErrorCode, Problem, Timestamp, Version, VersionConflict};
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, IfNoneMatch, Json, Versioned, precondition};
use wrapt_loops_api::{
    CreateLoop, EffectiveAccess, FreezeLoops, FreezeResult, Loop, LoopDetail, LoopVersion,
    LoopsError, LoopsService, PauseLoop, PreviewSchedule, PublishLoop, SaveDraft, TemplateInfo,
    UpdateLoop, VersionSummary,
};

/// Wraps a contract DTO as a validated request body. The DTO refuses unknown members itself.
macro_rules! body {
    ($(#[$meta:meta])* $name:ident, $command:ty) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
        #[serde(transparent)]
        pub(crate) struct $name(#[garde(skip)] pub(crate) $command);
    };
}

body!(
    /// Creates a draft loop, from a template or custom.
    CreateLoopBody, CreateLoop
);
body!(
    /// A merge patch of the loop's name, linked task and (admin) owner.
    UpdateLoopBody, UpdateLoop
);
body!(
    /// The complete new draft definition.
    SaveLoopDraftBody, SaveDraft
);
body!(
    /// The digest of the access the person confirmed.
    PublishLoopBody, PublishLoop
);
body!(
    /// Why a loop is paused.
    PauseLoopBody, PauseLoop
);
body!(
    /// An optional freeze note.
    FreezeLoopsBody, FreezeLoops
);
body!(
    /// A cron pattern and zone.
    PreviewLoopScheduleBody, PreviewSchedule
);

/// The versions of a loop, newest first.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct LoopVersionList {
    /// The versions.
    pub(crate) items: Vec<VersionSummary>,
}

/// The templates with their availability.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct LoopTemplateList {
    /// The templates.
    pub(crate) items: Vec<TemplateInfo>,
}

/// The next fire instants of a cron pattern.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct LoopSchedulePreview {
    /// The next five fire instants (UTC), strictly after now.
    pub(crate) fires: Vec<Timestamp>,
}

/// Query parameters that fail as `invalid_query` instead of axum's plain-text rejection.
pub(crate) struct Params<T>(pub(crate) T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for Params<T> {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        Query::<T>::from_request_parts(parts, state)
            .await
            .map(|Query(value)| Self(value))
            .map_err(|_| {
                ApiError::from_code(ErrorCode::InvalidQuery)
                    .with_detail("The query string contains unknown members or invalid values.")
            })
    }
}

/// The module reason that clients match on, beside the platform `code`, for the failures the
/// closed catalog cannot name (`invalid_definition`, `class_unavailable`, ...).
pub(crate) const REASON: &str = "reason";

/// A service error as a problem. The platform `code` is the catalog's; `reason` carries the
/// module's stable string for the failures that are specific to loops. Details name keys and
/// rules, never content.
pub(crate) fn problem(error: LoopsError) -> ApiError {
    let reason = error.code();
    match error {
        LoopsError::Invalid(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        ),
        LoopsError::InvalidDefinition(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!(
                    "The loop definition has {} problem(s).",
                    errors.len()
                ))
                .errors(errors),
        )
        .with_extension(REASON, reason),
        LoopsError::Disabled => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The loops module is turned off."),
        LoopsError::NotImplemented => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("This operation is not available yet.")
            .with_extension(REASON, reason),
        LoopsError::NotOwner
        | LoopsError::ClassUnavailable(_)
        | LoopsError::AccessChanged
        | LoopsError::LoopNotActive(_)
        | LoopsError::LimitExceeded(_) => {
            let code = error.error_code();
            let detail = error.to_string();
            ApiError::from_code(code)
                .with_detail(detail)
                .with_extension(REASON, reason)
        }
        other => ApiError::from(other),
    }
}

/// A failed write as a problem. A stale version is `412` with the loop as it is now, read again
/// under the caller's own visibility (a loop that became unreadable is `404`).
async fn failure(
    s: &Service,
    cx: &Ctx,
    key: &str,
    expected: Option<Version>,
    error: LoopsError,
) -> ApiError {
    let LoopsError::VersionConflict { current } = error else {
        return problem(error);
    };
    let conflict = ApiError::from(VersionConflict {
        expected: expected.unwrap_or(current),
        actual: current,
    });
    match s.get(cx, key).await {
        Ok(detail) => match serde_json::to_value(&detail.loop_) {
            Ok(json) => conflict.with_current(detail.loop_.id.as_uuid(), json),
            Err(_) => conflict,
        },
        Err(LoopsError::NotFound) => problem(LoopsError::NotFound),
        Err(_) => conflict,
    }
}

/// A loop number or version number in a path; anything else is the same `404`.
pub(crate) fn number<T: std::str::FromStr>(raw: &str) -> Result<T, ApiError> {
    raw.parse::<T>().map_err(|_| problem(LoopsError::NotFound))
}

fn loop_response(loop_: Loop) -> Versioned<Loop> {
    let (version, id) = (loop_.version, loop_.id.as_uuid());
    Versioned::new(version, loop_).resource(id)
}

fn detail_response(detail: LoopDetail) -> Versioned<LoopDetail> {
    let (version, id) = (detail.loop_.version, detail.loop_.id.as_uuid());
    Versioned::new(version, detail).resource(id)
}

/// Creates a draft loop (version 1), allocating its `L` key in the writing transaction.
#[utoipa::path(post,path="/loops",operation_id="loops_create",tag="loops",
    params(("Idempotency-Key"=Option<String>,Header,description="Client-chosen retry key; required for agents."),
        ("project"=Option<String>,Query,description="The platform project to create the loop in, by slug or id; the body's `project` is the same. Absent: your only project (the first project while project isolation is off).")),
    request_body=CreateLoopBody,
    responses((status=201,description="The new loop with its draft",body=LoopDetail,
        headers(("Location"=String),("ETag"=String)))))]
pub(crate) async fn create(
    State(s): State<Service>,
    cx: Ctx,
    project: wrapt_http::ProjectParam,
    Json(body): Json<CreateLoopBody>,
) -> Result<Response, ApiError> {
    let mut input = body.0;
    // The query parameter wins over the body's field, as everywhere else (ADR-0004 amendment).
    if let Some(p) = project.as_deref() {
        input.project = Some(p.to_owned());
    }
    let detail = s.create(&cx, input).await.map_err(problem)?;
    let location = format!("/api/v1/loops/{}", detail.loop_.key);
    Ok(detail_response(detail).created(location))
}

/// Reads a loop with its current and draft versions and the next fires. The `ETag` is the
/// loop's version.
#[utoipa::path(get,path="/loops/{key}",operation_id="loops_get",tag="loops",
    params(("key"=String,Path,description="A loop key such as `L-12`, or its id."),("If-None-Match"=Option<String>,Header,description="A version tag; the answer is 304 when it is current.")),
    responses((status=200,description="The loop",body=LoopDetail,headers(("ETag"=String))),
        (status=304,description="Not modified",headers(("ETag"=String)))))]
pub(crate) async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let detail = s.get(&cx, &key).await.map_err(problem)?;
    Ok(detail_response(detail).respond(&if_none))
}

/// Changes the name, the linked task or (administrators) the owner, as a JSON merge patch.
#[utoipa::path(patch,path="/loops/{key}",operation_id="loops_update",tag="loops",
    params(("key"=String,Path,description="A loop key such as `L-12`, or its id."),("If-Match"=Option<String>,Header,description="The version read, such as `\"3\"`. Required for agents."),("Idempotency-Key"=Option<String>,Header)),
    request_body(content((UpdateLoopBody="application/merge-patch+json"),(UpdateLoopBody="application/json"))),
    responses((status=200,description="The updated loop",body=Loop,headers(("ETag"=String)))))]
pub(crate) async fn update(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<UpdateLoopBody>,
) -> Result<Response, ApiError> {
    let pre = precondition(&if_match, None)?;
    pre.require_for(&cx)?;
    let expected = pre.expected();
    match s.update(&cx, &key, body.0, expected).await {
        Ok(loop_) => Ok(loop_response(loop_).respond(&IfNoneMatch::default())),
        Err(e) => Err(failure(&s, &cx, &key, expected, e).await),
    }
}

/// Creates or replaces the draft version; published versions never change.
#[utoipa::path(post,path="/loops/{key}:saveDraft",operation_id="loops_save_draft",tag="loops",
    params(("key"=String,Path,description="A loop key such as `L-12`, or its id."),("If-Match"=Option<String>,Header,description="The loop's version read. Required for agents."),("Idempotency-Key"=Option<String>,Header)),
    request_body=SaveLoopDraftBody,
    responses((status=200,description="The draft version; the ETag is the loop's new version",body=LoopVersion,headers(("ETag"=String)))))]
pub(crate) async fn save_draft(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<SaveLoopDraftBody>,
) -> Result<Response, ApiError> {
    let pre = precondition(&if_match, None)?;
    pre.require_for(&cx)?;
    let expected = pre.expected();
    match s.save_draft_version(&cx, &key, body.0, expected).await {
        Ok((version, loop_version)) => {
            // The loop's id is the entity this response is about.
            let id = s.get(&cx, &key).await.map_err(problem)?.loop_.id.as_uuid();
            Ok(Versioned::new(loop_version, version)
                .resource(id)
                .respond(&IfNoneMatch::default()))
        }
        Err(e) => Err(failure(&s, &cx, &key, expected, e).await),
    }
}

/// Lists the versions of a loop, newest first.
#[utoipa::path(get,path="/loops/{key}/versions",operation_id="loops_versions_list",tag="loops",
    params(("key"=String,Path,description="A loop key such as `L-12`, or its id.")),
    responses((status=200,description="The versions",body=LoopVersionList)))]
pub(crate) async fn versions_list(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<LoopVersionList>, ApiError> {
    s.list_versions(&cx, &key)
        .await
        .map(|items| Json(LoopVersionList { items }))
        .map_err(problem)
}

/// Reads one version by number.
#[utoipa::path(get,path="/loops/{key}/versions/{n}",operation_id="loops_versions_get",tag="loops",
    params(("key"=String,Path,description="A loop key such as `L-12`, or its id."),("n"=u32,Path,description="The version number.")),
    responses((status=200,description="The version",body=LoopVersion)))]
pub(crate) async fn versions_get(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, n)): Path<(String, String)>,
) -> Result<Json<LoopVersion>, ApiError> {
    s.get_version(&cx, &key, number(&n)?)
        .await
        .map(Json)
        .map_err(problem)
}

/// The effective access of the draft (else the current version): the publish confirmation.
#[utoipa::path(get,path="/loops/{key}/access",operation_id="loops_access",tag="loops",
    params(("key"=String,Path,description="A loop key such as `L-12`, or its id.")),
    responses((status=200,description="The effective access with its digest",body=EffectiveAccess)))]
pub(crate) async fn access(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<EffectiveAccess>, ApiError> {
    s.effective_access(&cx, &key)
        .await
        .map(Json)
        .map_err(problem)
}

/// Publishes the draft with the access digest the person confirmed; the first publish activates.
#[utoipa::path(post,path="/loops/{key}:publish",operation_id="loops_publish",tag="loops",
    params(("key"=String,Path,description="A loop key such as `L-12`, or its id."),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),
    request_body=PublishLoopBody,
    responses((status=200,description="The published loop",body=Loop,headers(("ETag"=String)))))]
pub(crate) async fn publish(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<PublishLoopBody>,
) -> Result<Response, ApiError> {
    let pre = precondition(&if_match, None)?;
    pre.require_for(&cx)?;
    let expected = pre.expected();
    match s.publish(&cx, &key, body.0, expected).await {
        Ok(loop_) => Ok(loop_response(loop_).respond(&IfNoneMatch::default())),
        Err(e) => Err(failure(&s, &cx, &key, expected, e).await),
    }
}

/// Pauses an active loop with a reason.
#[utoipa::path(post,path="/loops/{key}:pause",operation_id="loops_pause",tag="loops",
    params(("key"=String,Path,description="A loop key such as `L-12`, or its id."),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),
    request_body=PauseLoopBody,
    responses((status=200,description="The paused loop",body=Loop,headers(("ETag"=String)))))]
pub(crate) async fn pause(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<PauseLoopBody>,
) -> Result<Response, ApiError> {
    let pre = precondition(&if_match, None)?;
    pre.require_for(&cx)?;
    let expected = pre.expected();
    match s.pause(&cx, &key, body.0, expected).await {
        Ok(loop_) => Ok(loop_response(loop_).respond(&IfNoneMatch::default())),
        Err(e) => Err(failure(&s, &cx, &key, expected, e).await),
    }
}

/// Resumes a paused loop.
#[utoipa::path(post,path="/loops/{key}:resume",operation_id="loops_resume",tag="loops",
    params(("key"=String,Path,description="A loop key such as `L-12`, or its id."),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="The resumed loop",body=Loop,headers(("ETag"=String)))))]
pub(crate) async fn resume(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let pre = precondition(&if_match, None)?;
    pre.require_for(&cx)?;
    let expected = pre.expected();
    match s.resume(&cx, &key, expected).await {
        Ok(loop_) => Ok(loop_response(loop_).respond(&IfNoneMatch::default())),
        Err(e) => Err(failure(&s, &cx, &key, expected, e).await),
    }
}

/// Archives a loop; its schedules are removed.
#[utoipa::path(post,path="/loops/{key}:archive",operation_id="loops_archive",tag="loops",
    params(("key"=String,Path,description="A loop key such as `L-12`, or its id."),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="The archived loop",body=Loop,headers(("ETag"=String)))))]
pub(crate) async fn archive(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let pre = precondition(&if_match, None)?;
    pre.require_for(&cx)?;
    let expected = pre.expected();
    match s.archive(&cx, &key, expected).await {
        Ok(loop_) => Ok(loop_response(loop_).respond(&IfNoneMatch::default())),
        Err(e) => Err(failure(&s, &cx, &key, expected, e).await),
    }
}

/// Freezes every active loop (administrators with a recent sign-in).
#[utoipa::path(post,path="/loops:freeze",operation_id="loops_freeze",tag="loops",
    params(("Idempotency-Key"=Option<String>,Header)),request_body=FreezeLoopsBody,
    responses((status=200,description="How many loops changed",body=FreezeResult)))]
pub(crate) async fn freeze(
    State(s): State<Service>,
    cx: Ctx,
    Json(body): Json<FreezeLoopsBody>,
) -> Result<Json<FreezeResult>, ApiError> {
    s.freeze_all(&cx, body.0).await.map(Json).map_err(problem)
}

/// Resumes the loops a freeze paused (administrators with a recent sign-in).
#[utoipa::path(post,path="/loops:unfreeze",operation_id="loops_unfreeze",tag="loops",
    params(("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="How many loops changed",body=FreezeResult)))]
pub(crate) async fn unfreeze(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<FreezeResult>, ApiError> {
    s.unfreeze_all(&cx).await.map(Json).map_err(problem)
}

/// Lists the templates with their availability in this deployment.
#[utoipa::path(get,path="/loop-templates",operation_id="loops_templates_list",tag="loops",
    responses((status=200,description="The templates",body=LoopTemplateList)))]
pub(crate) async fn templates_list(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<LoopTemplateList>, ApiError> {
    s.templates(&cx)
        .await
        .map(|items| Json(LoopTemplateList { items }))
        .map_err(problem)
}

/// The tools of enabled service plugins a loop may declare, with the scopes and data classes
/// each needs and the classes the caller's runs would hold (PL8-4). Needs write on Loops.
#[utoipa::path(get,path="/loops/plugin-tools",operation_id="loops_plugin_tools_list",tag="loops",
    responses((status=200,description="The plugin tools",body=wrapt_loops_api::PluginToolListing)))]
pub(crate) async fn plugin_tools_list(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<wrapt_loops_api::PluginToolListing>, ApiError> {
    s.plugin_tools(&cx).await.map(Json).map_err(problem)
}

/// The next five fire instants of a cron pattern in a zone. It changes nothing.
#[utoipa::path(post,path="/loops:previewSchedule",operation_id="loops_preview_schedule",tag="loops",
    params(("Idempotency-Key"=Option<String>,Header)),request_body=PreviewLoopScheduleBody,
    responses((status=200,description="The next fires",body=LoopSchedulePreview)))]
pub(crate) async fn preview_schedule(
    State(s): State<Service>,
    cx: Ctx,
    Json(body): Json<PreviewLoopScheduleBody>,
) -> Result<Json<LoopSchedulePreview>, ApiError> {
    s.preview_schedule(&cx, body.0)
        .await
        .map(|fires| Json(LoopSchedulePreview { fires }))
        .map_err(problem)
}

/// The module's routes, mounted once under the standard API prefix.
pub(crate) fn routes(service: Service) -> ApiRouter {
    let api = ApiRouter::<Service>::new()
        .merge(list::routes())
        .merge(runs::routes())
        .routes(routes!(create))
        .routes(routes!(get, update))
        .routes(routes!(save_draft))
        .routes(routes!(versions_list))
        .routes(routes!(versions_get))
        .routes(routes!(access))
        .routes(routes!(publish))
        .routes(routes!(pause))
        .routes(routes!(resume))
        .routes(routes!(archive))
        .routes(routes!(freeze))
        .routes(routes!(unfreeze))
        .routes(routes!(templates_list))
        .routes(routes!(plugin_tools_list))
        .routes(routes!(preview_schedule));
    ApiRouter::<Service>::new()
        .nest("/api/v1", api)
        .with_state(service)
}
