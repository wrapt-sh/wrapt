//! The system purge of one file (CC1b plan D5): deleted at once, with the purge claimed and
//! every key put in the cleanup ledger, so `files.sweep` removes the bytes on its next run.

use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::FieldError;
use wrapt_files_api::{FilesError, PurgeOutcome, PurgeProgress};

use crate::error;
use crate::repo::{self, Reason};
use crate::service::{Files, plus};

#[derive(Debug, Clone, FromRow)]
struct OpenAttempt {
    bucket: String,
    key: String,
    upload_id: String,
}

impl Files {
    pub(crate) async fn purge_impl(
        &self,
        cx: &Ctx,
        file_id: Uuid,
    ) -> Result<PurgeOutcome, FilesError> {
        self.guard()?;
        if !cx.principal().is_system() {
            return Err(FilesError::Forbidden);
        }
        let now = cx.now();
        let mut tx = self.begin(cx).await?;
        let row = repo::select_object_admin(&mut tx, file_id, &["pending", "ready", "deleted"])
            .await?
            .ok_or(FilesError::NotFound)?;
        if row.legal_hold {
            return Ok(PurgeOutcome::Held);
        }
        if row.purge_claimed_at.is_some() {
            // Already claimed: the ledger or the store finishes it.
            return Ok(PurgeOutcome::Purged);
        }
        // Uploads still open for the row end here; the ledger aborts them again until the store
        // no longer knows them.
        let open: Vec<OpenAttempt> = sqlx::query_as(
            "UPDATE files.ingest_attempt SET state = 'aborted', updated_at = $2 \
             WHERE object_id = $1 AND state = 'open' RETURNING bucket, key, upload_id",
        )
        .bind(file_id)
        .bind(now)
        .fetch_all(&mut *tx)
        .await
        .map_err(error::sql)?;
        for a in &open {
            repo::ledger_insert(
                &mut tx,
                &a.bucket,
                &a.key,
                Some(file_id),
                Some(&a.upload_id),
                now,
                Reason::Superseded,
            )
            .await?;
        }
        // A browser upload still pending for the row: the issued URL can still write the staging
        // key, and a multipart upload can still take parts. The upload ends here (it can no
        // longer be completed) and its key goes to the ledger, for a single upload until the
        // URL and the settle time are over, for a multipart one with its upload id.
        let upload: Option<(String, Option<String>, wrapt_core::Timestamp)> = sqlx::query_as(
            "DELETE FROM files.upload WHERE object_id = $1 \
             RETURNING mode, multipart_id, url_expires_at",
        )
        .bind(file_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(error::sql)?;
        if let Some((mode, multipart_id, url_expires_at)) = upload {
            let (upload_id, not_before) = if mode == "single" {
                (None, plus(url_expires_at, self.settle()).max(now))
            } else {
                (multipart_id, now)
            };
            repo::ledger_insert(
                &mut tx,
                &row.bucket,
                &row.key,
                Some(file_id),
                upload_id.as_deref(),
                not_before,
                Reason::Erased,
            )
            .await?;
        }
        // Completion attempts of a browser upload (a private copy of the staging bytes, possibly
        // left by a crashed completion): the row ends here and its key goes to the ledger, due
        // once the attempt would be settled, so the purge stays pending (the ledger holds the
        // object) until the copy is deleted.
        let attempts: Vec<(String, String, wrapt_core::Timestamp)> = sqlx::query_as(
            "DELETE FROM files.attempt WHERE object_id = $1 RETURNING bucket, key, started_at",
        )
        .bind(file_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(error::sql)?;
        for (bucket, key, started_at) in &attempts {
            repo::ledger_insert(
                &mut tx,
                bucket,
                key,
                Some(file_id),
                None,
                plus(*started_at, self.settle()).max(now),
                Reason::Erased,
            )
            .await?;
        }
        // Published bytes: the key goes to the ledger and the purge is claimed, which no legal
        // hold can undo afterwards. A row that never became ready has no bytes of its own.
        let claim = row.ready_at.is_some();
        if claim {
            repo::ledger_insert(
                &mut tx,
                &row.bucket,
                &row.key,
                Some(file_id),
                None,
                now,
                Reason::Deleted,
            )
            .await?;
        }
        sqlx::query(
            "UPDATE files.object SET status = 'deleted', deleted_at = COALESCE(deleted_at, $2), \
             purge_claimed_at = CASE WHEN $3 THEN COALESCE(purge_claimed_at, $2) \
                                     ELSE purge_claimed_at END, \
             updated_at = $2 WHERE id = $1",
        )
        .bind(file_id)
        .bind(now)
        .bind(claim)
        .execute(&mut *tx)
        .await
        .map_err(error::sql)?;
        Self::commit(tx).await?;
        Ok(PurgeOutcome::Purged)
    }

    pub(crate) async fn purge_owner_prefix_impl(
        &self,
        cx: &Ctx,
        prefix: &str,
    ) -> Result<PurgeProgress, FilesError> {
        self.guard()?;
        if !cx.principal().is_system() {
            return Err(FilesError::Forbidden);
        }
        if !prefix.ends_with('/') {
            return Err(FilesError::Invalid(vec![FieldError::new(
                "/prefix",
                "invalid",
                "the prefix must end with `/`",
            )]));
        }
        // Files to purge: not held, no purge claimed yet, and not a never-published row that an
        // earlier purge already deleted. Each purge is its own transaction (`purge_impl`).
        let mut after = Uuid::nil();
        loop {
            let ids: Vec<Uuid> = {
                let mut tx = self.begin(cx).await?;
                let ids = sqlx::query_scalar(
                    "SELECT id FROM files.object \
                     WHERE starts_with(owner_prefix, $1) AND id > $2 \
                       AND NOT legal_hold AND purge_claimed_at IS NULL \
                       AND status IN ('pending', 'ready', 'deleted') \
                       AND NOT (status = 'deleted' AND ready_at IS NULL) \
                     ORDER BY id LIMIT 200",
                )
                .bind(prefix)
                .bind(after)
                .fetch_all(&mut *tx)
                .await
                .map_err(error::sql)?;
                tx.rollback().await.map_err(|e| error::internal(&e))?;
                ids
            };
            let Some(last) = ids.last().copied() else {
                break;
            };
            after = last;
            for id in ids {
                match self.purge_impl(cx, id).await {
                    // Held in the meantime: counted below. Gone: nothing to do.
                    Ok(_) | Err(FilesError::NotFound) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        let mut tx = self.begin(cx).await?;
        let (remaining, held): (i64, i64) = sqlx::query_as(
            "SELECT \
               count(*) FILTER (WHERE NOT o.legal_hold AND \
                 ((o.ready_at IS NOT NULL AND o.purged_at IS NULL) \
                  OR EXISTS (SELECT 1 FROM files.cleanup c WHERE c.object_id = o.id))), \
               count(*) FILTER (WHERE o.legal_hold AND o.purged_at IS NULL) \
             FROM files.object o WHERE starts_with(o.owner_prefix, $1)",
        )
        .bind(prefix)
        .fetch_one(&mut *tx)
        .await
        .map_err(error::sql)?;
        tx.rollback().await.map_err(|e| error::internal(&e))?;
        Ok(PurgeProgress {
            remaining: u64::try_from(remaining).unwrap_or(0),
            held: u64::try_from(held).unwrap_or(0),
        })
    }
}
