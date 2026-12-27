//! The forward proxy (AG3 plan D2, D11): CONNECT to port 443 and absolute-form HTTP to port 80,
//! for the sandbox that owns the connection's source address, under that sandbox's effective
//! policy, through resolve-then-dial with the address guard.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use http::header::HOST;
use http::{Method, Request, Response, StatusCode, Uri};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use wrapt_egress_api::internal::Channel;
use wrapt_egress_api::{Decision, DenyReason};

use crate::body::{Counted, Direction, RespBody, Tracked};
use crate::dial::{DialError, dial};
use crate::exchange::{Exchange, Meta};
use crate::http_util::{empty, strip_hop_by_hop, text};
use crate::records::AccessExtras;
use crate::state::SandboxEntry;
use crate::{Ctx, deny_record};

/// The port CONNECT tunnels may use.
const CONNECT_PORT: u16 = 443;
/// The port forwarded plain-HTTP requests may use.
const HTTP_PORT: u16 = 80;

/// Serves one proxy connection.
pub async fn serve(
    ctx: Arc<Ctx>,
    peer: SocketAddr,
    req: Request<Incoming>,
) -> Result<Response<RespBody>, Infallible> {
    Ok(handle(&ctx, peer, req).await)
}

async fn handle(ctx: &Arc<Ctx>, peer: SocketAddr, req: Request<Incoming>) -> Response<RespBody> {
    let is_connect = req.method() == Method::CONNECT;
    let channel = if is_connect {
        Channel::Connect
    } else {
        Channel::Http
    };
    let Some((host, port)) = target(&req, is_connect) else {
        return text(
            StatusCode::BAD_REQUEST,
            "wrapt-egress: send an absolute-form request or CONNECT host:port\n".into(),
        );
    };
    let entry = match ctx.state.lookup(peer.ip()) {
        Ok(entry) => entry,
        Err(refusal) => {
            ctx.recorder
                .log_unattributed(channel.as_str(), &host, port, refusal.as_str());
            return forbidden(&host, refusal.as_str());
        }
    };
    if !is_connect && let Some(bad) = check_host_header(&req, &host, port) {
        return bad;
    }
    let wanted = if is_connect { CONNECT_PORT } else { HTTP_PORT };
    let decision = match entry.policy.connect(&host, port) {
        Decision::Allow(_) if port != wanted => Decision::Deny(DenyReason::PortNotAllowed),
        d => d,
    };
    if let Decision::Deny(reason) = decision {
        return deny(ctx, &entry, channel, &host, port, reason.as_str());
    }
    let meta = Meta {
        sandbox: entry.sandbox.clone(),
        subject: entry.subject.clone(),
        channel,
        host: host.clone(),
        port,
        grant_id: ctx.state.grant_id(&entry.sandbox),
    };
    let exchange = Exchange::open(ctx.state.tunnels(), &ctx.recorder, meta);
    // Registered: ask the current snapshot once more, so a refresh that raced with the decision
    // above cannot leave a permitted-then-withdrawn exchange running.
    match ctx.state.entry(&entry.sandbox) {
        Some(now) if now.policy.connect(&host, port).is_allow() => {}
        _ => {
            exchange.suppress_record();
            return deny(ctx, &entry, channel, &host, port, "policy_withdrawn");
        }
    }
    let dialled = dial(
        ctx.resolver.as_ref(),
        &ctx.guard,
        &host,
        port,
        ctx.settings.connect_timeout(),
    )
    .await;
    let (stream, addr) = match dialled {
        Ok(ok) => ok,
        Err(DialError::Denied(reason)) => {
            // Never connected: not an exchange but a denial, recorded as one.
            exchange.suppress_record();
            return deny(ctx, &entry, channel, &host, port, reason.as_str());
        }
        Err(DialError::Unreachable) => {
            exchange.fail("upstream_unreachable");
            return text(
                StatusCode::BAD_GATEWAY,
                format!("wrapt-egress: {host} is unreachable\n"),
            );
        }
    };
    exchange.set_upstream(addr);
    if is_connect {
        tunnel(req, stream, exchange)
    } else {
        forward(req, stream, exchange).await
    }
}

fn tunnel(
    req: Request<Incoming>,
    upstream: tokio::net::TcpStream,
    exchange: Arc<Exchange>,
) -> Response<RespBody> {
    let upgrade = hyper::upgrade::on(req);
    tokio::spawn(async move {
        let Ok(upgraded) = upgrade.await else { return };
        let mut client = Counted::new(TokioIo::new(upgraded), &exchange, true);
        let mut remote = Counted::new(upstream, &exchange, false);
        let _ = tokio::io::copy_bidirectional(&mut client, &mut remote).await;
    });
    Response::new(empty())
}

async fn forward(
    req: Request<Incoming>,
    stream: tokio::net::TcpStream,
    exchange: Arc<Exchange>,
) -> Response<RespBody> {
    let (mut parts, body) = req.into_parts();
    let path = parts
        .uri
        .path_and_query()
        .map_or("/", http::uri::PathAndQuery::as_str)
        .to_owned();
    let Ok(uri) = path.parse::<Uri>() else {
        return text(
            StatusCode::BAD_REQUEST,
            "wrapt-egress: bad request target\n".into(),
        );
    };
    parts.uri = uri;
    strip_hop_by_hop(&mut parts.headers);
    parts.headers.insert(
        http::header::CONNECTION,
        http::HeaderValue::from_static("close"),
    );
    let request = Request::from_parts(parts, Tracked::new(body, &exchange, Direction::Up));
    let Ok((mut sender, conn)) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await
    else {
        exchange.fail("upstream_unreachable");
        return text(
            StatusCode::BAD_GATEWAY,
            "wrapt-egress: upstream handshake failed\n".into(),
        );
    };
    let token = exchange.token().clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = conn => {}
            () = token.cancelled() => {}
        }
    });
    let token = exchange.token().clone();
    let sent = tokio::select! {
        r = sender.send_request(request) => r,
        () = token.cancelled() => {
            return forbidden("", "policy_withdrawn");
        }
    };
    match sent {
        Ok(response) => {
            let (mut parts, body) = response.into_parts();
            strip_hop_by_hop(&mut parts.headers);
            Response::from_parts(
                parts,
                Tracked::new(body, &exchange, Direction::Down).boxed(),
            )
        }
        Err(_) => {
            exchange.fail("upstream_unreachable");
            text(
                StatusCode::BAD_GATEWAY,
                "wrapt-egress: upstream request failed\n".into(),
            )
        }
    }
}

/// The `(host, port)` the request names, or `None` when the request is not proxy-shaped.
fn target(req: &Request<Incoming>, is_connect: bool) -> Option<(String, u16)> {
    let uri = req.uri();
    if is_connect {
        let authority = uri.authority()?;
        return Some((authority.host().to_owned(), authority.port_u16()?));
    }
    if uri.scheme_str() != Some("http") {
        return None;
    }
    let authority = uri.authority()?;
    Some((
        authority.host().to_owned(),
        authority.port_u16().unwrap_or(HTTP_PORT),
    ))
}

/// `Host` must name the request-target's host (and port, when it gives one); `400` otherwise.
fn check_host_header(req: &Request<Incoming>, host: &str, port: u16) -> Option<Response<RespBody>> {
    let value = req.headers().get(HOST).and_then(|v| v.to_str().ok());
    let matches = value.is_some_and(|v| {
        v.parse::<http::uri::Authority>().is_ok_and(|a| {
            a.host().eq_ignore_ascii_case(host) && a.port_u16().unwrap_or(HTTP_PORT) == port
        })
    });
    (!matches).then(|| {
        text(
            StatusCode::BAD_REQUEST,
            "wrapt-egress: Host does not match the request target\n".into(),
        )
    })
}

fn forbidden(host: &str, reason: &str) -> Response<RespBody> {
    let mut response = text(
        StatusCode::FORBIDDEN,
        format!("wrapt-egress: {host} is not allowed ({reason})\n"),
    );
    // A refused client has nothing more to say on this connection.
    response.headers_mut().insert(
        http::header::CONNECTION,
        http::HeaderValue::from_static("close"),
    );
    response
}

fn deny(
    ctx: &Ctx,
    entry: &SandboxEntry,
    channel: Channel,
    host: &str,
    port: u16,
    reason: &str,
) -> Response<RespBody> {
    ctx.recorder.record(
        deny_record(entry, channel, host, port, reason)
            .with_grant_id(ctx.state.grant_id(&entry.sandbox)),
        AccessExtras::default(),
    );
    forbidden(host, reason)
}
