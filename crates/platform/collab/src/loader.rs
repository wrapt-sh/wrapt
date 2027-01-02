//! The shared document loader (plan D7 "Load" and "Document write barrier"): the actor, the
//! projection job and `render_live` all read a document here, through [`CollabStore`].
//!
//! The loader first takes the document's shared advisory lock ([`CollabStore::lock_doc_read`]) on
//! its own connection, **before** a `REPEATABLE READ` read-only transaction starts, so the
//! snapshot is taken after any write transaction of a retired actor has finished (every leader
//! write takes the exclusive form of the same lock). The wait is bounded by `lock_timeout`. The
//! lock is released after the read; a connection whose unlock does not succeed is closed, never
//! returned to the pool.

use std::time::Duration;

use sqlx::PgConnection;
use uuid::Uuid;
use wrapt_db::ConnGuard;
use wrapt_db::Db;
use yrs::updates::decoder::Decode;
use yrs::{Doc, Transact, Update};

use wrapt_doc_format::yjs;

use crate::error::CollabError;
use crate::store::CollabStore;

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

/// Decompresses a stored zstd state (a snapshot, or a copy a module keeps in the same form).
///
/// # Errors
/// [`CollabError::Corrupt`] for bytes that are not zstd or a state above 256 MB, far over what
/// any module lets a document grow to.
pub fn unzip(bytes: &[u8]) -> Result<Vec<u8>, CollabError> {
    zstd::bulk::decompress(bytes, MAX_SNAPSHOT_BYTES)
        .map_err(|e| CollabError::Corrupt(format!("snapshot: {e}")))
}

/// Applies a Yjs v1 update to `doc`.
pub(crate) fn apply_update(doc: &Doc, bytes: &[u8]) -> Result<(), String> {
    let update = Update::decode_v1(bytes).map_err(|e| e.to_string())?;
    doc.transact_mut()
        .apply_update(update)
        .map_err(|e| e.to_string())
}

/// Builds the document from what the store holds: the snapshot, then the updates after it.
///
/// # Errors
/// [`CollabError::Corrupt`] when a stored byte string is not a valid state or update.
pub fn build_document(
    stored: &crate::store::StoredDoc,
    options: &LoadOptions,
) -> Result<LoadedDocument, CollabError> {
    let doc = yjs::new_doc(None);
    let mut snapshot_upto = 0_i64;
    if let Some(snapshot) = &stored.snapshot {
        snapshot_upto = snapshot.upto_seq;
        if !snapshot.state.is_empty() {
            let state = unzip(&snapshot.state)?;
            apply_update(&doc, &state).map_err(CollabError::Corrupt)?;
        }
    }
    let mut doc_seq = snapshot_upto;
    for row in &stored.updates {
        apply_update(&doc, &row.bytes).map_err(CollabError::Corrupt)?;
        doc_seq = doc_seq.max(row.seq);
    }
    let state_bytes = yjs::encode_state(&doc).len();
    Ok(LoadedDocument {
        doc,
        doc_seq,
        snapshot_upto,
        rows: stored.updates.len(),
        state_bytes,
        too_large: state_bytes >= options.hard_limit,
    })
}

/// Reads the live document: the snapshot and the updates after it, in one consistent view.
///
/// # Errors
/// [`CollabError::DocGone`] when the document is missing or not live, [`CollabError::Timeout`]
/// when the write barrier does not open, [`CollabError::Corrupt`] and [`CollabError::Db`].
pub async fn load_document(
    db: &Db,
    store: &dyn CollabStore,
    doc: Uuid,
    options: &LoadOptions,
) -> Result<LoadedDocument, CollabError> {
    // Dirty from the start: a cancelled future, an early error or a panic drops the guard, which
    // closes the connection, so the server releases the session lock and `lock_timeout`.
    let mut conn = ConnGuard::new(db.for_schema(&store.schema()).acquire().await?);
    let outcome = locked_read(&mut conn, store, doc, options, db.statement_timeout()).await;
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
    store: &dyn CollabStore,
    doc: Uuid,
    options: &LoadOptions,
    statement_timeout: Duration,
) -> Result<(LoadedDocument, bool), (CollabError, bool)> {
    let wait_ms = i64::try_from(options.lock_timeout.as_millis()).unwrap_or(i64::MAX);
    sqlx::query("SELECT set_config('lock_timeout', $1, false)")
        .bind(format!("{wait_ms}ms"))
        .execute(&mut *conn)
        .await
        .map_err(|e| (CollabError::from(e), false))?;
    let locked = tokio::time::timeout(
        options.lock_timeout + Duration::from_secs(5),
        store.lock_doc_read(&mut *conn, doc),
    )
    .await;
    match locked {
        Err(_) => return Err((CollabError::Timeout, false)),
        Ok(Err(error)) => return Err((error, false)),
        Ok(Ok(())) => {}
    }
    let read = read_in_transaction(conn, store, doc, options, statement_timeout).await;
    let unlocked = store.unlock_doc_read(&mut *conn, doc).await;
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
    store: &dyn CollabStore,
    doc: Uuid,
    options: &LoadOptions,
    statement_timeout: Duration,
) -> (Result<LoadedDocument, CollabError>, bool) {
    // One batch, so the snapshot begins after the lock (ADR-0032); the `Db`'s statement timeout
    // bounds every read in it (ADR-0003). 0 would disable the limit, so the least is 1 ms.
    let millis = u64::try_from(statement_timeout.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    let begin = format!(
        "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; SET LOCAL ROLE \"{}\"; \
         SET LOCAL statement_timeout = '{millis}ms'",
        store.schema().role()
    );
    if let Err(e) = sqlx::raw_sql(sqlx::AssertSqlSafe(begin))
        .execute(&mut *conn)
        .await
    {
        return (Err(CollabError::from(e)), false);
    }
    let result = read_rows(conn, store, doc, options).await;
    let end = if result.is_ok() { "COMMIT" } else { "ROLLBACK" };
    let ended = sqlx::raw_sql(end).execute(&mut *conn).await.is_ok();
    (result, ended)
}

async fn read_rows(
    conn: &mut PgConnection,
    store: &dyn CollabStore,
    doc: Uuid,
    options: &LoadOptions,
) -> Result<LoadedDocument, CollabError> {
    if !store.doc_live(&mut *conn, doc).await? {
        return Err(CollabError::DocGone);
    }
    let stored = store.load_stored(&mut *conn, doc).await?;
    build_document(&stored, options)
}

/// A document from a full-state update (what [`DocHandle::state`](crate::DocHandle::state)
/// returns).
#[cfg(test)]
pub(crate) fn build_document_from_state(state: &[u8]) -> Doc {
    let doc = yjs::new_doc(None);
    apply_update(&doc, state).expect("a valid state");
    doc
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use yrs::{GetString, ReadTxn, Text};

    use super::*;
    use crate::store::{StoredDoc, StoredSnapshot, UpdateRow};

    fn update_of(text: &str, at: u32, base: Option<&Doc>) -> (Doc, Vec<u8>) {
        let doc = base.cloned().unwrap_or_else(|| yjs::new_doc(Some(3)));
        let before = doc.transact().state_vector();
        let t = doc.get_or_insert_text("t");
        t.insert(&mut doc.transact_mut(), at, text);
        let diff = doc.transact().encode_diff_v1(&before);
        (doc, diff)
    }

    fn text_of(doc: &Doc) -> String {
        doc.get_or_insert_text("t").get_string(&doc.transact())
    }

    #[test]
    fn a_document_builds_from_its_snapshot_and_the_updates_after_it() {
        let (doc, first) = update_of("ab", 0, None);
        let (doc, second) = update_of("cd", 2, Some(&doc));
        let (_doc, third) = update_of("!", 4, Some(&doc));
        let snapshot_state = zstd::bulk::compress(&first, 3).unwrap();
        let stored = StoredDoc {
            snapshot: Some(StoredSnapshot {
                upto_seq: 4,
                state: snapshot_state,
            }),
            updates: vec![
                UpdateRow {
                    seq: 5,
                    bytes: second,
                },
                UpdateRow {
                    seq: 9,
                    bytes: third,
                },
            ],
        };
        let loaded = build_document(&stored, &LoadOptions::default()).unwrap();
        assert_eq!(text_of(&loaded.doc), "abcd!");
        assert_eq!(loaded.doc_seq, 9);
        assert_eq!(loaded.snapshot_upto, 4);
        assert_eq!(loaded.rows, 2);
        assert!(!loaded.too_large);
        assert_eq!(loaded.state_bytes, yjs::encode_state(&loaded.doc).len());
    }

    #[test]
    fn an_empty_store_is_an_empty_document_and_an_empty_snapshot_state_is_skipped() {
        let loaded = build_document(&StoredDoc::default(), &LoadOptions::default()).unwrap();
        assert_eq!(
            (loaded.doc_seq, loaded.snapshot_upto, loaded.rows),
            (0, 0, 0)
        );
        let stored = StoredDoc {
            snapshot: Some(StoredSnapshot {
                upto_seq: 7,
                state: Vec::new(),
            }),
            updates: Vec::new(),
        };
        let loaded = build_document(&stored, &LoadOptions::default()).unwrap();
        assert_eq!(loaded.doc_seq, 7);
    }

    #[test]
    fn a_state_at_the_hard_limit_loads_too_large() {
        let (_doc, first) = update_of("some text", 0, None);
        let stored = StoredDoc {
            snapshot: None,
            updates: vec![UpdateRow {
                seq: 1,
                bytes: first,
            }],
        };
        let options = LoadOptions {
            hard_limit: 1,
            ..LoadOptions::default()
        };
        assert!(build_document(&stored, &options).unwrap().too_large);
    }

    #[test]
    fn corrupt_bytes_are_reported_as_corrupt() {
        let bad_snapshot = StoredDoc {
            snapshot: Some(StoredSnapshot {
                upto_seq: 1,
                state: vec![1, 2, 3],
            }),
            updates: Vec::new(),
        };
        assert!(matches!(
            build_document(&bad_snapshot, &LoadOptions::default()),
            Err(CollabError::Corrupt(_))
        ));
        let bad_update = StoredDoc {
            snapshot: None,
            updates: vec![UpdateRow {
                seq: 1,
                bytes: vec![0xff, 0xff, 0xff, 0xff],
            }],
        };
        assert!(matches!(
            build_document(&bad_update, &LoadOptions::default()),
            Err(CollabError::Corrupt(_))
        ));
    }
}

#[cfg(test)]
mod plugin_pool_tests {
    /// The document read runs as the store's schema role, so its connection must come from that
    /// schema's pool (`Db::for_schema`: the module's plugin pool when configured), never the
    /// shared one.
    #[test]
    fn the_document_read_takes_its_connection_from_the_schema_pool() {
        let source = include_str!("loader.rs");
        let production = source.split("#[cfg(test)]").next().unwrap_or(source);
        assert!(
            !production.contains("db.pool()"),
            "load_document must not take the shared pool"
        );
        assert!(production.contains("db.for_schema(&store.schema())"));
    }
}
