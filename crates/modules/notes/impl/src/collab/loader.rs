//! The shared document loader (plan D7 "Load" and "Document write barrier"): the actor, the
//! projection job and `render_live` all read a document here.
//!
//! The loader first takes the document's shared advisory lock `notes.doc:<id>` on its own
//! connection, **before** a `REPEATABLE READ` read-only transaction starts, so the snapshot is
//! taken after any write transaction of a retired actor has finished (every leader write takes
//! the exclusive form of the same lock). The wait is bounded by `lock_timeout`. The lock is
//! released after the read; a connection whose unlock does not succeed is closed, never returned
//! to the pool.

use std::time::Duration;

use sqlx::{PgConnection, Row};
use uuid::Uuid;
use wrapt_db::{ConnGuard, Db};
use yrs::updates::decoder::Decode;
use yrs::{Doc, Transact, Update};

use wrapt_doc_format::yjs;

use crate::SCHEMA;

/// Largest decompressed snapshot the loader accepts.
const MAX_SNAPSHOT_BYTES: usize = 256 * 1024 * 1024;

/// How the loader behaves.
#[derive(Debug, Clone, Copy)]
pub struct LoadOptions {
    /// The write-barrier wait bound (D7: 30 s).
    pub lock_timeout: Duration,
    /// A state at or above this size loads read-only (D7: 20 MB).
    pub hard_limit: usize,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self {
            lock_timeout: Duration::from_secs(30),
            hard_limit: 20 * 1024 * 1024,
        }
    }
}

/// A document as the database holds it.
pub struct LoadedDocument {
    /// The document, built with [`yjs::new_doc`]'s options.
    pub doc: Doc,
    /// The highest update `seq` read (the snapshot's `upto_seq` when no row follows it).
    pub doc_seq: i64,
    /// The snapshot's `upto_seq` (0 without a snapshot).
    pub snapshot_upto: i64,
    /// Rows applied on top of the snapshot.
    pub rows: usize,
    /// The size of the encoded state.
    pub state_bytes: usize,
    /// Whether the state is at or above the hard limit.
    pub too_large: bool,
}

impl std::fmt::Debug for LoadedDocument {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadedDocument")
            .field("doc_seq", &self.doc_seq)
            .field("rows", &self.rows)
            .field("state_bytes", &self.state_bytes)
            .finish_non_exhaustive()
    }
}

/// Why a document could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    /// No live note has this id.
    #[error("no such note")]
    NotFound,
    /// The write barrier did not open within the bound.
    #[error("the document is being written; try again")]
    Timeout,
    /// Stored bytes are not a valid document.
    #[error("the stored document is corrupt: {0}")]
    Corrupt(String),
    /// The database failed.
    #[error("database error: {0}")]
    Db(String),
}

fn db_error(error: &sqlx::Error) -> LoadError {
    LoadError::Db(error.to_string())
}

/// Decompresses a stored zstd state.
pub(crate) fn unzip(bytes: &[u8]) -> Result<Vec<u8>, LoadError> {
    zstd::bulk::decompress(bytes, MAX_SNAPSHOT_BYTES)
        .map_err(|e| LoadError::Corrupt(format!("snapshot: {e}")))
}

/// Applies a Yjs v1 update to `doc`.
pub(crate) fn apply_update(doc: &Doc, bytes: &[u8]) -> Result<(), String> {
    let update = Update::decode_v1(bytes).map_err(|e| e.to_string())?;
    doc.transact_mut()
        .apply_update(update)
        .map_err(|e| e.to_string())
}

/// Reads the live note's document: the snapshot and the updates after it, in one consistent view.
///
/// # Errors
/// [`LoadError`].
pub async fn load_document(
    db: &Db,
    note: Uuid,
    options: &LoadOptions,
) -> Result<LoadedDocument, LoadError> {
    let pool = db.for_schema(&SCHEMA);
    // Dirty from the start: a cancelled future, an early error or a panic drops the guard, which
    // closes the connection, so the server releases the session lock and `lock_timeout`.
    let mut conn = ConnGuard::new(pool.acquire().await.map_err(|e| db_error(&e))?);
    let outcome = locked_read(&mut conn, note, options, db.statement_timeout()).await;
    match outcome {
        Ok((loaded, clean)) => {
            if clean {
                conn.release();
            }
            Ok(loaded)
        }
        Err((error, clean)) => {
            if clean {
                conn.release();
            }
            Err(error)
        }
    }
}

/// Returns the document and whether the connection is clean (lock released, settings reset).
async fn locked_read(
    conn: &mut PgConnection,
    note: Uuid,
    options: &LoadOptions,
    statement_timeout: Duration,
) -> Result<(LoadedDocument, bool), (LoadError, bool)> {
    let key = note.to_string();
    let wait_ms = i64::try_from(options.lock_timeout.as_millis()).unwrap_or(i64::MAX);
    sqlx::query("SELECT set_config('lock_timeout', $1, false)")
        .bind(format!("{wait_ms}ms"))
        .execute(&mut *conn)
        .await
        .map_err(|e| (db_error(&e), false))?;
    let locked = tokio::time::timeout(
        options.lock_timeout + Duration::from_secs(5),
        sqlx::query("SELECT pg_advisory_lock_shared(hashtextextended('notes.doc:' || $1, 0))")
            .bind(&key)
            .execute(&mut *conn),
    )
    .await;
    match locked {
        Err(_) => return Err((LoadError::Timeout, false)),
        Ok(Err(sqlx::Error::Database(e))) if e.code().as_deref() == Some("55P03") => {
            return Err((LoadError::Timeout, false));
        }
        Ok(Err(e)) => return Err((db_error(&e), false)),
        Ok(Ok(_)) => {}
    }
    let read = read_in_transaction(conn, note, options, statement_timeout).await;
    let unlocked = sqlx::query_scalar::<_, bool>(
        "SELECT pg_advisory_unlock_shared(hashtextextended('notes.doc:' || $1, 0))",
    )
    .bind(&key)
    .fetch_one(&mut *conn)
    .await;
    let reset = sqlx::query("RESET lock_timeout").execute(&mut *conn).await;
    let clean = matches!(unlocked, Ok(true)) && reset.is_ok() && read.1;
    match read.0 {
        Ok(loaded) => Ok((loaded, clean)),
        Err(error) => Err((error, clean)),
    }
}

/// The transaction part; the flag says the transaction ended cleanly.
async fn read_in_transaction(
    conn: &mut PgConnection,
    note: Uuid,
    options: &LoadOptions,
    statement_timeout: Duration,
) -> (Result<LoadedDocument, LoadError>, bool) {
    // One batch, so the snapshot begins after the lock (ADR-0032); the `Db`'s statement timeout
    // bounds every read in it (ADR-0003). 0 would disable the limit, so the least is 1 ms.
    let millis = u64::try_from(statement_timeout.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    let begin = format!(
        "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; SET LOCAL ROLE \"{}\"; \
         SET LOCAL statement_timeout = '{millis}ms'",
        SCHEMA.role()
    );
    if let Err(e) = sqlx::raw_sql(sqlx::AssertSqlSafe(begin))
        .execute(&mut *conn)
        .await
    {
        return (Err(db_error(&e)), false);
    }
    let result = read_rows(conn, note, options).await;
    let end = if result.is_ok() { "COMMIT" } else { "ROLLBACK" };
    let ended = sqlx::raw_sql(end).execute(&mut *conn).await.is_ok();
    (result, ended)
}

async fn read_rows(
    conn: &mut PgConnection,
    note: Uuid,
    options: &LoadOptions,
) -> Result<LoadedDocument, LoadError> {
    let live: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM notes.note WHERE id = $1 AND deleted_at IS NULL")
            .bind(note)
            .fetch_optional(&mut *conn)
            .await
            .map_err(|e| db_error(&e))?;
    if live.is_none() {
        return Err(LoadError::NotFound);
    }
    let snapshot = sqlx::query("SELECT upto_seq, state FROM notes.doc_snapshot WHERE note_id = $1")
        .bind(note)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| db_error(&e))?;
    let doc = yjs::new_doc(None);
    let mut snapshot_upto = 0_i64;
    if let Some(row) = snapshot {
        snapshot_upto = row.try_get("upto_seq").map_err(|e| db_error(&e))?;
        let state: Vec<u8> = row.try_get("state").map_err(|e| db_error(&e))?;
        if !state.is_empty() {
            let state = unzip(&state)?;
            apply_update(&doc, &state).map_err(LoadError::Corrupt)?;
        }
    }
    let rows = sqlx::query(
        "SELECT seq, update FROM notes.doc_update WHERE note_id = $1 AND seq > $2 ORDER BY seq",
    )
    .bind(note)
    .bind(snapshot_upto)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| db_error(&e))?;
    let mut doc_seq = snapshot_upto;
    for row in &rows {
        let seq: i64 = row.try_get("seq").map_err(|e| db_error(&e))?;
        let bytes: Vec<u8> = row.try_get("update").map_err(|e| db_error(&e))?;
        apply_update(&doc, &bytes).map_err(LoadError::Corrupt)?;
        doc_seq = doc_seq.max(seq);
    }
    let state_bytes = yjs::encode_state(&doc).len();
    Ok(LoadedDocument {
        doc,
        doc_seq,
        snapshot_upto,
        rows: rows.len(),
        state_bytes,
        too_large: state_bytes >= options.hard_limit,
    })
}

#[cfg(test)]
mod plugin_pool_tests {
    /// The document read runs as the notes schema role, so its connection must come from the
    /// schema's pool (`Db::for_schema`: the Notes plugin pool when configured), never the shared one.
    #[test]
    fn the_document_read_takes_its_connection_from_the_schema_pool() {
        let source = include_str!("loader.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        assert!(
            !production.contains("db.pool()"),
            "load_document must not take the shared pool"
        );
        assert!(production.contains("db.for_schema(&SCHEMA)"));
    }
}
