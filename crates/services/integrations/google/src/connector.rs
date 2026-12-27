//! The connector: descriptor, discovery, re-discovery and the stand-in without a client.

use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::Method;
use secrecy::SecretString;
use serde_json::{Value, json};
use wrapt_integrations_api::dto::{AuthMode, Descriptor, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    ActionSink, ConnCtx, ConnectCtx, ConnectHandler, ConnectInput, Connector, ConnectorError,
    CredentialKind, Discovered, Host, InitialCredential, OAuthProvider, Rediscovered, SyncSource,
    TokenRefresher, WebhookSource,
};

use crate::client::{Client, Reply, Surface, Via};
use crate::config::{GoogleBuildError, GoogleSettings};
use crate::model::UserInfo;

/// The provider id.
pub const PROVIDER: &str = "google";
/// The calendar stream.
pub const STREAM: &str = "google_calendar_event";
/// The Meet recordings stream (CC1b D6).
pub const MEET_STREAM: &str = "google_meet_recording";

/// The Google per-user calendar connector. One value serves as the [`Connector`] the core
/// registers.
pub struct GoogleConnector {
    settings: GoogleSettings,
    client: Client,
    host: OnceLock<Arc<dyn Host>>,
}

impl std::fmt::Debug for GoogleConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleConnector")
            .field("client_id", &self.settings.client_id)
            .finish_non_exhaustive()
    }
}

/// The Google descriptor (the same with or without an OAuth client).
#[must_use]
pub fn descriptor() -> Descriptor {
    Descriptor {
        id: PROVIDER.to_owned(),
        name: "Google Calendar".to_owned(),
        auth_mode: AuthMode::Oauth2,
        scope_kinds: vec![ScopeKind::User],
        config_schema: json!({"type": "object", "additionalProperties": false}),
        secret_names: vec![],
        required_secrets: vec![],
        streams: vec![STREAM.to_owned(), MEET_STREAM.to_owned()],
        max_body_bytes: 1024 * 1024,
        mark: Some("G".to_owned()),
        logo: None,
    }
}

impl GoogleConnector {
    /// The connector for `settings`.
    ///
    /// # Errors
    /// [`GoogleBuildError::Invalid`] for an unusable setting, [`GoogleBuildError::Client`] when
    /// the TLS stack cannot start.
    pub fn new(settings: GoogleSettings) -> Result<Arc<Self>, GoogleBuildError> {
        settings.validate()?;
        let client = Client::new().ok_or(GoogleBuildError::Client)?;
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

    /// The settings.
    #[must_use]
    pub fn settings(&self) -> &GoogleSettings {
        &self.settings
    }

    /// The HTTP client.
    #[must_use]
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// The bound [`Host`], once the composition has set it.
    #[must_use]
    pub fn host(&self) -> Option<&Arc<dyn Host>> {
        self.host.get()
    }
}

impl Connector for GoogleConnector {
    fn descriptor(&self) -> Descriptor {
        descriptor()
    }

    fn webhooks(&self) -> Option<&dyn WebhookSource> {
        Some(self)
    }

    fn refresher(&self) -> Option<&dyn TokenRefresher> {
        Some(self)
    }

    fn oauth(&self) -> Option<&dyn OAuthProvider> {
        Some(self)
    }

    fn sync(&self) -> Option<&dyn SyncSource> {
        Some(self)
    }

    fn actions(&self) -> Option<&dyn ActionSink> {
        Some(self)
    }

    fn connect(&self) -> &dyn ConnectHandler {
        self
    }
}

fn metadata_of(info: &UserInfo) -> Value {
    let mut metadata = json!({
        "email": info.email,
        "email_verified": info.email_verified.unwrap_or(false),
    });
    if let Some(hd) = &info.hd {
        metadata["hd"] = json!(hd);
    }
    metadata
}

/// The `userinfo` answer.
fn parse_info(reply: &Reply) -> Result<UserInfo, ConnectorError> {
    let info: UserInfo = reply.json()?;
    if info.sub.is_empty() {
        return Err(ConnectorError::Permanent {
            code: "bad_response".to_owned(),
            message: "userinfo carries no account id".to_owned(),
        });
    }
    Ok(info)
}

fn new_webhook_secret() -> Result<SecretString, ConnectorError> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| ConnectorError::Transient("no random source".to_owned()))?;
    Ok(SecretString::from(URL_SAFE_NO_PAD.encode(bytes)))
}

#[async_trait]
impl ConnectHandler for GoogleConnector {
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
        let reply = self
            .client
            .bearer(
                Via {
                    gate: cx.gate.as_ref(),
                    now: cx.now,
                },
                Surface::Account,
                Method::GET,
                self.settings.userinfo_url.clone(),
                token,
                None,
            )
            .await
            .map_err(|error| match error {
                ConnectorError::Unauthorized => {
                    ConnectorError::InvalidGrant("google_token_rejected".to_owned())
                }
                other => other,
            })?;
        let info = parse_info(&reply)?;
        Ok(Discovered {
            display_name: info
                .email
                .clone()
                .unwrap_or_else(|| "Google account".to_owned()),
            metadata: metadata_of(&info),
            external_account_id: info.sub,
            // The core fills the granted scopes from the token response.
            granted_scopes: vec![],
            credentials: vec![InitialCredential {
                kind: CredentialKind::WebhookSecret,
                secret: new_webhook_secret()?,
                access_expires_at: None,
                refresh_expires_at: None,
            }],
        })
    }

    async fn rediscover(&self, cx: &ConnCtx) -> Result<Rediscovered, ConnectorError> {
        let rejected = |error: ConnectorError| match error {
            ConnectorError::Unauthorized => {
                ConnectorError::InvalidGrant("google_token_rejected".to_owned())
            }
            other => other,
        };
        let via = Via {
            gate: cx.gate.as_ref(),
            now: cx.now,
        };
        let reply = self
            .client
            .with_tokens(
                cx.tokens.as_ref(),
                via,
                Surface::Account,
                Method::GET,
                &self.settings.userinfo_url,
                None,
            )
            .await
            .map_err(rejected)?;
        let info = parse_info(&reply)?;
        // The grant can outlive calendar access (the person removed the scope): probe it.
        let probe = Client::url(
            &self.settings.api_base_url,
            &["calendar", "v3", "calendars", "primary", "events"],
            &[("maxResults", "1".to_owned())],
        );
        self.client
            .with_tokens(
                cx.tokens.as_ref(),
                via,
                Surface::Calendar,
                Method::GET,
                &probe,
                None,
            )
            .await
            .map_err(rejected)?;
        let mut metadata = cx.connection.metadata.clone();
        if !metadata.is_object() {
            metadata = json!({});
        }
        if let (Some(target), Some(fresh)) = (
            metadata.as_object_mut(),
            metadata_of(&info).as_object().cloned(),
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

/// The stand-in when the server has no Google OAuth client: the same descriptor, no OAuth, so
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
        message: "Google is not configured on this server".to_owned(),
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

/// The connector to register when the server has no Google OAuth client.
#[must_use]
pub fn unconfigured() -> Arc<dyn Connector> {
    Arc::new(Unconfigured)
}
