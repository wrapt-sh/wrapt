//! The connector: descriptor, connect (the refresh token is exchanged and validated with read
//! calls) and rediscover.
//!
//! One secret per connection (`ads_refresh_token`, an OAuth refresh token for the `adwords` scope that
//! the admin created for the company's Google Cloud project). The API-key token source hands it
//! out as the connection's token; the connector exchanges it for access tokens itself
//! ([`crate::oauth`]). Org scope: ad accounts belong to the company, not a person.

use std::sync::Arc;

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use url::Url;
use wrapt_core::time::Clock;
use wrapt_integrations_api::ads::AdImportHandle;
use wrapt_integrations_api::dto::{AuthMode, Descriptor, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    CallGate, ConnCtx, ConnectCtx, ConnectHandler, ConnectInput, Connector, ConnectorError,
    Discovered, Rediscovered, SyncSource, TokenSource,
};

use crate::client::{Client, Via};
use crate::config::{GoogleAdsConfig, config_schema, validate_base_url};
use crate::discovery::{Discovery, discover};
use crate::oauth::TokenExchange;
use crate::sync::STREAM;

/// The provider id.
pub const PROVIDER_ID: &str = "google_ads";
/// The only scope the connector needs (Google Ads has no read-only OAuth scope; read-only is
/// enforced by what the connector calls).
pub const SCOPE: &str = "https://www.googleapis.com/auth/adwords";
/// The secret's name.
pub const SECRET: &str = "ads_refresh_token";

/// The server settings of the connector (`[integrations.google_ads]`).
#[derive(Clone)]
pub struct GoogleAdsSettings {
    /// The API base URL (`https`, or `http` on loopback).
    pub api_base_url: Url,
    /// The OAuth token endpoint (`https`, or `http` on loopback).
    pub token_url: Url,
    /// The OAuth client id of the company's Cloud project.
    pub client_id: String,
    /// The OAuth client secret.
    pub client_secret: SecretString,
}

impl std::fmt::Debug for GoogleAdsSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleAdsSettings")
            .field("api_base_url", &self.api_base_url.as_str())
            .field("token_url", &self.token_url.as_str())
            .finish_non_exhaustive()
    }
}

/// The Google Ads connector. One value is the [`Connector`] the core registers.
pub struct GoogleAdsConnector {
    pub(crate) client: Client,
    pub(crate) base: Url,
    // Campaigns' request port and the clock for its system context (used by the stream).
    pub(crate) ads: AdImportHandle,
    pub(crate) clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for GoogleAdsConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleAdsConnector")
            .field("base", &self.base.as_str())
            .finish_non_exhaustive()
    }
}

impl GoogleAdsConnector {
    /// The connector for `settings`, or `None` (with a warning) when a URL is unusable, the OAuth
    /// client is not configured or the TLS stack cannot start: Google Ads is then "not
    /// configured". `ads` is the late handle to Campaigns' request port; `clock` stamps the
    /// system context the port is called with.
    #[must_use]
    pub fn new(
        settings: GoogleAdsSettings,
        ads: AdImportHandle,
        clock: Arc<dyn Clock>,
    ) -> Option<Arc<Self>> {
        for (name, url) in [
            ("base URL", &settings.api_base_url),
            ("token URL", &settings.token_url),
        ] {
            if let Err(reason) = validate_base_url(url) {
                tracing::warn!(
                    reason,
                    "Google Ads is not configured: the {name} is unusable"
                );
                return None;
            }
        }
        if settings.client_id.trim().is_empty()
            || settings.client_secret.expose_secret().trim().is_empty()
        {
            tracing::warn!("Google Ads is not configured: the OAuth client is not set");
            return None;
        }
        let exchange = TokenExchange::new(
            settings.token_url,
            settings.client_id,
            settings.client_secret,
        )?;
        let Some(client) = Client::new(exchange) else {
            tracing::warn!("Google Ads is not configured: the HTTP client cannot start");
            return None;
        };
        Some(Arc::new(Self {
            client,
            base: settings.api_base_url,
            ads,
            clock,
        }))
    }

    /// This connector as the core's [`Connector`].
    #[must_use]
    pub fn connector(self: &Arc<Self>) -> Arc<dyn Connector> {
        self.clone()
    }

    /// The limiter key (and access-token cache key) of a connection.
    pub(crate) fn gate_key(conn: &ConnCtx) -> String {
        format!("google_ads:{}", conn.connection.id.as_uuid())
    }
}

/// A `Permanent` `bad_config` error.
pub(crate) fn bad_config(message: impl Into<String>) -> ConnectorError {
    ConnectorError::Permanent {
        code: "bad_config".to_owned(),
        message: message.into(),
    }
}

/// The secret the caller just sent, as a [`TokenSource`] for the connect calls.
struct SentToken(SecretString);

#[async_trait]
impl TokenSource for SentToken {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        Ok(self.0.clone())
    }

    async fn rejected(&self, _used: &SecretString) {}
}

impl Connector for GoogleAdsConnector {
    fn descriptor(&self) -> Descriptor {
        Descriptor {
            id: PROVIDER_ID.to_owned(),
            name: "Google Ads".to_owned(),
            auth_mode: AuthMode::ApiKey,
            scope_kinds: vec![ScopeKind::Org],
            config_schema: config_schema(),
            secret_names: vec![SECRET.to_owned()],
            required_secrets: vec![SECRET.to_owned()],
            streams: vec![STREAM.to_owned()],
            max_body_bytes: 1024,
            mark: Some("Gg".to_owned()),
            logo: None,
        }
    }

    fn sync(&self) -> Option<&dyn SyncSource> {
        Some(self)
    }

    fn connect(&self) -> &dyn ConnectHandler {
        self
    }
}

fn metadata(found: &Discovery) -> Value {
    json!({"accounts": found.accounts.iter().map(crate::discovery::Account::to_json).collect::<Vec<_>>()})
}

/// The id that names the connection: the configured manager, else the lowest accessible id.
fn external_id(cfg: &GoogleAdsConfig, found: &Discovery) -> Option<String> {
    cfg.login_customer_id
        .clone()
        .or_else(|| found.accessible.iter().min().cloned())
}

#[async_trait]
impl ConnectHandler for GoogleAdsConnector {
    async fn connect(
        &self,
        cx: &ConnectCtx<'_>,
        req: &ConnectInput,
    ) -> Result<Discovered, ConnectorError> {
        let cfg = GoogleAdsConfig::parse(&Value::Object(req.config.clone())).map_err(bad_config)?;
        let token = req
            .secrets
            .get(SECRET)
            .filter(|t| !t.expose_secret().trim().is_empty())
            .ok_or_else(|| ConnectorError::Permanent {
                code: "missing_secret".to_owned(),
                message: "the refresh token is required".to_owned(),
            })?;
        let tokens = SentToken(token.clone());
        let gate: &dyn CallGate = &*cx.gate;
        let via = Via {
            base: &self.base,
            gate,
            tokens: &tokens,
            now: cx.now,
            gate_key: "google_ads:connect",
            login_customer_id: cfg.login_customer_id.as_deref(),
        };
        let found = discover(&self.client, via).await?;
        let id = external_id(&cfg, &found).ok_or_else(|| ConnectorError::Permanent {
            code: "no_accounts".to_owned(),
            message: "the refresh token reaches no Google Ads account".to_owned(),
        })?;
        let name = found
            .names
            .iter()
            .find(|(n, _)| *n == id)
            .map(|(_, name)| name.as_str())
            .filter(|n| !n.is_empty())
            .unwrap_or(&id);
        Ok(Discovered {
            display_name: format!("Google Ads \u{b7} {name}"),
            external_account_id: id.clone(),
            granted_scopes: vec![SCOPE.to_owned()],
            metadata: metadata(&found),
            credentials: Vec::new(),
        })
    }

    async fn rediscover(&self, cx: &ConnCtx) -> Result<Rediscovered, ConnectorError> {
        let cfg = GoogleAdsConfig::parse(&cx.connection.config).map_err(bad_config)?;
        let key = Self::gate_key(cx);
        let via = Via::of(&self.base, cx, &key, cfg.login_customer_id.as_deref());
        let found = discover(&self.client, via).await?;
        Ok(Rediscovered {
            status: Status::Active,
            detail: found
                .accessible
                .is_empty()
                .then(|| "the refresh token reaches no Google Ads account".to_owned()),
            metadata: metadata(&found),
        })
    }
}
