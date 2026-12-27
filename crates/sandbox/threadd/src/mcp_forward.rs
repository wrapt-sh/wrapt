//! Loopback-only Wrapt MCP transport. Only this process supplies the rotating bearer;
//! request/response bodies and credentials are never logged. SSE remains a streaming body.

use std::{net::SocketAddr, path::PathBuf, time::Duration};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::Response,
    routing::any,
};
use secrecy::{ExposeSecret, SecretString};
use tokio::{net::TcpListener, sync::watch};

use crate::{Error, credentials};

// Allow-lists. Every `mcp-*` header also passes in both directions: the 2026-07-28 stateless
// envelope carries `Mcp-Method` and `Mcp-Name` besides `MCP-Protocol-Version` and `Mcp-Session-Id`
// (crates/services/mcp/impl), and later protocol revisions add more. Credentials, cookies and
// proxy headers never pass.
const REQUEST_HEADERS: [&str; 6] = [
    "content-type",
    "accept",
    "last-event-id",
    "user-agent",
    "traceparent",
    "tracestate",
];
const RESPONSE_HEADERS: [&str; 2] = ["content-type", "cache-control"];

fn allowed(name: &header::HeaderName, list: &[&str]) -> bool {
    let name = name.as_str();
    name.starts_with("mcp-") || list.contains(&name)
}

fn copy_allowed(from: &HeaderMap, list: &[&str]) -> HeaderMap {
    let mut to = HeaderMap::new();
    for (name, value) in from {
        if allowed(name, list) {
            to.append(name.clone(), value.clone());
        }
    }
    to
}
const MAX_BODY: usize = 4 * 1024 * 1024;

/// Check before starting any service. Port zero is supported for loopback integration tests.
///
/// # Errors
/// A non-loopback address is refused.
pub fn validate_listen(address: SocketAddr) -> Result<(), Error> {
    if !address.ip().is_loopback() {
        return Err(Error::Message("MCP listener must be loopback".into()));
    }
    Ok(())
}

#[derive(Clone)]
struct Forwarder {
    credentials: credentials::Handle,
    agent: crate::agent::Handle,
    environment: PathBuf,
    port: u16,
    client: reqwest::Client,
    refresh_timeout: Duration,
}

pub(crate) async fn run(
    address: SocketAddr,
    environment: PathBuf,
    credentials: credentials::Handle,
    agent: crate::agent::Handle,
    bound: watch::Sender<Option<SocketAddr>>,
    config: crate::agent::Config,
) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .user_agent("wrapt-threadd")
        .build();
    let Ok(client) = client else {
        tracing::warn!("MCP HTTP client could not be initialized");
        return;
    };
    loop {
        match TcpListener::bind(address).await {
            Ok(listener) => {
                let Ok(local) = listener.local_addr() else {
                    return;
                };
                let forwarder = Forwarder {
                    credentials: credentials.clone(),
                    agent: agent.clone(),
                    environment: environment.clone(),
                    port: local.port(),
                    client: client.clone(),
                    refresh_timeout: config.mcp_refresh_timeout,
                };
                let app = Router::new()
                    .route("/mcp", any(forward))
                    .with_state(forwarder);
                bound.send_replace(Some(local));
                if axum::serve(listener, app).await.is_err() {
                    tracing::warn!("MCP listener stopped; retrying");
                }
                bound.send_replace(None);
            }
            Err(_) => tracing::warn!("MCP loopback bind failed; retrying"),
        }
        tokio::time::sleep(config.mcp_bind_retry).await;
    }
}

async fn forward(State(f): State<Forwarder>, request: Request) -> Result<Response, StatusCode> {
    let (parts, body) = request.into_parts();
    if parts.headers.contains_key(header::ORIGIN) || !valid_host(&parts.headers, f.port) {
        return Err(StatusCode::FORBIDDEN);
    }
    let body = axum::body::to_bytes(body, MAX_BODY)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    let Some(token) = f.credentials.token().await else {
        f.credentials.request().await;
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    };
    // The sandbox key comes from the current binding, never from the client (development path,
    // ADR-0055: the egress tier is not in the thread path, so the daemon names its own sandbox).
    let sandbox = f
        .agent
        .binding()
        .and_then(|b| sandbox_header(&b.fields.sandbox))
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    // The environment may not have been applied yet at daemon startup. Re-read every request.
    let text = tokio::fs::read_to_string(&f.environment)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let url = text
        .lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(key, _)| *key == "WRAPT_MCP_URL")
        .map(|(_, value)| value)
        .next_back()
        .and_then(credentials::valid_url)
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let mut url = url;
    url.set_query(parts.uri.query());
    let mut response = f
        .send(&parts.method, &url, &parts.headers, &body, &token, &sandbox)
        .await?;
    if response.status() == StatusCode::UNAUTHORIZED {
        drop(response);
        let new_token = f
            .credentials
            .refresh_after_401(&token, f.refresh_timeout)
            .await
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        response = f
            .send(
                &parts.method,
                &url,
                &parts.headers,
                &body,
                &new_token,
                &sandbox,
            )
            .await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    let headers = copy_allowed(response.headers(), &RESPONSE_HEADERS);
    let status = response.status();
    let mut result = Response::new(Body::from_stream(response.bytes_stream()));
    *result.status_mut() = status;
    *result.headers_mut() = headers;
    Ok(result)
}

impl Forwarder {
    async fn send(
        &self,
        method: &Method,
        url: &reqwest::Url,
        incoming: &HeaderMap,
        body: &Bytes,
        token: &SecretString,
        sandbox: &HeaderValue,
    ) -> Result<reqwest::Response, StatusCode> {
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", token.expose_secret()))
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        auth.set_sensitive(true);
        let mut headers = copy_allowed(incoming, &REQUEST_HEADERS);
        headers.insert(header::AUTHORIZATION, auth);
        // `x-workplace-sandbox` is not in the allow-list, so a client's value is already gone.
        headers.insert("x-workplace-sandbox", sandbox.clone());
        self.client
            .request(method.clone(), url.clone())
            .headers(headers)
            .body(body.clone())
            .send()
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
    }
}

/// A sandbox key as a header value: 1-128 visible ASCII characters.
fn sandbox_header(key: &str) -> Option<HeaderValue> {
    (!key.is_empty() && key.len() <= 128 && key.bytes().all(|b| b.is_ascii_graphic()))
        .then(|| HeaderValue::from_str(key).ok())
        .flatten()
}

fn valid_host(headers: &HeaderMap, port: u16) -> bool {
    if headers.get_all(header::HOST).iter().count() != 1 {
        return false;
    }
    headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|host| {
            host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}")
        })
}

#[cfg(test)]
mod tests {
    use super::sandbox_header;

    #[test]
    fn sandbox_header_accepts_only_visible_ascii_of_1_to_128_characters() {
        assert_eq!(sandbox_header("th-12").unwrap(), "th-12");
        assert!(sandbox_header(&"a".repeat(128)).is_some());
        for bad in ["", "th 12", "th\n12", "th\u{e9}", &"a".repeat(129)] {
            assert!(sandbox_header(bad).is_none(), "{bad:?}");
        }
    }
}
