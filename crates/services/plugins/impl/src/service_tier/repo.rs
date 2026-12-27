//! SQL of the service tier: credentials, webhook deliveries, `plugin_data` and health (PL8 T2).
//!
//! One function per statement, in the `plugins` schema, run in a transaction of the
//! `harness_plugins` role. Every `plugin_data` statement filters on both `plugin_id` and
//! `project_id`; no function reads another plugin's rows.
// The callers arrive with the later PL8 tasks.
#![allow(dead_code)]

use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;

/// The most a plugin may keep in one project (plan D7).
pub(crate) const MAX_DOCS_PER_PLUGIN_PROJECT: i64 = 10_000;
/// The longest `last_error` kept on a delivery or health row.
pub(crate) const MAX_ERROR_CHARS: usize = 1000;

/// `text` cut to [`MAX_ERROR_CHARS`] characters.
pub(crate) fn truncate_error(text: &str) -> String {
    text.chars().take(MAX_ERROR_CHARS).collect()
}

// Generation ------------------------------------------------------------------------------------

/// The plugin's `service_generation`, or `None` when there is no such plugin.
pub(crate) async fn generation(tx: &mut Tx, plugin_id: &str) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar("SELECT service_generation FROM plugins.plugin WHERE id = $1")
        .bind(plugin_id)
        .fetch_optional(&mut **tx)
        .await
}

/// Adds one to the plugin's `service_generation` (a revocation) and returns the new value.
pub(crate) async fn bump_generation(
    tx: &mut Tx,
    plugin_id: &str,
    now: Timestamp,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE plugins.plugin SET service_generation = service_generation + 1, \
         updated_at = $2 WHERE id = $1 RETURNING service_generation",
    )
    .bind(plugin_id)
    .bind(now)
    .fetch_one(&mut **tx)
    .await
}

// Credentials -----------------------------------------------------------------------------------

/// A `plugins.service_credential` row.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct CredentialRow {
    pub service_account_id: Uuid,
    pub plugin_id: String,
    pub token_prefix: String,
    /// The sealed signing secret: an opaque vault envelope (ADR-0015), never the secret.
    pub signing_secret_ref: Option<String>,
    pub generation: i64,
    pub created_by: Option<Uuid>,
    pub created_at: Timestamp,
    pub revoked_at: Option<Timestamp>,
    /// The projects the token was approved for.
    pub project_ids: Vec<Uuid>,
}

const CREDENTIAL_COLUMNS: &str = "service_account_id, plugin_id, token_prefix, \
    signing_secret_ref, generation, created_by, created_at, revoked_at, project_ids";

/// What [`insert_credential`] stores.
pub(crate) struct CredentialWrite<'a> {
    pub service_account_id: Uuid,
    pub plugin_id: &'a str,
    pub token_prefix: &'a str,
    pub signing_secret_ref: Option<&'a str>,
    pub generation: i64,
    pub created_by: Option<Uuid>,
    pub project_ids: &'a [Uuid],
}

/// Links a service account to a plugin. A plugin has at most one live credential: the database
/// refuses a second one until the first is revoked.
pub(crate) async fn insert_credential(
    tx: &mut Tx,
    w: &CredentialWrite<'_>,
) -> Result<CredentialRow, sqlx::Error> {
    let sql = format!(
        "INSERT INTO plugins.service_credential (service_account_id, plugin_id, token_prefix, \
         signing_secret_ref, generation, created_by, project_ids) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING {CREDENTIAL_COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(w.service_account_id)
        .bind(w.plugin_id)
        .bind(w.token_prefix)
        .bind(w.signing_secret_ref)
        .bind(w.generation)
        .bind(w.created_by)
        .bind(w.project_ids)
        .fetch_one(&mut **tx)
        .await
}

/// The live (not revoked) credential of a plugin.
pub(crate) async fn live_credential(
    tx: &mut Tx,
    plugin_id: &str,
) -> Result<Option<CredentialRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {CREDENTIAL_COLUMNS} FROM plugins.service_credential \
         WHERE plugin_id = $1 AND revoked_at IS NULL"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(plugin_id)
        .fetch_optional(&mut **tx)
        .await
}

/// The most recent credential of a plugin, revoked or not: its approved project set survives a
/// disable so that enabling mints the same reach again.
pub(crate) async fn last_credential(
    tx: &mut Tx,
    plugin_id: &str,
) -> Result<Option<CredentialRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {CREDENTIAL_COLUMNS} FROM plugins.service_credential \
         WHERE plugin_id = $1 ORDER BY created_at DESC, service_account_id DESC LIMIT 1"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(plugin_id)
        .fetch_optional(&mut **tx)
        .await
}

/// The credential of a service account: how a request's plugin id is resolved.
pub(crate) async fn credential_of_account(
    tx: &mut Tx,
    service_account_id: Uuid,
) -> Result<Option<CredentialRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {CREDENTIAL_COLUMNS} FROM plugins.service_credential \
         WHERE service_account_id = $1"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(service_account_id)
        .fetch_optional(&mut **tx)
        .await
}

/// The credential with a token prefix.
pub(crate) async fn credential_by_prefix(
    tx: &mut Tx,
    token_prefix: &str,
) -> Result<Option<CredentialRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {CREDENTIAL_COLUMNS} FROM plugins.service_credential WHERE token_prefix = $1"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(token_prefix)
        .fetch_optional(&mut **tx)
        .await
}

/// Marks every live credential of the plugin revoked and returns the service accounts the caller
/// must revoke in identity.
pub(crate) async fn revoke_credentials(
    tx: &mut Tx,
    plugin_id: &str,
    now: Timestamp,
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE plugins.service_credential SET revoked_at = $2 \
         WHERE plugin_id = $1 AND revoked_at IS NULL RETURNING service_account_id",
    )
    .bind(plugin_id)
    .bind(now)
    .fetch_all(&mut **tx)
    .await
}

// Webhook deliveries ----------------------------------------------------------------------------

/// A `plugins.webhook_delivery` row.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct DeliveryRow {
    pub id: Uuid,
    pub plugin_id: String,
    pub event_id: Uuid,
    pub event_type: String,
    pub event_feed_seq: Option<i64>,
    pub status: String,
    pub attempts: i64,
    pub next_attempt_at: Option<Timestamp>,
    pub last_status: Option<i64>,
    pub last_error: Option<String>,
    pub generation: i64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub settled_at: Option<Timestamp>,
}

const DELIVERY_COLUMNS: &str = "id, plugin_id, event_id, event_type, event_feed_seq, status, \
    attempts, next_attempt_at, last_status, last_error, generation, created_at, updated_at, settled_at";

/// The statuses that end a delivery; a settled row gets `settled_at` and is swept after 30 days.
pub(crate) const SETTLED: [&str; 4] = ["delivered", "dead", "cancelled", "cancelled_unauthorized"];

/// What [`enqueue_delivery`] stores.
pub(crate) struct DeliveryWrite<'a> {
    pub id: Uuid,
    pub plugin_id: &'a str,
    pub event_id: Uuid,
    pub event_type: &'a str,
    pub event_feed_seq: i64,
    pub generation: i64,
    pub next_attempt_at: Timestamp,
    /// When it was queued (the caller's clock: the 24-hour window counts from here).
    pub created_at: Timestamp,
}

/// Queues a delivery as `pending`. One row per (plugin, event): a second call for the same event
/// returns `None` and changes nothing, so a replayed event is not delivered twice.
pub(crate) async fn enqueue_delivery(
    tx: &mut Tx,
    w: &DeliveryWrite<'_>,
) -> Result<Option<DeliveryRow>, sqlx::Error> {
    let sql = format!(
        "INSERT INTO plugins.webhook_delivery (id, plugin_id, event_id, event_type, \
         event_feed_seq, generation, next_attempt_at, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $7, $5, $6, $8, $8) \
         ON CONFLICT (plugin_id, event_id) DO NOTHING RETURNING {DELIVERY_COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(w.id)
        .bind(w.plugin_id)
        .bind(w.event_id)
        .bind(w.event_type)
        .bind(w.generation)
        .bind(w.next_attempt_at)
        .bind(w.event_feed_seq)
        .bind(w.created_at)
        .fetch_optional(&mut **tx)
        .await
}

/// One delivery of a plugin. With `lock`, the row is locked so concurrent workers serialize.
pub(crate) async fn delivery(
    tx: &mut Tx,
    plugin_id: &str,
    id: Uuid,
    lock: bool,
) -> Result<Option<DeliveryRow>, sqlx::Error> {
    let suffix = if lock { " FOR UPDATE" } else { "" };
    let sql = format!(
        "SELECT {DELIVERY_COLUMNS} FROM plugins.webhook_delivery \
         WHERE plugin_id = $1 AND id = $2{suffix}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(plugin_id)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
}

/// A page of a plugin's deliveries, newest first, optionally of one status. `after` is the
/// `(created_at, id)` of the last row of the previous page.
pub(crate) async fn list_deliveries(
    tx: &mut Tx,
    plugin_id: &str,
    status: Option<&str>,
    after: Option<(Timestamp, Uuid)>,
    limit: i64,
) -> Result<Vec<DeliveryRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {DELIVERY_COLUMNS} FROM plugins.webhook_delivery \
         WHERE plugin_id = $1 AND ($2::text IS NULL OR status = $2) \
         AND ($3::timestamptz IS NULL OR (created_at, id) < ($3, $4)) \
         ORDER BY created_at DESC, id DESC LIMIT $5"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(plugin_id)
        .bind(status)
        .bind(after.map(|a| a.0))
        .bind(after.map(|a| a.1))
        .bind(limit)
        .fetch_all(&mut **tx)
        .await
}

/// Deliveries that are due (`pending` or `retrying` with `next_attempt_at <= now`), oldest due
/// first.
pub(crate) async fn due_deliveries(
    tx: &mut Tx,
    now: Timestamp,
    limit: i64,
) -> Result<Vec<DeliveryRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {DELIVERY_COLUMNS} FROM plugins.webhook_delivery \
         WHERE status IN ('pending', 'retrying') AND next_attempt_at <= $1 \
         ORDER BY next_attempt_at, id LIMIT $2"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(now)
        .bind(limit)
        .fetch_all(&mut **tx)
        .await
}

/// The result of one delivery attempt.
pub(crate) struct Attempt<'a> {
    /// The new status: `delivered`, `retrying`, `dead`, `cancelled` or `cancelled_unauthorized`.
    pub status: &'a str,
    /// The HTTP status the plugin answered, if it answered.
    pub http_status: Option<i64>,
    /// A short error text (never a body); it is cut to [`MAX_ERROR_CHARS`].
    pub error: Option<&'a str>,
    /// When to try again (`retrying` only).
    pub next_attempt_at: Option<Timestamp>,
}

/// Records one attempt on a delivery that is still open: counts it, stores the outcome and, for a
/// settled status, stamps `settled_at`. A delivery that is already settled is left alone and
/// `None` is returned, so a late worker cannot overwrite a cancellation.
pub(crate) async fn record_attempt(
    tx: &mut Tx,
    plugin_id: &str,
    id: Uuid,
    a: &Attempt<'_>,
    now: Timestamp,
) -> Result<Option<DeliveryRow>, sqlx::Error> {
    let sql = format!(
        "UPDATE plugins.webhook_delivery SET status = $3, attempts = attempts + 1, \
         last_status = $4, last_error = $5, next_attempt_at = $6, updated_at = $8, \
         settled_at = CASE WHEN $3 = ANY($7) THEN $8 ELSE NULL END \
         WHERE plugin_id = $1 AND id = $2 AND status IN ('pending', 'retrying') \
         RETURNING {DELIVERY_COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(plugin_id)
        .bind(id)
        .bind(a.status)
        .bind(a.http_status)
        .bind(a.error.map(truncate_error))
        .bind(a.next_attempt_at)
        .bind(&SETTLED[..])
        .bind(now)
        .fetch_optional(&mut **tx)
        .await
}

/// Cancels every open (`pending` or `retrying`) delivery of a plugin with `status`
/// (`cancelled` or `cancelled_unauthorized`) and returns how many rows changed. Attempts are not
/// counted: nothing was sent.
pub(crate) async fn cancel_open_deliveries(
    tx: &mut Tx,
    plugin_id: &str,
    status: &str,
    now: Timestamp,
) -> Result<u64, sqlx::Error> {
    let r = sqlx::query(
        "UPDATE plugins.webhook_delivery SET status = $2, next_attempt_at = NULL, \
         updated_at = $3, settled_at = $3 \
         WHERE plugin_id = $1 AND status IN ('pending', 'retrying')",
    )
    .bind(plugin_id)
    .bind(status)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(r.rows_affected())
}

/// Puts a `dead` delivery back in the queue (`pending`, due at `due`, attempts reset, a fresh 24-hour
/// window from `now`, bound to the plugin's current `generation`). Any other status returns `None`.
pub(crate) async fn requeue_dead(
    tx: &mut Tx,
    plugin_id: &str,
    id: Uuid,
    due: Timestamp,
    generation: i64,
    now: Timestamp,
) -> Result<Option<DeliveryRow>, sqlx::Error> {
    let sql = format!(
        "UPDATE plugins.webhook_delivery SET status = 'pending', attempts = 0, \
         next_attempt_at = $3, settled_at = NULL, updated_at = $4, created_at = $4, generation = $5 \
         WHERE plugin_id = $1 AND id = $2 AND status = 'dead' RETURNING {DELIVERY_COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(plugin_id)
        .bind(id)
        .bind(due)
        .bind(now)
        .bind(generation)
        .fetch_optional(&mut **tx)
        .await
}

/// The retention sweep (ADR-0006): deletes deliveries that settled before `cutoff` and returns
/// how many.
pub(crate) async fn delete_settled_before(
    tx: &mut Tx,
    cutoff: Timestamp,
) -> Result<u64, sqlx::Error> {
    let r = sqlx::query(
        "DELETE FROM plugins.webhook_delivery WHERE settled_at IS NOT NULL AND settled_at < $1",
    )
    .bind(cutoff)
    .execute(&mut **tx)
    .await?;
    Ok(r.rows_affected())
}

// plugin_data -----------------------------------------------------------------------------------

/// A `plugins.plugin_data` row.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct DataRow {
    pub plugin_id: String,
    pub project_id: Uuid,
    pub collection: String,
    pub key: String,
    pub doc: serde_json::Value,
    pub version: i64,
    pub subject_user_id: Option<Uuid>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

const DATA_COLUMNS: &str = "plugin_id, project_id, collection, key, doc, version, \
    subject_user_id, created_at, updated_at";

/// The address of one document. All four parts are always used in the `WHERE`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DataAddr<'a> {
    pub plugin_id: &'a str,
    pub project_id: Uuid,
    pub collection: &'a str,
    pub key: &'a str,
}

/// The outcome of [`data_put`].
#[derive(Debug)]
pub(crate) enum DataPut {
    /// The document was created (version 1).
    Created(DataRow),
    /// The document was replaced (version + 1).
    Updated(DataRow),
    /// `expected_version` was given and the stored version differs; carries the stored one.
    Conflict(i64),
    /// `expected_version` was given and there is no document.
    Missing,
    /// Creating would exceed [`MAX_DOCS_PER_PLUGIN_PROJECT`].
    LimitReached,
}

/// One document.
pub(crate) async fn data_get(
    tx: &mut Tx,
    a: &DataAddr<'_>,
) -> Result<Option<DataRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {DATA_COLUMNS} FROM plugins.plugin_data \
         WHERE plugin_id = $1 AND project_id = $2 AND collection = $3 AND key = $4"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(a.plugin_id)
        .bind(a.project_id)
        .bind(a.collection)
        .bind(a.key)
        .fetch_optional(&mut **tx)
        .await
}

/// Writes a document. With `expected_version`, the write is optimistic (`If-Match`): it needs a
/// stored document at exactly that version. Without it, the document is created or replaced.
/// `subject_user_id` replaces the stored subject (a plugin that omits it clears it).
pub(crate) async fn data_put(
    tx: &mut Tx,
    a: &DataAddr<'_>,
    doc: &serde_json::Value,
    subject_user_id: Option<Uuid>,
    expected_version: Option<i64>,
    now: Timestamp,
) -> Result<DataPut, sqlx::Error> {
    if expected_version == Some(0) {
        return data_create_only(tx, a, doc, subject_user_id, now).await;
    }
    if let Some(expected) = expected_version {
        let sql = format!(
            "UPDATE plugins.plugin_data SET doc = $5, subject_user_id = $6, \
             version = version + 1, updated_at = $8 \
             WHERE plugin_id = $1 AND project_id = $2 AND collection = $3 AND key = $4 \
             AND version = $7 RETURNING {DATA_COLUMNS}"
        );
        let row: Option<DataRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(a.plugin_id)
            .bind(a.project_id)
            .bind(a.collection)
            .bind(a.key)
            .bind(doc)
            .bind(subject_user_id)
            .bind(expected)
            .bind(now)
            .fetch_optional(&mut **tx)
            .await?;
        if let Some(row) = row {
            return Ok(DataPut::Updated(row));
        }
        return Ok(match data_get(tx, a).await? {
            Some(current) => DataPut::Conflict(current.version),
            None => DataPut::Missing,
        });
    }
    // Serialize creators of one (plugin, project) so the count below cannot be overshot.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || '/' || $2::text, 0))")
        .bind(a.plugin_id)
        .bind(a.project_id)
        .execute(&mut **tx)
        .await?;
    if data_get(tx, a).await?.is_none() {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM plugins.plugin_data WHERE plugin_id = $1 AND project_id = $2",
        )
        .bind(a.plugin_id)
        .bind(a.project_id)
        .fetch_one(&mut **tx)
        .await?;
        if count >= MAX_DOCS_PER_PLUGIN_PROJECT {
            return Ok(DataPut::LimitReached);
        }
    }
    let sql = format!(
        "INSERT INTO plugins.plugin_data (plugin_id, project_id, collection, key, doc, \
         subject_user_id, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $7) \
         ON CONFLICT (plugin_id, project_id, collection, key) DO UPDATE SET doc = EXCLUDED.doc, \
         subject_user_id = EXCLUDED.subject_user_id, version = plugins.plugin_data.version + 1, \
         updated_at = EXCLUDED.updated_at RETURNING {DATA_COLUMNS}, (xmax = 0) AS inserted"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(a.plugin_id)
        .bind(a.project_id)
        .bind(a.collection)
        .bind(a.key)
        .bind(doc)
        .bind(subject_user_id)
        .bind(now)
        .fetch_one(&mut **tx)
        .await?;
    let inserted: bool = sqlx::Row::try_get(&row, "inserted")?;
    let data = DataRow::from_row(&row)?;
    Ok(if inserted {
        DataPut::Created(data)
    } else {
        DataPut::Updated(data)
    })
}

/// Creates a document only when none exists; otherwise reports the stored version.
async fn data_create_only(
    tx: &mut Tx,
    a: &DataAddr<'_>,
    doc: &serde_json::Value,
    subject_user_id: Option<Uuid>,
    now: Timestamp,
) -> Result<DataPut, sqlx::Error> {
    // Serialize creators of one (plugin, project) so the count below cannot be overshot.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || '/' || $2::text, 0))")
        .bind(a.plugin_id)
        .bind(a.project_id)
        .execute(&mut **tx)
        .await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM plugins.plugin_data WHERE plugin_id = $1 AND project_id = $2",
    )
    .bind(a.plugin_id)
    .bind(a.project_id)
    .fetch_one(&mut **tx)
    .await?;
    if count >= MAX_DOCS_PER_PLUGIN_PROJECT && data_get(tx, a).await?.is_none() {
        return Ok(DataPut::LimitReached);
    }
    let sql = format!(
        "INSERT INTO plugins.plugin_data (plugin_id, project_id, collection, key, doc, \
         subject_user_id, created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $7) \
         ON CONFLICT (plugin_id, project_id, collection, key) DO NOTHING \
         RETURNING {DATA_COLUMNS}"
    );
    let row: Option<DataRow> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(a.plugin_id)
        .bind(a.project_id)
        .bind(a.collection)
        .bind(a.key)
        .bind(doc)
        .bind(subject_user_id)
        .bind(now)
        .fetch_optional(&mut **tx)
        .await?;
    if let Some(row) = row {
        return Ok(DataPut::Created(row));
    }
    Ok(match data_get(tx, a).await? {
        Some(current) => DataPut::Conflict(current.version),
        None => DataPut::Missing,
    })
}

/// Deletes a document, optionally only at `expected_version`. Returns whether a row was deleted.
pub(crate) async fn data_delete(
    tx: &mut Tx,
    a: &DataAddr<'_>,
    expected_version: Option<i64>,
) -> Result<bool, sqlx::Error> {
    let r = sqlx::query(
        "DELETE FROM plugins.plugin_data \
         WHERE plugin_id = $1 AND project_id = $2 AND collection = $3 AND key = $4 \
         AND ($5::bigint IS NULL OR version = $5)",
    )
    .bind(a.plugin_id)
    .bind(a.project_id)
    .bind(a.collection)
    .bind(a.key)
    .bind(expected_version)
    .execute(&mut **tx)
    .await?;
    Ok(r.rows_affected() > 0)
}

/// A page of one collection in key order; `after` is the last key of the previous page.
pub(crate) async fn data_list(
    tx: &mut Tx,
    plugin_id: &str,
    project_id: Uuid,
    collection: &str,
    after: Option<&str>,
    limit: i64,
) -> Result<Vec<DataRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {DATA_COLUMNS} FROM plugins.plugin_data \
         WHERE plugin_id = $1 AND project_id = $2 AND collection = $3 \
         AND ($4::text IS NULL OR key > $4) ORDER BY key LIMIT $5"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(plugin_id)
        .bind(project_id)
        .bind(collection)
        .bind(after)
        .bind(limit)
        .fetch_all(&mut **tx)
        .await
}

/// Every document attached to a person, across plugins (C15 access).
pub(crate) async fn data_of_subject(
    tx: &mut Tx,
    subject_user_id: Uuid,
) -> Result<Vec<DataRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {DATA_COLUMNS} FROM plugins.plugin_data WHERE subject_user_id = $1 \
         ORDER BY plugin_id, project_id, collection, key"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(subject_user_id)
        .fetch_all(&mut **tx)
        .await
}

/// Deletes every document attached to a person and returns how many (C15 erasure).
pub(crate) async fn erase_subject(tx: &mut Tx, subject_user_id: Uuid) -> Result<u64, sqlx::Error> {
    let r = sqlx::query("DELETE FROM plugins.plugin_data WHERE subject_user_id = $1")
        .bind(subject_user_id)
        .execute(&mut **tx)
        .await?;
    Ok(r.rows_affected())
}

/// Deletes documents attached to a person that were last written before `cutoff` (C15 retention)
/// and returns how many. Documents with no subject are never expired here.
pub(crate) async fn expire_subject_data_before(
    tx: &mut Tx,
    cutoff: Timestamp,
) -> Result<u64, sqlx::Error> {
    let r = sqlx::query(
        "DELETE FROM plugins.plugin_data WHERE subject_user_id IS NOT NULL AND updated_at < $1",
    )
    .bind(cutoff)
    .execute(&mut **tx)
    .await?;
    Ok(r.rows_affected())
}

// Health ----------------------------------------------------------------------------------------

/// A `plugins.service_health` row.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct HealthRow {
    pub plugin_id: String,
    pub status: String,
    pub checked_at: Option<Timestamp>,
    pub last_error: Option<String>,
    pub consecutive_failures: i64,
    pub tools_refreshed_at: Option<Timestamp>,
    pub warnings: serde_json::Value,
}

const HEALTH_COLUMNS: &str = "plugin_id, status, checked_at, last_error, consecutive_failures, \
    tools_refreshed_at, warnings";

/// The last health row of a plugin.
pub(crate) async fn health(tx: &mut Tx, plugin_id: &str) -> Result<Option<HealthRow>, sqlx::Error> {
    let sql = format!("SELECT {HEALTH_COLUMNS} FROM plugins.service_health WHERE plugin_id = $1");
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(plugin_id)
        .fetch_optional(&mut **tx)
        .await
}

/// Records a health check at `now`: `healthy` resets the failure count, `unhealthy` adds one and
/// keeps the (cut) error text.
pub(crate) async fn record_health(
    tx: &mut Tx,
    plugin_id: &str,
    healthy: bool,
    error: Option<&str>,
    now: Timestamp,
) -> Result<HealthRow, sqlx::Error> {
    let sql = format!(
        "INSERT INTO plugins.service_health (plugin_id, status, checked_at, last_error, \
         consecutive_failures) VALUES ($1, CASE WHEN $2 THEN 'healthy' ELSE 'unhealthy' END, $3, \
         $4, CASE WHEN $2 THEN 0 ELSE 1 END) \
         ON CONFLICT (plugin_id) DO UPDATE SET status = EXCLUDED.status, \
         checked_at = EXCLUDED.checked_at, last_error = EXCLUDED.last_error, \
         consecutive_failures = CASE WHEN $2 THEN 0 \
             ELSE plugins.service_health.consecutive_failures + 1 END \
         RETURNING {HEALTH_COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(plugin_id)
        .bind(healthy)
        .bind(now)
        .bind(if healthy {
            None
        } else {
            error.map(truncate_error)
        })
        .fetch_one(&mut **tx)
        .await
}

/// Records a tool refresh at `now` with its warnings (tools the plugin returned that the admin
/// did not approve, invalid schemas), keeping the health fields.
pub(crate) async fn record_tool_refresh(
    tx: &mut Tx,
    plugin_id: &str,
    warnings: &serde_json::Value,
    now: Timestamp,
) -> Result<HealthRow, sqlx::Error> {
    let sql = format!(
        "INSERT INTO plugins.service_health (plugin_id, tools_refreshed_at, warnings) \
         VALUES ($1, $2, $3) ON CONFLICT (plugin_id) DO UPDATE SET \
         tools_refreshed_at = EXCLUDED.tools_refreshed_at, warnings = EXCLUDED.warnings \
         RETURNING {HEALTH_COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(plugin_id)
        .bind(now)
        .bind(warnings)
        .fetch_one(&mut **tx)
        .await
}

// Tools -----------------------------------------------------------------------------------------

/// A `plugins.service_tool` row.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct ToolRow {
    pub plugin_id: String,
    pub name: String,
    pub remote_name: String,
    pub title: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

const TOOL_COLUMNS: &str = "plugin_id, name, remote_name, title, description, input_schema";

/// What one refresh stores for one tool.
#[derive(Debug, Clone)]
pub(crate) struct ToolWrite<'a> {
    pub name: &'a str,
    pub remote_name: &'a str,
    pub title: &'a str,
    pub description: &'a str,
    pub input_schema: &'a serde_json::Value,
}

/// Replaces the stored tools of a plugin with `tools` (a refresh keeps exactly what it found).
pub(crate) async fn replace_tools(
    tx: &mut Tx,
    plugin_id: &str,
    tools: &[ToolWrite<'_>],
    now: Timestamp,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM plugins.service_tool WHERE plugin_id = $1")
        .bind(plugin_id)
        .execute(&mut **tx)
        .await?;
    for t in tools {
        sqlx::query(
            "INSERT INTO plugins.service_tool (plugin_id, name, remote_name, title, \
             description, input_schema, refreshed_at) VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(plugin_id)
        .bind(t.name)
        .bind(t.remote_name)
        .bind(t.title)
        .bind(t.description)
        .bind(t.input_schema)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// The stored tools of every plugin, by plugin and name.
pub(crate) async fn all_tools(tx: &mut Tx) -> Result<Vec<ToolRow>, sqlx::Error> {
    let sql = format!("SELECT {TOOL_COLUMNS} FROM plugins.service_tool ORDER BY plugin_id, name");
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_all(&mut **tx)
        .await
}

/// The names of the stored tools of one plugin, in name order.
pub(crate) async fn tool_names(tx: &mut Tx, plugin_id: &str) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT name FROM plugins.service_tool WHERE plugin_id = $1 ORDER BY name")
        .bind(plugin_id)
        .fetch_all(&mut **tx)
        .await
}

/// One stored tool.
pub(crate) async fn tool(
    tx: &mut Tx,
    plugin_id: &str,
    name: &str,
) -> Result<Option<ToolRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {TOOL_COLUMNS} FROM plugins.service_tool WHERE plugin_id = $1 AND name = $2"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(plugin_id)
        .bind(name)
        .fetch_optional(&mut **tx)
        .await
}

// Call ledger -----------------------------------------------------------------------------------

/// A `plugins.service_call_ledger` row.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct LedgerRow {
    pub fenced_through: i64,
    pub status: String,
    pub claimed_at: Option<Timestamp>,
    pub result: Option<serde_json::Value>,
}

/// Inserts the ledger row if absent, locks it and returns it.
pub(crate) async fn ledger_lock(
    tx: &mut Tx,
    proposal_id: Uuid,
    operation: &str,
) -> Result<LedgerRow, sqlx::Error> {
    sqlx::query(
        "INSERT INTO plugins.service_call_ledger (proposal_id, operation) VALUES ($1, $2) \
         ON CONFLICT DO NOTHING",
    )
    .bind(proposal_id)
    .bind(operation)
    .execute(&mut **tx)
    .await?;
    sqlx::query_as(
        "SELECT fenced_through, status, claimed_at, result FROM plugins.service_call_ledger \
         WHERE proposal_id = $1 AND operation = $2 FOR UPDATE",
    )
    .bind(proposal_id)
    .bind(operation)
    .fetch_one(&mut **tx)
    .await
}

/// Marks the call claimed (about to be sent) at `now`.
pub(crate) async fn ledger_claim(
    tx: &mut Tx,
    proposal_id: Uuid,
    operation: &str,
    plugin_id: &str,
    classes: &[String],
    now: Timestamp,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE plugins.service_call_ledger SET status = 'claimed', plugin_id = $3, \
         claimed_at = $4, data_classes = $5 WHERE proposal_id = $1 AND operation = $2",
    )
    .bind(proposal_id)
    .bind(operation)
    .bind(plugin_id)
    .bind(now)
    .bind(classes)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Sets the status of a ledger row, with the result when the call is done.
pub(crate) async fn ledger_settle(
    tx: &mut Tx,
    proposal_id: Uuid,
    operation: &str,
    status: &str,
    result: Option<&serde_json::Value>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE plugins.service_call_ledger SET status = $3, result = COALESCE($4, result), \
         settled_at = CASE WHEN $3 IN ('done', 'failed', 'unknown') THEN now() ELSE settled_at END \
         WHERE proposal_id = $1 AND operation = $2",
    )
    .bind(proposal_id)
    .bind(operation)
    .bind(status)
    .bind(result)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Redacts the result of classed `done` rows settled before `cutoff` (falling back to the creation
/// time): `result` keeps the ids and times the shell needs and loses the plugin and tool names.
/// A row is never deleted and its status and fence never change, so a replayed approval still
/// finds its recorded result and no external write is repeated (PL8-3 D2).
pub(crate) async fn ledger_redact_before(
    tx: &mut Tx,
    cutoff: Timestamp,
    held: &[Uuid],
) -> Result<u64, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE plugins.service_call_ledger SET result_redacted = true, \
         result = jsonb_build_object('version', result->'version', \
             'created_ref', result->'created_ref', 'created_id', result->'created_id', \
             'at', result->'at', 'inverse', '{}'::jsonb) \
         WHERE status = 'done' AND result IS NOT NULL AND NOT result_redacted \
           AND cardinality(data_classes) > 0 AND COALESCE(settled_at, created_at) < $1 \
           AND NOT (proposal_id = ANY($2))",
    )
    .bind(cutoff)
    .bind(held)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected())
}

/// Raises the fence through `through`; never lowers it.
pub(crate) async fn ledger_fence(
    tx: &mut Tx,
    proposal_id: Uuid,
    operation: &str,
    through: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE plugins.service_call_ledger SET fenced_through = GREATEST(fenced_through, $3) \
         WHERE proposal_id = $1 AND operation = $2",
    )
    .bind(proposal_id)
    .bind(operation)
    .bind(through)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

// Purge -----------------------------------------------------------------------------------------

/// Rows deleted by [`purge_plugin_rows`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Purged {
    pub data: u64,
    pub deliveries: u64,
    pub credentials: u64,
    pub health: u64,
    /// Stored tools and call ledger rows.
    pub tools: u64,
}

/// Deletes everything the service tier stores for a plugin: documents, deliveries, credential
/// links and health. The caller revokes the service accounts first.
pub(crate) async fn purge_plugin_rows(tx: &mut Tx, plugin_id: &str) -> Result<Purged, sqlx::Error> {
    async fn delete(tx: &mut Tx, table: &str, plugin_id: &str) -> Result<u64, sqlx::Error> {
        let sql = format!("DELETE FROM plugins.{table} WHERE plugin_id = $1");
        Ok(sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(plugin_id)
            .execute(&mut **tx)
            .await?
            .rows_affected())
    }
    Ok(Purged {
        data: delete(tx, "plugin_data", plugin_id).await?,
        deliveries: delete(tx, "webhook_delivery", plugin_id).await?,
        credentials: delete(tx, "service_credential", plugin_id).await?,
        health: delete(tx, "service_health", plugin_id).await?,
        tools: delete(tx, "service_tool", plugin_id).await?
            + delete(tx, "service_call_ledger", plugin_id).await?,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use wrapt_core::time::{Clock as _, ManualClock};
    use wrapt_testkit::{TestDb, manual_clock, system_ctx};

    const SVC: &str = "acme-sync";
    const OTHER: &str = "acme-other";

    struct W {
        t: TestDb,
        clock: Arc<ManualClock>,
    }

    impl W {
        async fn new() -> Self {
            let t = TestDb::new().await.unwrap();
            for id in [SVC, OTHER] {
                sqlx::query(
                    "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version) \
                     VALUES ($1, 'first-party', 'service', 'connector', '1.0.0')",
                )
                .bind(id)
                .execute(t.admin())
                .await
                .unwrap();
            }
            Self {
                t,
                clock: manual_clock(),
            }
        }
        async fn tx(&self) -> Tx {
            Tx::begin(self.t.db(), crate::SCHEMA, &system_ctx(self.clock.clone()))
                .await
                .unwrap()
        }
        fn now(&self) -> Timestamp {
            self.clock.now()
        }
        fn later(&self, secs: i64) -> Timestamp {
            Timestamp::from_microsecond(self.now().as_microsecond() + secs * 1_000_000).unwrap()
        }
    }

    async fn put(
        w: &W,
        tx: &mut Tx,
        a: &DataAddr<'_>,
        doc: &serde_json::Value,
        subject: Option<Uuid>,
        expected: Option<i64>,
    ) -> Result<DataPut, sqlx::Error> {
        data_put(tx, a, doc, subject, expected, w.now()).await
    }

    async fn attempt(
        w: &W,
        tx: &mut Tx,
        plugin: &str,
        id: Uuid,
        a: &Attempt<'_>,
    ) -> Result<Option<DeliveryRow>, sqlx::Error> {
        record_attempt(tx, plugin, id, a, w.now()).await
    }

    async fn bump(w: &W, tx: &mut Tx, plugin: &str) -> Result<i64, sqlx::Error> {
        bump_generation(tx, plugin, w.now()).await
    }

    async fn revoke(w: &W, tx: &mut Tx, plugin: &str) -> Result<Vec<Uuid>, sqlx::Error> {
        revoke_credentials(tx, plugin, w.now()).await
    }

    async fn cancel(w: &W, tx: &mut Tx, plugin: &str, status: &str) -> Result<u64, sqlx::Error> {
        cancel_open_deliveries(tx, plugin, status, w.now()).await
    }

    async fn requeue(
        w: &W,
        tx: &mut Tx,
        plugin: &str,
        id: Uuid,
        due: Timestamp,
    ) -> Result<Option<DeliveryRow>, sqlx::Error> {
        requeue_dead(tx, plugin, id, due, 0, w.now()).await
    }

    fn addr<'a>(plugin_id: &'a str, project_id: Uuid, key: &'a str) -> DataAddr<'a> {
        DataAddr {
            plugin_id,
            project_id,
            collection: "state",
            key,
        }
    }

    #[tokio::test]
    async fn generation_starts_at_zero_and_only_grows() {
        let w = W::new().await;
        let mut tx = w.tx().await;
        assert_eq!(generation(&mut tx, SVC).await.unwrap(), Some(0));
        assert_eq!(bump(&w, &mut tx, SVC).await.unwrap(), 1);
        assert_eq!(bump(&w, &mut tx, SVC).await.unwrap(), 2);
        assert_eq!(generation(&mut tx, OTHER).await.unwrap(), Some(0));
        assert_eq!(generation(&mut tx, "nope").await.unwrap(), None);
    }

    #[tokio::test]
    async fn one_live_credential_per_plugin_and_revoke_frees_the_slot() {
        let w = W::new().await;
        let mut tx = w.tx().await;
        let acct = Uuid::now_v7();
        let write = |account, prefix| CredentialWrite {
            service_account_id: account,
            plugin_id: SVC,
            token_prefix: prefix,
            signing_secret_ref: Some("plugins/acme-sync/signing"),
            generation: 0,
            created_by: None,
            project_ids: &[],
        };
        let row = insert_credential(&mut tx, &write(acct, "wpl_abc123"))
            .await
            .unwrap();
        assert_eq!(row.plugin_id, SVC);
        assert!(row.revoked_at.is_none());
        assert_eq!(
            credential_by_prefix(&mut tx, "wpl_abc123")
                .await
                .unwrap()
                .unwrap()
                .service_account_id,
            acct
        );
        assert_eq!(
            credential_of_account(&mut tx, acct)
                .await
                .unwrap()
                .unwrap()
                .plugin_id,
            SVC
        );
        assert_eq!(
            live_credential(&mut tx, SVC)
                .await
                .unwrap()
                .unwrap()
                .service_account_id,
            acct
        );
        // A second live credential is refused (savepoint: the failure aborts the transaction).
        let second = Uuid::now_v7();
        sqlx::query("SAVEPOINT s").execute(&mut *tx).await.unwrap();
        let err = insert_credential(&mut tx, &write(second, "wpl_def456"))
            .await
            .unwrap_err();
        assert_eq!(err.as_database_error().unwrap().code().unwrap(), "23505");
        sqlx::query("ROLLBACK TO SAVEPOINT s")
            .execute(&mut *tx)
            .await
            .unwrap();
        // The same prefix is refused too.
        assert_eq!(revoke(&w, &mut tx, SVC).await.unwrap(), vec![acct]);
        assert!(live_credential(&mut tx, SVC).await.unwrap().is_none());
        assert!(revoke(&w, &mut tx, SVC).await.unwrap().is_empty());
        insert_credential(&mut tx, &write(second, "wpl_def456"))
            .await
            .unwrap();
        // The revoked row stays for audit.
        assert!(
            credential_of_account(&mut tx, acct)
                .await
                .unwrap()
                .unwrap()
                .revoked_at
                .is_some()
        );
    }

    fn dw<'a>(w: &W, plugin: &'a str, event: Uuid) -> DeliveryWrite<'a> {
        DeliveryWrite {
            id: Uuid::now_v7(),
            plugin_id: plugin,
            event_id: event,
            event_type: "notes.page.updated",
            event_feed_seq: 1,
            generation: 0,
            next_attempt_at: w.now(),
            created_at: w.now(),
        }
    }

    #[tokio::test]
    async fn enqueue_is_idempotent_per_plugin_and_event() {
        let w = W::new().await;
        let mut tx = w.tx().await;
        let event = Uuid::now_v7();
        let first = enqueue_delivery(&mut tx, &dw(&w, SVC, event))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((first.status.as_str(), first.attempts), ("pending", 0));
        assert!(
            enqueue_delivery(&mut tx, &dw(&w, SVC, event))
                .await
                .unwrap()
                .is_none()
        );
        // The same event for another plugin is its own delivery.
        assert!(
            enqueue_delivery(&mut tx, &dw(&w, OTHER, event))
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn attempts_retry_then_die_and_a_settled_row_is_not_touched_again() {
        let w = W::new().await;
        let mut tx = w.tx().await;
        let d = enqueue_delivery(&mut tx, &dw(&w, SVC, Uuid::now_v7()))
            .await
            .unwrap()
            .unwrap();
        let due = due_deliveries(&mut tx, w.now(), 10).await.unwrap();
        assert_eq!(due.len(), 1);
        let retry = attempt(
            &w,
            &mut tx,
            SVC,
            d.id,
            &Attempt {
                status: "retrying",
                http_status: Some(500),
                error: Some("server error"),
                next_attempt_at: Some(w.later(60)),
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!((retry.status.as_str(), retry.attempts), ("retrying", 1));
        assert_eq!(retry.last_status, Some(500));
        assert!(retry.settled_at.is_none());
        assert!(
            due_deliveries(&mut tx, w.now(), 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            due_deliveries(&mut tx, w.later(61), 10)
                .await
                .unwrap()
                .len(),
            1
        );
        let long = "x".repeat(5000);
        let dead = attempt(
            &w,
            &mut tx,
            SVC,
            d.id,
            &Attempt {
                status: "dead",
                http_status: Some(400),
                error: Some(&long),
                next_attempt_at: None,
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!((dead.status.as_str(), dead.attempts), ("dead", 2));
        assert_eq!(dead.last_error.unwrap().chars().count(), MAX_ERROR_CHARS);
        assert!(dead.settled_at.is_some() && dead.next_attempt_at.is_none());
        // A late worker cannot overwrite a settled delivery.
        assert!(
            attempt(
                &w,
                &mut tx,
                SVC,
                d.id,
                &Attempt {
                    status: "delivered",
                    http_status: Some(200),
                    error: None,
                    next_attempt_at: None,
                },
            )
            .await
            .unwrap()
            .is_none()
        );
        // Another plugin's id does not reach the row.
        assert!(
            delivery(&mut tx, OTHER, d.id, false)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            delivery(&mut tx, SVC, d.id, true)
                .await
                .unwrap()
                .unwrap()
                .status,
            "dead"
        );
    }

    #[tokio::test]
    async fn dead_letters_list_filter_and_requeue() {
        let w = W::new().await;
        let mut tx = w.tx().await;
        let mut ids = Vec::new();
        for i in 0..3 {
            let mut write = dw(&w, SVC, Uuid::now_v7());
            write.next_attempt_at = w.later(i);
            let d = enqueue_delivery(&mut tx, &write).await.unwrap().unwrap();
            ids.push(d.id);
        }
        for id in &ids[..2] {
            attempt(
                &w,
                &mut tx,
                SVC,
                *id,
                &Attempt {
                    status: "dead",
                    http_status: Some(400),
                    error: None,
                    next_attempt_at: None,
                },
            )
            .await
            .unwrap()
            .unwrap();
        }
        let dead = list_deliveries(&mut tx, SVC, Some("dead"), None, 10)
            .await
            .unwrap();
        assert_eq!(dead.len(), 2);
        assert_eq!(
            list_deliveries(&mut tx, SVC, None, None, 10)
                .await
                .unwrap()
                .len(),
            3
        );
        assert!(
            list_deliveries(&mut tx, OTHER, None, None, 10)
                .await
                .unwrap()
                .is_empty()
        );
        // Cursor pagination covers every row once.
        let p1 = list_deliveries(&mut tx, SVC, None, None, 2).await.unwrap();
        let last = p1.last().unwrap();
        let p2 = list_deliveries(&mut tx, SVC, None, Some((last.created_at, last.id)), 2)
            .await
            .unwrap();
        let mut seen: Vec<Uuid> = p1.iter().chain(&p2).map(|d| d.id).collect();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 3);
        // Only dead rows can be requeued.
        let again = requeue(&w, &mut tx, SVC, dead[0].id, w.later(5))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((again.status.as_str(), again.attempts), ("pending", 0));
        assert!(again.settled_at.is_none());
        assert!(
            requeue(&w, &mut tx, SVC, ids[2], w.later(5))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            requeue(&w, &mut tx, OTHER, dead[1].id, w.later(5))
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn cancel_stops_open_rows_only_and_retention_sweeps_settled_rows() {
        let w = W::new().await;
        let mut tx = w.tx().await;
        let open = enqueue_delivery(&mut tx, &dw(&w, SVC, Uuid::now_v7()))
            .await
            .unwrap()
            .unwrap();
        let done = enqueue_delivery(&mut tx, &dw(&w, SVC, Uuid::now_v7()))
            .await
            .unwrap()
            .unwrap();
        let other = enqueue_delivery(&mut tx, &dw(&w, OTHER, Uuid::now_v7()))
            .await
            .unwrap()
            .unwrap();
        attempt(
            &w,
            &mut tx,
            SVC,
            done.id,
            &Attempt {
                status: "delivered",
                http_status: Some(204),
                error: None,
                next_attempt_at: None,
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            cancel(&w, &mut tx, SVC, "cancelled_unauthorized")
                .await
                .unwrap(),
            1
        );
        let o = delivery(&mut tx, SVC, open.id, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(o.status, "cancelled_unauthorized");
        assert_eq!(o.attempts, 0);
        assert!(o.settled_at.is_some() && o.next_attempt_at.is_none());
        assert_eq!(
            delivery(&mut tx, SVC, done.id, false)
                .await
                .unwrap()
                .unwrap()
                .status,
            "delivered"
        );
        assert_eq!(
            delivery(&mut tx, OTHER, other.id, false)
                .await
                .unwrap()
                .unwrap()
                .status,
            "pending"
        );
        // 30 day retention: nothing is old yet; settled rows go once the cutoff passes them.
        assert_eq!(
            delete_settled_before(&mut tx, w.later(-30 * 86_400))
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            delete_settled_before(&mut tx, w.later(30 * 86_400))
                .await
                .unwrap(),
            2
        );
        // The open row of the other plugin is never swept.
        assert!(
            delivery(&mut tx, OTHER, other.id, false)
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn data_round_trip_with_optimistic_versions() {
        let w = W::new().await;
        let mut tx = w.tx().await;
        let p = Uuid::now_v7();
        let a = addr(SVC, p, "k1");
        assert!(data_get(&mut tx, &a).await.unwrap().is_none());
        let DataPut::Created(row) = put(&w, &mut tx, &a, &serde_json::json!({"n": 1}), None, None)
            .await
            .unwrap()
        else {
            panic!("created")
        };
        assert_eq!(row.version, 1);
        let DataPut::Updated(row) =
            put(&w, &mut tx, &a, &serde_json::json!({"n": 2}), None, Some(1))
                .await
                .unwrap()
        else {
            panic!("updated")
        };
        assert_eq!((row.version, row.doc["n"].as_i64()), (2, Some(2)));
        assert!(matches!(
            put(&w, &mut tx, &a, &serde_json::json!({}), None, Some(1))
                .await
                .unwrap(),
            DataPut::Conflict(2)
        ));
        assert!(matches!(
            put(
                &w,
                &mut tx,
                &addr(SVC, p, "nope"),
                &serde_json::json!({}),
                None,
                Some(1)
            )
            .await
            .unwrap(),
            DataPut::Missing
        ));
        // An unconditional write replaces and bumps the version.
        let DataPut::Updated(row) = put(&w, &mut tx, &a, &serde_json::json!({"n": 3}), None, None)
            .await
            .unwrap()
        else {
            panic!("replaced")
        };
        assert_eq!(row.version, 3);
        assert!(!data_delete(&mut tx, &a, Some(1)).await.unwrap());
        assert!(data_delete(&mut tx, &a, Some(3)).await.unwrap());
        assert!(!data_delete(&mut tx, &a, None).await.unwrap());
    }

    #[tokio::test]
    async fn data_is_isolated_by_plugin_project_and_collection() {
        let w = W::new().await;
        let mut tx = w.tx().await;
        let (p1, p2) = (Uuid::now_v7(), Uuid::now_v7());
        for (plugin, project, n) in [(SVC, p1, 1), (SVC, p2, 2), (OTHER, p1, 3)] {
            put(
                &w,
                &mut tx,
                &addr(plugin, project, "same"),
                &serde_json::json!({"n": n}),
                None,
                None,
            )
            .await
            .unwrap();
        }
        let n = |row: Option<DataRow>| row.map(|r| r.doc["n"].as_i64().unwrap());
        assert_eq!(
            n(data_get(&mut tx, &addr(SVC, p1, "same")).await.unwrap()),
            Some(1)
        );
        assert_eq!(
            n(data_get(&mut tx, &addr(SVC, p2, "same")).await.unwrap()),
            Some(2)
        );
        assert_eq!(
            n(data_get(&mut tx, &addr(OTHER, p1, "same")).await.unwrap()),
            Some(3)
        );
        assert_eq!(
            n(data_get(&mut tx, &addr(OTHER, p2, "same")).await.unwrap()),
            None
        );
        let wrong_collection = DataAddr {
            collection: "other",
            ..addr(SVC, p1, "same")
        };
        assert!(
            data_get(&mut tx, &wrong_collection)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            !data_delete(&mut tx, &addr(OTHER, p2, "same"), None)
                .await
                .unwrap()
        );
        assert_eq!(
            data_list(&mut tx, SVC, p1, "state", None, 10)
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            data_list(&mut tx, OTHER, p2, "state", None, 10)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn data_list_pages_in_key_order() {
        let w = W::new().await;
        let mut tx = w.tx().await;
        let p = Uuid::now_v7();
        for k in ["b", "a", "d", "c"] {
            put(
                &w,
                &mut tx,
                &addr(SVC, p, k),
                &serde_json::json!({}),
                None,
                None,
            )
            .await
            .unwrap();
        }
        let first = data_list(&mut tx, SVC, p, "state", None, 3).await.unwrap();
        assert_eq!(
            first.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        let rest = data_list(&mut tx, SVC, p, "state", Some("c"), 3)
            .await
            .unwrap();
        assert_eq!(
            rest.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
            ["d"]
        );
    }

    #[tokio::test]
    async fn data_limits_are_enforced_by_the_database() {
        let w = W::new().await;
        let mut tx = w.tx().await;
        let p = Uuid::now_v7();
        for (key, collection) in [("Bad", "state"), ("", "state"), ("ok", "Bad Collection")] {
            let a = DataAddr {
                plugin_id: SVC,
                project_id: p,
                collection,
                key,
            };
            sqlx::query("SAVEPOINT s").execute(&mut *tx).await.unwrap();
            let err = put(&w, &mut tx, &a, &serde_json::json!({}), None, None)
                .await
                .unwrap_err();
            assert_eq!(
                err.as_database_error().unwrap().code().unwrap(),
                "23514",
                "{key:?}"
            );
            sqlx::query("ROLLBACK TO SAVEPOINT s")
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        let big = serde_json::json!({"s": "x".repeat(262_144)});
        sqlx::query("SAVEPOINT s").execute(&mut *tx).await.unwrap();
        let err = put(&w, &mut tx, &addr(SVC, p, "big"), &big, None, None)
            .await
            .unwrap_err();
        assert_eq!(err.as_database_error().unwrap().code().unwrap(), "23514");
        sqlx::query("ROLLBACK TO SAVEPOINT s")
            .execute(&mut *tx)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn the_document_count_per_plugin_and_project_is_capped() {
        let w = W::new().await;
        let p = Uuid::now_v7();
        // Fill to the cap by SQL, then go through the repo for the next one.
        sqlx::query(
            "INSERT INTO plugins.plugin_data (plugin_id, project_id, collection, key, doc) \
             SELECT $1, $2, 'state', 'k' || g, '{}'::jsonb FROM generate_series(1, $3) g",
        )
        .bind(SVC)
        .bind(p)
        .bind(MAX_DOCS_PER_PLUGIN_PROJECT)
        .execute(w.t.admin())
        .await
        .unwrap();
        let mut tx = w.tx().await;
        assert!(matches!(
            put(
                &w,
                &mut tx,
                &addr(SVC, p, "extra"),
                &serde_json::json!({}),
                None,
                None
            )
            .await
            .unwrap(),
            DataPut::LimitReached
        ));
        // Replacing an existing document is still allowed, and so is another project.
        assert!(matches!(
            put(
                &w,
                &mut tx,
                &addr(SVC, p, "k1"),
                &serde_json::json!({"x": 1}),
                None,
                None
            )
            .await
            .unwrap(),
            DataPut::Updated(_)
        ));
        assert!(matches!(
            put(
                &w,
                &mut tx,
                &addr(SVC, Uuid::now_v7(), "extra"),
                &serde_json::json!({}),
                None,
                None
            )
            .await
            .unwrap(),
            DataPut::Created(_)
        ));
    }

    #[tokio::test]
    async fn subject_documents_export_erase_and_expire() {
        let w = W::new().await;
        let mut tx = w.tx().await;
        let (p, maya, tom) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        for (plugin, key, subject) in [
            (SVC, "a", Some(maya)),
            (OTHER, "b", Some(maya)),
            (SVC, "c", Some(tom)),
            (SVC, "d", None),
        ] {
            put(
                &w,
                &mut tx,
                &addr(plugin, p, key),
                &serde_json::json!({"k": key}),
                subject,
                None,
            )
            .await
            .unwrap();
        }
        let docs = data_of_subject(&mut tx, maya).await.unwrap();
        assert_eq!(
            docs.iter()
                .map(|d| (d.plugin_id.as_str(), d.key.as_str()))
                .collect::<Vec<_>>(),
            [(OTHER, "b"), (SVC, "a")]
        );
        // The plugin can clear the subject by writing without it.
        put(
            &w,
            &mut tx,
            &addr(SVC, p, "c"),
            &serde_json::json!({}),
            None,
            None,
        )
        .await
        .unwrap();
        assert!(data_of_subject(&mut tx, tom).await.unwrap().is_empty());
        assert_eq!(erase_subject(&mut tx, maya).await.unwrap(), 2);
        assert!(
            data_get(&mut tx, &addr(SVC, p, "a"))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            data_get(&mut tx, &addr(SVC, p, "d"))
                .await
                .unwrap()
                .is_some()
        );
        // Retention only touches documents with a subject.
        put(
            &w,
            &mut tx,
            &addr(SVC, p, "e"),
            &serde_json::json!({}),
            Some(tom),
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            expire_subject_data_before(&mut tx, w.later(-86_400))
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            expire_subject_data_before(&mut tx, w.later(86_400))
                .await
                .unwrap(),
            1
        );
        assert!(
            data_get(&mut tx, &addr(SVC, p, "d"))
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            data_get(&mut tx, &addr(SVC, p, "c"))
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn health_counts_failures_and_recovers() {
        let w = W::new().await;
        let mut tx = w.tx().await;
        assert!(health(&mut tx, SVC).await.unwrap().is_none());
        let h = record_health(&mut tx, SVC, false, Some("connection refused"), w.now())
            .await
            .unwrap();
        assert_eq!(
            (h.status.as_str(), h.consecutive_failures),
            ("unhealthy", 1)
        );
        let h = record_health(&mut tx, SVC, false, Some("timeout"), w.later(60))
            .await
            .unwrap();
        assert_eq!(h.consecutive_failures, 2);
        assert_eq!(h.last_error.as_deref(), Some("timeout"));
        let h = record_tool_refresh(
            &mut tx,
            SVC,
            &serde_json::json!(["ignored tool x"]),
            w.later(61),
        )
        .await
        .unwrap();
        assert_eq!(h.status, "unhealthy", "a refresh keeps the health fields");
        assert_eq!(h.warnings, serde_json::json!(["ignored tool x"]));
        let h = record_health(&mut tx, SVC, true, Some("ignored"), w.later(120))
            .await
            .unwrap();
        assert_eq!((h.status.as_str(), h.consecutive_failures), ("healthy", 0));
        assert!(h.last_error.is_none());
        assert_eq!(h.warnings, serde_json::json!(["ignored tool x"]));
        // A refresh before any check creates the row as unknown.
        let h = record_tool_refresh(&mut tx, OTHER, &serde_json::json!([]), w.now())
            .await
            .unwrap();
        assert_eq!(h.status, "unknown");
    }

    #[tokio::test]
    async fn purge_removes_only_the_plugins_rows() {
        let w = W::new().await;
        let mut tx = w.tx().await;
        let p = Uuid::now_v7();
        for plugin in [SVC, OTHER] {
            put(
                &w,
                &mut tx,
                &addr(plugin, p, "k"),
                &serde_json::json!({}),
                None,
                None,
            )
            .await
            .unwrap();
            enqueue_delivery(&mut tx, &dw(&w, plugin, Uuid::now_v7()))
                .await
                .unwrap();
            insert_credential(
                &mut tx,
                &CredentialWrite {
                    service_account_id: Uuid::now_v7(),
                    plugin_id: plugin,
                    token_prefix: &format!("wpl_{plugin}"),
                    signing_secret_ref: None,
                    generation: 0,
                    created_by: None,
                    project_ids: &[],
                },
            )
            .await
            .unwrap();
            record_health(&mut tx, plugin, true, None, w.now())
                .await
                .unwrap();
        }
        let purged = purge_plugin_rows(&mut tx, SVC).await.unwrap();
        assert_eq!(
            purged,
            Purged {
                data: 1,
                deliveries: 1,
                credentials: 1,
                health: 1,
                tools: 0
            }
        );
        assert!(
            data_get(&mut tx, &addr(SVC, p, "k"))
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            data_get(&mut tx, &addr(OTHER, p, "k"))
                .await
                .unwrap()
                .is_some()
        );
        assert!(live_credential(&mut tx, OTHER).await.unwrap().is_some());
        assert!(health(&mut tx, OTHER).await.unwrap().is_some());
        assert_eq!(
            purge_plugin_rows(&mut tx, SVC).await.unwrap(),
            Purged::default()
        );
    }
}

// Webhook runtime (PL8 T5) -----------------------------------------------------------------------

/// Takes a due delivery for one attempt: `pending` or `retrying`, due at `now`. The row's
/// `next_attempt_at` moves to `lease_until`, so a second worker (the sweep and the eager task
/// race) does not take it, and a worker that dies mid-attempt leaves it to be taken again after
/// the lease. Returns the row, or `None` when it is not due or someone else took it.
pub(crate) async fn claim_delivery(
    tx: &mut Tx,
    plugin_id: &str,
    id: Uuid,
    now: Timestamp,
    lease_until: Timestamp,
) -> Result<Option<DeliveryRow>, sqlx::Error> {
    let sql = format!(
        "UPDATE plugins.webhook_delivery SET next_attempt_at = $4, updated_at = $3 \
         WHERE plugin_id = $1 AND id = $2 AND status IN ('pending', 'retrying') \
         AND next_attempt_at <= $3 RETURNING {DELIVERY_COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(plugin_id)
        .bind(id)
        .bind(now)
        .bind(lease_until)
        .fetch_optional(&mut **tx)
        .await
}

/// Ends one open delivery with `status` (`cancelled` or `cancelled_unauthorized`) without
/// counting an attempt: nothing was sent.
pub(crate) async fn settle_delivery(
    tx: &mut Tx,
    plugin_id: &str,
    id: Uuid,
    status: &str,
    now: Timestamp,
) -> Result<bool, sqlx::Error> {
    let r = sqlx::query(
        "UPDATE plugins.webhook_delivery SET status = $3, next_attempt_at = NULL, \
         updated_at = $4, settled_at = $4 \
         WHERE plugin_id = $1 AND id = $2 AND status IN ('pending', 'retrying')",
    )
    .bind(plugin_id)
    .bind(id)
    .bind(status)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// The state of a plugin's webhook subscription.
#[derive(Debug, Clone, Copy, FromRow)]
pub(crate) struct SubscriptionRow {
    pub failing_since: Option<Timestamp>,
    pub disabled_at: Option<Timestamp>,
}

/// The subscription state of a plugin.
pub(crate) async fn subscription(
    tx: &mut Tx,
    plugin_id: &str,
) -> Result<Option<SubscriptionRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT webhooks_failing_since AS failing_since, webhooks_disabled_at AS disabled_at \
         FROM plugins.plugin WHERE id = $1",
    )
    .bind(plugin_id)
    .fetch_optional(&mut **tx)
    .await
}

/// A delivered attempt ends the run of failures.
pub(crate) async fn clear_failing(tx: &mut Tx, plugin_id: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE plugins.plugin SET webhooks_failing_since = NULL \
         WHERE id = $1 AND webhooks_failing_since IS NOT NULL",
    )
    .bind(plugin_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// A failed attempt starts a run of failures at `since` unless one is already running; returns
/// when the run began.
pub(crate) async fn mark_failing(
    tx: &mut Tx,
    plugin_id: &str,
    since: Timestamp,
) -> Result<Option<Timestamp>, sqlx::Error> {
    sqlx::query_scalar(
        "UPDATE plugins.plugin SET webhooks_failing_since = COALESCE(webhooks_failing_since, $2) \
         WHERE id = $1 RETURNING webhooks_failing_since",
    )
    .bind(plugin_id)
    .bind(since)
    .fetch_one(&mut **tx)
    .await
}

/// Turns the subscription off at `now` and ends the run of failures.
pub(crate) async fn disable_subscription(
    tx: &mut Tx,
    plugin_id: &str,
    now: Timestamp,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE plugins.plugin SET webhooks_disabled_at = $2, webhooks_failing_since = NULL \
         WHERE id = $1",
    )
    .bind(plugin_id)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Turns the subscription back on. Returns whether it was off.
pub(crate) async fn enable_subscription(tx: &mut Tx, plugin_id: &str) -> Result<bool, sqlx::Error> {
    let r = sqlx::query(
        "UPDATE plugins.plugin SET webhooks_disabled_at = NULL, webhooks_failing_since = NULL \
         WHERE id = $1 AND (webhooks_disabled_at IS NOT NULL OR webhooks_failing_since IS NOT NULL)",
    )
    .bind(plugin_id)
    .execute(&mut **tx)
    .await?;
    Ok(r.rows_affected() == 1)
}
