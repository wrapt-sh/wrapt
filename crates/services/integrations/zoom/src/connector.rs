//! The connector: descriptor, connect, rediscover and the shared state of the sync
//! ([`sync`](crate::sync)), the refresher ([`token`](crate::token)) and the domain read
//! ([`recordings`](crate::recordings)).
//!
//! One Zoom account per server: the Server-to-Server OAuth app's credentials are static app
//! secrets in server configuration, so the organization connection has only the account id in
//! its `config` and no secret of its own. Its access token is minted on demand and stored as an
//! `app_installation` credential (the GitHub App pattern).

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use serde_json::{Value, json};
use wrapt_integrations_api::dto::{AuthMode, Descriptor, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    ConnCtx, ConnectCtx, ConnectHandler, ConnectInput, Connector, ConnectorError, CredentialKind,
    Discovered, Host, InitialCredential, Rediscovered, SyncSource, TokenRefresher,
};

use crate::client::{Client, Via};
use crate::config::ZoomSettings;
use crate::sync::STREAM;

/// The provider id.
pub const PROVIDER: &str = "zoom";

/// The Zoom connector. One value serves as the [`Connector`] the core registers and as the
/// [`ZoomRecordings`](wrapt_integrations_api::domain::ZoomRecordings) the Meetings module
/// reads through ([`recordings`](Self::recordings)).
pub struct ZoomConnector {
    pub(crate) client: Client,
    pub(crate) settings: ZoomSettings,
    pub(crate) host: OnceLock<Arc<dyn Host>>,
}

impl std::fmt::Debug for ZoomConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZoomConnector")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

/// The Zoom descriptor (the same with or without server credentials).
#[must_use]
pub fn descriptor() -> Descriptor {
    Descriptor {
        id: PROVIDER.to_owned(),
        name: "Zoom".to_owned(),
        auth_mode: AuthMode::AppInstallation,
        scope_kinds: vec![ScopeKind::Org],
        config_schema: json!({
            "type": "object",
            "properties": {"account_id": {"type": "string", "minLength": 1}},
            "required": ["account_id"],
            "additionalProperties": false
        }),
        secret_names: vec![],
        required_secrets: vec![],
        streams: vec![STREAM.to_owned()],
        max_body_bytes: 1024,
        mark: None,
        logo: None,
    }
}

impl ZoomConnector {
    /// The connector for `settings`, or `None` (with a warning) when a URL is unusable or the TLS
    /// stack cannot start: Zoom is then "not configured" and the server runs without it.
    #[must_use]
    pub fn new(settings: ZoomSettings) -> Option<Arc<Self>> {
        if let Err(reason) = settings.validate() {
            tracing::warn!(reason, "Zoom is not configured: a setting is unusable");
            return None;
        }
        let Some(client) = Client::new() else {
            tracing::warn!("Zoom is not configured: the HTTP client cannot start");
            return None;
        };
        Some(Arc::new(Self {
            client,
            settings,
            host: OnceLock::new(),
        }))
    }

    /// Hands the connector the core's [`Host`] (after the core is built with the connector). A
    /// second call keeps the first.
    pub fn bind_host(&self, host: Arc<dyn Host>) {
        let _ = self.host.set(host);
    }

    /// This connector as the core's [`Connector`].
    #[must_use]
    pub fn connector(self: &Arc<Self>) -> Arc<dyn Connector> {
        self.clone()
    }

    /// This connector as the recordings read API of the Meetings module.
    #[must_use]
    pub fn recordings(self: &Arc<Self>) -> Arc<dyn wrapt_integrations_api::domain::ZoomRecordings> {
        self.clone()
    }

    /// The settings.
    #[must_use]
    pub fn settings(&self) -> &ZoomSettings {
        &self.settings
    }

    pub(crate) fn via<'a>(&'a self, conn: &'a ConnCtx) -> Via<'a> {
        Via::of(&self.settings.base_url, conn)
    }
}

/// A `Permanent` `bad_config` error.
pub(crate) fn bad_config(message: impl Into<String>) -> ConnectorError {
    ConnectorError::Permanent {
        code: "bad_config".to_owned(),
        message: message.into(),
    }
}

impl Connector for ZoomConnector {
    fn descriptor(&self) -> Descriptor {
        descriptor()
    }

    fn sync(&self) -> Option<&dyn SyncSource> {
        Some(self)
    }

    fn refresher(&self) -> Option<&dyn TokenRefresher> {
        Some(self)
    }

    fn connect(&self) -> &dyn ConnectHandler {
        self
    }
}

#[async_trait]
impl ConnectHandler for ZoomConnector {
    async fn connect(
        &self,
        cx: &ConnectCtx<'_>,
        req: &ConnectInput,
    ) -> Result<Discovered, ConnectorError> {
        let account = req
            .config
            .get("account_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .ok_or_else(|| bad_config("account_id is required"))?;
        if account != self.settings.account_id {
            return Err(bad_config(
                "account_id is not the Zoom account this server is configured for",
            ));
        }
        // Minting proves the app's credentials; a refused app is a refused connection.
        let minted = self.mint(&*cx.gate, cx.now).await?;
        Ok(Discovered {
            external_account_id: account.to_owned(),
            display_name: "Zoom".to_owned(),
            granted_scopes: minted.scopes,
            metadata: json!({}),
            credentials: vec![InitialCredential {
                kind: CredentialKind::AppInstallation,
                secret: minted.token,
                access_expires_at: Some(minted.expires_at),
                refresh_expires_at: None,
            }],
        })
    }

    async fn rediscover(&self, cx: &ConnCtx) -> Result<Rediscovered, ConnectorError> {
        // One cheap read proves the token and the app's scopes. A refused app is `InvalidGrant`
        // from the client: the core moves the connection to `needs_reauth`.
        let via = self.via(cx);
        self.client.list_users(&via, None).await?;
        Ok(Rediscovered {
            status: Status::Active,
            detail: None,
            metadata: cx.connection.metadata.clone(),
        })
    }
}

#[derive(Debug)]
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
            message: "Zoom is not configured on this server".to_owned(),
        })
    }

    async fn rediscover(&self, _cx: &ConnCtx) -> Result<Rediscovered, ConnectorError> {
        Err(ConnectorError::Permanent {
            code: "not_configured".to_owned(),
            message: "Zoom is not configured on this server".to_owned(),
        })
    }
}

/// The connector the catalog lists while Zoom is not configured (no `[integrations.zoom]`, an
/// incomplete one, or an unusable URL): the same descriptor, and a connect that always refuses.
#[must_use]
pub fn unconfigured() -> Arc<dyn Connector> {
    Arc::new(Unconfigured)
}
