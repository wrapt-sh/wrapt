//! Gateway-only console routes, mounted exclusively on the sandbox listener.
use crate::App;
use axum::{
    Extension, Json, Router,
    extract::{Path, Request, State, rejection::JsonRejection},
    http::HeaderMap,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_console::{ConsoleError, ConsoleService, GatewayCtx, PreviewTouch, problem_response};
use wrapt_console_api::dto::*;
use wrapt_http::{ApiError, RequestInfo};

#[derive(Clone)]
struct GateState {
    identity: wrapt_identity::Identity,
    service: ConsoleService,
}

pub(super) fn router(app: &App) -> Router {
    let service = app.platform.console_service.clone();
    let gate = GateState {
        identity: app.platform.identity.clone(),
        service: service.clone(),
    };
    Router::new()
        .route("/console/access", post(access))
        .route("/console/tunnels", post(tunnels))
        .route("/console/recordings", post(recordings))
        .route(
            "/console/recordings/{recording_id}/{action}",
            post(complete),
        )
        .route("/console/sessions", post(sessions))
        .route("/console/previews", post(previews))
        .route("/console/previews:touch", post(touch))
        .with_state(service)
        .route_layer(middleware::from_fn_with_state(gate.clone(), authorize))
        // The SSH CA's public key is the one console route a paired runner's control plane may
        // read too (OV4c D9), so it has its own guard instead of the gateway-only layer above:
        // nothing else under `/console/*` opens to a paired account.
        .merge(
            Router::new()
                .route("/console/ssh-ca", get(ssh_ca))
                .with_state(SshCaState {
                    gate,
                    threads: app.platform.threads_late.clone(),
                }),
        )
}

async fn authorize(
    State(s): State<GateState>,
    cx: wrapt_http::Ctx,
    info: RequestInfo,
    headers: HeaderMap,
    mut request: Request,
    next: Next,
) -> Response {
    let id = match super::internal_tickets::require_gateway(&s.identity, &s.service, &cx, &headers)
        .await
    {
        Ok(id) => id,
        Err(e) => return e.render(&info),
    };
    match s.service.gateway_context(&cx, id) {
        Ok(gate) => {
            request.extensions_mut().insert(gate);
            next.run(request).await
        }
        Err(e) => problem_response(&e, &info),
    }
}
fn input<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    body.map(|j| j.0).map_err(|e| {
        let code = match e.status().as_u16() {
            413 => wrapt_core::ErrorCode::PayloadTooLarge,
            415 => wrapt_core::ErrorCode::UnsupportedMediaType,
            _ => wrapt_core::ErrorCode::MalformedRequest,
        };
        ApiError::from_code(code).with_detail("Invalid gateway JSON body.")
    })
}
fn answer<T: Serialize>(result: Result<T, ConsoleError>, info: &RequestInfo) -> Response {
    let mut r = match result {
        Ok(v) => Json(v).into_response(),
        Err(e) => problem_response(&e, info),
    };
    r.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    r
}

macro_rules! handler {
    ($name:ident, $body:ty, $method:ident) => {
        async fn $name(
            State(s): State<ConsoleService>,
            Extension(gate): Extension<GatewayCtx>,
            info: RequestInfo,
            body: Result<Json<$body>, JsonRejection>,
        ) -> Result<Response, ApiError> {
            let body = input(body)?;
            Ok(answer(s.$method(&gate, body).await, &info))
        }
    };
}
handler!(access, AccessCheckRequest, check_access);
handler!(tunnels, TunnelRegisterRequest, register_tunnel);
handler!(recordings, RecordingRegister, register_chunk);
handler!(sessions, SessionEvent, session_event);
handler!(previews, PortsReport, report_ports);

async fn complete(
    State(s): State<ConsoleService>,
    Extension(gate): Extension<GatewayCtx>,
    info: RequestInfo,
    Path((id, action)): Path<(Uuid, String)>,
    body: Result<Json<RecordingComplete>, JsonRejection>,
) -> Result<Response, ApiError> {
    let seq = action
        .strip_suffix(":complete")
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| ApiError::from_code(wrapt_core::ErrorCode::NotFound))?;
    let body = input(body)?;
    Ok(answer(
        s.complete_chunk(&gate, id, seq, &body.staging_key).await,
        &info,
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Touch {
    previews: Vec<PreviewTouch>,
}
async fn touch(
    State(s): State<ConsoleService>,
    Extension(gate): Extension<GatewayCtx>,
    info: RequestInfo,
    body: Result<Json<Touch>, JsonRejection>,
) -> Result<Response, ApiError> {
    Ok(answer(
        s.touch_previews(&gate, input(body)?.previews).await,
        &info,
    ))
}
#[derive(Clone)]
struct SshCaState {
    gate: GateState,
    threads: wrapt_threads::LateThreads,
}

/// `GET /console/ssh-ca`: the gateway (as always), or a **confirmed paired runner** whose request
/// carries a valid `Wrapt-Runner-Proof` over the full path (OV4c D9: its control plane installs
/// the tunnel and needs the CA the console's SSH certificates are signed by).
async fn ssh_ca(
    State(s): State<SshCaState>,
    cx: wrapt_http::Ctx,
    info: RequestInfo,
    headers: HeaderMap,
    request: Request,
) -> Response {
    // The full target the machine signed (the router is nested under `/api/internal`).
    let target = request
        .extensions()
        .get::<axum::extract::OriginalUri>()
        .map_or_else(|| request.uri().clone(), |o| o.0.clone())
        .path_and_query()
        .map_or_else(|| "/".to_owned(), |p| p.as_str().to_owned());
    // The pairing of the link the request came over; only the hub sets it (RS3 D1).
    let link = request
        .extensions()
        .get::<wrapt_threads::runner::link::LinkCaller>()
        .map(|c| c.pairing);
    drop(request);
    let gateway = match super::internal_tickets::require_gateway(
        &s.gate.identity,
        &s.gate.service,
        &cx,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(refused) => {
            return paired_ssh_ca(&s, &cx, &info, &headers, &target, link, refused).await;
        }
    };
    match s.gate.service.gateway_context(&cx, gateway) {
        Ok(gate) => answer(s.gate.service.ssh_ca_public_key(&gate), &info),
        Err(e) => problem_response(&e, &info),
    }
}

async fn paired_ssh_ca(
    s: &SshCaState,
    cx: &wrapt_core::Ctx,
    info: &RequestInfo,
    headers: &HeaderMap,
    target: &str,
    link: Option<Uuid>,
    refused: ApiError,
) -> Response {
    use wrapt_identity::{Authentication, CredentialRequest, Listener};
    let principal = cx.principal();
    if principal.kind != wrapt_core::principal::PrincipalKind::ServiceAccount {
        return refused.render(info);
    }
    let Ok(Authentication::ServiceAccount { account_id, .. }) = s
        .gate
        .identity
        .authenticate(&CredentialRequest {
            headers,
            listener: Listener::Sandbox,
            peer_ip: None,
        })
        .await
    else {
        return refused.render(info);
    };
    let proof = headers
        .get("wrapt-runner-proof")
        .and_then(|v| v.to_str().ok());
    match s
        .threads
        .authorize_paired_runner(principal, account_id, link, "GET", target, proof)
        .await
    {
        Ok(()) => answer(s.gate.service.ssh_ca_public_key_for_paired_runner(), info),
        // Not a paired runner's account: the answer the gateway guard gives.
        Err(e) if e.code == wrapt_threads_api::internal::InternalErrorCode::Forbidden => {
            refused.render(info)
        }
        Err(e) => axum::response::IntoResponse::into_response(e),
    }
}
