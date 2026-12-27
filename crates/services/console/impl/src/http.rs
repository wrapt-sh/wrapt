//! Public REST, OpenAPI and RFC 9457 rendering. Internal routing belongs to the app listener.
use crate::{ConsoleError, ConsoleService};
use axum::{
    body::Body,
    extract::{Path, Query, Request, State, rejection::JsonRejection},
    http::{
        HeaderValue, StatusCode,
        header::{CACHE_CONTROL, CONTENT_TYPE, LOCATION, REFERRER_POLICY},
    },
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;
use utoipa_axum::routes;
use wrapt_console_api::{
    Mode, TicketKind,
    dto::{
        ConsolePreviewList, ConsoleTicketRequest, ConsoleTicketResponse, SshCertRequest,
        SshCertResponse,
    },
};
use wrapt_http::{ApiRouter, RequestInfo, idempotency::OmitStoredBody};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TicketBody {
    window: Option<String>,
    mode: Option<Mode>,
    #[serde(default)]
    kind: TicketKind,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CertBody {
    public_key: String,
}
#[derive(Deserialize, Default)]
struct PreviewQuery {
    #[serde(default)]
    next: String,
}

/// Renders a console domain problem with the current request identity and no-store headers.
#[must_use]
pub fn problem_response(error: &ConsoleError, info: &RequestInfo) -> Response {
    let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let body = json!({ "type": format!("/problems/{}",error.code()), "title": status.canonical_reason().unwrap_or("Console error"), "status": status.as_u16(), "code":error.code(), "detail":error.to_string(), "instance":info.instance(), "request_id":info.request_id });
    let mut response = Response::new(Body::from(body.to_string()));
    *response.status_mut() = status;
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn body<T>(
    input: Result<axum::Json<T>, JsonRejection>,
    valid_fields: &str,
) -> Result<T, ConsoleError> {
    input.map(|v| v.0).map_err(|e| {
        let (status, code) = match e.status() {
            StatusCode::PAYLOAD_TOO_LARGE => (413, "payload_too_large"),
            StatusCode::UNSUPPORTED_MEDIA_TYPE => (415, "unsupported_media_type"),
            _ if e.body_text().contains("unknown field") => (400, "unknown_field"),
            _ => (400, "malformed_request"),
        };
        let detail = if code == "unknown_field" {
            format!("Unknown JSON field; valid fields are {valid_fields}.")
        } else {
            "Invalid JSON request body.".to_owned()
        };
        ConsoleError::new(status, code, detail)
    })
}
fn answer(result: Result<Response, ConsoleError>, info: &RequestInfo) -> Response {
    result.unwrap_or_else(|error| problem_response(&error, info))
}
fn unstored(mut r: Response) -> Response {
    r.extensions_mut().insert(OmitStoredBody);
    r
}
async fn private(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

/// Issues a role- and scope-limited console or SSH ticket.
#[utoipa::path(post, path="/threads/{key}/console/ticket", operation_id="threads_console_ticket", tag="console", params(("key"=String, Path, description="Thread key")), request_body=ConsoleTicketRequest, responses((status=200, description="Single-use gateway ticket", body=ConsoleTicketResponse)))]
async fn ticket(
    State(svc): State<ConsoleService>,
    cx: wrapt_http::Ctx,
    info: RequestInfo,
    Path(key): Path<String>,
    input: Result<axum::Json<TicketBody>, JsonRejection>,
) -> Response {
    answer(
        async {
            let b = body(input, "window, mode, kind")?;
            let result = svc
                .ticket(
                    &cx,
                    &key,
                    ConsoleTicketRequest {
                        window: b.window,
                        mode: b.mode,
                        kind: b.kind,
                    },
                )
                .await?;
            Ok(unstored(axum::Json(result).into_response()))
        }
        .await,
        &info,
    )
}

/// Issues an OpenSSH Ed25519 certificate, restricted to principal `dev`.
#[utoipa::path(post, path="/threads/{key}/ssh-cert", operation_id="threads_ssh_cert", tag="console", params(("key"=String, Path, description="Thread key")), request_body=SshCertRequest, responses((status=200, description="Constrained SSH user certificate", body=SshCertResponse)))]
async fn ssh_cert(
    State(svc): State<ConsoleService>,
    cx: wrapt_http::Ctx,
    info: RequestInfo,
    Path(key): Path<String>,
    input: Result<axum::Json<CertBody>, JsonRejection>,
) -> Response {
    answer(
        async {
            let b = body(input, "public_key")?;
            Ok(unstored(
                axum::Json(
                    svc.ssh_cert(
                        &cx,
                        &key,
                        SshCertRequest {
                            public_key: b.public_key,
                        },
                    )
                    .await?,
                )
                .into_response(),
            ))
        }
        .await,
        &info,
    )
}

/// Lists the private previews reported by a visible thread's current machine.
#[utoipa::path(get, path="/threads/{key}/previews", operation_id="threads_previews_list", tag="console", params(("key"=String, Path, description="Thread key")), responses((status=200, description="Current machine's private previews, sorted by port", body=ConsolePreviewList)))]
async fn preview_list(
    State(svc): State<ConsoleService>,
    cx: wrapt_http::Ctx,
    info: RequestInfo,
    Path(key): Path<String>,
) -> Response {
    answer(
        svc.preview_list(&cx, &key)
            .await
            .map(|list| axum::Json(list).into_response()),
        &info,
    )
}

/// Redirects an authenticated browser session to a private preview sign-in.
#[utoipa::path(get, path="/threads/{key}/previews/{port}/open", operation_id="threads_preview_open", tag="console", params(("key"=String, Path, description="Thread key"), ("port"=u16, Path, description="Preview port above 1024"), ("next"=Option<String>, Query, description="Local path after sign-in")), responses((status=302, description="Preview sign-in redirect", headers(("Location"=String, description="Preview callback URL")))))]
async fn preview_open(
    State(svc): State<ConsoleService>,
    cx: wrapt_http::Ctx,
    info: RequestInfo,
    Path((key, port)): Path<(String, u16)>,
    Query(q): Query<PreviewQuery>,
) -> Response {
    answer(
        async {
            let url = svc.preview_open(&cx, &key, port, &q.next).await?;
            let location = HeaderValue::from_str(&url).map_err(ConsoleError::internal)?;
            let mut r = StatusCode::FOUND.into_response();
            r.headers_mut().insert(LOCATION, location);
            Ok(r)
        }
        .await,
        &info,
    )
}

/// Console public routes and OpenAPI, mounted under `/api/v1`.
#[must_use]
pub fn routes(service: ConsoleService) -> ApiRouter {
    ApiRouter::<ConsoleService>::new()
        .nest(
            "/api/v1",
            ApiRouter::new()
                .routes(routes!(ticket))
                .routes(routes!(ssh_cert))
                .routes(routes!(preview_list))
                .routes(routes!(preview_open)),
        )
        .layer(middleware::from_fn(private))
        .with_state(service)
}
