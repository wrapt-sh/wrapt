//! Helpers for the projection tests: pages with a body, and flushes of people's changes written
//! the way the collaboration actor writes them (a `doc_update` row and the projection trigger in
//! one transaction).

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::Tx;
use wrapt_doc_format::{parse, yjs};
use wrapt_notes::collab::{FlushEvent, LoadOptions, ProjectionTrigger, load_document};
use wrapt_notes_api::{CreateNote, Note, Space};

use super::pages::create;
use super::{Fx, user};

/// Begins a flush of `by` the way the collaboration actor writes one (`fenced_flush`): the
/// document's write barrier, the update row and the production projection trigger, in one
/// transaction left open for the caller to commit. Returns the transaction and the sequence.
pub async fn begin_flush(
    db: &wrapt_db::Db,
    clock: Arc<dyn Clock>,
    jobs: &wrapt_jobs::LateJobs,
    note: Uuid,
    by: u128,
    update: &[u8],
) -> (Tx, i64) {
    let now = clock.now();
    let cx = Ctx::system("notes.collab", clock);
    let mut tx = Tx::begin(db, wrapt_notes::SCHEMA, &cx).await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('notes.doc:' || $1, 0))")
        .bind(note.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let seq: i64 = sqlx::query_scalar(
        "INSERT INTO notes.doc_update (note_id, update, actor_ids, created_at)
         VALUES ($1, $2, ARRAY[$3]::uuid[], $4) RETURNING seq",
    )
    .bind(note)
    .bind(update)
    .bind(user(by).as_uuid())
    .bind(now)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    wrapt_notes::JobTrigger::new(jobs.clone())
        .after_flush(
            &mut tx,
            &FlushEvent {
                note_id: note,
                doc_seq: seq,
                human: true,
            },
        )
        .await
        .unwrap();
    (tx, seq)
}

impl Fx {
    /// A top-level page with a Markdown body.
    pub async fn page_with(&self, by: u128, space: &Space, title: &str, markdown: &str) -> Note {
        let cx = self.cx_of(by).await;
        self.service
            .create(
                &cx,
                CreateNote {
                    markdown: Some(markdown.to_owned()),
                    ..create(space, None, title)
                },
            )
            .await
            .unwrap()
    }

    /// The Yjs update that appends the blocks of `markdown` to the stored document.
    pub async fn append_update(&self, note: Uuid, markdown: &str) -> Vec<u8> {
        let loaded = load_document(&self.deps.db, note, &LoadOptions::default())
            .await
            .unwrap();
        let blocks = parse(markdown);
        yjs::diff_update(&loaded.doc, None, |txn, fragment| {
            yjs::write(txn, fragment, &blocks);
        })
        .unwrap()
    }

    /// Writes `update` as a flush of `by` would and returns its sequence; `trigger` also runs the
    /// production projection trigger in the same transaction.
    pub async fn write_update(&self, note: Uuid, by: u128, update: &[u8], trigger: bool) -> i64 {
        let cx = Ctx::system("notes.collab", self.clock.clone());
        let mut tx = Tx::begin(self.test.db(), wrapt_notes::SCHEMA, &cx)
            .await
            .unwrap();
        let seq: i64 = sqlx::query_scalar(
            "INSERT INTO notes.doc_update (note_id, update, actor_ids, created_at)
             VALUES ($1, $2, ARRAY[$3]::uuid[], $4) RETURNING seq",
        )
        .bind(note)
        .bind(update)
        .bind(user(by).as_uuid())
        .bind(self.clock.now())
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        if trigger {
            wrapt_notes::JobTrigger::new(self.deps.jobs.clone())
                .after_flush(
                    &mut tx,
                    &FlushEvent {
                        note_id: note,
                        doc_seq: seq,
                        human: true,
                    },
                )
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
        seq
    }

    /// A flush of `by` that appends `markdown`, with the projection trigger. Returns the sequence.
    pub async fn flush(&self, note: Uuid, by: u128, markdown: &str) -> i64 {
        let update = self.append_update(note, markdown).await;
        self.write_update(note, by, &update, true).await
    }

    /// The stored projection: `(doc_seq, markdown, plain_text)`.
    pub async fn projection(&self, note: Uuid) -> (i64, String, String) {
        sqlx::query_as(
            "SELECT doc_seq, markdown, plain_text FROM notes.projection WHERE note_id = $1",
        )
        .bind(note)
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }

    /// The page's `(version, updated_at)`.
    pub async fn version_of(&self, note: Uuid) -> (i64, wrapt_core::time::Timestamp) {
        sqlx::query_as("SELECT version, updated_at FROM notes.note WHERE id = $1")
            .bind(note)
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }
}
