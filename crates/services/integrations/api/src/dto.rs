//! Request and response bodies of the status API (D13), snake_case on the wire. Nothing here
//! carries a stored credential: [`SecretValue`] only goes in, never out.

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use utoipa::ToSchema;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;

wrapt_core::id!(
    /// Id of a connection (`integrations.connection`).
    pub ConnectionId
);

/// A write-only secret: deserialises from a string, never serialises, and its `Debug` is
/// redacted. Read it with [`expose`](Self::expose) at the one place that stores or uses it.
#[derive(Clone)]
pub struct SecretValue(SecretString);

impl SecretValue {
    /// Wraps a plain string.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(SecretString::from(value.into()))
    }

    /// The secret. Call sites should be few and deliberate.
    #[must_use]
    pub fn expose(&self) -> &str {
        self.0.expose_secret()
    }

    /// The inner secret, for the SDK's [`SecretString`] parameters.
    #[must_use]
    pub fn into_secret(self) -> SecretString {
        self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretValue([redacted])")
    }
}

impl PartialEq for SecretValue {
    /// Compares the secrets (not constant-time; for tests and request equality only).
    fn eq(&self, other: &Self) -> bool {
        self.expose() == other.expose()
    }
}

impl Eq for SecretValue {}

impl<'de> Deserialize<'de> for SecretValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self::new)
    }
}

impl From<String> for SecretValue {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl utoipa::PartialSchema for SecretValue {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        utoipa::openapi::schema::ObjectBuilder::new()
            .schema_type(utoipa::openapi::schema::Type::String)
            .format(Some(utoipa::openapi::schema::SchemaFormat::KnownFormat(
                utoipa::openapi::KnownFormat::Password,
            )))
            .write_only(true)
            .into()
    }
}

impl ToSchema for SecretValue {}

/// Whether an object is shared by the organization or belongs to one person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScopeKind {
    /// The organization's connection, managed by admins.
    Org,
    /// A person's own connection.
    User,
}

impl ScopeKind {
    /// The value stored in `integrations.connection.scope_kind`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Org => "org",
            Self::User => "user",
        }
    }

    /// Parses a stored value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "org" => Some(Self::Org),
            "user" => Some(Self::User),
            _ => None,
        }
    }
}

/// The state of a connection (ADR-0015, D8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Working: webhooks are processed and sync runs.
    Active,
    /// The credentials no longer work; a person must reconnect.
    NeedsReauth,
    /// Suspended on the provider's side (for example a suspended GitHub installation).
    Paused,
    /// Disconnected, or the provider deleted the installation. Never reactivated by a delivery.
    Revoked,
    /// Failing for a reason that is not the credentials (for example a rejected App key).
    Error,
    /// The connection's lifetime ended.
    Expired,
}

impl Status {
    /// Every status, in the order of the column's `CHECK`.
    pub const ALL: [Self; 6] = [
        Self::Active,
        Self::NeedsReauth,
        Self::Paused,
        Self::Revoked,
        Self::Error,
        Self::Expired,
    ];

    /// The value stored in `integrations.connection.status`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::NeedsReauth => "needs_reauth",
            Self::Paused => "paused",
            Self::Revoked => "revoked",
            Self::Error => "error",
            Self::Expired => "expired",
        }
    }

    /// Parses a stored value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|status| status.as_str() == s)
    }

    /// Whether the connection serves webhooks and sync (only `active`).
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }

    /// Whether moving to this status pauses the connection's sync cursors (D8).
    #[must_use]
    pub const fn pauses_sync(self) -> bool {
        !self.is_active()
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a provider's connection is authorized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    /// A person authorizes in the provider's OAuth consent screen.
    Oauth2,
    /// A static API key.
    ApiKey,
    /// A service token issued for Wrapt.
    ServiceToken,
    /// An app installed in the provider's organization (GitHub App); tokens are minted per use.
    AppInstallation,
}

impl AuthMode {
    /// The wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Oauth2 => "oauth2",
            Self::ApiKey => "api_key",
            Self::ServiceToken => "service_token",
            Self::AppInstallation => "app_installation",
        }
    }
}

/// What a connector declares about itself (D2). The core serves it, plus whether the provider
/// is configured, as the catalog.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Descriptor {
    /// The provider id: `github`, `google`. Also the first path segment of its webhook URLs.
    pub id: String,
    /// The display name: "GitHub".
    pub name: String,
    /// How the connection is authorized.
    pub auth_mode: AuthMode,
    /// The scopes the connector supports.
    pub scope_kinds: Vec<ScopeKind>,
    /// JSON Schema of the connect `config` object.
    #[schema(value_type = std::collections::BTreeMap<String, Value>, additional_properties = true)]
    pub config_schema: Value,
    /// Every secret name the connect body may carry.
    pub secret_names: Vec<String>,
    /// The subset of `secret_names` that must be present.
    pub required_secrets: Vec<String>,
    /// The sync streams the connector offers (empty for webhook-only or pull-only providers).
    pub streams: Vec<String>,
    /// The most bytes of a webhook body the ingress reads (413 above it).
    pub max_body_bytes: u64,
    /// The short text on the provider's tile (`GH`), when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
    /// The provider's logo: `app` (the product glyph) or an `https:` or `data:image/` URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<String>,
}

/// A catalog row: the descriptor and whether this server can use the provider now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CatalogEntry {
    /// The connector's declaration.
    #[serde(flatten)]
    pub descriptor: Descriptor,
    /// Whether the server holds what the provider needs (for GitHub the App's key and id), so a
    /// connection can be made.
    pub configured: bool,
}

/// What kind of registration holds the instance's address (OV4g).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OriginBindingKind {
    /// The shared OAuth redirect address, registered in a provider's OAuth app.
    OauthRedirect,
    /// A connection's webhook address, registered at the provider.
    Webhook,
    /// Google Calendar's push address.
    Push,
}

/// A registration at a provider that holds this instance's address, so it must change when the
/// instance moves. Admin only: a webhook's path carries its endpoint token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OriginBinding {
    /// The provider id.
    pub provider: String,
    /// The provider's display name.
    pub name: String,
    /// What holds the address.
    pub kind: OriginBindingKind,
    /// Whether this instance holds what the provider needs (an OAuth app, a push address).
    pub configured: bool,
    /// How many connections of the provider this registration serves.
    pub connections: u32,
    /// The connection a webhook belongs to.
    pub connection: Option<ConnectionId>,
    /// The address path without any token, such as `/v1/github/{token}`.
    pub path: String,
    /// A webhook's real path, with its endpoint token. Never logged.
    pub webhook_path: Option<String>,
}

impl fmt::Debug for OriginBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OriginBinding")
            .field("provider", &self.provider)
            .field("kind", &self.kind)
            .field("configured", &self.configured)
            .field("connections", &self.connections)
            .field("connection", &self.connection)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// A person, by id and display name (never an id alone).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PersonRef {
    /// The user id.
    pub id: UserId,
    /// The display name.
    pub name: String,
}

/// The state of one sync stream of a connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct StreamStatus {
    /// The stream name.
    pub stream: String,
    /// `idle`, `running`, `paused` or `error`.
    pub status: String,
    /// When the last run finished successfully.
    #[schema(value_type = Option<String>, format = DateTime)]
    pub last_success_at: Option<Timestamp>,
    /// When the last run started.
    #[schema(value_type = Option<String>, format = DateTime)]
    pub last_run_at: Option<Timestamp>,
    /// The error code of the last failed run.
    pub last_error: Option<String>,
}

/// The Gmail scope that lets a person send mail from Wrapt (ADR-0110 §2). Optional: a Google
/// connection is healthy without it.
pub const GMAIL_SEND_SCOPE: &str = "https://www.googleapis.com/auth/gmail.send";

/// Whether a Google user connection can send mail (ADR-0110 §2, §8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EmailState {
    /// `gmail.send` is granted and the connection works.
    Enabled,
    /// The connection works but `gmail.send` was never granted (or was removed).
    NotEnabled,
    /// The connection needs a reconnect first (it is `needs_reauth`).
    ReconnectNeeded,
}

impl EmailState {
    /// The state of a connection with `status` and `granted_scopes`: `ReconnectNeeded` iff the
    /// status is `needs_reauth` (even when `gmail.send` is still stored), else `Enabled` iff
    /// `gmail.send` is granted, else `NotEnabled`.
    #[must_use]
    pub fn of(status: Status, granted_scopes: &[String]) -> Self {
        if status == Status::NeedsReauth {
            Self::ReconnectNeeded
        } else if granted_scopes.iter().any(|s| s == GMAIL_SEND_SCOPE) {
            Self::Enabled
        } else {
            Self::NotEnabled
        }
    }
}

/// The email capability of a Google user connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ConnectionEmail {
    /// Whether the connection can send mail.
    pub state: EmailState,
}

/// A connection as the status API shows it. Never a secret, ciphertext or key reference.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Connection {
    /// The connection id.
    pub id: ConnectionId,
    /// The provider id.
    pub provider: String,
    /// The provider's display name.
    pub provider_name: String,
    /// Organization or user connection.
    pub scope_kind: ScopeKind,
    /// The owner of a user connection.
    pub owner: Option<PersonRef>,
    /// The account's id at the provider (GitHub: the installation id).
    pub external_account_id: String,
    /// The account's display name (GitHub: the account login).
    pub display_name: String,
    /// The scopes or permissions the provider granted.
    pub granted_scopes: Vec<String>,
    /// The state.
    pub status: Status,
    /// Why the state is what it is, for people.
    pub status_detail: Option<String>,
    /// The code of the last error.
    pub last_error: Option<String>,
    /// Per-stream sync state.
    pub streams: Vec<StreamStatus>,
    /// The webhook path `/v1/<provider>/<token>`; shown to admins only.
    pub webhook_path: Option<String>,
    /// The connection's non-secret settings (the connect input validated against the
    /// descriptor's `config_schema`). Secrets are never here.
    #[schema(value_type = std::collections::BTreeMap<String, Value>, additional_properties = true)]
    pub config: serde_json::Map<String, serde_json::Value>,
    /// Whether the server's configuration declares this connection (same provider, org scope
    /// and external account id).
    pub configured_by_environment: bool,
    /// Whether the connection can send mail; present only for a Google user connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<ConnectionEmail>,
    /// When the connection was made.
    #[schema(value_type = String, format = DateTime)]
    pub created_at: Timestamp,
    /// When it last changed.
    #[schema(value_type = String, format = DateTime)]
    pub updated_at: Timestamp,
}

/// The `202` answer of `:connect` for an `oauth2` provider; send the browser to `authorize_url`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct OAuthStart {
    /// The provider's consent screen, with the state and PKCE challenge already in it.
    pub authorize_url: String,
    /// When the state expires; the consent must finish before.
    #[schema(value_type = String, format = DateTime)]
    #[schemars(with = "String")]
    pub expires_at: Timestamp,
}

/// `POST /integrations/connections:connect`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConnectRequest {
    /// The provider id from the catalog.
    pub provider: String,
    /// Organization or user connection.
    pub scope_kind: ScopeKind,
    /// Non-secret settings, validated against the descriptor's `config_schema`.
    #[serde(default)]
    #[schema(value_type = Object)]
    pub config: Map<String, Value>,
    /// Secrets by name; never echoed or logged.
    #[serde(default)]
    pub secrets: BTreeMap<String, SecretValue>,
}

/// `POST /integrations/connections/{id}:connect`: new settings and secrets for a connection.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReconnectRequest {
    /// Replaces the connection's non-secret settings when present.
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    pub config: Option<Map<String, Value>>,
    /// Secrets by name; each becomes a new version. Never echoed or logged.
    #[serde(default)]
    pub secrets: BTreeMap<String, SecretValue>,
}
