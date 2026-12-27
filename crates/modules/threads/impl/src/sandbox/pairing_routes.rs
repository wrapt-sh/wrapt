//! The runner-pairing routes of the sandbox listener (OV4b, plan D3, D4): `claim` and `status`.
//!
//! They sit **outside** the service-account guard of [`super::routes`]: the machine calling them
//! has no bearer token (it gets one only after an admin confirms its key fingerprint). What proves
//! the caller is the Ed25519 signature in the body, checked against the pairing token's claim or
//! the pairing's recorded key; rate limits run before any database read; TLS to `core_url` is the
//! replay protection (the signed times only bound validity).
//!
//! The router is relative to `/api/internal`. Serve the listener with
//! `into_make_service_with_connect_info::<SocketAddr>()` so the limits key on the source address.

use std::net::{IpAddr, SocketAddr};

use axum::Json;
use axum::Router;
use axum::body::to_bytes;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::{CACHE_CONTROL, CONNECTION, CONTENT_TYPE, RETRY_AFTER, UPGRADE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::de::DeserializeOwned;
use wrapt_runner_pairing::{ClaimRequest, StatusRequest};
use wrapt_threads_api::internal::{
    PAIRING_CLAIM_PATH, PAIRING_STATUS_PATH, PairingErrorCode, PairingProblem, RUNNER_LINK_PATH,
};

use super::system;
use crate::runner::link::LinkCaller;
use crate::runner::pairing::{self, PairingFailure, StatusSource};
use crate::{ENABLED, ThreadsDeps};

/// The largest body a pairing route reads: a claim carries a token, a key, the canonical
/// metadata and a signature.
const BODY_LIMIT: usize = 16 * 1024;

/// The runner link's upgrade route, relative to `/api/internal` (OV4c D6); the contract's
/// constant, shared with the proxies' route list (OV4g-P D1).
pub const LINK_PATH: &str = RUNNER_LINK_PATH;
/// Upgrade attempts per source address per minute.
const LINK_PER_MINUTE: u32 = 30;

/// The unauthenticated routes: `POST /runner-pairing/v1/claim` and `.../status`, and
/// `GET /runner-link/v1`, the upgrade a runner that dials Wrapt uses (OV4c).
pub fn pairing_router(deps: ThreadsDeps) -> Router {
    Router::new()
        .route(PAIRING_CLAIM_PATH, post(claim))
        .route(PAIRING_STATUS_PATH, post(status))
        .route(LINK_PATH, get(runner_link))
        .with_state(deps)
}

fn problem(code: PairingErrorCode, detail: &str, retry_after: Option<u64>) -> Response {
    let body = PairingProblem::new(code, Some(detail.to_owned()));
    let status = StatusCode::from_u16(body.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut response = (status, Json(body)).into_response();
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(seconds) = retry_after
        && let Ok(value) = HeaderValue::from_str(&seconds.to_string())
    {
        headers.insert(RETRY_AFTER, value);
    }
    response
}

fn failure(f: &PairingFailure) -> Response {
    problem(f.code, &f.detail, f.retry_after)
}

fn source(request: &Request) -> Option<IpAddr> {
    request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
}

/// The source address and the JSON body, or the answer to send.
async fn read<T: DeserializeOwned>(
    deps: &ThreadsDeps,
    request: Request,
) -> Result<(Option<IpAddr>, T), Box<Response>> {
    if !deps.settings.is_on(&ENABLED, system(deps).principal()) {
        return Err(Box::new(problem(
            PairingErrorCode::Unavailable,
            "the threads module is turned off",
            None,
        )));
    }
    let source = source(&request);
    let bytes = to_bytes(request.into_body(), BODY_LIMIT)
        .await
        .map_err(|_| {
            problem(
                PairingErrorCode::InvalidRequest,
                "the body is missing or too large",
                None,
            )
        })?;
    let body = serde_json::from_slice(&bytes).map_err(|_| {
        problem(
            PairingErrorCode::InvalidRequest,
            "the body is not a valid request",
            None,
        )
    })?;
    Ok((source, body))
}

async fn claim(State(deps): State<ThreadsDeps>, request: Request) -> Response {
    let (source, body): (_, ClaimRequest) = match read(&deps, request).await {
        Ok(read) => read,
        Err(response) => return *response,
    };
    match pairing::claim(&deps, &body, source).await {
        Ok(answer) => {
            let mut response = Json(answer).into_response();
            response
                .headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Err(f) => failure(&f),
    }
}

async fn status(State(deps): State<ThreadsDeps>, request: Request) -> Response {
    // Over a link every call comes from the loopback address; the link's pairing keys the limit
    // instead. Only the hub sets the extension (RS2 D7).
    let link = request.extensions().get::<LinkCaller>().map(|c| c.pairing);
    let (source, body): (_, StatusRequest) = match read(&deps, request).await {
        Ok(read) => read,
        Err(response) => return *response,
    };
    match pairing::status(
        &deps,
        &body,
        link.map_or(StatusSource::Addr(source), StatusSource::Link),
    )
    .await
    {
        Ok(answer) => {
            // The confirmed answer carries the account token: never cached.
            let mut response = Json(answer).into_response();
            response
                .headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Err(f) => failure(&f),
    }
}

/// `GET /runner-link/v1` with `Upgrade: wrapt-link`: answers `101` and serves the link over the
/// upgraded connection. What proves the caller is the pinned mutual TLS inside it, checked
/// against the pairing the preface names; the rate limit runs first, per source address.
async fn runner_link(State(deps): State<ThreadsDeps>, mut request: Request) -> Response {
    let source = source(&request);
    let key = format!(
        "threads.runner_link:{}",
        source.map_or_else(|| "unknown".to_owned(), pairing::limit_key)
    );
    if let Err(error) = pairing::limit(&deps, &key, LINK_PER_MINUTE).await {
        return failure(&PairingFailure::from(error));
    }
    if !deps.settings.is_on(&ENABLED, system(&deps).principal()) {
        return problem(
            PairingErrorCode::Unavailable,
            "the threads module is turned off",
            None,
        );
    }
    let Some(hub) = deps.pairing.link_hub() else {
        return problem(
            PairingErrorCode::Unavailable,
            "the link to runners is not available: Wrapt's link key is missing",
            None,
        );
    };
    let wants_upgrade = request
        .headers()
        .get(UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("wrapt-link"));
    if !wants_upgrade {
        let mut response = StatusCode::UPGRADE_REQUIRED.into_response();
        response
            .headers_mut()
            .insert(UPGRADE, HeaderValue::from_static("wrapt-link"));
        return response;
    }
    let upgraded = hyper::upgrade::on(&mut request);
    tokio::spawn(async move {
        match upgraded.await {
            Ok(io) => hub.serve_upgraded(hyper_util::rt::TokioIo::new(io)).await,
            Err(error) => tracing::debug!(%error, "a runner link upgrade failed"),
        }
    });
    let mut response = StatusCode::SWITCHING_PROTOCOLS.into_response();
    let headers = response.headers_mut();
    headers.insert(UPGRADE, HeaderValue::from_static("wrapt-link"));
    headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
    response
}
