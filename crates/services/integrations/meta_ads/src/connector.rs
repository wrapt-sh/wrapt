//! The connector: descriptor, connect (the token is validated with a read call) and rediscover.
//!
//! One access token per connection (`access_token`, a system-user or long-lived token with the
//! `ads_read` scope only). Org scope: ad accounts belong to the company, not a person.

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

use crate::config::{MetaConfig, config_schema, validate_base_url};
use crate::graph::{ApiError, Client, Reader, Via, url as graph_url};
use crate::sync::STREAM;

/// The provider id.
pub const PROVIDER_ID: &str = "meta_ads";
/// The only scope the connector needs and uses.
pub const SCOPE: &str = "ads_read";
/// The secret's name.
pub const SECRET: &str = "access_token";
/// The fields read for an ad account.
pub(crate) const ACCOUNT_FIELDS: &str = "account_id,name,currency,timezone_name,account_status";

/// The Meta Ads connector. One value is the [`Connector`] the core registers.
pub struct MetaAdsConnector {
    pub(crate) client: Client,
    pub(crate) base: Url,
    pub(crate) ads: AdImportHandle,
    pub(crate) clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for MetaAdsConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetaAdsConnector")
            .field("base", &self.base.as_str())
            .finish_non_exhaustive()
    }
}

impl MetaAdsConnector {
    /// The connector for the Graph API at `base` (`https`, or `http` on loopback), or `None` (with
    /// a warning) when the URL is unusable or the TLS stack cannot start: Meta Ads is then "not
    /// configured". `ads` is the late handle to Campaigns' request port; `clock` stamps the
    /// system context the port is called with.
    #[must_use]
    pub fn new(base: Url, ads: AdImportHandle, clock: Arc<dyn Clock>) -> Option<Arc<Self>> {
        if let Err(reason) = validate_base_url(&base) {
            tracing::warn!(
                reason,
                "Meta Ads is not configured: the base URL is unusable"
            );
            return None;
        }
        let Some(client) = Client::new() else {
            tracing::warn!("Meta Ads is not configured: the HTTP client cannot start");
            return None;
        };
        Some(Arc::new(Self {
            client,
            base,
            ads,
            clock,
        }))
    }

    /// This connector as the core's [`Connector`].
    #[must_use]
    pub fn connector(self: &Arc<Self>) -> Arc<dyn Connector> {
        self.clone()
    }

    /// The limiter key of a connection.
    pub(crate) fn gate_key(conn: &ConnCtx) -> String {
        format!("meta_ads:{}", conn.connection.id.as_uuid())
    }
}

/// A `Permanent` `bad_config` error.
pub(crate) fn bad_config(message: impl Into<String>) -> ConnectorError {
    ConnectorError::Permanent {
        code: "bad_config".to_owned(),
        message: message.into(),
    }
}

/// The token the caller just sent, as a [`TokenSource`] for the connect calls.
struct SentToken(SecretString);

#[async_trait]
impl TokenSource for SentToken {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        Ok(self.0.clone())
    }

    async fn rejected(&self, _used: &SecretString) {}
}

/// `GET /me/adaccounts` rows (id, name, currency) from a reader.
pub(crate) async fn list_accounts(reader: &mut Reader<'_>) -> Result<Vec<Value>, ApiError> {
    let first = graph_url(
        &reader.base().clone(),
        &["me", "adaccounts"],
        &[
            ("fields", ACCOUNT_FIELDS.to_owned()),
            ("limit", "100".to_owned()),
        ],
    );
    Ok(reader.pages(first, 20).await?.0)
}

impl Connector for MetaAdsConnector {
    fn descriptor(&self) -> Descriptor {
        Descriptor {
            id: PROVIDER_ID.to_owned(),
            name: "Meta Ads".to_owned(),
            auth_mode: AuthMode::ApiKey,
            scope_kinds: vec![ScopeKind::Org],
            config_schema: config_schema(),
            secret_names: vec![SECRET.to_owned()],
            required_secrets: vec![SECRET.to_owned()],
            streams: vec![STREAM.to_owned()],
            max_body_bytes: 1024,
            mark: Some("Mt".to_owned()),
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

#[async_trait]
impl ConnectHandler for MetaAdsConnector {
    async fn connect(
        &self,
        cx: &ConnectCtx<'_>,
        req: &ConnectInput,
    ) -> Result<Discovered, ConnectorError> {
        MetaConfig::parse(&Value::Object(req.config.clone())).map_err(bad_config)?;
        let token = req
            .secrets
            .get(SECRET)
            .filter(|t| !t.expose_secret().trim().is_empty())
            .ok_or_else(|| ConnectorError::Permanent {
                code: "missing_secret".to_owned(),
                message: "the access token is required".to_owned(),
            })?;
        let tokens = SentToken(token.clone());
        let gate: &dyn CallGate = &*cx.gate;
        let via = Via {
            base: &self.base,
            gate,
            tokens: &tokens,
            now: cx.now,
            gate_key: "meta_ads:connect",
        };
        let mut reader = self.client.reader(via);
        let me = reader
            .get(graph_url(
                &self.base,
                &["me"],
                &[("fields", "id,name".to_owned())],
            ))
            .await?;
        let id = me
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ConnectorError::Permanent {
                code: "bad_response".to_owned(),
                message: "Meta did not say who the token belongs to".to_owned(),
            })?;
        let name = me.get("name").and_then(Value::as_str).unwrap_or("Meta");
        let accounts = list_accounts(&mut reader).await?;
        Ok(Discovered {
            external_account_id: id.to_owned(),
            display_name: format!("Meta Ads \u{b7} {name}"),
            granted_scopes: vec![SCOPE.to_owned()],
            metadata: json!({
                "user": {"id": id, "name": name},
                "accounts": accounts.iter().map(account_summary).collect::<Vec<_>>(),
            }),
            credentials: Vec::new(),
        })
    }

    async fn rediscover(&self, cx: &ConnCtx) -> Result<Rediscovered, ConnectorError> {
        let key = Self::gate_key(cx);
        let mut reader = self.client.reader(Via::of(&self.base, cx, &key));
        reader
            .get(graph_url(
                &self.base,
                &["me"],
                &[("fields", "id,name".to_owned())],
            ))
            .await?;
        Ok(Rediscovered {
            status: Status::Active,
            detail: None,
            metadata: cx.connection.metadata.clone(),
        })
    }
}

fn account_summary(row: &Value) -> Value {
    let text = |k: &str| row.get(k).and_then(Value::as_str).unwrap_or_default();
    json!({
        "id": text("account_id"),
        "name": text("name"),
        "currency": text("currency"),
    })
}
