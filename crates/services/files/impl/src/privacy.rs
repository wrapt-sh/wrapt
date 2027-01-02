//! The files service's C15 privacy handler (ADR-0019, plan D11 "files") and its owner erasure
//! (plan D12, section 2a): erasure by owner and the scheduling of soft-deleted content. System
//! callers only; it works by owner id whatever the owner's graph state (active,
//! archived, deleted, merged, purged or erased) because it needs neither the graph nor an ACL,
//! and it emits no event (the owners may no longer exist; ADR-0019's report carries the counts).
//!
//! # Erasure, claim first
//! 1. **Claim** (one short transaction): every object row of the owners is locked `FOR UPDATE`,
//!    held files included, so no hold can change during the call. Each file *not* on hold gets
//!    `purge_claimed_at`, is redacted (`status = 'deleted'`, `filename = 'erased'`, no `sha256`),
//!    loses its upload row and has every key it knows ledgered (`erased`): its `key`, its attempt
//!    keys (now), its staging key until the issued URL and `settle` are over, its multipart key
//!    with the upload id. From that commit on the purge is irreversible: a hold is refused.
//! 2. **Store work** (no transaction): pending multipart uploads are aborted, every version of the
//!    claimed files' keys is deleted, and the **owner-prefix sweep** lists
//!    `<module>/<entity type>/<owner id>/` and deletes every version of the keys whose
//!    `<file id>` segment is a claimed file or names no `files.object` row (an orphan, such as a
//!    server copy that landed late). The prefix is stored on the file row (`owner_prefix`), and
//!    every key the sweep finds is put in the ledger before it is
//!    deleted. Keys of held files and of other, existing files (a newer upload) are never
//!    touched.
//! 3. **Record** (one short transaction): `purged_at` for each file whose content delete the store
//!    confirmed, and the drained ledger rows are dropped. Anything left stays in the ledger and
//!    the sweeper finishes it.
//!
//! The call is idempotent: a repeat repeats steps 2 and 3. It does not decide when a privacy
//! request is complete: the C15 handler reports the unfinished store work as `pending` and the
//! privacy service waits for it (section 2a). Bounds that remain are documented
//! there: a client write the store accepted before its URL expired can land later, and the
//! ledger entry and the bucket's lifecycle rules remove it.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::json;
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_files_api::{FilesError, OwnerErasure, RecordFiles};
use wrapt_graph::{EntityState, Graph};
use wrapt_privacy_api::{
    Category, CategoryUse, Cutoffs, Enforcement, EraseAction, EraseMode, EraseReport, ExpireReport,
    ExportBundle, ExportRow, ExportSection, Finding, LegalBasis, Phase, PrivacyCtx, PrivacyEntry,
    PrivacyError, PrivacyHandler, Redactor, Retention, RetentionRule, RowAcl, RowVisibility,
    SubjectIdentifiers,
};

use crate::config::FilesConfig;
use crate::repo::{self, Reason};
use crate::store::{ObjectStore, StoreError};
use crate::{FilesDeps, SCHEMA, error, keys};

/// The privacy operations of the files service.
#[derive(Clone)]
pub struct FilesPrivacy {
    db: Db,
    graph: Graph,
    store: Arc<dyn ObjectStore>,
    config: Arc<FilesConfig>,
}

impl std::fmt::Debug for FilesPrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilesPrivacy").finish_non_exhaustive()
    }
}

#[async_trait]
impl RecordFiles for FilesPrivacy {
    async fn erase(&self, cx: &Ctx, owners: &[Uuid]) -> Result<OwnerErasure, FilesError> {
        self.erase_owners(cx, owners).await
    }

    async fn retire(&self, cx: &Ctx, file: Uuid) -> Result<OwnerErasure, FilesError> {
        self.retire_file(cx, file).await
    }

    async fn is_image_of(
        &self,
        cx: &Ctx,
        file: Uuid,
        owner: &str,
        filename: &str,
    ) -> Result<bool, FilesError> {
        self.is_ready_image_of(cx, file, owner, filename).await
    }
}

/// An object row of an erased owner.
#[derive(Debug, Clone, FromRow)]
struct Object {
    id: Uuid,
    bucket: String,
    key: String,
    owner_prefix: String,
    legal_hold: bool,
    was_purged: bool,
}

#[derive(Debug, Clone, FromRow)]
struct UploadRow {
    object_id: Uuid,
    mode: String,
    multipart_id: Option<String>,
    url_expires_at: Timestamp,
}

#[derive(Debug, Clone, FromRow)]
struct AttemptRow {
    object_id: Uuid,
    bucket: String,
    key: String,
}

#[derive(Debug, Clone, FromRow)]
struct IngestRow {
    object_id: Uuid,
    bucket: String,
    key: String,
    upload_id: String,
}

/// A claimed file and what the store work has to do for it.
#[derive(Debug, Clone)]
struct Claimed {
    id: Uuid,
    bucket: String,
    /// The published (or staging, or multipart) key; `None` when its purge was already recorded.
    key: Option<String>,
    /// The upload id of a pending multipart upload.
    multipart_id: Option<String>,
    attempts: Vec<String>,
}

/// What the claim transaction decided.
struct Claim {
    claimed: Vec<Claimed>,
    held: u64,
    /// `(bucket, owner prefix)` of every owner that has keys.
    prefixes: BTreeSet<(String, String)>,
    /// Ids of files claimed or earlier claimed: their keys may be deleted by the prefix sweep.
    claimed_ids: HashSet<Uuid>,
}

/// Which keys the store confirmed gone.
#[derive(Default)]
struct Outcome {
    /// `(bucket, key)` deleted.
    deleted: BTreeSet<(String, String)>,
    /// Files whose content delete is confirmed.
    purged: Vec<Uuid>,
    pending: u64,
}

fn require_system(cx: &Ctx) -> Result<(), FilesError> {
    if cx.principal().is_system() {
        Ok(())
    } else {
        Err(FilesError::Forbidden)
    }
}

fn plus(ts: Timestamp, secs: u64) -> Timestamp {
    let secs = i64::try_from(secs).unwrap_or(i64::MAX / 4);
    Timestamp::from_jiff(
        ts.as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(secs))
            .unwrap_or(jiff::Timestamp::MAX),
    )
}

/// The `<file id>` segment (the fifth) of a key under an owner prefix, whatever follows it.
fn file_segment(key: &str) -> Option<Uuid> {
    key.split('/').nth(4).and_then(|s| Uuid::parse_str(s).ok())
}

impl FilesPrivacy {
    /// The handler, built from the service's dependencies.
    #[must_use]
    pub fn new(deps: FilesDeps) -> Self {
        Self {
            db: deps.db,
            graph: deps.graph,
            store: deps.store,
            config: deps.config,
        }
    }

    async fn begin(&self, cx: &Ctx) -> Result<Tx, FilesError> {
        Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| error::internal(&e))
    }

    async fn commit(tx: Tx) -> Result<(), FilesError> {
        tx.commit().await.map_err(|e| error::internal(&e))
    }

    /// Erases every file of the given owners (see the module documentation).
    ///
    /// # Errors
    /// `Forbidden` for a caller that is not the system; `Internal` or `Unavailable` for a
    /// database failure. A store failure is not an error: it is reported in
    /// [`OwnerErasure::purge_pending`] and finished by the sweeper.
    #[tracing::instrument(skip_all, fields(owners = owner_ids.len()))]
    pub async fn erase_owners(
        &self,
        cx: &Ctx,
        owner_ids: &[Uuid],
    ) -> Result<OwnerErasure, FilesError> {
        require_system(cx)?;
        if owner_ids.is_empty() {
            return Ok(OwnerErasure::default());
        }
        let now = cx.now();
        let claim = self.claim(cx, owner_ids, false, now).await?;
        let outcome = self.delete_in_store(cx, &claim, now).await;
        self.record(cx, &claim, outcome, now).await
    }

    /// Retires one file by id, the way [`FilesPrivacy::erase_owners`] erases an owner's files:
    /// a file under a legal hold is kept and reported, store work that does not finish is left
    /// to the ledger and the sweeper, and the call is idempotent. Other files of the same owner
    /// are not touched.
    ///
    /// # Errors
    /// `Forbidden` for a caller that is not the system; `Internal` or `Unavailable` for a
    /// database failure.
    #[tracing::instrument(skip_all)]
    pub async fn retire_file(&self, cx: &Ctx, file_id: Uuid) -> Result<OwnerErasure, FilesError> {
        require_system(cx)?;
        let now = cx.now();
        let claim = self.claim(cx, &[file_id], true, now).await?;
        let outcome = self.delete_in_store(cx, &claim, now).await;
        self.record(cx, &claim, outcome, now).await
    }

    /// Whether `file_id` is a finished generated image of `owner_ref` named `filename`: purpose
    /// `image`, status `ready` (so not retired or pending). Callers use it to refuse a file id
    /// that does not belong to them before storing or retiring it.
    ///
    /// # Errors
    /// `Forbidden` for a caller that is not the system; `Internal` or `Unavailable` for a
    /// database failure.
    #[tracing::instrument(skip_all)]
    pub async fn is_ready_image_of(
        &self,
        cx: &Ctx,
        file_id: Uuid,
        owner_ref: &str,
        filename: &str,
    ) -> Result<bool, FilesError> {
        require_system(cx)?;
        let mut tx = self.begin(cx).await?;
        let found: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM files.object WHERE id = $1 AND owner_ref = $2 \
             AND purpose = 'image' AND filename = $3 AND status = 'ready')",
        )
        .bind(file_id)
        .bind(owner_ref)
        .bind(filename)
        .fetch_one(&mut *tx)
        .await
        .map_err(error::sql)?;
        tx.rollback().await.map_err(|e| error::internal(&e))?;
        Ok(found)
    }

    /// Those of `ids` (of files when `by_file`, otherwise of records) whose files belong to records
    /// of `module`.
    ///
    /// # Errors
    /// `Internal` or `Unavailable` for a database failure.
    pub async fn of_module(
        &self,
        cx: &Ctx,
        module: &str,
        ids: &[Uuid],
        by_file: bool,
    ) -> Result<Vec<Uuid>, FilesError> {
        let select = if by_file {
            "SELECT id FROM files.object WHERE id = ANY($1) AND starts_with(owner_prefix, $2)"
        } else {
            "SELECT DISTINCT owner_id FROM files.object \
             WHERE owner_id = ANY($1) AND starts_with(owner_prefix, $2)"
        };
        let mut tx = self.begin(cx).await?;
        let found = sqlx::query_scalar(select)
            .bind(ids)
            .bind(format!("{module}/"))
            .fetch_all(&mut *tx)
            .await
            .map_err(error::sql)?;
        tx.rollback().await.map_err(|e| error::internal(&e))?;
        Ok(found)
    }

    // ------------------------------------------------------------------ 1. claim

    async fn claim(
        &self,
        cx: &Ctx,
        owner_ids: &[Uuid],
        by_file: bool,
        now: Timestamp,
    ) -> Result<Claim, FilesError> {
        let owners = owner_ids.to_vec();
        let mut tx = self.begin(cx).await?;
        // `owner_ids` are file ids when `by_file` (a single retired file).
        let select = if by_file {
            "SELECT id, bucket, key, owner_prefix, legal_hold, purged_at IS NOT NULL AS was_purged \
             FROM files.object WHERE id = ANY($1) ORDER BY id FOR UPDATE"
        } else {
            "SELECT id, bucket, key, owner_prefix, legal_hold, purged_at IS NOT NULL AS was_purged \
             FROM files.object WHERE owner_id = ANY($1) ORDER BY id FOR UPDATE"
        };
        let objects: Vec<Object> = sqlx::query_as(select)
            .bind(&owners)
            .fetch_all(&mut *tx)
            .await
            .map_err(error::sql)?;
        let held = objects.iter().filter(|o| o.legal_hold).count() as u64;
        let objects: Vec<Object> = objects.into_iter().filter(|o| !o.legal_hold).collect();
        let ids: Vec<Uuid> = objects.iter().map(|o| o.id).collect();

        let uploads: Vec<UploadRow> = sqlx::query_as(
            "DELETE FROM files.upload WHERE object_id = ANY($1) \
             RETURNING object_id, mode, multipart_id, url_expires_at",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(error::sql)?;
        let attempts: Vec<AttemptRow> = sqlx::query_as(
            "DELETE FROM files.attempt WHERE object_id = ANY($1) \
             RETURNING object_id, bucket, key",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(error::sql)?;
        // Open server-side ingests of the claimed files end here: their uploads are aborted by the
        // ledger (the prefix sweep removes what they wrote).
        let ingests: Vec<IngestRow> = sqlx::query_as(
            "UPDATE files.ingest_attempt SET state = 'aborted', updated_at = $2 \
             WHERE object_id = ANY($1) AND state = 'open' \
             RETURNING object_id, bucket, key, upload_id",
        )
        .bind(&ids)
        .bind(now)
        .fetch_all(&mut *tx)
        .await
        .map_err(error::sql)?;
        for ingest in &ingests {
            repo::ledger_insert(
                &mut tx,
                &ingest.bucket,
                &ingest.key,
                Some(ingest.object_id),
                Some(&ingest.upload_id),
                now,
                Reason::Erased,
            )
            .await?;
        }
        sqlx::query(
            "UPDATE files.object SET purge_claimed_at = COALESCE(purge_claimed_at, $2), \
             status = 'deleted', deleted_at = COALESCE(deleted_at, $2), filename = 'erased', \
             sha256 = NULL, updated_at = $2 WHERE id = ANY($1)",
        )
        .bind(&ids)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(error::sql)?;

        let mut prefixes = BTreeSet::new();
        let mut claimed = Vec::with_capacity(objects.len());
        for object in &objects {
            let upload = uploads.iter().find(|u| u.object_id == object.id);
            let mine: Vec<&AttemptRow> = attempts
                .iter()
                .filter(|a| a.object_id == object.id)
                .collect();
            let mut multipart_id = None;
            if !object.was_purged {
                // A single upload's key is the staging key: the issued URL can still write it.
                let (upload_id, not_before) = match upload {
                    Some(u) if u.mode == "single" => {
                        (None, plus(u.url_expires_at, self.config.settle_s).max(now))
                    }
                    Some(u) => (u.multipart_id.clone(), now),
                    None => (None, now),
                };
                repo::ledger_insert(
                    &mut tx,
                    &object.bucket,
                    &object.key,
                    Some(object.id),
                    upload_id.as_deref(),
                    not_before,
                    Reason::Erased,
                )
                .await?;
                multipart_id = upload_id;
            }
            for attempt in &mine {
                repo::ledger_insert(
                    &mut tx,
                    &attempt.bucket,
                    &attempt.key,
                    Some(object.id),
                    None,
                    now,
                    Reason::Erased,
                )
                .await?;
            }
            // The owner's prefix is stored on the row: it does not depend on the owner's graph
            // state or on which keys the file still carries.
            prefixes.insert((object.bucket.clone(), object.owner_prefix.clone()));
            claimed.push(Claimed {
                id: object.id,
                bucket: object.bucket.clone(),
                key: (!object.was_purged).then(|| object.key.clone()),
                multipart_id,
                attempts: mine.iter().map(|a| a.key.clone()).collect(),
            });
        }
        Self::commit(tx).await?;
        Ok(Claim {
            claimed_ids: ids.into_iter().collect(),
            claimed,
            held,
            prefixes,
        })
    }

    // ------------------------------------------------------------------ 2. the store

    async fn delete_key(&self, bucket: &str, key: &str) -> bool {
        match crate::store::delete_key_or_prefix(self.store.as_ref(), bucket, key).await {
            Ok(_) => true,
            Err(e) => {
                tracing::warn!(error = %e, "files privacy: a delete failed; the ledger keeps the key");
                false
            }
        }
    }

    async fn delete_in_store(&self, cx: &Ctx, claim: &Claim, now: Timestamp) -> Outcome {
        let mut outcome = Outcome::default();
        for file in &claim.claimed {
            let mut confirmed = true;
            if let (Some(key), Some(upload)) = (&file.key, &file.multipart_id) {
                // A part upload in progress can succeed after an abort: the file counts as gone
                // only when the store no longer knows the upload; otherwise the sweeper repeats.
                if let Err(e) = self.store.abort_multipart(&file.bucket, key, upload).await {
                    tracing::warn!(error = %e, "files privacy: an abort failed");
                    confirmed = false;
                } else {
                    confirmed = matches!(
                        self.store.list_parts(&file.bucket, key, upload).await,
                        Err(StoreError::NoSuchUpload)
                    );
                }
            }
            if let Some(key) = &file.key {
                if self.delete_key(&file.bucket, key).await {
                    if confirmed {
                        outcome.deleted.insert((file.bucket.clone(), key.clone()));
                    }
                } else {
                    confirmed = false;
                }
            }
            for key in &file.attempts {
                if self.delete_key(&file.bucket, key).await {
                    outcome.deleted.insert((file.bucket.clone(), key.clone()));
                }
            }
            // The staging key may have been written again by a late PUT; best effort.
            self.delete_key(&file.bucket, &keys::staging_key(file.id))
                .await;
            if confirmed {
                outcome.purged.push(file.id);
            } else {
                outcome.pending += 1;
            }
        }
        self.sweep_prefixes(cx, claim, now, &mut outcome).await;
        outcome
    }

    /// Deletes what sits under the owners' prefixes and belongs to a claimed file or to no file.
    async fn sweep_prefixes(&self, cx: &Ctx, claim: &Claim, now: Timestamp, outcome: &mut Outcome) {
        for (bucket, prefix) in &claim.prefixes {
            let listed = match self.store.list_keys(bucket, prefix).await {
                Ok(keys) => keys,
                Err(e) => {
                    tracing::warn!(error = %e, "files privacy: a listing failed");
                    outcome.pending += 1;
                    continue;
                }
            };
            let candidates: Vec<Uuid> = listed.iter().filter_map(|k| file_segment(k)).collect();
            let Ok(known) = self.existing_files(cx, &candidates).await else {
                outcome.pending += 1;
                continue;
            };
            let doomed: Vec<String> = listed
                .into_iter()
                .filter(|key| match file_segment(key) {
                    Some(id) => claim.claimed_ids.contains(&id) || !known.contains(&id),
                    None => true,
                })
                .collect();
            if doomed.is_empty() {
                continue;
            }
            // Ledger first: a delete that fails (or a crash) leaves the row for the sweeper.
            if self
                .ledger_discovered(cx, bucket, &doomed, claim, now)
                .await
                .is_err()
            {
                outcome.pending += doomed.len() as u64;
                continue;
            }
            for key in doomed {
                if self.delete_key(bucket, &key).await {
                    outcome.deleted.insert((bucket.clone(), key));
                } else {
                    outcome.pending += 1;
                }
            }
        }
    }

    /// Puts keys the prefix sweep found in the ledger (`erased`, due now), in one transaction.
    /// A key of a claimed file names that file; any other (an orphan) names none.
    async fn ledger_discovered(
        &self,
        cx: &Ctx,
        bucket: &str,
        doomed: &[String],
        claim: &Claim,
        now: Timestamp,
    ) -> Result<(), FilesError> {
        let mut tx = self.begin(cx).await?;
        for key in doomed {
            let object_id = file_segment(key).filter(|id| claim.claimed_ids.contains(id));
            repo::ledger_insert(&mut tx, bucket, key, object_id, None, now, Reason::Erased).await?;
        }
        Self::commit(tx).await
    }

    /// The ids among `ids` that have a `files.object` row (rows are never deleted).
    async fn existing_files(&self, cx: &Ctx, ids: &[Uuid]) -> Result<HashSet<Uuid>, FilesError> {
        let mut tx = self.begin(cx).await?;
        let rows: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM files.object WHERE id = ANY($1)")
            .bind(ids)
            .fetch_all(&mut *tx)
            .await
            .map_err(error::sql)?;
        Self::commit(tx).await?;
        Ok(rows.into_iter().collect())
    }

    // ------------------------------------------------------------------ 3. record

    async fn record(
        &self,
        cx: &Ctx,
        claim: &Claim,
        outcome: Outcome,
        now: Timestamp,
    ) -> Result<OwnerErasure, FilesError> {
        let mut tx = self.begin(cx).await?;
        sqlx::query(
            "UPDATE files.object SET purged_at = COALESCE(purged_at, $2) WHERE id = ANY($1)",
        )
        .bind(&outcome.purged)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(error::sql)?;
        // Drop the drained ledger rows; a row tracked until later (a staging key) stays.
        let mut by_bucket: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (bucket, key) in &outcome.deleted {
            by_bucket.entry(bucket).or_default().push(key);
        }
        for (bucket, keys) in by_bucket {
            sqlx::query(
                "DELETE FROM files.cleanup WHERE bucket = $1 AND key = ANY($2) AND not_before <= $3",
            )
            .bind(bucket)
            .bind(keys)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(error::sql)?;
        }
        let ids: Vec<Uuid> = claim.claimed_ids.iter().copied().collect();
        let tracked_until: Option<Timestamp> = sqlx::query_scalar(
            "SELECT max(not_before) FROM files.cleanup WHERE object_id = ANY($1)",
        )
        .bind(&ids)
        .fetch_one(&mut *tx)
        .await
        .map_err(error::sql)?;
        Self::commit(tx).await?;
        Ok(OwnerErasure {
            erased: ids.len() as u64,
            retained_on_hold: claim.held,
            purge_pending: outcome.pending,
            tracked_until,
        })
    }

    // ------------------------------------------------------------------ expire

    /// Puts the `key` of every file deleted before `cutoff`, not on hold (neither the file nor
    /// its owner, `held_owners`) and without a purge claim, in the ledger (`deleted`, due now);
    /// the sweeper's durable claim does the rest. Idempotent. Returns how many files were
    /// scheduled.
    ///
    /// # Errors
    /// `Forbidden` for a caller that is not the system; `Internal` or `Unavailable` for a
    /// database failure.
    #[tracing::instrument(skip_all)]
    pub async fn schedule_deleted(
        &self,
        cx: &Ctx,
        cutoff: Timestamp,
        held_owners: &[Uuid],
    ) -> Result<u64, FilesError> {
        require_system(cx)?;
        let now = cx.now();
        let mut scheduled = 0u64;
        loop {
            let mut tx = self.begin(cx).await?;
            let done = sqlx::query(
                "WITH due AS (SELECT o.id, o.bucket, o.key FROM files.object o \
                              WHERE o.status = 'deleted' AND o.deleted_at < $1 \
                                AND NOT o.legal_hold AND o.purge_claimed_at IS NULL \
                                AND NOT (o.owner_id = ANY($3)) \
                                AND NOT EXISTS (SELECT 1 FROM files.cleanup c \
                                                WHERE c.bucket = o.bucket AND c.key = o.key) \
                              ORDER BY o.id LIMIT 1000 FOR UPDATE OF o SKIP LOCKED) \
                 INSERT INTO files.cleanup (bucket, key, object_id, multipart_id, not_before, reason) \
                 SELECT bucket, key, id, NULL, $2, 'deleted' FROM due \
                 ON CONFLICT (bucket, key) DO NOTHING",
            )
            .bind(cutoff)
            .bind(now)
            .bind(held_owners)
            .execute(&mut *tx)
            .await
            .map_err(error::sql)?
            .rows_affected();
            Self::commit(tx).await?;
            scheduled += done;
            if done < 1000 {
                return Ok(scheduled);
            }
        }
    }
}

// ------------------------------------------------------------------ the C15 handler

/// The module name of the entry.
pub const MODULE: &str = "files";

const OBJECT: &str = "files.object";

/// The files registry entry: every table of the `files` schema, the soft-delete rule and the
/// handler. The handler runs in phase 2: it purges the files of owners that other handlers have
/// already purged or erased.
#[must_use]
pub fn privacy_entry(handler: Arc<FilesPrivacy>) -> PrivacyEntry {
    PrivacyEntry::new(MODULE)
        .phase(Phase::Derived)
        .category(CategoryUse::new(
            Category::Work,
            "Store files attached to tasks, notes and other records: file name, size, type, owner and uploader",
            LegalBasis::LegitimateInterest,
            &[OBJECT],
        ))
        .not_personal(&[
            "files.upload",
            "files.attempt",
            "files.ingest_attempt",
            "files.cleanup",
            "files.media_revocation",
        ])
        .rule(
            RetentionRule::new(
                "files.ingest_attempt",
                Category::Work,
                "finished media ingest attempts",
                Retention::Days(30),
                Enforcement::ModuleJob(crate::retention::KIND),
            )
            .hold_exempt("not an entity"),
        )
        .rule(RetentionRule::new(
            "files.deleted",
            Category::Work,
            "bytes of soft-deleted files (the metadata row stays as a tombstone)",
            Retention::Days(30),
            Enforcement::Sweeper,
        ))
        .handler(handler)
}

fn forbid() -> PrivacyError {
    PrivacyError::Forbidden
}

fn unavailable(error: &FilesError) -> PrivacyError {
    match error {
        FilesError::Forbidden => PrivacyError::Forbidden,
        other => PrivacyError::Unavailable(other.to_string()),
    }
}

fn db(error: sqlx::Error) -> PrivacyError {
    unavailable(&error::sql(error))
}

fn len(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// The longest file name the table accepts, in characters.
const MAX_FILENAME_CHARS: usize = 255;

/// How many owner ids are looked up in the graph at once.
const OWNER_CHUNK: usize = 5_000;

#[derive(FromRow)]
struct NameRow {
    id: Uuid,
    owner_id: Uuid,
    filename: String,
    legal_hold: bool,
}

#[derive(FromRow)]
struct ExportRaw {
    id: Uuid,
    owner_id: Uuid,
    owner_ref: String,
    filename: String,
    size_bytes: Option<i64>,
    content_type: String,
    status: String,
    created_at: Timestamp,
}

impl FilesPrivacy {
    fn system(cx: &PrivacyCtx) -> Result<&Ctx, PrivacyError> {
        if cx.ctx.principal().is_system() {
            Ok(&cx.ctx)
        } else {
            Err(forbid())
        }
    }

    async fn begin_p(&self, cx: &PrivacyCtx) -> Result<Tx, PrivacyError> {
        let ctx = Self::system(cx)?;
        Tx::begin(&self.db, SCHEMA, ctx)
            .await
            .map_err(|e| unavailable(&error::internal(&e)))
    }

    /// Rows whose file name may contain an identifier (a superset; confirm with the redactor).
    async fn name_candidates(
        tx: &mut Tx,
        redactor: &Redactor,
        lock: bool,
    ) -> Result<Vec<NameRow>, PrivacyError> {
        if redactor.is_empty() {
            return Ok(Vec::new());
        }
        let sql = if lock {
            "SELECT id, owner_id, filename, legal_hold FROM files.object \
             WHERE filename ILIKE ANY($1) ORDER BY id FOR UPDATE"
        } else {
            "SELECT id, owner_id, filename, legal_hold FROM files.object \
             WHERE filename ILIKE ANY($1) ORDER BY id"
        };
        let rows: Vec<NameRow> = sqlx::query_as(sql)
            .bind(redactor.like_patterns())
            .fetch_all(&mut **tx)
            .await
            .map_err(db)?;
        Ok(rows
            .into_iter()
            .filter(|r| redactor.matches(&r.filename))
            .collect())
    }

    /// The owners whose entity is purged or erased and that still have files not purged, not
    /// counting owners under a legal hold.
    async fn owners_to_purge(&self, cx: &PrivacyCtx) -> Result<Vec<Uuid>, PrivacyError> {
        let mut tx = self.begin_p(cx).await?;
        let candidates: Vec<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT owner_id FROM files.object WHERE purged_at IS NULL ORDER BY 1",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let mut owners = Vec::new();
        for chunk in candidates.chunks(OWNER_CHUNK) {
            let states = self
                .graph
                .entity_states(&mut tx, chunk)
                .await
                .map_err(|e| unavailable(&error::internal(&e)))?;
            owners.extend(chunk.iter().copied().filter(|id| {
                matches!(
                    states.get(id),
                    Some(EntityState::Purged | EntityState::Erased)
                ) && !cx.holds.is_held(*id)
            }));
        }
        tx.rollback()
            .await
            .map_err(|e| unavailable(&error::internal(&e)))?;
        Ok(owners)
    }

    /// Files of `owners` whose purge is claimed but whose bytes the store has not confirmed gone,
    /// and the latest time the ledger tracks them until.
    async fn pending_of(
        &self,
        cx: &PrivacyCtx,
        owners: &[Uuid],
    ) -> Result<(u64, Option<Timestamp>), PrivacyError> {
        let mut tx = self.begin_p(cx).await?;
        let pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM files.object WHERE owner_id = ANY($1) \
             AND purge_claimed_at IS NOT NULL AND purged_at IS NULL",
        )
        .bind(owners)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        let until: Option<Timestamp> = sqlx::query_scalar(
            "SELECT max(c.not_before) FROM files.cleanup c JOIN files.object o ON o.id = c.object_id \
             WHERE o.owner_id = ANY($1) AND o.purge_claimed_at IS NOT NULL AND o.purged_at IS NULL",
        )
        .bind(owners)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        tx.rollback()
            .await
            .map_err(|e| unavailable(&error::internal(&e)))?;
        Ok((u64::try_from(pending).unwrap_or(0), until))
    }
}

#[async_trait]
impl PrivacyHandler for FilesPrivacy {
    fn module(&self) -> &'static str {
        MODULE
    }

    async fn find(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<Vec<Finding>, PrivacyError> {
        let redactor = Redactor::new(s)?;
        let mut tx = self.begin_p(cx).await?;
        let created: i64 =
            sqlx::query_scalar("SELECT count(*) FROM files.object WHERE created_by = ANY($1)")
                .bind(&s.user_ids)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
        let text = Self::name_candidates(&mut tx, &redactor, false)
            .await?
            .len();
        tx.rollback()
            .await
            .map_err(|e| unavailable(&error::internal(&e)))?;
        let mut out = Vec::new();
        for (relation, n) in [
            ("created_by", u64::try_from(created).unwrap_or(0)),
            ("text", len(text)),
        ] {
            if n > 0 {
                out.push(Finding {
                    store: OBJECT.to_owned(),
                    relation: relation.to_owned(),
                    count: n,
                });
            }
        }
        Ok(out)
    }

    async fn export(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
    ) -> Result<ExportBundle, PrivacyError> {
        let mut tx = self.begin_p(cx).await?;
        let raws: Vec<ExportRaw> = sqlx::query_as(
            "SELECT id, owner_id, owner_ref, filename, size_bytes, content_type, status, created_at \
             FROM files.object WHERE created_by = ANY($1) ORDER BY created_at, id",
        )
        .bind(&s.user_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
        let mut bundle = ExportBundle::new(MODULE);
        if raws.is_empty() {
            tx.rollback()
                .await
                .map_err(|e| unavailable(&error::internal(&e)))?;
            return Ok(bundle);
        }
        let owner_ids: Vec<Uuid> = raws.iter().map(|r| r.owner_id).collect();
        let acls = self
            .graph
            .entity_acl_any(&mut tx, &owner_ids)
            .await
            .map_err(|e| unavailable(&error::internal(&e)))?;
        tx.rollback()
            .await
            .map_err(|e| unavailable(&error::internal(&e)))?;
        let rows = raws
            .into_iter()
            .map(|r| {
                // The owner's ACL; an owner the graph no longer knows is withheld from everyone.
                let acl = match acls.get(&r.owner_id) {
                    Some(e) => RowAcl {
                        visibility: match e.acl.visibility {
                            wrapt_authz::Visibility::Org => RowVisibility::Org,
                            wrapt_authz::Visibility::Restricted => RowVisibility::Restricted,
                        },
                        principals: e.acl.principals.clone(),
                        data_classes: e.classes.iter().collect(),
                        entity_id: Some(r.owner_id),
                    },
                    None => RowAcl {
                        visibility: RowVisibility::Restricted,
                        principals: Vec::new(),
                        data_classes: Vec::new(),
                        entity_id: Some(r.owner_id),
                    },
                };
                ExportRow {
                    acl: Some(acl),
                    data: json!({
                        "id": r.id,
                        "filename": r.filename,
                        "size_bytes": r.size_bytes,
                        "content_type": r.content_type,
                        "owner_ref": r.owner_ref,
                        "created_at": r.created_at,
                        "status": r.status,
                    }),
                }
            })
            .collect();
        bundle.sections.push(ExportSection {
            store: OBJECT.to_owned(),
            rows,
        });
        Ok(bundle)
    }

    async fn erase(
        &self,
        cx: &PrivacyCtx,
        s: &SubjectIdentifiers,
        _mode: EraseMode,
    ) -> Result<EraseReport, PrivacyError> {
        let ctx = Self::system(cx)?;
        let redactor = Redactor::new(s)?;
        let mut report = EraseReport::new();

        // 1. File names that carry an identifier. The extension survives when the match does
        //    not cover it.
        let mut tx = self.begin_p(cx).await?;
        let (mut redacted, mut kept) = (0u64, 0u64);
        for row in Self::name_candidates(&mut tx, &redactor, true).await? {
            if row.legal_hold || cx.holds.is_held(row.owner_id) {
                kept += 1;
                continue;
            }
            let Some(new) = redactor.redact(&row.filename) else {
                continue;
            };
            let new: String = new.chars().take(MAX_FILENAME_CHARS).collect();
            sqlx::query("UPDATE files.object SET filename = $2, updated_at = $3 WHERE id = $1")
                .bind(row.id)
                .bind(new)
                .bind(ctx.now())
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            redacted += 1;
        }
        tx.commit()
            .await
            .map_err(|e| unavailable(&error::internal(&e)))?;
        report.add(OBJECT, EraseAction::Redacted, redacted);
        let mut retained = kept;

        // 2. Files of owners that are gone: purge their bytes (idempotent).
        let owners = self.owners_to_purge(cx).await?;
        if !owners.is_empty() {
            let mut tx = self.begin_p(cx).await?;
            let fresh: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM files.object WHERE owner_id = ANY($1) \
                 AND purge_claimed_at IS NULL AND purged_at IS NULL AND NOT legal_hold",
            )
            .bind(&owners)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
            tx.rollback()
                .await
                .map_err(|e| unavailable(&error::internal(&e)))?;
            let done = self
                .erase_owners(ctx, &owners)
                .await
                .map_err(|e| unavailable(&e))?;
            report.add(
                OBJECT,
                EraseAction::Deleted,
                u64::try_from(fresh).unwrap_or(0),
            );
            retained += done.retained_on_hold;
            let (claimed, until) = self.pending_of(cx, &owners).await?;
            report.add_pending(
                OBJECT,
                claimed.max(done.purge_pending),
                until.or(done.tracked_until),
            );
        }
        if retained > 0 {
            report.add(
                OBJECT,
                EraseAction::Retained {
                    reason: "legal hold".to_owned(),
                },
                retained,
            );
        }
        Ok(report)
    }

    async fn expire(
        &self,
        cx: &PrivacyCtx,
        cutoffs: &Cutoffs,
    ) -> Result<ExpireReport, PrivacyError> {
        let ctx = Self::system(cx)?;
        let mut report = ExpireReport::new();
        if let Some(cutoff) = cutoffs.cutoff("files.deleted") {
            let held: Vec<Uuid> = cutoffs.holds.iter().collect();
            let scheduled = self
                .schedule_deleted(ctx, cutoff, &held)
                .await
                .map_err(|e| unavailable(&e))?;
            report.add("files.deleted", OBJECT, scheduled);
        }
        Ok(report)
    }
}
