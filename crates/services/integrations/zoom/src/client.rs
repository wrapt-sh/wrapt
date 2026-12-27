//! The thin REST client: `reqwest` without redirects for the API (the download client follows
//! them under a rule), a bearer token from the connection's [`TokenSource`], every call admitted
//! and reported through the [`CallGate`], and Zoom's answers mapped to [`ConnectorError`]s.
//!
//! * `429` is [`RateLimited`](ConnectorError::RateLimited) with `Retry-After` (else 5 s).
//! * `401` reports the token as rejected, retries once with a fresh [`TokenSource`] token, then
//!   [`InvalidGrant`](ConnectorError::InvalidGrant). A `403` (a scope the app lacks) is
//!   `Permanent` and never touches the token.
//! * `5xx`, timeouts and connection errors are [`Transient`](ConnectorError::Transient).
//! * `404`, and any `4xx` with Zoom's error code 3001 (no such meeting), are
//!   [`NotFound`](ConnectorError::NotFound).
//! * Any other `4xx` is `Permanent` with code `http_<status>`.
//! * A body of an unexpected shape is `Permanent` with code `bad_response`.
//!
//! Tokens, the client secret and download URLs are never stored, printed or put in an error.

use std::fmt;
use std::time::Duration;

use bytes::Bytes;
use http::HeaderMap;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use url::Url;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::ByteStream;
use wrapt_integrations_api::sdk::{
    CallGate, CallOutcome, ConnCtx, ConnectorError, TokenSource, parse_retry_after,
};

use crate::config::validate_base_url;
use crate::model::{ErrorBody, RecordingsPage, TokenReply, UsersPage, WireMeeting};

/// The sent `User-Agent`: never a person's name or address.
pub const USER_AGENT: &str = "wrapt-integrations";
/// The limiter key of the Zoom API (one app, one bucket).
pub const GATE_KEY: &str = "zoom:api";
/// Calls a minute (the design limit; Zoom's own limits are per endpoint class).
pub const PER_MINUTE: u32 = 600;
/// The limiter key of the token endpoint.
pub const OAUTH_GATE_KEY: &str = "zoom:oauth";
/// Token requests a minute.
pub const OAUTH_PER_MINUTE: u32 = 30;
/// The page size asked of every listing (Zoom's maximum).
pub const PAGE_SIZE: u32 = 300;
/// A download that receives nothing for this long fails (there is no total timeout).
pub const DOWNLOAD_IDLE: Duration = Duration::from_secs(60);
const DOWNLOAD_CONNECT: Duration = Duration::from_secs(10);
const MAX_REDIRECTS: usize = 5;
/// Used when Zoom limits us without saying for how long.
const DEFAULT_WAIT: Duration = Duration::from_secs(5);
/// The code of the `Permanent` error for a refused redirect.
pub const REDIRECT_REFUSED: &str = "redirect_refused";

/// A successful (2xx) answer.
#[derive(Debug)]
pub struct Reply {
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

/// How one call is addressed, admitted and authenticated.
#[derive(Clone, Copy)]
pub struct Via<'a> {
    /// The API's base URL (from server configuration).
    pub base: &'a Url,
    /// The rate limit and breaker in front of Zoom.
    pub gate: &'a dyn CallGate,
    /// The access token, minted on demand.
    pub tokens: &'a dyn TokenSource,
    /// The time, for `Retry-After` dates.
    pub now: Timestamp,
}

impl<'a> Via<'a> {
    /// The call setup of a connection's context.
    #[must_use]
    pub fn of(base: &'a Url, conn: &'a ConnCtx) -> Self {
        Self {
            base,
            gate: &*conn.gate,
            tokens: &*conn.tokens,
            now: conn.now,
        }
    }
}

impl fmt::Debug for Via<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Via")
            .field("base", &self.base.as_str())
            .finish_non_exhaustive()
    }
}

/// A minted access token.
#[derive(Clone)]
pub struct Minted {
    /// The token.
    pub token: SecretString,
    /// When it expires.
    pub expires_at: Timestamp,
    /// The scopes Zoom granted.
    pub scopes: Vec<String>,
}

impl fmt::Debug for Minted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Minted")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// The percent-encoding of a UUID for a path segment: Zoom needs a UUID that starts with `/` or
/// contains `//` encoded twice (the URL layer encodes once more); any other UUID once.
#[must_use]
pub fn encode_uuid(uuid: &str) -> String {
    if uuid.starts_with('/') || uuid.contains("//") {
        let mut out = String::with_capacity(uuid.len() * 3);
        for b in uuid.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                out.push(char::from(b));
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    } else {
        uuid.to_owned()
    }
}

/// The HTTP client.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    download: reqwest::Client,
}

fn redirect_rule(attempt: reqwest::redirect::Attempt<'_>) -> reqwest::redirect::Action {
    if attempt.previous().len() >= MAX_REDIRECTS {
        return attempt.error("too many redirects");
    }
    // Only to `https` (or loopback `http`, for the fake). Following is safe for the token:
    // `reqwest` drops `Authorization` when a redirect changes host or port.
    if validate_base_url(attempt.url()).is_ok() {
        attempt.follow()
    } else {
        attempt.stop()
    }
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
            .redirect(reqwest::redirect::Policy::custom(redirect_rule))
            .connect_timeout(DOWNLOAD_CONNECT)
            .read_timeout(DOWNLOAD_IDLE)
            .build()
            .ok()?;
        Some(Self { http, download })
    }

    /// `base` with `segments` appended (each percent-encoded) and `query`.
    #[must_use]
    pub fn url(base: &Url, segments: &[&str], query: &[(&str, String)]) -> Url {
        let mut url = base.clone();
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

    /// `GET /v2/users?status=active`: one page of active users.
    ///
    /// # Errors
    /// See the module documentation.
    pub async fn list_users(
        &self,
        via: &Via<'_>,
        page_token: Option<&str>,
    ) -> Result<UsersPage, ConnectorError> {
        let mut query = vec![
            ("status", "active".to_owned()),
            ("page_size", PAGE_SIZE.to_string()),
        ];
        if let Some(t) = page_token {
            query.push(("next_page_token", t.to_owned()));
        }
        self.get(via, Self::url(via.base, &["v2", "users"], &query))
            .await?
            .json()
    }

    /// `GET /v2/users/{user}/recordings?from&to`: one page of meeting instances with files.
    ///
    /// # Errors
    /// See the module documentation.
    pub async fn list_recordings(
        &self,
        via: &Via<'_>,
        user: &str,
        from: &str,
        to: &str,
        page_token: Option<&str>,
    ) -> Result<RecordingsPage, ConnectorError> {
        let mut query = vec![
            ("from", from.to_owned()),
            ("to", to.to_owned()),
            ("page_size", PAGE_SIZE.to_string()),
        ];
        if let Some(t) = page_token {
            query.push(("next_page_token", t.to_owned()));
        }
        let url = Self::url(via.base, &["v2", "users", user, "recordings"], &query);
        self.get(via, url).await?.json()
    }

    /// `GET /v2/meetings/{uuid}/recordings`: one instance with its files.
    ///
    /// # Errors
    /// See the module documentation; a missing recording is `NotFound`.
    pub async fn meeting_recordings(
        &self,
        via: &Via<'_>,
        uuid: &str,
    ) -> Result<WireMeeting, ConnectorError> {
        let segment = encode_uuid(uuid);
        let url = Self::url(via.base, &["v2", "meetings", &segment, "recordings"], &[]);
        self.get(via, url).await?.json()
    }

    /// `GET /v2/meetings/{id}`: whether the meeting exists in the account.
    ///
    /// # Errors
    /// See the module documentation; a meeting the account does not have is `NotFound`.
    pub async fn meeting_exists(&self, via: &Via<'_>, id: i64) -> Result<(), ConnectorError> {
        let url = Self::url(via.base, &["v2", "meetings", &id.to_string()], &[]);
        self.get(via, url).await.map(|_| ())
    }

    /// GETs `url` through the gate with the bearer token; after a `401` retries once with the next
    /// token the [`TokenSource`] offers.
    async fn get(&self, via: &Via<'_>, url: Url) -> Result<Reply, ConnectorError> {
        let mut attempt = 0;
        loop {
            let token = via.tokens.access_token().await?;
            match self.get_once(via, url.clone(), token.expose_secret()).await {
                Err(ConnectorError::Unauthorized) => {
                    via.tokens.rejected(&token).await;
                    attempt += 1;
                    if attempt >= 2 {
                        return Err(ConnectorError::InvalidGrant(
                            "Zoom rejected the access token".to_owned(),
                        ));
                    }
                }
                other => return other,
            }
        }
    }

    async fn get_once(
        &self,
        via: &Via<'_>,
        url: Url,
        bearer: &str,
    ) -> Result<Reply, ConnectorError> {
        let Via { gate, now, .. } = *via;
        gate.admit(GATE_KEY, PER_MINUTE).await?;
        let request = self
            .http
            .get(url)
            .header(http::header::AUTHORIZATION, format!("Bearer {bearer}"))
            .header(http::header::ACCEPT, "application/json");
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
            return Ok(Reply { body: bytes });
        }
        let error = classify(status, &headers, &bytes, now);
        gate.record(outcome_of(&error)).await;
        Err(error)
    }

    /// Streams the body of `url` (a recording file's download URL) with the bearer token: the
    /// answer is classified from its status and headers, and a success hands back the body as a
    /// stream that is never held in memory. Redirects are followed only to `https` hosts (and
    /// loopback `http`); `reqwest` drops the `Authorization` header when a redirect changes host
    /// or port. A `401` marks the token rejected and the request is retried once, before the body
    /// starts. A failure in the middle of the body is an `io::Error` item, after which the stream
    /// ends. The gate sees the call as made when the headers arrive.
    ///
    /// # Errors
    /// See the module documentation; a refused redirect is `Permanent` with code
    /// [`REDIRECT_REFUSED`].
    pub async fn download(&self, via: &Via<'_>, url: &Url) -> Result<ByteStream, ConnectorError> {
        let Via {
            gate, now, tokens, ..
        } = *via;
        let mut attempt = 0;
        loop {
            let token = tokens.access_token().await?;
            gate.admit(GATE_KEY, PER_MINUTE).await?;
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
                let error = if (300..400).contains(&status) {
                    ConnectorError::Permanent {
                        code: REDIRECT_REFUSED.to_owned(),
                        message: "the download redirected somewhere not allowed".to_owned(),
                    }
                } else {
                    classify(status, &headers, &body, now)
                };
                gate.record(outcome_of(&error)).await;
                if matches!(error, ConnectorError::Unauthorized) {
                    tokens.rejected(&token).await;
                    if attempt == 0 {
                        attempt += 1;
                        continue;
                    }
                    return Err(ConnectorError::InvalidGrant(
                        "Zoom rejected the access token".to_owned(),
                    ));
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

    /// Mints an access token with the `account_credentials` grant: `POST
    /// {oauth}/oauth/token?grant_type=account_credentials&account_id=<id>` with HTTP Basic
    /// `client_id:client_secret`.
    ///
    /// # Errors
    /// `InvalidGrant` when Zoom refuses the app (`401`, or `invalid_client` and similar);
    /// `RateLimited`, `Transient` and `Permanent` otherwise.
    pub async fn mint(
        &self,
        gate: &dyn CallGate,
        now: Timestamp,
        oauth_url: &Url,
        account_id: &str,
        client_id: &str,
        client_secret: &SecretString,
    ) -> Result<Minted, ConnectorError> {
        gate.admit(OAUTH_GATE_KEY, OAUTH_PER_MINUTE).await?;
        let url = Self::url(
            oauth_url,
            &["oauth", "token"],
            &[
                ("grant_type", "account_credentials".to_owned()),
                ("account_id", account_id.to_owned()),
            ],
        );
        let sent = self
            .http
            .post(url)
            .basic_auth(client_id, Some(client_secret.expose_secret()))
            .header(http::header::ACCEPT, "application/json")
            .send()
            .await;
        let response = match sent {
            Ok(r) => r,
            Err(error) => {
                gate.record(CallOutcome::Failure).await;
                return Err(ConnectorError::Transient(format!(
                    "the token request failed: {}",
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
                    "reading the token response failed: {}",
                    error.without_url()
                )));
            }
        };
        if (200..300).contains(&status) {
            gate.record(CallOutcome::Ok).await;
            let reply: TokenReply =
                serde_json::from_slice(&body).map_err(|_| ConnectorError::Permanent {
                    code: "bad_response".to_owned(),
                    message: "unexpected token response".to_owned(),
                })?;
            let ttl = reply.expires_in.filter(|s| *s > 0).unwrap_or(3600);
            return Ok(Minted {
                token: SecretString::from(reply.access_token),
                expires_at: Timestamp::from_jiff(
                    now.as_jiff() + jiff::SignedDuration::from_secs(ttl),
                ),
                scopes: reply
                    .scope
                    .unwrap_or_default()
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect(),
            });
        }
        if status == 429 {
            let retry_after = retry_after(&headers, now);
            gate.record(CallOutcome::RateLimited { retry_after }).await;
            return Err(ConnectorError::RateLimited { retry_after });
        }
        if status >= 500 {
            gate.record(CallOutcome::Failure).await;
            return Err(ConnectorError::Transient(format!(
                "the token endpoint answered {status}"
            )));
        }
        // The provider is up and answered.
        gate.record(CallOutcome::Ok).await;
        let reason = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_owned));
        let refused = status == 401
            || matches!(
                reason.as_deref(),
                Some(
                    "invalid_client" | "invalid_grant" | "invalid_request" | "unauthorized_client"
                )
            );
        Err(if refused {
            ConnectorError::InvalidGrant("zoom_app_rejected".to_owned())
        } else {
            ConnectorError::Permanent {
                code: format!("http_{status}"),
                message: String::new(),
            }
        })
    }
}

fn retry_after(headers: &HeaderMap, now: Timestamp) -> Duration {
    headers
        .get(http::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_retry_after(v, now))
        .unwrap_or(DEFAULT_WAIT)
}

fn outcome_of(error: &ConnectorError) -> CallOutcome {
    match error {
        ConnectorError::RateLimited { retry_after } => CallOutcome::RateLimited {
            retry_after: *retry_after,
        },
        ConnectorError::Transient(_) => CallOutcome::Failure,
        // The provider is up and answered: not a failure for the breaker.
        _ => CallOutcome::Ok,
    }
}

/// Maps a non-2xx answer.
fn classify(status: u16, headers: &HeaderMap, body: &[u8], now: Timestamp) -> ConnectorError {
    if status == 429 {
        return ConnectorError::RateLimited {
            retry_after: retry_after(headers, now),
        };
    }
    if status >= 500 {
        return ConnectorError::Transient(format!("Zoom answered {status}"));
    }
    let code = serde_json::from_slice::<ErrorBody>(body)
        .ok()
        .and_then(|b| b.code);
    match status {
        401 => ConnectorError::Unauthorized,
        404 => ConnectorError::NotFound,
        _ if code == Some(3001) => ConnectorError::NotFound,
        _ => ConnectorError::Permanent {
            code: format!("http_{status}"),
            message: code
                .map(|c| format!("Zoom error code {c}"))
                .unwrap_or_default(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_code_3001_is_not_found_whatever_the_status() {
        let now: Timestamp = "2026-10-28T10:00:00Z"
            .parse()
            .unwrap_or_else(|_| unreachable!());
        let body = br#"{"code":3001,"message":"Meeting does not exist: 1."}"#;
        for status in [400, 404] {
            assert_eq!(
                classify(status, &HeaderMap::new(), body, now),
                ConnectorError::NotFound
            );
        }
        assert!(matches!(
            classify(400, &HeaderMap::new(), br#"{"code":300}"#, now),
            ConnectorError::Permanent { .. }
        ));
        assert_eq!(
            classify(401, &HeaderMap::new(), b"", now),
            ConnectorError::Unauthorized
        );
        assert!(matches!(
            classify(403, &HeaderMap::new(), b"", now),
            ConnectorError::Permanent { code, .. } if code == "http_403"
        ));
    }

    #[test]
    fn uuids_are_encoded_once_or_twice() {
        assert_eq!(encode_uuid("abc+def=="), "abc+def==");
        assert_eq!(encode_uuid("/ab//c=="), "%2Fab%2F%2Fc%3D%3D");
        assert_eq!(
            encode_uuid("ab/c"),
            "ab/c",
            "the URL layer encodes this one once"
        );
    }
}
