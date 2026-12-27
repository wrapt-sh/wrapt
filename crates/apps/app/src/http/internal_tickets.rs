//! The gateway's internal ticket API, on the sandbox listener only (ADR-0009, ADR-0053 D11).
//! The egress tier's `sandbox:admin` permission alone does not pass: the service-account id
//! must also be in `[console] gateway_accounts`, or be the managed local console's while that
//! runner is on (LC1). Otherwise it fails closed.

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::json;
use uuid::Uuid;
use wrapt_core::principal::{ModuleName, PrincipalKind, ScopeLevel};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_http::{ApiError, RequestInfo};
use wrapt_identity::{Authentication, CredentialRequest, Identity, Listener, TicketError};

use crate::App;

#[derive(Clone)]
struct TicketState {
    identity: Identity,
    console: wrapt_console::ConsoleService,
}

pub(super) fn router(app: &App) -> Router {
    let state = TicketState {
        identity: app.platform.identity.clone(),
        console: app.platform.console_service.clone(),
    };
    Router::new()
        .route("/tickets/jwks", get(jwks))
        // Axum cannot capture a parameter followed by `:consume` (ADR-0004). Internal routes
        // have no public action-rewrite table, so parse the complete final segment below.
        .route("/tickets/{action}", post(consume))
        .with_state(state)
}

/// Shared by the internal routes that admit listed service accounts only (tickets, console, the
/// egress tier's routes): the `ServiceAccount` kind holding `sandbox:admin` AND an account id in
/// `accounts` (an empty list refuses everyone). HTTP's authenticated credential id is the token
/// id, so use identity's cached authentication result to obtain the account id. The app never
/// reads identity's tables or interprets tokens.
///
/// An authentication or database failure is the error it is; `Ok(None)` means the caller is not
/// permitted or not listed, and each caller answers its own `403`.
pub(super) async fn require_listed(
    identity: &Identity,
    accounts: &[Uuid],
    cx: &Ctx,
    headers: &HeaderMap,
) -> Result<Option<Uuid>, ApiError> {
    if accounts.is_empty() {
        return Ok(None);
    }
    require_admitted(identity, cx, headers, |id| accounts.contains(&id)).await
}

/// The `ServiceAccount` kind holding `sandbox:admin`, then the account id (from identity's
/// authentication) admitted by `admits`. `Ok(None)` when the caller is not permitted or not
/// admitted.
async fn require_admitted(
    identity: &Identity,
    cx: &Ctx,
    headers: &HeaderMap,
    admits: impl Fn(Uuid) -> bool,
) -> Result<Option<Uuid>, ApiError> {
    let principal = cx.principal();
    let permitted = principal.kind == PrincipalKind::ServiceAccount
        && "sandbox".parse::<ModuleName>().is_ok_and(|module| {
            principal
                .scopes
                .as_ref()
                .is_some_and(|scopes| scopes.grants_module(module, ScopeLevel::Admin))
        });
    if !permitted {
        return Ok(None);
    }
    let authentication = identity
        .authenticate(&CredentialRequest {
            headers,
            listener: Listener::Sandbox,
            peer_ip: None,
        })
        .await?;
    Ok(match authentication {
        Authentication::ServiceAccount { account_id, .. } if admits(account_id) => Some(account_id),
        _ => None,
    })
}

/// The ticket and console internal routes: permission AND a gateway account: one of
/// `[console] gateway_accounts`, or the managed local console's while that runner is on (LC1,
/// [`ConsoleService::is_gateway_account`](wrapt_console::ConsoleService::is_gateway_account)).
pub(super) async fn require_gateway(
    identity: &Identity,
    console: &wrapt_console::ConsoleService,
    cx: &Ctx,
    headers: &HeaderMap,
) -> Result<Uuid, ApiError> {
    require_admitted(identity, cx, headers, |id| console.is_gateway_account(id))
        .await?
        .ok_or_else(|| {
            ApiError::from_code(ErrorCode::Forbidden).with_detail(
                "The internal gateway API requires a configured gateway service account with sandbox:admin.",
            )
        })
}

async fn jwks(
    State(state): State<TicketState>,
    cx: wrapt_http::Ctx,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_gateway(&state.identity, &state.console, &cx, &headers).await?;
    Ok(super::tickets::response(&state.identity))
}

/// Stable codes absent from the shared ErrorCode table. Like the sandbox's `grant_revoked`,
/// these problems use ADR-0004's shape, request identity and content type locally.
fn ticket_problem(error: &TicketError, info: &RequestInfo) -> Response {
    let (status, code, title) = match error {
        TicketError::AlreadyUsed => (StatusCode::CONFLICT, "ticket_used", "Ticket already used"),
        TicketError::Expired => (StatusCode::GONE, "ticket_expired", "Ticket expired"),
        _ => return ApiError::from_code(ErrorCode::Internal).render(info),
    };
    let body = json!({
        "type": format!("/problems/{code}"), "title": title, "status": status.as_u16(),
        "code": code, "detail": error.to_string(), "instance": info.instance(), "request_id": info.request_id,
    });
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

async fn consume(
    State(state): State<TicketState>,
    Path(action): Path<String>,
    cx: wrapt_http::Ctx,
    info: RequestInfo,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_gateway(&state.identity, &state.console, &cx, &headers).await?;
    let jti = action
        .strip_suffix(":consume")
        .and_then(|id| id.parse::<Uuid>().ok())
        .ok_or_else(|| ApiError::from_code(ErrorCode::NotFound))?;
    match state.identity.tickets().consume(&cx, jti).await {
        Ok(ticket) => Ok(axum::Json(ticket).into_response()),
        Err(error @ (TicketError::AlreadyUsed | TicketError::Expired)) => {
            Ok(ticket_problem(&error, &info))
        }
        Err(error) => Err(ApiError::from(error)),
    }
}
