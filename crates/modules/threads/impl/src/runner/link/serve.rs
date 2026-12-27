//! One `Control` or `ThreadCore` stream served in-process (RS2 D3).
//!
//! The stream is one HTTP/1.1 keep-alive connection served by the sandbox listener's own
//! application. HTTP/1.1 only, and no upgrades: an HTTP/2 prior-knowledge preface fails to parse
//! and closes the stream, and an `Upgrade` request is never switched. Before the application
//! sees a request it gets extensions the wire cannot forge: the listener's loopback peer
//! address, the [`LinkCaller`], the idempotency layer's `ClaimAdmission` (RS3 D1), and `wrapt_http::OffPath` when the method and path are not on the
//! stream kind's allow-list ([`super::allow`]), which the application's layers answer with the
//! standard `404` before authentication and routing.

use std::convert::Infallible;
use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, Response};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use tower::ServiceExt as _;
use wrapt_http::OffPath;
use wrapt_http::idempotency::ClaimAdmission;

use super::LinkCaller;
use super::allow::allowed;

/// Serves `io` until the peer closes it or the connection fails. `peer` is the address the
/// application sees as the client's.
pub(super) async fn serve_stream<IO>(
    io: IO,
    app: Router,
    caller: LinkCaller,
    admission: ClaimAdmission,
    peer: SocketAddr,
) where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = service_fn(move |request: Request<hyper::body::Incoming>| {
        let app = app.clone();
        let admission = admission.clone();
        async move {
            let mut request = request.map(Body::new);
            request.extensions_mut().insert(ConnectInfo(peer));
            request.extensions_mut().insert(caller);
            request.extensions_mut().insert(admission);
            if !allowed(caller.kind, request.method(), request.uri().path()) {
                request.extensions_mut().insert(OffPath);
            }
            let response: Result<Response<Body>, Infallible> = app.oneshot(request).await;
            response
        }
    });
    let connection = hyper::server::conn::http1::Builder::new()
        .keep_alive(true)
        .serve_connection(TokioIo::new(io), service);
    if let Err(error) = connection.await {
        tracing::debug!(%error, kind = ?caller.kind, "a runner link stream ended with an error");
    }
}
