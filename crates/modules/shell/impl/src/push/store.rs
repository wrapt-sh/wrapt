//! Subscriptions and push preferences (OS3f). A subscription belongs to one person and one
//! endpoint; the endpoint and the two keys are credentials: they are never in a `Debug` line,
//! a log line or an export.

use std::fmt;

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_shell_api::ShellError;

use crate::inbox::internal;
use crate::{SCHEMA, ShellDeps};

/// A subscription idle (no successful send) for this many days is deleted.
pub const SUBSCRIPTION_IDLE_DAYS: i64 = 90;

const BATCH: i64 = 500;
const MAX_BATCHES: u32 = 200;

/// Why a push storage call failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PushError {
    /// The public key the client subscribed with is not the active key (rotated, or none yet).
    #[error("push key changed")]
    KeyChanged,
    /// A shell error.
    #[error(transparent)]
    Shell(#[from] ShellError),
}

/// A subscription to register.
#[derive(Clone)]
pub struct NewSubscription {
    /// The push service endpoint (`https`, at most 2048 bytes).
    pub endpoint: String,
    /// The browser's P-256 public key, 65 bytes.
    pub p256dh: Vec<u8>,
    /// The browser's auth secret, 16 bytes.
    pub auth: Vec<u8>,
    /// A label for the device, for example "Firefox on Linux".
    pub user_agent: Option<String>,
    /// The VAPID public key the browser subscribed with.
    pub vapid_public_key: Vec<u8>,
}

impl fmt::Debug for NewSubscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewSubscription")
            .field("user_agent", &self.user_agent)
            .finish_non_exhaustive()
    }
}

/// What an upsert did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Upserted {
    /// A new row.
    Created(Uuid),
    /// The person's row for that endpoint was updated.
    Updated(Uuid),
}

/// A stored subscription.
#[derive(Clone, sqlx::FromRow)]
pub struct Subscription {
    /// The id.
    pub id: Uuid,
    /// The owner.
    pub user_id: Uuid,
    /// The endpoint (a credential).
    pub endpoint: String,
    /// The browser's public key (a credential).
    pub p256dh: Vec<u8>,
    /// The auth secret (a credential).
    pub auth: Vec<u8>,
    /// The device label.
    pub user_agent: Option<String>,
    /// The VAPID key this subscription is bound to.
    pub vapid_key_id: Uuid,
    /// When it was registered.
    pub created_at: Timestamp,
    /// When a push last reached it.
    pub last_success_at: Option<Timestamp>,
}

impl fmt::Debug for Subscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Subscription")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("user_agent", &self.user_agent)
            .field("endpoint", &"<redacted>")
            .field("keys", &"<redacted>")
            .finish_non_exhaustive()
    }
}

fn system(deps: &ShellDeps) -> Ctx {
    Ctx::system("shell.push", deps.clock.clone())
}

async fn begin(deps: &ShellDeps) -> Result<Tx, ShellError> {
    Tx::begin(&deps.db, SCHEMA, &system(deps))
        .await
        .map_err(internal)
}

/// Registers or updates `user`'s subscription for the endpoint. The public key is checked against
/// the active key in the same transaction, with the key row locked for share, so a rotation
/// cannot slip between the check and the insert.
///
/// # Errors
/// [`PushError::KeyChanged`] when `new.vapid_public_key` is not the active key.
pub async fn upsert(
    deps: &ShellDeps,
    user: UserId,
    new: NewSubscription,
) -> Result<Upserted, PushError> {
    let mut tx = begin(deps).await?;
    let active: Option<(Uuid, Vec<u8>)> = sqlx::query_as(
        "SELECT id, public_key FROM shell.push_vapid_key WHERE retired_at IS NULL FOR SHARE",
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal)?;
    let Some((key_id, _)) = active.filter(|(_, public)| *public == new.vapid_public_key) else {
        tx.rollback().await.map_err(internal)?;
        return Err(PushError::KeyChanged);
    };
    let (id, inserted): (Uuid, bool) = sqlx::query_as(
        "INSERT INTO shell.push_subscription \
             (id, user_id, endpoint, p256dh, auth, user_agent, vapid_key_id, created_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
         ON CONFLICT (user_id, endpoint) DO UPDATE SET p256dh = EXCLUDED.p256dh, \
             auth = EXCLUDED.auth, user_agent = EXCLUDED.user_agent, \
             vapid_key_id = EXCLUDED.vapid_key_id \
         RETURNING id, (xmax = 0)",
    )
    .bind(Uuid::now_v7())
    .bind(user.as_uuid())
    .bind(&new.endpoint)
    .bind(&new.p256dh)
    .bind(&new.auth)
    .bind(&new.user_agent)
    .bind(key_id)
    .bind(deps.clock.now())
    .fetch_one(&mut *tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    Ok(if inserted {
        Upserted::Created(id)
    } else {
        Upserted::Updated(id)
    })
}

/// Deletes `user`'s subscription for `endpoint`; returns how many rows went (0 for an unknown
/// endpoint or another person's, which is no error: no oracle).
///
/// # Errors
/// [`ShellError::Internal`] for a storage failure.
pub async fn remove(deps: &ShellDeps, user: UserId, endpoint: &str) -> Result<u64, ShellError> {
    let mut tx = begin(deps).await?;
    let done =
        sqlx::query("DELETE FROM shell.push_subscription WHERE user_id = $1 AND endpoint = $2")
            .bind(user.as_uuid())
            .bind(endpoint)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    Ok(done.rows_affected())
}

/// Deletes one subscription by id (a dead endpoint, 404 or 410).
///
/// # Errors
/// [`ShellError::Internal`] for a storage failure.
pub async fn delete_by_id(deps: &ShellDeps, id: Uuid) -> Result<bool, ShellError> {
    let mut tx = begin(deps).await?;
    let done = sqlx::query("DELETE FROM shell.push_subscription WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    Ok(done.rows_affected() > 0)
}

/// Records that a push reached the subscription now.
///
/// # Errors
/// [`ShellError::Internal`] for a storage failure.
pub async fn record_success(deps: &ShellDeps, id: Uuid) -> Result<(), ShellError> {
    let mut tx = begin(deps).await?;
    sqlx::query("UPDATE shell.push_subscription SET last_success_at = $2 WHERE id = $1")
        .bind(id)
        .bind(deps.clock.now())
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(internal)
}

/// One subscription by id, if it still exists.
///
/// # Errors
/// [`ShellError::Internal`] for a storage failure.
pub async fn get_subscription(
    deps: &ShellDeps,
    id: Uuid,
) -> Result<Option<Subscription>, ShellError> {
    let mut tx = begin(deps).await?;
    let row = sqlx::query_as(
        "SELECT id, user_id, endpoint, p256dh, auth, user_agent, vapid_key_id, created_at, \
             last_success_at FROM shell.push_subscription WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(internal)?;
    tx.rollback().await.map_err(internal)?;
    Ok(row)
}

/// `user`'s subscriptions, oldest first.
///
/// # Errors
/// [`ShellError::Internal`] for a storage failure.
pub async fn list_subscriptions(
    deps: &ShellDeps,
    user: UserId,
) -> Result<Vec<Subscription>, ShellError> {
    let mut tx = begin(deps).await?;
    let rows = sqlx::query_as(
        "SELECT id, user_id, endpoint, p256dh, auth, user_agent, vapid_key_id, created_at, \
             last_success_at FROM shell.push_subscription WHERE user_id = $1 \
         ORDER BY created_at, id",
    )
    .bind(user.as_uuid())
    .fetch_all(&mut *tx)
    .await
    .map_err(internal)?;
    tx.rollback().await.map_err(internal)?;
    Ok(rows)
}

/// The retention rule: deletes subscriptions whose last successful send (or, if none, creation)
/// is before `before`, in batches of their own transactions.
///
/// # Errors
/// [`ShellError::Internal`] for a storage failure.
pub async fn sweep_idle(deps: &ShellDeps, cx: &Ctx, before: Timestamp) -> Result<u64, ShellError> {
    let mut total = 0;
    for _ in 0..MAX_BATCHES {
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(internal)?;
        let done = sqlx::query(
            "DELETE FROM shell.push_subscription WHERE id IN ( \
                 SELECT id FROM shell.push_subscription \
                 WHERE COALESCE(last_success_at, created_at) < $1 \
                 ORDER BY id LIMIT $2 FOR UPDATE SKIP LOCKED)",
        )
        .bind(before)
        .bind(BATCH)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
        tx.commit().await.map_err(internal)?;
        total += done.rows_affected();
        if i64::try_from(done.rows_affected()).unwrap_or(i64::MAX) < BATCH {
            break;
        }
    }
    Ok(total)
}

/// Whether `user` turned push on (the opt-in that routes push, plan "Opt-in routing").
///
/// # Errors
/// [`ShellError::Internal`] for a storage failure.
pub async fn push_enabled(deps: &ShellDeps, user: UserId) -> Result<bool, ShellError> {
    let mut tx = begin(deps).await?;
    let on = push_enabled_in(&mut tx, user).await;
    tx.rollback().await.map_err(internal)?;
    on
}

pub(crate) async fn push_enabled_in(tx: &mut Tx, user: UserId) -> Result<bool, ShellError> {
    let on: Option<bool> =
        sqlx::query_scalar("SELECT push_enabled FROM shell.user_pref WHERE user_id = $1")
            .bind(user.as_uuid())
            .fetch_optional(&mut **tx)
            .await
            .map_err(internal)?;
    Ok(on.unwrap_or(false))
}

/// Turns push routing on or off for `user`. Nothing else about the person's preferences changes.
///
/// # Errors
/// [`ShellError::Internal`] for a storage failure.
pub async fn set_push_enabled(
    deps: &ShellDeps,
    user: UserId,
    enabled: bool,
) -> Result<(), ShellError> {
    // A user without a row gets one at version 2, as the first preferences change does
    // (`prefs`); a later change bumps the version so a client holding the old `ETag` refetches.
    let mut tx = begin(deps).await?;
    sqlx::query(
        "INSERT INTO shell.user_pref (user_id, push_enabled, version, updated_at) \
         VALUES ($1, $2, 2, $3) ON CONFLICT (user_id) DO UPDATE \
         SET push_enabled = EXCLUDED.push_enabled, version = shell.user_pref.version + 1, \
             updated_at = EXCLUDED.updated_at",
    )
    .bind(user.as_uuid())
    .bind(enabled)
    .bind(deps.clock.now())
    .execute(&mut *tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)
}

/// `user`'s push title setting: `generic` (default) or `item`.
///
/// # Errors
/// [`ShellError::Internal`] for a storage failure.
pub async fn push_title(deps: &ShellDeps, user: UserId) -> Result<String, ShellError> {
    let mut tx = begin(deps).await?;
    let title = push_title_in(&mut tx, user).await;
    tx.rollback().await.map_err(internal)?;
    title
}

pub(crate) async fn push_title_in(tx: &mut Tx, user: UserId) -> Result<String, ShellError> {
    let title: Option<String> =
        sqlx::query_scalar("SELECT push_title FROM shell.user_pref WHERE user_id = $1")
            .bind(user.as_uuid())
            .fetch_optional(&mut **tx)
            .await
            .map_err(internal)?;
    Ok(title.unwrap_or_else(|| "generic".to_owned()))
}

/// Sets `user`'s push title setting.
///
/// # Errors
/// [`ShellError::Invalid`] unless `title` is `generic` or `item`; [`ShellError::Internal`] for a
/// storage failure.
pub async fn set_push_title(deps: &ShellDeps, user: UserId, title: &str) -> Result<(), ShellError> {
    if !matches!(title, "generic" | "item") {
        return Err(ShellError::Invalid(
            "push title must be generic or item".to_owned(),
        ));
    }
    let mut tx = begin(deps).await?;
    sqlx::query(
        "INSERT INTO shell.user_pref (user_id, push_title, version, updated_at) \
         VALUES ($1, $2, 2, $3) ON CONFLICT (user_id) DO UPDATE \
         SET push_title = EXCLUDED.push_title, version = shell.user_pref.version + 1, \
             updated_at = EXCLUDED.updated_at",
    )
    .bind(user.as_uuid())
    .bind(title)
    .bind(deps.clock.now())
    .execute(&mut *tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)
}
