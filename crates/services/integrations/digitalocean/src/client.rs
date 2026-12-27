//! The HTTP client and the error mapping shared by every DigitalOcean call (plan D2).
//!
//! `reqwest` without redirects, 10 s to connect and 30 s in total, `User-Agent:
//! wrapt-integrations`. Every call is admitted by the [`CallGate`] and its outcome recorded.
//! Tokens and request bodies never appear in an error, a log line or a `Debug` output.

use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, Method};
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::sdk::{
    CallGate, CallOutcome, ConnectorError, TokenSource, parse_retry_after,
};

use crate::model::ErrorBody;

/// The sent `User-Agent`: never a person's name or address.
pub const USER_AGENT: &str = "wrapt-integrations";
/// The gate key of the OAuth and token calls.
pub const KEY_OAUTH: &str = "digitalocean:oauth";
/// Calls a minute on [`KEY_OAUTH`].
pub const PER_MINUTE_OAUTH: u32 = 120;
/// The gate key of the API.
pub const KEY_API: &str = "digitalocean:api";
/// Calls a minute on [`KEY_API`] (DigitalOcean allows 5000 an hour).
pub const PER_MINUTE_API: u32 = 80;
/// Used when DigitalOcean limits us without saying for how long.
const DEFAULT_WAIT: Duration = Duration::from_secs(30);
/// The longest provider message kept.
const MESSAGE_MAX: usize = 300;

/// Which DigitalOcean surface a call goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// The token and revocation endpoints (errors are OAuth error objects).
    Oauth,
    /// The API (errors are `{id, message}` objects).
    Api,
}

impl Surface {
    const fn key(self) -> &'static str {
        match self {
            Self::Oauth => KEY_OAUTH,
            Self::Api => KEY_API,
        }
    }

    const fn per_minute(self) -> u32 {
        match self {
            Self::Oauth => PER_MINUTE_OAUTH,
            Self::Api => PER_MINUTE_API,
        }
    }
}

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
        serde_json::from_slice(&self.body).map_err(|_| ConnectorError::Permanent {
            code: "bad_response".to_owned(),
            message: "unexpected response body".to_owned(),
        })
    }
}

/// What every call needs besides its request: the gate and the time (for `Retry-After` dates).
#[derive(Clone, Copy)]
pub struct Via<'a> {
    /// The rate limit and breaker in front of DigitalOcean.
    pub gate: &'a dyn CallGate,
    /// The time.
    pub now: Timestamp,
}

/// The HTTP client; cheap to clone.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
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
        Some(Self { http })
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
        self.send(via, Surface::Oauth, request).await
    }

    /// Sends one request to the API with `token` as the bearer.
    ///
    /// # Errors
    /// See [`classify`]; the gate's refusal as it is.
    pub async fn bearer(
        &self,
        via: Via<'_>,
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
        self.send(via, Surface::Api, request).await
    }

    /// Sends one API request with the connection's access token. A `401` reports the token as
    /// rejected, which refreshes it, and the request is retried once with the new token. Only a
    /// refresh that fails for good, or a second `401`, ends in [`ConnectorError::InvalidGrant`].
    ///
    /// # Errors
    /// See [`classify`]; the token source's and the gate's errors as they are.
    pub async fn with_tokens(
        &self,
        tokens: &dyn TokenSource,
        via: Via<'_>,
        method: Method,
        url: &Url,
        json_body: Option<&Value>,
    ) -> Result<Reply, ConnectorError> {
        let mut attempt = 0;
        loop {
            let token = tokens.access_token().await?;
            let result = self
                .bearer(via, method.clone(), url.clone(), &token, json_body)
                .await;
            if matches!(result, Err(ConnectorError::Unauthorized)) {
                // The refresh may fail for good (the grant is gone): that is the answer.
                tokens.rejected_checked(&token).await?;
                if attempt == 0 {
                    attempt += 1;
                    continue;
                }
                return Err(ConnectorError::InvalidGrant(
                    "digitalocean_token_rejected".to_owned(),
                ));
            }
            return result;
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
                    "request failed: {}",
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
                    "reading the response failed: {}",
                    error.without_url()
                )));
            }
        };
        let error = classify(surface, status, &headers, &body, now);
        gate.record(outcome_of(error.as_ref())).await;
        match error {
            None => Ok(Reply { body }),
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

fn retry_after(headers: &HeaderMap, now: Timestamp) -> Duration {
    headers
        .get(http::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_retry_after(v, now))
        .unwrap_or(DEFAULT_WAIT)
}

/// Maps an answer: `None` for 2xx, else the error. `429` is
/// [`RateLimited`](ConnectorError::RateLimited), `5xx` is [`Transient`](ConnectorError::Transient).
/// On the OAuth endpoints `invalid_grant` is [`InvalidGrant`](ConnectorError::InvalidGrant) and
/// `invalid_client` or `unauthorized_client` is `Permanent { code: "client_rejected" }`. On the API
/// `401` is [`Unauthorized`](ConnectorError::Unauthorized), `404` is
/// [`NotFound`](ConnectorError::NotFound), `422` is `Permanent { code: "unprocessable", message }`
/// carrying DigitalOcean's own message, and other refusals are `Permanent { code: "http_<status>" }`.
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
            "DigitalOcean answered {status}"
        )));
    }
    let json: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    Some(match surface {
        Surface::Oauth => match json.get("error").and_then(Value::as_str) {
            Some("invalid_grant") => ConnectorError::InvalidGrant("invalid_grant".to_owned()),
            Some("invalid_client" | "unauthorized_client") => ConnectorError::Permanent {
                code: "client_rejected".to_owned(),
                message: String::new(),
            },
            // Revoking a token that is already gone.
            Some("invalid_token") => ConnectorError::Permanent {
                code: "invalid_token".to_owned(),
                message: String::new(),
            },
            _ => ConnectorError::Permanent {
                code: format!("http_{status}"),
                message: String::new(),
            },
        },
        Surface::Api => match status {
            401 => ConnectorError::Unauthorized,
            404 => ConnectorError::NotFound,
            _ => {
                let message = serde_json::from_value::<ErrorBody>(json)
                    .ok()
                    .and_then(|b| b.message)
                    .map(|m| m.chars().take(MESSAGE_MAX).collect::<String>())
                    .unwrap_or_default();
                ConnectorError::Permanent {
                    code: if status == 422 {
                        "unprocessable".to_owned()
                    } else {
                        format!("http_{status}")
                    },
                    message,
                }
            }
        },
    })
}
