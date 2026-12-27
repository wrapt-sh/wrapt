//! The Google Ads client (read-only).
//!
//! * Exactly three calls exist: `searchStream` (a POST that only reads, and only for a `SELECT`),
//!   `listAccessibleCustomers` (GET) and the OAuth token POST (in [`crate::oauth`]). There is no
//!   mutate, no `search`, no other method.
//! * The OAuth access token travels in the `Authorization` header; it comes from the refresh
//!   token the connection stores, is cached by [`TokenExchange`] and never stored, printed or put
//!   in an error. No `developer-token` header is sent (developer tokens were sunset, ADR-0108
//!   "CM6b"); `login-customer-id` is sent only when the caller names a manager.
//! * Every call is admitted and reported through the [`CallGate`].
//! * The API version is pinned in [`GOOGLE_ADS_VERSION`] and nowhere else.
//! * Errors are classified into [`ApiError`] (see [`classify`]); Google's free-text messages are
//!   never copied into an error.

use std::time::Duration;

use secrecy::ExposeSecret;
use serde_json::{Value, json};
use url::Url;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::sdk::{
    CallGate, CallOutcome, ConnCtx, ConnectorError, TokenSource, parse_retry_after,
};

use crate::oauth::TokenExchange;

/// The Google Ads API version, pinned in one place (ADR-0064, ADR-0108 "CM6b as built").
pub const GOOGLE_ADS_VERSION: &str = "v26";
/// The default API base URL.
pub const DEFAULT_API_BASE_URL: &str = "https://googleads.googleapis.com";
/// The default OAuth token endpoint.
pub const DEFAULT_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
/// The sent `User-Agent`: never a person's name or address.
pub const USER_AGENT: &str = "wrapt-integrations";
/// Calls a minute the gate admits per connection.
pub const PER_MINUTE: u32 = 120;
/// The delay when Google throttles without saying for how long.
const DEFAULT_WAIT: Duration = Duration::from_secs(60);
/// A quota delay beyond this is a daily bucket, not a burst.
const LONG_DELAY: Duration = Duration::from_secs(3600);

/// A client for the connector's own HTTP calls: no redirects, timeouts, a generic User-Agent.
pub(crate) fn build_http() -> Option<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .build()
        .ok()
}

/// Why a Google Ads call did not give data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    /// The refresh token or the access token is dead (HTTP 401, `invalid_grant`,
    /// `OAUTH_TOKEN_EXPIRED`/`_REVOKED`/`_INVALID`).
    TokenInvalid,
    /// Throttled; try again after the delay.
    Throttled(Duration),
    /// The account cannot be read (permission denied, not enabled, not found).
    Unavailable,
    /// The Cloud project or access level needs a step at Google (not approved for production,
    /// a daily operations quota).
    NeedsSetup(String),
    /// The answer is not the shape this version has (unsupported version, bad query, a body that
    /// does not parse).
    Schema(String),
    /// Anything else, as a connector error (5xx, network, unexpected 4xx).
    Connector(ConnectorError),
}

impl From<ConnectorError> for ApiError {
    fn from(e: ConnectorError) -> Self {
        match e {
            ConnectorError::InvalidGrant(_) => Self::TokenInvalid,
            other => Self::Connector(other),
        }
    }
}

impl From<ApiError> for ConnectorError {
    fn from(e: ApiError) -> Self {
        match e {
            ApiError::TokenInvalid => {
                Self::InvalidGrant("Google rejected the credentials".to_owned())
            }
            ApiError::Throttled(retry_after) => Self::RateLimited { retry_after },
            ApiError::Unavailable => Self::Permanent {
                code: "forbidden".to_owned(),
                message: "Google refused access to the account".to_owned(),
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
    /// The API base URL.
    pub base: &'a Url,
    /// The rate limit and breaker in front of Google.
    pub gate: &'a dyn CallGate,
    /// The connection's stored secret, the refresh token (an API-key token source hands it out).
    pub tokens: &'a dyn TokenSource,
    /// The time, for `Retry-After` dates and the token cache.
    pub now: Timestamp,
    /// The limiter key (one per connection); also names the access-token cache entry.
    pub gate_key: &'a str,
    /// The manager sent as `login-customer-id`, when the reads go through one.
    pub login_customer_id: Option<&'a str>,
}

impl<'a> Via<'a> {
    /// The call setup of a connection's context.
    #[must_use]
    pub fn of(
        base: &'a Url,
        conn: &'a ConnCtx,
        gate_key: &'a str,
        login_customer_id: Option<&'a str>,
    ) -> Self {
        Self {
            base,
            gate: &*conn.gate,
            tokens: &*conn.tokens,
            now: conn.now,
            gate_key,
            login_customer_id,
        }
    }
}

impl std::fmt::Debug for Via<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Via")
            .field("base", &self.base.as_str())
            .field("login_customer_id", &self.login_customer_id)
            .finish_non_exhaustive()
    }
}

/// The HTTP client.
#[derive(Debug)]
pub struct Client {
    http: reqwest::Client,
    exchange: TokenExchange,
}

impl Client {
    /// A client that authenticates through `exchange`, or `None` when the TLS stack cannot start.
    #[must_use]
    pub fn new(exchange: TokenExchange) -> Option<Self> {
        Some(Self {
            http: build_http()?,
            exchange,
        })
    }

    /// A reader for one run of calls.
    #[must_use]
    pub fn reader<'a>(&'a self, via: Via<'a>) -> Reader<'a> {
        Reader { client: self, via }
    }
}

/// `base` + `/{GOOGLE_ADS_VERSION}/{segments}`.
fn url(base: &Url, segments: &[&str]) -> Url {
    let mut url = base.clone();
    if let Ok(mut path) = url.path_segments_mut() {
        path.pop_if_empty();
        path.push(GOOGLE_ADS_VERSION);
        path.extend(segments);
    }
    url
}

/// Reads Google Ads for one run.
pub struct Reader<'a> {
    client: &'a Client,
    via: Via<'a>,
}

impl std::fmt::Debug for Reader<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reader")
            .field("via", &self.via)
            .finish_non_exhaustive()
    }
}

fn internal(message: &str) -> ApiError {
    ApiError::Connector(ConnectorError::Permanent {
        code: "internal".to_owned(),
        message: message.to_owned(),
    })
}

impl Reader<'_> {
    /// The base URL.
    #[must_use]
    pub fn base(&self) -> &Url {
        self.via.base
    }

    /// `GET customers:listAccessibleCustomers`: the ids (digits) of the accounts the token can
    /// reach directly. Managers' clients are not listed (read them with `customer_client`).
    ///
    /// # Errors
    /// See [`ApiError`].
    pub async fn list_accessible_customers(&mut self) -> Result<Vec<String>, ApiError> {
        let target = url(self.via.base, &["customers:listAccessibleCustomers"]);
        let body = self.send(reqwest::Method::GET, target, None).await?;
        let names = match body.get("resourceNames") {
            None | Some(Value::Null) => return Ok(Vec::new()),
            Some(Value::Array(names)) => names,
            Some(_) => return Err(ApiError::Schema("resourceNames is not a list".to_owned())),
        };
        names
            .iter()
            .map(|n| {
                n.as_str()
                    .and_then(|s| s.strip_prefix("customers/"))
                    .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
                    .map(str::to_owned)
                    .ok_or_else(|| {
                        ApiError::Schema("a resource name is not customers/<id>".to_owned())
                    })
            })
            .collect()
    }

    /// `POST customers/{customer}/googleAds:searchStream` with a GAQL `SELECT`: the result rows
    /// of every batch, in order. The whole body is parsed before anything is returned.
    ///
    /// # Errors
    /// See [`ApiError`]; a query that is not a `SELECT`, or a customer id that is not digits, is
    /// refused before any call.
    pub async fn search_stream(
        &mut self,
        customer_id: &str,
        query: &str,
    ) -> Result<Vec<Value>, ApiError> {
        if customer_id.is_empty() || !customer_id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(internal("the customer id must be digits"));
        }
        let starts = query
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("select"));
        if !starts || !query[6..].starts_with(|c: char| c.is_whitespace()) {
            return Err(internal("only a SELECT query is ever sent"));
        }
        let target = url(
            self.via.base,
            &["customers", customer_id, "googleAds:searchStream"],
        );
        let body = self
            .send(reqwest::Method::POST, target, Some(json!({"query": query})))
            .await?;
        let batches = body
            .as_array()
            .ok_or_else(|| ApiError::Schema("searchStream did not answer a list".to_owned()))?;
        let mut rows = Vec::new();
        for batch in batches {
            let batch = batch
                .as_object()
                .ok_or_else(|| ApiError::Schema("a batch is not an object".to_owned()))?;
            if batch.contains_key("error") {
                let status = batch
                    .get("error")
                    .and_then(|e| e.get("code"))
                    .and_then(Value::as_u64)
                    .and_then(|c| u16::try_from(c).ok())
                    .unwrap_or(400);
                let raw = serde_json::to_vec(&Value::Object(batch.clone())).unwrap_or_default();
                return Err(classify(status, &raw, None));
            }
            match batch.get("results") {
                None | Some(Value::Null) => {}
                Some(Value::Array(results)) => rows.extend(results.iter().cloned()),
                Some(_) => return Err(ApiError::Schema("results is not a list".to_owned())),
            }
        }
        Ok(rows)
    }

    /// One call with the access token; a 401 drops the cached token and retries once with a
    /// fresh exchange.
    async fn send(
        &mut self,
        method: reqwest::Method,
        target: Url,
        body: Option<Value>,
    ) -> Result<Value, ApiError> {
        let Via {
            gate,
            tokens,
            now,
            gate_key,
            ..
        } = self.via;
        let mut attempt = 0;
        let mut replaced = false;
        loop {
            let refresh = tokens.access_token().await?;
            let access = match self
                .client
                .exchange
                .access_token(gate_key, &refresh, gate, now)
                .await
            {
                Ok(access) => access,
                // The verdict is on the token that was exchanged. A reconnect may have stored a
                // replacement while the exchange was in flight: that one is not dead.
                Err(ConnectorError::InvalidGrant(detail)) => {
                    let current = tokens.access_token().await?;
                    if current.expose_secret() == refresh.expose_secret() {
                        return Err(ConnectorError::InvalidGrant(detail).into());
                    }
                    if replaced {
                        return Err(ConnectorError::Transient(
                            "the refresh token was replaced again during the exchange".to_owned(),
                        )
                        .into());
                    }
                    replaced = true;
                    continue;
                }
                Err(other) => return Err(other.into()),
            };
            let result = self
                .send_once(
                    method.clone(),
                    target.clone(),
                    body.as_ref(),
                    access.expose_secret(),
                )
                .await;
            if matches!(result, Err(ApiError::TokenInvalid)) {
                self.client.exchange.forget(gate_key);
                if attempt == 0 {
                    attempt += 1;
                    continue;
                }
            }
            return result;
        }
    }

    async fn send_once(
        &self,
        method: reqwest::Method,
        target: Url,
        body: Option<&Value>,
        bearer: &str,
    ) -> Result<Value, ApiError> {
        let Via {
            gate,
            now,
            gate_key,
            login_customer_id,
            ..
        } = self.via;
        gate.admit(gate_key, PER_MINUTE).await?;
        let mut request = self
            .client
            .http
            .request(method, target)
            .header(http::header::AUTHORIZATION, format!("Bearer {bearer}"))
            .header(http::header::ACCEPT, "application/json");
        if let Some(login) = login_customer_id {
            request = request.header("login-customer-id", login);
        }
        if let Some(body) = body {
            request = request
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(serde_json::to_vec(body).unwrap_or_default());
        }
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
        let retry_after = response
            .headers()
            .get(http::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| parse_retry_after(v, now));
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
        if (200..300).contains(&status) {
            gate.record(CallOutcome::Ok).await;
            return serde_json::from_slice(&bytes)
                .map_err(|_| ApiError::Schema("the response is not JSON".to_owned()));
        }
        if status >= 500 {
            gate.record(CallOutcome::Failure).await;
            return Err(ConnectorError::Transient(format!("Google answered {status}")).into());
        }
        // The provider is up and answered: not a failure for the breaker.
        let error = classify(status, &bytes, retry_after);
        if let ApiError::Throttled(retry_after) = error {
            gate.record(CallOutcome::RateLimited { retry_after }).await;
        } else {
            gate.record(CallOutcome::Ok).await;
        }
        Err(error)
    }
}

/// A Google duration (`"30s"`, `"1.5s"`) as a [`Duration`]. `None` for anything else.
#[must_use]
pub fn parse_retry_delay(text: &str) -> Option<Duration> {
    let number = text.strip_suffix('s')?;
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    let plain = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty() || !plain(whole) || !plain(fraction) {
        return None;
    }
    let secs: u64 = whole.parse().ok()?;
    let mut millis = 0_u32;
    for (i, digit) in fraction.bytes().take(3).enumerate() {
        millis += u32::from(digit - b'0') * 10_u32.pow(2 - u32::try_from(i).ok()?);
    }
    Some(Duration::new(secs, millis * 1_000_000))
}

/// What the error body says, without its free text.
#[derive(Default)]
struct Found {
    /// `(category, value)` pairs of every `errorCode`, such as `("authorizationError", "...")`.
    codes: Vec<(String, String)>,
    retry_delay: Option<Duration>,
    rate_name: String,
}

impl Found {
    fn has(&self, value: &str) -> bool {
        self.codes.iter().any(|(_, v)| v == value)
    }

    fn has_category(&self, category: &str) -> bool {
        self.codes.iter().any(|(c, _)| c == category)
    }

    fn first(&self) -> Option<&str> {
        self.codes.first().map(|(_, v)| v.as_str())
    }
}

fn walk(value: &Value, found: &mut Found) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                match (key.as_str(), inner) {
                    ("errorCode", Value::Object(codes)) => {
                        for (category, code) in codes {
                            if let Some(code) = code.as_str() {
                                found.codes.push((category.clone(), code.to_owned()));
                            }
                        }
                    }
                    ("retryDelay", Value::String(text)) => {
                        found.retry_delay = found.retry_delay.or_else(|| parse_retry_delay(text));
                    }
                    ("rateName", Value::String(text)) => {
                        found.rate_name = text.to_ascii_lowercase();
                    }
                    _ => walk(inner, found),
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|i| walk(i, found)),
        _ => {}
    }
}

/// Classifies a 4xx answer by Google's error codes (never by its message text, except to spot an
/// unsupported-version answer). `retry_after` is the `Retry-After` header, when any.
#[must_use]
pub fn classify(status: u16, body: &[u8], retry_after: Option<Duration>) -> ApiError {
    let parsed: Option<Value> = serde_json::from_slice(body).ok();
    let root = match &parsed {
        Some(Value::Array(items)) => items.first(),
        other => other.as_ref(),
    };
    let error = root.and_then(|v| v.get("error"));
    let mut found = Found::default();
    if let Some(error) = error {
        walk(error, &mut found);
    }
    let text_status = error
        .and_then(|e| e.get("status"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let message = error
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();

    if found.has("OAUTH_TOKEN_EXPIRED")
        || found.has("OAUTH_TOKEN_REVOKED")
        || found.has("OAUTH_TOKEN_INVALID")
    {
        return ApiError::TokenInvalid;
    }
    if found.has("CUSTOMER_NOT_FOUND")
        || found.has("USER_PERMISSION_DENIED")
        || found.has("CUSTOMER_NOT_ENABLED")
    {
        return ApiError::Unavailable;
    }
    if found.has("CLOUD_PROJECT_NOT_APPROVED_FOR_PRODUCTION") {
        return ApiError::NeedsSetup(
            "the Google Cloud project is not approved for production accounts: apply for a higher access level or use a test account".to_owned(),
        );
    }
    if found.has("ACTION_NOT_PERMITTED") {
        return ApiError::NeedsSetup(
            "the Google Cloud project may not read this account: check its API access level"
                .to_owned(),
        );
    }
    if status == 429 || found.has_category("quotaError") || text_status == "RESOURCE_EXHAUSTED" {
        let delay = found.retry_delay.or(retry_after).unwrap_or(DEFAULT_WAIT);
        let daily = ["explorer", "basic access", "per day", "daily"]
            .iter()
            .any(|w| found.rate_name.contains(w));
        if daily || delay > LONG_DELAY {
            return ApiError::NeedsSetup(
                "the Google Ads API daily quota is used up: apply for a higher access level or wait for the reset".to_owned(),
            );
        }
        return ApiError::Throttled(delay);
    }
    if status == 401 {
        return ApiError::TokenInvalid;
    }
    if status == 403 {
        return ApiError::Unavailable;
    }
    if status == 404
        || found.has_category("requestError")
        || found.has_category("queryError")
        || (status == 400
            && (message.contains("version")
                || message.contains("sunset")
                || message.contains("deprecated")))
    {
        return ApiError::Schema(format!(
            "Google rejected the request ({})",
            found.first().unwrap_or("not found")
        ));
    }
    ApiError::Connector(ConnectorError::Permanent {
        code: format!("http_{status}"),
        message: found
            .first()
            .map_or_else(String::new, |c| format!("Google error {c}")),
    })
}
