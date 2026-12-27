//! The refresh-token exchange (ADR-0108 section 2).
//!
//! The admin enters a refresh token for the company's Google Cloud project; the OAuth client id
//! and secret are server settings. The connector exchanges the refresh token for short-lived
//! access tokens itself and keeps them in memory only: one per connection, until a minute before
//! it expires, and again when the refresh token changes. Nothing here is persisted, printed or
//! put in an error.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use url::Url;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::sdk::{CallGate, CallOutcome, ConnectorError, parse_retry_after};

use crate::client::build_http;
use crate::config::validate_base_url;

/// Token calls a minute the gate admits per connection.
pub const TOKEN_PER_MINUTE: u32 = 30;
/// How long before its expiry a cached access token is no longer used.
const MARGIN_MICROS: i64 = 60_000_000;
/// The lifetime assumed when the token endpoint does not say.
const DEFAULT_LIFETIME_SECS: i64 = 3600;
/// The delay when the token endpoint throttles without saying for how long.
const DEFAULT_WAIT: Duration = Duration::from_secs(60);

struct Cached {
    refresh: SecretString,
    access: SecretString,
    expires_micros: i64,
}

/// Exchanges refresh tokens for access tokens and caches them in memory.
pub struct TokenExchange {
    http: reqwest::Client,
    token_url: Url,
    client_id: String,
    client_secret: SecretString,
    cache: Mutex<HashMap<String, Cached>>,
}

impl std::fmt::Debug for TokenExchange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenExchange")
            .field("token_url", &self.token_url.as_str())
            .finish_non_exhaustive()
    }
}

impl TokenExchange {
    /// An exchange for the token endpoint `token_url` (`https`, or `http` on loopback), or `None`
    /// when the URL is unusable or the TLS stack cannot start.
    #[must_use]
    pub fn new(token_url: Url, client_id: String, client_secret: SecretString) -> Option<Self> {
        validate_base_url(&token_url).ok()?;
        Some(Self {
            http: build_http()?,
            token_url,
            client_id,
            client_secret,
            cache: Mutex::new(HashMap::new()),
        })
    }

    /// Drops the cached access token of `key` (the API said 401 for it).
    pub fn forget(&self, key: &str) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.remove(key);
        }
    }

    /// The access token for `refresh`: the cached one while it is valid for another minute,
    /// else a fresh exchange. `key` names the connection.
    ///
    /// # Errors
    /// [`ConnectorError::InvalidGrant`] for `invalid_grant`; a `needs_setup` permanent error when
    /// the OAuth client itself is refused; rate limits and transient failures as usual.
    pub async fn access_token(
        &self,
        key: &str,
        refresh: &SecretString,
        gate: &dyn CallGate,
        now: Timestamp,
    ) -> Result<SecretString, ConnectorError> {
        let now_micros = now.as_microsecond();
        if let Ok(cache) = self.cache.lock()
            && let Some(hit) = cache.get(key)
            && hit.refresh.expose_secret() == refresh.expose_secret()
            && now_micros.saturating_add(MARGIN_MICROS) < hit.expires_micros
        {
            return Ok(hit.access.clone());
        }
        let (access, lifetime) = self.exchange(key, refresh, gate, now).await?;
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(
                key.to_owned(),
                Cached {
                    refresh: refresh.clone(),
                    access: access.clone(),
                    expires_micros: now_micros.saturating_add(lifetime.saturating_mul(1_000_000)),
                },
            );
        }
        Ok(access)
    }

    async fn exchange(
        &self,
        key: &str,
        refresh: &SecretString,
        gate: &dyn CallGate,
        now: Timestamp,
    ) -> Result<(SecretString, i64), ConnectorError> {
        gate.admit(&format!("{key}:token"), TOKEN_PER_MINUTE)
            .await?;
        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "refresh_token")
            .append_pair("refresh_token", refresh.expose_secret())
            .append_pair("client_id", &self.client_id)
            .append_pair("client_secret", self.client_secret.expose_secret())
            .finish();
        let response = match self
            .http
            .post(self.token_url.clone())
            .header(
                http::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .header(http::header::ACCEPT, "application/json")
            .body(form)
            .send()
            .await
        {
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
                    "reading the token response failed: {}",
                    error.without_url()
                )));
            }
        };
        if status >= 500 {
            gate.record(CallOutcome::Failure).await;
            return Err(ConnectorError::Transient(format!(
                "the token endpoint answered {status}"
            )));
        }
        if status == 429 {
            let retry_after = retry_after.unwrap_or(DEFAULT_WAIT);
            gate.record(CallOutcome::RateLimited { retry_after }).await;
            return Err(ConnectorError::RateLimited { retry_after });
        }
        gate.record(CallOutcome::Ok).await;
        let body: Option<Value> = serde_json::from_slice(&bytes).ok();
        if (200..300).contains(&status) {
            let access = body
                .as_ref()
                .and_then(|b| b.get("access_token"))
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .ok_or_else(|| ConnectorError::Permanent {
                    code: "bad_response".to_owned(),
                    message: "the token endpoint sent no access token".to_owned(),
                })?;
            let lifetime = body
                .as_ref()
                .and_then(|b| b.get("expires_in"))
                .and_then(Value::as_i64)
                .filter(|s| *s > 0)
                .unwrap_or(DEFAULT_LIFETIME_SECS);
            return Ok((SecretString::from(access.to_owned()), lifetime));
        }
        let error = body
            .as_ref()
            .and_then(|b| b.get("error"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        Err(match error {
            "invalid_grant" => ConnectorError::InvalidGrant(
                "Google refused the refresh token (invalid_grant): it expired, was revoked or was issued to another OAuth client".to_owned(),
            ),
            "invalid_client" | "unauthorized_client" | "invalid_scope" | "access_denied" => {
                ConnectorError::Permanent {
                    code: "needs_setup".to_owned(),
                    message: "Google refused the OAuth client: check the client id and secret in the server settings".to_owned(),
                }
            }
            _ => ConnectorError::Permanent {
                code: format!("http_{status}"),
                message: "the token endpoint refused the request".to_owned(),
            },
        })
    }
}
