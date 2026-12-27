//! The hooks listener's application (`[server] hooks_listen`, ADR-0015, SV3 D11, D19).
//!
//! Providers call it from the internet: `POST /v1/{provider}/{endpoint_token}` and nothing else,
//! with no session, no CSRF and no idempotency layer (the delivery's own signature is the
//! credential). The stack is small on purpose:
//!
//! 1. a request id (a valid `X-Request-Id` is kept, any other is replaced), echoed on the
//!    response, and a tracing span with the method and the **route template**: the path holds the
//!    endpoint token, so it is never logged;
//! 2. a 10-second timeout (a `503`);
//! 3. the panic catcher (a `500`; the payload stays out of the logs);
//! 4. `Cache-Control: no-store` and `X-Content-Type-Options: nosniff`;
//! 5. the ingress router, with its own `404` for everything else.

use std::time::Duration;

use axum::Router;
use axum::extract::{MatchedPath, Request};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{Next, from_fn};
use axum::response::{IntoResponse, Response};
use tracing::Instrument as _;
use wrapt_core::id::RequestId;

use crate::{App, BuildError};

/// The most time the hooks listener spends on one request.
pub const HOOKS_TIMEOUT: Duration = Duration::from_secs(10);

const X_REQUEST_ID: &str = "x-request-id";

/// Assembles the application of the hooks listener.
///
/// # Errors
/// [`BuildError::Registration`] when no `hooks_listen` is configured.
pub fn hooks_app(app: &App) -> Result<Router, BuildError> {
    if app.platform.server.hooks_listen.is_none() {
        return Err(BuildError::Registration {
            problems: vec!["server.hooks_listen is not configured".to_owned()],
        });
    }
    wrapt_http::install_panic_hook();
    let router = wrapt_integrations::ingress::router(app.platform.integrations.clone())
        .fallback(not_found)
        .layer(from_fn(layers));
    Ok(router)
}

async fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        axum::Json(serde_json::json!({"error": "not_found"})),
    )
        .into_response()
}

async fn layers(request: Request, next: Next) -> Response {
    let request_id = request
        .headers()
        .get(X_REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<RequestId>().ok())
        .unwrap_or_else(RequestId::new);
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map_or("(unmatched)", MatchedPath::as_str)
        .to_owned();
    let span = tracing::info_span!(
        "hooks_request",
        request_id = %request_id,
        method = %request.method(),
        route = %route,
    );
    let work = async {
        let guarded = wrapt_http::layers::guard_panics(next.run(request));
        match tokio::time::timeout(HOOKS_TIMEOUT, guarded).await {
            Ok(Ok(response)) => response,
            Ok(Err(_)) => {
                tracing::error!("a hooks handler panicked");
                failure(StatusCode::INTERNAL_SERVER_ERROR, "internal")
            }
            Err(_) => {
                tracing::warn!("a hooks request timed out");
                failure(StatusCode::SERVICE_UNAVAILABLE, "unavailable")
            }
        }
    }
    .instrument(span);
    let mut response = work.await;
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&request_id.to_string()) {
        headers.insert(X_REQUEST_ID, value);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

fn failure(status: StatusCode, error: &str) -> Response {
    (status, axum::Json(serde_json::json!({"error": error}))).into_response()
}
