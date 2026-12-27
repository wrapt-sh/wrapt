//! The injecting routes (AG3 plan D9): `mcp.<domain>` and the named credential
//! routes `<name>.<domain>` (OS7d-1: the route table comes from config). The sandbox is the
//! one that owns the connection's source address; whatever credential or sandbox header the
//! client sent is removed, the agent token (or the route's credential) is put on, and bodies stream
//! both ways, SSE included. The client never sees the token: it is added after the client's
//! request is read and the response is passed back untouched.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use http::header::{AUTHORIZATION, CONTENT_LENGTH, COOKIE, HOST, HeaderName, HeaderValue};
use http::{Request, Response, StatusCode};
use http_body::Body;
use hyper::body::Incoming;
use wrapt_egress_api::internal::Channel;

use crate::Ctx;
use crate::body::{Direction, RespBody, Tracked};
use crate::config::NamedRoute;
use crate::exchange::{Exchange, Meta};
use crate::http_util::{problem, problem_with, strip_hop_by_hop};
use crate::records::AccessExtras;
use crate::state::SandboxEntry;

const SANDBOX_HEADER: &str = "x-workplace-sandbox";

/// A matched route. Every credential route is recorded on the `credential` channel; the record's
/// host names the route.
#[derive(Clone, PartialEq, Eq)]
enum Route {
    Mcp,
    Named(NamedRoute),
}

impl Route {
    fn credential(&self) -> Option<&str> {
        match self {
            Self::Mcp => None,
            Self::Named(r) => Some(&r.credential),
        }
    }
}

/// Serves one request of an injecting connection.
pub async fn serve(
    ctx: Arc<Ctx>,
    peer: SocketAddr,
    req: Request<Incoming>,
) -> Result<Response<RespBody>, Infallible> {
    Ok(handle(&ctx, peer, req).await)
}

fn request_host(req: &Request<Incoming>) -> String {
    let raw = req
        .headers()
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| req.uri().authority().map(http::uri::Authority::as_str))
        .unwrap_or("");
    raw.rsplit_once(':')
        .filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit()))
        .map_or(raw, |(host, _)| host)
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

async fn handle(ctx: &Arc<Ctx>, peer: SocketAddr, req: Request<Incoming>) -> Response<RespBody> {
    let host = request_host(&req);
    let route = if host == ctx.settings.mcp_host() {
        Some(Route::Mcp)
    } else {
        ctx.settings
            .route_table()
            .into_iter()
            .find(|r| r.host == host)
            .map(Route::Named)
    };
    let port = ctx.settings.inject_listen.port();
    let channel = match route {
        Some(Route::Named(_)) => Channel::Credential,
        _ => Channel::Mcp,
    };
    let entry = match ctx.state.lookup(peer.ip()) {
        Ok(entry) => entry,
        Err(refusal) => {
            ctx.recorder
                .log_unattributed(channel.as_str(), &host, port, refusal.as_str());
            return problem(
                StatusCode::FORBIDDEN,
                refusal.as_str(),
                "this connection belongs to no sandbox",
            );
        }
    };
    let Some(route) = route else {
        return problem(StatusCode::NOT_FOUND, "unknown_host", "no such route");
    };
    if matches!(route, Route::Mcp) && req.uri().path() != "/mcp" {
        return problem(
            StatusCode::NOT_FOUND,
            "not_found",
            "only /mcp is served here",
        );
    }
    if route.credential().is_some_and(|id| !entry.grants(id)) {
        ctx.recorder.record(
            crate::deny_record(&entry, channel, &host, port, "integration_not_granted")
                .with_grant_id(ctx.state.grant_id(&entry.sandbox)),
            AccessExtras::default(),
        );
        return not_granted(&route);
    }
    let exchange = Exchange::open(
        ctx.state.tunnels(),
        &ctx.recorder,
        Meta {
            sandbox: entry.sandbox.clone(),
            subject: entry.subject.clone(),
            channel,
            host,
            port,
            grant_id: ctx.state.grant_id(&entry.sandbox),
        },
    );
    // Registered: a refresh that raced with the checks above must still win.
    let still_granted = ctx
        .state
        .entry(&entry.sandbox)
        .is_some_and(|now| route.credential().is_none_or(|id| now.grants(id)));
    if !still_granted {
        exchange.token().cancel();
        exchange.suppress_record();
        return not_granted(&route);
    }
    forward(ctx, &entry, route, req, exchange).await
}

fn not_granted(route: &Route) -> Response<RespBody> {
    let detail = match route {
        Route::Named(r) => format!("this sandbox may not use {}", r.credential),
        Route::Mcp => "this sandbox may not use this route".to_owned(),
    };
    problem(StatusCode::FORBIDDEN, "integration_not_granted", &detail)
}

/// `503 credential_not_connected`, with the id, for a credential route whose credential the
/// sandbox's session does not hold.
fn not_connected(exchange: &Exchange, route: &NamedRoute) -> Response<RespBody> {
    let code = "credential_not_connected";
    exchange.fail(code);
    problem_with(
        StatusCode::SERVICE_UNAVAILABLE,
        code,
        &format!("{} is not connected", route.credential),
        &serde_json::json!({"id": route.credential}),
    )
}

fn unavailable(exchange: &Exchange, code: &'static str, detail: &str) -> Response<RespBody> {
    exchange.fail(code);
    problem(StatusCode::SERVICE_UNAVAILABLE, code, detail)
}

async fn forward(
    ctx: &Arc<Ctx>,
    entry: &SandboxEntry,
    route: Route,
    req: Request<Incoming>,
    exchange: Arc<Exchange>,
) -> Response<RespBody> {
    let Some(session) = ctx.state.session(&entry.sandbox) else {
        return unavailable(
            &exchange,
            "sandbox_session_unavailable",
            "the sandbox has no valid session yet",
        );
    };
    let (secret, base) = match &route {
        Route::Mcp => (session.token.as_str(), ctx.settings.core_url.as_str()),
        Route::Named(named) => {
            let Some(token) = session.credential(&named.credential) else {
                return not_connected(&exchange, named);
            };
            (token, named.base_url.as_str())
        }
    };
    let Ok(mut bearer) = HeaderValue::from_str(&format!("Bearer {secret}")) else {
        return unavailable(
            &exchange,
            "sandbox_session_unavailable",
            "the sandbox has no valid session yet",
        );
    };
    bearer.set_sensitive(true);

    let (parts, body) = req.into_parts();
    let path_and_query = parts
        .uri
        .path_and_query()
        .map_or("/", http::uri::PathAndQuery::as_str);
    let url = format!("{}{path_and_query}", base.trim_end_matches('/'));

    let mut headers = parts.headers;
    strip_hop_by_hop(&mut headers);
    let forwarded: Vec<HeaderName> = headers
        .keys()
        .filter(|n| n.as_str().starts_with("x-forwarded-"))
        .cloned()
        .collect();
    for name in forwarded {
        headers.remove(name);
    }
    for name in [
        AUTHORIZATION,
        COOKIE,
        HOST,
        CONTENT_LENGTH,
        HeaderName::from_static("forwarded"),
        HeaderName::from_static(SANDBOX_HEADER),
        // The core reads the pre-rename name too (ADR-0113): a client must not forge it either.
        HeaderName::from_static("x-harness-sandbox"),
    ] {
        headers.remove(name);
    }
    headers.insert(AUTHORIZATION, bearer);
    if matches!(route, Route::Mcp) {
        match HeaderValue::from_str(&entry.sandbox) {
            Ok(v) => {
                headers.insert(HeaderName::from_static(SANDBOX_HEADER), v);
            }
            Err(_) => {
                return unavailable(&exchange, "sandbox_session_unavailable", "bad sandbox id");
            }
        }
    }

    let mut upstream = ctx.http.request(parts.method, url).headers(headers);
    if !body.is_end_stream() {
        upstream = upstream.body(reqwest::Body::wrap(Tracked::new(
            body,
            &exchange,
            Direction::Up,
        )));
    }
    let token = exchange.token().clone();
    let sent = tokio::select! {
        r = upstream.send() => r,
        () = token.cancelled() => {
            exchange.fail("policy_withdrawn");
            return problem(StatusCode::FORBIDDEN, "policy_withdrawn", "the permission was withdrawn");
        }
    };
    match sent {
        Ok(response) => {
            let response: Response<reqwest::Body> = response.into();
            let (mut parts, body) = response.into_parts();
            strip_hop_by_hop(&mut parts.headers);
            Response::from_parts(
                parts,
                Tracked::new(body, &exchange, Direction::Down).boxed(),
            )
        }
        Err(_) => {
            exchange.fail("upstream_unavailable");
            problem(
                StatusCode::BAD_GATEWAY,
                "upstream_unavailable",
                "the upstream did not answer",
            )
        }
    }
}
