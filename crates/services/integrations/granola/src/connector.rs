//! The connector: descriptor, discovery (`connect`, `rediscover`) and the shared state of the sync
//! ([`sync`](crate::sync)) and the domain read ([`notes`](crate::notes)).
//!
//! One workspace API key per connection (`api_key`), one Wrapt folder per connection
//! (`folder_id`, ADR-0047 section 1.2): the key can read more than Wrapt should import, so
//! every listing and read is scoped to the folder and its subfolders. The API's base URL is a
//! server setting (the composition root passes it in), not a connection field.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use secrecy::SecretString;
use serde_json::{Value, json};
use url::Url;
use wrapt_integrations_api::dto::{AuthMode, Descriptor, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    CallGate, ConnCtx, ConnectCtx, ConnectHandler, ConnectInput, Connector, ConnectorError,
    Discovered, Host, Rediscovered, SyncSource, TokenSource,
};

use crate::client::{Client, Via};
use crate::config::{GranolaConfig, config_schema, validate_base_url};
use crate::model::WireFolder;

/// A folder listing never reads more than this many pages (6,000 folders).
const MAX_FOLDER_PAGES: usize = 200;

/// The limits of one [`GranolaNotes`](wrapt_integrations_api::domain::GranolaNotes) read
/// (ADR-0047 section 5, D7). The defaults are the design; tests use smaller waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadLimits {
    /// The longest single wait after a rate limit (`min(retry_after, max_wait)`).
    pub max_wait: Duration,
    /// How many waits one read may spend.
    pub max_waits: u32,
    /// The longest a read may take, waiting included, before it gives up.
    pub max_total: Duration,
    /// The most transcript pages (of 100 lines) one read follows.
    pub max_transcript_pages: usize,
}

impl Default for ReadLimits {
    fn default() -> Self {
        Self {
            max_wait: Duration::from_secs(10),
            max_waits: 6,
            max_total: Duration::from_secs(120),
            max_transcript_pages: 500,
        }
    }
}

/// The Granola connector. One value serves as the [`Connector`] the core registers and as the
/// [`GranolaNotes`](wrapt_integrations_api::domain::GranolaNotes) the Meetings module reads
/// through ([`notes`](Self::notes)).
pub struct GranolaConnector {
    pub(crate) client: Client,
    pub(crate) base: Url,
    pub(crate) limits: ReadLimits,
    pub(crate) host: OnceLock<Arc<dyn Host>>,
}

impl std::fmt::Debug for GranolaConnector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GranolaConnector")
            .field("base", &self.base.as_str())
            .finish_non_exhaustive()
    }
}

impl GranolaConnector {
    /// The connector for the API at `base_url` (`https`, or `http` on loopback), or `None` (with a
    /// warning) when the URL is unusable or the TLS stack cannot start: Granola is then "not
    /// configured" and the server runs without it.
    #[must_use]
    pub fn new(base_url: Url) -> Option<Arc<Self>> {
        Self::with_limits(base_url, ReadLimits::default())
    }

    /// Like [`new`](Self::new) with other [`ReadLimits`] (tests).
    #[must_use]
    pub fn with_limits(base_url: Url, limits: ReadLimits) -> Option<Arc<Self>> {
        if let Err(reason) = validate_base_url(&base_url) {
            tracing::warn!(
                reason,
                "Granola is not configured: the base URL is unusable"
            );
            return None;
        }
        let Some(client) = Client::new() else {
            tracing::warn!("Granola is not configured: the HTTP client cannot start");
            return None;
        };
        Some(Arc::new(Self {
            client,
            base: base_url,
            limits,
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

    /// This connector as the notes read API of the Meetings module.
    #[must_use]
    pub fn notes(self: &Arc<Self>) -> Arc<dyn wrapt_integrations_api::domain::GranolaNotes> {
        self.clone()
    }

    /// The folder with `wanted` as id (any letter case), looked for in every folder page.
    pub(crate) async fn find_folder(
        &self,
        via: &Via<'_>,
        wanted: &str,
    ) -> Result<Option<WireFolder>, ConnectorError> {
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_FOLDER_PAGES {
            let page = self.client.list_folders(via, cursor.as_deref()).await?;
            if let Some(found) = page
                .folders
                .into_iter()
                .find(|f| f.id.eq_ignore_ascii_case(wanted))
            {
                return Ok(Some(found));
            }
            match page.cursor {
                Some(next) if page.has_more => cursor = Some(next),
                _ => return Ok(None),
            }
        }
        Ok(None)
    }
}

/// A `Permanent` `bad_config` error.
pub(crate) fn bad_config(message: impl Into<String>) -> ConnectorError {
    ConnectorError::Permanent {
        code: "bad_config".to_owned(),
        message: message.into(),
    }
}

/// The metadata kept with a connection.
fn metadata_of(folder: &WireFolder) -> Value {
    json!({"folder": {"id": folder.id, "name": folder.name}})
}

/// The key the caller just sent, as a [`TokenSource`] for the discovery calls.
struct SentKey(SecretString);

#[async_trait]
impl TokenSource for SentKey {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        Ok(self.0.clone())
    }

    async fn rejected(&self, _used: &SecretString) {}
}

impl Connector for GranolaConnector {
    fn descriptor(&self) -> Descriptor {
        Descriptor {
            id: "granola".to_owned(),
            name: "Granola".to_owned(),
            auth_mode: AuthMode::ApiKey,
            scope_kinds: vec![ScopeKind::Org],
            config_schema: config_schema(),
            secret_names: vec!["api_key".to_owned()],
            required_secrets: vec!["api_key".to_owned()],
            streams: vec!["granola_note".to_owned(), "granola_note_changes".to_owned()],
            max_body_bytes: 1024,
            mark: Some("Gr".to_owned()),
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
impl ConnectHandler for GranolaConnector {
    async fn connect(
        &self,
        cx: &ConnectCtx<'_>,
        req: &ConnectInput,
    ) -> Result<Discovered, ConnectorError> {
        let config =
            GranolaConfig::parse(&Value::Object(req.config.clone())).map_err(bad_config)?;
        let key = req
            .secrets
            .get("api_key")
            .filter(|k| !secrecy::ExposeSecret::expose_secret(*k).trim().is_empty())
            .ok_or_else(|| ConnectorError::Permanent {
                code: "missing_secret".to_owned(),
                message: "the API key is required".to_owned(),
            })?;
        let tokens = SentKey(key.clone());
        let gate: &dyn CallGate = &*cx.gate;
        let via = Via {
            base: &self.base,
            gate,
            tokens: &tokens,
            now: cx.now,
        };
        let folder = self
            .find_folder(&via, &config.folder_id)
            .await?
            .ok_or_else(|| ConnectorError::Permanent {
                code: "folder_not_found".to_owned(),
                message: "the key does not see that Granola folder".to_owned(),
            })?;
        Ok(Discovered {
            external_account_id: "workspace".to_owned(),
            display_name: format!("Granola \u{b7} {}", folder.name),
            granted_scopes: Vec::new(),
            metadata: metadata_of(&folder),
            credentials: Vec::new(),
        })
    }

    async fn rediscover(&self, cx: &ConnCtx) -> Result<Rediscovered, ConnectorError> {
        let config = GranolaConfig::parse(&cx.connection.config).map_err(bad_config)?;
        let via = Via::of(&self.base, cx);
        // A revoked key is `InvalidGrant` from the client: the core moves the connection to
        // `needs_reauth`. A vanished folder is not a credential problem, so it is reported as a
        // status the owner can read (the core maps only credential errors, ADR-0015 item 13).
        Ok(match self.find_folder(&via, &config.folder_id).await? {
            Some(folder) => Rediscovered {
                status: Status::Active,
                detail: None,
                metadata: metadata_of(&folder),
            },
            None => Rediscovered {
                status: Status::Error,
                detail: Some("folder_not_found".to_owned()),
                metadata: cx.connection.metadata.clone(),
            },
        })
    }
}
