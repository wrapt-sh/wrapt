//! The Graph API client (read-only).
//!
//! * Only `GET` is ever sent; the scope is `ads_read`. The token travels in the `Authorization`
//!   header (the one exception is `debug_token`, whose `input_token` Graph takes as a parameter);
//!   it is read per attempt from the [`TokenSource`] and never stored, printed or put in an error.
//! * Every call is admitted and reported through the [`CallGate`].
//! * The API version is pinned in [`GRAPH_VERSION`] and nowhere else.
//! * A `paging.next` link is followed only on the base URL's own origin, so a response can never
//!   send the token elsewhere.
//! * Graph's errors are classified into [`ApiError`] (see [`classify`]): `190` is a dead token,
//!   `17`/`80000`/`80003`/`80004`/HTTP `429` and a usage header near 100% are throttling,
//!   `200`/`10`/HTTP `403` mean the account cannot be read, development-mode errors need setup,
//!   deprecated-version and parameter errors and bodies of an unexpected shape are schema errors.

use std::time::Duration;

use bytes::Bytes;
use http::HeaderMap;
use secrecy::ExposeSecret;
use serde_json::Value;
use url::Url;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::sdk::{
    CallGate, CallOutcome, ConnCtx, ConnectorError, TokenSource, parse_retry_after,
};

/// The Graph API version, pinned in one place (ADR-0064).
pub const GRAPH_VERSION: &str = "v26.0";
/// The default Graph base URL.
pub const DEFAULT_BASE_URL: &str = "https://graph.facebook.com";
/// The sent `User-Agent`: never a person's name or address.
pub const USER_AGENT: &str = "wrapt-integrations";
/// Calls a minute the gate admits per connection.
pub const PER_MINUTE: u32 = 120;
/// The usage percentage from which the connector stops calling for a while.
const USAGE_STOP: i64 = 95;
/// The delay when Graph throttles without saying for how long.
const DEFAULT_WAIT: Duration = Duration::from_secs(60);

/// Why a Graph call did not give data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    /// Graph error `190` (or HTTP 401): the token is expired or revoked.
    TokenInvalid,
    /// The app or account is throttled; try again after the delay.
    Throttled(Duration),
    /// The account cannot be read (codes `200`, `10`, HTTP 403): removed, or no access.
    Unavailable,
    /// The app or account needs a step at Meta (development mode, missing capability).
    NeedsSetup(String),
    /// The answer is not the shape this version has (deprecated version, bad parameter, a body
    /// that does not parse, a foreign paging link).
    Schema(String),
    /// Anything else, as a connector error (5xx, network, unexpected 4xx).
    Connector(ConnectorError),
}

impl From<ConnectorError> for ApiError {
    fn from(e: ConnectorError) -> Self {
        Self::Connector(e)
    }
}

impl From<ApiError> for ConnectorError {
    fn from(e: ApiError) -> Self {
        match e {
            ApiError::TokenInvalid => {
                Self::InvalidGrant("Meta rejected the access token".to_owned())
            }
            ApiError::Throttled(retry_after) => Self::RateLimited { retry_after },
            ApiError::Unavailable => Self::Permanent {
                code: "forbidden".to_owned(),
                message: "Meta refused access to the account".to_owned(),
            },
            ApiError::NeedsSetup(message) => Self::Permanent {
                code: "needs_setup".to_owned(),
                message,
            },
            ApiError::Schema(message) => Self::Permanent {
                code: "bad_response".to_owned(),
                message,
            },
            ApiError::Connector(e) => e,
        }
    }
}

/// How one run of calls is addressed, admitted and authenticated.
#[derive(Clone, Copy)]
pub struct Via<'a> {
    /// The Graph base URL.
    pub base: &'a Url,
    /// The rate limit and breaker in front of Graph.
    pub gate: &'a dyn CallGate,
    /// The access token, refreshed on demand.
    pub tokens: &'a dyn TokenSource,
    /// The time, for `Retry-After` dates.
    pub now: Timestamp,
    /// The limiter key (one per connection).
    pub gate_key: &'a str,
}

impl<'a> Via<'a> {
    /// The call setup of a connection's context.
    #[must_use]
    pub fn of(base: &'a Url, conn: &'a ConnCtx, gate_key: &'a str) -> Self {
        Self {
            base,
            gate: &*conn.gate,
            tokens: &*conn.tokens,
            now: conn.now,
            gate_key,
        }
    }
}

impl std::fmt::Debug for Via<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Via")
            .field("base", &self.base.as_str())
            .finish_non_exhaustive()
    }
}

/// The HTTP client.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
}

impl Client {
    /// A client, or `None` when the TLS stack cannot start.
    #[must_use]
    pub fn new() -> Option<Self> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .build()
            .ok()?;
        Some(Self { http })
    }

    /// A reader for one run of calls.
    #[must_use]
    pub fn reader<'a>(&'a self, via: Via<'a>) -> Reader<'a> {
        Reader {
            client: self,
            via,
            pending: None,
        }
    }
}

/// `base` + `/{GRAPH_VERSION}/{segments}` + `query`.
#[must_use]
pub fn url(base: &Url, segments: &[&str], query: &[(&str, String)]) -> Url {
    let mut url = base.clone();
    if let Ok(mut path) = url.path_segments_mut() {
        path.pop_if_empty();
        path.push(GRAPH_VERSION);
        path.extend(segments);
    }
    if !query.is_empty() {
        url.query_pairs_mut()
            .extend_pairs(query.iter().map(|(k, v)| (*k, v.as_str())));
    }
    url
}

/// Reads Graph for one run. When a response's usage header says the app is nearly out of budget,
/// the next call does not go out: it fails with [`ApiError::Throttled`] (the data already read
/// is still returned to its caller).
pub struct Reader<'a> {
    client: &'a Client,
    via: Via<'a>,
    pending: Option<Duration>,
}

impl std::fmt::Debug for Reader<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reader").finish_non_exhaustive()
    }
}

impl Reader<'_> {
    /// The base URL.
    #[must_use]
    pub fn base(&self) -> &Url {
        self.via.base
    }

    /// `GET url` as JSON.
    ///
    /// # Errors
    /// See [`ApiError`].
    pub async fn get(&mut self, url: Url) -> Result<Value, ApiError> {
        if let Some(wait) = self.pending {
            return Err(ApiError::Throttled(wait));
        }
        let token = self.via.tokens.access_token().await?;
        let result = self.get_once(url, token.expose_secret()).await;
        if matches!(result, Err(ApiError::TokenInvalid)) {
            self.via.tokens.rejected(&token).await;
        }
        result
    }

    /// `GET /debug_token`: when the access token expires (`None` for a token that does not), or
    /// [`ApiError::TokenInvalid`] when Graph says the token is no longer valid.
    ///
    /// # Errors
    /// See [`ApiError`].
    pub async fn token_expiry(&mut self) -> Result<Option<Timestamp>, ApiError> {
        let token = self.via.tokens.access_token().await?;
        let target = url(
            self.via.base,
            &["debug_token"],
            &[("input_token", token.expose_secret().to_owned())],
        );
        let body = self.get(target).await?;
        let data = body
            .get("data")
            .filter(|d| d.is_object())
            .ok_or_else(|| ApiError::Schema("debug_token has no data".to_owned()))?;
        if data.get("is_valid").and_then(Value::as_bool) == Some(false) {
            return Err(ApiError::TokenInvalid);
        }
        let expires = data.get("expires_at").and_then(Value::as_i64).unwrap_or(0);
        if expires <= 0 {
            return Ok(None);
        }
        Ok(jiff::Timestamp::from_second(expires)
            .ok()
            .map(Timestamp::from_jiff))
    }

    /// Follows `data` and `paging.next` from `first`, at most `max_pages` pages. Returns the
    /// rows and whether every page was read.
    ///
    /// # Errors
    /// See [`ApiError`]; a `paging.next` on another origin is a schema error.
    pub async fn pages(
        &mut self,
        first: Url,
        max_pages: usize,
    ) -> Result<(Vec<Value>, bool), ApiError> {
        let mut rows = Vec::new();
        let mut next = Some(first);
        let mut read = 0;
        while let Some(target) = next.take() {
            if read >= max_pages {
                return Ok((rows, false));
            }
            let body = self.get(target).await?;
            read += 1;
            let data = body
                .get("data")
                .and_then(Value::as_array)
                .ok_or_else(|| ApiError::Schema("the page has no data list".to_owned()))?;
            rows.extend(data.iter().cloned());
            next = match body.pointer("/paging/next").and_then(Value::as_str) {
                None => None,
                Some(link) => Some(self.same_origin(link)?),
            };
        }
        Ok((rows, true))
    }

    pub(crate) fn same_origin(&self, link: &str) -> Result<Url, ApiError> {
        let parsed = Url::parse(link)
            .map_err(|_| ApiError::Schema("a paging link is not a URL".to_owned()))?;
        let base = self.via.base;
        if parsed.scheme() == base.scheme()
            && parsed.host_str() == base.host_str()
            && parsed.port_or_known_default() == base.port_or_known_default()
        {
            Ok(parsed)
        } else {
            Err(ApiError::Schema(
                "a paging link points to another origin".to_owned(),
            ))
        }
    }

    async fn get_once(&mut self, url: Url, bearer: &str) -> Result<Value, ApiError> {
        let Via {
            gate,
            now,
            gate_key,
            ..
        } = self.via;
        gate.admit(gate_key, PER_MINUTE).await?;
        let request = self
            .client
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
                ))
                .into());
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
                ))
                .into());
            }
        };
        let usage = usage_wait(&headers);
        if (200..300).contains(&status) {
            gate.record(CallOutcome::Ok).await;
            self.pending = usage;
            return serde_json::from_slice(&bytes)
                .map_err(|_| ApiError::Schema("the response is not JSON".to_owned()));
        }
        if status == 429 {
            let retry_after = headers
                .get(http::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| parse_retry_after(v, now))
                .or(usage)
                .unwrap_or(DEFAULT_WAIT);
            gate.record(CallOutcome::RateLimited { retry_after }).await;
            return Err(ApiError::Throttled(retry_after));
        }
        if status >= 500 {
            gate.record(CallOutcome::Failure).await;
            return Err(ConnectorError::Transient(format!("Meta answered {status}")).into());
        }
        // The provider is up and answered: not a failure for the breaker.
        let error = classify(status, &bytes, usage);
        if let ApiError::Throttled(retry_after) = error {
            gate.record(CallOutcome::RateLimited { retry_after }).await;
        } else {
            gate.record(CallOutcome::Ok).await;
        }
        Err(error)
    }
}

/// The delay the `X-Business-Use-Case-Usage` header asks for, when any figure is at or above
/// [`USAGE_STOP`] percent (`estimated_time_to_regain_access` is in minutes; at least a minute).
fn usage_wait(headers: &HeaderMap) -> Option<Duration> {
    let value: Value =
        serde_json::from_str(headers.get("x-business-use-case-usage")?.to_str().ok()?).ok()?;
    let mut high = false;
    let mut minutes = 0_i64;
    for entry in value
        .as_object()?
        .values()
        .filter_map(Value::as_array)
        .flatten()
    {
        for key in ["call_count", "total_cputime", "total_time"] {
            if entry.get(key).and_then(Value::as_i64).unwrap_or(0) >= USAGE_STOP {
                high = true;
            }
        }
        minutes = minutes.max(
            entry
                .get("estimated_time_to_regain_access")
                .and_then(Value::as_i64)
                .unwrap_or(0),
        );
    }
    high.then(|| {
        Duration::from_secs(u64::try_from(minutes.saturating_mul(60)).unwrap_or(0))
            .max(DEFAULT_WAIT)
    })
}

/// Classifies a 4xx answer by Graph's `error.code`.
fn classify(status: u16, body: &Bytes, usage: Option<Duration>) -> ApiError {
    let parsed: Option<Value> = serde_json::from_slice(body).ok();
    let error = parsed.as_ref().and_then(|v| v.get("error"));
    let code = error.and_then(|e| e.get("code")).and_then(Value::as_i64);
    let subcode = error
        .and_then(|e| e.get("error_subcode"))
        .and_then(Value::as_i64);
    let message = error
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if status == 401 || code == Some(190) {
        return ApiError::TokenInvalid;
    }
    if matches!(code, Some(17 | 80000 | 80003 | 80004)) {
        return ApiError::Throttled(usage.unwrap_or(DEFAULT_WAIT));
    }
    if subcode == Some(1_885_183) || message.contains("development mode") {
        return ApiError::NeedsSetup(
            "the Meta app is in development mode: switch it to live mode and request ads_read"
                .to_owned(),
        );
    }
    if matches!(code, Some(200 | 10)) || status == 403 {
        return ApiError::Unavailable;
    }
    if matches!(code, Some(2635 | 2500 | 100)) {
        return ApiError::Schema(format!(
            "Meta rejected the request (code {})",
            code.unwrap_or_default()
        ));
    }
    ApiError::Connector(ConnectorError::Permanent {
        code: format!("http_{status}"),
        message: code.map_or_else(String::new, |c| format!("Meta error code {c}")),
    })
}
