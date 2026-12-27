//! The Stripe HTTP client (DT7a D2, D3, D7, D8, D9): the pinned `Stripe-Version`, bearer key,
//! raw bytes in and out, content-free errors, retries with full jitter, idempotent `POST`s and a
//! shared limiter in front of every attempt.
//!
//! Nothing here logs or keeps a body, the key or Stripe's error message (ADR-0018, ADR-0019);
//! `tracing` events carry only a status, a request id and a reason.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, header};
use secrecy::{ExposeSecret, SecretString};
use url::Url;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_integrations_api::sdk::{CallOutcome, parse_retry_after};

use crate::config::{RetryPolicy, StripeClientConfig};
use crate::error::{StripeError, parse_error_body, valid_reason, valid_request_id};
use crate::idempotency::IdempotencyKey;
use crate::limiter::Limiter;
use crate::metrics::ClientMetrics;
use crate::raw::{Fetched, RawObject};

/// The sent `User-Agent`: never a person's name or address.
pub const USER_AGENT: &str = "wrapt-integrations";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PATH_LEN: usize = 2048;

/// The client of one Stripe source.
pub struct StripeClient {
    http: reqwest::Client,
    base: Url,
    api_key: SecretString,
    api_version: String,
    retry: RetryPolicy,
    max_wait: Duration,
    limiter: Arc<Limiter>,
    clock: Arc<dyn Clock>,
    metrics: Arc<ClientMetrics>,
    rng: Mutex<fastrand::Rng>,
}

impl std::fmt::Debug for StripeClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StripeClient")
            .field("base", &self.base.as_str())
            .field("api_key", &"<redacted>")
            .field("api_version", &self.api_version)
            .field("retry", &self.retry)
            .field("max_wait", &self.max_wait)
            .finish_non_exhaustive()
    }
}

/// What one HTTP exchange produced.
struct Reply {
    body: Bytes,
    fetched_at: Timestamp,
    request_id: Option<String>,
    served_version: Option<String>,
}

/// One request, resent as is on every attempt.
struct Call<'a> {
    method: Method,
    url: Url,
    form: Option<(&'a [(String, String)], &'a IdempotencyKey)>,
}

/// What an attempt that did not give a 2xx decided.
struct Failed {
    error: StripeError,
    retry: bool,
    /// The wait before the next attempt.
    wait: Duration,
}

impl StripeClient {
    /// A client for `config`, sharing `limiter` (one per source) and `metrics`.
    ///
    /// # Errors
    /// [`StripeError::InvalidRequest`] (`invalid_config`) for a refused configuration;
    /// `http_client` when the HTTP stack cannot start.
    pub fn new(
        config: StripeClientConfig,
        limiter: Arc<Limiter>,
        clock: Arc<dyn Clock>,
        metrics: Arc<ClientMetrics>,
    ) -> Result<Self, StripeError> {
        config.validate()?;
        // The workspace's reqwest has no TLS provider of its own; keep one installed earlier.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_static("application/json"));
        let version = HeaderValue::from_str(&config.api_version)
            .map_err(|_| StripeError::invalid_local("invalid_config"))?;
        headers.insert("stripe-version", version);
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(TOTAL_TIMEOUT)
            .build()
            .map_err(|_| StripeError::invalid_local("http_client"))?;
        Ok(Self {
            http,
            base: config.base_url,
            api_key: config.api_key,
            api_version: config.api_version,
            retry: config.retry,
            max_wait: config.max_wait,
            limiter,
            clock,
            metrics,
            rng: Mutex::new(fastrand::Rng::new()),
        })
    }

    /// Seeds the retry jitter, for deterministic tests.
    #[must_use]
    pub fn with_jitter_seed(self, seed: u64) -> Self {
        *self.rng.lock().unwrap_or_else(PoisonError::into_inner) = fastrand::Rng::with_seed(seed);
        self
    }

    /// The `Stripe-Version` this client sends.
    #[must_use]
    pub fn api_version(&self) -> &str {
        &self.api_version
    }

    /// Fetches one object at `path` (`/v1/customers/cus_...`; ids already percent-encoded),
    /// with `expand[]` for each name in `expand`. `None` when Stripe answers 404. The object is
    /// the body exactly as received.
    ///
    /// # Errors
    /// A [`StripeError`] for a refused path, the limiter, Stripe's refusal or a body that is not
    /// a JSON object.
    pub async fn retrieve(
        &self,
        path: &str,
        expand: &[&str],
    ) -> Result<Option<Fetched<RawObject>>, StripeError> {
        let query: Vec<(String, String)> = expand
            .iter()
            .map(|e| ("expand[]".to_owned(), (*e).to_owned()))
            .collect();
        match self.get_raw(path, &query).await {
            Ok(fetched) => {
                let body = fetched.value.clone();
                RawObject::from_body(body).map(|o| Some(fetched.map(|_| o)))
            }
            Err(StripeError::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// `POST`s `form` (Stripe's bracket notation) to `path` with `key` as the
    /// `Idempotency-Key` on every attempt.
    ///
    /// # Errors
    /// As [`retrieve`](Self::retrieve); a 404 is [`StripeError::NotFound`].
    pub async fn post_form(
        &self,
        path: &str,
        form: &[(String, String)],
        key: &IdempotencyKey,
    ) -> Result<Fetched<RawObject>, StripeError> {
        let call = Call {
            method: Method::POST,
            url: self.url(path, &[])?,
            form: Some((form, key)),
        };
        let (reply, replayed) = self.execute(&call).await?;
        let object = RawObject::from_body(reply.body.clone())?;
        Ok(self.fetched(object, reply, replayed))
    }

    /// `GET`s `path` with `query` and returns the raw body (pagination, D5).
    pub(crate) async fn get_raw(
        &self,
        path: &str,
        query: &[(String, String)],
    ) -> Result<Fetched<Bytes>, StripeError> {
        let call = Call {
            method: Method::GET,
            url: self.url(path, query)?,
            form: None,
        };
        let (reply, replayed) = self.execute(&call).await?;
        let body = reply.body.clone();
        Ok(self.fetched(body, reply, replayed))
    }

    fn fetched<T>(&self, value: T, reply: Reply, replayed: bool) -> Fetched<T> {
        Fetched {
            value,
            fetched_at: reply.fetched_at,
            api_version: self.api_version.clone(),
            request_id: reply.request_id,
            replayed,
            served_version: reply.served_version,
        }
    }

    fn url(&self, path: &str, query: &[(String, String)]) -> Result<Url, StripeError> {
        if !valid_path(path) {
            return Err(StripeError::invalid_local("invalid_path"));
        }
        let mut url = self.base.clone();
        let prefix = self.base.path().trim_end_matches('/');
        url.set_path(&format!("{prefix}{path}"));
        if !query.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(query.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        }
        Ok(url)
    }

    /// The send loop: the limiter before every attempt, `record` after it, retries per D7.
    async fn execute(&self, call: &Call<'_>) -> Result<(Reply, bool), StripeError> {
        // One wait budget for the whole call: every limiter wait and every retry sleep of every
        // attempt counts against `max_wait` (D7).
        let mut waited = Duration::ZERO;
        let mut attempt = 0_u32;
        loop {
            let permit = self
                .limiter
                .acquire_within(self.max_wait.saturating_sub(waited))
                .await?;
            waited += permit.waited();
            let outcome = self.attempt(call).await;
            let failed = match outcome {
                Ok((status, headers, reply)) => {
                    self.metrics.inc_request(Some(status));
                    if (200..300).contains(&status) {
                        self.limiter.record(CallOutcome::Ok).await;
                        drop(permit);
                        let replayed = header_text(&headers, "idempotent-replayed") == Some("true");
                        return Ok((reply, replayed));
                    }
                    self.failed_status(status, &headers, &reply, attempt).await
                }
                Err(kind) => {
                    self.metrics.inc_request(None);
                    self.limiter.record(CallOutcome::Failure).await;
                    Failed {
                        error: StripeError::Transient(kind.to_owned()),
                        retry: true,
                        wait: self.backoff(attempt),
                    }
                }
            };
            drop(permit);
            if !failed.retry
                || attempt >= self.retry.max_retries
                || waited + failed.wait > self.max_wait
            {
                return Err(failed.error);
            }
            self.metrics.inc_retry();
            tokio::time::sleep(failed.wait).await;
            waited += failed.wait;
            attempt += 1;
        }
    }

    /// Sends once. `Err` is the kind of a failure without an answer.
    async fn attempt(&self, call: &Call<'_>) -> Result<(u16, HeaderMap, Reply), &'static str> {
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", self.api_key.expose_secret()))
            .map_err(|_| "key")?;
        auth.set_sensitive(true);
        let mut request = self
            .http
            .request(call.method.clone(), call.url.clone())
            .header(header::AUTHORIZATION, auth);
        if let Some((form, key)) = call.form {
            let body = form_urlencoded::Serializer::new(String::new())
                .extend_pairs(form)
                .finish();
            request = request
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("idempotency-key", key.as_str())
                .body(body);
        }
        let response = request.send().await.map_err(|e| error_kind(&e))?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let body = response.bytes().await.map_err(|e| error_kind(&e))?;
        let request_id = valid_request_id(header_text(&headers, "request-id"));
        tracing::debug!(
            target: "wrapt_integrations::stripe",
            status,
            request_id = request_id.as_deref().unwrap_or(""),
            "stripe answered"
        );
        let reply = Reply {
            body,
            fetched_at: self.clock.now(),
            request_id,
            served_version: valid_version(header_text(&headers, "stripe-version")),
        };
        Ok((status, headers, reply))
    }

    /// Classifies a non-2xx answer (D6, D7) and reports it to the limiter.
    async fn failed_status(
        &self,
        status: u16,
        headers: &HeaderMap,
        reply: &Reply,
        attempt: u32,
    ) -> Failed {
        let diagnostic = parse_error_body(status, header_text(headers, "request-id"), &reply.body);
        let backoff = self.backoff(attempt);
        let should_retry = match header_text(headers, "stripe-should-retry") {
            Some("true") => Some(true),
            Some("false") => Some(false),
            _ => None,
        };
        let retry = should_retry.unwrap_or(matches!(status, 409 | 429 | 500..=599));
        if status == 429 {
            let reason = valid_reason(header_text(headers, "stripe-rate-limited-reason"));
            self.metrics.inc_rate_limited(reason.as_deref());
            let given = header_text(headers, "retry-after")
                .and_then(|v| parse_retry_after(v, self.clock.now()))
                .unwrap_or(Duration::ZERO);
            let wait = given.max(backoff);
            self.limiter
                .record(CallOutcome::RateLimited { retry_after: wait })
                .await;
            return Failed {
                error: StripeError::rate_limited(wait, reason.as_deref(), diagnostic),
                retry,
                wait,
            };
        }
        // The provider answered: only a 5xx counts toward the breaker.
        let outcome = if status >= 500 {
            CallOutcome::Failure
        } else {
            CallOutcome::Ok
        };
        self.limiter.record(outcome).await;
        Failed {
            error: StripeError::from_status(status, diagnostic),
            retry,
            wait: backoff,
        }
    }

    /// Exponential backoff with full jitter: uniform in `1 ms ..= min(max_delay, base * 2^n)`.
    fn backoff(&self, attempt: u32) -> Duration {
        let factor = 1_u32.checked_shl(attempt).unwrap_or(u32::MAX);
        let cap = self
            .retry
            .base_delay
            .saturating_mul(factor)
            .min(self.retry.max_delay);
        let cap_ms = u64::try_from(cap.as_millis()).unwrap_or(u64::MAX).max(1);
        let jitter = self
            .rng
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .u64(0..cap_ms);
        Duration::from_millis(1 + jitter)
    }
}

/// A path the client sends: `/v1/...` of printable ASCII, no query, no fragment, no dot segments.
fn valid_path(path: &str) -> bool {
    path.starts_with("/v1/")
        && path.len() <= MAX_PATH_LEN
        && path.bytes().all(|b| (0x21..=0x7e).contains(&b))
        && !path.contains(['?', '#', '\\'])
        && path.split('/').all(|segment| {
            let s = segment.to_ascii_lowercase();
            !matches!(s.as_str(), "." | ".." | "%2e" | "%2e%2e" | ".%2e" | "%2e.")
        })
}

/// The kind of a failure without an answer, never its URL or text.
fn error_kind(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "timeout"
    } else if e.is_connect() {
        "connect"
    } else if e.is_body() || e.is_decode() {
        "body"
    } else {
        "request"
    }
}

/// A `Stripe-Version` response header kept only when it looks like a version
/// (`2024-11-20.acacia`: letters, digits, `-`, `.`, at most 40 characters).
fn valid_version(value: Option<&str>) -> Option<String> {
    value
        .filter(|v| {
            (1..=40).contains(&v.len())
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
        })
        .map(str::to_owned)
}

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use secrecy::SecretString;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    use wrapt_core::time::SystemClock;
    use wrapt_integrations_api::sdk::CallGate;

    /// The crate-visible GET gives the body as is (G3 reads pages through it).
    #[tokio::test]
    async fn get_raw_returns_the_bytes_and_not_found_as_an_error() {
        #[derive(Debug)]
        struct Open;
        #[async_trait::async_trait]
        impl CallGate for Open {
            async fn admit(
                &self,
                _: &str,
                _: u32,
            ) -> Result<(), wrapt_integrations_api::sdk::ConnectorError> {
                Ok(())
            }
            async fn record(&self, _: CallOutcome) {}
        }
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/things"))
            .respond_with(ResponseTemplate::new(200).set_body_string(" {\"data\": []} "))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/none"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let mut cfg =
            StripeClientConfig::new(SecretString::from("sk_test_x".to_owned()), "stripe:t");
        cfg.base_url = server.uri().parse().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let limiter = Arc::new(Limiter::new(
            Arc::new(Open),
            clock.clone(),
            "stripe:t",
            crate::RateProfile::Steady,
            Duration::from_secs(1),
        ));
        let client =
            StripeClient::new(cfg, limiter, clock, Arc::new(ClientMetrics::default())).unwrap();
        let page = client
            .get_raw("/v1/things", &[("limit".to_owned(), "2".to_owned())])
            .await
            .unwrap();
        assert_eq!(page.value.as_ref(), b" {\"data\": []} ");
        let missing = client.get_raw("/v1/none", &[]).await.unwrap_err();
        assert!(matches!(missing, StripeError::NotFound(_)));
        let seen = server.received_requests().await.unwrap();
        assert_eq!(seen[0].url.query(), Some("limit=2"));
    }

    #[test]
    fn paths_are_checked() {
        for ok in ["/v1/customers", "/v1/customers/cus_1/x", "/v1/a%20b"] {
            assert!(valid_path(ok), "{ok}");
        }
        for bad in [
            "",
            "/v1",
            "v1/x",
            "/v2/x",
            "/v1/a?b",
            "/v1/a#b",
            "/v1/../x",
            "/v1/%2E%2e/x",
            "/v1/a b",
            "/v1/a\\b",
            "/v1/./x",
        ] {
            assert!(!valid_path(bad), "{bad}");
        }
    }
}
