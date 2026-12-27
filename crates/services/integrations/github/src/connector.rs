//! The connector: descriptor, discovery and the installation-token refresher (D14).

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use http::Method;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::{ManualClock, Timestamp};
use wrapt_integrations_api::domain::{GithubApi, GithubRepoAccess};
use wrapt_integrations_api::dto::{AuthMode, Descriptor, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    CallGate, ConnCtx, ConnectCtx, ConnectHandler, ConnectInput, Connector, ConnectorError,
    CredentialKind, Discovered, Host, InitialCredential, IssuedToken, Rediscovered, RefreshCtx,
    SyncSource, TokenRefresher, TokenRevoker, TrackedToken, WebhookSource,
};

use crate::access::{MintAudit, unsafe_restricted_ids};
use crate::client::{Client, Reply, Via, gate_key};
use crate::config::GithubConfig;
use crate::jwt::AppKey;
use crate::model::{
    ApiAccessToken, ApiInstallation, ApiRepositories, RepoMeta, build_metadata, installation_of,
    repos_of,
};

/// The webhook bodies GitHub sends can be large (a pull request with its description).
pub const MAX_WEBHOOK_BYTES: u64 = 5 * 1024 * 1024;

/// The connection-level token's permissions: read only, so sync and re-fetches never hold a
/// write permission (D14). `checks` lets the `github_check_suite` stream list a commit's suites.
pub const READ_PERMISSIONS: &[(&str, &str)] = &[
    ("metadata", "read"),
    ("contents", "read"),
    ("pull_requests", "read"),
    ("checks", "read"),
];

/// A listing never reads more than this many pages of repositories (5,000 repositories).
const MAX_REPO_PAGES: u32 = 50;

/// The GitHub App connector. One value serves as the [`Connector`] the core registers, the
/// [`GithubRepoAccess`] Threads uses and the [`GithubApi`] Tasks uses.
pub struct GithubConnector {
    pub(crate) app_id: String,
    pub(crate) key: AppKey,
    pub(crate) client: Client,
    pub(crate) audit: Arc<dyn MintAudit>,
    pub(crate) host: OnceLock<Arc<dyn Host>>,
}

impl std::fmt::Debug for GithubConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GithubConnector")
            .field("app_id", &self.app_id)
            .finish_non_exhaustive()
    }
}

/// A freshly minted installation token.
pub(crate) struct Minted {
    pub token: SecretString,
    pub expires_at: Timestamp,
    /// `owner/name` of the repositories GitHub says the token covers, when it says.
    pub repositories: Option<Vec<String>>,
}

impl GithubConnector {
    /// The connector for the App in `cfg`, or `None` (with a warning) when the key file is
    /// missing or unreadable, the App id is empty or the API base URL is not a URL: GitHub is
    /// then "not configured" and the server runs without it (D15).
    #[must_use]
    pub fn from_config(cfg: &GithubConfig, audit: Arc<dyn MintAudit>) -> Option<Arc<Self>> {
        if cfg.app_id.trim().is_empty() {
            tracing::warn!("GitHub is not configured: the App id is empty");
            return None;
        }
        let pem = match std::fs::read_to_string(&cfg.private_key_path) {
            Ok(pem) => pem,
            Err(error) => {
                tracing::warn!(
                    path = %cfg.private_key_path,
                    kind = ?error.kind(),
                    "GitHub is not configured: the App's private key file cannot be read"
                );
                return None;
            }
        };
        let key = match AppKey::from_pem(&pem) {
            Ok(key) => key,
            Err(error) => {
                tracing::warn!(
                    path = %cfg.private_key_path,
                    %error,
                    "GitHub is not configured: the App's private key is not usable"
                );
                return None;
            }
        };
        let Some(client) = Client::new(&cfg.api_base_url) else {
            tracing::warn!("GitHub is not configured: the API base URL is not an http(s) URL");
            return None;
        };
        Some(Arc::new(Self {
            app_id: cfg.app_id.trim().to_owned(),
            key,
            client,
            audit,
            host: OnceLock::new(),
        }))
    }

    /// Hands the connector the core's [`Host`] (after the core is built with the connector).
    /// A second call keeps the first.
    pub fn bind_host(&self, host: Arc<dyn Host>) {
        let _ = self.host.set(host);
    }

    /// This connector as the per-thread token service (D16).
    #[must_use]
    pub fn repo_access(self: &Arc<Self>) -> Arc<dyn GithubRepoAccess> {
        self.clone()
    }

    /// This connector as the GitHub read API (WK3).
    #[must_use]
    pub fn api(self: &Arc<Self>) -> Arc<dyn GithubApi> {
        self.clone()
    }

    /// This connector as the core's [`Connector`].
    #[must_use]
    pub fn connector(self: &Arc<Self>) -> Arc<dyn Connector> {
        self.clone()
    }

    pub(crate) fn jwt(&self, now: Timestamp) -> Result<String, ConnectorError> {
        self.key
            .app_jwt(&self.app_id, now)
            .map_err(|error| ConnectorError::Permanent {
                code: "app_key_unusable".to_owned(),
                message: error.to_string(),
            })
    }

    /// A call authenticated as the App (JWT). A 401 means GitHub rejects the App key.
    pub(crate) async fn app_call(
        &self,
        gate: &dyn CallGate,
        installation: u64,
        method: Method,
        segments: &[&str],
        body: Option<&Value>,
        now: Timestamp,
    ) -> Result<Reply, ConnectorError> {
        let jwt = self.jwt(now)?;
        let key = gate_key(installation);
        let via = Via {
            gate,
            key: &key,
            bearer: &jwt,
            now,
        };
        self.client
            .send(&via, method, self.client.url(segments, &[]), body)
            .await
            .map_err(|error| match error {
                ConnectorError::Unauthorized => ConnectorError::Permanent {
                    code: "app_key_rejected".to_owned(),
                    message: "GitHub rejected the App's JWT".to_owned(),
                },
                other => other,
            })
    }

    /// A call with a given installation token.
    pub(crate) async fn token_call(
        &self,
        gate: &dyn CallGate,
        installation: u64,
        token: &SecretString,
        segments: &[&str],
        query: &[(&str, String)],
        now: Timestamp,
    ) -> Result<Reply, ConnectorError> {
        let key = gate_key(installation);
        let via = Via {
            gate,
            key: &key,
            bearer: token.expose_secret(),
            now,
        };
        self.client
            .send(&via, Method::GET, self.client.url(segments, query), None)
            .await
    }

    /// Asks GitHub to stop accepting an installation token: `DELETE /installation/token`,
    /// authenticated as that token. `2xx` and `401` (GitHub already rejects it) are revoked.
    /// The token is never logged.
    pub(crate) async fn revoke_token(
        &self,
        gate: &dyn CallGate,
        installation: u64,
        token: &SecretString,
        now: Timestamp,
    ) -> Result<(), ConnectorError> {
        let key = gate_key(installation);
        let via = Via {
            gate,
            key: &key,
            bearer: token.expose_secret(),
            now,
        };
        match self
            .client
            .send(
                &via,
                Method::DELETE,
                self.client.url(&["installation", "token"], &[]),
                None,
            )
            .await
        {
            Ok(_) | Err(ConnectorError::Unauthorized) => Ok(()),
            Err(other) => Err(other),
        }
    }

    /// A GET with the connection's own token; a 401 tells the core to refresh it.
    pub(crate) async fn get(
        &self,
        cx: &ConnCtx,
        segments: &[&str],
        query: &[(&str, String)],
    ) -> Result<Reply, ConnectorError> {
        let installation =
            installation_of(&cx.connection).ok_or_else(|| ConnectorError::Permanent {
                code: "bad_installation".to_owned(),
                message: "the connection's account is not an installation id".to_owned(),
            })?;
        let token = cx.tokens.access_token().await?;
        match self
            .token_call(&*cx.gate, installation, &token, segments, query, cx.now)
            .await
        {
            Err(ConnectorError::Unauthorized) => {
                cx.tokens.rejected(&token).await;
                Err(ConnectorError::Unauthorized)
            }
            other => other,
        }
    }

    /// Mints an installation token. `repositories` limits it (names without the owner);
    /// `permissions` is the exact set requested.
    pub(crate) async fn mint(
        &self,
        gate: &dyn CallGate,
        installation: u64,
        repositories: Option<&[String]>,
        permissions: &[(&str, &str)],
        now: Timestamp,
    ) -> Result<Minted, ConnectorError> {
        let permissions: serde_json::Map<String, Value> = permissions
            .iter()
            .map(|(k, v)| ((*k).to_owned(), json!(v)))
            .collect();
        let mut body = serde_json::Map::new();
        if let Some(repos) = repositories {
            body.insert("repositories".to_owned(), json!(repos));
        }
        body.insert("permissions".to_owned(), Value::Object(permissions));
        let id = installation.to_string();
        let reply = self
            .app_call(
                gate,
                installation,
                Method::POST,
                &["app", "installations", &id, "access_tokens"],
                Some(&Value::Object(body)),
                now,
            )
            .await?;
        let minted: ApiAccessToken = reply.json()?;
        Ok(Minted {
            token: SecretString::from(minted.token),
            expires_at: minted.expires_at,
            repositories: minted
                .repositories
                .map(|r| r.into_iter().map(|r| r.full_name).collect()),
        })
    }

    /// Every repository the installation (the token) can reach, all pages.
    pub(crate) async fn list_repositories(
        &self,
        gate: &dyn CallGate,
        installation: u64,
        token: &SecretString,
        now: Timestamp,
    ) -> Result<Vec<RepoMeta>, ConnectorError> {
        let mut all = Vec::new();
        for page in 1..=MAX_REPO_PAGES {
            let reply = self
                .token_call(
                    gate,
                    installation,
                    token,
                    &["installation", "repositories"],
                    &[("per_page", "100".to_owned()), ("page", page.to_string())],
                    now,
                )
                .await?;
            let batch: ApiRepositories = reply.json()?;
            all.extend(batch.repositories);
            if !reply.has_next() {
                break;
            }
        }
        Ok(all)
    }

    /// The installation as GitHub describes it now (App JWT).
    pub(crate) async fn installation(
        &self,
        gate: &dyn CallGate,
        installation: u64,
        now: Timestamp,
    ) -> Result<ApiInstallation, ConnectorError> {
        let id = installation.to_string();
        self.app_call(
            gate,
            installation,
            Method::GET,
            &["app", "installations", &id],
            None,
            now,
        )
        .await?
        .json()
    }
}

/// The installation id in a connect `config`: a string or a number.
fn installation_in(config: &serde_json::Map<String, Value>) -> Result<u64, ConnectorError> {
    let bad = || ConnectorError::Permanent {
        code: "bad_config".to_owned(),
        message: "installation_id must be GitHub's numeric installation id".to_owned(),
    };
    match config.get("installation_id") {
        Some(Value::String(s)) => s.trim().parse().map_err(|_| bad()),
        Some(Value::Number(n)) => n.as_u64().ok_or_else(bad),
        _ => Err(bad()),
    }
}

/// The GitHub descriptor (the same with or without an App key).
#[must_use]
pub fn descriptor() -> Descriptor {
    Descriptor {
        id: "github".to_owned(),
        name: "GitHub".to_owned(),
        auth_mode: AuthMode::AppInstallation,
        scope_kinds: vec![ScopeKind::Org],
        config_schema: json!({
            "type": "object",
            "properties": {
                "installation_id": {
                    "anyOf": [
                        {"type": "string", "minLength": 1},
                        {"type": "integer", "minimum": 1}
                    ]
                }
            },
            "required": ["installation_id"],
            "additionalProperties": false
        }),
        secret_names: vec!["webhook_secret".to_owned()],
        required_secrets: vec![],
        streams: vec![
            "github_pull_request".to_owned(),
            "github_branch".to_owned(),
            "github_check_suite".to_owned(),
        ],
        max_body_bytes: MAX_WEBHOOK_BYTES,
        mark: Some("GH".to_owned()),
        logo: None,
    }
}

/// What stands in the catalog when GitHub is not configured (no usable App key): the same
/// descriptor, and a connect that always refuses, so the catalog lists GitHub as "not
/// configured" instead of hiding it.
struct Unconfigured;

impl Connector for Unconfigured {
    fn descriptor(&self) -> Descriptor {
        descriptor()
    }

    fn connect(&self) -> &dyn ConnectHandler {
        self
    }
}

#[async_trait]
impl ConnectHandler for Unconfigured {
    async fn connect(
        &self,
        _cx: &ConnectCtx<'_>,
        _req: &ConnectInput,
    ) -> Result<Discovered, ConnectorError> {
        Err(ConnectorError::Permanent {
            code: "not_configured".to_owned(),
            message: "GitHub is not configured on this server".to_owned(),
        })
    }

    async fn rediscover(&self, _cx: &ConnCtx) -> Result<Rediscovered, ConnectorError> {
        Err(ConnectorError::Permanent {
            code: "not_configured".to_owned(),
            message: "GitHub is not configured on this server".to_owned(),
        })
    }
}

/// The connector the catalog lists while GitHub is not configured ([`GithubConnector::from_config`]
/// answered `None`, or there is no `[integrations.github]`).
#[must_use]
pub fn unconfigured() -> Arc<dyn Connector> {
    Arc::new(Unconfigured)
}

impl Connector for GithubConnector {
    fn descriptor(&self) -> Descriptor {
        descriptor()
    }

    fn webhooks(&self) -> Option<&dyn WebhookSource> {
        Some(self)
    }

    fn sync(&self) -> Option<&dyn SyncSource> {
        Some(self)
    }

    fn refresher(&self) -> Option<&dyn TokenRefresher> {
        Some(self)
    }

    fn token_revoker(&self) -> Option<&dyn TokenRevoker> {
        Some(self)
    }

    fn connect(&self) -> &dyn ConnectHandler {
        self
    }
}

#[async_trait]
impl ConnectHandler for GithubConnector {
    async fn connect(
        &self,
        cx: &ConnectCtx<'_>,
        req: &ConnectInput,
    ) -> Result<Discovered, ConnectorError> {
        let installation = installation_in(&req.config)?;
        // The provider refusing the App or the installation is a refused connection.
        let refused = |error: ConnectorError| match error {
            ConnectorError::NotFound => {
                ConnectorError::InvalidGrant("the installation was not found".to_owned())
            }
            ConnectorError::Permanent { code, message } if code != "bad_response" => {
                ConnectorError::InvalidGrant(format!("{code}: {message}"))
            }
            other => other,
        };
        let described = self
            .installation(&*cx.gate, installation, cx.now)
            .await
            .map_err(refused)?;
        let minted = self
            .mint(&*cx.gate, installation, None, READ_PERMISSIONS, cx.now)
            .await
            .map_err(refused)?;
        let repos = self
            .list_repositories(&*cx.gate, installation, &minted.token, cx.now)
            .await
            .map_err(refused)?;
        let mut scopes: Vec<String> = described
            .permissions
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|level| format!("{k}:{level}")))
            .collect();
        scopes.sort();
        Ok(Discovered {
            external_account_id: installation.to_string(),
            display_name: described.account.login.clone(),
            granted_scopes: scopes,
            metadata: build_metadata(
                installation,
                &described.account.login,
                &described.account.kind,
                described.suspended_at.as_deref(),
                &repos,
            ),
            credentials: vec![InitialCredential {
                kind: CredentialKind::AppInstallation,
                secret: minted.token,
                access_expires_at: Some(minted.expires_at),
                refresh_expires_at: None,
            }],
        })
    }

    async fn rediscover(&self, cx: &ConnCtx) -> Result<Rediscovered, ConnectorError> {
        let installation =
            installation_of(&cx.connection).ok_or_else(|| ConnectorError::Permanent {
                code: "bad_installation".to_owned(),
                message: "the connection's account is not an installation id".to_owned(),
            })?;
        let described = match self.installation(&*cx.gate, installation, cx.now).await {
            Ok(d) => d,
            Err(ConnectorError::NotFound) => {
                return Err(ConnectorError::Revoked("installation_not_found".to_owned()));
            }
            Err(other) => return Err(other),
        };
        if described.suspended_at.is_some() {
            // A suspended installation cannot list repositories: keep the stored ones.
            let mut metadata = cx.connection.metadata.clone();
            if let Some(map) = metadata.as_object_mut() {
                map.insert("suspended_at".to_owned(), json!(described.suspended_at));
            }
            return Ok(Rediscovered {
                status: Status::Paused,
                detail: Some("suspended".to_owned()),
                metadata,
            });
        }
        let token = cx.tokens.access_token().await?;
        let repos = match self
            .list_repositories(&*cx.gate, installation, &token, cx.now)
            .await
        {
            Err(ConnectorError::Unauthorized) => {
                cx.tokens.rejected(&token).await;
                return Err(ConnectorError::Unauthorized);
            }
            other => other?,
        };
        Ok(Rediscovered {
            status: Status::Active,
            detail: None,
            metadata: build_metadata(
                installation,
                &described.account.login,
                &described.account.kind,
                None,
                &repos,
            ),
        })
    }
}

#[async_trait]
impl TokenRefresher for GithubConnector {
    async fn refresh(
        &self,
        cx: &RefreshCtx<'_>,
        _current: Option<&SecretString>,
    ) -> Result<IssuedToken, ConnectorError> {
        let installation =
            installation_of(cx.connection).ok_or_else(|| ConnectorError::Permanent {
                code: "bad_installation".to_owned(),
                message: "the connection's account is not an installation id".to_owned(),
            })?;
        let minted = self
            .mint(&*cx.gate, installation, None, READ_PERMISSIONS, cx.now)
            .await
            .map_err(|error| match error {
                ConnectorError::NotFound => {
                    ConnectorError::Revoked("installation_not_found".to_owned())
                }
                other => other,
            })?;
        Ok(IssuedToken {
            token: minted.token,
            expires_at: Some(minted.expires_at),
            refresh_token: None,
            refresh_expires_at: None,
            scopes: Vec::new(),
        })
    }
}

/// A system context fixed at `now`, for the host calls a connector makes from a [`ConnCtx`]
/// (a webhook delivery, a sweep).
pub(crate) fn system_ctx(now: Timestamp) -> Ctx {
    Ctx::system("integrations", Arc::new(ManualClock::new(now)))
}

#[async_trait]
impl TokenRevoker for GithubConnector {
    async fn revoke_tracked(
        &self,
        cx: &ConnCtx,
        token: &SecretString,
    ) -> Result<(), ConnectorError> {
        let installation =
            installation_of(&cx.connection).ok_or_else(|| ConnectorError::Permanent {
                code: "bad_installation".to_owned(),
                message: "the connection's account is not an installation id".to_owned(),
            })?;
        self.revoke_token(&*cx.gate, installation, token, cx.now)
            .await
    }

    async fn stale_tracked(
        &self,
        cx: &ConnCtx,
        live: &[TrackedToken],
    ) -> Result<Vec<Uuid>, ConnectorError> {
        let info = self.refresh_repositories(&system_ctx(cx.now), cx).await?;
        let repos = repos_of(&info);
        Ok(unsafe_restricted_ids(&repos, live))
    }
}
