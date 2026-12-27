//! D12 private preview authentication and HTTP/1.1 over certificate-bound TCP streams.
mod cookies;
mod proxy;
mod touches;

use crate::GatewayState;
use axum::{
    body::Body,
    extract::Request,
    response::{IntoResponse, Response},
};
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use std::sync::Arc;
use uuid::Uuid;
use wrapt_console_api::{
    TicketKind,
    dto::{AccessCheck, Need},
    frames::ErrorCode,
    preview::{PreviewHost, sanitize_next},
};

pub(crate) struct Previews {
    cookies: cookies::Cookies,
    touches: touches::Touches,
}
impl Previews {
    pub(crate) fn new() -> Result<Self, String> {
        Ok(Self {
            cookies: cookies::Cookies::new()?,
            touches: touches::Touches::default(),
        })
    }
    pub(crate) fn start(
        &self,
        core: crate::core::CoreClient,
        stop: tokio_util::sync::CancellationToken,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(self.touches.clone().run(core, stop))
    }
}

pub(crate) async fn handle(
    state: Arc<GatewayState>,
    host: PreviewHost,
    request: Request,
) -> Response {
    let mut response = if request.uri().path() == "/__wrapt/auth" {
        callback(&state, &host, request).await
    } else {
        forward(&state, host, request).await
    };
    secure_headers(response.headers_mut());
    response
}

async fn callback(state: &GatewayState, host: &PreviewHost, request: Request) -> Response {
    if request.method() != Method::GET {
        return plain(StatusCode::METHOD_NOT_ALLOWED, "GET required\n");
    }
    let query = format!(
        "http://preview.wrapt.example/?{}",
        request.uri().query().unwrap_or_default()
    );
    let Ok(url) = reqwest::Url::parse(&query) else {
        return forbidden();
    };
    let mut ticket = None;
    let mut next = "/".into();
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "ticket" if ticket.is_none() => ticket = Some(value.into_owned()),
            "ticket" => return forbidden(),
            "next" => next = value.into_owned(),
            _ => {}
        }
    }
    let Some(ticket) = ticket else {
        return forbidden();
    };
    let Ok(ticket) = state.tickets.verify(&ticket, TicketKind::Preview).await else {
        return forbidden();
    };
    if ticket.claims.thr != host.thread_key || ticket.claims.port != Some(host.port) {
        return forbidden();
    }
    let Some(cookie) = state
        .previews
        .cookies
        .issue(ticket.sub, ticket.claims.hdl, host)
    else {
        return forbidden();
    };
    let secure = if state.settings.preview_scheme == "https" {
        "; Secure"
    } else {
        ""
    };
    let mut response = redirect(&sanitize_next(&next));
    if let Ok(value) = HeaderValue::from_str(&format!(
        "{}={cookie}; HttpOnly; SameSite=Lax; Path=/{secure}",
        cookies::NAME
    )) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    } else {
        return forbidden();
    }
    response
}

async fn forward(state: &GatewayState, host: PreviewHost, request: Request) -> Response {
    let session =
        cookie(request.headers()).and_then(|token| state.previews.cookies.verify(token, &host));
    let Some(session) = session else {
        let next = request
            .uri()
            .path_and_query()
            .map_or("/", http::uri::PathAndQuery::as_str);
        let encoded: String = reqwest::Url::parse("http://preview.wrapt.example/")
            .map(|mut u| {
                u.query_pairs_mut().append_pair("next", next);
                u.query().unwrap_or_default().to_owned()
            })
            .unwrap_or_default();
        // query_pairs uses form encoding; D5's redirect uses percent encoding for spaces.
        return redirect(&format!(
            "{}/api/v1/threads/{}/previews/{}/open?{}",
            state.settings.app_origin.trim_end_matches('/'),
            host.thread_key,
            host.port,
            encoded.replace('+', "%20")
        ));
    };
    let check = AccessCheck {
        id: Uuid::now_v7().to_string(),
        thread_key: host.thread_key.clone(),
        user_id: session.user,
        need: Need::View,
    };
    let connection = match state.connections.authorize_preview(check).await {
        Ok(connection) => connection,
        Err(code) => return denied(code),
    };
    proxy::forward(state, host, session, connection, request).await
}

fn cookie(headers: &HeaderMap) -> Option<&str> {
    let mut found = None;
    for value in headers.get_all(header::COOKIE) {
        for pair in value.to_str().ok()?.split(';') {
            let Some((name, value)) = pair.trim().split_once('=') else {
                continue;
            };
            if name.trim() == cookies::NAME {
                if found.is_some() {
                    return None;
                }
                found = Some(value.trim());
            }
        }
    }
    found
}

pub(super) fn strip_cookie(headers: &mut HeaderMap) {
    let kept: Vec<_> = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|value| value.split(';'))
        .map(str::trim)
        .filter(|pair| {
            !pair.is_empty()
                && pair
                    .split_once('=')
                    .is_none_or(|(name, _)| name.trim() != cookies::NAME)
        })
        .collect();
    let value = HeaderValue::from_str(&kept.join("; ")).ok();
    headers.remove(header::COOKIE);
    if let Some(value) = value.filter(|h| !h.is_empty()) {
        headers.insert(header::COOKIE, value);
    }
}

pub(super) fn secure_headers(headers: &mut HeaderMap) {
    for (name, value) in [
        ("cache-control", "no-store"),
        (
            "content-security-policy",
            "frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
        ),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
}
pub(super) fn strip_set_cookie(headers: &mut HeaderMap) {
    let kept: Vec<_> = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter(|value| {
            value
                .to_str()
                .ok()
                .and_then(|v| v.split_once('='))
                .is_none_or(|(name, _)| name.trim() != cookies::NAME)
        })
        .cloned()
        .collect();
    headers.remove(header::SET_COOKIE);
    for value in kept {
        headers.append(header::SET_COOKIE, value);
    }
}
fn redirect(location: &str) -> Response {
    let Ok(location) = HeaderValue::from_str(location) else {
        return forbidden();
    };
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::FOUND;
    response.headers_mut().insert(header::LOCATION, location);
    response
}
pub(super) fn denied(code: ErrorCode) -> Response {
    match code {
        ErrorCode::Forbidden => forbidden(),
        ErrorCode::ThreadSuspended => {
            plain(StatusCode::SERVICE_UNAVAILABLE, "thread not running\n")
        }
        _ => plain(StatusCode::BAD_GATEWAY, "preview unavailable\n"),
    }
}
fn forbidden() -> Response {
    plain(StatusCode::FORBIDDEN, "preview forbidden\n")
}
pub(super) fn plain(status: StatusCode, message: &'static str) -> Response {
    (status, message).into_response()
}
