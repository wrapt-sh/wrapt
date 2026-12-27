//! The moved server's upgrade route for runners that still dial it (OV4g, plan D5): the handler
//! the app mounts at `GET /api/internal/runner-link/v1`. Like the live route it answers `101`
//! and serves the link over the upgraded connection; here the connection goes to the
//! [`MovedAcceptor`], which only ever answers `moved`.

use axum::extract::Request;
use axum::http::header::{CONNECTION, UPGRADE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};

use super::moved::MovedAcceptor;

/// Hands an upgrade request to `acceptor`. A request without `Upgrade: wrapt-link` is told to
/// upgrade, as the live route does.
pub fn upgrade_to_acceptor(acceptor: MovedAcceptor, mut request: Request) -> Response {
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
            Ok(io) => {
                acceptor
                    .serve_upgraded(hyper_util::rt::TokioIo::new(io))
                    .await;
            }
            Err(error) => tracing::debug!(%error, "a runner link upgrade failed"),
        }
    });
    let mut response = StatusCode::SWITCHING_PROTOCOLS.into_response();
    let headers = response.headers_mut();
    headers.insert(UPGRADE, HeaderValue::from_static("wrapt-link"));
    headers.insert(CONNECTION, HeaderValue::from_static("upgrade"));
    response
}
