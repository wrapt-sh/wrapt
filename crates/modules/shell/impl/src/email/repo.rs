//! The statements on `shell.delivery` (plan D6, D8). Every time is passed in from the injected
//! clock; a final row (`sent`, `skipped`, `failed`) is never changed again, which every update
//! guarantees with `status = 'pending'`.

use serde_json::Value;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;

/// A `shell.delivery` row, without the bookkeeping columns the jobs do not read.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct DeliveryRow {
    pub user_id: Uuid,
    pub item_ids: Vec<Uuid>,
    pub status: String,
    pub content: Option<Value>,
    pub mail_generation: i64,
}

impl DeliveryRow {
    pub(crate) fn is_pending(&self) -> bool {
        self.status == "pending"
    }
}

/// How a pending delivery ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Finish {
    /// Mail recorded the send.
    Sent {
        email_id: Uuid,
        provider_id: Option<String>,
    },
    /// Nothing was sent, for this reason (closed list, `shell.delivery` CHECK).
    Skipped(&'static str),
    /// The delivery failed for this reason.
    Failed(&'static str),
}

/// Inserts a `pending` row; `true` when this call inserted it (the key was free).
pub(crate) async fn insert_pending(
    tx: &mut Tx,
    user: UserId,
    channel: &str,
    key: &str,
    item_ids: &[Uuid],
    now: Timestamp,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO shell.delivery (id, user_id, channel, key, item_ids, status, created_at, \
         updated_at) VALUES ($1, $2, $3, $4, $5, 'pending', $6, $6) \
         ON CONFLICT (key) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(user.as_uuid())
    .bind(channel)
    .bind(key)
    .bind(item_ids.to_vec())
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Reads a row without locking it.
pub(crate) async fn get(tx: &mut Tx, key: &str) -> Result<Option<DeliveryRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT user_id, item_ids, status, content, mail_generation FROM shell.delivery \
         WHERE key = $1",
    )
    .bind(key)
    .fetch_optional(&mut **tx)
    .await
}

/// Locks a row by key.
pub(crate) async fn lock(tx: &mut Tx, key: &str) -> Result<Option<DeliveryRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT user_id, item_ids, status, content, mail_generation FROM shell.delivery \
         WHERE key = $1 FOR UPDATE",
    )
    .bind(key)
    .fetch_optional(&mut **tx)
    .await
}

/// Stores the frozen content of a pending delivery. `item_ids` replaces the stored ids when given.
pub(crate) async fn store_content(
    tx: &mut Tx,
    key: &str,
    content: &Value,
    item_ids: Option<&[Uuid]>,
    now: Timestamp,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE shell.delivery SET content = $2, item_ids = COALESCE($3, item_ids), \
         updated_at = $4 WHERE key = $1 AND status = 'pending'",
    )
    .bind(key)
    .bind(content)
    .bind(item_ids.map(<[Uuid]>::to_vec))
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Moves a pending delivery to the next mail key generation.
pub(crate) async fn bump_generation(
    tx: &mut Tx,
    key: &str,
    now: Timestamp,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE shell.delivery SET mail_generation = mail_generation + 1, updated_at = $2 \
         WHERE key = $1 AND status = 'pending'",
    )
    .bind(key)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Ends a pending delivery and drops its content (ADR-0019). `false` when it was not pending.
pub(crate) async fn finish(
    tx: &mut Tx,
    key: &str,
    how: &Finish,
    now: Timestamp,
) -> Result<bool, sqlx::Error> {
    let (status, reason, email_id, provider_id, sent_at) = match how {
        Finish::Sent {
            email_id,
            provider_id,
        } => (
            "sent",
            None,
            Some(*email_id),
            provider_id.as_deref(),
            Some(now),
        ),
        Finish::Skipped(reason) => ("skipped", Some(*reason), None, None, None),
        Finish::Failed(reason) => ("failed", Some(*reason), None, None, None),
    };
    let done = sqlx::query(
        "UPDATE shell.delivery SET status = $2, reason = $3, email_id = $4, provider_id = $5, \
         sent_at = $6, content = NULL, finished_at = $7, updated_at = $7 \
         WHERE key = $1 AND status = 'pending'",
    )
    .bind(key)
    .bind(status)
    .bind(reason)
    .bind(email_id)
    .bind(provider_id)
    .bind(sent_at)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}
