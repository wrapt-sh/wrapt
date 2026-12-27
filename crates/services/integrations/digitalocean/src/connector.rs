//! The connector: descriptor, discovery, re-discovery and the stand-in without a client.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use http::Method;
use serde_json::{Value, json};
use wrapt_integrations_api::dto::{AuthMode, Descriptor, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    ConnCtx, ConnectCtx, ConnectHandler, ConnectInput, Connector, ConnectorError, Discovered, Host,
    OAuthProvider, Rediscovered, TokenRefresher,
};

use crate::client::{Client, Via};
use crate::config::{DigitalOceanBuildError, DigitalOceanSettings};
use crate::model::{Account, AccountReply};

/// The provider id.
pub const PROVIDER: &str = "digitalocean";

/// The DigitalOcean connector. One value serves as the [`Connector`] the core registers and as
/// the [`CloudServers`](wrapt_integrations_api::CloudServers) Threads calls.
pub struct DigitalOceanConnector {
    settings: DigitalOceanSettings,
    client: Client,
    host: OnceLock<Arc<dyn Host>>,
}

impl std::fmt::Debug for DigitalOceanConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DigitalOceanConnector")
            .field("client_id", &self.settings.client_id)
            .finish_non_exhaustive()
    }
}

/// The DigitalOcean descriptor (the same with or without an OAuth client).
#[must_use]
pub fn descriptor() -> Descriptor {
    Descriptor {
        id: PROVIDER.to_owned(),
        name: "DigitalOcean".to_owned(),
        auth_mode: AuthMode::Oauth2,
        scope_kinds: vec![ScopeKind::Org, ScopeKind::User],
        config_schema: json!({"type": "object", "additionalProperties": false}),
        secret_names: vec![],
        required_secrets: vec![],
        streams: vec![],
        max_body_bytes: 1024 * 1024,
        mark: Some("DO".to_owned()),
        logo: None,
    }
}

impl DigitalOceanConnector {
    /// The connector for `settings`.
    ///
    /// # Errors
    /// [`DigitalOceanBuildError::Invalid`] for an unusable setting,
    /// [`DigitalOceanBuildError::Client`] when the TLS stack cannot start.
    pub fn new(settings: DigitalOceanSettings) -> Result<Arc<Self>, DigitalOceanBuildError> {
        settings.validate()?;
        let client = Client::new().ok_or(DigitalOceanBuildError::Client)?;
        Ok(Arc::new(Self {
            settings,
            client,
            host: OnceLock::new(),
        }))
    }

    /// Hands the connector the core's [`Host`] (after the core is built with the connector).
    /// A second call keeps the first.
    pub fn bind_host(&self, host: Arc<dyn Host>) {
        let _ = self.host.set(host);
    }

    /// This connector as the core's [`Connector`].
    #[must_use]
    pub fn connector(self: &Arc<Self>) -> Arc<dyn Connector> {
        self.clone()
    }

    pub(crate) fn settings(&self) -> &DigitalOceanSettings {
        &self.settings
    }

    pub(crate) fn client(&self) -> &Client {
        &self.client
    }

    pub(crate) fn host(&self) -> Option<&Arc<dyn Host>> {
        self.host.get()
    }
}

impl Connector for DigitalOceanConnector {
    fn descriptor(&self) -> Descriptor {
        descriptor()
    }

    fn refresher(&self) -> Option<&dyn TokenRefresher> {
        Some(self)
    }

    fn oauth(&self) -> Option<&dyn OAuthProvider> {
        Some(self)
    }

    fn connect(&self) -> &dyn ConnectHandler {
        self
    }
}

/// The account's label for people: "Example Team (ops@example.com)", or the email alone.
fn label_of(account: &Account) -> String {
    let email = account.email.clone().unwrap_or_default();
    let team = account
        .team
        .as_ref()
        .and_then(|t| t.name.clone())
        .filter(|n| !n.trim().is_empty());
    match (team, email.is_empty()) {
        (Some(team), false) => format!("{team} ({email})"),
        (Some(team), true) => team,
        (None, false) => email,
        (None, true) => "DigitalOcean account".to_owned(),
    }
}

fn metadata_of(account: &Account) -> Value {
    let mut metadata = json!({
        "label": label_of(account),
        "account_uuid": account.uuid,
    });
    if let Some(email) = &account.email {
        metadata["email"] = json!(email);
    }
    if let Some(team) = &account.team {
        metadata["team_uuid"] = json!(team.uuid);
        if let Some(name) = &team.name {
            metadata["team_name"] = json!(name);
        }
    }
    metadata
}

fn account_id_of(account: &Account) -> Result<String, ConnectorError> {
    let id = account
        .team
        .as_ref()
        .map(|t| t.uuid.clone())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| account.uuid.clone());
    if id.is_empty() {
        return Err(ConnectorError::Permanent {
            code: "bad_response".to_owned(),
            message: "the account carries no id".to_owned(),
        });
    }
    Ok(id)
}

fn rejected(error: ConnectorError) -> ConnectorError {
    match error {
        ConnectorError::Unauthorized => {
            ConnectorError::InvalidGrant("digitalocean_token_rejected".to_owned())
        }
        other => other,
    }
}

#[async_trait]
impl ConnectHandler for DigitalOceanConnector {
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
        let url = Client::url(&self.settings.api_base_url, &["account"], &[]);
        let reply = self
            .client
            .bearer(
                Via {
                    gate: cx.gate.as_ref(),
                    now: cx.now,
                },
                Method::GET,
                url,
                token,
                None,
            )
            .await
            .map_err(rejected)?;
        let account = reply.json::<AccountReply>()?.account;
        Ok(Discovered {
            display_name: label_of(&account),
            metadata: metadata_of(&account),
            external_account_id: account_id_of(&account)?,
            // The core fills the granted scopes from the token response.
            granted_scopes: vec![],
            credentials: vec![],
        })
    }

    async fn rediscover(&self, cx: &ConnCtx) -> Result<Rediscovered, ConnectorError> {
        let url = Client::url(&self.settings.api_base_url, &["account"], &[]);
        let reply = self
            .client
            .with_tokens(
                cx.tokens.as_ref(),
                Via {
                    gate: cx.gate.as_ref(),
                    now: cx.now,
                },
                Method::GET,
                &url,
                None,
            )
            .await
            .map_err(rejected)?;
        let account = reply.json::<AccountReply>()?.account;
        let mut metadata = cx.connection.metadata.clone();
        if !metadata.is_object() {
            metadata = json!({});
        }
        if let (Some(target), Some(fresh)) = (
            metadata.as_object_mut(),
            metadata_of(&account).as_object().cloned(),
        ) {
            target.extend(fresh);
        }
        Ok(Rediscovered {
            status: Status::Active,
            detail: None,
            metadata,
        })
    }
}

/// The stand-in when the server has no DigitalOcean OAuth app: the same descriptor, no OAuth, so
/// the core answers `provider_not_configured`.
struct Unconfigured;

impl Connector for Unconfigured {
    fn descriptor(&self) -> Descriptor {
        descriptor()
    }

    fn connect(&self) -> &dyn ConnectHandler {
        self
    }
}

fn not_configured() -> ConnectorError {
    ConnectorError::Permanent {
        code: "not_configured".to_owned(),
        message: "DigitalOcean is not configured on this server".to_owned(),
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

/// The connector to register when the server has no DigitalOcean OAuth app.
#[must_use]
pub fn unconfigured() -> Arc<dyn Connector> {
    Arc::new(Unconfigured)
}
