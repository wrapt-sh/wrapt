//! SQL of schema `files`. Runtime queries (the read statements are assembled around the graph's
//! visibility fragment). Every content read applies [`wrapt_graph::sql::push_readable`] to the
//! row's owner in the same statement; every write path locks the row it changes `FOR UPDATE` in
//! that statement.
//!
//! The ledger helpers ([`ledger_insert`], [`ledger_attempt`]) write exactly the rows the sweeper
//! (D12) consumes.

use sqlx::{FromRow, Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_core::principal::Principal;
use wrapt_db::Tx;
use wrapt_files_api::FilesError;
use wrapt_graph::sql::push_readable;

use crate::error;

/// A `files.object` row (the columns the service reads).
#[derive(Debug, Clone, FromRow)]
pub(crate) struct ObjectRow {
    pub id: Uuid,
    pub bucket: String,
    pub key: String,
    pub owner_ref: String,
    pub owner_id: Uuid,
    pub purpose: String,
    pub filename: String,
    #[allow(dead_code, reason = "read by the privacy stub")]
    pub data_class: Option<String>,
    pub content_type: String,
    pub size_bytes: Option<i64>,
    pub sha256: Option<Vec<u8>>,
    pub status: String,
    pub legal_hold: bool,
    pub created_by: Uuid,
    pub agent_ref: Option<String>,
    pub created_at: Timestamp,
    pub purge_claimed_at: Option<Timestamp>,
    /// `None` for a file that was never published.
    pub ready_at: Option<Timestamp>,
}

const OBJECT_COLUMNS: &str = "o.id, o.bucket, o.key, o.owner_ref, o.owner_id, o.purpose, \
     o.filename, o.data_class, o.content_type, o.size_bytes, o.sha256, o.status, o.legal_hold, \
     o.created_by, o.agent_ref, o.created_at, o.purge_claimed_at, o.ready_at";

/// A pending upload: its object row and its `files.upload` row.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct PendingRow {
    #[sqlx(flatten)]
    pub object: ObjectRow,
    pub mode: String,
    pub multipart_id: Option<String>,
    pub declared_size: i64,
    pub declared_sha256: Option<Vec<u8>>,
    pub declared_content_type: String,
    pub part_size: i64,
    pub part_count: i32,
    pub expires_at: Timestamp,
    #[allow(dead_code, reason = "read by the sweeper")]
    pub url_expires_at: Timestamp,
}

const UPLOAD_COLUMNS: &str = "u.mode, u.multipart_id, u.declared_size, u.declared_sha256, \
     u.declared_content_type, u.part_size, u.part_count, u.expires_at, u.url_expires_at";

fn graph(error: &wrapt_graph::GraphError) -> FilesError {
    error::internal(error)
}

/// What [`select_object`] filters on.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Filter<'a> {
    /// Only rows created by this user.
    pub creator: Option<Uuid>,
    /// Only rows in one of these states.
    pub statuses: Option<&'a [&'a str]>,
    /// `FOR UPDATE`.
    pub lock: bool,
}

/// The row `id` if the viewer can read its owner (same statement), with the filters.
pub(crate) async fn select_object(
    tx: &mut Tx,
    viewer: &Principal,
    id: Uuid,
    filter: Filter<'_>,
) -> Result<Option<ObjectRow>, FilesError> {
    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT {OBJECT_COLUMNS} FROM files.object o WHERE o.id = "
    ));
    qb.push_bind(id);
    // Media is served by its owning module, never by the files API.
    qb.push(" AND o.purpose <> 'media' AND ");
    push_readable(&mut qb, viewer, "o.owner_id").map_err(|e| graph(&e))?;
    if let Some(creator) = filter.creator {
        qb.push(" AND o.created_by = ").push_bind(creator);
    }
    if let Some(statuses) = filter.statuses {
        let owned: Vec<String> = statuses.iter().map(|s| (*s).to_owned()).collect();
        qb.push(" AND o.status = ANY(").push_bind(owned).push(")");
    }
    if filter.lock {
        qb.push(" FOR UPDATE OF o");
    }
    qb.build_query_as::<ObjectRow>()
        .fetch_optional(&mut **tx)
        .await
        .map_err(error::sql)
}

/// The row `id` in one of `statuses`, locked, whatever state its owner is in (active, archived,
/// deleted, merged, purged or erased) and without the viewer's graph predicate. For administrative
/// paths that have checked the caller's role themselves (the legal hold).
pub(crate) async fn select_object_admin(
    tx: &mut Tx,
    id: Uuid,
    statuses: &[&str],
) -> Result<Option<ObjectRow>, FilesError> {
    let owned: Vec<String> = statuses.iter().map(|s| (*s).to_owned()).collect();
    sqlx::query_as::<_, ObjectRow>(sqlx::AssertSqlSafe(format!(
        "SELECT {OBJECT_COLUMNS} FROM files.object o \
         WHERE o.id = $1 AND o.status = ANY($2) FOR UPDATE OF o"
    )))
    .bind(id)
    .bind(owned)
    .fetch_optional(&mut **tx)
    .await
    .map_err(error::sql)
}

/// The caller's own unexpired pending upload, with the owner readable (same statement).
pub(crate) async fn select_pending(
    tx: &mut Tx,
    viewer: &Principal,
    id: Uuid,
    creator: Uuid,
    now: Timestamp,
    lock: bool,
) -> Result<Option<PendingRow>, FilesError> {
    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT {OBJECT_COLUMNS}, {UPLOAD_COLUMNS} FROM files.object o \
         JOIN files.upload u ON u.object_id = o.id WHERE o.id = "
    ));
    qb.push_bind(id);
    qb.push(" AND o.status = 'pending' AND o.created_by = ")
        .push_bind(creator);
    qb.push(" AND u.expires_at > ").push_bind(now);
    qb.push(" AND ");
    push_readable(&mut qb, viewer, "o.owner_id").map_err(|e| graph(&e))?;
    if lock {
        qb.push(" FOR UPDATE OF o");
    }
    qb.build_query_as::<PendingRow>()
        .fetch_optional(&mut **tx)
        .await
        .map_err(error::sql)
}

/// The ready files of an owner the viewer can read, oldest first.
pub(crate) async fn list_ready(
    tx: &mut Tx,
    viewer: &Principal,
    owner_id: Uuid,
) -> Result<Vec<ObjectRow>, FilesError> {
    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT {OBJECT_COLUMNS} FROM files.object o WHERE o.owner_id = "
    ));
    qb.push_bind(owner_id);
    qb.push(" AND o.status = 'ready' AND o.purpose <> 'media' AND ");
    push_readable(&mut qb, viewer, "o.owner_id").map_err(|e| graph(&e))?;
    qb.push(" ORDER BY o.created_at, o.id");
    qb.build_query_as::<ObjectRow>()
        .fetch_all(&mut **tx)
        .await
        .map_err(error::sql)
}

/// A new `files.object` row in state `pending`.
pub(crate) struct NewObject<'a> {
    pub id: Uuid,
    pub bucket: &'a str,
    pub key: &'a str,
    pub owner_ref: &'a str,
    pub owner_id: Uuid,
    pub owner_prefix: &'a str,
    pub purpose: &'a str,
    pub filename: &'a str,
    pub data_class: Option<&'a str>,
    pub content_type: &'a str,
    pub created_by: Uuid,
    pub agent_ref: Option<&'a str>,
    pub now: Timestamp,
}

pub(crate) async fn insert_object(tx: &mut Tx, o: &NewObject<'_>) -> Result<(), FilesError> {
    sqlx::query(
        "INSERT INTO files.object (id, bucket, key, owner_ref, owner_id, owner_prefix, purpose, \
         filename, data_class, content_type, status, created_by, agent_ref, created_at, \
         updated_at) \
         VALUES ($1, $2, $3, $4, $5, $13, $6, $7, $8, $9, 'pending', $10, $11, $12, $12)",
    )
    .bind(o.id)
    .bind(o.bucket)
    .bind(o.key)
    .bind(o.owner_ref)
    .bind(o.owner_id)
    .bind(o.purpose)
    .bind(o.filename)
    .bind(o.data_class)
    .bind(o.content_type)
    .bind(o.created_by)
    .bind(o.agent_ref)
    .bind(o.now)
    .bind(o.owner_prefix)
    .execute(&mut **tx)
    .await
    .map_err(error::sql)?;
    Ok(())
}

/// A new `files.upload` row.
pub(crate) struct NewUpload<'a> {
    pub object_id: Uuid,
    pub mode: &'a str,
    pub declared_size: i64,
    pub declared_sha256: Option<&'a [u8]>,
    pub declared_content_type: &'a str,
    pub part_size: i64,
    pub part_count: i32,
    pub expires_at: Timestamp,
    pub url_expires_at: Timestamp,
}

pub(crate) async fn insert_upload(tx: &mut Tx, u: &NewUpload<'_>) -> Result<(), FilesError> {
    sqlx::query(
        "INSERT INTO files.upload (object_id, mode, declared_size, declared_sha256, \
         declared_content_type, part_size, part_count, expires_at, url_expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(u.object_id)
    .bind(u.mode)
    .bind(u.declared_size)
    .bind(u.declared_sha256)
    .bind(u.declared_content_type)
    .bind(u.part_size)
    .bind(u.part_count)
    .bind(u.expires_at)
    .bind(u.url_expires_at)
    .execute(&mut **tx)
    .await
    .map_err(error::sql)?;
    Ok(())
}

/// Records the store's multipart upload id; `false` when the upload row is gone (a purge ended
/// the upload while the store was creating it), so the caller must abort the new upload.
pub(crate) async fn set_multipart_id(
    tx: &mut Tx,
    object_id: Uuid,
    multipart_id: &str,
) -> Result<bool, FilesError> {
    let done = sqlx::query("UPDATE files.upload SET multipart_id = $2 WHERE object_id = $1")
        .bind(object_id)
        .bind(multipart_id)
        .execute(&mut **tx)
        .await
        .map_err(error::sql)?;
    Ok(done.rows_affected() == 1)
}

/// Raises `url_expires_at` to `expiry` (it never goes back: URLs issued earlier may live longer).
pub(crate) async fn raise_url_expiry(
    tx: &mut Tx,
    object_id: Uuid,
    expiry: Timestamp,
) -> Result<(), FilesError> {
    sqlx::query(
        "UPDATE files.upload SET url_expires_at = GREATEST(url_expires_at, $2) \
         WHERE object_id = $1",
    )
    .bind(object_id)
    .bind(expiry)
    .execute(&mut **tx)
    .await
    .map_err(error::sql)?;
    Ok(())
}

/// The expiry of the upload row, `None` when it no longer exists.
pub(crate) async fn upload_expires_at(
    tx: &mut Tx,
    object_id: Uuid,
) -> Result<Option<Timestamp>, FilesError> {
    sqlx::query_scalar("SELECT expires_at FROM files.upload WHERE object_id = $1")
        .bind(object_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(error::sql)
}

/// Deletes the upload row and returns its `url_expires_at` (`None` when there was none).
pub(crate) async fn delete_upload(
    tx: &mut Tx,
    object_id: Uuid,
) -> Result<Option<Timestamp>, FilesError> {
    sqlx::query_scalar("DELETE FROM files.upload WHERE object_id = $1 RETURNING url_expires_at")
        .bind(object_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(error::sql)
}

/// Tracks a completion attempt's key before anything is written to it.
pub(crate) async fn insert_attempt(
    tx: &mut Tx,
    attempt_id: Uuid,
    object_id: Uuid,
    bucket: &str,
    key: &str,
    started_at: Timestamp,
) -> Result<(), FilesError> {
    sqlx::query(
        "INSERT INTO files.attempt (id, object_id, bucket, key, started_at) \
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(attempt_id)
    .bind(object_id)
    .bind(bucket)
    .bind(key)
    .bind(started_at)
    .execute(&mut **tx)
    .await
    .map_err(error::sql)?;
    Ok(())
}

/// Deletes an attempt row (nothing was written to its key); `true` when it existed.
pub(crate) async fn delete_attempt(tx: &mut Tx, attempt_id: Uuid) -> Result<bool, FilesError> {
    let done = sqlx::query("DELETE FROM files.attempt WHERE id = $1")
        .bind(attempt_id)
        .execute(&mut **tx)
        .await
        .map_err(error::sql)?;
    Ok(done.rows_affected() == 1)
}

/// Why a key is in the ledger (`files.cleanup.reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    dead_code,
    reason = "the sweeper and the privacy stub write the other reasons"
)]
pub(crate) enum Reason {
    Expired,
    Superseded,
    Staging,
    Deleted,
    Erased,
}

impl Reason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Expired => "expired",
            Self::Superseded => "superseded",
            Self::Staging => "staging",
            Self::Deleted => "deleted",
            Self::Erased => "erased",
        }
    }
}

/// Puts a key in the ledger. A key already there keeps the later `not_before` (and its multipart
/// upload id and reason when the new entry has none).
pub(crate) async fn ledger_insert(
    tx: &mut Tx,
    bucket: &str,
    key: &str,
    object_id: Option<Uuid>,
    multipart_id: Option<&str>,
    not_before: Timestamp,
    reason: Reason,
) -> Result<(), FilesError> {
    sqlx::query(
        "INSERT INTO files.cleanup (bucket, key, object_id, multipart_id, not_before, reason) \
         VALUES ($1, $2, $3, $4, $5, $6) \
         ON CONFLICT (bucket, key) DO UPDATE SET \
           not_before = GREATEST(files.cleanup.not_before, EXCLUDED.not_before), \
           multipart_id = COALESCE(EXCLUDED.multipart_id, files.cleanup.multipart_id)",
    )
    .bind(bucket)
    .bind(key)
    .bind(object_id)
    .bind(multipart_id)
    .bind(not_before)
    .bind(reason.as_str())
    .execute(&mut **tx)
    .await
    .map_err(error::sql)?;
    Ok(())
}

/// Moves an attempt row to the ledger (`superseded`) in one statement; `false` when the attempt
/// row was already gone (the sweeper settled it).
pub(crate) async fn ledger_attempt(
    tx: &mut Tx,
    attempt_id: Uuid,
    not_before: Timestamp,
) -> Result<bool, FilesError> {
    let moved = sqlx::query(
        "WITH gone AS (DELETE FROM files.attempt WHERE id = $1 \
                       RETURNING bucket, key, object_id) \
         INSERT INTO files.cleanup (bucket, key, object_id, multipart_id, not_before, reason) \
         SELECT bucket, key, object_id, NULL, $2, 'superseded' FROM gone \
         ON CONFLICT (bucket, key) DO UPDATE SET \
           not_before = GREATEST(files.cleanup.not_before, EXCLUDED.not_before)",
    )
    .bind(attempt_id)
    .bind(not_before)
    .execute(&mut **tx)
    .await
    .map_err(error::sql)?;
    Ok(moved.rows_affected() == 1)
}

/// What a completed upload publishes.
pub(crate) struct Publish<'a> {
    /// The published key (the attempt key); `None` keeps the multipart key.
    pub key: Option<&'a str>,
    pub content_type: &'a str,
    pub size: i64,
    pub sha256: Option<&'a [u8]>,
    pub now: Timestamp,
}

/// `pending` to `ready`; `false` when the row was not pending.
pub(crate) async fn publish(tx: &mut Tx, id: Uuid, p: &Publish<'_>) -> Result<bool, FilesError> {
    let done = sqlx::query(
        "UPDATE files.object SET key = COALESCE($2, key), content_type = $3, size_bytes = $4, \
         sha256 = $5, status = 'ready', ready_at = $6, updated_at = $6 \
         WHERE id = $1 AND status = 'pending'",
    )
    .bind(id)
    .bind(p.key)
    .bind(p.content_type)
    .bind(p.size)
    .bind(p.sha256)
    .bind(p.now)
    .execute(&mut **tx)
    .await
    .map_err(error::sql)?;
    Ok(done.rows_affected() == 1)
}

/// Turns a row into a tombstone (`status = 'deleted'`); a first `deleted_at` is kept.
pub(crate) async fn tombstone(tx: &mut Tx, id: Uuid, now: Timestamp) -> Result<(), FilesError> {
    sqlx::query(
        "UPDATE files.object SET status = 'deleted', deleted_at = COALESCE(deleted_at, $2), \
         updated_at = $2 WHERE id = $1",
    )
    .bind(id)
    .bind(now)
    .execute(&mut **tx)
    .await
    .map_err(error::sql)?;
    Ok(())
}

/// Sets the legal hold flag.
pub(crate) async fn set_hold(
    tx: &mut Tx,
    id: Uuid,
    hold: bool,
    now: Timestamp,
) -> Result<(), FilesError> {
    sqlx::query("UPDATE files.object SET legal_hold = $2, updated_at = $3 WHERE id = $1")
        .bind(id)
        .bind(hold)
        .bind(now)
        .execute(&mut **tx)
        .await
        .map_err(error::sql)?;
    Ok(())
}

/// The live (not deleted) row of an ingest identity under an owner.
pub(crate) async fn select_by_ingest_ref(
    tx: &mut Tx,
    owner_id: Uuid,
    ingest_ref: &str,
    lock: bool,
) -> Result<Option<ObjectRow>, FilesError> {
    let lock = if lock { " FOR UPDATE OF o" } else { "" };
    sqlx::query_as::<_, ObjectRow>(sqlx::AssertSqlSafe(format!(
        "SELECT {OBJECT_COLUMNS} FROM files.object o \
         WHERE o.owner_id = $1 AND o.ingest_ref = $2 AND o.status <> 'deleted'{lock}"
    )))
    .bind(owner_id)
    .bind(ingest_ref)
    .fetch_optional(&mut **tx)
    .await
    .map_err(error::sql)
}
