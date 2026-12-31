//! The connector SDK (ADR-0015 "Connector SDK", D2) and the [`Host`] the core offers connectors
//! (D3).
//!
//! A connector describes a provider ([`Connector::descriptor`]) and implements the capabilities
//! it has: connecting ([`ConnectHandler`], always), webhooks ([`WebhookSource`]), sync
//! ([`SyncSource`]), token refresh ([`TokenRefresher`]), OAuth ([`OAuthProvider`]) and outbound
//! actions ([`ActionSink`]). It never touches the database and never emits events: it returns
//! [`NormalizedItem`]s and [`LifecycleChange`]s and the core applies them in its transaction.
//! It reaches the core only through [`ConnCtx`]: a [`TokenSource`] (tokens are refreshed on
//! demand and never stored by the connector) and a [`CallGate`] (rate limit and circuit breaker).
//!
//! **Webhook handling.** [`WebhookSource::handle`] lives on the same trait as
//! [`WebhookSource::verify`] (one capability: a connector either takes webhooks or not).
//! `verify` is synchronous and pure; `handle` is `async` because it may re-fetch from the
//! provider.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http::HeaderMap;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use url::Url;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;

use crate::ads::{AdReportDayV1, AdReportRunV1};
use crate::domain::RevokeReason;
use crate::dto::{ConnectionId, Descriptor, ScopeKind, Status};
use crate::error::IntegrationsError;
use crate::events::{
    self, AD_REPORT_DAY_SYNCED, AD_REPORT_RUN_COMPLETED, GITHUB_BRANCH_SYNCED,
    GITHUB_CHECK_SUITE_SYNCED, GITHUB_PULL_REQUEST_SYNCED, GOOGLE_CALENDAR_EVENT_SYNCED,
    GOOGLE_CALENDAR_RESYNCED, GOOGLE_MEET_RECORDING_SYNCED, GRANOLA_NOTE_SYNCED,
    GithubBranchSyncedV1, GithubCheckSuiteSyncedV1, GithubPullRequestSyncedV1,
    GoogleCalendarEventSyncedV1, GoogleCalendarResyncedV1, GoogleMeetRecordingSyncedV1,
    GranolaNoteSyncedV1, ZOOM_RECORDING_SYNCED, ZoomRecordingSyncedV1,
};

/// What a provider integration implements. Registered with the core at composition.
#[wrapt_core::contract(in_process = "a connector is a part of the server and works with its keys")]
pub trait Connector: Send + Sync {
    /// What the connector is: id, name, auth mode, scopes, config schema, secrets, streams.
    fn descriptor(&self) -> Descriptor;

    /// Webhook verification and handling, when the provider sends webhooks.
    fn webhooks(&self) -> Option<&dyn WebhookSource> {
        None
    }

    /// Pull-based sync, when the provider has streams.
    fn sync(&self) -> Option<&dyn SyncSource> {
        None
    }

    /// Refreshing of short-lived tokens, when credentials expire.
    fn refresher(&self) -> Option<&dyn TokenRefresher> {
        None
    }

    /// OAuth endpoints (no implementation in SV3).
    fn oauth(&self) -> Option<&dyn OAuthProvider> {
        None
    }

    /// Outbound actions (no implementation in SV3).
    fn actions(&self) -> Option<&dyn ActionSink> {
        None
    }

    /// Revoking issued tokens at the provider, when the connector issues short-lived tokens the
    /// core tracks (GitHub installation tokens, ADR-0057 control 6).
    fn token_revoker(&self) -> Option<&dyn TokenRevoker> {
        None
    }

    /// Validating a connection and discovering its account. Every connector has one.
    fn connect(&self) -> &dyn ConnectHandler;
}

/// The kind of a stored credential (`integrations.credential.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    /// An OAuth access token.
    Oauth,
    /// An OAuth refresh token (a series of its own, so the access token's newest version is
    /// always the token to use).
    OauthRefresh,
    /// A static API key or service token.
    ApiKey,
    /// An installation access token minted from an app key.
    AppInstallation,
    /// A webhook signing secret.
    WebhookSecret,
    /// A credential from a shared pool.
    PoolCredential,
    /// A secret a runner profile names with `store:NAME` (OS4b-4, ADR-0117).
    RunnerSecret,
    /// The SMTP password of the instance mail settings (OS6j).
    MailSecret,
}

impl CredentialKind {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Oauth => "oauth",
            Self::OauthRefresh => "oauth_refresh",
            Self::ApiKey => "api_key",
            Self::AppInstallation => "app_installation",
            Self::WebhookSecret => "webhook_secret",
            Self::PoolCredential => "pool_credential",
            Self::RunnerSecret => "runner_secret",
            Self::MailSecret => "mail_secret",
        }
    }

    /// Parses a stored value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "oauth" => Self::Oauth,
            "oauth_refresh" => Self::OauthRefresh,
            "api_key" => Self::ApiKey,
            "app_installation" => Self::AppInstallation,
            "webhook_secret" => Self::WebhookSecret,
            "pool_credential" => Self::PoolCredential,
            "runner_secret" => Self::RunnerSecret,
            "mail_secret" => Self::MailSecret,
            _ => return None,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Errors

/// Parses a `Retry-After` header value: a number of seconds or an HTTP date (IMF-fixdate,
/// RFC 9110 section 10.2.3). A date in the past gives zero. `None` for anything else. Provider
/// clients and the core use it so every connector reads the header the same way.
#[must_use]
pub fn parse_retry_after(value: &str, now: Timestamp) -> Option<Duration> {
    let value = value.trim();
    if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) {
        return value.parse::<u64>().ok().map(Duration::from_secs);
    }
    let at = jiff::fmt::rfc2822::parse(value).ok()?.timestamp();
    let wait = at.duration_since(now.as_jiff());
    Some(Duration::from_secs(
        u64::try_from(wait.as_secs()).unwrap_or(0),
    ))
}

/// What a connector call can fail with. The core maps each variant to a job outcome (D11) and a
/// connection status (D8).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConnectorError {
    /// The provider answered 401 for the token that was used: refresh it and try once more.
    #[error("the provider rejected the token")]
    Unauthorized,
    /// The grant is gone (refresh refused, key rejected): the connection becomes `needs_reauth`.
    #[error("the grant is no longer valid: {0}")]
    InvalidGrant(String),
    /// The account was removed on the provider's side: the connection becomes `revoked`.
    #[error("the connection was revoked at the provider: {0}")]
    Revoked(String),
    /// The provider's rate limit: try again after the delay. Not a failure for the breaker.
    #[error("rate limited; retry after {retry_after:?}")]
    RateLimited {
        /// How long to wait (`Retry-After`, `x-ratelimit-reset`).
        retry_after: Duration,
    },
    /// The breaker is open or the provider is down until then.
    #[error("the provider is unavailable until {until}")]
    Unavailable {
        /// When calls may resume.
        until: Timestamp,
    },
    /// A transient failure (5xx, timeout, connection error): retry with backoff.
    #[error("transient failure: {0}")]
    Transient(String),
    /// A failure that retrying cannot fix. `code` is stable and stored; `message` is not.
    #[error("permanent failure `{code}`: {message}")]
    Permanent {
        /// A stable, short code, for example `bad_config`.
        code: String,
        /// A message for logs and operators; never a secret.
        message: String,
    },
    /// The provider has no such resource.
    #[error("not found")]
    NotFound,
}

/// Why a webhook request is refused by [`WebhookSource::verify`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VerifyError {
    /// A required header is absent.
    #[error("missing header `{0}`")]
    MissingHeader(&'static str),
    /// The signature matches none of the secrets (401).
    #[error("bad signature")]
    BadSignature,
    /// The body or headers are not what the provider sends (400).
    #[error("malformed request: {0}")]
    Malformed(String),
}

// ---------------------------------------------------------------------------------------------
// Context handed to connectors

/// What the core knows about a connection that a connector may use.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectionInfo {
    /// The connection id.
    pub id: ConnectionId,
    /// The provider id.
    pub provider: String,
    /// Organization or user connection.
    pub scope_kind: ScopeKind,
    /// The account id at the provider (GitHub: the installation id).
    pub external_account_id: String,
    /// The owner of a user connection (`None` for an organization connection).
    pub owner_user_id: Option<Uuid>,
    /// The connection's status.
    pub status: Status,
    /// The non-secret connect input (Granola: folder id).
    pub config: Value,
    /// Provider facts the connector stored (GitHub: installation, repositories).
    pub metadata: Value,
    /// The scopes the provider granted at the last connect or reconnect (empty when it did not
    /// say). A connector reads it to skip streams whose scopes the person did not grant.
    pub granted_scopes: Vec<String>,
}

/// Everything a connector needs to call a provider for one connection.
#[derive(Clone)]
pub struct ConnCtx {
    /// The connection.
    pub connection: ConnectionInfo,
    /// Access tokens, refreshed on demand.
    pub tokens: Arc<dyn TokenSource>,
    /// Rate limit and circuit breaker.
    pub gate: Arc<dyn CallGate>,
    /// The time, from the core's clock.
    pub now: Timestamp,
}

impl fmt::Debug for ConnCtx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnCtx")
            .field("connection", &self.connection)
            .field("now", &self.now)
            .finish_non_exhaustive()
    }
}

/// What a connector gets while connecting, before a connection exists.
#[derive(Clone)]
pub struct ConnectCtx<'a> {
    /// The caller's context.
    pub cx: &'a Ctx,
    /// The requested scope.
    pub scope_kind: ScopeKind,
    /// Rate limit and circuit breaker for discovery calls.
    pub gate: Arc<dyn CallGate>,
    /// The time, from the core's clock.
    pub now: Timestamp,
}

impl fmt::Debug for ConnectCtx<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectCtx")
            .field("scope_kind", &self.scope_kind)
            .field("now", &self.now)
            .finish_non_exhaustive()
    }
}

/// What a [`TokenRefresher`] gets: the connection and the credential kind to renew.
#[derive(Clone)]
pub struct RefreshCtx<'a> {
    /// The connection.
    pub connection: &'a ConnectionInfo,
    /// The credential kind being renewed.
    pub kind: CredentialKind,
    /// Rate limit and circuit breaker.
    pub gate: Arc<dyn CallGate>,
    /// The time, from the core's clock.
    pub now: Timestamp,
}

impl fmt::Debug for RefreshCtx<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RefreshCtx")
            .field("connection", &self.connection)
            .field("kind", &self.kind)
            .field("now", &self.now)
            .finish_non_exhaustive()
    }
}

/// Access tokens of one connection. Tokens are handed out, never stored by the caller.
#[wrapt_core::contract(in_process = "a connector is a part of the server and works with its keys")]
#[async_trait]
pub trait TokenSource: Send + Sync {
    /// The active token; refreshed first when it expires within a minute.
    ///
    /// # Errors
    /// [`ConnectorError::InvalidGrant`] or [`Revoked`](ConnectorError::Revoked) when refreshing
    /// shows the grant is gone (the core also moves the connection's status).
    async fn access_token(&self) -> Result<SecretString, ConnectorError>;

    /// The provider answered 401 for `used`: the next [`access_token`](Self::access_token)
    /// refreshes (unless another worker already did).
    async fn rejected(&self, used: &SecretString);

    /// As [`rejected`](Self::rejected), but says why the refresh did not happen: a connector that
    /// retries after a 401 needs to tell "the refresh could not run now" (a transient or
    /// rate-limit failure, the token is unchanged) from "the provider rejected a fresh token".
    /// The default never fails.
    ///
    /// # Errors
    /// The refresh's own error (`InvalidGrant` and `Revoked` when the grant is gone, `Transient`,
    /// `RateLimited`, ...).
    async fn rejected_checked(&self, used: &SecretString) -> Result<(), ConnectorError> {
        self.rejected(used).await;
        Ok(())
    }

    /// The connection's webhook ingress path and its newest active webhook secret (D11), for a
    /// connector that registers push channels with the provider. `None` (the default) when the
    /// connection has no webhook.
    ///
    /// # Errors
    /// [`ConnectorError::Transient`] when the core cannot read the secret.
    async fn webhook(&self) -> Result<Option<WebhookEndpoint>, ConnectorError> {
        Ok(None)
    }
}

/// Where a provider should send a connection's webhooks, and the secret it must present.
#[derive(Clone)]
pub struct WebhookEndpoint {
    /// The connection's ingress path: `/v1/<provider>/<endpoint token>`.
    pub path: String,
    /// The newest active webhook secret, if the connection has one.
    pub secret: Option<SecretString>,
}

impl fmt::Debug for WebhookEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebhookEndpoint")
            .field("path", &"[redacted]")
            .field("secret", &self.secret.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

/// What happened to a provider call, reported to the breaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallOutcome {
    /// The call succeeded.
    Ok,
    /// 5xx, a timeout or a connection error: counts toward opening the breaker.
    Failure,
    /// 429 or an exhausted limit: not a failure.
    RateLimited {
        /// How long the provider asked to wait.
        retry_after: Duration,
    },
}

/// Rate limit and circuit breaker in front of every provider call (D10).
#[wrapt_core::contract(in_process = "a connector is a part of the server and works with its keys")]
#[async_trait]
pub trait CallGate: Send + Sync {
    /// Admits one call on the limiter `key` (`per_minute` tokens a minute).
    ///
    /// # Errors
    /// [`ConnectorError::Unavailable`] while the breaker is open;
    /// [`ConnectorError::RateLimited`] when no token is available.
    async fn admit(&self, key: &str, per_minute: u32) -> Result<(), ConnectorError>;

    /// Reports the outcome of an admitted call.
    async fn record(&self, outcome: CallOutcome);
}

// ---------------------------------------------------------------------------------------------
// Connecting

/// The input of [`ConnectHandler::connect`].
#[derive(Clone, Default)]
pub struct ConnectInput {
    /// Non-secret settings, already validated against the descriptor's schema.
    pub config: Map<String, Value>,
    /// Secrets by name, already checked against the descriptor.
    pub secrets: BTreeMap<String, SecretString>,
}

impl fmt::Debug for ConnectInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectInput")
            .field("config", &self.config)
            .field("secrets", &self.secrets.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// A credential a connector hands to the core when a connection is made.
#[derive(Clone)]
pub struct InitialCredential {
    /// The kind.
    pub kind: CredentialKind,
    /// The secret.
    pub secret: SecretString,
    /// When the access token expires, if it does.
    pub access_expires_at: Option<Timestamp>,
    /// When the refresh token expires, if it does.
    pub refresh_expires_at: Option<Timestamp>,
}

impl fmt::Debug for InitialCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InitialCredential")
            .field("kind", &self.kind)
            .field("secret", &"[redacted]")
            .field("access_expires_at", &self.access_expires_at)
            .field("refresh_expires_at", &self.refresh_expires_at)
            .finish()
    }
}

/// What discovery learned about the account.
#[derive(Debug, Clone)]
pub struct Discovered {
    /// The account id at the provider (GitHub: installation id).
    pub external_account_id: String,
    /// The display name (GitHub: the login).
    pub display_name: String,
    /// Scopes or permissions the provider granted.
    pub granted_scopes: Vec<String>,
    /// Provider facts to keep with the connection.
    pub metadata: Value,
    /// Credentials the core should store besides the secrets the caller sent (usually none).
    pub credentials: Vec<InitialCredential>,
}

/// The result of a daily re-discovery of an existing connection.
#[derive(Debug, Clone)]
pub struct Rediscovered {
    /// The status the provider's side implies (a suspended installation is `paused`).
    pub status: Status,
    /// Why, for people.
    pub detail: Option<String>,
    /// The fresh provider facts (replace the stored metadata).
    pub metadata: Value,
}

/// Validating and discovering a connection.
#[wrapt_core::contract(in_process = "a connector is a part of the server and works with its keys")]
#[async_trait]
pub trait ConnectHandler: Send + Sync {
    /// Checks the secrets against the provider and learns the account.
    ///
    /// # Errors
    /// [`ConnectorError::InvalidGrant`] when the provider refuses the credentials;
    /// [`Permanent`](ConnectorError::Permanent) for a bad config; transient errors as usual.
    async fn connect(
        &self,
        cx: &ConnectCtx<'_>,
        req: &ConnectInput,
    ) -> Result<Discovered, ConnectorError>;

    /// Re-reads the status and metadata of an existing connection (run daily).
    ///
    /// # Errors
    /// As [`connect`](Self::connect).
    async fn rediscover(&self, cx: &ConnCtx) -> Result<Rediscovered, ConnectorError>;
}

// ---------------------------------------------------------------------------------------------
// OAuth and actions (shapes only)

/// The parameters of an OAuth authorization request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthRequest {
    /// Where the provider sends the person back.
    pub redirect_uri: Url,
    /// The anti-forgery state.
    pub state: String,
    /// The PKCE challenge (S256).
    pub pkce_challenge: String,
    /// The scopes to ask for (the provider's base scopes plus those of the requested features).
    pub scopes: Vec<String>,
    /// The optional features this consent asks for (`email`); empty for a plain connect. A
    /// provider with incremental authorization keeps the person's earlier grants when it is not
    /// empty.
    pub features: Vec<String>,
}

/// An OAuth token pair.
#[derive(Clone)]
pub struct TokenSet {
    /// The access token.
    pub access_token: SecretString,
    /// When it expires.
    pub expires_at: Option<Timestamp>,
    /// The refresh token.
    pub refresh_token: Option<SecretString>,
    /// When the refresh token expires.
    pub refresh_expires_at: Option<Timestamp>,
    /// The scopes granted.
    pub scopes: Vec<String>,
}

impl fmt::Debug for TokenSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenSet")
            .field("access_token", &"[redacted]")
            .field("expires_at", &self.expires_at)
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[redacted]"),
            )
            .field("refresh_expires_at", &self.refresh_expires_at)
            .field("scopes", &self.scopes)
            .finish()
    }
}

/// OAuth endpoints of a provider (ADR-0015 shape). The framework's OAuth engine calls it
/// (SV3b); refreshing is the [`TokenRefresher`]'s job.
#[wrapt_core::contract(in_process = "a connector is a part of the server and works with its keys")]
#[async_trait]
pub trait OAuthProvider: Send + Sync {
    /// The scopes to ask for.
    fn scopes(&self) -> Vec<String>;

    /// The scopes that must be granted for the connection to work; a consent that leaves one
    /// out is refused.
    fn required_scopes(&self) -> Vec<String>;

    /// The extra scopes of an optional `feature` (`email`), or `None` when the provider has no
    /// such feature (the start is refused as `unsupported_feature`).
    fn feature_scopes(&self, _feature: &str) -> Option<Vec<String>> {
        None
    }

    /// The URL to send the person to.
    fn authorize_url(&self, r: &AuthRequest) -> Url;

    /// Trades an authorization code (and PKCE verifier) for tokens. `redirect_uri` is the one
    /// the authorization request used.
    ///
    /// # Errors
    /// [`ConnectorError::InvalidGrant`] for a refused code.
    async fn exchange(
        &self,
        cx: &ConnectCtx<'_>,
        code: &str,
        pkce_verifier: &str,
        redirect_uri: &Url,
    ) -> Result<TokenSet, ConnectorError>;

    /// Whether the framework stores the tokens of a consent as the connection's credentials
    /// (default `true`: Google, Zoom). A provider that answers `false` uses OAuth only to
    /// learn who the person is: the framework runs the whole flow (state, PKCE, exchange,
    /// `connect`, the account and disconnect-race checks), persists the connection with no
    /// credential rows, needs no refresh token, and then revokes the tokens at the provider,
    /// with the access token only (the refresh token is dropped before the call). A failing
    /// revocation is logged and never fails the connection.
    fn keeps_tokens(&self) -> bool {
        true
    }

    /// Whether revoking one token revokes every token of the account's grant with this OAuth
    /// client (Google does). The framework then never revokes the tokens of a failed flow while
    /// the person holds a working connection of the provider, since that would end its grant too.
    fn revoke_is_grant_wide(&self) -> bool {
        false
    }

    /// Revokes a token at the provider.
    ///
    /// # Errors
    /// Transient errors.
    async fn revoke(&self, gate: &dyn CallGate, token: &SecretString)
    -> Result<(), ConnectorError>;
}

/// An action a module asks a connector to perform at the provider (ADR-0015 shape; no
/// implementation in SV3).
#[derive(Debug, Clone, PartialEq)]
pub struct OutboundAction {
    /// The action kind, for example `github.comment`.
    pub kind: String,
    /// Its parameters.
    pub payload: Value,
}

/// The provider's answer to an [`OutboundAction`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionReceipt {
    /// The id of what was created at the provider.
    pub external_id: Option<String>,
    /// Anything else worth keeping.
    pub detail: Value,
}

/// Performs outbound actions with an idempotency key.
#[wrapt_core::contract(in_process = "a connector is a part of the server and works with its keys")]
#[async_trait]
pub trait ActionSink: Send + Sync {
    /// Executes `a`; the same `idem` must never act twice.
    ///
    /// # Errors
    /// As any connector call.
    async fn execute(
        &self,
        cx: &ConnCtx,
        a: OutboundAction,
        idem: &str,
    ) -> Result<ActionReceipt, ConnectorError>;
}

// ---------------------------------------------------------------------------------------------
// Webhooks

/// A webhook request as the ingress read it: headers and the raw body, before any parsing.
#[derive(Debug, Clone)]
pub struct RawRequest {
    /// The request headers.
    pub headers: HeaderMap,
    /// The raw body, up to the descriptor's `max_body_bytes`.
    pub body: Bytes,
}

/// A verified delivery, before it is stored.
#[derive(Debug, Clone, PartialEq)]
pub struct Delivery {
    /// The provider's delivery id: duplicates are dropped by it (GitHub `X-GitHub-Delivery`).
    pub dedupe_key: String,
    /// The event type with its action: `pull_request.opened`.
    pub event_type: String,
    /// The second part of the ordering key `<provider>:<resource_id>`: deliveries about one
    /// resource are processed in order.
    pub resource_id: String,
    /// Routes an app-level delivery to a connection (GitHub's `installation.id`).
    pub account_id: Option<String>,
    /// The headers worth keeping: the provider's event and delivery ids and routing headers,
    /// never a signature.
    pub headers: BTreeMap<String, String>,
    /// The parsed body.
    pub payload: Value,
}

/// The reply to a provider's handshake request (GitHub `ping`); nothing is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeReply {
    /// The HTTP status.
    pub status: u16,
    /// The content type.
    pub content_type: String,
    /// The body.
    pub body: Bytes,
}

/// The result of [`WebhookSource::verify`].
#[derive(Debug, Clone, PartialEq)]
pub enum Verified {
    /// A genuine delivery to store and process.
    Delivery(Delivery),
    /// A handshake to answer directly.
    Handshake(HandshakeReply),
}

/// A stored delivery, as [`WebhookSource::handle`] gets it.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredDelivery {
    /// The delivery row id.
    pub id: Uuid,
    /// The provider id.
    pub provider: String,
    /// The connection it was routed to.
    pub connection_id: ConnectionId,
    /// The event type with its action.
    pub event_type: String,
    /// The provider's delivery id.
    pub dedupe_key: String,
    /// The resource it is about.
    pub resource_id: String,
    /// The kept headers, as JSON.
    pub headers: Value,
    /// The parsed body.
    pub payload: Value,
}

/// Verifying and handling webhooks.
#[wrapt_core::contract(in_process = "a connector is a part of the server and works with its keys")]
#[async_trait]
pub trait WebhookSource: Send + Sync {
    /// Checks the request against every active secret (no early exit, constant-time
    /// comparison) and extracts the [`Delivery`]. Pure: no I/O.
    ///
    /// # Errors
    /// [`VerifyError::BadSignature`] when no secret matches.
    fn verify(&self, req: &RawRequest, secrets: &[SecretString]) -> Result<Verified, VerifyError>;

    /// Turns a stored delivery into items and lifecycle changes. May call the provider (the
    /// provider is the truth) through `cx`; runs outside any database transaction.
    ///
    /// # Errors
    /// As any connector call; the core retries, snoozes or fails the delivery by variant.
    async fn handle(&self, cx: &ConnCtx, d: &StoredDelivery) -> Result<Handled, ConnectorError>;
}

/// What handling a delivery produced.
#[derive(Debug, Clone, PartialEq)]
pub enum Handled {
    /// Items to emit as events (only for active connections).
    Items(Vec<NormalizedItem>),
    /// Nothing to do, and why (a stable reason such as `tag`).
    Ignored(&'static str),
    /// Changes to the connection itself, applied for every non-revoked connection.
    Lifecycle(Vec<LifecycleChange>),
}

/// A change to a connection that a delivery or re-discovery implies.
#[derive(Debug, Clone, PartialEq)]
pub enum LifecycleChange {
    /// Move to a status, with a detail.
    Status(Status, Option<String>),
    /// Replace the connection's metadata.
    Metadata(Value),
    /// Run a backfill of one stream, limited by a connector-defined scope.
    Backfill {
        /// The stream.
        stream: String,
        /// The connector's scope for the run (GitHub: the added repositories).
        scope: Value,
    },
    /// Run an incremental sync of one stream now; a no-op while one is queued or running (D11).
    Sync {
        /// The stream.
        stream: String,
    },
}

// ---------------------------------------------------------------------------------------------
// Items and sync

/// The typed payload of a [`NormalizedItem`]. Closed: the core maps each variant to its event.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ItemPayload {
    /// A GitHub pull request.
    GithubPullRequest(Box<GithubPullRequestSyncedV1>),
    /// A GitHub branch.
    GithubBranch(GithubBranchSyncedV1),
    /// A GitHub check suite.
    GithubCheckSuite(Box<GithubCheckSuiteSyncedV1>),
    /// A Google Calendar event.
    GoogleCalendarEvent(Box<GoogleCalendarEventSyncedV1>),
    /// A finished full resync of one Google calendar.
    GoogleCalendarResynced(GoogleCalendarResyncedV1),
    /// A generated Google Meet recording.
    GoogleMeetRecording(Box<GoogleMeetRecordingSyncedV1>),
    /// A Granola note.
    GranolaNote(GranolaNoteSyncedV1),
    /// A complete Zoom cloud recording.
    ZoomRecording(Box<ZoomRecordingSyncedV1>),
    /// One day of one ad object.
    AdReportDay(Box<AdReportDayV1>),
    /// The completion or discovery of an ad-report run.
    AdReportRun(Box<AdReportRunV1>),
}

/// One thing a connector found: a typed payload, the subject it is about and a version that
/// grows with the provider's state, so older states never overwrite newer ones.
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedItem {
    /// An external reference, stable across runs: `github:<repo_id>:pr:<number>`. The core
    /// derives the subject UUID from it.
    pub subject_key: String,
    /// The version: for a pull request its `updated_at` in milliseconds.
    pub version: i64,
    /// The payload.
    pub payload: ItemPayload,
    /// The project-bindable resource the item belongs to, `(kind, external_id)`, for example
    /// `("github_repo", "acme/web")` (ADR-0112 "Integrations per project"). The core asks the
    /// resource router which projects bind it and emits the item's event once per project; `None`
    /// leaves the single event unstamped. Set by the connector that knows the resource.
    pub binding: Option<(String, String)>,
}

impl NormalizedItem {
    /// This item as belonging to the project-bindable resource `(kind, external_id)`.
    #[must_use]
    pub fn with_binding(mut self, kind: &str, external_id: &str) -> Self {
        self.binding = Some((kind.to_owned(), external_id.to_owned()));
        self
    }

    /// A pull request item; the version is the pull request's `updated_at` in milliseconds.
    #[must_use]
    pub fn github_pull_request(p: GithubPullRequestSyncedV1) -> Self {
        Self {
            binding: None,
            subject_key: format!("github:{}:pr:{}", p.repository.id, p.number),
            version: p.updated_at.as_jiff().as_millisecond(),
            payload: ItemPayload::GithubPullRequest(Box::new(p)),
        }
    }

    /// A branch item. GitHub gives a branch no update time, so the caller supplies the version
    /// (the delivery or the run's time in milliseconds).
    #[must_use]
    pub fn github_branch(b: GithubBranchSyncedV1, version: i64) -> Self {
        Self {
            binding: None,
            subject_key: format!("github:{}:branch:{}", b.repository.id, b.branch),
            version,
            payload: ItemPayload::GithubBranch(b),
        }
    }

    /// A check suite item: subject `github:<repo_id>:check_suite:<suite id>`; the version is the
    /// suite's `updated_at` in milliseconds, so a rerun on the same commit (same suite id) is
    /// newer and an older read is not.
    #[must_use]
    pub fn github_check_suite(s: GithubCheckSuiteSyncedV1) -> Self {
        Self {
            binding: None,
            subject_key: format!("github:{}:check_suite:{}", s.repository.id, s.suite_id),
            version: s.updated_at.as_jiff().as_millisecond(),
            payload: ItemPayload::GithubCheckSuite(Box::new(s)),
        }
    }

    /// A Google Calendar event item: subject `google:<account sub>:event:<event id>`; the version
    /// is the event's `updated` in milliseconds, or `fallback_version` when Google gave none.
    #[must_use]
    pub fn google_calendar_event(
        p: GoogleCalendarEventSyncedV1,
        account_sub: &str,
        fallback_version: i64,
    ) -> Self {
        Self {
            binding: None,
            subject_key: format!("google:{account_sub}:event:{}", p.event.id),
            version: p
                .event
                .updated
                .map_or(fallback_version, |t| t.as_jiff().as_millisecond()),
            payload: ItemPayload::GoogleCalendarEvent(Box::new(p)),
        }
    }

    /// A finished resync item: subject `google:<account sub>:calendar:<calendar id>`; the version
    /// is the resync's start in milliseconds.
    #[must_use]
    pub fn google_calendar_resynced(r: GoogleCalendarResyncedV1, account_sub: &str) -> Self {
        Self {
            binding: None,
            subject_key: format!("google:{account_sub}:calendar:{}", r.calendar_id),
            version: r.started_at.as_jiff().as_millisecond(),
            payload: ItemPayload::GoogleCalendarResynced(r),
        }
    }

    /// A Google Meet recording item: subject `google:<account sub>:meet_recording:<recording
    /// id>` (the last segment of the recording's name); the version is the recording's end in
    /// milliseconds.
    #[must_use]
    pub fn google_meet_recording(p: GoogleMeetRecordingSyncedV1, account_sub: &str) -> Self {
        let id = p.recording.name.rsplit('/').next().unwrap_or_default();
        Self {
            binding: None,
            subject_key: format!("google:{account_sub}:meet_recording:{id}"),
            version: p.recording.end.as_jiff().as_millisecond(),
            payload: ItemPayload::GoogleMeetRecording(Box::new(p)),
        }
    }

    /// A Zoom recording item: subject `zoom:<account id>:recording:<meeting uuid>`. The version is
    /// the latest `recording_end` of the instance's MP4 files in milliseconds, times 1000, plus
    /// the number of completed MP4 files, so it grows when a later recording part ends and when
    /// a file completes. `latest_mp4_end` and `mp4_count` come from the connector (the event
    /// lists every completed file, not only MP4).
    #[must_use]
    pub fn zoom_recording(
        p: ZoomRecordingSyncedV1,
        account_id: &str,
        latest_mp4_end: Timestamp,
        mp4_count: usize,
    ) -> Self {
        let count = i64::try_from(mp4_count.min(999)).unwrap_or(999);
        Self {
            binding: None,
            subject_key: format!("zoom:{account_id}:recording:{}", p.meeting_uuid),
            version: latest_mp4_end
                .as_jiff()
                .as_millisecond()
                .saturating_mul(1000)
                .saturating_add(count),
            payload: ItemPayload::ZoomRecording(Box::new(p)),
        }
    }

    /// A Granola note item: the subject is the lower-cased note id and the version is the note's
    /// `updated_at` in milliseconds.
    #[must_use]
    pub fn granola_note(p: GranolaNoteSyncedV1) -> Self {
        Self {
            binding: None,
            subject_key: format!("granola:note:{}", p.note_id.to_lowercase()),
            version: p.updated_at.as_jiff().as_millisecond(),
            payload: ItemPayload::GranolaNote(p),
        }
    }

    /// An ad report day item: subject `<platform>:<account>:<object>:<date>`; `run_started_ms`
    /// (the run's start, epoch milliseconds) is the version so later reads are newer.
    #[must_use]
    pub fn ad_report_day(p: AdReportDayV1, run_started_ms: i64) -> Self {
        Self {
            binding: Some((
                format!("{}_ad_account", p.platform),
                p.ad_account_id.clone(),
            )),
            subject_key: format!(
                "{}:{}:{}:{}",
                p.platform, p.ad_account_id, p.object_id, p.date
            ),
            version: run_started_ms,
            payload: ItemPayload::AdReportDay(Box::new(p)),
        }
    }

    /// An ad report run item: subject `<platform>:<account>:run:<run id>` (a discovery uses the
    /// connection in place of the account and `discovery` in place of `run`); the version is the
    /// run's start in epoch milliseconds.
    #[must_use]
    pub fn ad_report_run(p: AdReportRunV1, run_started_ms: i64) -> Self {
        let subject_key = match (&p.ad_account_id, p.kind) {
            (Some(account), crate::ads::AdRunKind::Report) => {
                format!("{}:{account}:run:{}", p.platform, p.run_id)
            }
            _ => format!("{}:{}:discovery:{}", p.platform, p.connection_id, p.run_id),
        };
        // The platform account the item is about: a report's own, or the one account a discovery
        // item carries (a connector sends one discovery item per account).
        let account = match (&p.ad_account_id, p.kind, p.accounts.as_slice()) {
            (Some(account), crate::ads::AdRunKind::Report, _) => Some(account.clone()),
            (_, crate::ads::AdRunKind::Discovery, [one]) => Some(one.platform_account_id.clone()),
            _ => None,
        };
        Self {
            binding: account.map(|a| (format!("{}_ad_account", p.platform), a)),
            subject_key,
            version: run_started_ms,
            payload: ItemPayload::AdReportRun(Box::new(p)),
        }
    }

    /// The event type the core emits for this item.
    #[must_use]
    pub const fn event_type(&self) -> &'static str {
        match self.payload {
            ItemPayload::GithubPullRequest(_) => GITHUB_PULL_REQUEST_SYNCED,
            ItemPayload::GithubBranch(_) => GITHUB_BRANCH_SYNCED,
            ItemPayload::GithubCheckSuite(_) => GITHUB_CHECK_SUITE_SYNCED,
            ItemPayload::GoogleCalendarEvent(_) => GOOGLE_CALENDAR_EVENT_SYNCED,
            ItemPayload::GoogleCalendarResynced(_) => GOOGLE_CALENDAR_RESYNCED,
            ItemPayload::GoogleMeetRecording(_) => GOOGLE_MEET_RECORDING_SYNCED,
            ItemPayload::GranolaNote(_) => GRANOLA_NOTE_SYNCED,
            ItemPayload::ZoomRecording(_) => ZOOM_RECORDING_SYNCED,
            ItemPayload::AdReportDay(_) => AD_REPORT_DAY_SYNCED,
            ItemPayload::AdReportRun(_) => AD_REPORT_RUN_COMPLETED,
        }
    }

    /// The payload as the event's JSON.
    ///
    /// # Errors
    /// Never for the payloads in this crate.
    pub fn payload_json(&self) -> Result<Value, serde_json::Error> {
        match &self.payload {
            ItemPayload::GithubPullRequest(p) => events::to_value(p),
            ItemPayload::GithubBranch(b) => events::to_value(b),
            ItemPayload::GithubCheckSuite(s) => events::to_value(s),
            ItemPayload::GoogleCalendarEvent(e) => events::to_value(e),
            ItemPayload::GoogleCalendarResynced(r) => events::to_value(r),
            ItemPayload::GoogleMeetRecording(r) => events::to_value(r),
            ItemPayload::GranolaNote(n) => events::to_value(n),
            ItemPayload::ZoomRecording(r) => events::to_value(r),
            ItemPayload::AdReportDay(d) => events::to_value(d),
            ItemPayload::AdReportRun(r) => events::to_value(r),
        }
    }
}

/// How a sync run reads the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncMode {
    /// The first full read after connecting (or after repositories were added).
    Backfill,
    /// The daily catch-up of what webhooks may have missed.
    Reconcile,
    /// Whatever changed since the cursor.
    Incremental,
}

impl SyncMode {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Backfill => "backfill",
            Self::Reconcile => "reconcile",
            Self::Incremental => "incremental",
        }
    }

    /// Parses a stored value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "backfill" => Self::Backfill,
            "reconcile" => Self::Reconcile,
            "incremental" => Self::Incremental,
            _ => return None,
        })
    }
}

/// How much one [`SyncSource::sync`] call may do before returning a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// Stop reading and return the cursor by this time.
    pub deadline: Timestamp,
    /// Read at most this many provider pages.
    pub max_pages: u32,
    /// For `reconcile`: read everything updated at or after this time (the previous run's
    /// watermark; the first run looks back 7 days). `None` for other modes.
    pub since: Option<Timestamp>,
}

/// One page of a sync run.
#[derive(Debug, Clone, PartialEq)]
pub struct SyncPage {
    /// The items found, to emit.
    pub items: Vec<NormalizedItem>,
    /// Where to continue (opaque to the core). On a `done` page, the stream's resting state,
    /// handed to the next run's first call (`None` clears it).
    pub cursor: Option<Value>,
    /// Whether the run is complete.
    pub done: bool,
}

/// Pull-based reading of a provider.
#[wrapt_core::contract(in_process = "a connector is a part of the server and works with its keys")]
#[async_trait]
pub trait SyncSource: Send + Sync {
    /// Reads one page of `stream`, continuing from `cursor`, within `budget`.
    ///
    /// # Errors
    /// As any connector call.
    async fn sync(
        &self,
        cx: &ConnCtx,
        stream: &str,
        mode: SyncMode,
        cursor: Option<Value>,
        budget: Budget,
    ) -> Result<SyncPage, ConnectorError>;

    /// Whether the core polls `stream` at all (ADR-0047 section 4): the `integrations.poll`
    /// schedule enqueues an incremental sync for each active connection whose stream answers
    /// `Some(interval)` and whose last run is older than that. `None` (the default) means the
    /// stream is not polled. A connector polls a stream of its own, not one that also backfills
    /// or reconciles, unless a run that a queued backfill or reconcile absorbs loses nothing, as
    /// with a sync-token stream (Google).
    fn poll_every(&self, _stream: &str) -> Option<Duration> {
        None
    }

    /// The interval for one poll of `stream`. The core asks only for streams for which
    /// `poll_every` answers `Some`, and passes the stream's resting cursor (`None` when there is
    /// none) and its clock's `now` (connectors hold no clock). A connector may shorten or
    /// lengthen the interval from that state; `None` skips the stream in this poll. The default
    /// is `poll_every`.
    fn poll_every_for(
        &self,
        stream: &str,
        _cursor: Option<&Value>,
        _now: Timestamp,
    ) -> Option<Duration> {
        self.poll_every(stream)
    }
}

// ---------------------------------------------------------------------------------------------
// Refresh

/// A freshly issued token.
#[derive(Clone)]
pub struct IssuedToken {
    /// The new access token.
    pub token: SecretString,
    /// When it expires.
    pub expires_at: Option<Timestamp>,
    /// A rotated refresh token, if the provider issued one.
    pub refresh_token: Option<SecretString>,
    /// When the refresh token expires.
    pub refresh_expires_at: Option<Timestamp>,
    /// The scopes the provider says the grant now holds; empty when the answer did not say
    /// (the stored scopes are then kept).
    pub scopes: Vec<String>,
}

impl fmt::Debug for IssuedToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedToken")
            .field("token", &"[redacted]")
            .field("expires_at", &self.expires_at)
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[redacted]"),
            )
            .field("refresh_expires_at", &self.refresh_expires_at)
            .finish()
    }
}

/// Renews short-lived tokens.
#[wrapt_core::contract(in_process = "a connector is a part of the server and works with its keys")]
#[async_trait]
pub trait TokenRefresher: Send + Sync {
    /// Issues a new token. `current` is the active token or refresh token (`None` for app
    /// installations, which are minted from the app's key).
    ///
    /// # Errors
    /// [`ConnectorError::InvalidGrant`] or [`Revoked`](ConnectorError::Revoked) when the grant
    /// is gone.
    async fn refresh(
        &self,
        cx: &RefreshCtx<'_>,
        current: Option<&SecretString>,
    ) -> Result<IssuedToken, ConnectorError>;
}

// ---------------------------------------------------------------------------------------------
// Tracked tokens

/// A token the provider issued for a holder, to be stored sealed by the core and revoked later.
#[derive(Clone)]
pub struct NewTrackedToken {
    /// The connection the token was issued through.
    pub connection: ConnectionId,
    /// Who holds it (a thread key such as `TH-12`).
    pub holder: String,
    /// The account at the provider (GitHub: the installation id).
    pub account: String,
    /// What the token covers (GitHub: repositories as `owner/name`).
    pub resources: Vec<String>,
    /// The permissions the token carries.
    pub permissions: BTreeMap<String, String>,
    /// The token was minted with a restriction in force (GitHub: public writes blocked).
    pub restricted: bool,
    /// When the provider stops accepting it.
    pub expires_at: Timestamp,
    /// The token. Secret: stored sealed, never shown.
    pub token: SecretString,
}

impl fmt::Debug for NewTrackedToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewTrackedToken")
            .field("connection", &self.connection)
            .field("holder", &self.holder)
            .field("account", &self.account)
            .field("resources", &self.resources)
            .field("permissions", &self.permissions)
            .field("restricted", &self.restricted)
            .field("expires_at", &self.expires_at)
            .field("token", &"[redacted]")
            .finish()
    }
}

/// Where a tracked token is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackedTokenState {
    /// Issued and not revoked.
    Live,
    /// A revocation was requested and has not succeeded yet.
    Revoking,
    /// The provider no longer accepts it.
    Revoked,
    /// It expired.
    Expired,
}

impl TrackedTokenState {
    /// The stable storage string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Revoking => "revoking",
            Self::Revoked => "revoked",
            Self::Expired => "expired",
        }
    }

    /// The state for a storage string, or `None` when it is unknown.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "live" => Some(Self::Live),
            "revoking" => Some(Self::Revoking),
            "revoked" => Some(Self::Revoked),
            "expired" => Some(Self::Expired),
            _ => None,
        }
    }
}

/// A tracked token as stored, without the secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedToken {
    /// The record id.
    pub id: Uuid,
    /// The provider id.
    pub provider: String,
    /// The connection the token was issued through.
    pub connection: ConnectionId,
    /// Who holds it.
    pub holder: String,
    /// The account at the provider.
    pub account: String,
    /// What the token covers.
    pub resources: Vec<String>,
    /// The permissions the token carries.
    pub permissions: BTreeMap<String, String>,
    /// Minted with a restriction in force.
    pub restricted: bool,
    /// When it was issued (the service clock).
    pub issued_at: Timestamp,
    /// When the provider stops accepting it.
    pub expires_at: Timestamp,
    /// Its state.
    pub state: TrackedTokenState,
    /// Why its revocation was requested.
    pub revoke_reason: Option<RevokeReason>,
    /// When its revocation was requested.
    pub revoke_requested_at: Option<Timestamp>,
    /// When it was settled revoked.
    pub revoked_at: Option<Timestamp>,
    /// Revocation attempts so far.
    pub attempts: u32,
}

/// Which tracked tokens a [`Host::tracked_tokens`] call lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackedTokenQuery {
    /// The provider id.
    pub provider: String,
    /// Only this holder.
    pub holder: Option<String>,
    /// Only this connection.
    pub connection: Option<ConnectionId>,
    /// Only tokens covering this resource (case-insensitive).
    pub resource: Option<String>,
    /// Only tokens minted with (`true`) or without (`false`) the restriction.
    pub restricted: Option<bool>,
    /// Only these states; empty means any state.
    pub states: Vec<TrackedTokenState>,
    /// Include rows whose `expires_at` has passed (by default only unexpired rows).
    pub include_expired: bool,
}

impl TrackedTokenQuery {
    /// A query for every unexpired token of a provider.
    #[must_use]
    pub fn provider(provider: &str) -> Self {
        Self {
            provider: provider.to_owned(),
            ..Self::default()
        }
    }
}

/// What a revocation call did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevocationSummary {
    /// Rows this call moved from `live` to `revoking`.
    pub requested: usize,
    /// Rows settled `revoked` during this call.
    pub revoked: usize,
    /// Rows among the given ids that are still `revoking` after the call.
    pub pending: usize,
}

/// Revokes tracked tokens at the provider.
#[wrapt_core::contract(in_process = "a connector is a part of the server and works with its keys")]
#[async_trait]
pub trait TokenRevoker: Send + Sync {
    /// Asks the provider to stop accepting `token`. Returns `Ok` when the provider no longer
    /// accepts it: a token that is already revoked or expired counts as revoked.
    ///
    /// # Errors
    /// [`ConnectorError::RateLimited`], [`Transient`](ConnectorError::Transient) and the other
    /// variants for a failed attempt; the core retries with backoff.
    async fn revoke_tracked(
        &self,
        cx: &ConnCtx,
        token: &SecretString,
    ) -> Result<(), ConnectorError>;

    /// Of the connection's live restricted tokens, the ids the provider's current state makes
    /// unsafe (GitHub: a covered repository turned public). The default finds none.
    ///
    /// # Errors
    /// As [`revoke_tracked`](Self::revoke_tracked).
    async fn stale_tracked(
        &self,
        _cx: &ConnCtx,
        _live: &[TrackedToken],
    ) -> Result<Vec<Uuid>, ConnectorError> {
        Ok(Vec::new())
    }
}

// ---------------------------------------------------------------------------------------------
// Host

/// Which connection of a provider a [`Host::conn_ctx`] call wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnSelector {
    /// This connection (any status except `revoked`).
    Id(ConnectionId),
    /// The provider's account with this external id.
    ExternalAccount(String),
    /// The oldest active connection of the provider.
    FirstActive,
    /// The user connection this person owns: the oldest `active` one, else the oldest one that is
    /// not `revoked` (so a caller can tell "needs a reconnect" from "no connection").
    UserProvider(Uuid),
}

/// What the core offers connectors that implement the domain traits (D3). Handed to the
/// connectors after construction, because the core is built with the connectors.
#[wrapt_core::contract(in_process = "a connector is a part of the server and works with its keys")]
#[async_trait]
pub trait Host: Send + Sync {
    /// A [`ConnCtx`] for a connection, or `None` when none matches (or none is active, for
    /// [`ConnSelector::FirstActive`]).
    ///
    /// # Errors
    /// [`IntegrationsError::Unavailable`] and [`Internal`](IntegrationsError::Internal).
    async fn conn_ctx(
        &self,
        cx: &Ctx,
        provider: &str,
        selector: ConnSelector,
    ) -> Result<Option<ConnCtx>, IntegrationsError>;

    /// The provider's active connections with their metadata, oldest first. Used to choose the
    /// installation that covers the most repositories of a thread.
    ///
    /// # Errors
    /// As [`conn_ctx`](Self::conn_ctx).
    async fn active_connections(
        &self,
        cx: &Ctx,
        provider: &str,
    ) -> Result<Vec<ConnectionInfo>, IntegrationsError>;

    /// Replaces a connection's metadata (a repository left the installation).
    ///
    /// # Errors
    /// As [`conn_ctx`](Self::conn_ctx), and [`NotFound`](IntegrationsError::NotFound).
    async fn update_metadata(
        &self,
        cx: &Ctx,
        id: ConnectionId,
        metadata: Value,
    ) -> Result<(), IntegrationsError>;

    /// Removes `scope` from a connection's `granted_scopes` (the provider said it was revoked:
    /// Gmail's `403 insufficientPermissions`). The default does nothing, for hosts that keep no
    /// scopes.
    ///
    /// # Errors
    /// As [`conn_ctx`](Self::conn_ctx), and [`NotFound`](IntegrationsError::NotFound).
    async fn remove_granted_scope(
        &self,
        _cx: &Ctx,
        _id: ConnectionId,
        _scope: &str,
    ) -> Result<(), IntegrationsError> {
        Ok(())
    }

    /// Stores a token the connector issued, sealed, and returns its record id. The default has
    /// no store and fails closed.
    ///
    /// # Errors
    /// [`IntegrationsError::Unavailable`] without a store, [`Internal`](IntegrationsError::Internal).
    async fn record_tracked_token(
        &self,
        _cx: &Ctx,
        _provider: &str,
        _token: NewTrackedToken,
    ) -> Result<Uuid, IntegrationsError> {
        Err(IntegrationsError::Unavailable)
    }

    /// The tracked tokens a query matches, never with the secret. The default has none.
    ///
    /// # Errors
    /// [`IntegrationsError::Internal`].
    async fn tracked_tokens(
        &self,
        _cx: &Ctx,
        _query: &TrackedTokenQuery,
    ) -> Result<Vec<TrackedToken>, IntegrationsError> {
        Ok(Vec::new())
    }

    /// Revokes tracked tokens: moves the live ones among `ids` to `revoking` and attempts every
    /// due revocation at the provider. The default fails closed.
    ///
    /// # Errors
    /// [`IntegrationsError::Unavailable`] without a store, [`Internal`](IntegrationsError::Internal).
    async fn revoke_tracked_tokens(
        &self,
        _cx: &Ctx,
        _ids: &[Uuid],
        _reason: RevokeReason,
    ) -> Result<RevocationSummary, IntegrationsError> {
        Err(IntegrationsError::Unavailable)
    }
}
