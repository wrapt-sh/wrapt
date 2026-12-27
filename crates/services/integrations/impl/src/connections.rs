//! Connections (D7): connecting, reconnecting, disconnecting, reading, and the connections the
//! configuration declares (`ensure_configured`).

use std::collections::BTreeMap;

use aws_lc_rs::rand;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Map, Value, json};
use subtle::ConstantTimeEq;
use uuid::Uuid;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, FieldError};
use wrapt_db::Tx;
use wrapt_integrations_api::dto::{
    AuthMode, ConnectRequest, Connection, ConnectionId, PersonRef, ReconnectRequest, ScopeKind,
    Status,
};
use wrapt_integrations_api::events::{
    CONNECTION_CONNECTED, CONNECTION_STATUS_CHANGED, ConnectionConnectedV1,
    ConnectionStatusChangedV1,
};
use wrapt_integrations_api::sdk::{
    ConnectCtx, ConnectInput, ConnectorError, CredentialKind, TokenSet,
};
use wrapt_integrations_api::{CatalogEntry, IntegrationsError, IntegrationsService};
use wrapt_jobs::JobDraft;

use crate::SCHEMA;
use crate::credentials::PutOptions;
use crate::error::{CoreError, CoreResult};
use crate::events::{connection_subject, emit};
use crate::refresh::access_kind;
use crate::rows::{self, ConnRow, select_conn};
use crate::service::Integrations;

/// The job kind of a sync run (the handler lives with the sync framework).
pub const SYNC_KIND: &str = "integrations.sync";

/// A connection by its identity (the unique index), locking it.
const IDENTITY_LOOKUP: &str = select_conn!(
    "WHERE provider = $1 AND scope_kind = $2 \
     AND COALESCE(owner_user_id, '00000000-0000-0000-0000-000000000000'::uuid) \
         = COALESCE($3, '00000000-0000-0000-0000-000000000000'::uuid) \
     AND external_account_id = $4 FOR NO KEY UPDATE"
);

/// The credential kind a connect secret is stored as: `webhook_secret` is the webhook signing
/// secret, `refresh_token` is an OAuth refresh token (a series of its own, so a pasted pair of
/// tokens keeps both); every other secret is the provider's access credential for its auth mode.
#[must_use]
pub fn credential_kind_for(auth_mode: AuthMode, secret_name: &str) -> CredentialKind {
    if secret_name == "webhook_secret" {
        CredentialKind::WebhookSecret
    } else if secret_name == "refresh_token" {
        CredentialKind::OauthRefresh
    } else {
        access_kind(auth_mode)
    }
}

/// What [`Integrations::ensure_configured`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EnsureReport {
    /// Providers connected for the first time.
    pub connected: Vec<String>,
    /// Providers reconnected because their connection was not active.
    pub reconnected: Vec<String>,
    /// `provider/secret` pairs that got a new version because the configured secret changed.
    pub rotated: Vec<String>,
    /// Declared connections that were left alone, and why.
    pub skipped: Vec<String>,
    /// Providers left for later because their plugin is not enabled yet: the startup loop keeps
    /// ensuring until this is empty, so enabling the plugin creates the connection.
    pub deferred: Vec<String>,
}

/// The tokens of a finished OAuth consent, for [`Integrations::persist_connection`].
pub(crate) struct OauthGrant<'a> {
    pub(crate) tokens: &'a TokenSet,
    /// When the flow was started: a connection disconnected after this is not revived by it.
    pub(crate) state_created_at: Timestamp,
    /// Whether the tokens are stored as credentials. `false` for a provider that keeps none
    /// (`OAuthProvider::keeps_tokens`): no credential row is written and no refresh token is
    /// required; the disconnect-race guard still applies.
    pub(crate) store_tokens: bool,
}

/// Why connecting from OAuth tokens failed.
#[derive(Debug)]
pub(crate) enum OauthConnectError {
    /// The connection was disconnected while the flow was in flight.
    Revoked,
    /// A new connection needs a refresh token and the provider sent none.
    NoRefreshToken,
    /// The consent was for another account than the connection being reconnected.
    AccountMismatch,
    Api(IntegrationsError),
}

impl From<IntegrationsError> for OauthConnectError {
    fn from(error: IntegrationsError) -> Self {
        Self::Api(error)
    }
}

impl From<CoreError> for OauthConnectError {
    fn from(error: CoreError) -> Self {
        Self::Api(error.into())
    }
}

/// Why persisting a connection failed.
enum PersistError {
    Revoked,
    NoRefreshToken,
    Api(IntegrationsError),
}

impl From<IntegrationsError> for PersistError {
    fn from(error: IntegrationsError) -> Self {
        Self::Api(error)
    }
}

impl From<CoreError> for PersistError {
    fn from(error: CoreError) -> Self {
        Self::Api(error.into())
    }
}

impl From<PersistError> for OauthConnectError {
    fn from(error: PersistError) -> Self {
        match error {
            PersistError::Revoked => Self::Revoked,
            PersistError::NoRefreshToken => Self::NoRefreshToken,
            PersistError::Api(e) => Self::Api(e),
        }
    }
}

impl From<PersistError> for IntegrationsError {
    fn from(error: PersistError) -> Self {
        match error {
            PersistError::Api(e) => e,
            PersistError::Revoked | PersistError::NoRefreshToken => Self::Internal,
        }
    }
}

/// What a connect or reconnect asks for.
struct ConnectArgs<'a> {
    provider: &'a str,
    scope: ScopeKind,
    owner: Option<Uuid>,
    config: Map<String, Value>,
    provided: BTreeMap<String, SecretString>,
    /// The connection being reconnected.
    target: Option<Uuid>,
}

struct Declared {
    provider: String,
    external_account_id: String,
    config: Map<String, Value>,
    secrets: BTreeMap<String, SecretString>,
}

pub(crate) struct Viewer {
    pub(crate) user: Uuid,
    pub(crate) admin: bool,
    /// The first-run gate still holds the caller (ADR-0109 §4): an admin is then treated as a
    /// member, and what is not theirs is refused with `forbidden` rather than hidden.
    pub(crate) pending: bool,
}

pub(crate) fn human(cx: &Ctx) -> Result<Viewer, IntegrationsError> {
    let p = cx.principal();
    let allowed = p.is_system()
        || (p.role != Role::Guest && p.kind != PrincipalKind::Agent && p.agent.is_none());
    if !allowed {
        return Err(IntegrationsError::Forbidden);
    }
    Ok(Viewer {
        user: p.user_id.as_uuid(),
        // A pending admin is narrowed to their own user connections (ADR-0109 §4).
        admin: (p.is_system() || p.role == Role::Admin) && !p.onboarding_pending,
        pending: p.onboarding_pending,
    })
}

fn map_connect_error(error: ConnectorError) -> IntegrationsError {
    match error {
        ConnectorError::Unauthorized | ConnectorError::NotFound => {
            IntegrationsError::ProviderRejected("the provider refused the credentials".to_owned())
        }
        ConnectorError::InvalidGrant(m) | ConnectorError::Revoked(m) => {
            IntegrationsError::ProviderRejected(m)
        }
        // `bad_config:<field>` names the offending config field: a field-level 422 the form can
        // show on that field. A plain `bad_config` (and every other code) stays a rejection.
        ConnectorError::Permanent { code, message } if code.starts_with("bad_config:") => {
            let field = &code["bad_config:".len()..];
            IntegrationsError::InvalidConfig(vec![FieldError::new(
                format!("/config/{field}"),
                "required",
                message,
            )])
        }
        ConnectorError::Permanent { message, .. } => IntegrationsError::ProviderRejected(message),
        ConnectorError::RateLimited { .. }
        | ConnectorError::Unavailable { .. }
        | ConnectorError::Transient(_) => IntegrationsError::ProviderUnavailable,
        _ => IntegrationsError::ProviderUnavailable,
    }
}

fn validate_config(schema: &Value, config: &Map<String, Value>) -> Result<(), IntegrationsError> {
    let validator = jsonschema::validator_for(schema).map_err(|e| {
        tracing::error!(error = %e, "integrations: a descriptor's config schema is invalid");
        IntegrationsError::Internal
    })?;
    let instance = Value::Object(config.clone());
    let errors: Vec<FieldError> = validator
        .iter_errors(&instance)
        .map(|e| {
            FieldError::new(
                format!("/config{}", e.instance_path()),
                "invalid",
                e.to_string(),
            )
        })
        .collect();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(IntegrationsError::InvalidConfig(errors))
    }
}

fn webhook_token() -> CoreResult<String> {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes).map_err(|_| CoreError::Invariant("random source".to_owned()))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

impl Integrations {
    // -----------------------------------------------------------------------------------------
    // Reads

    /// A connection the caller may see.
    ///
    /// # Errors
    /// [`IntegrationsError::NotFound`] for a missing or invisible connection.
    pub async fn get(&self, cx: &Ctx, id: ConnectionId) -> Result<Connection, IntegrationsError> {
        let viewer = human(cx)?;
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx)
            .await
            .map_err(CoreError::from)?;
        let row = rows::load(&mut tx, id.as_uuid(), false).await?;
        let streams = match &row {
            Some(row) => rows::streams(&mut tx, row.id).await?,
            None => Vec::new(),
        };
        tx.rollback().await.map_err(CoreError::from)?;
        let row = row
            .filter(|r| visible(&viewer, r))
            .ok_or(IntegrationsError::NotFound)?;
        let declared = self.declared_keys();
        Ok(self.enrich(&viewer, row, streams, &declared).await?)
    }

    /// The connections the caller may see: all for admins, their own user connections for
    /// members.
    ///
    /// # Errors
    /// [`IntegrationsError::Forbidden`] for guests and agents.
    pub async fn list_for(&self, cx: &Ctx) -> Result<Vec<Connection>, IntegrationsError> {
        let viewer = human(cx)?;
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx)
            .await
            .map_err(CoreError::from)?;
        let found: Vec<ConnRow> = sqlx::query_as(select_conn!(
            "WHERE ($1 OR owner_user_id = $2) AND provider NOT IN ('runner_secret', 'mail_secret') \
             ORDER BY created_at, id"
        ))
        .bind(viewer.admin)
        .bind(viewer.user)
        .fetch_all(&mut *tx)
        .await
        .map_err(CoreError::from)?;
        let mut with_streams = Vec::with_capacity(found.len());
        for row in found {
            let streams = rows::streams(&mut tx, row.id).await?;
            with_streams.push((row, streams));
        }
        tx.rollback().await.map_err(CoreError::from)?;
        let declared = self.declared_keys();
        let mut out = Vec::with_capacity(with_streams.len());
        for (row, streams) in with_streams {
            out.push(self.enrich(&viewer, row, streams, &declared).await?);
        }
        Ok(out)
    }

    async fn enrich(
        &self,
        viewer: &Viewer,
        row: ConnRow,
        streams: Vec<wrapt_integrations_api::dto::StreamStatus>,
        declared: &[(String, String)],
    ) -> CoreResult<Connection> {
        let name = self
            .descriptor(&row.provider)
            .map_or_else(|| row.provider.clone(), |d| d.name.clone());
        let mut dto = rows::dto(&row, &name, streams)?;
        dto.configured_by_environment = row.scope_kind == "org"
            && declared
                .iter()
                .any(|(p, id)| *p == row.provider && *id == row.external_account_id);
        if let Some(owner) = row.owner_user_id {
            let display = self
                .0
                .identity
                .user(wrapt_core::id::UserId::from_uuid(owner))
                .await
                .ok()
                .flatten()
                .map(|u| u.display_name);
            dto.owner = Some(PersonRef {
                id: wrapt_core::id::UserId::from_uuid(owner),
                name: display.unwrap_or_else(|| "Unknown user".to_owned()),
            });
        }
        if viewer.admin {
            dto.webhook_path = row
                .webhook_token
                .as_ref()
                .map(|t| format!("/v1/{}/{}", row.provider, t));
        }
        Ok(dto)
    }

    /// The active secrets of one kind of a connection, newest first (webhook verification).
    /// Internal: nothing in `-api` returns them.
    ///
    /// # Errors
    /// [`IntegrationsError::KeyMissing`] without a key; database failures.
    pub async fn active_secrets(
        &self,
        id: ConnectionId,
        kind: CredentialKind,
        purpose: &str,
    ) -> Result<Vec<SecretString>, IntegrationsError> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx)
            .await
            .map_err(CoreError::from)?;
        let secrets = self
            .0
            .credentials
            .active_secrets(&mut tx, id, kind, purpose)
            .await?;
        tx.rollback().await.map_err(CoreError::from)?;
        Ok(secrets)
    }

    // -----------------------------------------------------------------------------------------
    // Connect, reconnect, disconnect

    /// Connects `provider` (or, for the same account, reconnects it) with the authority of `cx`.
    /// `owner` is the owning user for user connections.
    async fn connect_flow(
        &self,
        cx: &Ctx,
        args: ConnectArgs<'_>,
    ) -> Result<Uuid, IntegrationsError> {
        let ConnectArgs {
            provider,
            scope,
            owner,
            config,
            provided,
            target,
        } = args;
        let connector = self
            .connector(provider)
            .cloned()
            .ok_or(IntegrationsError::UnknownProvider)?;
        let descriptor = self
            .descriptor(provider)
            .cloned()
            .ok_or(IntegrationsError::UnknownProvider)?;
        if !descriptor.scope_kinds.contains(&scope) {
            return Err(IntegrationsError::UnsupportedScope);
        }
        if !self.provider_available(provider) {
            return Err(IntegrationsError::ProviderNotConfigured);
        }
        if descriptor.auth_mode == AuthMode::Oauth2 {
            // Only the HTTP layer starts a consent; the service never takes secrets for it.
            return Err(IntegrationsError::OauthRequired);
        }
        if !self.key_configured() {
            return Err(IntegrationsError::KeyMissing);
        }
        validate_config(&descriptor.config_schema, &config)?;
        for name in provided.keys() {
            if !descriptor.secret_names.contains(name) {
                return Err(IntegrationsError::InvalidConfig(vec![FieldError::new(
                    format!("/secrets/{name}"),
                    "unknown_secret",
                    format!("`{name}` is not a secret of {}", descriptor.name),
                )]));
            }
        }

        // The stored connection, when reconnecting: its stored secrets fill what the caller
        // left out, so a reconnect can revalidate with the credentials it already has.
        let cx_sys = self.system_cx();
        let mut effective = provided.clone();
        let existing = match target {
            Some(id) => {
                let mut tx = Tx::begin(&self.0.db, SCHEMA, cx)
                    .await
                    .map_err(CoreError::from)?;
                let row = rows::load(&mut tx, id, false)
                    .await?
                    .ok_or(IntegrationsError::NotFound)?;
                for name in &descriptor.required_secrets {
                    if effective.contains_key(name) {
                        continue;
                    }
                    let kind = credential_kind_for(descriptor.auth_mode, name);
                    if let Some(stored) = self
                        .0
                        .credentials
                        .newest_active(&mut tx, ConnectionId::from_uuid(id), kind, "reconnect")
                        .await?
                    {
                        effective.insert(name.clone(), stored.secret);
                    }
                }
                tx.rollback().await.map_err(CoreError::from)?;
                Some(row)
            }
            None => None,
        };
        let _ = cx_sys;
        for name in &descriptor.required_secrets {
            if !effective.contains_key(name) {
                return Err(IntegrationsError::MissingSecret(name.clone()));
            }
        }

        let ccx = ConnectCtx {
            cx,
            scope_kind: scope,
            gate: self.gate(provider),
            now: self.0.clock.now(),
        };
        let discovered = connector
            .connect()
            .connect(
                &ccx,
                &ConnectInput {
                    config: config.clone(),
                    secrets: effective,
                },
            )
            .await
            .map_err(map_connect_error)?;
        if let Some(row) = &existing
            && row.external_account_id != discovered.external_account_id
        {
            return Err(IntegrationsError::ProviderRejected(
                "the credentials belong to another account".to_owned(),
            ));
        }

        let connection_id = self
            .persist_connection(
                cx,
                provider,
                scope,
                owner,
                &config,
                &provided,
                discovered,
                existing.as_ref(),
                None,
            )
            .await?;
        Ok(connection_id)
    }

    /// Connects (or reconnects) from the tokens of a finished OAuth consent (SV3b D3): the
    /// connector discovers the account with the access token, then the tokens are stored as the
    /// `oauth` and `oauth_refresh` credentials. `target` is the connection being reconnected.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn connect_oauth(
        &self,
        cx: &Ctx,
        provider: &str,
        scope: ScopeKind,
        owner: Option<Uuid>,
        target: Option<Uuid>,
        tokens: &TokenSet,
        state_created_at: Timestamp,
    ) -> Result<Uuid, OauthConnectError> {
        let connector = self
            .connector(provider)
            .cloned()
            .ok_or(IntegrationsError::UnknownProvider)?;
        let existing = match target {
            Some(id) => {
                let mut tx = Tx::begin(&self.0.db, SCHEMA, cx)
                    .await
                    .map_err(CoreError::from)?;
                let row = rows::load(&mut tx, id, false).await?;
                tx.rollback().await.map_err(CoreError::from)?;
                Some(row.ok_or(IntegrationsError::NotFound)?)
            }
            None => None,
        };
        let ccx = ConnectCtx {
            cx,
            scope_kind: scope,
            gate: self.gate(provider),
            now: self.0.clock.now(),
        };
        let mut secrets = BTreeMap::new();
        secrets.insert("access_token".to_owned(), tokens.access_token.clone());
        let mut discovered = connector
            .connect()
            .connect(
                &ccx,
                &ConnectInput {
                    config: Map::new(),
                    secrets,
                },
            )
            .await
            .map_err(map_connect_error)?;
        if let Some(row) = &existing
            && row.external_account_id != discovered.external_account_id
        {
            return Err(OauthConnectError::AccountMismatch);
        }
        discovered.granted_scopes.clone_from(&tokens.scopes);
        let store_tokens = connector
            .oauth()
            .is_none_or(wrapt_integrations_api::sdk::OAuthProvider::keeps_tokens);
        let grant = OauthGrant {
            tokens,
            state_created_at,
            store_tokens,
        };
        Ok(self
            .persist_connection(
                cx,
                provider,
                scope,
                owner,
                &Map::new(),
                &BTreeMap::new(),
                discovered,
                existing.as_ref(),
                Some(&grant),
            )
            .await?)
    }

    #[allow(clippy::too_many_arguments)]
    async fn persist_connection(
        &self,
        cx: &Ctx,
        provider: &str,
        scope: ScopeKind,
        owner: Option<Uuid>,
        config: &Map<String, Value>,
        provided: &BTreeMap<String, SecretString>,
        discovered: wrapt_integrations_api::sdk::Discovered,
        existing: Option<&ConnRow>,
        oauth: Option<&OauthGrant<'_>>,
    ) -> Result<Uuid, PersistError> {
        let connector = self
            .connector(provider)
            .cloned()
            .ok_or(IntegrationsError::UnknownProvider)?;
        let descriptor = self
            .descriptor(provider)
            .cloned()
            .ok_or(IntegrationsError::UnknownProvider)?;
        let now = self.0.clock.now();
        let created_by = cx.actor().user_id().as_uuid();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx)
            .await
            .map_err(CoreError::from)?;

        // Find or create the row under its lock; losing an insert race means someone else made
        // it, which is then the row to update.
        let mut row: Option<ConnRow> = match existing {
            Some(e) => rows::load(&mut tx, e.id, true).await?,
            None => None,
        };
        let mut is_new = false;
        for _ in 0..3 {
            if row.is_some() {
                break;
            }
            row = sqlx::query_as::<_, ConnRow>(IDENTITY_LOOKUP)
                .bind(provider)
                .bind(scope.as_str())
                .bind(owner)
                .bind(&discovered.external_account_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(CoreError::from)?;
            if row.is_some() {
                break;
            }
            let token = if connector.webhooks().is_some() {
                Some(webhook_token()?)
            } else {
                None
            };
            let inserted = sqlx::query(
                "INSERT INTO integrations.connection (id, provider, scope_kind, owner_user_id, \
                 external_account_id, display_name, granted_scopes, status, config, metadata, \
                 webhook_token, created_by, created_at, updated_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, 'active', $8, $9, $10, $11, $12, $12) \
                 ON CONFLICT DO NOTHING",
            )
            .bind(Uuid::now_v7())
            .bind(provider)
            .bind(scope.as_str())
            .bind(owner)
            .bind(&discovered.external_account_id)
            .bind(&discovered.display_name)
            .bind(&discovered.granted_scopes)
            .bind(Value::Object(config.clone()))
            .bind(&discovered.metadata)
            .bind(token)
            .bind(created_by)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(CoreError::from)?;
            if inserted.rows_affected() == 1 {
                is_new = true;
                row = sqlx::query_as::<_, ConnRow>(IDENTITY_LOOKUP)
                    .bind(provider)
                    .bind(scope.as_str())
                    .bind(owner)
                    .bind(&discovered.external_account_id)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(CoreError::from)?;
            }
        }
        let mut row = row.ok_or(IntegrationsError::Unavailable)?;
        let id = row.id;
        let connection_id = ConnectionId::from_uuid(id);
        let previous = row.status()?;

        if let Some(grant) = oauth {
            // A disconnect that committed after this flow started wins over it, whatever the
            // status is now: a newer flow may have reconnected the row (reviews M4, PR M2).
            if !is_new
                && (row
                    .disconnected_at
                    .is_some_and(|at| at > grant.state_created_at)
                    || (previous == Status::Revoked && row.updated_at > grant.state_created_at))
            {
                return Err(PersistError::Revoked);
            }
            if grant.store_tokens
                && grant.tokens.refresh_token.is_none()
                && self
                    .0
                    .credentials
                    .newest_active(
                        &mut tx,
                        connection_id,
                        CredentialKind::OauthRefresh,
                        "reconnect",
                    )
                    .await?
                    .is_none()
            {
                return Err(PersistError::NoRefreshToken);
            }
        }

        if !is_new {
            let token = match (&row.webhook_token, connector.webhooks().is_some()) {
                (None, true) => Some(webhook_token()?),
                (other, _) => other.clone(),
            };
            sqlx::query(
                "UPDATE integrations.connection SET display_name = $2, granted_scopes = $3, \
                 config = $4, metadata = $5, webhook_token = $6, expires_at = NULL, \
                 updated_at = $7 WHERE id = $1",
            )
            .bind(id)
            .bind(&discovered.display_name)
            .bind(&discovered.granted_scopes)
            .bind(Value::Object(config.clone()))
            .bind(&discovered.metadata)
            .bind(token)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(CoreError::from)?;
            row = rows::load(&mut tx, id, true)
                .await?
                .ok_or(IntegrationsError::NotFound)?;
        }

        if let Some(grant) = oauth.filter(|g| g.store_tokens) {
            self.0
                .credentials
                .put_secret(
                    &mut tx,
                    connection_id,
                    CredentialKind::Oauth,
                    &grant.tokens.access_token,
                    PutOptions {
                        access_expires_at: grant.tokens.expires_at,
                        ..PutOptions::default()
                    },
                )
                .await?;
            if let Some(refresh) = &grant.tokens.refresh_token {
                self.0
                    .credentials
                    .put_secret(
                        &mut tx,
                        connection_id,
                        CredentialKind::OauthRefresh,
                        refresh,
                        PutOptions {
                            refresh_expires_at: grant.tokens.refresh_expires_at,
                            ..PutOptions::default()
                        },
                    )
                    .await?;
            }
        }

        // Secrets: each provided one is a new version; the connector may add its own.
        for (name, secret) in provided {
            let kind = credential_kind_for(descriptor.auth_mode, name);
            self.0
                .credentials
                .put_secret(&mut tx, connection_id, kind, secret, PutOptions::default())
                .await?;
        }
        for credential in &discovered.credentials {
            self.0
                .credentials
                .put_secret(
                    &mut tx,
                    connection_id,
                    credential.kind,
                    &credential.secret,
                    PutOptions {
                        keep_previous_active: false,
                        access_expires_at: credential.access_expires_at,
                        refresh_expires_at: credential.refresh_expires_at,
                    },
                )
                .await?;
        }

        // Cursors, one per stream.
        let mut new_cursors = false;
        for stream in &descriptor.streams {
            let inserted = sqlx::query(
                "INSERT INTO integrations.sync_cursor (connection_id, stream, status) \
                 VALUES ($1, $2, 'idle') ON CONFLICT DO NOTHING",
            )
            .bind(id)
            .bind(stream)
            .execute(&mut *tx)
            .await
            .map_err(CoreError::from)?;
            new_cursors |= inserted.rows_affected() > 0;
        }

        // Events: `connected` always; the status transition (none for a created connection).
        let acl = row.acl();
        if is_new {
            emit(
                &self.0.events,
                &mut tx,
                CONNECTION_STATUS_CHANGED,
                connection_subject(id)?,
                &ConnectionStatusChangedV1 {
                    connection: row.facts()?,
                    from: None,
                    to: Status::Active,
                    detail: None,
                },
                acl.clone(),
            )
            .await?;
        } else {
            self.set_status_row(&mut tx, &row, Status::Active, None, &[])
                .await?;
        }
        emit(
            &self.0.events,
            &mut tx,
            CONNECTION_CONNECTED,
            connection_subject(id)?,
            &ConnectionConnectedV1 {
                connection: row.facts()?,
            },
            acl,
        )
        .await?;

        // A backfill per stream for a new connection, new streams, or one that was not active.
        if (is_new || new_cursors || previous != Status::Active) && !descriptor.streams.is_empty() {
            let jobs = self.jobs().map_err(IntegrationsError::from)?;
            for stream in &descriptor.streams {
                jobs.enqueue(
                    &mut tx,
                    JobDraft::new(
                        SYNC_KIND,
                        &json!({"connection_id": id, "stream": stream, "mode": "backfill"}),
                    )
                    .unique_key(&format!("sync:{id}:{stream}")),
                )
                .await
                .map_err(CoreError::from)?;
            }
        }
        tx.commit().await.map_err(CoreError::from)?;
        Ok(id)
    }

    pub(crate) async fn disconnect_inner(&self, cx: &Ctx, id: ConnectionId) -> CoreResult<()> {
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx).await?;
        let row = rows::load(&mut tx, id.as_uuid(), true)
            .await?
            .ok_or(CoreError::NotFound)?;
        // The token to revoke at the provider afterwards: read before the credentials go
        // inactive. Reading it never fails the disconnect.
        let token = if self.key_configured()
            && self
                .connector(&row.provider)
                .is_some_and(|c| c.oauth().is_some())
        {
            match self.revocable_token(&mut tx, id).await {
                Ok(token) => token,
                Err(e @ (CoreError::Sqlx(_) | CoreError::Db(_))) => return Err(e),
                Err(error) => {
                    tracing::warn!(%error, "integrations: reading a token to revoke failed");
                    None
                }
            }
        } else {
            None
        };
        if row.status()? != Status::Revoked {
            self.set_status_row(&mut tx, &row, Status::Revoked, Some("disconnected"), &[])
                .await?;
        }
        self.0.credentials.deactivate_all(&mut tx, id).await?;
        sqlx::query("UPDATE integrations.connection SET disconnected_at = $2 WHERE id = $1")
            .bind(row.id)
            .bind(self.0.clock.now())
            .execute(&mut *tx)
            .await?;
        // A pending consent for this connection, or by its owner for this provider, must not
        // bring it back.
        sqlx::query(
            "DELETE FROM integrations.oauth_state WHERE connection_id = $1 \
             OR (user_id = $2 AND provider = $3)",
        )
        .bind(row.id)
        .bind(row.owner_user_id)
        .bind(&row.provider)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        if let Some(token) = token {
            self.revoke_at_provider(&row.provider, &token).await;
        }
        Ok(())
    }

    /// The newest active refresh token of the connection, else its newest access token.
    async fn revocable_token(
        &self,
        tx: &mut Tx,
        id: ConnectionId,
    ) -> CoreResult<Option<SecretString>> {
        for kind in [CredentialKind::OauthRefresh, CredentialKind::Oauth] {
            if let Some(found) = self
                .0
                .credentials
                .newest_active(tx, id, kind, "revoke")
                .await?
            {
                return Ok(Some(found.secret));
            }
        }
        Ok(None)
    }

    // -----------------------------------------------------------------------------------------
    // Configured connections (D7, ADR-0092)

    /// The `(provider, external account id)` of each declared connection, without secrets;
    /// the conditions are those of [`Self::declared`].
    fn declared_keys(&self) -> Vec<(String, String)> {
        let config = &self.0.config;
        let mut out = Vec::new();
        if let Some(github) = &config.github
            && let Some(installation) = &github.installation_id
        {
            out.push(("github".to_owned(), installation.clone()));
        }
        for (provider, section) in config.provider_configs() {
            if section.token.is_some() {
                out.push((provider.to_owned(), section.product_id.clone()));
            }
        }
        if let Some(granola) = &config.granola
            && granola.api_key.is_some()
            && granola.folder_id.is_some()
        {
            out.push(("granola".to_owned(), "workspace".to_owned()));
        }
        if let Some(zoom) = &config.zoom
            && zoom.is_complete()
            && let Some(account) = &zoom.account_id
        {
            out.push(("zoom".to_owned(), account.clone()));
        }
        out
    }

    fn declared(&self) -> Vec<Declared> {
        let mut out = Vec::new();
        let config = &self.0.config;
        if let Some(github) = &config.github
            && let Some(installation) = &github.installation_id
        {
            let mut secrets = BTreeMap::new();
            if let Some(secret) = &github.webhook_secret {
                secrets.insert(
                    "webhook_secret".to_owned(),
                    SecretString::from(secret.expose().to_owned()),
                );
            }
            let mut cfg = Map::new();
            cfg.insert("installation_id".to_owned(), json!(installation));
            out.push(Declared {
                provider: "github".to_owned(),
                external_account_id: installation.clone(),
                config: cfg,
                secrets,
            });
        }
        // Every `[integrations.<provider>]`: one declaration each.
        for (provider, section) in config.provider_configs() {
            let Some(token) = &section.token else {
                continue;
            };
            let mut cfg = Map::new();
            cfg.insert("base_url".to_owned(), json!(section.base_url));
            cfg.insert("product_id".to_owned(), json!(section.product_id));
            if let Some(environment) = &section.environment_id {
                cfg.insert("environment_id".to_owned(), json!(environment));
            }
            let mut secrets = BTreeMap::new();
            secrets.insert(
                "token".to_owned(),
                SecretString::from(token.expose().to_owned()),
            );
            out.push(Declared {
                provider: provider.to_owned(),
                external_account_id: section.product_id.clone(),
                config: cfg,
                secrets,
            });
        }
        if let Some(granola) = &config.granola
            && let Some(key) = &granola.api_key
            && let Some(folder) = &granola.folder_id
        {
            let mut cfg = Map::new();
            cfg.insert("folder_id".to_owned(), json!(folder));
            let mut secrets = BTreeMap::new();
            secrets.insert(
                "api_key".to_owned(),
                SecretString::from(key.expose().to_owned()),
            );
            out.push(Declared {
                provider: "granola".to_owned(),
                external_account_id: "workspace".to_owned(),
                config: cfg,
                secrets,
            });
        }
        // Zoom: the app's credentials stay in server configuration (the connector holds them);
        // the connection has no secret of its own and its access token is minted on demand.
        if let Some(zoom) = &config.zoom
            && zoom.is_complete()
            && let Some(account) = &zoom.account_id
        {
            let mut cfg = Map::new();
            cfg.insert("account_id".to_owned(), json!(account));
            out.push(Declared {
                provider: "zoom".to_owned(),
                external_account_id: account.clone(),
                config: cfg,
                secrets: BTreeMap::new(),
            });
        }
        out
    }

    /// Connects the connections the configuration declares (`[integrations.github]` with an
    /// `installation_id`, `[integrations.<provider>]` with a `token`, `[integrations.granola]` with an
    /// `api_key` and `folder_id`, `[integrations.zoom]` with all three app credentials): connects a missing one,
    /// reconnects one that is not active, and gives a configured secret a new version only when
    /// it differs from the active one (compared in constant time after decrypting). Idempotent
    /// and safe in two servers at once. Without an encryption key it warns and does nothing.
    ///
    /// # Errors
    /// The first failure of any declared connection (the others are still tried).
    pub async fn ensure_configured(&self, cx: &Ctx) -> Result<EnsureReport, IntegrationsError> {
        let mut report = EnsureReport::default();
        let declared = self.declared();
        if declared.is_empty() {
            return Ok(report);
        }
        if !self.key_configured() {
            tracing::warn!(
                "integrations: connections are declared in the configuration but no \
                 local_master_key is set; they are not ensured"
            );
            report.skipped.extend(
                declared
                    .iter()
                    .map(|d| format!("{}: no encryption key", d.provider)),
            );
            return Ok(report);
        }
        let mut first_error = None;
        for d in declared {
            if self.connector(&d.provider).is_none() {
                report.skipped.push(format!("{}: no connector", d.provider));
                continue;
            }
            if !self.provider_available(&d.provider) {
                tracing::info!(
                    provider = d.provider,
                    "integrations: the plugin of a configured connection is not enabled; skipped"
                );
                report
                    .skipped
                    .push(format!("{}: plugin not enabled", d.provider));
                report.deferred.push(d.provider.clone());
                continue;
            }
            if let Err(error) = self.ensure_one(cx, &d, &mut report).await {
                tracing::warn!(provider = d.provider, %error, "integrations: ensuring a configured connection failed");
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(report), Err)
    }

    /// Runs [`ensure_configured`](Self::ensure_configured) until it settles: it succeeds and no
    /// provider is deferred for its plugin being off. A failure or a deferral waits `retry` and
    /// tries again; `cancelled` ends the wait (and the loop) at once.
    pub async fn ensure_until_settled(
        &self,
        cancelled: impl std::future::Future<Output = ()>,
        retry: std::time::Duration,
    ) {
        tokio::pin!(cancelled);
        let cx = self.system_cx();
        loop {
            match self.ensure_configured(&cx).await {
                Ok(report) if report.deferred.is_empty() => {
                    tracing::info!(?report, "integrations: configured connections ensured");
                    break;
                }
                Ok(report) => {
                    tracing::info!(
                        ?report,
                        "integrations: configured connections deferred until their plugins are enabled"
                    );
                    tokio::select! {
                        () = &mut cancelled => return,
                        () = tokio::time::sleep(retry) => {}
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, "integrations: ensuring the configured connections failed; retrying");
                    tokio::select! {
                        () = &mut cancelled => return,
                        () = tokio::time::sleep(retry) => {}
                    }
                }
            }
        }
    }

    async fn ensure_one(
        &self,
        cx: &Ctx,
        d: &Declared,
        report: &mut EnsureReport,
    ) -> Result<(), IntegrationsError> {
        let descriptor = self
            .descriptor(&d.provider)
            .cloned()
            .ok_or(IntegrationsError::UnknownProvider)?;
        let sys = self.system_cx();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &sys)
            .await
            .map_err(CoreError::from)?;
        let row: Option<ConnRow> = sqlx::query_as(select_conn!(
            "WHERE provider = $1 AND scope_kind = 'org' AND external_account_id = $2"
        ))
        .bind(&d.provider)
        .bind(&d.external_account_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(CoreError::from)?;
        let Some(row) = row else {
            tx.rollback().await.map_err(CoreError::from)?;
            self.connect_flow(
                cx,
                ConnectArgs {
                    provider: &d.provider,
                    scope: ScopeKind::Org,
                    owner: None,
                    config: d.config.clone(),
                    provided: d.secrets.clone(),
                    target: None,
                },
            )
            .await?;
            report.connected.push(d.provider.clone());
            return Ok(());
        };
        // Which configured secrets differ from the active ones.
        let id = ConnectionId::from_uuid(row.id);
        let mut differing = BTreeMap::new();
        for (name, wanted) in &d.secrets {
            let kind = credential_kind_for(descriptor.auth_mode, name);
            let active = self
                .0
                .credentials
                .newest_active(&mut tx, id, kind, "ensure_configured")
                .await?;
            let same = active.is_some_and(|a| {
                bool::from(
                    a.secret
                        .expose_secret()
                        .as_bytes()
                        .ct_eq(wanted.expose_secret().as_bytes()),
                )
            });
            if !same {
                differing.insert(name.clone(), wanted.clone());
            }
        }
        tx.rollback().await.map_err(CoreError::from)?;
        let config_changed = Value::Object(d.config.clone()) != row.config;
        if row.status()? != Status::Active {
            self.connect_flow(
                cx,
                ConnectArgs {
                    provider: &d.provider,
                    scope: ScopeKind::Org,
                    owner: None,
                    config: d.config.clone(),
                    provided: differing.clone(),
                    target: Some(row.id),
                },
            )
            .await?;
            report.reconnected.push(d.provider.clone());
            report
                .rotated
                .extend(differing.keys().map(|n| format!("{}/{n}", d.provider)));
            return Ok(());
        }
        if differing.is_empty() && !config_changed {
            return Ok(());
        }
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &sys)
            .await
            .map_err(CoreError::from)?;
        rows::load(&mut tx, row.id, true)
            .await?
            .ok_or(IntegrationsError::NotFound)?;
        for (name, secret) in &differing {
            let kind = credential_kind_for(descriptor.auth_mode, name);
            self.0
                .credentials
                .put_secret(&mut tx, id, kind, secret, PutOptions::default())
                .await?;
            report.rotated.push(format!("{}/{name}", d.provider));
        }
        if config_changed {
            sqlx::query(
                "UPDATE integrations.connection SET config = $2, updated_at = $3 WHERE id = $1",
            )
            .bind(row.id)
            .bind(Value::Object(d.config.clone()))
            .bind(self.0.clock.now())
            .execute(&mut *tx)
            .await
            .map_err(CoreError::from)?;
        }
        tx.commit().await.map_err(CoreError::from)?;
        Ok(())
    }
}

pub(crate) fn visible(viewer: &Viewer, row: &ConnRow) -> bool {
    // Runner secrets are not integrations a person connects: nobody sees them here.
    row.provider != crate::runner_secrets::PROVIDER
        && row.provider != crate::mail_secrets::PROVIDER
        && (viewer.admin || row.owner_user_id == Some(viewer.user))
}

/// Whether the viewer may change the connection: admins change org connections, owners their
/// own user connections.
pub(crate) fn mutable(viewer: &Viewer, row: &ConnRow) -> bool {
    if row.provider == crate::runner_secrets::PROVIDER
        || row.provider == crate::mail_secrets::PROVIDER
    {
        return false;
    }
    match row.scope_kind.as_str() {
        "org" => viewer.admin,
        _ => row.owner_user_id == Some(viewer.user),
    }
}

#[async_trait::async_trait]
impl IntegrationsService for Integrations {
    async fn catalog(&self, cx: &Ctx) -> Result<Vec<CatalogEntry>, IntegrationsError> {
        human(cx)?;
        Ok(self.catalog_entries())
    }

    async fn origin_bindings(
        &self,
        cx: &Ctx,
    ) -> Result<Vec<wrapt_integrations_api::dto::OriginBinding>, IntegrationsError> {
        self.list_origin_bindings(cx).await
    }

    async fn list_connections(&self, cx: &Ctx) -> Result<Vec<Connection>, IntegrationsError> {
        self.list_for(cx).await
    }

    async fn connect(
        &self,
        cx: &Ctx,
        req: ConnectRequest,
    ) -> Result<Connection, IntegrationsError> {
        let viewer = human(cx)?;
        let owner = match req.scope_kind {
            ScopeKind::Org => {
                if !viewer.admin {
                    return Err(IntegrationsError::Forbidden);
                }
                None
            }
            ScopeKind::User => Some(viewer.user),
        };
        let secrets = req
            .secrets
            .into_iter()
            .map(|(k, v)| (k, v.into_secret()))
            .collect();
        let id = self
            .connect_flow(
                cx,
                ConnectArgs {
                    provider: &req.provider,
                    scope: req.scope_kind,
                    owner,
                    config: req.config,
                    provided: secrets,
                    target: None,
                },
            )
            .await?;
        self.get(cx, ConnectionId::from_uuid(id)).await
    }

    async fn reconnect(
        &self,
        cx: &Ctx,
        id: ConnectionId,
        req: ReconnectRequest,
    ) -> Result<Connection, IntegrationsError> {
        let viewer = human(cx)?;
        let row = self.row(cx, id).await?;
        if viewer.pending && !mutable(&viewer, &row) {
            return Err(IntegrationsError::Forbidden);
        }
        let current = self.get(cx, id).await?;
        if !mutable(&viewer, &row) {
            return Err(IntegrationsError::Forbidden);
        }
        let config = match req.config {
            Some(config) => config,
            None => row.config.as_object().cloned().unwrap_or_default(),
        };
        let secrets = req
            .secrets
            .into_iter()
            .map(|(k, v)| (k, v.into_secret()))
            .collect();
        self.connect_flow(
            cx,
            ConnectArgs {
                provider: &current.provider,
                scope: current.scope_kind,
                owner: row.owner_user_id,
                config,
                provided: secrets,
                target: Some(row.id),
            },
        )
        .await?;
        self.get(cx, id).await
    }

    async fn disconnect(
        &self,
        cx: &Ctx,
        id: ConnectionId,
    ) -> Result<Connection, IntegrationsError> {
        let viewer = human(cx)?;
        let row = self.row(cx, id).await?;
        if !visible(&viewer, &row) && !viewer.pending {
            return Err(IntegrationsError::NotFound);
        }
        if !mutable(&viewer, &row) {
            return Err(IntegrationsError::Forbidden);
        }
        self.disconnect_inner(cx, id).await?;
        self.get(cx, id).await
    }
}

impl Integrations {
    pub(crate) async fn row(
        &self,
        cx: &Ctx,
        id: ConnectionId,
    ) -> Result<ConnRow, IntegrationsError> {
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx)
            .await
            .map_err(CoreError::from)?;
        let row = rows::load(&mut tx, id.as_uuid(), false).await?;
        tx.rollback().await.map_err(CoreError::from)?;
        row.ok_or(IntegrationsError::NotFound)
    }
}

#[async_trait::async_trait]
impl wrapt_integrations_api::ads::AdConnectorCatalog for Integrations {
    async fn ad_connectors(
        &self,
        _cx: &Ctx,
    ) -> Result<Vec<wrapt_integrations_api::ads::AdConnector>, IntegrationsError> {
        use wrapt_integrations_api::ads::{AdConnector, ad_stream_platform};
        let mut out = Vec::new();
        for entry in self.catalog_entries() {
            let Some(platform) = entry
                .descriptor
                .streams
                .iter()
                .find_map(|s| ad_stream_platform(s))
            else {
                continue;
            };
            let connected = self.org_connection_exists(&entry.descriptor.id).await?;
            out.push(AdConnector {
                provider: entry.descriptor.id.clone(),
                name: entry.descriptor.name.clone(),
                platform: platform.to_owned(),
                installed: entry.configured,
                connected,
            });
        }
        Ok(out)
    }
}

impl Integrations {
    /// Whether an organization connection exists for `provider` (any state but revoked).
    async fn org_connection_exists(&self, provider: &str) -> Result<bool, IntegrationsError> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx)
            .await
            .map_err(|_| IntegrationsError::Internal)?;
        let found: Result<bool, _> = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM integrations.connection WHERE provider = $1 \
             AND scope_kind = 'org' AND status <> 'revoked')",
        )
        .bind(provider)
        .fetch_one(&mut *tx)
        .await;
        let _ = tx.rollback().await;
        found.map_err(|_| IntegrationsError::Internal)
    }
}
