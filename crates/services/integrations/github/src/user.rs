//! The `github_user` connector (OB3, ADR-0015): a person proves who they are on GitHub through
//! the App's OAuth ("user-to-server") flow, so Tasks can attribute pull requests to them.
//!
//! OAuth is used for identity only. The connector asks for no scopes, reads `GET /user`, and
//! answers `keeps_tokens() == false`: the framework stores no credential and revokes the access
//! token right after the connect. GitHub answers token errors with HTTP 200 and an `error`
//! field; the exchange maps it to `InvalidGrant`. Every call goes through the [`CallGate`].

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use http::Method;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::OnceLock;
use url::Url;
use wrapt_core::time::{Clock, SystemClock, Timestamp};
use wrapt_integrations_api::dto::{AuthMode, Descriptor, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    AuthRequest, CallGate, CallOutcome, ConnCtx, ConnectCtx, ConnectHandler, ConnectInput,
    Connector, ConnectorError, Discovered, Host, OAuthProvider, Rediscovered, TokenSet,
};

use crate::client::{Client, USER_AGENT, Via, rate_limit};
use crate::config::GithubUserSettings;

/// The provider id.
pub const PROVIDER: &str = "github_user";
/// The limiter key of the OAuth and identity calls.
const GATE_KEY: &str = "github_user";
/// Calls a minute across the sign-in flow.
const PER_MINUTE: u32 = 60;

/// The descriptor (the same with or without an OAuth client).
#[must_use]
pub fn user_descriptor() -> Descriptor {
    Descriptor {
        id: PROVIDER.to_owned(),
        name: "GitHub account".to_owned(),
        auth_mode: AuthMode::Oauth2,
        scope_kinds: vec![ScopeKind::User],
        config_schema: json!({"type": "object", "additionalProperties": false}),
        secret_names: vec![],
        required_secrets: vec![],
        streams: vec![],
        max_body_bytes: 64 * 1024,
        mark: Some("GH".to_owned()),
        logo: None,
    }
}

/// The per-person GitHub account connector.
pub struct GithubUserConnector {
    client_id: String,
    client_secret: SecretString,
    oauth_base: Url,
    api_base: Url,
    /// Talks to the OAuth host and the revocation endpoint.
    http: reqwest::Client,
    /// Talks to the REST API (`GET /user`).
    api: Client,
    host: OnceLock<Arc<dyn Host>>,
}

impl std::fmt::Debug for GithubUserConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GithubUserConnector")
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: Option<String>,
    expires_in: Option<u64>,
    refresh_token: Option<String>,
    scope: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct UserAnswer {
    id: Option<u64>,
    login: Option<String>,
}

fn bad_response(message: &str) -> ConnectorError {
    ConnectorError::Permanent {
        code: "bad_response".to_owned(),
        message: message.to_owned(),
    }
}

impl GithubUserConnector {
    /// The connector for `settings`, or `None` (with a warning) when a base URL is not an
    /// http(s) URL, the client id is empty or the TLS stack cannot start.
    #[must_use]
    pub fn new(settings: GithubUserSettings) -> Option<Arc<Self>> {
        let parse = |s: &str| {
            Url::parse(s)
                .ok()
                .filter(|u| matches!(u.scheme(), "http" | "https") && !u.cannot_be_a_base())
        };
        let (Some(oauth_base), Some(api_base)) = (
            parse(&settings.oauth_base_url),
            parse(&settings.api_base_url),
        ) else {
            tracing::warn!("GitHub sign-in is not configured: a base URL is not an http(s) URL");
            return None;
        };
        if settings.client_id.trim().is_empty() {
            tracing::warn!("GitHub sign-in is not configured: the client id is empty");
            return None;
        }
        let api = Client::new(settings.api_base_url.as_str())?;
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .ok()?;
        Some(Arc::new(Self {
            client_id: settings.client_id.trim().to_owned(),
            client_secret: settings.client_secret,
            oauth_base,
            api_base,
            http,
            api,
            host: OnceLock::new(),
        }))
    }

    /// Hands the connector the core's [`Host`]. A second call keeps the first.
    pub fn bind_host(&self, host: Arc<dyn Host>) {
        let _ = self.host.set(host);
    }

    /// The bound [`Host`], once the composition has set it.
    #[must_use]
    pub fn host(&self) -> Option<&Arc<dyn Host>> {
        self.host.get()
    }

    /// This connector as the core's [`Connector`].
    #[must_use]
    pub fn connector(self: &Arc<Self>) -> Arc<dyn Connector> {
        self.clone()
    }

    fn url_of(base: &Url, segments: &[&str]) -> Url {
        let mut url = base.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty();
            path.extend(segments);
        }
        url
    }

    /// Sends `request` through the gate and answers the status and body.
    async fn send(
        &self,
        gate: &dyn CallGate,
        now: Timestamp,
        request: reqwest::RequestBuilder,
    ) -> Result<(u16, bytes::Bytes), ConnectorError> {
        gate.admit(GATE_KEY, PER_MINUTE).await?;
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
        if let Some(retry_after) = rate_limit(status, &headers, &body, now) {
            gate.record(CallOutcome::RateLimited { retry_after }).await;
            return Err(ConnectorError::RateLimited { retry_after });
        }
        if status >= 500 {
            gate.record(CallOutcome::Failure).await;
            return Err(ConnectorError::Transient(format!(
                "GitHub answered {status}"
            )));
        }
        gate.record(CallOutcome::Ok).await;
        Ok((status, body))
    }

    /// `GET /user` with the person's token.
    async fn read_user(
        &self,
        gate: &dyn CallGate,
        now: Timestamp,
        token: &SecretString,
    ) -> Result<(String, String), ConnectorError> {
        let url = self.api.url(&["user"], &[]);
        let reply = self
            .api
            .send(
                &Via {
                    gate,
                    key: GATE_KEY,
                    bearer: token.expose_secret(),
                    now,
                },
                Method::GET,
                url,
                None,
            )
            .await
            .map_err(|error| match error {
                ConnectorError::Unauthorized => {
                    ConnectorError::InvalidGrant("github_token_rejected".to_owned())
                }
                other => other,
            })?;
        let user: UserAnswer = reply.json()?;
        match (user.id, user.login.filter(|l| !l.is_empty())) {
            (Some(id), Some(login)) => Ok((id.to_string(), login)),
            _ => Err(bad_response("GET /user carries no id or login")),
        }
    }
}

impl Connector for GithubUserConnector {
    fn descriptor(&self) -> Descriptor {
        user_descriptor()
    }

    fn oauth(&self) -> Option<&dyn OAuthProvider> {
        Some(self)
    }

    fn connect(&self) -> &dyn ConnectHandler {
        self
    }
}

#[async_trait]
impl OAuthProvider for GithubUserConnector {
    fn scopes(&self) -> Vec<String> {
        vec![]
    }

    fn required_scopes(&self) -> Vec<String> {
        vec![]
    }

    fn keeps_tokens(&self) -> bool {
        false
    }

    fn authorize_url(&self, r: &AuthRequest) -> Url {
        let mut url = Self::url_of(&self.oauth_base, &["login", "oauth", "authorize"]);
        url.query_pairs_mut()
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", r.redirect_uri.as_str())
            .append_pair("state", &r.state)
            .append_pair("code_challenge", &r.pkce_challenge)
            .append_pair("code_challenge_method", "S256");
        url
    }

    async fn exchange(
        &self,
        cx: &ConnectCtx<'_>,
        code: &str,
        pkce_verifier: &str,
        redirect_uri: &Url,
    ) -> Result<TokenSet, ConnectorError> {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("client_id", &self.client_id)
            .append_pair("client_secret", self.client_secret.expose_secret())
            .append_pair("code", code)
            .append_pair("redirect_uri", redirect_uri.as_str())
            .append_pair("code_verifier", pkce_verifier)
            .finish();
        let request = self
            .http
            .post(Self::url_of(
                &self.oauth_base,
                &["login", "oauth", "access_token"],
            ))
            .header(http::header::ACCEPT, "application/json")
            .header(
                http::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(body);
        let (status, bytes) = self.send(cx.gate.as_ref(), cx.now, request).await?;
        let answer: Option<TokenAnswer> = serde_json::from_slice(&bytes).ok();
        // GitHub reports a bad or reused code as a 200 with an `error` field.
        if let Some(error) = answer.as_ref().and_then(|a| a.error.clone()) {
            return Err(ConnectorError::InvalidGrant(error));
        }
        if !(200..300).contains(&status) {
            return Err(if status == 400 || status == 401 || status == 403 {
                ConnectorError::InvalidGrant(format!("github_http_{status}"))
            } else {
                ConnectorError::Permanent {
                    code: format!("http_{status}"),
                    message: "the token endpoint refused the request".to_owned(),
                }
            });
        }
        let Some(answer) = answer else {
            return Err(bad_response(
                "the token endpoint answered something unexpected",
            ));
        };
        let access_token = answer
            .access_token
            .filter(|t| !t.is_empty())
            .ok_or_else(|| bad_response("the token answer carries no access token"))?;
        Ok(TokenSet {
            access_token: SecretString::from(access_token),
            expires_at: answer
                .expires_in
                .and_then(|s| i64::try_from(s).ok())
                .and_then(|s| {
                    cx.now
                        .as_jiff()
                        .checked_add(jiff::SignedDuration::from_secs(s))
                        .ok()
                })
                .map(Timestamp::from_jiff),
            refresh_token: answer
                .refresh_token
                .filter(|t| !t.is_empty())
                .map(SecretString::from),
            refresh_expires_at: None,
            scopes: answer
                .scope
                .map(|s| {
                    s.split([',', ' '])
                        .filter(|p| !p.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
        })
    }

    async fn revoke(
        &self,
        gate: &dyn CallGate,
        token: &SecretString,
    ) -> Result<(), ConnectorError> {
        let url = Self::url_of(&self.api_base, &["applications", &self.client_id, "token"]);
        let request = self
            .http
            .delete(url)
            .basic_auth(&self.client_id, Some(self.client_secret.expose_secret()))
            .header(http::header::ACCEPT, "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .header(http::header::CONTENT_TYPE, "application/json")
            .body(json!({"access_token": token.expose_secret()}).to_string());
        let (status, _) = self.send(gate, SystemClock.now(), request).await?;
        match status {
            // 404: the token is already gone, the goal is reached.
            200..=299 | 404 => Ok(()),
            _ => Err(ConnectorError::Permanent {
                code: format!("http_{status}"),
                message: "GitHub refused to revoke the token".to_owned(),
            }),
        }
    }
}

#[async_trait]
impl ConnectHandler for GithubUserConnector {
    async fn connect(
        &self,
        cx: &ConnectCtx<'_>,
        req: &ConnectInput,
    ) -> Result<Discovered, ConnectorError> {
        let token = req
            .secrets
            .get("access_token")
            .ok_or_else(|| ConnectorError::Permanent {
                code: "missing_access_token".to_owned(),
                message: "the OAuth flow did not hand over an access token".to_owned(),
            })?;
        let (id, login) = self.read_user(cx.gate.as_ref(), cx.now, token).await?;
        Ok(Discovered {
            metadata: json!({"login": login, "id": id.parse::<u64>().ok()}),
            external_account_id: id,
            display_name: login,
            granted_scopes: vec![],
            credentials: vec![],
        })
    }

    /// No token is kept, so there is nothing to ask GitHub: the connection stays as it is.
    async fn rediscover(&self, cx: &ConnCtx) -> Result<Rediscovered, ConnectorError> {
        let metadata = if cx.connection.metadata.is_object() {
            cx.connection.metadata.clone()
        } else {
            Value::Object(serde_json::Map::new())
        };
        Ok(Rediscovered {
            status: Status::Active,
            detail: None,
            metadata,
        })
    }
}

/// The stand-in when the server has no GitHub OAuth client: the same descriptor, no OAuth, so
/// the core answers `provider_not_configured`.
struct Unconfigured;

impl Connector for Unconfigured {
    fn descriptor(&self) -> Descriptor {
        user_descriptor()
    }

    fn connect(&self) -> &dyn ConnectHandler {
        self
    }
}

fn not_configured() -> ConnectorError {
    ConnectorError::Permanent {
        code: "not_configured".to_owned(),
        message: "GitHub sign-in is not configured on this server".to_owned(),
    }
}

#[async_trait]
impl ConnectHandler for Unconfigured {
    async fn connect(
        &self,
        _cx: &ConnectCtx<'_>,
        _req: &ConnectInput,
    ) -> Result<Discovered, ConnectorError> {
        Err(not_configured())
    }

    async fn rediscover(&self, _cx: &ConnCtx) -> Result<Rediscovered, ConnectorError> {
        Err(not_configured())
    }
}

/// The connector to register when the server has no GitHub OAuth client.
#[must_use]
pub fn unconfigured() -> Arc<dyn Connector> {
    Arc::new(Unconfigured)
}
