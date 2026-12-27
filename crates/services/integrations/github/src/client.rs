//! The thin REST client (D14): `reqwest`, the GitHub headers, a configurable base URL, every
//! call admitted and reported through the [`CallGate`], and GitHub's answers mapped to
//! [`ConnectorError`]s (D10).

use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method};
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::sdk::{CallGate, CallOutcome, ConnectorError, parse_retry_after};

/// The sent `User-Agent`: never a person's name or address.
pub const USER_AGENT: &str = "wrapt-integrations";
/// Calls a minute per installation, under GitHub's 5,000 an hour (D10).
pub const PER_MINUTE: u32 = 80;
/// Used when GitHub limits us without saying for how long.
const DEFAULT_WAIT: Duration = Duration::from_secs(60);

/// The gate key of an installation.
#[must_use]
pub fn gate_key(installation_id: u64) -> String {
    format!("github:{installation_id}")
}

/// A successful (2xx) answer.
#[derive(Debug)]
pub struct Reply {
    /// The response headers.
    pub headers: HeaderMap,
    /// The raw body.
    pub body: Bytes,
}

impl Reply {
    /// The body as `T`.
    ///
    /// # Errors
    /// [`ConnectorError::Permanent`] with code `bad_response` for a body of another shape.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, ConnectorError> {
        serde_json::from_slice(&self.body).map_err(|e| ConnectorError::Permanent {
            code: "bad_response".to_owned(),
            message: format!("unexpected response body: {e}"),
        })
    }

    /// Whether the `Link` header names a next page.
    #[must_use]
    pub fn has_next(&self) -> bool {
        self.headers
            .get_all(http::header::LINK)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|v| v.contains("rel=\"next\""))
    }
}

/// How one call is admitted and authenticated.
#[derive(Clone, Copy)]
pub struct Via<'a> {
    /// The rate limit and breaker in front of GitHub.
    pub gate: &'a dyn CallGate,
    /// The limiter key ([`gate_key`]).
    pub key: &'a str,
    /// The bearer token: an App JWT or an installation token.
    pub bearer: &'a str,
    /// The time, for `Retry-After` dates and reset times.
    pub now: Timestamp,
}

/// The HTTP client of one GitHub API.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    base: Url,
}

impl Client {
    /// A client for `base_url`, or `None` when it is not an absolute http(s) URL or the TLS
    /// stack cannot start.
    #[must_use]
    pub fn new(base_url: &str) -> Option<Self> {
        let mut base = Url::parse(base_url).ok()?;
        if !matches!(base.scheme(), "http" | "https") || base.cannot_be_a_base() {
            return None;
        }
        base.set_query(None);
        base.set_fragment(None);
        // The workspace's reqwest has no TLS provider of its own; keep one installed earlier.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::ACCEPT,
            HeaderValue::from_static("application/vnd.github+json"),
        );
        headers.insert(
            "x-github-api-version",
            HeaderValue::from_static("2022-11-28"),
        );
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .ok()?;
        Some(Self { http, base })
    }

    /// The URL of `segments` (each percent-encoded) under the base URL with `query`.
    #[must_use]
    pub fn url(&self, segments: &[&str], query: &[(&str, String)]) -> Url {
        let mut url = self.base.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty();
            path.extend(segments);
        }
        if !query.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(query.iter().map(|(k, v)| (*k, v.as_str())));
        }
        url
    }

    /// Sends one request through `gate` on `key`, authenticated with `bearer`.
    ///
    /// # Errors
    /// Whatever the gate says; [`RateLimited`](ConnectorError::RateLimited) for 429 and
    /// exhausted limits; [`Transient`](ConnectorError::Transient) for 5xx, timeouts and
    /// connection errors; [`Unauthorized`](ConnectorError::Unauthorized) for 401;
    /// [`NotFound`](ConnectorError::NotFound) for 404; [`Permanent`](ConnectorError::Permanent)
    /// with code `unprocessable` for 422 and `http_<status>` for other refusals.
    pub async fn send(
        &self,
        via: &Via<'_>,
        method: Method,
        url: Url,
        body: Option<&Value>,
    ) -> Result<Reply, ConnectorError> {
        let Via {
            gate,
            key,
            bearer,
            now,
        } = *via;
        gate.admit(key, PER_MINUTE).await?;
        let mut request = self
            .http
            .request(method, url)
            .header(http::header::AUTHORIZATION, format!("Bearer {bearer}"));
        if let Some(body) = body {
            request = request
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        let response = match request.send().await {
            Ok(r) => r,
            Err(error) => {
                gate.record(CallOutcome::Failure).await;
                return Err(ConnectorError::Transient(format!(
                    "request failed: {}",
                    error.without_url()
                )));
            }
        };
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let bytes = match response.bytes().await {
            Ok(b) => b,
            Err(error) => {
                gate.record(CallOutcome::Failure).await;
                return Err(ConnectorError::Transient(format!(
                    "reading the response failed: {}",
                    error.without_url()
                )));
            }
        };
        if (200..300).contains(&status) {
            gate.record(CallOutcome::Ok).await;
            return Ok(Reply {
                headers,
                body: bytes,
            });
        }
        if let Some(retry_after) = rate_limit(status, &headers, &bytes, now) {
            gate.record(CallOutcome::RateLimited { retry_after }).await;
            return Err(ConnectorError::RateLimited { retry_after });
        }
        if status >= 500 {
            gate.record(CallOutcome::Failure).await;
            return Err(ConnectorError::Transient(format!(
                "GitHub answered {status}"
            )));
        }
        // The provider is up and answered: not a failure for the breaker.
        gate.record(CallOutcome::Ok).await;
        Err(match status {
            401 => ConnectorError::Unauthorized,
            404 => ConnectorError::NotFound,
            422 => ConnectorError::Permanent {
                code: "unprocessable".to_owned(),
                message: message_of(&bytes),
            },
            _ => ConnectorError::Permanent {
                code: format!("http_{status}"),
                message: message_of(&bytes),
            },
        })
    }
}

/// How long GitHub asks us to wait, when the answer is a rate limit (D10): 429, or 403 with
/// `Retry-After`, an exhausted `x-ratelimit-remaining`, or a rate-limit message.
pub(crate) fn rate_limit(
    status: u16,
    headers: &HeaderMap,
    body: &[u8],
    now: Timestamp,
) -> Option<Duration> {
    let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let retry_after = text("retry-after").and_then(|v| parse_retry_after(v, now));
    let exhausted = text("x-ratelimit-remaining").is_some_and(|v| v.trim() == "0");
    let limited_message = String::from_utf8_lossy(body)
        .to_ascii_lowercase()
        .contains("rate limit");
    let is_limit =
        status == 429 || (status == 403 && (retry_after.is_some() || exhausted || limited_message));
    if !is_limit {
        return None;
    }
    if let Some(wait) = retry_after {
        return Some(wait);
    }
    let reset = text("x-ratelimit-reset")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .map(|at| at - now.as_jiff().as_second())
        .and_then(|secs| u64::try_from(secs).ok());
    Some(reset.map_or(DEFAULT_WAIT, |s| Duration::from_secs(s.max(1))))
}

/// GitHub's `message`, cut short, for logs and operators.
fn message_of(body: &[u8]) -> String {
    let message = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("message").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();
    message.chars().take(200).collect()
}
