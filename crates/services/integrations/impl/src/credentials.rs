//! The write-only credential store (D6). Secrets go in through [`Credentials::put_secret`] and
//! come out only inside this crate ([`Credentials::active`]): no route and no `-api` method
//! returns one.

use secrecy::SecretString;
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_integrations_api::ConnectionId;
use wrapt_integrations_api::sdk::CredentialKind;

use crate::SCHEMA;
use crate::crypto::{EncContext, Sealed, Sealer};
use crate::error::{CoreError, CoreResult};
use crate::util::minus_days;

/// How long a deactivated version is kept before the purge deletes it.
pub const INACTIVE_RETENTION_DAYS: i64 = 7;

/// What [`Credentials::put_secret`] records besides the secret.
#[derive(Debug, Clone, Copy, Default)]
pub struct PutOptions {
    /// Keep the previous active versions active (a rotation overlap) instead of deactivating
    /// them.
    pub keep_previous_active: bool,
    /// When the access token expires.
    pub access_expires_at: Option<Timestamp>,
    /// When the refresh token expires.
    pub refresh_expires_at: Option<Timestamp>,
}

/// An active credential version, decrypted. Crate-internal.
pub struct ActiveSecret {
    /// The version.
    pub version: i32,
    /// The secret.
    pub secret: SecretString,
    /// When the access token expires.
    pub access_expires_at: Option<Timestamp>,
    /// When the refresh token expires.
    pub refresh_expires_at: Option<Timestamp>,
}

impl std::fmt::Debug for ActiveSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveSecret")
            .field("version", &self.version)
            .field("secret", &"[redacted]")
            .field("access_expires_at", &self.access_expires_at)
            .finish_non_exhaustive()
    }
}

/// The store: sealing, versions and reads.
#[derive(Clone)]
pub struct Credentials {
    sealer: Option<Sealer>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("configured", &self.sealer.is_some())
            .finish()
    }
}

/// The advisory-lock key text of a `(connection, kind)` series.
pub(crate) fn lock_key(connection_id: Uuid, kind: CredentialKind) -> String {
    format!("integrations.credential:{connection_id}:{}", kind.as_str())
}

/// Takes the transaction-level advisory lock of a `(connection, kind)` series.
pub(crate) async fn lock_series(
    tx: &mut Tx,
    connection_id: Uuid,
    kind: CredentialKind,
) -> CoreResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(lock_key(connection_id, kind))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

fn aux_context(id: Uuid) -> EncContext {
    EncContext {
        credential_id: id,
        kind: CredentialKind::Oauth,
    }
}

fn aux_aad(label: &str, id: Uuid) -> Vec<u8> {
    let mut aad = label.as_bytes().to_vec();
    aad.extend_from_slice(id.as_bytes());
    aad
}

impl Credentials {
    /// A store over `sealer` (`None`: every write answers [`CoreError::KeyMissing`]).
    #[must_use]
    pub fn new(sealer: Option<Sealer>, clock: Arc<dyn Clock>) -> Self {
        Self { sealer, clock }
    }

    /// The sealer, for the move's key probe (`None` without a key).
    pub(crate) fn sealer_for_probe(&self) -> Option<&Sealer> {
        self.sealer.as_ref()
    }

    /// Whether an encryption key is configured.
    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.sealer.is_some()
    }

    /// Seals a short-lived secret that is not a credential version (the PKCE verifier of a
    /// pending OAuth flow `id`) under the associated data `label ‖ id`.
    ///
    /// # Errors
    /// [`CoreError::KeyMissing`] without a key; crypto failures.
    pub async fn seal_aux(&self, label: &str, id: Uuid, plaintext: &str) -> CoreResult<Sealed> {
        let sealer = self.sealer.as_ref().ok_or(CoreError::KeyMissing)?;
        Ok(sealer
            .seal_bound(&aux_context(id), &aux_aad(label, id), plaintext.as_bytes())
            .await?)
    }

    /// Opens what [`seal_aux`](Self::seal_aux) sealed. `purpose` names why, for the audit event.
    ///
    /// # Errors
    /// [`CoreError::KeyMissing`] without a key; crypto failures.
    pub async fn open_aux(
        &self,
        label: &str,
        id: Uuid,
        sealed: &Sealed,
        purpose: &str,
    ) -> CoreResult<SecretString> {
        let sealer = self.sealer.as_ref().ok_or(CoreError::KeyMissing)?;
        Ok(sealer
            .open_bound(&aux_context(id), &aux_aad(label, id), 0, sealed, purpose)
            .await?)
    }

    /// Stores `secret` as the next version of `(connection, kind)` inside `tx`.
    ///
    /// Takes `pg_advisory_xact_lock` on the series, so concurrent writers get distinct versions.
    /// Unless `opts.keep_previous_active`, the previously active versions become inactive (and
    /// are purged seven days later). Returns the new version.
    ///
    /// # Errors
    /// [`CoreError::KeyMissing`] without a key; crypto and database failures.
    pub async fn put_secret(
        &self,
        tx: &mut Tx,
        connection_id: ConnectionId,
        kind: CredentialKind,
        secret: &SecretString,
        opts: PutOptions,
    ) -> CoreResult<i32> {
        use secrecy::ExposeSecret as _;
        let sealer = self.sealer.as_ref().ok_or(CoreError::KeyMissing)?;
        let connection = connection_id.as_uuid();
        lock_series(tx, connection, kind).await?;
        let latest: Option<i32> = sqlx::query_scalar(
            "SELECT MAX(version) FROM integrations.credential WHERE connection_id = $1 AND kind = $2",
        )
        .bind(connection)
        .bind(kind.as_str())
        .fetch_one(&mut **tx)
        .await?;
        let version = latest.unwrap_or(0) + 1;
        let id = Uuid::now_v7();
        let sealed = sealer
            .seal(
                &EncContext {
                    credential_id: id,
                    kind,
                },
                version,
                secret.expose_secret().as_bytes(),
            )
            .await?;
        let now = self.clock.now();
        if !opts.keep_previous_active {
            sqlx::query(
                "UPDATE integrations.credential SET active = false, deactivated_at = $3 \
                 WHERE connection_id = $1 AND kind = $2 AND active",
            )
            .bind(connection)
            .bind(kind.as_str())
            .bind(now)
            .execute(&mut **tx)
            .await?;
        }
        sqlx::query(
            "INSERT INTO integrations.credential (id, connection_id, kind, version, active, \
             ciphertext, nonce, wrapped_dek, kms_key_arn, enc_version, access_expires_at, \
             refresh_expires_at, created_at) \
             VALUES ($1, $2, $3, $4, true, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(id)
        .bind(connection)
        .bind(kind.as_str())
        .bind(version)
        .bind(&sealed.ciphertext)
        .bind(&sealed.nonce)
        .bind(&sealed.wrapped_dek)
        .bind(&sealed.key_ref)
        .bind(sealed.enc_version)
        .bind(opts.access_expires_at)
        .bind(opts.refresh_expires_at)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        Ok(version)
    }

    /// The active versions of `(connection, kind)`, newest first, decrypted. `purpose` names why
    /// for the audit event.
    ///
    /// # Errors
    /// [`CoreError::KeyMissing`] without a key; crypto and database failures.
    pub async fn active(
        &self,
        tx: &mut Tx,
        connection_id: ConnectionId,
        kind: CredentialKind,
        purpose: &str,
    ) -> CoreResult<Vec<ActiveSecret>> {
        let sealer = self.sealer.as_ref().ok_or(CoreError::KeyMissing)?;
        let rows = sqlx::query(
            "SELECT id, version, ciphertext, nonce, wrapped_dek, kms_key_arn, enc_version, \
             access_expires_at, refresh_expires_at FROM integrations.credential \
             WHERE connection_id = $1 AND kind = $2 AND active ORDER BY version DESC",
        )
        .bind(connection_id.as_uuid())
        .bind(kind.as_str())
        .fetch_all(&mut **tx)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let version: i32 = row.try_get("version")?;
            let sealed = Sealed {
                ciphertext: row.try_get("ciphertext")?,
                nonce: row.try_get("nonce")?,
                wrapped_dek: row.try_get("wrapped_dek")?,
                key_ref: row.try_get("kms_key_arn")?,
                enc_version: row.try_get("enc_version")?,
            };
            let ctx = EncContext {
                credential_id: row.try_get("id")?,
                kind,
            };
            out.push(ActiveSecret {
                version,
                secret: sealer.open(&ctx, version, &sealed, purpose).await?,
                access_expires_at: row.try_get("access_expires_at")?,
                refresh_expires_at: row.try_get("refresh_expires_at")?,
            });
        }
        Ok(out)
    }

    /// The number of the newest active version of `(connection, kind)`, without opening it: the
    /// credential generation a run can compare later. `None` when there is none.
    ///
    /// # Errors
    /// Database failures.
    pub async fn newest_active_version(
        &self,
        tx: &mut Tx,
        connection_id: ConnectionId,
        kind: CredentialKind,
    ) -> CoreResult<Option<i32>> {
        Ok(sqlx::query_scalar(
            "SELECT MAX(version) FROM integrations.credential \
             WHERE connection_id = $1 AND kind = $2 AND active",
        )
        .bind(connection_id.as_uuid())
        .bind(kind.as_str())
        .fetch_one(&mut **tx)
        .await?)
    }

    /// The newest active version of `(connection, kind)`.
    ///
    /// # Errors
    /// As [`active`](Self::active).
    pub async fn newest_active(
        &self,
        tx: &mut Tx,
        connection_id: ConnectionId,
        kind: CredentialKind,
        purpose: &str,
    ) -> CoreResult<Option<ActiveSecret>> {
        Ok(self
            .active(tx, connection_id, kind, purpose)
            .await?
            .into_iter()
            .next())
    }

    /// The secrets of every active version (newest first), for webhook verification.
    ///
    /// # Errors
    /// As [`active`](Self::active).
    pub async fn active_secrets(
        &self,
        tx: &mut Tx,
        connection_id: ConnectionId,
        kind: CredentialKind,
        purpose: &str,
    ) -> CoreResult<Vec<SecretString>> {
        Ok(self
            .active(tx, connection_id, kind, purpose)
            .await?
            .into_iter()
            .map(|a| a.secret)
            .collect())
    }

    /// Deactivates every active version of the connection (disconnecting).
    ///
    /// # Errors
    /// Database failures.
    pub async fn deactivate_all(
        &self,
        tx: &mut Tx,
        connection_id: ConnectionId,
    ) -> CoreResult<u64> {
        let now = self.clock.now();
        let done = sqlx::query(
            "UPDATE integrations.credential SET active = false, deactivated_at = $2 \
             WHERE connection_id = $1 AND active",
        )
        .bind(connection_id.as_uuid())
        .bind(now)
        .execute(&mut **tx)
        .await?;
        Ok(done.rows_affected())
    }

    /// Deletes inactive versions deactivated at or before `cutoff`; returns how many went.
    ///
    /// # Errors
    /// Database failures.
    pub async fn purge_inactive_before(
        &self,
        db: &Db,
        cx: &Ctx,
        cutoff: Timestamp,
    ) -> CoreResult<u64> {
        let mut tx = Tx::begin(db, SCHEMA, cx).await?;
        let done = sqlx::query(
            "DELETE FROM integrations.credential WHERE NOT active AND deactivated_at <= $1",
        )
        .bind(cutoff)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(done.rows_affected())
    }

    /// Deletes inactive versions seven days after their deactivation (D6, D12).
    ///
    /// # Errors
    /// As [`purge_inactive_before`](Self::purge_inactive_before).
    pub async fn purge_inactive(&self, db: &Db, cx: &Ctx) -> CoreResult<u64> {
        let cutoff = minus_days(self.clock.now(), INACTIVE_RETENTION_DAYS);
        self.purge_inactive_before(db, cx, cutoff).await
    }
}
