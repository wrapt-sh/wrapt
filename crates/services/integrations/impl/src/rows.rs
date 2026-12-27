//! Rows of `integrations.connection` and `integrations.sync_cursor`, and their public shapes.

use serde_json::Value;
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_events::AclSnapshot;
use wrapt_integrations_api::dto::{
    Connection, ConnectionEmail, ConnectionId, EmailState, ScopeKind, Status, StreamStatus,
};
use wrapt_integrations_api::events::ConnectionFacts;
use wrapt_integrations_api::sdk::ConnectionInfo;

use crate::error::{CoreError, CoreResult};
use crate::events::connection_acl;

/// `SELECT <the columns of ConnRow> FROM integrations.connection <tail>` as a static string.
macro_rules! select_conn {
    ($tail:literal) => {
        concat!(
            "SELECT id, provider, scope_kind, owner_user_id, external_account_id, display_name, \
             granted_scopes, status, status_detail, last_error, expires_at, config, metadata, \
             webhook_token, created_by, created_at, updated_at, disconnected_at FROM integrations.connection ",
            $tail
        )
    };
}
pub(crate) use select_conn;

/// A row of `integrations.connection`.
#[derive(Debug, Clone, FromRow)]
pub struct ConnRow {
    /// The id.
    pub id: Uuid,
    /// The provider id.
    pub provider: String,
    /// `org` or `user`.
    pub scope_kind: String,
    /// The owner of a user connection.
    pub owner_user_id: Option<Uuid>,
    /// The account at the provider.
    pub external_account_id: String,
    /// The account's name.
    pub display_name: String,
    /// What the provider granted.
    pub granted_scopes: Vec<String>,
    /// The stored status.
    pub status: String,
    /// Why.
    pub status_detail: Option<String>,
    /// The code of the last error.
    pub last_error: Option<String>,
    /// When the connection's lifetime ends.
    pub expires_at: Option<Timestamp>,
    /// The non-secret connect input.
    pub config: Value,
    /// Provider facts.
    pub metadata: Value,
    /// The webhook endpoint token.
    pub webhook_token: Option<String>,
    /// Who made it.
    pub created_by: Uuid,
    /// When.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
    /// When the person last disconnected it; never cleared.
    pub disconnected_at: Option<Timestamp>,
}

impl ConnRow {
    /// The typed status.
    ///
    /// # Errors
    /// [`CoreError::Invariant`] for a value the `CHECK` would have refused.
    pub fn status(&self) -> CoreResult<Status> {
        Status::parse(&self.status)
            .ok_or_else(|| CoreError::Invariant(format!("unknown status `{}`", self.status)))
    }

    /// The typed scope.
    ///
    /// # Errors
    /// [`CoreError::Invariant`] for a value the `CHECK` would have refused.
    pub fn scope(&self) -> CoreResult<ScopeKind> {
        ScopeKind::parse(&self.scope_kind)
            .ok_or_else(|| CoreError::Invariant(format!("unknown scope `{}`", self.scope_kind)))
    }

    /// What connectors may know.
    ///
    /// # Errors
    /// As [`status`](Self::status) and [`scope`](Self::scope).
    pub fn info(&self) -> CoreResult<ConnectionInfo> {
        Ok(ConnectionInfo {
            id: ConnectionId::from_uuid(self.id),
            provider: self.provider.clone(),
            scope_kind: self.scope()?,
            external_account_id: self.external_account_id.clone(),
            owner_user_id: self.owner_user_id,
            status: self.status()?,
            config: self.config.clone(),
            metadata: self.metadata.clone(),
            granted_scopes: self.granted_scopes.clone(),
        })
    }

    /// The visibility of events about this connection.
    #[must_use]
    pub fn acl(&self) -> AclSnapshot {
        connection_acl(self.owner_user_id)
    }

    /// The fields every connection event carries.
    ///
    /// # Errors
    /// As [`scope`](Self::scope).
    pub fn facts(&self) -> CoreResult<ConnectionFacts> {
        Ok(ConnectionFacts {
            connection_id: self.id,
            provider: self.provider.clone(),
            scope_kind: self.scope()?,
            display_name: self.display_name.clone(),
        })
    }
}

/// Loads a connection, locking the row (`FOR NO KEY UPDATE`: it serialises writers but not the
/// foreign-key checks of credential and cursor inserts) when `lock`. Lock order everywhere: the
/// connection row is always taken before any `sync_cursor` row lock or credential advisory lock
/// (two transactions that take them in opposite orders can deadlock).
pub(crate) async fn load(tx: &mut Tx, id: Uuid, lock: bool) -> CoreResult<Option<ConnRow>> {
    let sql = if lock {
        select_conn!("WHERE id = $1 FOR NO KEY UPDATE")
    } else {
        select_conn!("WHERE id = $1")
    };
    Ok(sqlx::query_as::<_, ConnRow>(sql)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?)
}

#[derive(FromRow)]
struct CursorRow {
    stream: String,
    status: String,
    last_success_at: Option<Timestamp>,
    last_run_at: Option<Timestamp>,
    last_error: Option<String>,
}

/// The sync cursor rows of a connection, as the status API shows them.
pub(crate) async fn streams(tx: &mut Tx, id: Uuid) -> CoreResult<Vec<StreamStatus>> {
    let rows: Vec<CursorRow> = sqlx::query_as(
        "SELECT stream, status, last_success_at, last_run_at, last_error \
         FROM integrations.sync_cursor WHERE connection_id = $1 ORDER BY stream",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| StreamStatus {
            stream: r.stream,
            status: r.status,
            last_success_at: r.last_success_at,
            last_run_at: r.last_run_at,
            last_error: r.last_error,
        })
        .collect())
}

/// The public shape of a connection. `owner` and `webhook_path` are filled by the caller.
pub(crate) fn dto(
    row: &ConnRow,
    provider_name: &str,
    streams: Vec<StreamStatus>,
) -> CoreResult<Connection> {
    let scope_kind = row.scope()?;
    let status = row.status()?;
    // Only a person's own Google connection can send mail (ADR-0110 §2).
    let email =
        (row.provider == "google" && scope_kind == ScopeKind::User).then(|| ConnectionEmail {
            state: EmailState::of(status, &row.granted_scopes),
        });
    Ok(Connection {
        id: ConnectionId::from_uuid(row.id),
        provider: row.provider.clone(),
        provider_name: provider_name.to_owned(),
        scope_kind,
        owner: None,
        external_account_id: row.external_account_id.clone(),
        display_name: row.display_name.clone(),
        granted_scopes: row.granted_scopes.clone(),
        status,
        status_detail: row.status_detail.clone(),
        last_error: row.last_error.clone(),
        streams,
        webhook_path: None,
        config: row.config.as_object().cloned().unwrap_or_default(),
        configured_by_environment: false,
        email,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}
