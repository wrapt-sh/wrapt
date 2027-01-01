//! Chat REST handlers (plan D5, D10, D20): the transcript, large fields, messages, interrupt,
//! driver switching and approvals. Operation ids are `threads_*`.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State, rejection::QueryRejection},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_http::{ApiError, Ctx, IdempotencyKey, Json};
use wrapt_threads_api::{
    ApprovalView, EventPage, MessagePosted, PostMessage, PresenceSignal, ReleaseFirstInput,
    ResolveApproval, SwitchDriver, ThreadsService,
};

use crate::http::{Valid, invalid_query, problem};
use crate::service::Service;

fn service(state: &Service) -> Arc<dyn ThreadsService> {
    Arc::new(state.clone())
}

/// The query of `GET /threads/{key}/events`.
#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct EventsParams {
    /// Events with `seq >= from` (default 1).
    from: Option<u64>,
    /// Events after this `seq`; the pointer of a long stream chunk is fetched with
    /// `after=<offset - 1>&limit=1`. Wins over `from`.
    after: Option<u64>,
    /// Page size, 1 to 500 (default 100).
    limit: Option<u16>,
    /// Only the transcript of this subagent (its tool-use id, TC7): the events it produced
    /// (`parent` = the id) and the two events of the call that started and ended it. 1 to 200
    /// characters; an unknown id gives an empty page.
    subagent: Option<String>,
}

/// The chat transcript from a position: schema v1 events, oldest first. With `subagent=<id>`
/// only that subagent's transcript: the events it produced (`parent` = the id) and the events of
/// the call that started and ended it, in order, paged like the whole transcript.
#[utoipa::path(get, path = "/threads/{key}/events", operation_id = "threads_events", tag = "threads",
    params(("key" = String, Path), EventsParams),
    responses((status = 200, description = "A page of events", body = EventPage)))]
pub(crate) async fn events(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    params: Result<Query<EventsParams>, QueryRejection>,
) -> Result<Json<EventPage>, ApiError> {
    let Query(p) = params.map_err(|e| invalid_query("query", &e.body_text()))?;
    if p.limit.is_some_and(|l| !(1..=500).contains(&l)) {
        return Err(invalid_query("limit", "The limit is between 1 and 500."));
    }
    let from = match (p.after, p.from) {
        (Some(after), _) => after.saturating_add(1),
        (None, Some(from)) => from,
        (None, None) => 1,
    };
    if let Some(id) = &p.subagent {
        if !(1..=200).contains(&id.chars().count()) {
            return Err(problem(crate::service::invalid(
                "/subagent",
                "The subagent id is 1 to 200 characters.",
            )));
        }
        return service(&s)
            .subagent_events(&cx, &key, id, from, p.limit)
            .await
            .map(Json)
            .map_err(problem);
    }
    service(&s)
        .events(&cx, &key, from, p.limit)
        .await
        .map(Json)
        .map_err(problem)
}

/// A large event field (`blob:<id>` in `output_ref` or `diff_ref`), as text.
#[utoipa::path(get, path = "/threads/{key}/blobs/{id}", operation_id = "threads_blob", tag = "threads",
    params(("key" = String, Path), ("id" = Uuid, Path)),
    responses((status = 200, description = "The field's text", content_type = "text/plain", body = String)))]
pub(crate) async fn blob(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
) -> Result<Response, ApiError> {
    let content = service(&s).blob(&cx, &key, id).await.map_err(problem)?;
    Ok((
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "private, no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        content.bytes,
    )
        .into_response())
}

/// Sends a message to the agent: stored at once, then queued for the driver.
#[utoipa::path(post, path = "/threads/{key}/messages", operation_id = "threads_post_message", tag = "threads",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = PostMessage,
    responses((status = 201, description = "The message was stored", body = MessagePosted)))]
pub(crate) async fn post_message(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<PostMessage>>,
) -> Result<(StatusCode, Json<MessagePosted>), ApiError> {
    service(&s)
        .post_message(&cx, &key, body)
        .await
        .map(|m| (StatusCode::CREATED, Json(m)))
        .map_err(problem)
}

/// Sends a message again that may not have reached the agent because its container stopped
/// (the chat's `message.undelivered` note), as a new message with `resend_of`. Resumes the thread
/// if it is suspended. `409` when the message is on its way, arrived or was already sent again.
#[utoipa::path(post, path = "/threads/{key}/messages/{seq}:resend", operation_id = "threads_resend_message", tag = "threads",
    params(("key" = String, Path), ("seq" = u64, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 201, description = "The message was stored again", body = MessagePosted)))]
pub(crate) async fn resend_message(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, seq)): Path<(String, u64)>,
    _key: IdempotencyKey,
) -> Result<(StatusCode, Json<MessagePosted>), ApiError> {
    service(&s)
        .resend_message(&cx, &key, seq)
        .await
        .map(|m| (StatusCode::CREATED, Json(m)))
        .map_err(problem)
}

/// Releases the first message of a thread created with `hold_first_input`, with the files
/// uploaded for it. `409` when no message is held.
#[utoipa::path(post, path = "/threads/{key}/first-input", operation_id = "threads_first_input", tag = "threads",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = ReleaseFirstInput,
    responses((status = 200, description = "The first message was stored", body = MessagePosted)))]
pub(crate) async fn first_input(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<ReleaseFirstInput>>,
) -> Result<Json<MessagePosted>, ApiError> {
    service(&s)
        .first_input(&cx, &key, body)
        .await
        .map(Json)
        .map_err(problem)
}

/// Stops the agent's current turn.
#[utoipa::path(post, path = "/threads/{key}:interrupt", operation_id = "threads_interrupt", tag = "threads",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "The driver was told to stop the turn")))]
pub(crate) async fn interrupt(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    _key: IdempotencyKey,
) -> Result<StatusCode, ApiError> {
    service(&s)
        .interrupt(&cx, &key)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(problem)
}

/// Says the caller is at the keyboard (typed, sent a message or scrolled the console). An open tab
/// sends nothing, so it never keeps a thread awake (THR-FR-101). Idempotent: no key needed.
#[utoipa::path(post, path = "/threads/{key}:presence", operation_id = "threads_presence", tag = "threads",
    params(("key" = String, Path)),
    request_body = PresenceSignal,
    responses((status = 204, description = "The signal was recorded")))]
pub(crate) async fn presence(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(Valid(body)): Json<Valid<PresenceSignal>>,
) -> Result<StatusCode, ApiError> {
    service(&s)
        .presence(&cx, &key, body)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(problem)
}

/// Hands the session to the chat driver or the console. The driver in charge changes when the
/// driver reports it (`threads.thread.driver_changed`).
#[utoipa::path(post, path = "/threads/{key}:switchDriver", operation_id = "threads_switch_driver", tag = "threads",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = SwitchDriver,
    responses((status = 204, description = "The driver was told to switch")))]
pub(crate) async fn switch_driver(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<SwitchDriver>>,
) -> Result<StatusCode, ApiError> {
    service(&s)
        .switch_driver(&cx, &key, body)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(problem)
}

/// The approvals of a thread, newest first.
#[utoipa::path(get, path = "/threads/{key}/approvals", operation_id = "threads_approvals", tag = "threads",
    params(("key" = String, Path)),
    responses((status = 200, description = "The approvals", body = Vec<ApprovalView>)))]
pub(crate) async fn approvals(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<Vec<ApprovalView>>, ApiError> {
    service(&s)
        .approvals(&cx, &key)
        .await
        .map(Json)
        .map_err(problem)
}

/// Decides an approval (owner and collaborators). Repeating the same decision is harmless; a
/// different one is a conflict.
#[utoipa::path(post, path = "/threads/{key}/approvals/{id}:resolve", operation_id = "threads_approval_resolve", tag = "threads",
    params(("key" = String, Path), ("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = ResolveApproval,
    responses((status = 200, description = "The approval", body = ApprovalView)))]
pub(crate) async fn approval_resolve(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<ResolveApproval>>,
) -> Result<Json<ApprovalView>, ApiError> {
    service(&s)
        .resolve_approval(&cx, &key, id, body)
        .await
        .map(Json)
        .map_err(problem)
}

pub(crate) fn add(api: wrapt_http::ApiRouter<Service>) -> wrapt_http::ApiRouter<Service> {
    api.routes(routes!(events))
        .routes(routes!(blob))
        .routes(routes!(post_message))
        .routes(routes!(resend_message))
        .routes(routes!(first_input))
        .routes(routes!(interrupt))
        .routes(routes!(presence))
        .routes(routes!(switch_driver))
        .routes(routes!(approvals))
        .routes(routes!(approval_resolve))
}
