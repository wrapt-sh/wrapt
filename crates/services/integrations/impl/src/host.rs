//! The `Host` the core offers connectors (D3), and `ConnCtx` construction.

use async_trait::async_trait;
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::domain::RevokeReason;
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::sdk::{
    ConnCtx, ConnSelector, ConnectionInfo, Host, NewTrackedToken, RevocationSummary, TrackedToken,
    TrackedTokenQuery,
};

use crate::SCHEMA;
use crate::error::{CoreError, CoreResult};
use crate::rows::{self, ConnRow, select_conn};
use crate::service::{Integrations, WeakIntegrations};

impl Integrations {
    /// The connection a selector names, when there is one.
    ///
    /// # Errors
    /// Database failures.
    pub async fn find_connection(
        &self,
        provider: &str,
        selector: &ConnSelector,
    ) -> CoreResult<Option<ConnRow>> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
        let row = match selector {
            ConnSelector::Id(id) => {
                sqlx::query_as::<_, ConnRow>(select_conn!(
                    "WHERE id = $1 AND provider = $2 AND status <> 'revoked'"
                ))
                .bind(id.as_uuid())
                .bind(provider)
                .fetch_optional(&mut *tx)
                .await?
            }
            ConnSelector::ExternalAccount(account) => {
                sqlx::query_as::<_, ConnRow>(select_conn!(
                    "WHERE provider = $1 AND external_account_id = $2 AND status <> 'revoked' \
                     ORDER BY created_at, id LIMIT 1"
                ))
                .bind(provider)
                .bind(account)
                .fetch_optional(&mut *tx)
                .await?
            }
            ConnSelector::UserProvider(user) => {
                sqlx::query_as::<_, ConnRow>(select_conn!(
                    "WHERE provider = $1 AND scope_kind = 'user' AND owner_user_id = $2 \
                     AND status <> 'revoked' \
                     ORDER BY (status = 'active') DESC, created_at, id LIMIT 1"
                ))
                .bind(provider)
                .bind(user)
                .fetch_optional(&mut *tx)
                .await?
            }
            ConnSelector::FirstActive => {
                sqlx::query_as::<_, ConnRow>(select_conn!(
                    "WHERE provider = $1 AND status = 'active' ORDER BY created_at, id LIMIT 1"
                ))
                .bind(provider)
                .fetch_optional(&mut *tx)
                .await?
            }
        };
        tx.rollback().await?;
        Ok(row)
    }

    /// Removes `scope` from a connection's `granted_scopes` (the provider said it was revoked).
    ///
    /// # Errors
    /// [`CoreError::NotFound`] and database failures.
    pub async fn remove_granted_scope(
        &self,
        cx: &Ctx,
        id: ConnectionId,
        scope: &str,
    ) -> CoreResult<()> {
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx).await?;
        let done = sqlx::query(
            "UPDATE integrations.connection SET granted_scopes = array_remove(granted_scopes, $2), \
             updated_at = $3 WHERE id = $1",
        )
        .bind(id.as_uuid())
        .bind(scope)
        .bind(self.0.clock.now())
        .execute(&mut *tx)
        .await?;
        if done.rows_affected() == 0 {
            tx.rollback().await?;
            return Err(CoreError::NotFound);
        }
        tx.commit().await?;
        Ok(())
    }

    /// The provider's active connections, oldest first.
    ///
    /// # Errors
    /// Database failures.
    pub async fn active_connection_rows(&self, provider: &str) -> CoreResult<Vec<ConnRow>> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
        let found = sqlx::query_as::<_, ConnRow>(select_conn!(
            "WHERE provider = $1 AND status = 'active' ORDER BY created_at, id"
        ))
        .bind(provider)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(found)
    }

    /// The [`ConnCtx`] for a stored connection: its token source, gate and the clock's time.
    ///
    /// # Errors
    /// [`CoreError::Invariant`] for a row with an unknown status or scope.
    pub fn conn_ctx_for_row(&self, row: &ConnRow) -> CoreResult<ConnCtx> {
        self.conn_ctx_for_row_with(row, false)
    }

    /// As [`conn_ctx_for_row`](Self::conn_ctx_for_row) for rediscovery: the token source may
    /// renew the credential of a `paused` connection.
    pub(crate) fn conn_ctx_for_recovery(&self, row: &ConnRow) -> CoreResult<ConnCtx> {
        self.conn_ctx_for_row_with(row, true)
    }

    fn conn_ctx_for_row_with(&self, row: &ConnRow, recovering: bool) -> CoreResult<ConnCtx> {
        let connection: ConnectionInfo = row.info()?;
        Ok(ConnCtx {
            tokens: self.token_source_with(&connection, recovering),
            gate: self.gate(&row.provider),
            now: self.0.clock.now(),
            connection,
        })
    }

    /// The [`ConnCtx`] of connection `id` whatever its status (a disconnected connection's
    /// token source fails, as its credentials are deactivated); `None` when the row is gone.
    ///
    /// # Errors
    /// Database failures.
    pub async fn conn_ctx_by_id(&self, id: ConnectionId) -> CoreResult<Option<ConnCtx>> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
        let row = rows::load(&mut tx, id.as_uuid(), false).await?;
        tx.rollback().await?;
        row.map(|r| self.conn_ctx_for_row(&r)).transpose()
    }

    /// Replaces a connection's metadata.
    ///
    /// # Errors
    /// [`CoreError::NotFound`] and database failures.
    pub async fn set_metadata(
        &self,
        cx: &Ctx,
        id: ConnectionId,
        metadata: &Value,
    ) -> CoreResult<()> {
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx).await?;
        let done = sqlx::query(
            "UPDATE integrations.connection SET metadata = $2, updated_at = $3 WHERE id = $1",
        )
        .bind(id.as_uuid())
        .bind(metadata)
        .bind(self.0.clock.now())
        .execute(&mut *tx)
        .await?;
        if done.rows_affected() == 0 {
            tx.rollback().await?;
            return Err(CoreError::NotFound);
        }
        tx.commit().await?;
        Ok(())
    }
}

#[async_trait]
impl Host for WeakIntegrations {
    async fn conn_ctx(
        &self,
        _cx: &Ctx,
        provider: &str,
        selector: ConnSelector,
    ) -> Result<Option<ConnCtx>, IntegrationsError> {
        let service = self.upgrade().ok_or(IntegrationsError::Unavailable)?;
        let row = service.find_connection(provider, &selector).await?;
        Ok(row.map(|r| service.conn_ctx_for_row(&r)).transpose()?)
    }

    async fn active_connections(
        &self,
        _cx: &Ctx,
        provider: &str,
    ) -> Result<Vec<ConnectionInfo>, IntegrationsError> {
        let service = self.upgrade().ok_or(IntegrationsError::Unavailable)?;
        let rows = service.active_connection_rows(provider).await?;
        Ok(rows
            .iter()
            .map(ConnRow::info)
            .collect::<CoreResult<Vec<_>>>()?)
    }

    async fn update_metadata(
        &self,
        cx: &Ctx,
        id: ConnectionId,
        metadata: Value,
    ) -> Result<(), IntegrationsError> {
        let service = self.upgrade().ok_or(IntegrationsError::Unavailable)?;
        Ok(service.set_metadata(cx, id, &metadata).await?)
    }

    async fn remove_granted_scope(
        &self,
        cx: &Ctx,
        id: ConnectionId,
        scope: &str,
    ) -> Result<(), IntegrationsError> {
        let service = self.upgrade().ok_or(IntegrationsError::Unavailable)?;
        Ok(service.remove_granted_scope(cx, id, scope).await?)
    }

    async fn record_tracked_token(
        &self,
        cx: &Ctx,
        provider: &str,
        token: NewTrackedToken,
    ) -> Result<Uuid, IntegrationsError> {
        let service = self.upgrade().ok_or(IntegrationsError::Unavailable)?;
        Ok(service.record_issued_token(cx, provider, token).await?)
    }

    async fn tracked_tokens(
        &self,
        _cx: &Ctx,
        query: &TrackedTokenQuery,
    ) -> Result<Vec<TrackedToken>, IntegrationsError> {
        let service = self.upgrade().ok_or(IntegrationsError::Unavailable)?;
        Ok(service.issued_tokens(query).await?)
    }

    async fn revoke_tracked_tokens(
        &self,
        _cx: &Ctx,
        ids: &[Uuid],
        reason: RevokeReason,
    ) -> Result<RevocationSummary, IntegrationsError> {
        let service = self.upgrade().ok_or(IntegrationsError::Unavailable)?;
        Ok(service.revoke_issued_tokens(ids, reason).await?)
    }
}
