//! Server-side streaming ingest (CC1b plan D5): a module's job streams a download into the
//! `media` bucket through a multipart upload, with memory bounded by one part.
//!
//! * The logical identity of an ingest is `(owner, ingest_ref)` where the ref is
//!   `<artefact>/<version>/<filename>`; one live `files.object` row per identity.
//! * Every attempt writes its **own key** (`<owner prefix><artefact>/<version>/<attempt id>/<filename>`)
//!   and is tracked in `files.ingest_attempt` right after `create_multipart`. Publication
//!   happens under the row lock and only for an attempt that is still `open` on a `pending` row,
//!   so cleaning up one attempt can never delete another attempt's bytes.
//! * An error aborts the attempt's upload and puts its key in the ledger; a cancelled call (the
//!   future dropped) runs no error branch and leaves its attempt `open` for the next attempt or
//!   the sweep to abort.
//! * **No database transaction is open while a store call runs or the body is read.**

use bytes::BytesMut;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::refs::Ref;
use wrapt_files_api::{
    CompletedPart, FileMeta, FilesError, IngestBody, IngestDraft, MAX_PARTS, Purpose,
};

use crate::repo::{self, Reason};
use crate::service::{Files, meta};
use crate::store::StoreError;
use crate::{error, keys};

/// Bytes at which the head of the body is sniffed, when a part is not full before.
const SNIFF_MIN: usize = 64;

/// An attempt's own coordinates.
#[derive(Debug, Clone)]
struct Attempt {
    id: Uuid,
    object_id: Uuid,
    bucket: String,
    key: String,
    upload_id: String,
}

/// An older open attempt of the same row.
#[derive(Debug, Clone, FromRow)]
struct StaleAttempt {
    bucket: String,
    key: String,
    upload_id: String,
}

/// What step 1 found.
enum Begun {
    /// The identity is already ready.
    Ready(Box<FileMeta>),
    /// Stream the body.
    Go(Go),
}

struct Go {
    object_id: Uuid,
    bucket: String,
    prefix: String,
    stale: Vec<StaleAttempt>,
}

/// What the stream phase measured.
struct Streamed {
    parts: Vec<CompletedPart>,
    size: u64,
    sha256: [u8; 32],
    content_type: String,
}

fn valid_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.contains("..")
        && s.bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
        && !s.bytes().all(|b| b == b'.')
}

fn validate(draft: &IngestDraft) -> Result<(), FilesError> {
    let mut errors = Vec::new();
    if draft.purpose != Purpose::Media {
        errors.push(("/purpose", "only the media purpose is ingested"));
    }
    for (pointer, value) in [
        ("/artefact", &draft.artefact),
        ("/version", &draft.version),
        ("/filename", &draft.filename),
    ] {
        if !valid_segment(value) {
            errors.push((
                pointer,
                "must be 1-128 characters of a-z, 0-9, '.', '_' and '-'",
            ));
        }
    }
    if draft.max_bytes == 0 {
        errors.push(("/max_bytes", "must be positive"));
    }
    match errors.split_first() {
        None => Ok(()),
        Some((first, rest)) => {
            let mut all = vec![wrapt_core::FieldError::new(first.0, "invalid", first.1)];
            all.extend(
                rest.iter()
                    .map(|e| wrapt_core::FieldError::new(e.0, "invalid", e.1)),
            );
            Err(FilesError::Invalid(all))
        }
    }
}

/// `video/*` or `audio/*` by content, else `None`.
fn sniff_media(head: &[u8]) -> Option<String> {
    infer::get(head)
        .map(|t| t.mime_type())
        .filter(|m| m.starts_with("video/") || m.starts_with("audio/"))
        .map(ToOwned::to_owned)
}

fn store_failure(e: &StoreError) -> FilesError {
    match e {
        StoreError::NoSuchUpload => {
            FilesError::Conflict("the ingest attempt was superseded or expired".to_owned())
        }
        other => error::store(other),
    }
}

fn require_system(cx: &Ctx) -> Result<(), FilesError> {
    if cx.principal().is_system() {
        Ok(())
    } else {
        Err(FilesError::Forbidden)
    }
}

impl Files {
    pub(crate) async fn ingest_impl(
        &self,
        cx: &Ctx,
        draft: IngestDraft,
        body: IngestBody,
    ) -> Result<FileMeta, FilesError> {
        self.guard()?;
        require_system(cx)?;
        validate(&draft)?;
        let ingest_ref = draft.ingest_ref();

        let go = match self.begin_ingest(cx, &draft, &ingest_ref).await? {
            Begun::Ready(meta) => return Ok(*meta),
            Begun::Go(go) => go,
        };
        // Older open attempts of this row are dead: abort them now (the ledger repeats it).
        for stale in &go.stale {
            if let Err(e) = self
                .store
                .abort_multipart(&stale.bucket, &stale.key, &stale.upload_id)
                .await
            {
                tracing::warn!(error = %e, "files: aborting a stale ingest failed; the ledger will retry");
            }
        }

        let attempt_id = Uuid::now_v7();
        let key = format!(
            "{}{}/{}/{attempt_id}/{}",
            go.prefix, draft.artefact, draft.version, draft.filename
        );
        let upload_id = self
            .store
            .create_multipart(&go.bucket, &key)
            .await
            .map_err(|e| error::store(&e))?;
        let attempt = Attempt {
            id: attempt_id,
            object_id: go.object_id,
            bucket: go.bucket,
            key,
            upload_id,
        };
        // Tracked before the first part: a crash or a cancelled call leaves a row to abort.
        if let Err(e) = self.track_attempt(cx, &attempt).await {
            if let Err(store) = self
                .store
                .abort_multipart(&attempt.bucket, &attempt.key, &attempt.upload_id)
                .await
            {
                tracing::warn!(error = %store, "files: aborting an untracked ingest failed");
            }
            return Err(e);
        }

        let outcome = async {
            let streamed = self.stream_body(&attempt, &draft, body).await?;
            self.finish_upload(&attempt, &streamed).await?;
            self.publish_attempt(cx, &attempt, &draft, &streamed).await
        }
        .await;
        match outcome {
            Ok(file) => Ok(file),
            Err(e) => Err(self.fail_attempt(cx, &attempt, e).await),
        }
    }

    // ------------------------------------------------------------------ step 1

    async fn begin_ingest(
        &self,
        cx: &Ctx,
        draft: &IngestDraft,
        ingest_ref: &str,
    ) -> Result<Begun, FilesError> {
        let now = cx.now();
        let media_bucket = self.config.media_bucket();
        let mut tx = self.begin(cx).await?;
        let loaded = self.auth.for_ingest(&mut tx, cx, &draft.owner).await?;
        let entity_type = loaded.entity_type.as_deref().ok_or(FilesError::Internal)?;
        let prefix = keys::owner_prefix(&loaded.owner.module, entity_type, loaded.owner.id);
        let owner_id = loaded.owner.id;

        let mut row = repo::select_by_ingest_ref(&mut tx, owner_id, ingest_ref, true).await?;
        if row.is_none() {
            let id = Uuid::now_v7();
            // Never written: the real key is the published attempt's.
            let placeholder = format!("{prefix}ingest/{id}");
            let owner_ref = loaded.owner.reference.to_string();
            let data_class = loaded.acl.data_class.map(wrapt_authz::DataClass::as_str);
            sqlx::query(
                "INSERT INTO files.object (id, bucket, key, owner_ref, owner_id, owner_prefix, \
                 purpose, filename, data_class, content_type, status, created_by, created_at, \
                 updated_at, ingest_ref) \
                 VALUES ($1, $2, $3, $4, $5, $6, 'media', $7, $8, 'application/octet-stream', \
                         'pending', $9, $10, $10, $11) \
                 ON CONFLICT (owner_id, ingest_ref) \
                   WHERE ingest_ref IS NOT NULL AND status <> 'deleted' DO NOTHING",
            )
            .bind(id)
            .bind(&media_bucket)
            .bind(&placeholder)
            .bind(&owner_ref)
            .bind(owner_id)
            .bind(&prefix)
            .bind(&draft.filename)
            .bind(data_class)
            .bind(cx.actor().user_id().as_uuid())
            .bind(now)
            .bind(ingest_ref)
            .execute(&mut *tx)
            .await
            .map_err(error::sql)?;
            row = repo::select_by_ingest_ref(&mut tx, owner_id, ingest_ref, true).await?;
        }
        let row = row.ok_or(FilesError::Internal)?;
        match row.status.as_str() {
            "ready" => {
                let file = meta(&row)?;
                Self::commit(tx).await?;
                return Ok(Begun::Ready(Box::new(file)));
            }
            "pending" => {}
            _ => {
                return Err(FilesError::Conflict(
                    "the file of this ingest cannot be written".to_owned(),
                ));
            }
        }
        sqlx::query("UPDATE files.object SET updated_at = $2 WHERE id = $1")
            .bind(row.id)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(error::sql)?;
        let stale: Vec<StaleAttempt> = sqlx::query_as(
            "UPDATE files.ingest_attempt SET state = 'aborted', updated_at = $2 \
             WHERE object_id = $1 AND state = 'open' RETURNING bucket, key, upload_id",
        )
        .bind(row.id)
        .bind(now)
        .fetch_all(&mut *tx)
        .await
        .map_err(error::sql)?;
        for s in &stale {
            repo::ledger_insert(
                &mut tx,
                &s.bucket,
                &s.key,
                Some(row.id),
                Some(&s.upload_id),
                now,
                Reason::Superseded,
            )
            .await?;
        }
        Self::commit(tx).await?;
        Ok(Begun::Go(Go {
            object_id: row.id,
            bucket: row.bucket,
            prefix,
            stale,
        }))
    }

    async fn track_attempt(&self, cx: &Ctx, a: &Attempt) -> Result<(), FilesError> {
        let now = cx.now();
        let mut tx = self.begin(cx).await?;
        sqlx::query(
            "INSERT INTO files.ingest_attempt (id, object_id, bucket, key, upload_id, state, \
             created_at, updated_at) VALUES ($1, $2, $3, $4, $5, 'open', $6, $6)",
        )
        .bind(a.id)
        .bind(a.object_id)
        .bind(&a.bucket)
        .bind(&a.key)
        .bind(&a.upload_id)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(error::sql)?;
        Self::commit(tx).await
    }

    // ------------------------------------------------------------------ step 2: the stream

    async fn flush_part(
        &self,
        a: &Attempt,
        buf: &mut BytesMut,
        parts: &mut Vec<CompletedPart>,
    ) -> Result<(), FilesError> {
        let n = u32::try_from(parts.len() + 1).map_err(|_| FilesError::TooLarge)?;
        if n > MAX_PARTS {
            return Err(FilesError::TooLarge);
        }
        let part = buf.split().freeze();
        let etag = self
            .store
            .upload_part(&a.bucket, &a.key, &a.upload_id, n, part)
            .await
            .map_err(|e| store_failure(&e))?;
        parts.push(CompletedPart { n, etag });
        Ok(())
    }

    async fn stream_body(
        &self,
        a: &Attempt,
        draft: &IngestDraft,
        mut body: IngestBody,
    ) -> Result<Streamed, FilesError> {
        let part_size = usize::try_from(self.config.limits.part_size)
            .unwrap_or(usize::MAX)
            .max(1);
        let limit = draft.max_bytes.min(draft.declared_size.unwrap_or(u64::MAX));
        let mut buf = BytesMut::with_capacity(part_size.min(1024 * 1024));
        let mut hasher = Sha256::new();
        let mut total: u64 = 0;
        let mut parts: Vec<CompletedPart> = Vec::new();
        let mut content_type: Option<String> = None;

        while let Some(item) = body.next().await {
            let mut chunk = item.map_err(|e| {
                tracing::warn!(error = %e, "files: the ingest body failed");
                FilesError::Unavailable
            })?;
            if chunk.is_empty() {
                continue;
            }
            total = total
                .checked_add(chunk.len() as u64)
                .filter(|t| *t <= limit)
                .ok_or(FilesError::TooLarge)?;
            hasher.update(&chunk);
            while !chunk.is_empty() {
                let take = (part_size - buf.len()).min(chunk.len());
                buf.extend_from_slice(&chunk.split_to(take));
                if content_type.is_none() && (buf.len() >= SNIFF_MIN || buf.len() == part_size) {
                    content_type = Some(sniff_media(&buf).ok_or(FilesError::UnsupportedMedia)?);
                }
                if buf.len() == part_size {
                    self.flush_part(a, &mut buf, &mut parts).await?;
                }
            }
        }
        if content_type.is_none() {
            // Short or empty body: the whole of it is the head.
            content_type = Some(sniff_media(&buf).ok_or(FilesError::UnsupportedMedia)?);
        }
        if draft.declared_size.is_some_and(|d| d != total) {
            return Err(FilesError::SizeMismatch);
        }
        if !buf.is_empty() {
            self.flush_part(a, &mut buf, &mut parts).await?;
        }
        Ok(Streamed {
            parts,
            size: total,
            sha256: hasher.finalize().into(),
            content_type: content_type.ok_or(FilesError::UnsupportedMedia)?,
        })
    }

    async fn finish_upload(&self, a: &Attempt, s: &Streamed) -> Result<(), FilesError> {
        self.store
            .complete_multipart(&a.bucket, &a.key, &a.upload_id, &s.parts)
            .await
            .map_err(|e| store_failure(&e))?;
        let head = self
            .store
            .head(&a.bucket, &a.key)
            .await
            .map_err(|e| error::store(&e))?;
        match head {
            Some(h) if h.size == s.size => Ok(()),
            Some(_) => Err(FilesError::Conflict(
                "the stored size differs from the streamed size".to_owned(),
            )),
            None => Err(FilesError::Unavailable),
        }
    }

    // ------------------------------------------------------------------ step 3: publish

    async fn publish_attempt(
        &self,
        cx: &Ctx,
        a: &Attempt,
        draft: &IngestDraft,
        s: &Streamed,
    ) -> Result<FileMeta, FilesError> {
        let now = cx.now();
        let mut tx = self.begin(cx).await?;
        // The row first, then the attempt: the same order as every other writer.
        let status: Option<String> =
            sqlx::query_scalar("SELECT status FROM files.object WHERE id = $1 FOR UPDATE")
                .bind(a.object_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(error::sql)?;
        let state: Option<String> =
            sqlx::query_scalar("SELECT state FROM files.ingest_attempt WHERE id = $1 FOR UPDATE")
                .bind(a.id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(error::sql)?;
        let wins = status.as_deref() == Some("pending") && state.as_deref() == Some("open");
        if wins {
            sqlx::query(
                "UPDATE files.object SET key = $2, content_type = $3, size_bytes = $4, \
                 sha256 = $5, retention_class = $6, status = 'ready', ready_at = $7, \
                 updated_at = $7 WHERE id = $1",
            )
            .bind(a.object_id)
            .bind(&a.key)
            .bind(&s.content_type)
            .bind(i64::try_from(s.size).map_err(|_| FilesError::TooLarge)?)
            .bind(s.sha256.as_slice())
            .bind(draft.retention_class.as_deref())
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(error::sql)?;
            sqlx::query(
                "UPDATE files.ingest_attempt SET state = 'published', updated_at = $2 WHERE id = $1",
            )
            .bind(a.id)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(error::sql)?;
            let row = repo::select_object_admin(&mut tx, a.object_id, &["ready"])
                .await?
                .ok_or(FilesError::Internal)?;
            let file = meta(&row)?;
            Self::commit(tx).await?;
            return Ok(file);
        }

        // Lost or late: retire this attempt's own key only.
        repo::ledger_insert(
            &mut tx,
            &a.bucket,
            &a.key,
            Some(a.object_id),
            None,
            now,
            Reason::Superseded,
        )
        .await?;
        sqlx::query(
            "UPDATE files.ingest_attempt SET state = 'aborted', updated_at = $2 \
             WHERE id = $1 AND state = 'open'",
        )
        .bind(a.id)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(error::sql)?;
        let winner = if status.as_deref() == Some("ready") {
            repo::select_object_admin(&mut tx, a.object_id, &["ready"])
                .await?
                .as_ref()
                .map(meta)
                .transpose()?
        } else {
            None
        };
        Self::commit(tx).await?;
        winner.ok_or_else(|| {
            FilesError::Conflict("the file of this ingest was removed during the ingest".to_owned())
        })
    }

    // ------------------------------------------------------------------ failure

    /// Aborts the attempt's upload, records its key in the ledger and marks it `aborted`; the
    /// row stays `pending` for the retry. Returns the error to hand back.
    async fn fail_attempt(&self, cx: &Ctx, a: &Attempt, error: FilesError) -> FilesError {
        if let Err(e) = self
            .store
            .abort_multipart(&a.bucket, &a.key, &a.upload_id)
            .await
        {
            tracing::warn!(error = %e, "files: aborting a failed ingest failed; the ledger will retry");
        }
        let recorded = async {
            let now = cx.now();
            let mut tx = self.begin(cx).await?;
            sqlx::query(
                "UPDATE files.ingest_attempt SET state = 'aborted', updated_at = $2 \
                 WHERE id = $1 AND state = 'open'",
            )
            .bind(a.id)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(error::sql)?;
            repo::ledger_insert(
                &mut tx,
                &a.bucket,
                &a.key,
                Some(a.object_id),
                Some(&a.upload_id),
                now,
                Reason::Superseded,
            )
            .await?;
            Self::commit(tx).await
        }
        .await;
        if recorded.is_err() {
            // The attempt stays `open`: the sweep aborts it after the ttl.
            tracing::error!(
                "files: a failed ingest could not be recorded; the sweep will abort it"
            );
        }
        error
    }

    // ------------------------------------------------------------------ content

    pub(crate) async fn content_impl(
        &self,
        cx: &Ctx,
        file_id: Uuid,
    ) -> Result<wrapt_files_api::FileContent, FilesError> {
        use futures_util::StreamExt;
        self.guard()?;
        require_system(cx)?;
        let mut tx = self.begin(cx).await?;
        let row = repo::select_object_admin(&mut tx, file_id, &["ready"])
            .await?
            .ok_or(FilesError::NotFound)?;
        let file = crate::service::meta(&row)?;
        Self::commit(tx).await?;
        let stream = self
            .store
            .get_stream(&row.bucket, &row.key, None)
            .await
            .map_err(|e| match e {
                crate::store::StoreError::NotFound => FilesError::NotFound,
                other => error::store(&other),
            })?;
        let body = stream
            .body
            .map(|chunk| chunk.map_err(|e| std::io::Error::other(e.to_string())))
            .boxed();
        Ok(wrapt_files_api::FileContent { meta: file, body })
    }

    // ------------------------------------------------------------------ ingested

    pub(crate) async fn ingested_impl(
        &self,
        cx: &Ctx,
        owner: &Ref,
        ingest_ref: &str,
    ) -> Result<Option<FileMeta>, FilesError> {
        self.guard()?;
        require_system(cx)?;
        let mut tx = self.begin(cx).await?;
        let loaded = match self.auth.for_ingest(&mut tx, cx, owner).await {
            Ok(loaded) => loaded,
            Err(FilesError::NotFound) => return Ok(None),
            Err(e) => return Err(e),
        };
        let row = repo::select_by_ingest_ref(&mut tx, loaded.owner.id, ingest_ref, false).await?;
        let file = row
            .filter(|r| r.status == "ready")
            .as_ref()
            .map(meta)
            .transpose()?;
        Self::commit(tx).await?;
        Ok(file)
    }
}
