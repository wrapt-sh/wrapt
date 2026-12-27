//! The instance's VAPID key pair (RFC 8292), kept in `shell.push_vapid_key`: created once at
//! first need (a partial unique index admits one active key, and `ON CONFLICT DO NOTHING` makes
//! concurrent first calls agree on the winner), and rotated by retiring it together with the
//! subscriptions bound to it. The private key is never returned by an API, never logged and
//! never exported.

use std::fmt;

use p256::SecretKey;
use rand::rngs::OsRng;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_shell_api::ShellError;

use crate::inbox::internal;
use crate::{SCHEMA, ShellDeps};

/// An active or retired VAPID key pair.
#[derive(Clone, PartialEq, Eq)]
pub struct VapidKey {
    /// The key's id; a subscription is bound to it.
    pub id: Uuid,
    /// The uncompressed P-256 public point, 65 bytes (what `applicationServerKey` carries).
    pub public_key: Vec<u8>,
    /// The 32-byte P-256 private scalar. Only the sender reads it.
    pub private_key: Vec<u8>,
}

impl fmt::Debug for VapidKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VapidKey")
            .field("id", &self.id)
            .field("public_key_bytes", &self.public_key.len())
            .field("private_key", &"<redacted>")
            .finish()
    }
}

/// What a rotation did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rotated {
    /// The key that was retired, if one was active.
    pub retired: Option<Uuid>,
    /// The new active key.
    pub key: VapidKey,
    /// How many subscriptions were deleted with the retired key.
    pub deleted_subscriptions: u64,
}

type KeyRow = (Uuid, Vec<u8>, Vec<u8>);

fn key_of((id, public_key, private_key): KeyRow) -> VapidKey {
    VapidKey {
        id,
        public_key,
        private_key,
    }
}

fn generate() -> (Vec<u8>, Vec<u8>) {
    let secret = SecretKey::random(&mut OsRng);
    let public = secret.public_key().to_sec1_bytes().to_vec();
    (public, secret.to_bytes().to_vec())
}

async fn insert_new(tx: &mut Tx, deps: &ShellDeps) -> Result<(), ShellError> {
    let (public, private) = generate();
    sqlx::query(
        "INSERT INTO shell.push_vapid_key (id, public_key, private_key, created_at) \
         VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(public)
    .bind(private)
    .bind(deps.clock.now())
    .execute(&mut **tx)
    .await
    .map_err(internal)?;
    Ok(())
}

async fn read_active(tx: &mut Tx) -> Result<Option<KeyRow>, ShellError> {
    sqlx::query_as(
        "SELECT id, public_key, private_key FROM shell.push_vapid_key WHERE retired_at IS NULL",
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)
}

/// The active key, created on the first call. Concurrent first calls end with one key.
///
/// # Errors
/// [`ShellError::Internal`] for a storage failure.
pub async fn active_key(deps: &ShellDeps) -> Result<VapidKey, ShellError> {
    let cx = Ctx::system("shell.push", deps.clock.clone());
    let mut tx = Tx::begin(&deps.db, SCHEMA, &cx).await.map_err(internal)?;
    if let Some(row) = read_active(&mut tx).await? {
        tx.rollback().await.map_err(internal)?;
        return Ok(key_of(row));
    }
    insert_new(&mut tx, deps).await?;
    tx.commit().await.map_err(internal)?;
    // The insert either won or waited for the winner; read the committed winner.
    let mut tx = Tx::begin(&deps.db, SCHEMA, &cx).await.map_err(internal)?;
    let row = read_active(&mut tx).await?;
    tx.rollback().await.map_err(internal)?;
    row.map(key_of)
        .ok_or_else(|| internal("no active push key after creation"))
}

/// Retires the active key, deletes the subscriptions bound to it and makes a new key active, in
/// one transaction. Registration locks the active key row for share, so a registration is either
/// before the rotation (and deleted with it) or sees the new key and is refused.
///
/// # Errors
/// [`ShellError::Internal`] for a storage failure.
pub async fn rotate(deps: &ShellDeps) -> Result<Rotated, ShellError> {
    let cx = Ctx::system("shell.push", deps.clock.clone());
    let mut tx = Tx::begin(&deps.db, SCHEMA, &cx).await.map_err(internal)?;
    let old: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM shell.push_vapid_key WHERE retired_at IS NULL FOR UPDATE")
            .fetch_optional(&mut *tx)
            .await
            .map_err(internal)?;
    let mut deleted = 0;
    if let Some((id,)) = old {
        deleted = sqlx::query("DELETE FROM shell.push_subscription WHERE vapid_key_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(internal)?
            .rows_affected();
        sqlx::query("UPDATE shell.push_vapid_key SET retired_at = $2 WHERE id = $1")
            .bind(id)
            .bind(deps.clock.now())
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
    }
    insert_new(&mut tx, deps).await?;
    let row = read_active(&mut tx).await?;
    tx.commit().await.map_err(internal)?;
    let key = row
        .map(key_of)
        .ok_or_else(|| internal("no active push key after rotation"))?;
    Ok(Rotated {
        retired: old.map(|(id,)| id),
        key,
        deleted_subscriptions: deleted,
    })
}
