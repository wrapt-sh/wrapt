//! The upgrade route (KR8 plan D16): `GET /api/v1/ws`.
//!
//! The handler answers `503` (with `Retry-After`) while draining or before the tailer is
//! ready and the broadcaster listens ([`Realtime::is_ready`]), checks the `Origin` (a
//! cross-site page must not open a socket with the user's cookie, ADR-0018), extracts the credentials the way KR7's authentication layer does
//! (without depending on it: this crate is below `wrapt-http`), upgrades, and only then
//! authenticates, so that a browser sees a close code (`4401`, `1013`) instead of an opaque
//! failed handshake. A connection then runs [`serve_connection`] over an adapter between
//! axum's socket and the crate's [`WsMessage`].

use axum::Router;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, State};
use axum::http::StatusCode;
use axum::http::header::RETRY_AFTER;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::future::{Ready, ready};
use futures_util::{SinkExt, StreamExt};
use wrapt_core::auth::{AuthError, Credentials};

use crate::handshake;
use crate::protocol::CloseCode;
use crate::transport::{TransportError, WsMessage};
use crate::{ActiveGuard, Realtime, WS_PATH};

/// The router of [`Realtime::router`].
pub(crate) fn router(realtime: Realtime) -> Router {
    Router::new()
        .route(WS_PATH, get(upgrade))
        .with_state(realtime)
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(RETRY_AFTER, "1")],
        "the realtime socket is not accepting connections; retry shortly",
    )
        .into_response()
}

async fn upgrade(State(realtime): State<Realtime>, mut parts: Parts) -> Response {
    if !realtime.accepting() {
        return unavailable();
    }
    let config = realtime.config();
    let credentials = match handshake::credentials(&parts, config) {
        Ok(credentials) => credentials,
        Err(status) => return status.into_response(),
    };
    let ws = match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        Ok(ws) => ws,
        Err(rejection) => return rejection.into_response(),
    };
    // Oversized frames must reach the connection, which answers them with `1008`; the socket's
    // own limit only bounds the memory one frame can take.
    let limit = config.limits.max_inbound_bytes.saturating_mul(2).max(1024);
    let guard = realtime.active_guard();
    ws.max_message_size(limit)
        .max_frame_size(limit)
        .on_upgrade(move |socket| run(realtime, socket, credentials, guard))
}

type Sink = futures_util::sink::With<
    futures_util::sink::SinkMapErr<
        futures_util::stream::SplitSink<WebSocket, Message>,
        fn(axum::Error) -> TransportError,
    >,
    Message,
    WsMessage,
    Ready<Result<Message, TransportError>>,
    fn(WsMessage) -> Ready<Result<Message, TransportError>>,
>;

// By value: it is used as `SinkMapErr`'s `fn(axum::Error) -> TransportError`.
#[allow(clippy::needless_pass_by_value)]
fn transport_error(error: axum::Error) -> TransportError {
    TransportError(error.to_string())
}

fn to_axum(message: WsMessage) -> Ready<Result<Message, TransportError>> {
    ready(Ok(match message {
        WsMessage::Text(text) => Message::Text(text.into()),
        WsMessage::Binary(bytes) => Message::Binary(bytes.into()),
        WsMessage::Ping(bytes) => Message::Ping(bytes.into()),
        WsMessage::Pong(bytes) => Message::Pong(bytes.into()),
        WsMessage::Close(frame) => Message::Close(frame.map(|(code, reason)| CloseFrame {
            code,
            reason: reason.into(),
        })),
    }))
}

fn from_axum(message: Result<Message, axum::Error>) -> Result<WsMessage, TransportError> {
    Ok(match message.map_err(transport_error)? {
        Message::Text(text) => WsMessage::Text(text.as_str().to_owned()),
        Message::Binary(bytes) => WsMessage::Binary(bytes.to_vec()),
        Message::Ping(bytes) => WsMessage::Ping(bytes.to_vec()),
        Message::Pong(bytes) => WsMessage::Pong(bytes.to_vec()),
        Message::Close(frame) => {
            WsMessage::Close(frame.map(|f| (f.code, f.reason.as_str().to_owned())))
        }
    })
}

async fn close_with(write: &mut Sink, code: CloseCode) {
    close_with_reason(write, code, code.name()).await;
}

async fn close_with_reason(write: &mut Sink, code: CloseCode, reason: &str) {
    let _ = write
        .send(WsMessage::Close(Some((code.code(), reason.to_owned()))))
        .await;
    let _ = write.close().await;
}

/// One upgraded socket, from authentication to the end of the connection.
async fn run(realtime: Realtime, socket: WebSocket, credentials: Credentials, _guard: ActiveGuard) {
    let (write, read) = socket.split();
    let mut write: Sink = write
        .sink_map_err(transport_error as fn(axum::Error) -> TransportError)
        .with(to_axum as fn(WsMessage) -> Ready<Result<Message, TransportError>>);
    let read = read.map(from_axum);
    let cx = realtime.connection_context();
    match cx.authenticator.authenticate(&credentials).await {
        Err(AuthError::Unauthenticated) => close_with(&mut write, CloseCode::AuthEnded).await,
        Err(AuthError::Unavailable) => close_with(&mut write, CloseCode::TryAgainLater).await,
        // The first-run gate (ADR-0109): the upgrade passes the HTTP gate, and the socket of a
        // person who has not finished onboarding is closed at once, before any frame.
        Ok(caller) if caller.principal.onboarding_pending => {
            close_with_reason(&mut write, CloseCode::AuthEnded, "onboarding_required").await;
        }
        Ok(_) if realtime.is_draining() => close_with(&mut write, CloseCode::Restart).await,
        Ok(caller) => {
            let end =
                crate::connection::serve_connection(cx, caller, credentials, read, write).await;
            tracing::debug!(?end, "realtime connection ended");
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::handshake::{authorization, origin_allowed, session_cookie};
    use axum::http::{HeaderMap, HeaderValue};
    use wrapt_core::auth::Authorization;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    #[test]
    fn origin_rules() {
        let app = "http://localhost:5173";
        assert!(origin_allowed(&headers(&[("origin", app)]), true, app));
        assert!(origin_allowed(
            &headers(&[("origin", "HTTP://LOCALHOST:5173")]),
            true,
            app
        ));
        assert!(!origin_allowed(&headers(&[]), true, app));
        assert!(origin_allowed(&headers(&[]), false, app));
        assert!(!origin_allowed(
            &headers(&[("origin", "https://evil.example")]),
            false,
            app
        ));
        assert!(!origin_allowed(
            &headers(&[("origin", app), ("origin", app)]),
            true,
            app
        ));
        assert!(!origin_allowed(&headers(&[("origin", "null")]), true, app));
    }

    #[test]
    fn credentials_are_extracted_like_the_http_layer_does() {
        let h = headers(&[("cookie", "a=1; wrapt_session=s1; b=2")]);
        assert_eq!(session_cookie(&h, "wrapt_session").as_deref(), Some("s1"));
        assert_eq!(session_cookie(&h, "other"), None);
        // The pre-rename twin of the name is read when the new one is absent (ADR-0113).
        let old = headers(&[("cookie", "harness_session=s0")]);
        assert_eq!(session_cookie(&old, "wrapt_session").as_deref(), Some("s0"));
        // The Workplace-generation name wins over the Harness one (ADR-0124, removed in WR3).
        let mid = headers(&[("cookie", "harness_session=s0; workplace_session=sw")]);
        assert_eq!(session_cookie(&mid, "wrapt_session").as_deref(), Some("sw"));
        let both = headers(&[("cookie", "harness_session=s0; wrapt_session=s1")]);
        assert_eq!(
            session_cookie(&both, "wrapt_session").as_deref(),
            Some("s1")
        );
        assert_eq!(
            session_cookie(&headers(&[("cookie", "wrapt_session=")]), "wrapt_session"),
            None
        );
        assert_eq!(authorization(&headers(&[])), None);
        assert_eq!(
            authorization(&headers(&[("authorization", "Bearer t1")])),
            Some(Authorization::Bearer("t1".to_owned()))
        );
        assert_eq!(
            authorization(&headers(&[
                ("authorization", "Bearer t1"),
                ("authorization", "Bearer t2")
            ])),
            Some(Authorization::Other)
        );
        assert_eq!(
            authorization(&headers(&[("authorization", "Basic abc")])),
            Some(Authorization::Other)
        );
    }
}
