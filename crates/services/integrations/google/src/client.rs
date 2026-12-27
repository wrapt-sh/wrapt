//! The HTTP client and the error mapping shared by every Google call (SV3b D8 "Errors").
//!
//! `reqwest` without redirects, 10 s to connect and 30 s in total, `User-Agent:
//! wrapt-integrations`. Every call is admitted by the [`CallGate`] and its outcome recorded.
//! Tokens never appear in an error, a log line or a `Debug` output.

use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, Method};
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::meet::ByteStream;
use wrapt_integrations_api::sdk::{
    CallGate, CallOutcome, ConnectorError, TokenSource, parse_retry_after,
};

/// The sent `User-Agent`: never a person's name or address.
pub const USER_AGENT: &str = "wrapt-integrations";
/// The gate key of the OAuth, token and `userinfo` calls.
pub const KEY_OAUTH: &str = "google:oauth";
/// Calls a minute on [`KEY_OAUTH`].
pub const PER_MINUTE_OAUTH: u32 = 600;
/// The gate key of the Calendar API.
pub const KEY_CALENDAR: &str = "google:calendar";
/// Calls a minute on [`KEY_CALENDAR`].
pub const PER_MINUTE_CALENDAR: u32 = 1200;
/// The gate key of the Meet REST API.
pub const KEY_MEET: &str = "google:meet";
/// Calls a minute on [`KEY_MEET`].
pub const PER_MINUTE_MEET: u32 = 300;
/// The gate key of the Drive API.
pub const KEY_DRIVE: &str = "google:drive";
/// Calls a minute on [`KEY_DRIVE`].
pub const PER_MINUTE_DRIVE: u32 = 600;
/// The gate key of the Gmail API (sending); the mail path appends the user: `google:gmail:<user>`.
pub const KEY_GMAIL: &str = "google:gmail";
/// Sends a minute, per user, on [`KEY_GMAIL`].
pub const PER_MINUTE_GMAIL: u32 = 60;
/// The start of the error text of a request that failed in transit: it may or may not have
/// reached Google.
pub const TRANSPORT_FAILED: &str = "request failed";
/// The start of the error text of an answer that could not be read to its end.
pub const READ_FAILED: &str = "reading the response failed";
/// The `code` of the permanent error for a Gmail `403 insufficientPermissions`.
pub const INSUFFICIENT_PERMISSIONS: &str = "insufficient_permissions";
/// A download that receives nothing for this long fails (there is no total timeout).
const DOWNLOAD_IDLE: Duration = Duration::from_secs(60);
/// Used when Google limits us without saying for how long.
const DEFAULT_WAIT: Duration = Duration::from_secs(30);

/// Which Google surface a call goes to; it decides the gate key and how a refusal is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// The token and revocation endpoints (errors are OAuth error objects).
    Oauth,
    /// `userinfo` (account data; a `403` is not a calendar problem).
    Account,
    /// The Calendar API (a `403` is a rate limit or lost calendar access).
    Calendar,
    /// The Meet REST API (a `403` is a rate limit or a missing scope; neither is a lost grant).
    Meet,
    /// The Drive API (a `403` is a rate limit or a file the person cannot read).
    Drive,
    /// The Gmail API, sending only (a `403` is a rate limit, or `insufficientPermissions` when
    /// `gmail.send` is no longer granted).
    Gmail,
}

impl Surface {
    /// The gate key.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Oauth | Self::Account => KEY_OAUTH,
            Self::Calendar => KEY_CALENDAR,
            Self::Meet => KEY_MEET,
            Self::Drive => KEY_DRIVE,
            Self::Gmail => KEY_GMAIL,
        }
    }

    /// The calls a minute admitted.
    #[must_use]
    pub const fn per_minute(self) -> u32 {
        match self {
            Self::Oauth | Self::Account => PER_MINUTE_OAUTH,
            Self::Calendar => PER_MINUTE_CALENDAR,
            Self::Meet => PER_MINUTE_MEET,
            Self::Drive => PER_MINUTE_DRIVE,
            Self::Gmail => PER_MINUTE_GMAIL,
        }
    }
}

/// A successful (2xx) answer.
#[derive(Debug)]
pub struct Reply {
    /// The status.
    pub status: u16,
    /// The headers.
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
}

/// What every call needs besides its request: the gate and the time (for `Retry-After` dates).
#[derive(Clone, Copy)]
pub struct Via<'a> {
    /// The rate limit and breaker in front of Google.
    pub gate: &'a dyn CallGate,
    /// The time.
    pub now: Timestamp,
}

/// The HTTP client; cheap to clone.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    /// For file bodies: no total timeout, an idle timeout per read.
    download: reqwest::Client,
}

impl Client {
    /// A client, or `None` when the TLS stack cannot start.
    #[must_use]
    pub fn new() -> Option<Self> {
        // The workspace's reqwest has no TLS provider of its own; keep one installed earlier.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .ok()?;
        let download = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(DOWNLOAD_IDLE)
            .build()
            .ok()?;
        Some(Self { http, download })
    }

    /// The underlying client (for the `oauth2` transport).
    #[must_use]
    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// `base` with `segments` appended (each percent-encoded) and `query`.
    #[must_use]
    pub fn url(base: &Url, segments: &[&str], query: &[(&str, String)]) -> Url {
        let mut url = base.clone();
        url.set_query(None);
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

    /// POSTs `form` to `url` through the gate (no bearer token).
    ///
    /// # Errors
    /// See [`classify`]; the gate's refusal as it is.
    pub async fn post_form(
        &self,
        via: Via<'_>,
        surface: Surface,
        url: Url,
        form: &[(&str, &str)],
    ) -> Result<Reply, ConnectorError> {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form)
            .finish();
        let request = self
            .http
            .request(Method::POST, url)
            .header(http::header::ACCEPT, "application/json")
            .header(
                http::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(body);
        self.send(via, surface, request).await
    }

    /// Sends one request with `token` as the bearer through the gate.
    ///
    /// # Errors
    /// See [`classify`]; the gate's refusal as it is.
    pub async fn bearer(
        &self,
        via: Via<'_>,
        surface: Surface,
        method: Method,
        url: Url,
        token: &SecretString,
        json_body: Option<&Value>,
    ) -> Result<Reply, ConnectorError> {
        let mut request = self
            .http
            .request(method, url)
            .header(
                http::header::AUTHORIZATION,
                format!("Bearer {}", token.expose_secret()),
            )
            .header(http::header::ACCEPT, "application/json");
        if let Some(body) = json_body {
            request = request
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(serde_json::to_vec(body).unwrap_or_default());
        }
        self.send(via, surface, request).await
    }

    /// Sends one request with the connection's access token. A `401` marks the token rejected
    /// and the request is retried once with a fresh token; a second `401` marks that token
    /// rejected too and answers [`ConnectorError::Unauthorized`].
    ///
    /// # Errors
    /// See [`classify`]; the token source's and the gate's errors as they are.
    pub async fn with_tokens(
        &self,
        tokens: &dyn TokenSource,
        via: Via<'_>,
        surface: Surface,
        method: Method,
        url: &Url,
        json_body: Option<&Value>,
    ) -> Result<Reply, ConnectorError> {
        let mut attempt = 0;
        loop {
            let token = tokens.access_token().await?;
            let result = self
                .bearer(via, surface, method.clone(), url.clone(), &token, json_body)
                .await;
            if matches!(result, Err(ConnectorError::Unauthorized)) {
                tokens.rejected(&token).await;
                if attempt == 0 {
                    attempt += 1;
                    continue;
                }
            }
            return result;
        }
    }

    /// Streams the body of `url` with the connection's access token (a file download): the
    /// answer is classified from its status and headers, and a success hands back the body as a
    /// stream that is never held in memory. A `401` marks the token rejected and the request is
    /// retried once, before the body starts. A failure in the middle of the body is an
    /// `io::Error` item, after which the stream ends. The gate sees the call as made when the
    /// headers arrive.
    ///
    /// # Errors
    /// See [`classify`]; the token source's and the gate's errors as they are.
    pub async fn download(
        &self,
        tokens: &dyn TokenSource,
        via: Via<'_>,
        surface: Surface,
        url: &Url,
    ) -> Result<ByteStream, ConnectorError> {
        let Via { gate, now } = via;
        let mut attempt = 0;
        loop {
            let token = tokens.access_token().await?;
            gate.admit(surface.key(), surface.per_minute()).await?;
            let sent = self
                .download
                .get(url.clone())
                .header(
                    http::header::AUTHORIZATION,
                    format!("Bearer {}", token.expose_secret()),
                )
                .send()
                .await;
            let response = match sent {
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
            if !(200..300).contains(&status) {
                let headers = response.headers().clone();
                // An error body is small; read it to classify.
                let body = response.bytes().await.unwrap_or_default();
                let error = classify(surface, status, &headers, &body, now);
                gate.record(outcome_of(error.as_ref())).await;
                let error = error.unwrap_or_else(|| ConnectorError::Permanent {
                    code: format!("http_{status}"),
                    message: String::new(),
                });
                if matches!(error, ConnectorError::Unauthorized) {
                    tokens.rejected(&token).await;
                    if attempt == 0 {
                        attempt += 1;
                        continue;
                    }
                }
                return Err(error);
            }
            gate.record(CallOutcome::Ok).await;
            let stream = futures_util::stream::unfold(Some(response), |state| async move {
                let mut response = state?;
                match response.chunk().await {
                    Ok(Some(chunk)) => Some((Ok(chunk), Some(response))),
                    Ok(None) => None,
                    Err(error) => Some((
                        Err(std::io::Error::other(format!(
                            "reading the download failed: {}",
                            error.without_url()
                        ))),
                        None,
                    )),
                }
            });
            return Ok(futures_util::StreamExt::boxed(stream));
        }
    }

    /// Admits the call, sends it, reads the body, records the outcome and maps the answer.
    async fn send(
        &self,
        via: Via<'_>,
        surface: Surface,
        request: reqwest::RequestBuilder,
    ) -> Result<Reply, ConnectorError> {
        let Via { gate, now } = via;
        gate.admit(surface.key(), surface.per_minute()).await?;
        let response = match request.send().await {
            Ok(r) => r,
            Err(error) => {
                gate.record(CallOutcome::Failure).await;
                return Err(ConnectorError::Transient(format!(
                    "{TRANSPORT_FAILED}: {}",
                    error.without_url()
                )));
            }
        };
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let body = match response.bytes().await {
            Ok(b) => b,
            Err(error) => {
                gate.record(CallOutcome::Failure).await;
                return Err(ConnectorError::Transient(format!(
                    "{READ_FAILED}: {}",
                    error.without_url()
                )));
            }
        };
        let error = classify(surface, status, &headers, &body, now);
        gate.record(outcome_of(error.as_ref())).await;
        match error {
            None => Ok(Reply {
                status,
                headers,
                body,
            }),
            Some(error) => Err(error),
        }
    }
}

/// What the gate records for an answer: the provider being up is not a failure.
#[must_use]
pub fn outcome_of(error: Option<&ConnectorError>) -> CallOutcome {
    match error {
        None => CallOutcome::Ok,
        Some(ConnectorError::RateLimited { retry_after }) => CallOutcome::RateLimited {
            retry_after: *retry_after,
        },
        Some(ConnectorError::Transient(_)) => CallOutcome::Failure,
        // The provider is up and answered.
        Some(_) => CallOutcome::Ok,
    }
}

/// The `Retry-After` of an answer, else 30 seconds.
#[must_use]
pub fn retry_after(headers: &HeaderMap, now: Timestamp) -> Duration {
    headers
        .get(http::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_retry_after(v, now))
        .unwrap_or(DEFAULT_WAIT)
}

/// Google's reasons for a `403` that means "slow down".
const RATE_REASONS: [&str; 4] = [
    "rateLimitExceeded",
    "userRateLimitExceeded",
    "quotaExceeded",
    "dailyLimitExceeded",
];

/// Maps an answer: `None` for 2xx, else the error (D8 "Errors"):
/// `429` and rate-limit `403`s are [`RateLimited`](ConnectorError::RateLimited); `5xx` is
/// [`Transient`](ConnectorError::Transient); on the OAuth endpoints `invalid_grant` is
/// [`InvalidGrant`](ConnectorError::InvalidGrant) and `invalid_client` or `unauthorized_client`
/// is `Permanent { code: "client_rejected" }`; on the API `401` is
/// [`Unauthorized`](ConnectorError::Unauthorized), a calendar `403` is
/// `InvalidGrant("calendar_access_lost")`, `404` is [`NotFound`](ConnectorError::NotFound) and
/// other refusals are `Permanent { code: "http_<status>" }` (a `410` is `http_410`).
#[must_use]
pub fn classify(
    surface: Surface,
    status: u16,
    headers: &HeaderMap,
    body: &[u8],
    now: Timestamp,
) -> Option<ConnectorError> {
    if (200..300).contains(&status) {
        return None;
    }
    if status == 429 {
        return Some(ConnectorError::RateLimited {
            retry_after: retry_after(headers, now),
        });
    }
    if status >= 500 {
        return Some(ConnectorError::Transient(format!(
            "Google answered {status}"
        )));
    }
    let json: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let permanent = |code: String| ConnectorError::Permanent {
        code,
        message: String::new(),
    };
    Some(match surface {
        Surface::Oauth => match json.get("error").and_then(Value::as_str) {
            Some("invalid_grant") => ConnectorError::InvalidGrant("invalid_grant".to_owned()),
            Some("invalid_client" | "unauthorized_client") => {
                permanent("client_rejected".to_owned())
            }
            // Revoking a token that is already gone.
            Some("invalid_token") => permanent("invalid_token".to_owned()),
            _ => permanent(format!("http_{status}")),
        },
        Surface::Account | Surface::Calendar | Surface::Meet | Surface::Drive | Surface::Gmail => {
            if status == 403 && reasons(&json).any(|r| RATE_REASONS.contains(&r)) {
                return Some(ConnectorError::RateLimited {
                    retry_after: retry_after(headers, now),
                });
            }
            if status == 403 && surface == Surface::Gmail && scope_insufficient(&json) {
                return Some(permanent(INSUFFICIENT_PERMISSIONS.to_owned()));
            }
            match status {
                401 => ConnectorError::Unauthorized,
                403 if surface == Surface::Calendar => {
                    ConnectorError::InvalidGrant("calendar_access_lost".to_owned())
                }
                404 => ConnectorError::NotFound,
                _ => permanent(format!("http_{status}")),
            }
        }
    })
}

/// The `reason`s of a Calendar API error body.
fn reasons(body: &Value) -> impl Iterator<Item = &str> {
    body.pointer("/error/errors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| e.get("reason").and_then(Value::as_str))
}

/// Whether a Gmail `403` body says the token lacks the scope: the legacy reason
/// `insufficientPermissions`, or the newer `ACCESS_TOKEN_SCOPE_INSUFFICIENT` detail.
fn scope_insufficient(body: &Value) -> bool {
    reasons(body).any(|r| r == "insufficientPermissions")
        || body
            .pointer("/error/details")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|d| d.get("reason").and_then(Value::as_str))
            .any(|r| r == "ACCESS_TOKEN_SCOPE_INSUFFICIENT")
}
