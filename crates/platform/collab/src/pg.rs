//! [`PgCollabStore`]: [`CollabStore`] over the canonical tables of [`ddl`](crate::ddl).
//!
//! A module with these tables supplies only what is its own, through [`DocMeta`]: whether a
//! document is live and how far compaction may fold. Everything else is the SQL Notes ran in its
//! collaboration code, lifted unchanged.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use sqlx::{AssertSqlSafe, PgConnection, Row};
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_db::{Schema, Tx};

use crate::authority::DocId;
use crate::error::CollabError;
use crate::store::{
    AppendRow, CandidateRule, ClientHint, CollabStore, FoldWindow, NewRequest, QueuedRequest,
    StoredDoc, StoredSnapshot, UpdateRow,
};

/// How far compaction may fold a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Watermark {
    /// Up to the document's latest `seq` (a module without a projection).
    Latest,
    /// Up to this `seq` (the module has consumed the rows up to it).
    Upto(i64),
    /// Nothing yet (the module has not consumed any row).
    Nothing,
}

/// The two facts the canonical tables do not hold: the module's own document table decides them.
#[async_trait]
pub trait DocMeta: Send + Sync {
    /// Whether the document exists and is live (not trashed). Runs inside the loader's
    /// `REPEATABLE READ` read-only transaction.
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn doc_live(&self, conn: &mut PgConnection, doc: DocId) -> Result<bool, CollabError>;

    /// The point up to which compaction may fold. Runs in the compaction transaction. The default
    /// is the document's latest `seq`.
    ///
    /// # Errors
    /// [`CollabError::Db`].
    async fn compaction_watermark(
        &self,
        _tx: &mut Tx,
        _doc: DocId,
    ) -> Result<Watermark, CollabError> {
        Ok(Watermark::Latest)
    }
}

/// [`CollabStore`] over `<schema>.doc_update`, `doc_snapshot`, `doc_client`, `collab_leader` and
/// `doc_request`.
pub struct PgCollabStore {
    schema: Schema,
    request_channel: String,
    reply_channel: String,
    meta: Arc<dyn DocMeta>,
}

impl std::fmt::Debug for PgCollabStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgCollabStore")
            .field("schema", &self.schema)
            .finish_non_exhaustive()
    }
}

impl PgCollabStore {
    /// A store over the tables in `schema`. Callers of queued requests notify
    /// `<schema>_doc_request`; results notify `<schema>_doc_reply`.
    #[must_use]
    pub fn new(schema: Schema, meta: Arc<dyn DocMeta>) -> Self {
        let request_channel = format!("{schema}_doc_request");
        let reply_channel = format!("{schema}_doc_reply");
        Self {
            schema,
            request_channel,
            reply_channel,
            meta,
        }
    }

    /// The channel on which a finished request announces its id.
    #[must_use]
    pub fn reply_channel(&self) -> &str {
        &self.reply_channel
    }

    fn sql(&self, template: &str) -> AssertSqlSafe<String> {
        // The schema name is validated to `[a-z][a-z0-9_]*`, so interpolating it is safe.
        AssertSqlSafe(template.replace("{s}", self.schema.name()))
    }
}

#[async_trait]
impl CollabStore for PgCollabStore {
    fn schema(&self) -> Schema {
        self.schema.clone()
    }

    fn request_channel(&self) -> &str {
        &self.request_channel
    }

    async fn take_epoch(
        &self,
        tx: &mut Tx,
        instance: &str,
        now: Timestamp,
    ) -> Result<i64, CollabError> {
        let epoch = sqlx::query_scalar(self.sql(
            "INSERT INTO {s}.collab_leader (id, epoch, instance, acquired_at)
             VALUES (1, 1, $1, $2)
             ON CONFLICT (id) DO UPDATE
                SET epoch = {s}.collab_leader.epoch + 1,
                    instance = EXCLUDED.instance,
                    acquired_at = EXCLUDED.acquired_at
             RETURNING epoch",
        ))
        .bind(instance)
        .bind(now)
        .fetch_one(&mut **tx)
        .await?;
        Ok(epoch)
    }

    async fn current_epoch_shared(&self, tx: &mut Tx) -> Result<Option<i64>, CollabError> {
        let epoch = sqlx::query_scalar(
            self.sql("SELECT epoch FROM {s}.collab_leader WHERE id = 1 FOR SHARE"),
        )
        .fetch_optional(&mut **tx)
        .await?;
        Ok(epoch)
    }

    async fn lock_doc_write(&self, tx: &mut Tx, doc: DocId) -> Result<(), CollabError> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || '.doc:' || $2, 0))")
            .bind(self.schema.name())
            .bind(doc.to_string())
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    async fn lock_doc_read(&self, conn: &mut PgConnection, doc: DocId) -> Result<(), CollabError> {
        let locked =
            sqlx::query("SELECT pg_advisory_lock_shared(hashtextextended($1 || '.doc:' || $2, 0))")
                .bind(self.schema.name())
                .bind(doc.to_string())
                .execute(&mut *conn)
                .await;
        match locked {
            Ok(_) => Ok(()),
            Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("55P03") => {
                Err(CollabError::Timeout)
            }
            Err(error) => Err(error.into()),
        }
    }

    async fn unlock_doc_read(
        &self,
        conn: &mut PgConnection,
        doc: DocId,
    ) -> Result<bool, CollabError> {
        let held = sqlx::query_scalar(
            "SELECT pg_advisory_unlock_shared(hashtextextended($1 || '.doc:' || $2, 0))",
        )
        .bind(self.schema.name())
        .bind(doc.to_string())
        .fetch_one(&mut *conn)
        .await?;
        Ok(held)
    }

    async fn lock_compaction(&self, tx: &mut Tx, doc: DocId) -> Result<(), CollabError> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1 || '.compact:' || $2, 0))")
            .bind(self.schema.name())
            .bind(doc.to_string())
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    async fn doc_live(&self, conn: &mut PgConnection, doc: DocId) -> Result<bool, CollabError> {
        self.meta.doc_live(conn, doc).await
    }

    async fn load_stored(
        &self,
        conn: &mut PgConnection,
        doc: DocId,
    ) -> Result<StoredDoc, CollabError> {
        let snapshot =
            sqlx::query(self.sql("SELECT upto_seq, state FROM {s}.doc_snapshot WHERE doc_id = $1"))
                .bind(doc)
                .fetch_optional(&mut *conn)
                .await?
                .map(|row| -> Result<StoredSnapshot, sqlx::Error> {
                    Ok(StoredSnapshot {
                        upto_seq: row.try_get("upto_seq")?,
                        state: row.try_get("state")?,
                    })
                })
                .transpose()?;
        let after = snapshot.as_ref().map_or(0, |s| s.upto_seq);
        let rows = sqlx::query(self.sql(
            "SELECT seq, update FROM {s}.doc_update WHERE doc_id = $1 AND seq > $2 ORDER BY seq",
        ))
        .bind(doc)
        .bind(after)
        .fetch_all(&mut *conn)
        .await?;
        let mut updates = Vec::with_capacity(rows.len());
        for row in &rows {
            updates.push(UpdateRow {
                seq: row.try_get("seq")?,
                bytes: row.try_get("update")?,
            });
        }
        Ok(StoredDoc { snapshot, updates })
    }

    async fn append_updates(
        &self,
        tx: &mut Tx,
        doc: DocId,
        rows: &[AppendRow],
        now: Timestamp,
    ) -> Result<i64, CollabError> {
        let mut max_seq = 0_i64;
        for row in rows {
            let seq: i64 = sqlx::query_scalar(self.sql(
                "INSERT INTO {s}.doc_update (doc_id, update, actor_ids, agent_edit_id, created_at)
                 VALUES ($1, $2, $3, $4, $5) RETURNING seq",
            ))
            .bind(doc)
            .bind(&row.bytes)
            .bind(&row.actor_ids)
            .bind(row.agent_edit_id)
            .bind(now)
            .fetch_one(&mut **tx)
            .await?;
            max_seq = max_seq.max(seq);
        }
        Ok(max_seq)
    }

    async fn upsert_client_hints(
        &self,
        tx: &mut Tx,
        doc: DocId,
        hints: &[ClientHint],
        now: Timestamp,
    ) -> Result<(), CollabError> {
        let mut hints: Vec<(i64, Uuid)> = hints.iter().map(|h| (h.client_id, h.actor_id)).collect();
        hints.sort_unstable();
        hints.dedup_by_key(|(client, _)| *client);
        if hints.is_empty() {
            return Ok(());
        }
        let clients: Vec<i64> = hints.iter().map(|(c, _)| *c).collect();
        let actors: Vec<Uuid> = hints.iter().map(|(_, a)| *a).collect();
        sqlx::query(self.sql(
            "INSERT INTO {s}.doc_client (doc_id, client_id, actor_id, seen_at)
             SELECT $1, c, a, $4 FROM unnest($2::bigint[], $3::uuid[]) AS t(c, a)
             ON CONFLICT (doc_id, client_id)
             DO UPDATE SET actor_id = EXCLUDED.actor_id, seen_at = EXCLUDED.seen_at",
        ))
        .bind(doc)
        .bind(&clients)
        .bind(&actors)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    async fn compaction_watermark(
        &self,
        tx: &mut Tx,
        doc: DocId,
    ) -> Result<Option<i64>, CollabError> {
        match self.meta.compaction_watermark(tx, doc).await? {
            Watermark::Upto(seq) => Ok(Some(seq)),
            Watermark::Nothing => Ok(None),
            Watermark::Latest => {
                let latest: Option<i64> = sqlx::query_scalar(
                    self.sql("SELECT max(seq) FROM {s}.doc_update WHERE doc_id = $1"),
                )
                .bind(doc)
                .fetch_one(&mut **tx)
                .await?;
                Ok(latest)
            }
        }
    }

    async fn ensure_snapshot(
        &self,
        tx: &mut Tx,
        doc: DocId,
        now: Timestamp,
    ) -> Result<(), CollabError> {
        sqlx::query(self.sql(
            "INSERT INTO {s}.doc_snapshot (doc_id, upto_seq, state, state_vector, created_at)
             VALUES ($1, 0, ''::bytea, ''::bytea, $2)
             ON CONFLICT (doc_id) DO NOTHING",
        ))
        .bind(doc)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    async fn snapshot_for_update(
        &self,
        tx: &mut Tx,
        doc: DocId,
    ) -> Result<StoredSnapshot, CollabError> {
        let row = sqlx::query(
            self.sql("SELECT upto_seq, state FROM {s}.doc_snapshot WHERE doc_id = $1 FOR UPDATE"),
        )
        .bind(doc)
        .fetch_one(&mut **tx)
        .await?;
        Ok(StoredSnapshot {
            upto_seq: row.try_get("upto_seq")?,
            state: row.try_get("state")?,
        })
    }

    async fn updates_to_fold(
        &self,
        tx: &mut Tx,
        doc: DocId,
        window: FoldWindow,
    ) -> Result<Vec<UpdateRow>, CollabError> {
        let rows = sqlx::query(self.sql(
            "SELECT seq, update FROM {s}.doc_update
             WHERE doc_id = $1 AND seq > $2 AND seq <= $3 AND created_at <= $4
               AND seq < COALESCE(
                    (SELECT min(seq) FROM {s}.doc_update
                     WHERE doc_id = $1 AND seq > $2 AND created_at > $4),
                    9223372036854775807)
             ORDER BY seq",
        ))
        .bind(doc)
        .bind(window.after_seq)
        .bind(window.watermark)
        .bind(window.older_than)
        .fetch_all(&mut **tx)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(UpdateRow {
                seq: row.try_get("seq")?,
                bytes: row.try_get("update")?,
            });
        }
        Ok(out)
    }

    async fn write_snapshot(
        &self,
        tx: &mut Tx,
        doc: DocId,
        upto_seq: i64,
        state: &[u8],
        state_vector: &[u8],
        now: Timestamp,
    ) -> Result<bool, CollabError> {
        let done = sqlx::query(self.sql(
            "UPDATE {s}.doc_snapshot
             SET upto_seq = $2, state = $3, state_vector = $4, created_at = $5
             WHERE doc_id = $1 AND upto_seq < $2",
        ))
        .bind(doc)
        .bind(upto_seq)
        .bind(state)
        .bind(state_vector)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    async fn delete_updates(
        &self,
        tx: &mut Tx,
        doc: DocId,
        seqs: &[i64],
    ) -> Result<(), CollabError> {
        sqlx::query(self.sql("DELETE FROM {s}.doc_update WHERE doc_id = $1 AND seq = ANY($2)"))
            .bind(doc)
            .bind(seqs)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    async fn compaction_candidates(
        &self,
        tx: &mut Tx,
        rule: CandidateRule,
    ) -> Result<Vec<DocId>, CollabError> {
        let ids = sqlx::query_scalar(self.sql(
            "SELECT u.doc_id FROM {s}.doc_update u
             LEFT JOIN {s}.doc_snapshot s ON s.doc_id = u.doc_id
             WHERE u.seq > COALESCE(s.upto_seq, 0)
             GROUP BY u.doc_id
             HAVING count(*) > $1 OR sum(octet_length(u.update)) > $2 OR max(u.created_at) < $3
             LIMIT $4",
        ))
        .bind(rule.rows)
        .bind(rule.bytes)
        .bind(rule.idle_before)
        .bind(rule.limit)
        .fetch_all(&mut **tx)
        .await?;
        Ok(ids)
    }

    async fn enqueue_request(&self, tx: &mut Tx, request: &NewRequest) -> Result<f64, CollabError> {
        let remaining: f64 = sqlx::query_scalar(self.sql(
            "INSERT INTO {s}.doc_request (id, doc_id, kind, body, caller, created_at, deadline)
             VALUES ($1, $2, $3, $4, $5, now(), now() + make_interval(secs => $6))
             RETURNING EXTRACT(EPOCH FROM (deadline - now()))::float8",
        ))
        .bind(request.id)
        .bind(request.doc)
        .bind(&request.kind)
        .bind(&request.body)
        .bind(&request.caller)
        .bind(request.deadline_secs)
        .fetch_one(&mut **tx)
        .await?;
        sqlx::query("SELECT pg_notify($1, $2)")
            .bind(&self.request_channel)
            .bind(request.id.to_string())
            .execute(&mut **tx)
            .await?;
        Ok(remaining)
    }

    async fn pending_requests(&self, tx: &mut Tx, limit: i64) -> Result<Vec<Uuid>, CollabError> {
        let ids = sqlx::query_scalar(self.sql(
            "SELECT id FROM {s}.doc_request
             WHERE result IS NULL AND deadline > now() ORDER BY created_at LIMIT $1",
        ))
        .bind(limit)
        .fetch_all(&mut **tx)
        .await?;
        Ok(ids)
    }

    async fn load_request(
        &self,
        tx: &mut Tx,
        id: Uuid,
    ) -> Result<Option<QueuedRequest>, CollabError> {
        let row = sqlx::query(self.sql(
            "SELECT doc_id, kind, body, caller FROM {s}.doc_request
             WHERE id = $1 AND result IS NULL AND deadline > now()",
        ))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
        row.map(|row| {
            Ok(QueuedRequest {
                doc: row.try_get("doc_id")?,
                kind: row.try_get("kind")?,
                body: row.try_get("body")?,
                caller: row.try_get("caller")?,
            })
        })
        .transpose()
        .map_err(|e: sqlx::Error| e.into())
    }

    async fn claim_request(&self, tx: &mut Tx, id: Uuid) -> Result<bool, CollabError> {
        let claimed: Option<i32> = sqlx::query_scalar(self.sql(
            "SELECT 1 FROM {s}.doc_request
             WHERE id = $1 AND result IS NULL AND deadline > now() FOR UPDATE",
        ))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
        Ok(claimed.is_some())
    }

    async fn finish_request(
        &self,
        tx: &mut Tx,
        id: Uuid,
        result: &Value,
    ) -> Result<(), CollabError> {
        sqlx::query(self.sql(
            "UPDATE {s}.doc_request SET result = $2, finished_at = now()
             WHERE id = $1 AND result IS NULL",
        ))
        .bind(id)
        .bind(result)
        .execute(&mut **tx)
        .await?;
        sqlx::query("SELECT pg_notify($1, $2)")
            .bind(&self.reply_channel)
            .bind(id.to_string())
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    async fn abandon_request(&self, tx: &mut Tx, id: Uuid) -> Result<bool, CollabError> {
        let done = sqlx::query(self.sql(
            "UPDATE {s}.doc_request SET result = '{\"abandoned\":true}'::jsonb, finished_at = now()
             WHERE id = $1 AND result IS NULL",
        ))
        .bind(id)
        .execute(&mut **tx)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    async fn request_result(&self, tx: &mut Tx, id: Uuid) -> Result<Option<Value>, CollabError> {
        let result = sqlx::query_scalar::<_, Option<Value>>(
            self.sql("SELECT result FROM {s}.doc_request WHERE id = $1"),
        )
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
        Ok(result.flatten())
    }

    async fn purge_requests(&self, tx: &mut Tx, older_than: Duration) -> Result<u64, CollabError> {
        let done = sqlx::query(self.sql(
            "DELETE FROM {s}.doc_request WHERE created_at < now() - make_interval(secs => $1)",
        ))
        .bind(older_than.as_secs_f64())
        .execute(&mut **tx)
        .await?;
        Ok(done.rows_affected())
    }
}
