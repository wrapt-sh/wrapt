//! The service tier of the plugins contract (PL8, ADR-0115 section 2): the credentials of a
//! plugin that runs as its own service, and the two platform pieces the plugins service needs to
//! mint and keep them (the composition root implements both over identity and the secrets vault,
//! ADR-0015, as it does for plugin preferences).
//!
//! A service plugin gets a **token** (a service account under the agent ceiling, identity's) and a
//! webhook **signing secret** (kept sealed in the vault, never in the manifest, a log or an audit
//! row). Both are shown once: in the install, upgrade, enable and rotate responses. Those responses
//! carry a secret, so the HTTP layer marks them `OmitStoredBody` (ADR-0004) and they are never
//! kept in the idempotency store.

use std::fmt;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};

use crate::dto::PanelRef;
use crate::error::PluginsError;
use crate::install::DataCollectionView;

/// The token and the signing secret of a service plugin. Shown once; only a hash of the token and
/// a sealed copy of the secret are kept.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ServiceCredentials {
    /// The plugin token (`hrn_plg_...`): `Authorization: Bearer <token>` on the REST API and the
    /// MCP gateway, with exactly the approved scopes, data classes and projects.
    pub token: String,
    /// The first characters of the token, to tell tokens apart.
    pub token_prefix: String,
    /// The webhook signing secret: `Workplace-Signature` is an HMAC-SHA-256 under it.
    pub signing_secret: String,
    /// When the token expires.
    pub expires_at: Timestamp,
}

impl fmt::Debug for ServiceCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceCredentials")
            .field("token_prefix", &self.token_prefix)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// What a plugin's account holds: exactly what the admin approved, as wire names (`tasks:read`,
/// `crm.pii`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceAccountSpec {
    /// The plugin id.
    pub plugin_id: String,
    /// Module scopes.
    pub scopes: Vec<String>,
    /// Data classes.
    pub data_classes: Vec<String>,
    /// The projects the token reaches while project isolation is on.
    pub projects: Vec<Uuid>,
}

/// A new plugin account and its token.
#[derive(Clone, PartialEq, Eq)]
pub struct MintedAccount {
    /// The account (identity's service account).
    pub account_id: Uuid,
    /// The token, shown once.
    pub token: String,
    /// The first characters of the token.
    pub token_prefix: String,
    /// When the token expires.
    pub expires_at: Timestamp,
}

impl fmt::Debug for MintedAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MintedAccount")
            .field("account_id", &self.account_id)
            .field("token_prefix", &self.token_prefix)
            .finish_non_exhaustive()
    }
}

/// The identity side: mints, narrows and revokes the account behind a plugin token.
#[wrapt_core::contract(in_process = "keys stay in the server")]
#[async_trait]
pub trait ServiceIdentity: Send + Sync {
    /// Creates the plugin's account and token.
    ///
    /// # Errors
    /// `Forbidden`, `Invalid` (the agent ceiling), `Internal`.
    async fn create(
        &self,
        cx: &Ctx,
        spec: &ServiceAccountSpec,
    ) -> Result<MintedAccount, PluginsError>;

    /// Replaces what a live account holds; effective on the next request.
    ///
    /// # Errors
    /// `NotFound` (no live account), `Forbidden`, `Invalid`, `Internal`.
    async fn renarrow(
        &self,
        cx: &Ctx,
        account_id: Uuid,
        spec: &ServiceAccountSpec,
    ) -> Result<(), PluginsError>;

    /// Revokes the account and its token at once. Revoking a revoked account succeeds.
    ///
    /// # Errors
    /// `Forbidden`, `Internal`.
    async fn revoke(&self, cx: &Ctx, account_id: Uuid) -> Result<(), PluginsError>;
}

/// The secrets vault side (ADR-0015, envelope encryption): seals and opens a plugin's signing
/// secret. The sealed form is an opaque text the plugins service stores next to the credential.
#[wrapt_core::contract(in_process = "keys stay in the server")]
#[async_trait]
pub trait ServiceVault: Send + Sync {
    /// Seals `secret` for `plugin_id`.
    ///
    /// # Errors
    /// `Unavailable` (no key configured), `Internal`.
    async fn seal(&self, plugin_id: &str, secret: &str) -> Result<String, PluginsError>;

    /// Opens what [`seal`](Self::seal) sealed for the same `plugin_id`.
    ///
    /// # Errors
    /// `Unavailable`, `Internal`.
    async fn open(&self, plugin_id: &str, sealed: &str) -> Result<String, PluginsError>;
}

/// The two platform pieces a service-tier plugin needs.
#[derive(Clone)]
pub struct ServiceTierDeps {
    /// Mints, narrows and revokes plugin tokens.
    pub identity: std::sync::Arc<dyn ServiceIdentity>,
    /// Seals the webhook signing secrets.
    pub vault: std::sync::Arc<dyn ServiceVault>,
}

impl fmt::Debug for ServiceTierDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceTierDeps").finish_non_exhaustive()
    }
}

/// The last health check of a service plugin (PL8 D8): `healthy`, `unhealthy` or `unknown` (not
/// checked yet), when, and the warnings of the last tool refresh.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ServiceHealthView {
    /// The approved endpoint of the service (`service.endpoint` of the installed manifest).
    pub endpoint: Option<String>,
    /// `healthy`, `unhealthy` or `unknown`.
    pub status: String,
    /// When the last check ran.
    pub checked_at: Option<Timestamp>,
    /// A short error text of the last failed check, never a response body.
    pub last_error: Option<String>,
    /// How many checks in a row failed.
    pub consecutive_failures: i64,
    /// Warnings of the last tool refresh (tools the plugin returned that the admin did not
    /// approve, invalid schemas).
    pub warnings: serde_json::Value,
    /// The iframe panels the approved manifest declares.
    pub panels: Vec<PanelRef>,
    /// The event types the plugin may publish (approved).
    pub events_publish: Vec<String>,
    /// The event types the plugin may receive as webhooks (approved).
    pub events_consume: Vec<String>,
    /// The `plugin_data` collections the plugin may use, with their data classes (approved).
    pub data_collections: Vec<DataCollectionView>,
    /// The doc names (`<plugin id>.<tool>`) of the stored, approved tools.
    pub tools: Vec<String>,
}

/// What a tool refresh found (PL8 D6): the tools now offered and what was ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ServiceToolsView {
    /// The doc names (`<plugin id>.<tool>`) of the tools now offered: the approved tools the
    /// plugin serves.
    pub tools: Vec<String>,
    /// What the refresh ignored: a tool the plugin returned that the admin did not approve, an
    /// invalid schema or name, an approved tool the plugin did not return. The same list is kept
    /// in the plugin's health `warnings`.
    pub warnings: serde_json::Value,
}

/// One webhook delivery (PL8 D4, ADR-0006): the event, how it went, never a body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DeliveryView {
    /// The delivery id: the stable `Workplace-Delivery-Id` of every attempt.
    pub id: Uuid,
    /// The plugin.
    pub plugin_id: String,
    /// The event id (`Workplace-Event-Id`).
    pub event_id: Uuid,
    /// The event type as the plugin sees it (`Workplace-Event-Type`).
    pub event_type: String,
    /// `pending`, `retrying`, `delivered`, `dead`, `cancelled` or `cancelled_unauthorized`.
    pub status: String,
    /// Attempts made.
    pub attempts: i64,
    /// When the next attempt is due, while the delivery is open.
    pub next_attempt_at: Option<Timestamp>,
    /// The HTTP status of the last attempt, if the plugin answered.
    pub last_status: Option<i64>,
    /// A short error text of the last failed attempt (truncated, never a body).
    pub last_error: Option<String>,
    /// When the delivery was queued.
    pub created_at: Timestamp,
    /// When it ended, if it did.
    pub settled_at: Option<Timestamp>,
}

/// A page of deliveries, newest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DeliveryPage {
    /// The deliveries.
    pub items: Vec<DeliveryView>,
    /// The cursor of the next page, if there is one.
    pub next_cursor: Option<String>,
}

/// A plugin publishing an event (PL8 D5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PublishEventRequest {
    /// The plugin's event type, `<plugin id with - as _>.<entity>.<verb>`, one of its approved
    /// `events_publish`.
    #[serde(rename = "type")]
    pub event_type: String,
    /// What it is about, as the plugin names it (free text up to 200 characters).
    #[serde(default)]
    pub subject: Option<String>,
    /// The project it belongs to; one of the projects the token holds.
    #[serde(default)]
    pub project: Option<Uuid>,
    /// The payload: a JSON object of at most 64 KiB.
    pub data: serde_json::Value,
}

/// A published plugin event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PublishedEvent {
    /// The event id.
    pub event_id: Uuid,
}

/// The service tier's operations beyond the lifecycle (PL8 T4 to T6). Every method authorizes the
/// caller itself.
#[wrapt_core::contract]
#[async_trait]
pub trait PluginServiceTier: Send + Sync {
    /// The distinct, sorted origins (`scheme://host[:port]`, default ports omitted) of the
    /// endpoints of enabled service plugins that declare at least one panel. The server uses it
    /// to build the `frame-src` of the page it serves, so it takes no caller: it is internal and
    /// never offered on a route. It holds no path and no wildcard.
    ///
    /// # Errors
    /// `Unavailable` or `Internal` when the plugins cannot be read.
    async fn panel_origins(&self) -> Result<Vec<String>, PluginsError>;

    /// The last health check of a service plugin. Admin only.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound`, `InvalidState("not_a_service_plugin")`.
    async fn service_health(&self, cx: &Ctx, id: &str) -> Result<ServiceHealthView, PluginsError>;

    /// Asks the plugin for its tools again (`tools/list`) and keeps those the admin approved. Admin
    /// only. A plugin that cannot be reached keeps the tools it had.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound`, `InvalidState("not_a_service_plugin")`,
    /// `InvalidState("not_enabled")`, `Unavailable` (the plugin did not answer a usable list).
    async fn refresh_tools(&self, cx: &Ctx, id: &str) -> Result<ServiceToolsView, PluginsError>;

    /// A page of the plugin's webhook deliveries, newest first, optionally of one status. Admin
    /// only.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound`, `Invalid` (an unknown status or a bad cursor).
    async fn deliveries(
        &self,
        cx: &Ctx,
        id: &str,
        status: Option<&str>,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<DeliveryPage, PluginsError>;

    /// Puts a dead delivery back in the queue, due now, and turns the plugin's webhook
    /// subscription back on if it was off. Admin only.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound`, `InvalidState("not_dead")`.
    async fn retry_delivery(
        &self,
        cx: &Ctx,
        id: &str,
        delivery: Uuid,
    ) -> Result<DeliveryView, PluginsError>;

    /// Publishes a plugin event. The caller is the plugin's own token (its plugin id must be
    /// `id`) or an admin. The plugin id comes from the credential, never from the body.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound`, `Invalid` (a type outside the approved list or the plugin's
    /// namespace, a core event type, a payload over 64 KiB, a project the token does not hold).
    async fn publish_event(
        &self,
        cx: &Ctx,
        id: &str,
        req: PublishEventRequest,
    ) -> Result<PublishedEvent, PluginsError>;
}

/// Which door a `plugin_data` call comes through (PL8 D7 and amendment A10).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataAccess {
    /// `/plugins/{id}/data/...`: the plugin's own token (its plugin id must be the path's) or an
    /// admin. Agents are refused.
    Service,
    /// `/plugins/{id}/panel-data/...`: a member who may see the plugin in the project, acting
    /// through the host. The plugin's token is refused here, and so are agents and guests.
    Viewer,
}

/// Where a `plugin_data` call works: the door, the plugin, the project as the caller named it
/// (a slug or an id; `None` for the caller's only project) and the collection.
#[derive(Debug, Clone, Copy)]
pub struct DataAddress<'a> {
    /// The door.
    pub access: DataAccess,
    /// The plugin id of the path.
    pub plugin: &'a str,
    /// The `project` parameter, resolved with the caller's principal.
    pub project: Option<&'a str>,
    /// The collection, one the approved manifest declares.
    pub collection: &'a str,
}

/// One `plugin_data` document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DataDoc {
    /// The project the document belongs to.
    pub project_id: Uuid,
    /// The collection.
    pub collection: String,
    /// The key, `[a-z0-9_.-]{1,64}`.
    pub key: String,
    /// The document: any JSON value, at most 256 KiB.
    pub doc: serde_json::Value,
    /// The version: 1 when created, plus one with every write. `If-Match` compares it.
    pub version: i64,
    /// The person the document is about, if the plugin said so (access, erasure and retention,
    /// ADR-0019).
    pub subject_user_id: Option<Uuid>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
}

/// A page of documents of one collection, in key order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DataPage {
    /// The documents.
    pub items: Vec<DataDoc>,
    /// The cursor of the next page, if there is one.
    pub next_cursor: Option<String>,
}

/// The body of a write.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DataWrite {
    /// The document: any JSON value, at most 256 KiB.
    pub doc: serde_json::Value,
    /// The person the document is about. Only the plugin's own token may set it; a write through
    /// the host keeps what is stored.
    #[serde(default)]
    pub subject_user_id: Option<Uuid>,
}

/// What a write did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DataWritten {
    /// The document as stored.
    pub doc: DataDoc,
    /// Whether the write created it (`201`) rather than replaced it (`200`).
    pub created: bool,
}

/// The `plugin_data` store of service-tier plugins (PL8 D7, A3, A10). Every method authorizes the
/// caller itself and every statement it runs names the plugin and the project.
///
/// A collection is one the plugin's approved manifest declares in
/// `permissions.data_collections` with a data class. A call needs that class (`internal` needs
/// none): the plugin's token needs it among its classes, and so does an admin or a member.
#[wrapt_core::contract]
#[async_trait]
pub trait PluginData: Send + Sync {
    /// One document.
    ///
    /// # Errors
    /// `Forbidden`, `NotFound` (no plugin, no document, a project the caller or the plugin does
    /// not reach), `InvalidState("not_enabled")`, `Invalid` (a collection the manifest does not
    /// declare, a bad key or project).
    async fn data_get(
        &self,
        cx: &Ctx,
        #[in_process = "borrowed from a request; a plugin uses the REST API of its data"]
        at: DataAddress<'_>,
        key: &str,
    ) -> Result<DataDoc, PluginsError>;

    /// Creates or replaces a document; with `expected_version` it replaces exactly that version.
    ///
    /// # Errors
    /// As [`data_get`](Self::data_get), plus `VersionConflict` (the stored version differs),
    /// `Refused("data_too_large")` (over 256 KiB) and `Refused("data_limit_reached")` (10 000
    /// documents in the project).
    async fn data_put(
        &self,
        cx: &Ctx,
        #[in_process = "borrowed from a request; a plugin uses the REST API of its data"]
        at: DataAddress<'_>,
        key: &str,
        write: DataWrite,
        expected_version: Option<i64>,
    ) -> Result<DataWritten, PluginsError>;

    /// Deletes a document; with `expected_version` only that version. A missing document is
    /// `NotFound`.
    ///
    /// # Errors
    /// As [`data_get`](Self::data_get), plus `VersionConflict`.
    async fn data_delete(
        &self,
        cx: &Ctx,
        #[in_process = "borrowed from a request; a plugin uses the REST API of its data"]
        at: DataAddress<'_>,
        key: &str,
        expected_version: Option<i64>,
    ) -> Result<(), PluginsError>;

    /// A page of the collection in key order; `cursor` is the previous page's `next_cursor`.
    ///
    /// # Errors
    /// As [`data_get`](Self::data_get).
    async fn data_list(
        &self,
        cx: &Ctx,
        #[in_process = "borrowed from a request; a plugin uses the REST API of its data"]
        at: DataAddress<'_>,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<DataPage, PluginsError>;
}
