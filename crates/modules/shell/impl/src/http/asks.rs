//! `/api/v1/asks` (ADR-0129 decision 10): Home's Ask. Browser sessions of members and admins only;
//! every answer sends `Cache-Control: no-store`; every `POST` takes an `Idempotency-Key`.

use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::{ErrorCode, FieldError, Problem};
use wrapt_http::{ApiError, ApiRouter, Ctx, IdempotencyKey, Json};

use crate::ask::dto::{Ask, AskList, NewAskBody, NewTurnBody};
use crate::ask::{self, AskDeps, AskError, NewAsk, NewTurn};

const NO_STORE: HeaderValue = HeaderValue::from_static("no-store");

fn api_error(error: AskError) -> ApiError {
    match error {
        AskError::Forbidden(Some(reason)) => {
            ApiError::from_code(ErrorCode::Forbidden).with_extension("reason", reason)
        }
        AskError::Invalid(errors) => ApiError::new(
            errors.into_iter().fold(
                Problem::new(ErrorCode::ValidationFailed)
                    .detail("The question cannot be asked as sent."),
                Problem::field_error,
            ),
        ),
        AskError::RateLimited { retry_after, quota } => {
            let mut e = ApiError::from_code(ErrorCode::RateLimited)
                .with_detail(format!("Ask answers at most {quota} questions an hour."))
                .with_extension("retry_after", retry_after);
            for (name, value) in [
                (header::RETRY_AFTER, retry_after.to_string()),
                (
                    HeaderName::from_static("ratelimit-policy"),
                    format!("\"ask\";q={quota};w=3600"),
                ),
                (
                    HeaderName::from_static("ratelimit"),
                    format!("\"ask\";r=0;t={retry_after}"),
                ),
            ] {
                if let Ok(value) = HeaderValue::from_str(&value) {
                    e = e.with_header(name, value);
                }
            }
            e
        }
        AskError::Unavailable(reason) => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("Ask is not available on this instance.")
            .with_extension("reason", reason),
        AskError::Internal(message) => {
            tracing::error!(%message, "ask failed");
            ApiError::from_code(ErrorCode::Internal)
        }
        other => ApiError::from(other),
    }
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, NO_STORE);
    response
}

fn accepted(ask: Ask) -> Response {
    no_store((StatusCode::ACCEPTED, Json(ask)).into_response())
}

fn id_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse()
        .map_err(|_| ApiError::from_code(ErrorCode::NotFound))
}

fn parse_limit(raw: Option<&str>) -> Result<u32, ApiError> {
    let mut limit = 20;
    for (name, value) in form_urlencoded::parse(raw.unwrap_or("").as_bytes()) {
        match name.as_ref() {
            "limit" => match value.parse::<u32>() {
                Ok(n) if (1..=20).contains(&n) => limit = n,
                _ => {
                    return Err(ApiError::new(
                        Problem::new(ErrorCode::InvalidQuery)
                            .detail("`limit` is 1 to 20")
                            .field_error(FieldError::new(
                                "/limit",
                                "invalid_parameter",
                                "expected 1 to 20",
                            )),
                    ));
                }
            },
            other => {
                return Err(ApiError::new(
                    Problem::new(ErrorCode::InvalidQuery)
                        .detail(format!("Unknown query parameter `{other}`"))
                        .field_error(FieldError::new(
                            format!("/{other}"),
                            "invalid_parameter",
                            "unknown parameter",
                        )),
                ));
            }
        }
    }
    Ok(limit)
}

/// Asks a question; the answer runs on the server and the ask is returned at once.
#[utoipa::path(
    post,
    path = "/asks",
    operation_id = "asks_create",
    tag = "asks",
    params(("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome.")),
    request_body = NewAskBody,
    responses(
        (status = 202, description = "The ask, with its first turn running", body = Ask),
        (status = 403, description = "Not a member's or admin's browser session, or agents are frozen (`reason`)", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "`ask_running`: another answer is running", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "The question, the context or the project", body = Problem, content_type = "application/problem+json"),
        (status = 429, description = "More than 20 questions an hour", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Ask is off: no provider key, or the route is disabled", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn create(
    State(deps): State<AskDeps>,
    ctx: Ctx,
    _key: IdempotencyKey,
    Json(body): Json<NewAskBody>,
) -> Result<Response, ApiError> {
    let new = NewAsk {
        question: body.question,
        context: body.context.unwrap_or_default(),
        project: body.project,
    };
    ask::start(&deps, &ctx, new)
        .await
        .map(accepted)
        .map_err(api_error)
}

/// Asks a follow-up of an earlier question.
#[utoipa::path(
    post,
    path = "/asks/{id}/turns",
    operation_id = "asks_follow_up",
    tag = "asks",
    params(
        ("id" = Uuid, Path, description = "The ask."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body = NewTurnBody,
    responses(
        (status = 202, description = "The ask, with the new turn running", body = Ask),
        (status = 403, description = "Not a member's or admin's browser session, or agents are frozen (`reason`)", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Not the caller's ask", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "`ask_running` or `ask_closed` (closed, withheld, expired or at six turns)", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "The question or the context", body = Problem, content_type = "application/problem+json"),
        (status = 429, description = "More than 20 questions an hour", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Ask is off", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn follow_up(
    State(deps): State<AskDeps>,
    ctx: Ctx,
    Path(id): Path<String>,
    _key: IdempotencyKey,
    Json(body): Json<NewTurnBody>,
) -> Result<Response, ApiError> {
    let id = id_of(&id)?;
    let new = NewTurn {
        question: body.question,
        context: body.context.unwrap_or_default(),
    };
    ask::follow_up(&deps, &ctx, id, new)
        .await
        .map(accepted)
        .map_err(api_error)
}

/// The caller's ask. The answers, steps and citations are served only while the caller still
/// reaches the project, holds the classes the answer saw and sees every source; otherwise
/// `error.code` is `ask_access_changed` and only the questions are served.
#[utoipa::path(
    get,
    path = "/asks/{id}",
    operation_id = "asks_get",
    tag = "asks",
    params(("id" = Uuid, Path, description = "The ask.")),
    responses(
        (status = 200, description = "The ask", body = Ask),
        (status = 403, description = "Not a member's or admin's browser session", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Not the caller's ask", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn get(
    State(deps): State<AskDeps>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = id_of(&id)?;
    ask::get(&deps, &ctx, id)
        .await
        .map(|a| no_store(Json(a).into_response()))
        .map_err(api_error)
}

/// The caller's recent questions, newest first: the first question, the state and the time.
#[utoipa::path(
    get,
    path = "/asks",
    operation_id = "asks_list",
    tag = "asks",
    params(("limit" = Option<u32>, Query, description = "1 to 20 (default 20).")),
    responses(
        (status = 200, description = "The recent questions", body = AskList),
        (status = 403, description = "Not a member's or admin's browser session", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn list(
    State(deps): State<AskDeps>,
    ctx: Ctx,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let limit = parse_limit(raw.as_deref())?;
    ask::list(&deps, &ctx, limit)
        .await
        .map(|items| no_store(Json(AskList { items }).into_response()))
        .map_err(api_error)
}

/// Stops the ask's running turn.
#[utoipa::path(
    post,
    path = "/asks/{id}:cancel",
    operation_id = "asks_cancel",
    tag = "asks",
    params(
        ("id" = Uuid, Path, description = "The ask."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    responses(
        (status = 202, description = "The stop was asked for"),
        (status = 403, description = "Not a member's or admin's browser session", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Not the caller's ask", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn cancel(
    State(deps): State<AskDeps>,
    ctx: Ctx,
    Path(id): Path<String>,
    _key: IdempotencyKey,
) -> Result<Response, ApiError> {
    let id = id_of(id.trim_end_matches(":cancel"))?;
    ask::cancel(&deps, &ctx, id)
        .await
        .map(|()| no_store(StatusCode::ACCEPTED.into_response()))
        .map_err(api_error)
}

/// The Ask routes under `/api/v1`, with their state applied: `POST /asks` (`asks_create`),
/// `GET /asks` (`asks_list`), `GET /asks/{id}` (`asks_get`), `POST /asks/{id}/turns`
/// (`asks_follow_up`) and `POST /asks/{id}:cancel` (`asks_cancel`).
#[must_use]
pub fn ask_routes(deps: AskDeps) -> ApiRouter {
    let api = ApiRouter::new()
        .routes(routes!(create, list))
        .routes(routes!(get))
        .routes(routes!(follow_up))
        .routes(routes!(cancel));
    ApiRouter::new().nest("/api/v1", api).with_state(deps)
}
