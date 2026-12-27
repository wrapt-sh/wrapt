//! The status machine (D8): every transition goes through [`Integrations::set_status_in`].

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_db::Tx;
use wrapt_identity::{UserKey, UserStatus};
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::dto::{ConnectionId, ScopeKind, Status};
use wrapt_integrations_api::events::{
    CONNECTION_REAUTH_REQUIRED, CONNECTION_REVOKED, CONNECTION_STATUS_CHANGED,
    ConnectionReauthRequiredV1, ConnectionRevokedV1, ConnectionStatusChangedV1,
};

use crate::SCHEMA;
use crate::error::{CoreError, CoreResult};
use crate::events::{connection_subject, emit};
use crate::rows::{self, ConnRow};
use crate::service::Integrations;

/// What [`Integrations::set_status_in`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusChange {
    /// The status before.
    pub from: Status,
    /// The status after.
    pub to: Status,
    /// Whether the status changed (otherwise nothing was emitted).
    pub changed: bool,
}

/// The most users one directory page holds.
const PAGE: u32 = wrapt_identity::USER_PAGE_MAX;

impl Integrations {
    /// Who is told when a connection needs re-authentication: the owner of a user connection;
    /// for an org connection the active admins (D8).
    ///
    /// # Errors
    /// Directory failures.
    pub async fn reauth_recipients(
        &self,
        scope: ScopeKind,
        owner: Option<Uuid>,
    ) -> CoreResult<Vec<Uuid>> {
        if scope == ScopeKind::User {
            return Ok(owner.into_iter().collect());
        }
        let cx = self.system_cx();
        let mut out = Vec::new();
        let mut after: Option<UserKey> = None;
        loop {
            let page = self
                .0
                .identity
                .list_users(&cx, after, PAGE)
                .await
                .map_err(|e| CoreError::Invariant(format!("listing admins: {e}")))?;
            out.extend(
                page.users
                    .iter()
                    .filter(|u| u.role == Role::Admin && u.status == UserStatus::Active)
                    .map(|u| u.id.as_uuid()),
            );
            match page.next {
                Some(next) => after = Some(next),
                None => return Ok(out),
            }
        }
    }

    /// Moves a connection to `to` inside `tx` (D8): writes the status and its detail, pauses the
    /// connection's sync cursors when the new status is not `active` (and resumes them when it
    /// is), and emits `status_changed` plus `reauth_required` (to `needs_reauth`, addressed to
    /// `recipients`) or `revoked` (to `revoked`). A call that changes nothing emits nothing.
    ///
    /// # Errors
    /// [`CoreError::NotFound`] for a missing connection; database and event failures.
    pub async fn set_status_in(
        &self,
        tx: &mut Tx,
        id: ConnectionId,
        to: Status,
        detail: Option<&str>,
        recipients: &[Uuid],
    ) -> CoreResult<StatusChange> {
        let row = rows::load(tx, id.as_uuid(), true)
            .await?
            .ok_or(CoreError::NotFound)?;
        self.set_status_row(tx, &row, to, detail, recipients).await
    }

    /// As [`set_status_in`](Self::set_status_in) for a row the caller already locked.
    pub(crate) async fn set_status_row(
        &self,
        tx: &mut Tx,
        row: &ConnRow,
        to: Status,
        detail: Option<&str>,
        recipients: &[Uuid],
    ) -> CoreResult<StatusChange> {
        let from = row.status()?;
        let now = self.0.clock.now();
        if from == to {
            if row.status_detail.as_deref() != detail {
                sqlx::query(
                    "UPDATE integrations.connection SET status_detail = $2, updated_at = $3 \
                     WHERE id = $1",
                )
                .bind(row.id)
                .bind(detail)
                .bind(now)
                .execute(&mut **tx)
                .await?;
            }
            return Ok(StatusChange {
                from,
                to,
                changed: false,
            });
        }
        let last_error = if to.is_active() { None } else { detail };
        sqlx::query(
            "UPDATE integrations.connection SET status = $2, status_detail = $3, \
             last_error = $4, updated_at = $5 WHERE id = $1",
        )
        .bind(row.id)
        .bind(to.as_str())
        .bind(detail)
        .bind(last_error)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        if to.pauses_sync() {
            sqlx::query(
                "UPDATE integrations.sync_cursor SET status = 'paused' \
                 WHERE connection_id = $1 AND status <> 'paused'",
            )
            .bind(row.id)
            .execute(&mut **tx)
            .await?;
        } else {
            sqlx::query(
                "UPDATE integrations.sync_cursor SET status = 'idle' \
                 WHERE connection_id = $1 AND status = 'paused'",
            )
            .bind(row.id)
            .execute(&mut **tx)
            .await?;
        }
        let facts = row.facts()?;
        let acl = row.acl();
        emit(
            &self.0.events,
            tx,
            CONNECTION_STATUS_CHANGED,
            connection_subject(row.id)?,
            &ConnectionStatusChangedV1 {
                connection: facts.clone(),
                from: Some(from),
                to,
                detail: detail.map(str::to_owned),
            },
            acl.clone(),
        )
        .await?;
        match to {
            Status::NeedsReauth => {
                emit(
                    &self.0.events,
                    tx,
                    CONNECTION_REAUTH_REQUIRED,
                    connection_subject(row.id)?,
                    &ConnectionReauthRequiredV1 {
                        connection: facts,
                        recipients: recipients.to_vec(),
                    },
                    acl,
                )
                .await?;
            }
            Status::Revoked => {
                emit(
                    &self.0.events,
                    tx,
                    CONNECTION_REVOKED,
                    connection_subject(row.id)?,
                    &ConnectionRevokedV1 { connection: facts },
                    acl,
                )
                .await?;
            }
            _ => {}
        }
        Ok(StatusChange {
            from,
            to,
            changed: true,
        })
    }

    /// Moves a connection to `to` in a transaction of its own (looking up the recipients first
    /// for `needs_reauth`). Used by the sync, delivery and refresh paths and by tests.
    ///
    /// # Errors
    /// [`IntegrationsError::NotFound`] for a missing connection; others as
    /// [`set_status_in`](Self::set_status_in).
    pub async fn set_status(
        &self,
        cx: &Ctx,
        id: ConnectionId,
        to: Status,
        detail: Option<&str>,
    ) -> Result<StatusChange, IntegrationsError> {
        self.set_status_inner(cx, id, to, detail)
            .await
            .map_err(IntegrationsError::from)
    }

    async fn set_status_inner(
        &self,
        cx: &Ctx,
        id: ConnectionId,
        to: Status,
        detail: Option<&str>,
    ) -> CoreResult<StatusChange> {
        let recipients = if to == Status::NeedsReauth {
            let mut tx = wrapt_db::Tx::begin(&self.0.db, SCHEMA, cx).await?;
            let row = rows::load(&mut tx, id.as_uuid(), false).await?;
            tx.rollback().await?;
            match row {
                Some(row) => {
                    self.reauth_recipients(row.scope()?, row.owner_user_id)
                        .await?
                }
                None => Vec::new(),
            }
        } else {
            Vec::new()
        };
        let mut tx = wrapt_db::Tx::begin(&self.0.db, SCHEMA, cx).await?;
        if rows::load(&mut tx, id.as_uuid(), false).await?.is_none() {
            return Err(CoreError::NotFound);
        }
        let change = self
            .set_status_in(&mut tx, id, to, detail, &recipients)
            .await?;
        tx.commit().await?;
        Ok(change)
    }
}
