//! Token refresh (D12): the on-demand path, the `TokenSource` connectors get, and the proactive
//! sweep.
//!
//! `refresh_locked` is the one place a token is renewed. It runs in one transaction that holds
//! the connection's row lock and the credential series' advisory lock, so concurrent workers
//! refresh once and see the same new token. A rejected token (the provider said 401) is refreshed
//! even when it still looks fresh, unless another worker already replaced it.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_integrations_api::dto::{AuthMode, ConnectionId, Status};
use wrapt_integrations_api::sdk::{
    ConnectionInfo, ConnectorError, CredentialKind, IssuedToken, RefreshCtx, TokenSource,
    WebhookEndpoint,
};
use wrapt_jobs::JobDraft;

use crate::SCHEMA;
use crate::credentials::{PutOptions, lock_series};
use crate::error::{CoreError, CoreResult};
use crate::rows;
use crate::service::{Integrations, WeakIntegrations};
use crate::util::plus_secs;

/// A token is renewed on use when it expires within this long.
pub const REFRESH_ON_USE_SECS: i64 = 60;
/// The sweep and the refresh job renew tokens that expire within this long.
pub const REFRESH_AHEAD_SECS: i64 = 15 * 60;
/// The `Permanent` code connectors answer when the provider refuses the app's own key.
pub(crate) const APP_KEY_REJECTED: &str = "app_key_rejected";
/// The kind of the job `integrations.refresh_sweep` enqueues per credential.
pub const REFRESH_KIND: &str = "integrations.refresh";

/// A token and the credential version it came from.
#[derive(Clone)]
pub struct RefreshedToken {
    /// The access token.
    pub token: SecretString,
    /// Its credential version.
    pub version: i32,
}

impl std::fmt::Debug for RefreshedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefreshedToken")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

/// The credential kind a provider's access tokens are stored as.
#[must_use]
pub const fn access_kind(auth_mode: AuthMode) -> CredentialKind {
    match auth_mode {
        AuthMode::Oauth2 => CredentialKind::Oauth,
        AuthMode::ApiKey | AuthMode::ServiceToken => CredentialKind::ApiKey,
        AuthMode::AppInstallation => CredentialKind::AppInstallation,
    }
}

fn internal(error: &CoreError) -> ConnectorError {
    match error {
        CoreError::NotFound => ConnectorError::NotFound,
        CoreError::Sqlx(_) | CoreError::Db(_) | CoreError::JobsUnavailable => {
            tracing::warn!(%error, "integrations: refresh could not reach a dependency");
            ConnectorError::Transient("dependency unavailable".to_owned())
        }
        other => {
            tracing::error!(error = %other, "integrations: refresh failed");
            ConnectorError::Permanent {
                code: "internal".to_owned(),
                message: "internal error".to_owned(),
            }
        }
    }
}

/// The error a refresh answers for a connection that is not `active`, or `None` when it is.
///
/// `recovering` is set by rediscovery, which has just asked the provider about the account: a
/// `paused` connection may then renew its credential, so a missed `unsuspend` webhook does not
/// strand it. A `revoked` connection never does.
fn inactive(row: &rows::ConnRow, recovering: bool) -> CoreResult<Option<ConnectorError>> {
    Ok(match row.status()? {
        Status::Active => None,
        Status::Paused if recovering => None,
        Status::Revoked => Some(ConnectorError::Revoked("connection revoked".to_owned())),
        Status::NeedsReauth | Status::Expired => Some(ConnectorError::InvalidGrant(
            "connection needs re-authentication".to_owned(),
        )),
        Status::Paused | Status::Error => Some(ConnectorError::Permanent {
            code: "connection_inactive".to_owned(),
            message: "the connection is not active".to_owned(),
        }),
    })
}

impl Integrations {
    /// Renews the access token of `(connection, kind)` under the series lock.
    ///
    /// * `rejected = Some(v)`: the provider refused version `v`. When `v` is still the newest
    ///   version it is refreshed whatever its expiry; when another worker already replaced it,
    ///   the newer version is returned and nothing is refreshed.
    /// * `rejected = None`: nothing happens when the newest version no longer expires within 15
    ///   minutes.
    ///
    /// `InvalidGrant` and `Revoked` from the refresher move the connection to `needs_reauth` or
    /// `revoked` in the same transaction (events included).
    ///
    /// # Errors
    /// The refresher's error, or `Transient` when a dependency is down.
    pub async fn refresh_locked(
        &self,
        connection_id: ConnectionId,
        kind: CredentialKind,
        rejected: Option<i32>,
    ) -> Result<RefreshedToken, ConnectorError> {
        self.refresh_with(connection_id, kind, rejected, false)
            .await
    }

    /// As [`refresh_locked`](Self::refresh_locked); `recovering` lets a `paused` connection renew
    /// its credential (rediscovery has verified the account with the provider).
    pub(crate) async fn refresh_with(
        &self,
        connection_id: ConnectionId,
        kind: CredentialKind,
        rejected: Option<i32>,
        recovering: bool,
    ) -> Result<RefreshedToken, ConnectorError> {
        self.refresh_inner(connection_id, kind, rejected, recovering)
            .await
            .unwrap_or_else(|e| Err(internal(&e)))
    }

    async fn refresh_inner(
        &self,
        connection_id: ConnectionId,
        kind: CredentialKind,
        rejected: Option<i32>,
        recovering: bool,
    ) -> CoreResult<Result<RefreshedToken, ConnectorError>> {
        let cx = self.system_cx();
        // Read the connection and, for the failure path, who to tell, before the transaction
        // starts: the directory lookup uses a connection of its own.
        let mut peek = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
        let row = rows::load(&mut peek, connection_id.as_uuid(), false).await?;
        peek.rollback().await?;
        let Some(row) = row else {
            return Ok(Err(ConnectorError::NotFound));
        };
        if let Some(refused) = inactive(&row, recovering)? {
            return Ok(Err(refused));
        }
        let Some(connector) = self.connector(&row.provider).cloned() else {
            return Ok(Err(ConnectorError::Permanent {
                code: "unknown_provider".to_owned(),
                message: "no connector for the provider".to_owned(),
            }));
        };
        let refresher = connector.refresher();
        let recipients = self
            .reauth_recipients(row.scope()?, row.owner_user_id)
            .await?;
        let info = row.info()?;

        let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
        // Lock order: the connection row, then the series (as `connect` does).
        let locked = rows::load(&mut tx, connection_id.as_uuid(), true)
            .await?
            .ok_or(CoreError::NotFound)?;
        // The first read was unlocked: a disconnect (or any status change) may have committed
        // since, and nothing may be reused, minted or stored for such a connection.
        if let Some(refused) = inactive(&locked, recovering)? {
            tx.rollback().await?;
            return Ok(Err(refused));
        }
        lock_series(&mut tx, connection_id.as_uuid(), kind).await?;
        let now = self.0.clock.now();
        let newest = self
            .0
            .credentials
            .newest_active(&mut tx, connection_id, kind, "refresh")
            .await?;
        if let Some(current) = &newest {
            let reuse = match rejected {
                Some(version) => current.version != version,
                None => current
                    .access_expires_at
                    .is_none_or(|e| e >= plus_secs(now, REFRESH_AHEAD_SECS)),
            };
            if reuse {
                tx.rollback().await?;
                return Ok(Ok(RefreshedToken {
                    token: current.secret.clone(),
                    version: current.version,
                }));
            }
        }
        let Some(refresher) = refresher else {
            // No refresher (an API key or service token): a credential the provider refused
            // cannot be renewed, so a person must replace it.
            if let (Some(version), Some(current)) = (rejected, &newest)
                && current.version == version
            {
                let detail = "the provider rejected the credentials";
                self.set_status_row(
                    &mut tx,
                    &locked,
                    Status::NeedsReauth,
                    Some(detail),
                    &recipients,
                )
                .await?;
                tx.commit().await?;
                return Ok(Err(ConnectorError::InvalidGrant(detail.to_owned())));
            }
            tx.rollback().await?;
            return Ok(Err(ConnectorError::Permanent {
                code: "no_refresher".to_owned(),
                message: "the provider has no token refresher".to_owned(),
            }));
        };
        let current_secret = match kind {
            CredentialKind::AppInstallation => None,
            // An access token that has a refresh token (a pasted pair of tokens on an `api_key`
            // connection, CM6c) is renewed with it; without one the access token itself is passed.
            CredentialKind::Oauth | CredentialKind::ApiKey => {
                let refresh = self
                    .0
                    .credentials
                    .newest_active(
                        &mut tx,
                        connection_id,
                        CredentialKind::OauthRefresh,
                        "refresh",
                    )
                    .await?;
                refresh
                    .map(|r| r.secret)
                    .or_else(|| newest.map(|n| n.secret))
            }
            _ => newest.map(|n| n.secret),
        };
        let rcx = RefreshCtx {
            connection: &info,
            kind,
            gate: self.gate(&row.provider),
            now,
        };
        let outcome = refresher.refresh(&rcx, current_secret.as_ref()).await;
        match outcome {
            Ok(issued) => {
                let version = self
                    .store_issued(&mut tx, connection_id, kind, issued)
                    .await?;
                let token = self
                    .0
                    .credentials
                    .newest_active(&mut tx, connection_id, kind, "refresh")
                    .await?
                    .map(|a| a.secret)
                    .ok_or_else(|| CoreError::Invariant("refreshed token vanished".to_owned()))?;
                tx.commit().await?;
                Ok(Ok(RefreshedToken { token, version }))
            }
            Err(error @ (ConnectorError::InvalidGrant(_) | ConnectorError::Unauthorized)) => {
                let detail = match &error {
                    ConnectorError::InvalidGrant(m) => m.clone(),
                    _ => "the provider rejected the credentials".to_owned(),
                };
                self.set_status_row(
                    &mut tx,
                    &locked,
                    Status::NeedsReauth,
                    Some(&detail),
                    &recipients,
                )
                .await?;
                tx.commit().await?;
                Ok(Err(ConnectorError::InvalidGrant(detail)))
            }
            Err(ConnectorError::Revoked(detail)) => {
                self.set_status_row(
                    &mut tx,
                    &locked,
                    Status::Revoked,
                    Some(&detail),
                    &recipients,
                )
                .await?;
                tx.commit().await?;
                Ok(Err(ConnectorError::Revoked(detail)))
            }
            Err(ConnectorError::Permanent { code, message }) if code == APP_KEY_REJECTED => {
                // The App's own key is refused: no token can be minted until an operator
                // fixes it. The connection goes to `error` and its streams pause.
                self.set_status_row(&mut tx, &locked, Status::Error, Some(&code), &[])
                    .await?;
                tx.commit().await?;
                Ok(Err(ConnectorError::Permanent { code, message }))
            }
            Err(other) => {
                tx.rollback().await?;
                Ok(Err(other))
            }
        }
    }

    async fn store_issued(
        &self,
        tx: &mut Tx,
        connection_id: ConnectionId,
        kind: CredentialKind,
        issued: IssuedToken,
    ) -> CoreResult<i32> {
        if !issued.scopes.is_empty() {
            // The token answer lists what the grant holds now: a scope the person removed at
            // the provider leaves the stored set (ADR-0110 §3). An answer without scopes
            // keeps the stored ones.
            sqlx::query(
                "UPDATE integrations.connection SET granted_scopes = $2, updated_at = $3 \
                 WHERE id = $1 AND granted_scopes IS DISTINCT FROM $2",
            )
            .bind(connection_id.as_uuid())
            .bind(&issued.scopes)
            .bind(self.0.clock.now())
            .execute(&mut **tx)
            .await?;
        }
        let version = self
            .0
            .credentials
            .put_secret(
                tx,
                connection_id,
                kind,
                &issued.token,
                PutOptions {
                    keep_previous_active: false,
                    access_expires_at: issued.expires_at,
                    refresh_expires_at: issued.refresh_expires_at,
                },
            )
            .await?;
        if let Some(refresh) = &issued.refresh_token {
            self.0
                .credentials
                .put_secret(
                    tx,
                    connection_id,
                    CredentialKind::OauthRefresh,
                    refresh,
                    PutOptions {
                        keep_previous_active: false,
                        access_expires_at: None,
                        refresh_expires_at: issued.refresh_expires_at,
                    },
                )
                .await?;
        }
        Ok(version)
    }

    /// The [`TokenSource`] of one connection, for its [`ConnCtx`](wrapt_integrations_api::sdk::ConnCtx).
    #[must_use]
    pub fn token_source(&self, info: &ConnectionInfo) -> Arc<dyn TokenSource> {
        self.token_source_with(info, false)
    }

    /// As [`token_source`](Self::token_source); `recovering` is for rediscovery (see
    /// [`refresh_with`](Self::refresh_with)).
    pub(crate) fn token_source_with(
        &self,
        info: &ConnectionInfo,
        recovering: bool,
    ) -> Arc<dyn TokenSource> {
        let kind = self
            .descriptor(&info.provider)
            .map_or(CredentialKind::ApiKey, |d| access_kind(d.auth_mode));
        Arc::new(DbTokenSource {
            service: self.downgrade(),
            connection_id: info.id,
            kind,
            recovering,
            handed: Mutex::new(VecDeque::new()),
        })
    }

    /// Enqueues `integrations.refresh` for every active credential of an active connection whose
    /// access token expires within 15 minutes and whose connector has a refresher. Returns how
    /// many were enqueued (jobs already pending count too).
    ///
    /// # Errors
    /// Database and jobs failures.
    pub async fn refresh_sweep(&self) -> CoreResult<usize> {
        let cx = self.system_cx();
        let jobs = self.jobs()?;
        let horizon: Timestamp = plus_secs(self.0.clock.now(), REFRESH_AHEAD_SECS);
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
        let due: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT cr.id, c.provider FROM integrations.credential cr \
             JOIN integrations.connection c ON c.id = cr.connection_id \
             WHERE cr.active AND c.status = 'active' AND cr.access_expires_at < $1 \
             AND cr.kind NOT IN ('webhook_secret', 'oauth_refresh') \
             ORDER BY cr.access_expires_at, cr.id",
        )
        .bind(horizon)
        .fetch_all(&mut *tx)
        .await?;
        let mut enqueued = 0;
        for (credential_id, provider) in due {
            if !self.provider_available(&provider)
                || !self
                    .connector(&provider)
                    .is_some_and(|c| c.refresher().is_some())
            {
                continue;
            }
            jobs.enqueue(
                &mut tx,
                JobDraft::new(REFRESH_KIND, &json!({ "credential_id": credential_id }))
                    .unique_key(&format!("refresh:{credential_id}")),
            )
            .await?;
            enqueued += 1;
        }
        tx.commit().await?;
        Ok(enqueued)
    }

    /// Runs one `integrations.refresh` job: renews the credential's series when it is due.
    ///
    /// # Errors
    /// The refresher's error; `Ok` when the credential is gone or inactive.
    pub async fn refresh_credential(&self, credential_id: Uuid) -> Result<(), ConnectorError> {
        let cx = self.system_cx();
        let found: Result<Option<(Uuid, String, bool)>, CoreError> = async {
            let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
            let row = sqlx::query_as(
                "SELECT connection_id, kind, active FROM integrations.credential WHERE id = $1",
            )
            .bind(credential_id)
            .fetch_optional(&mut *tx)
            .await?;
            tx.rollback().await?;
            Ok(row)
        }
        .await;
        let found = found.map_err(|e| internal(&e))?;
        let Some((connection, kind, true)) = found else {
            return Ok(());
        };
        let provider: Result<Option<String>, CoreError> = async {
            let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
            let row = rows::load(&mut tx, connection, false).await?;
            tx.rollback().await?;
            Ok(row.map(|r| r.provider))
        }
        .await;
        if let Some(provider) = provider.map_err(|e| internal(&e))?
            && !self.provider_available(&provider)
        {
            return Ok(()); // the plugin is off: no request, the credential stays as it is
        }
        let kind = CredentialKind::parse(&kind).ok_or_else(|| ConnectorError::Permanent {
            code: "internal".to_owned(),
            message: "unknown credential kind".to_owned(),
        })?;
        match self
            .refresh_locked(ConnectionId::from_uuid(connection), kind, None)
            .await
        {
            Ok(_) => Ok(()),
            // The status already moved; nothing to retry.
            Err(ConnectorError::InvalidGrant(_) | ConnectorError::Revoked(_)) => Ok(()),
            Err(other) => Err(other),
        }
    }
}

struct DbTokenSource {
    service: WeakIntegrations,
    connection_id: ConnectionId,
    kind: CredentialKind,
    recovering: bool,
    // The last tokens handed out (digest, version), so `rejected` knows which version failed.
    handed: Mutex<VecDeque<([u8; 32], i32)>>,
}

const REMEMBERED: usize = 8;

fn digest(token: &SecretString) -> [u8; 32] {
    Sha256::digest(token.expose_secret().as_bytes()).into()
}

impl DbTokenSource {
    fn remember(&self, token: &SecretString, version: i32) {
        if let Ok(mut handed) = self.handed.lock() {
            handed.push_back((digest(token), version));
            while handed.len() > REMEMBERED {
                handed.pop_front();
            }
        }
    }

    fn version_of(&self, token: &SecretString) -> Option<i32> {
        let want = digest(token);
        self.handed
            .lock()
            .ok()?
            .iter()
            .rev()
            .find(|(d, _)| *d == want)
            .map(|(_, v)| *v)
    }
}

#[async_trait]
impl TokenSource for DbTokenSource {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        let service = self
            .service
            .upgrade()
            .ok_or_else(|| ConnectorError::Transient("integrations stopped".to_owned()))?;
        let cx = service.system_cx();
        let newest: CoreResult<_> = async {
            let mut tx = Tx::begin(&service.0.db, SCHEMA, &cx).await?;
            let newest = service
                .0
                .credentials
                .newest_active(&mut tx, self.connection_id, self.kind, "token_source")
                .await?;
            tx.rollback().await?;
            Ok(newest)
        }
        .await;
        let newest = newest.map_err(|e| internal(&e))?;
        let now = service.0.clock.now();
        if let Some(current) = newest
            && current
                .access_expires_at
                .is_none_or(|e| e > plus_secs(now, REFRESH_ON_USE_SECS))
        {
            self.remember(&current.secret, current.version);
            return Ok(current.secret);
        }
        let fresh = service
            .refresh_with(self.connection_id, self.kind, None, self.recovering)
            .await?;
        self.remember(&fresh.token, fresh.version);
        Ok(fresh.token)
    }

    async fn webhook(&self) -> Result<Option<WebhookEndpoint>, ConnectorError> {
        let service = self
            .service
            .upgrade()
            .ok_or_else(|| ConnectorError::Transient("integrations stopped".to_owned()))?;
        let cx = service.system_cx();
        let found: CoreResult<Option<WebhookEndpoint>> = async {
            let mut tx = Tx::begin(&service.0.db, SCHEMA, &cx).await?;
            let row = rows::load(&mut tx, self.connection_id.as_uuid(), false).await?;
            let Some((provider, token)) =
                row.and_then(|r| r.webhook_token.map(|t| (r.provider, t)))
            else {
                tx.rollback().await?;
                return Ok(None);
            };
            let secret = service
                .0
                .credentials
                .newest_active(
                    &mut tx,
                    self.connection_id,
                    CredentialKind::WebhookSecret,
                    "webhook_endpoint",
                )
                .await?
                .map(|s| s.secret);
            tx.rollback().await?;
            Ok(Some(WebhookEndpoint {
                path: format!("/v1/{provider}/{token}"),
                secret,
            }))
        }
        .await;
        found.map_err(|e| internal(&e))
    }

    async fn rejected(&self, used: &SecretString) {
        if let Err(error) = self.rejected_checked(used).await {
            tracing::warn!(%error, connection = %self.connection_id.as_uuid(),
                "integrations: refreshing a rejected token failed");
        }
    }

    async fn rejected_checked(&self, used: &SecretString) -> Result<(), ConnectorError> {
        let Some(service) = self.service.upgrade() else {
            return Ok(());
        };
        let version = match self.version_of(used) {
            Some(version) => version,
            None => {
                // Not handed out by this source: treat the newest version as the rejected one.
                let cx = service.system_cx();
                let newest: CoreResult<Option<i32>> = async {
                    let mut tx = Tx::begin(&service.0.db, SCHEMA, &cx).await?;
                    let newest = service
                        .0
                        .credentials
                        .newest_active(&mut tx, self.connection_id, self.kind, "token_source")
                        .await?;
                    tx.rollback().await?;
                    Ok(newest.map(|n| n.version))
                }
                .await;
                match newest {
                    Ok(Some(version)) => version,
                    _ => return Ok(()),
                }
            }
        };
        service
            .refresh_with(
                self.connection_id,
                self.kind,
                Some(version),
                self.recovering,
            )
            .await
            .map(|_| ())
    }
}
