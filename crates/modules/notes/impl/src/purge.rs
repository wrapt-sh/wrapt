//! Purging pages (plan D4): the pages that have been in the trash for more than 30 days (run by
//! `NotesPrivacy::expire`, the `notes.trash` sweeper rule) and the pages of an erased person's
//! private space (any age, SV7 D11), leaves first, one page at a time. Each page takes three steps,
//! and no Notes transaction is open while its files are erased:
//!
//! 1. **Claim** (short transaction, holding the space's tree lock and the page row): the page gets
//!    a durable `purge_claimed_at`. A claimed page is hidden like trash and cannot be restored. A
//!    live page of an erased person's private space is first moved to the trash as a batch of one,
//!    with its graph entity deleted, so every reader of live pages stops seeing it.
//! 2. **Erase** (no transaction): the page's attachments are erased through
//!    [`FilesEraser`](crate::FilesEraser) (idempotent; legal holds are kept by the files service).
//!    A failure fails the job; the page stays claimed.
//! 3. **Finish** (short transaction, again under the tree lock and the row lock): the page's
//!    document rows, projections, versions, agent edits and requests, its graph entity and the
//!    row itself are deleted and `notes.note.purged` is emitted.
//!
//! A crash or an error between the steps leaves a claimed page. The next run selects claimed
//! pages before anything new, whatever their age, and goes on from step 2, so the files are never
//! gone while the page can come back. A page that is gone is not found again, so a rerun after
//! step 3 does nothing. A restore either commits before the claim (the page is live and no
//! longer due) or finds the page claimed and is refused. Two sweepers may erase the same page
//! (idempotent); the finish step takes the row lock and only one of them finds the row.

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_notes_api::NoteTrashBatchV1;

use crate::FilesErasure;
use crate::SCHEMA;
use crate::events::NOTE_PURGED;
use crate::page_sql;
use crate::pages::row_acl;
use crate::service::{Failure, Service, unavailable};

/// The tables that hold a page's derived and collaboration rows, deleted before the page.
const OWNED_TABLES: [&str; 8] = [
    "notes.doc_request",
    "notes.agent_edit",
    "notes.version",
    "notes.projection_history",
    "notes.projection",
    "notes.doc_client",
    "notes.doc_snapshot",
    "notes.doc_update",
];

impl Service {
    /// Purges at most one page trashed before `cutoff` and not under a legal hold (a leaf
    /// first). `None` when nothing is due; otherwise what erasing its files did.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn purge_one(
        &self,
        cx: &Ctx,
        cutoff: Timestamp,
        held: &[Uuid],
    ) -> Result<Option<FilesErasure>, Failure> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        let due: Option<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT n.id, n.space_id FROM notes.note n
             WHERE (n.purge_claimed_at IS NOT NULL OR n.deleted_at < $1) AND n.id <> ALL($2)
               AND NOT EXISTS (SELECT 1 FROM notes.note c WHERE c.parent_id = n.id)
             ORDER BY n.purge_claimed_at IS NULL, n.deleted_at, n.id LIMIT 1",
        )
        .bind(cutoff)
        .bind(held)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let Some((id, space)) = due else {
            return Ok(None);
        };
        self.purge_page(cx, id, space, Some(cutoff)).await
    }

    /// Purges at most one page of `space` that is no page's parent and not under a legal hold,
    /// whatever its age or trash state (the erased person's private space). `None` when no such
    /// page is left.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn purge_forced(
        &self,
        cx: &Ctx,
        space: Uuid,
        held: &[Uuid],
    ) -> Result<Option<FilesErasure>, Failure> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await?;
        let leaf: Option<Uuid> = sqlx::query_scalar(
            "SELECT n.id FROM notes.note n
             WHERE n.space_id = $1 AND n.id <> ALL($2)
               AND NOT EXISTS (SELECT 1 FROM notes.note c WHERE c.parent_id = n.id)
             ORDER BY n.purge_claimed_at IS NULL, n.id LIMIT 1",
        )
        .bind(space)
        .bind(held)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        let Some(id) = leaf else {
            return Ok(None);
        };
        // A page that vanished in between is simply not found again; the next call moves on.
        Ok(self
            .purge_page(cx, id, space, None)
            .await?
            .or(Some(FilesErasure::default())))
    }

    async fn purge_page(
        &self,
        cx: &Ctx,
        id: Uuid,
        space: Uuid,
        cutoff: Option<Timestamp>,
    ) -> Result<Option<FilesErasure>, Failure> {
        // (1) Claim.
        let (service, caller) = (self.clone(), cx.clone());
        let claimed = retry_tx(
            &self.deps.db,
            SCHEMA,
            cx,
            &RetryPolicy::default(),
            move |tx| {
                let (service, cx) = (service.clone(), caller.clone());
                Box::pin(async move { service.claim_in(tx, &cx, id, space, cutoff).await })
            },
        )
        .await?;
        if !claimed {
            // Restored, purged by someone else or no longer due in the meantime.
            return Ok(Some(FilesErasure::default()));
        }
        // (2) The attachments, with no transaction open. An error fails the job; the claim stays.
        let files = self
            .deps
            .files_eraser
            .erase_owners(&[id])
            .await
            .map_err(|e| Failure::Error(unavailable(e)))?;
        // (3) Finish.
        let service = self.clone();
        retry_tx(
            &self.deps.db,
            SCHEMA,
            cx,
            &RetryPolicy::default(),
            move |tx| {
                let service = service.clone();
                Box::pin(async move { service.finish_in(tx, id, space).await })
            },
        )
        .await?;
        Ok(Some(files))
    }

    /// Step 1. `cutoff` set: an unclaimed page must still be a due trashed leaf; `None`: any
    /// leaf of the space. A claimed page is due whatever its age and keeps its claim time.
    /// `false` when the page is not (or no longer) due.
    async fn claim_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
        space: Uuid,
        cutoff: Option<Timestamp>,
    ) -> Result<bool, Failure> {
        // Retention expiry and erasure of a private space run under a purge fence too.
        crate::fence::exempt(tx).await?;
        page_sql::lock_tree(tx, &[space]).await?;
        let due: Option<(Option<Timestamp>, Option<Timestamp>)> = sqlx::query_as(
            "SELECT n.deleted_at, n.purge_claimed_at FROM notes.note n
             WHERE n.id = $1
               AND (n.purge_claimed_at IS NOT NULL OR $2::timestamptz IS NULL OR n.deleted_at < $2)
               AND NOT EXISTS (SELECT 1 FROM notes.note c WHERE c.parent_id = n.id)
             FOR UPDATE OF n",
        )
        .bind(id)
        .bind(cutoff)
        .fetch_optional(&mut **tx)
        .await?;
        let Some((deleted_at, claimed_at)) = due else {
            return Ok(false);
        };
        if claimed_at.is_some() {
            return Ok(true);
        }
        let now = cx.now();
        if deleted_at.is_none() {
            // A live page of an erased person's private space: a batch of one in the trash. The
            // graph purges deleted entities only, and its readers of live pages stop seeing it.
            sqlx::query(
                "UPDATE notes.note SET deleted_at = $2, trash_batch = id, purge_claimed_at = $2
                 WHERE id = $1",
            )
            .bind(id)
            .bind(now)
            .execute(&mut **tx)
            .await?;
            // The page left the live set: open sessions on it are re-evaluated at commit (ADR-0032).
            page_sql::notify_note(tx, id).await?;
            match self.deps.graph.delete(tx, id).await {
                Ok(())
                | Err(
                    wrapt_graph::GraphError::NotFound | wrapt_graph::GraphError::InvalidState(_),
                ) => {}
                Err(other) => return Err(other.into()),
            }
        } else {
            sqlx::query("UPDATE notes.note SET purge_claimed_at = $2 WHERE id = $1")
                .bind(id)
                .bind(now)
                .execute(&mut **tx)
                .await?;
        }
        Ok(true)
    }

    /// Step 3: deletes the claimed page and everything of it. A page that is gone (another
    /// sweeper finished it) is not an error.
    async fn finish_in(&self, tx: &mut Tx, id: Uuid, space: Uuid) -> Result<(), Failure> {
        crate::fence::exempt(tx).await?;
        page_sql::lock_tree(tx, &[space]).await?;
        let claimed: Option<Uuid> = sqlx::query_scalar(
            "SELECT n.id FROM notes.note n WHERE n.id = $1 AND n.purge_claimed_at IS NOT NULL
             FOR UPDATE OF n",
        )
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?;
        if claimed.is_none() {
            return Ok(());
        }
        let row = page_sql::row(tx, id)
            .await?
            .ok_or_else(|| unavailable("a page vanished inside its transaction"))?;
        let kind = sqlx::query_scalar::<_, String>("SELECT kind FROM notes.space WHERE id = $1")
            .bind(space)
            .fetch_one(&mut **tx)
            .await?;
        let kind = wrapt_notes_api::SpaceKind::parse(&kind)
            .ok_or_else(|| unavailable("an unknown space kind"))?;
        // A claimed page is always trashed, so it has a batch.
        let batch = row
            .trash_batch
            .ok_or_else(|| unavailable("a claimed page without a batch"))?;
        let pages: i64 =
            sqlx::query_scalar("SELECT count(*) FROM notes.note WHERE trash_batch = $1")
                .bind(batch)
                .fetch_one(&mut **tx)
                .await?;
        for table in OWNED_TABLES {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM {table} WHERE note_id = $1"
            )))
            .bind(id)
            .execute(&mut **tx)
            .await?;
        }
        match self.deps.graph.purge(tx, id).await {
            Ok(()) | Err(wrapt_graph::GraphError::NotFound) => {}
            Err(other) => return Err(other.into()),
        }
        self.emit_note(
            tx,
            NOTE_PURGED,
            &row,
            kind,
            &NoteTrashBatchV1 { batch, pages },
            row_acl(&row)?,
            None,
        )
        .await?;
        sqlx::query("DELETE FROM notes.note WHERE id = $1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }
}
