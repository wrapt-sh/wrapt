//! The LinkedIn Marketing API client (read-only) and the pure helpers around it.
//!
//! * Only `GET` is sent to the API (the token calls in [`crate::refresh`] and the introspection
//!   are `POST`s to the OAuth endpoints); the scopes are `r_ads_reporting` and `r_ads`. The token
//!   travels in the `Authorization` header, read per attempt from the [`TokenSource`], and is
//!   never stored, printed or put in an error.
//! * Every call is admitted and reported through the [`CallGate`].
//! * The API version is pinned in [`LINKEDIN_VERSION`] and nowhere else; every request also
//!   carries `X-Restli-Protocol-Version: 2.0.0`.
//! * Paging uses `pageToken` (`metadata.nextPageToken`), never a link, so a response can never
//!   send the token elsewhere. Rest.li arguments are written by hand (their parentheses and
//!   commas are structure, only the values inside are percent-encoded).
//! * A 401 calls [`TokenSource::rejected`], takes the token again (the core refreshes) and tries
//!   once more; only a second 401 (or a token that did not change after a refresh that worked)
//!   is [`ApiError::TokenInvalid`]. A refresh that failed for a transient reason is reported as
//!   that failure, never as a dead token.
//! * Errors are classified into [`ApiError`] (see [`classify`]) and never copy a response body.

use std::time::Duration;

use bytes::Bytes;
use http::HeaderMap;
use jiff::Span;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use url::Url;
use wrapt_core::time::{Date, Timestamp};
use wrapt_integrations_api::sdk::{
    CallGate, CallOutcome, ConnCtx, ConnectorError, TokenSource, parse_retry_after,
};

/// The `Linkedin-Version` header, pinned in one place (ADR-0064): `YYYYMM`, every version is
/// supported at least a year.
pub const LINKEDIN_VERSION: &str = "202611";
/// The `X-Restli-Protocol-Version` header.
pub const RESTLI_VERSION: &str = "2.0.0";
/// The sent `User-Agent`: never a person's name or address.
pub const USER_AGENT: &str = "wrapt-integrations";
/// Calls a minute the gate admits per connection.
pub const PER_MINUTE: u32 = 60;
/// The days of one `adAnalytics` read of daily rows.
pub const DAILY_CHUNK_DAYS: i64 = 31;
/// The most days of one reach read (`approximateMemberReach`, `ALL`).
pub const REACH_MAX_DAYS: i64 = 92;
/// How far back LinkedIn keeps daily data: a reach window must start no earlier than this many
/// days before today, so no month rounding applies.
pub const REACH_RETENTION_DAYS: i64 = 180;
/// The most elements an `adAnalytics` answer holds; a chunk that reaches it is not complete.
pub const ANALYTICS_CAP: usize = 15_000;
/// The delay when LinkedIn throttles without saying for how long.
const DEFAULT_WAIT: Duration = Duration::from_secs(60);

/// Why a LinkedIn call did not give data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiError {
    /// HTTP 401 for a fresh token, or the grant is gone: reconnect.
    TokenInvalid,
    /// Throttled (429) or temporarily unavailable (503); try again after the delay.
    Throttled(Duration),
    /// The account cannot be read (HTTP 403 or 404).
    Unavailable,
    /// The app or account needs a step at LinkedIn (a missing API product or permission).
    NeedsSetup(String),
    /// The answer is not the shape this version has (a version error, a bad request, a body that
    /// does not parse).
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
                Self::InvalidGrant("LinkedIn rejected the access token".to_owned())
            }
            ApiError::Throttled(retry_after) => Self::RateLimited { retry_after },
            ApiError::Unavailable => Self::Permanent {
                code: "forbidden".to_owned(),
                message: "LinkedIn refused access to the account".to_owned(),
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
    /// The rate limit and breaker in front of LinkedIn.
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

/// What a `POST` to an OAuth endpoint answered.
#[derive(Debug)]
pub struct FormAnswer {
    /// The HTTP status.
    pub status: u16,
    /// The body as JSON (`Null` when it is not JSON).
    pub body: Value,
    /// The delay `Retry-After` asks for.
    pub retry_after: Option<Duration>,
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
        Reader { client: self, via }
    }

    /// `POST` a form to an OAuth endpoint (the refresh grant, token introspection). The form
    /// holds secrets: it is never logged, and the answer's body is returned only as parsed JSON
    /// for the caller to read fields from.
    ///
    /// # Errors
    /// [`ConnectorError::Transient`] for a network failure or a 5xx; the gate's refusal.
    pub async fn post_form(
        &self,
        url: Url,
        form: &[(&str, &str)],
        gate: &dyn CallGate,
        gate_key: &str,
        now: Timestamp,
    ) -> Result<FormAnswer, ConnectorError> {
        gate.admit(gate_key, PER_MINUTE).await?;
        let body: String = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form.iter().copied())
            .finish();
        let response = match self
            .http
            .post(url)
            .header(
                http::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .header(http::header::ACCEPT, "application/json")
            .body(body)
            .send()
            .await
        {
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
                )));
            }
        };
        if status >= 500 {
            gate.record(CallOutcome::Failure).await;
            return Err(ConnectorError::Transient(format!(
                "LinkedIn answered {status}"
            )));
        }
        if status == 429 {
            let wait = retry_after.unwrap_or(DEFAULT_WAIT);
            gate.record(CallOutcome::RateLimited { retry_after: wait })
                .await;
            return Err(ConnectorError::RateLimited { retry_after: wait });
        }
        gate.record(CallOutcome::Ok).await;
        Ok(FormAnswer {
            status,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            retry_after,
        })
    }
}

/// Percent-encodes one Rest.li value: everything but the unreserved characters.
#[must_use]
pub fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A query string written by hand: `raw` values keep their Rest.li structure, `encoded` values
/// are percent-encoded.
#[derive(Debug, Clone, Default)]
pub struct Query(String);

impl Query {
    /// An empty query.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// `key=value`, the value written as is.
    #[must_use]
    pub fn raw(mut self, key: &str, value: &str) -> Self {
        if !self.0.is_empty() {
            self.0.push('&');
        }
        self.0.push_str(key);
        self.0.push('=');
        self.0.push_str(value);
        self
    }

    /// `key=value`, the value percent-encoded.
    #[must_use]
    pub fn encoded(self, key: &str, value: &str) -> Self {
        let value = encode(value);
        self.raw(key, &value)
    }

    /// The query string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// `base` + `/rest/{segments}` + `query`.
#[must_use]
pub fn rest_url(base: &Url, segments: &[&str], query: &Query) -> Url {
    let mut url = base.clone();
    if let Ok(mut path) = url.path_segments_mut() {
        path.pop_if_empty();
        path.push("rest");
        path.extend(segments);
    }
    if !query.0.is_empty() {
        url.set_query(Some(&query.0));
    }
    url
}

/// The Rest.li form of a date: `(year:2026,month:11,day:9)`.
#[must_use]
pub fn date_arg(date: Date) -> String {
    let d = date.as_jiff();
    format!("(year:{},month:{},day:{})", d.year(), d.month(), d.day())
}

/// The Rest.li form of a date range: `(start:(...),end:(...))`.
#[must_use]
pub fn date_range(from: Date, to: Date) -> String {
    format!("(start:{},end:{})", date_arg(from), date_arg(to))
}

/// `urn:li:sponsoredAccount:{id}`.
#[must_use]
pub fn account_urn(id: &str) -> String {
    format!("urn:li:sponsoredAccount:{id}")
}

/// `urn:li:sponsoredCampaign:{id}`.
#[must_use]
pub fn campaign_urn(id: &str) -> String {
    format!("urn:li:sponsoredCampaign:{id}")
}

/// The id of a `urn:li:sponsoredCampaign:{id}`, when it is one.
#[must_use]
pub fn campaign_id_of_urn(urn: &str) -> Option<&str> {
    urn.strip_prefix("urn:li:sponsoredCampaign:")
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

/// A text field of an element: a non-empty string, or a number written out (LinkedIn ids are
/// numbers).
#[must_use]
pub fn element_text(row: &Value, key: &str) -> Option<String> {
    match row.get(key)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// `date` plus `days`, or `None` outside the supported range.
fn add_days(date: Date, days: i64) -> Option<Date> {
    let moved = date.as_jiff().checked_add(Span::new().days(days)).ok()?;
    Date::from_jiff(moved).ok()
}

/// The reach window LinkedIn is asked for: the requested range when it is at most
/// [`REACH_MAX_DAYS`] long, else the latest [`REACH_MAX_DAYS`] days ending at `to`.
#[must_use]
pub fn clamp_reach(from: Date, to: Date) -> (Date, Date) {
    let span = from
        .as_jiff()
        .until(to.as_jiff())
        .map_or(0, |s| s.get_days());
    if i64::from(span) < REACH_MAX_DAYS {
        return (from, to);
    }
    (add_days(to, 1 - REACH_MAX_DAYS).unwrap_or(from), to)
}

/// Whether a reach window starting at `from` is inside LinkedIn's daily retention
/// ([`REACH_RETENTION_DAYS`] before `today`), so `ALL` never rounds it to month boundaries.
#[must_use]
pub fn reach_in_retention(from: Date, today: Date) -> bool {
    add_days(today, -REACH_RETENTION_DAYS).is_some_and(|floor| from >= floor)
}

/// A window split into runs of at most [`DAILY_CHUNK_DAYS`] days, in order, without gaps. Empty
/// when `to` is before `from`.
#[must_use]
pub fn chunks(from: Date, to: Date) -> Vec<(Date, Date)> {
    let mut out = Vec::new();
    let mut start = from;
    while start <= to {
        let end = add_days(start, DAILY_CHUNK_DAYS - 1).map_or(to, |e| e.min(to));
        out.push((start, end));
        match add_days(end, 1) {
            Some(next) => start = next,
            None => break,
        }
    }
    out
}

/// A LinkedIn account status as `active`, `disabled` or `unknown`.
#[must_use]
pub fn normalise_status(status: &str) -> &'static str {
    match status {
        "ACTIVE" => "active",
        "CANCELED" | "REMOVED" | "PENDING_DELETION" => "disabled",
        _ => "unknown",
    }
}

/// A date of an element's `dateRange` side (`{"year":..,"month":..,"day":..}`).
#[must_use]
pub fn date_of(side: &Value) -> Option<Date> {
    let part = |k: &str| side.get(k).and_then(Value::as_i64);
    let civil = jiff::civil::Date::new(
        i16::try_from(part("year")?).ok()?,
        i8::try_from(part("month")?).ok()?,
        i8::try_from(part("day")?).ok()?,
    )
    .ok()?;
    Date::from_jiff(civil).ok()
}

/// Reads LinkedIn for one run.
pub struct Reader<'a> {
    client: &'a Client,
    via: Via<'a>,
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

    async fn token(&self) -> Result<SecretString, ApiError> {
        match self.via.tokens.access_token().await {
            Ok(token) => Ok(token),
            // The grant is gone (a refresh was refused, or the token expired with nothing to
            // refresh it with): the core has moved the connection to `needs_reauth`.
            Err(ConnectorError::InvalidGrant(_)) => Err(ApiError::TokenInvalid),
            Err(other) => Err(ApiError::Connector(other)),
        }
    }

    /// `GET url` as JSON. A 401 is retried once with a re-taken token.
    ///
    /// # Errors
    /// See [`ApiError`].
    pub async fn get(&mut self, url: Url) -> Result<Value, ApiError> {
        let mut token = self.token().await?;
        let mut retried = false;
        loop {
            match self.get_once(url.clone(), token.expose_secret()).await {
                Err(ApiError::TokenInvalid) if !retried => {
                    retried = true;
                    // A refresh that could not run (503, 429) leaves the old token in place:
                    // that is not a second 401, and the run stays requested.
                    match self.via.tokens.rejected_checked(&token).await {
                        Ok(()) => {}
                        Err(ConnectorError::InvalidGrant(_) | ConnectorError::Revoked(_)) => {
                            return Err(ApiError::TokenInvalid);
                        }
                        Err(ConnectorError::RateLimited { retry_after }) => {
                            return Err(ApiError::Throttled(retry_after));
                        }
                        Err(other) => return Err(ApiError::Connector(other)),
                    }
                    let next = self.token().await?;
                    if next.expose_secret() == token.expose_secret() {
                        return Err(ApiError::TokenInvalid);
                    }
                    token = next;
                }
                other => return other,
            }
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
            .header("Linkedin-Version", LINKEDIN_VERSION)
            .header("X-Restli-Protocol-Version", RESTLI_VERSION)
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
        if (200..300).contains(&status) {
            gate.record(CallOutcome::Ok).await;
            // An empty body is how LinkedIn says "no activity": `Null`, which [`elements_of`]
            // reads as no elements. Any other answer must carry its `elements` list.
            if bytes.iter().all(u8::is_ascii_whitespace) {
                return Ok(Value::Null);
            }
            // A literal JSON `null` is not "no activity" (only an empty body is).
            return match serde_json::from_slice(&bytes) {
                Ok(Value::Null) | Err(_) => {
                    Err(ApiError::Schema("the response is not JSON".to_owned()))
                }
                Ok(value) => Ok(value),
            };
        }
        if status == 429 || status == 503 {
            let wait = retry_after(&headers, now).unwrap_or(DEFAULT_WAIT);
            gate.record(CallOutcome::RateLimited { retry_after: wait })
                .await;
            return Err(ApiError::Throttled(wait));
        }
        if status >= 500 {
            gate.record(CallOutcome::Failure).await;
            return Err(ConnectorError::Transient(format!("LinkedIn answered {status}")).into());
        }
        // The provider is up and answered: not a failure for the breaker.
        gate.record(CallOutcome::Ok).await;
        Err(classify(status, &bytes))
    }
}

/// The `elements` of an answer. An empty body (`Null`) or `elements: []` is an empty result; any
/// other answer without an `elements` list is a schema error, so a changed envelope can never
/// pass for "no spend".
///
/// # Errors
/// [`ApiError::Schema`] when `elements` is missing or not a list.
pub fn elements_of(body: &Value) -> Result<&[Value], ApiError> {
    if body.is_null() {
        return Ok(&[]);
    }
    match body.get("elements") {
        Some(Value::Array(rows)) => Ok(rows),
        Some(_) => Err(ApiError::Schema("elements is not a list".to_owned())),
        None => Err(ApiError::Schema("the answer has no elements".to_owned())),
    }
}

fn retry_after(headers: &HeaderMap, now: Timestamp) -> Option<Duration> {
    headers
        .get(http::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_retry_after(v, now))
}

/// Classifies a 4xx answer. Only the status and, for a 400, whether the message talks about the
/// API version decide; nothing of the body is kept.
fn classify(status: u16, body: &Bytes) -> ApiError {
    if status == 401 {
        return ApiError::TokenInvalid;
    }
    if status == 403 || status == 404 {
        return ApiError::Unavailable;
    }
    if status == 400 || status == 426 {
        let text = String::from_utf8_lossy(body).to_ascii_lowercase();
        if text.contains("version") || text.contains("sunset") {
            return ApiError::Schema(
                "LinkedIn rejected the API version header: the connector needs an update"
                    .to_owned(),
            );
        }
        return ApiError::Schema("LinkedIn rejected the request (HTTP 400)".to_owned());
    }
    ApiError::Connector(ConnectorError::Permanent {
        code: format!("http_{status}"),
        message: String::new(),
    })
}
