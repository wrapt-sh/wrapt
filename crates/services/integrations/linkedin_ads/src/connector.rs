//! The connector: descriptor, connect (the token is validated with a read call and its real
//! expiry is learned) and rediscover.
//!
//! The admin pastes an access token (`access_token`) and, when LinkedIn granted programmatic
//! refresh, a refresh token (`refresh_token`). The expiry is never guessed: with the LinkedIn
//! app's credentials in the server config the token is introspected; without them the connect
//! form must carry `access_token_expires_at` (and `refresh_token_expires_at` with a refresh
//! token), as LinkedIn's token tool shows them. Org scope: ad accounts belong to the company,
//! not a person.
//!
//! Credentials: the access token is stored in the connection's access series (`api_key`, which
//! is the series the core's token source reads for this auth mode) with its real expiry, and the
//! refresh token as the `oauth_refresh` series, so the core refreshes through
//! [`TokenRefresher`](wrapt_integrations_api::sdk::TokenRefresher) with the refresh token.

use std::sync::Arc;

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use url::Url;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_integrations_api::ads::AdImportHandle;
use wrapt_integrations_api::dto::{AuthMode, Descriptor, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    CallGate, ConnCtx, ConnectCtx, ConnectHandler, ConnectInput, Connector, ConnectorError,
    CredentialKind, Discovered, InitialCredential, Rediscovered, SyncSource, TokenRefresher,
    TokenSource,
};

use crate::api::{ApiError, Client, Query, Reader, Via, elements_of, rest_url};
use crate::config::{LinkedinConfig, LinkedinSettings, config_schema, validate_base_url};
use crate::sync::STREAM;

/// The provider id.
pub const PROVIDER_ID: &str = "linkedin_ads";
/// The scopes the connector needs and uses.
pub const SCOPES: [&str; 2] = ["r_ads_reporting", "r_ads"];
/// The access token secret's name.
pub const SECRET: &str = "access_token";
/// The refresh token secret's name (the core stores it as the `oauth_refresh` series).
pub const REFRESH_SECRET: &str = "refresh_token";
/// The external account id of the connection: one LinkedIn connection per workspace (the token
/// does not name a member with these scopes).
pub const EXTERNAL_ACCOUNT_ID: &str = "linkedin-ads";

/// The LinkedIn Ads connector. One value is the [`Connector`] the core registers.
pub struct LinkedinAdsConnector {
    pub(crate) client: Client,
    pub(crate) settings: LinkedinSettings,
    pub(crate) ads: AdImportHandle,
    pub(crate) clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for LinkedinAdsConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkedinAdsConnector")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl LinkedinAdsConnector {
    /// The connector for `settings`, or `None` (with a warning) when a URL is unusable (not
    /// `https`, or `http` off loopback) or the TLS stack cannot start: LinkedIn Ads is then "not
    /// configured". `ads` is the late handle to Campaigns' request port; `clock` stamps the
    /// system context the port is called with.
    #[must_use]
    pub fn new(
        settings: LinkedinSettings,
        ads: AdImportHandle,
        clock: Arc<dyn Clock>,
    ) -> Option<Arc<Self>> {
        for url in [&settings.base_url, &settings.token_url] {
            if let Err(reason) = validate_base_url(url) {
                tracing::warn!(reason, "LinkedIn Ads is not configured: a URL is unusable");
                return None;
            }
        }
        let Some(client) = Client::new() else {
            tracing::warn!("LinkedIn Ads is not configured: the HTTP client cannot start");
            return None;
        };
        Some(Arc::new(Self {
            client,
            settings,
            ads,
            clock,
        }))
    }

    /// This connector as the core's [`Connector`].
    #[must_use]
    pub fn connector(self: &Arc<Self>) -> Arc<dyn Connector> {
        self.clone()
    }

    pub(crate) fn base(&self) -> &Url {
        &self.settings.base_url
    }

    /// The limiter key of a connection.
    pub(crate) fn gate_key(conn: &ConnCtx) -> String {
        format!("linkedin_ads:{}", conn.connection.id.as_uuid())
    }

    /// When the access token expires according to LinkedIn: `Ok(None)` without app credentials,
    /// [`ApiError::TokenInvalid`] when LinkedIn says the token is no longer active.
    pub(crate) async fn introspect(
        &self,
        token: &SecretString,
        gate: &dyn CallGate,
        now: Timestamp,
    ) -> Result<Option<Timestamp>, ApiError> {
        let Some((client_id, client_secret)) = self.settings.client() else {
            return Ok(None);
        };
        let answer = self
            .client
            .post_form(
                self.settings.introspect_url(),
                &[
                    ("client_id", client_id),
                    ("client_secret", client_secret.expose_secret()),
                    ("token", token.expose_secret()),
                ],
                gate,
                "linkedin_ads:oauth",
                now,
            )
            .await?;
        if !(200..300).contains(&answer.status) {
            return Err(ApiError::Schema(format!(
                "LinkedIn refused the token introspection (HTTP {})",
                answer.status
            )));
        }
        if answer.body.get("active").and_then(Value::as_bool) == Some(false) {
            return Err(ApiError::TokenInvalid);
        }
        let expires = answer
            .body
            .get("expires_at")
            .and_then(Value::as_i64)
            .ok_or_else(|| ApiError::Schema("introspection has no expires_at".to_owned()))?;
        jiff::Timestamp::from_second(expires)
            .map(|t| Some(Timestamp::from_jiff(t)))
            .map_err(|_| ApiError::Schema("introspection has an unusable expires_at".to_owned()))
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

/// One page of `GET /rest/adAccounts?q=search`: the rows and the next page token.
pub(crate) async fn accounts_page(
    reader: &mut Reader<'_>,
    page_size: u32,
    token: Option<&str>,
) -> Result<(Vec<Value>, Option<String>), ApiError> {
    let mut query = Query::new()
        .raw("q", "search")
        .raw("pageSize", &page_size.to_string());
    if let Some(token) = token {
        query = query.encoded("pageToken", token);
    }
    let body = reader
        .get(rest_url(&reader.base().clone(), &["adAccounts"], &query))
        .await?;
    page_of(&body)
}

/// The elements of a page and its `metadata.nextPageToken`. Only an empty body or `elements: []`
/// is an empty page; any other body without `elements` is a schema error.
pub(crate) fn page_of(body: &Value) -> Result<(Vec<Value>, Option<String>), ApiError> {
    let rows = elements_of(body)?.to_vec();
    let next = body
        .pointer("/metadata/nextPageToken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    Ok((rows, next))
}

impl Connector for LinkedinAdsConnector {
    fn descriptor(&self) -> Descriptor {
        Descriptor {
            id: PROVIDER_ID.to_owned(),
            name: "LinkedIn Ads".to_owned(),
            auth_mode: AuthMode::ApiKey,
            scope_kinds: vec![ScopeKind::Org],
            config_schema: config_schema(),
            secret_names: vec![SECRET.to_owned(), REFRESH_SECRET.to_owned()],
            required_secrets: vec![SECRET.to_owned()],
            streams: vec![STREAM.to_owned()],
            max_body_bytes: 1024,
            mark: Some("Li".to_owned()),
            logo: None,
        }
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
impl ConnectHandler for LinkedinAdsConnector {
    async fn connect(
        &self,
        cx: &ConnectCtx<'_>,
        req: &ConnectInput,
    ) -> Result<Discovered, ConnectorError> {
        let config =
            LinkedinConfig::parse(&Value::Object(req.config.clone())).map_err(bad_config)?;
        let token = req
            .secrets
            .get(SECRET)
            .filter(|t| !t.expose_secret().trim().is_empty())
            .ok_or_else(|| ConnectorError::Permanent {
                code: "missing_secret".to_owned(),
                message: "the access token is required".to_owned(),
            })?;
        let refresh = req
            .secrets
            .get(REFRESH_SECRET)
            .filter(|t| !t.expose_secret().trim().is_empty());
        let gate: &dyn CallGate = &*cx.gate;

        // The token works: one read, one account.
        let tokens = SentToken(token.clone());
        let via = Via {
            base: self.base(),
            gate,
            tokens: &tokens,
            now: cx.now,
            gate_key: "linkedin_ads:connect",
        };
        accounts_page(&mut self.client.reader(via), 1, None).await?;

        // Its real expiry: LinkedIn's own answer, else what the admin read from LinkedIn.
        let access_expires = match self.introspect(token, gate, cx.now).await? {
            Some(expires) => expires,
            None => config.access_token_expires_at.ok_or_else(|| {
                bad_config(
                    "access_token_expires_at is required (LinkedIn's token tool shows it): \
                     the server has no LinkedIn app credentials to introspect the token with",
                )
            })?,
        };
        if access_expires <= cx.now {
            return Err(ConnectorError::InvalidGrant(
                "the access token has expired".to_owned(),
            ));
        }
        let refresh_expires = match (refresh, config.refresh_token_expires_at) {
            (None, _) => None,
            (Some(_), Some(at)) => Some(at),
            (Some(_), None) if self.settings.client().is_some() => None,
            (Some(_), None) => {
                return Err(bad_config(
                    "refresh_token_expires_at is required with a refresh token (LinkedIn's \
                     token tool shows it)",
                ));
            }
        };
        if refresh_expires.is_some_and(|at| at <= cx.now) {
            return Err(ConnectorError::InvalidGrant(
                "the refresh token has expired".to_owned(),
            ));
        }

        let mut credentials = vec![InitialCredential {
            kind: CredentialKind::ApiKey,
            secret: token.clone(),
            access_expires_at: Some(access_expires),
            refresh_expires_at: None,
        }];
        if let Some(refresh) = refresh {
            credentials.push(InitialCredential {
                kind: CredentialKind::OauthRefresh,
                secret: refresh.clone(),
                access_expires_at: None,
                refresh_expires_at: refresh_expires,
            });
        }
        Ok(Discovered {
            external_account_id: EXTERNAL_ACCOUNT_ID.to_owned(),
            display_name: "LinkedIn Ads".to_owned(),
            granted_scopes: SCOPES.iter().map(|s| (*s).to_owned()).collect(),
            metadata: json!({
                "refresh_token": refresh.is_some(),
                "access_expires_at": access_expires,
                "refresh_expires_at": refresh_expires,
            }),
            credentials,
        })
    }

    async fn rediscover(&self, cx: &ConnCtx) -> Result<Rediscovered, ConnectorError> {
        let key = Self::gate_key(cx);
        let mut reader = self.client.reader(Via::of(self.base(), cx, &key));
        accounts_page(&mut reader, 1, None).await?;
        Ok(Rediscovered {
            status: Status::Active,
            detail: None,
            metadata: cx.connection.metadata.clone(),
        })
    }
}
