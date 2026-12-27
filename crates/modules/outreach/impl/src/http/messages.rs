//! `POST /outreach/messages`, `GET /outreach/messages`, `GET /outreach/messages/{id}`: a person's
//! Send click and the Sent list (plan section 3.2). No body text is ever returned.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::{ErrorCode, FieldError, Problem};
use wrapt_http::{ApiError, ApiRouter, Ctx, IdempotencyKey, Json, ProjectParam};
use wrapt_outreach_api::{
    ListMessages, OutreachSendBody, OutreachSendList, OutreachSendRequest, OutreachService,
    SourceKind,
};

use super::{body, problem};
use crate::service::Service;

body!(OutreachSendInput, OutreachSendBody);

#[derive(Debug, Deserialize)]
struct ListParams {
    source_kind: Option<String>,
    source_ref: Option<String>,
    limit: Option<u32>,
    cursor: Option<String>,
    all: Option<bool>,
}

fn bad_query(detail: &str) -> ApiError {
    ApiError::new(Problem::new(ErrorCode::InvalidQuery).detail(detail.to_owned()))
}

/// A person's Send click: sends one message from the caller's own Gmail. `Idempotency-Key` is
/// required; the same key with the same message is the same send (`200` on a replay that reaches
/// the service). Only a signed-in person's session may call it.
#[utoipa::path(post, path = "/outreach/messages", operation_id = "outreach_messages_send", tag = "outreach",
    params(("Idempotency-Key" = String, Header, description = "Required. 1 to 64 visible characters.")),
    request_body = OutreachSendInput,
    responses(
        (status = 201, description = "The send request, `sent` or `failed`", body = OutreachSendRequest),
        (status = 200, description = "A replay of the same send", body = OutreachSendRequest)))]
async fn send(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    IdempotencyKey(key): IdempotencyKey,
    Json(body): Json<OutreachSendInput>,
) -> Result<Response, ApiError> {
    let Some(key) = key else {
        return Err(ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail("The `Idempotency-Key` header is required.".to_owned())
                .errors(vec![FieldError::new(
                    "/headers/idempotency-key",
                    "required",
                    "Send an Idempotency-Key header.",
                )]),
        ));
    };
    let outcome = s
        .in_project(project.0)
        .send(&cx, &key, body.0)
        .await
        .map_err(problem)?;
    let status = if outcome.replayed {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((status, Json(outcome.request)).into_response())
}

/// The caller's own send requests, newest first. Administrators may pass `all=true` (audited).
#[utoipa::path(get, path = "/outreach/messages", operation_id = "outreach_messages_list", tag = "outreach",
    params(
        ("source_kind" = Option<SourceKind>, Query, description = "Only mails written from this kind of source."),
        ("source_ref" = Option<String>, Query, description = "Only mails written from this source."),
        ("limit" = Option<u32>, Query, description = "1 to 200; default 50."),
        ("cursor" = Option<String>, Query),
        ("all" = Option<bool>, Query, description = "Administrators only: every sender's requests.")),
    responses((status = 200, description = "A page of send requests", body = OutreachSendList)))]
async fn list(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Query(params): Query<ListParams>,
) -> Result<Json<OutreachSendList>, ApiError> {
    let source_kind = match params.source_kind.as_deref() {
        None => None,
        Some(v) => Some(
            SourceKind::parse(v)
                .ok_or_else(|| bad_query("The parameter `source_kind` is not a source kind."))?,
        ),
    };
    if params.limit.is_some_and(|n| !(1..=200).contains(&n)) {
        return Err(bad_query("The parameter `limit` is 1 to 200."));
    }
    s.in_project(project.0)
        .list_messages(
            &cx,
            ListMessages {
                source_kind,
                source_ref: params.source_ref,
                limit: params.limit,
                cursor: params.cursor,
                all: params.all.unwrap_or(false),
            },
        )
        .await
        .map(Json)
        .map_err(problem)
}

/// One send request: the sender's, or an administrator's.
#[utoipa::path(get, path = "/outreach/messages/{id}", operation_id = "outreach_messages_get", tag = "outreach",
    params(("id" = Uuid, Path)),
    responses((status = 200, description = "The send request", body = OutreachSendRequest)))]
async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
) -> Result<Json<OutreachSendRequest>, ApiError> {
    s.get_message(&cx, id).await.map(Json).map_err(problem)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(send, list))
        .routes(routes!(get))
}
