//! Media packaging and playback grants (CC3 plan D2–D4): the system-only methods of
//! [`FilesService`](wrapt_files_api::FilesService) that package an ingested recording into an
//! HLS bundle, find it again, grant read access to it and revoke those grants.
//!
//! * A bundle is one `files.object` row (`bundle = true`, purpose `media`, retention class
//!   `video`) whose `key` is a **prefix** `<owner prefix>media/v1/<name>/<attempt>/`. Its
//!   identity under the owner is `ingest_ref = package_ref`, so packaging is idempotent.
//! * Every attempt writes under its own fresh prefix. The prefix is put in the cleanup ledger
//!   (due after `ingest_ttl_s`) **before** anything is written and taken out in the transaction
//!   that publishes the row, so a crash or a cancelled call leaves a ledger entry the sweep
//!   drains. A failed attempt brings its entry forward and deletes the prefix at once.
//! * `master.m3u8` is uploaded last and the row is marked ready after it (ADR-0014).
//! * **No database transaction is open while the store or the toolchain runs.**

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use tokio::io::AsyncWriteExt as _;
use uuid::Uuid;
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, Timestamp};
use wrapt_files_api::{
    FilesError, MEDIA_PROFILE_V1, MediaGrant, MediaPackageDraft, MediaProbe, PackagedMedia,
};

use crate::media::grant::{self, Claims};
use crate::media::origin_path::content_type_of;
use crate::media::pipeline::{self, Built, MASTER, PipelineError, SOURCE};
use crate::repo::{self, ObjectRow};
use crate::service::{Files, field, plus};
use crate::{error, keys};

/// The longest a grant may last (the 7-day DSAR export links of ADR-0045).
const MAX_GRANT_TTL: Duration = Duration::from_secs(7 * 24 * 3600);

/// How long a "not revoked" answer is trusted.
pub(crate) const REVOCATION_CACHE: Duration = Duration::from_secs(5);

/// Grants known not to be revoked: `(prefix, issued_at_ms)` and when that was checked. One cache
/// per process, shared by every service instance (the origin's and the modules'), so that a
/// revocation written by any of them takes effect at once in this process; other processes
/// notice within [`REVOCATION_CACHE`].
static NOT_REVOKED: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<(String, i64), std::time::Instant>>,
> = std::sync::LazyLock::new(std::sync::Mutex::default);

/// The content type recorded on a bundle row (its entry point).
const BUNDLE_CONTENT_TYPE: &str = "application/vnd.apple.mpegurl";

fn require_system(cx: &Ctx) -> Result<(), FilesError> {
    if cx.principal().is_system() {
        Ok(())
    } else {
        Err(FilesError::Forbidden)
    }
}

fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.contains("..")
        && s.bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
}

/// `media/v1/<name>`.
fn valid_package_ref(package_ref: &str) -> bool {
    package_ref
        .strip_prefix("media/v1/")
        .is_some_and(valid_name)
}

/// A bundle prefix as grants and revocations name it: segments of `[a-z0-9._-]`, ending in `/`.
pub(crate) fn valid_prefix(prefix: &str) -> bool {
    prefix.len() <= 512
        && prefix
            .strip_suffix('/')
            .is_some_and(|p| p.split('/').all(|s| !s.is_empty() && valid_name(s)))
}

/// What is kept of a packaging on the bundle row.
#[derive(Debug, Serialize, Deserialize)]
struct BundleMeta {
    probe: MediaProbe,
    segments: u32,
    has_thumbnails: bool,
    has_peaks: bool,
}

#[derive(Debug, FromRow)]
struct SourceRow {
    bucket: String,
    key: String,
    owner_id: Uuid,
    size_bytes: Option<i64>,
    status: String,
    purpose: String,
    bundle: bool,
}

/// Where step 1 left things.
enum Begun {
    /// The identity is already ready.
    Ready(Box<PackagedMedia>),
    /// Run the pipeline.
    Go(Go),
}

struct Go {
    object_id: Uuid,
    bucket: String,
    prefix: String,
    source_bucket: String,
    source_key: String,
    source_size: u64,
}

fn packaged_of(row: &ObjectRow, meta: serde_json::Value) -> Result<PackagedMedia, FilesError> {
    let meta: BundleMeta = serde_json::from_value(meta).map_err(|_| FilesError::Internal)?;
    Ok(PackagedMedia {
        file_id: row.id,
        prefix: row.key.clone(),
        probe: meta.probe,
        size_bytes: u64::try_from(row.size_bytes.unwrap_or(0)).unwrap_or(0),
        segments: meta.segments,
        has_thumbnails: meta.has_thumbnails,
        has_peaks: meta.has_peaks,
    })
}

impl Files {
    // ------------------------------------------------------------------ package_media

    pub(crate) async fn package_media_impl(
        &self,
        cx: &Ctx,
        draft: MediaPackageDraft,
    ) -> Result<PackagedMedia, FilesError> {
        self.guard()?;
        require_system(cx)?;
        validate(&draft)?;
        if !self.toolchain.status().available {
            return Err(FilesError::toolchain_unavailable());
        }
        let go = match self.begin_package(cx, &draft).await? {
            Begun::Ready(done) => return Ok(*done),
            Begun::Go(go) => go,
        };
        let outcome = self.build_and_upload(&go).await;
        match outcome {
            Ok((built, size)) => self.publish_package(cx, &go, built, size).await,
            Err(e) => Err(self.fail_package(cx, &go, e).await),
        }
    }

    async fn begin_package(
        &self,
        cx: &Ctx,
        draft: &MediaPackageDraft,
    ) -> Result<Begun, FilesError> {
        let now = cx.now();
        let media_bucket = self.config.media_bucket();
        let mut tx = self.begin(cx).await?;
        let loaded = self.auth.for_ingest(&mut tx, cx, &draft.owner).await?;
        let entity_type = loaded.entity_type.as_deref().ok_or(FilesError::Internal)?;
        let owner_prefix = keys::owner_prefix(&loaded.owner.module, entity_type, loaded.owner.id);
        let owner_id = loaded.owner.id;

        let source: Option<SourceRow> = sqlx::query_as(
            "SELECT bucket, key, owner_id, size_bytes, status, purpose, bundle \
             FROM files.object WHERE id = $1",
        )
        .bind(draft.source_file_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(error::sql)?;
        let source = source
            .filter(|s| {
                s.owner_id == owner_id && s.status == "ready" && s.purpose == "media" && !s.bundle
            })
            .ok_or(FilesError::NotFound)?;

        let mut row =
            repo::select_by_ingest_ref(&mut tx, owner_id, &draft.package_ref, true).await?;
        if let Some(existing) = &row
            && existing.status == "ready"
        {
            let meta = bundle_meta(&mut tx, existing.id).await?;
            let done = packaged_of(existing, meta)?;
            Self::commit(tx).await?;
            return Ok(Begun::Ready(Box::new(done)));
        }

        let attempt = Uuid::now_v7().simple();
        let prefix = format!("{owner_prefix}{}/{attempt}/", draft.package_ref);
        let tail = draft
            .package_ref
            .rsplit('/')
            .next()
            .unwrap_or("bundle")
            .to_owned();
        if row.is_none() {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO files.object (id, bucket, key, owner_ref, owner_id, owner_prefix, \
                 purpose, filename, data_class, retention_class, content_type, status, created_by, \
                 created_at, updated_at, ingest_ref, bundle) \
                 VALUES ($1, $2, $3, $4, $5, $6, 'media', $7, $8, 'video', $9, 'pending', $10, \
                         $11, $11, $12, true) \
                 ON CONFLICT (owner_id, ingest_ref) \
                   WHERE ingest_ref IS NOT NULL AND status <> 'deleted' DO NOTHING",
            )
            .bind(id)
            .bind(&media_bucket)
            .bind(&prefix)
            .bind(loaded.owner.reference.to_string())
            .bind(owner_id)
            .bind(&owner_prefix)
            .bind(&tail)
            .bind(loaded.acl.data_class.map(wrapt_authz::DataClass::as_str))
            .bind(BUNDLE_CONTENT_TYPE)
            .bind(cx.actor().user_id().as_uuid())
            .bind(now)
            .bind(&draft.package_ref)
            .execute(&mut *tx)
            .await
            .map_err(error::sql)?;
            row = repo::select_by_ingest_ref(&mut tx, owner_id, &draft.package_ref, true).await?;
        }
        let row = row.ok_or(FilesError::Internal)?;
        if row.status == "ready" {
            // Another call won between the two reads.
            let meta = bundle_meta(&mut tx, row.id).await?;
            let done = packaged_of(&row, meta)?;
            Self::commit(tx).await?;
            return Ok(Begun::Ready(Box::new(done)));
        }
        if row.status != "pending" {
            return Err(FilesError::Conflict(
                "the bundle of this package cannot be written".to_owned(),
            ));
        }
        if row.key != prefix {
            // A previous attempt's prefix: due now.
            sqlx::query("UPDATE files.cleanup SET not_before = $3 WHERE bucket = $1 AND key = $2")
                .bind(&row.bucket)
                .bind(&row.key)
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(error::sql)?;
            sqlx::query("UPDATE files.object SET key = $2, updated_at = $3 WHERE id = $1")
                .bind(row.id)
                .bind(&prefix)
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(error::sql)?;
        }
        // The prefix is owed to the ledger until the row is published.
        repo::ledger_insert(
            &mut tx,
            &row.bucket,
            &prefix,
            Some(row.id),
            None,
            plus(now, self.config.ingest_ttl_s),
            repo::Reason::Superseded,
        )
        .await?;
        let go = Go {
            object_id: row.id,
            bucket: row.bucket,
            prefix,
            source_bucket: source.bucket,
            source_key: source.key,
            source_size: u64::try_from(source.size_bytes.unwrap_or(0)).unwrap_or(0),
        };
        Self::commit(tx).await?;
        Ok(Begun::Go(go))
    }

    /// Downloads the source, runs the pipeline and uploads every output; the master playlist
    /// goes last. Returns what was built and the total size uploaded.
    async fn build_and_upload(&self, go: &Go) -> Result<(Built, u64), PackageFailure> {
        let root = self
            .config
            .media
            .work_dir
            .as_deref()
            .map_or_else(std::env::temp_dir, std::path::PathBuf::from);
        let work = tempfile::Builder::new()
            .prefix("wrapt-media-")
            .tempdir_in(&root)
            .map_err(|e| {
                tracing::error!(error = %e, "files media: the work directory cannot be created");
                PackageFailure::Unavailable
            })?;
        self.download_source(go, work.path()).await?;

        let timeout = Duration::from_secs(self.config.media.step_timeout_s);
        let built = pipeline::build(self.toolchain.as_ref(), work.path(), timeout)
            .await
            .map_err(PackageFailure::Pipeline)?;

        let mut total = 0u64;
        for rel in built.files.iter().map(String::as_str).chain([MASTER]) {
            total += self.upload_output(go, work.path(), rel).await?;
        }
        Ok((built, total))
    }

    async fn download_source(&self, go: &Go, dir: &Path) -> Result<(), PackageFailure> {
        use futures_util::StreamExt as _;
        let object = self
            .store
            .get_stream(&go.source_bucket, &go.source_key, None)
            .await
            .map_err(|e| PackageFailure::Files(error::store(&e)))?;
        let mut file = tokio::fs::File::create(dir.join(SOURCE))
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "files media: the source file cannot be created");
                PackageFailure::Unavailable
            })?;
        let mut written = 0u64;
        let mut body = object.body;
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|e| PackageFailure::Files(error::store(&e)))?;
            written += chunk.len() as u64;
            file.write_all(&chunk).await.map_err(|e| {
                tracing::error!(error = %e, "files media: writing the source failed");
                PackageFailure::Unavailable
            })?;
        }
        file.flush()
            .await
            .map_err(|_| PackageFailure::Unavailable)?;
        if written != go.source_size {
            tracing::error!(
                written,
                expected = go.source_size,
                "files media: the source size differs"
            );
            return Err(PackageFailure::Files(FilesError::Conflict(
                "the stored source differs from its recorded size".to_owned(),
            )));
        }
        Ok(())
    }

    async fn upload_output(&self, go: &Go, dir: &Path, rel: &str) -> Result<u64, PackageFailure> {
        let bytes = tokio::fs::read(dir.join(rel)).await.map_err(|e| {
            tracing::error!(error = %e, "files media: an output cannot be read");
            PackageFailure::Unavailable
        })?;
        let len = bytes.len() as u64;
        self.store
            .put_object(
                &go.bucket,
                &format!("{}{rel}", go.prefix),
                content_type_of(rel),
                bytes,
            )
            .await
            .map_err(|e| PackageFailure::Files(error::store(&e)))?;
        Ok(len)
    }

    async fn publish_package(
        &self,
        cx: &Ctx,
        go: &Go,
        built: Built,
        size: u64,
    ) -> Result<PackagedMedia, FilesError> {
        let now = cx.now();
        let meta = BundleMeta {
            probe: built.probe,
            segments: built.segments,
            has_thumbnails: built.has_thumbnails,
            has_peaks: built.has_peaks,
        };
        let meta_json = serde_json::to_value(&meta).map_err(|_| FilesError::Internal)?;
        let mut tx = self.begin(cx).await?;
        let current: Option<(String, String)> =
            sqlx::query_as("SELECT status, key FROM files.object WHERE id = $1 FOR UPDATE")
                .bind(go.object_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(error::sql)?;
        let wins = current
            .as_ref()
            .is_some_and(|(status, key)| status == "pending" && *key == go.prefix);
        if wins {
            sqlx::query(
                "UPDATE files.object SET status = 'ready', ready_at = $2, updated_at = $2, \
                 size_bytes = $3, bundle_meta = $4 WHERE id = $1",
            )
            .bind(go.object_id)
            .bind(now)
            .bind(i64::try_from(size).map_err(|_| FilesError::TooLarge)?)
            .bind(sqlx::types::Json(&meta_json))
            .execute(&mut *tx)
            .await
            .map_err(error::sql)?;
            // Published: the prefix is no longer owed to the ledger.
            sqlx::query("DELETE FROM files.cleanup WHERE bucket = $1 AND key = $2")
                .bind(&go.bucket)
                .bind(&go.prefix)
                .execute(&mut *tx)
                .await
                .map_err(error::sql)?;
            Self::commit(tx).await?;
            return Ok(PackagedMedia {
                file_id: go.object_id,
                prefix: go.prefix.clone(),
                probe: meta.probe,
                size_bytes: size,
                segments: meta.segments,
                has_thumbnails: meta.has_thumbnails,
                has_peaks: meta.has_peaks,
            });
        }
        // Lost, purged or superseded while packaging: this prefix is garbage, due now.
        sqlx::query("UPDATE files.cleanup SET not_before = $3 WHERE bucket = $1 AND key = $2")
            .bind(&go.bucket)
            .bind(&go.prefix)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(error::sql)?;
        let winner = match &current {
            Some((status, _)) if status == "ready" => {
                let row = repo::select_object_admin(&mut tx, go.object_id, &["ready"]).await?;
                match row {
                    Some(row) => {
                        let meta = bundle_meta(&mut tx, row.id).await?;
                        Some(packaged_of(&row, meta)?)
                    }
                    None => None,
                }
            }
            _ => None,
        };
        Self::commit(tx).await?;
        winner.ok_or_else(|| {
            FilesError::Conflict("the bundle was removed or superseded during packaging".to_owned())
        })
    }

    /// Brings the failed attempt's prefix due now, deletes it, and drops the ledger entry when
    /// the store confirmed. Returns the error to hand back.
    async fn fail_package(&self, cx: &Ctx, go: &Go, failure: PackageFailure) -> FilesError {
        let now = cx.now();
        let due = async {
            let mut tx = self.begin(cx).await?;
            sqlx::query("UPDATE files.cleanup SET not_before = $3 WHERE bucket = $1 AND key = $2")
                .bind(&go.bucket)
                .bind(&go.prefix)
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(error::sql)?;
            Self::commit(tx).await
        }
        .await;
        if due.is_err() {
            tracing::error!(
                "files media: a failed attempt could not be brought due; the ledger will drain it later"
            );
        }
        match crate::store::delete_key_or_prefix(self.store.as_ref(), &go.bucket, &go.prefix).await
        {
            Ok(_) => {
                let dropped = async {
                    let mut tx = self.begin(cx).await?;
                    sqlx::query("DELETE FROM files.cleanup WHERE bucket = $1 AND key = $2")
                        .bind(&go.bucket)
                        .bind(&go.prefix)
                        .execute(&mut *tx)
                        .await
                        .map_err(error::sql)?;
                    Self::commit(tx).await
                }
                .await;
                if dropped.is_err() {
                    tracing::warn!(
                        "files media: the ledger entry of a deleted attempt stays; the sweep drops it"
                    );
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "files media: deleting a failed attempt failed; the ledger keeps its prefix");
            }
        }
        failure.into_error()
    }

    // ------------------------------------------------------------------ packaged

    pub(crate) async fn packaged_impl(
        &self,
        cx: &Ctx,
        owner: &Ref,
        package_ref: &str,
    ) -> Result<Option<PackagedMedia>, FilesError> {
        self.guard()?;
        require_system(cx)?;
        if !valid_package_ref(package_ref) {
            return Err(field(
                "/package_ref",
                "invalid",
                "not a media/v1/<name> reference",
            ));
        }
        let mut tx = self.begin(cx).await?;
        let loaded = match self.auth.for_ingest(&mut tx, cx, owner).await {
            Ok(loaded) => loaded,
            Err(FilesError::NotFound) => return Ok(None),
            Err(e) => return Err(e),
        };
        let row = repo::select_by_ingest_ref(&mut tx, loaded.owner.id, package_ref, false).await?;
        let done = match row.filter(|r| r.status == "ready") {
            Some(row) => {
                let meta = bundle_meta(&mut tx, row.id).await?;
                Some(packaged_of(&row, meta)?)
            }
            None => None,
        };
        Self::commit(tx).await?;
        Ok(done)
    }

    // ------------------------------------------------------------------ grants

    /// Issues a grant. `authorized_at` is when the caller authorized the reader (default: now):
    /// the token is issued as of that moment, so a revocation recorded later refuses it even if
    /// the token is minted after the revocation.
    pub(crate) async fn media_grant_at(
        &self,
        cx: &Ctx,
        _owner_ref: &Ref,
        prefix: &str,
        ttl: Duration,
        authorized_at: Option<Timestamp>,
    ) -> Result<MediaGrant, FilesError> {
        self.guard()?;
        require_system(cx)?;
        if !valid_prefix(prefix) {
            return Err(field("/prefix", "invalid", "not a bundle prefix"));
        }
        if ttl.is_zero() || ttl > MAX_GRANT_TTL {
            return Err(field(
                "/ttl",
                "invalid",
                "must be between 1 second and 7 days",
            ));
        }
        let key = self.grant_key.as_deref().ok_or_else(|| {
            tracing::error!("files media: no [files.media] grant_key is configured");
            FilesError::Unavailable
        })?;
        // Only a real, ready bundle can be granted.
        let mut tx = self.begin(cx).await?;
        let found: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM files.object \
             WHERE bucket = $1 AND key = $2 AND bundle AND status = 'ready'",
        )
        .bind(self.config.media_bucket())
        .bind(prefix)
        .fetch_optional(&mut *tx)
        .await
        .map_err(error::sql)?;
        Self::commit(tx).await?;
        if found.is_none() {
            return Err(FilesError::NotFound);
        }
        let now = cx.now();
        let at = authorized_at.unwrap_or(now);
        if at > now {
            return Err(field(
                "/authorized_at",
                "invalid",
                "must not be in the future",
            ));
        }
        let issued = at.as_jiff().as_millisecond();
        let expires_at = Timestamp::from_jiff(
            at.as_jiff()
                .checked_add(jiff::SignedDuration::try_from(ttl).map_err(|_| FilesError::Internal)?)
                .map_err(|_| FilesError::Internal)?,
        );
        let token = grant::sign(
            key,
            &Claims {
                prefix: prefix.to_owned(),
                issued_at_ms: issued,
                expires_at_ms: expires_at.as_jiff().as_millisecond(),
            },
        );
        Ok(MediaGrant {
            base_url: grant_base_url(self.config.blob_origin(), &token),
            expires_at,
            cookies: Vec::new(),
        })
    }

    pub(crate) async fn revoke_media_grants_impl(
        &self,
        cx: &Ctx,
        prefixes: &[String],
    ) -> Result<(), FilesError> {
        require_system(cx)?;
        if let Some(bad) = prefixes.iter().position(|p| !valid_prefix(p)) {
            return Err(field(
                &format!("/prefixes/{bad}"),
                "invalid",
                "not a bundle prefix",
            ));
        }
        if prefixes.is_empty() {
            return Ok(());
        }
        // One millisecond ahead: a grant issued in the same millisecond is revoked too.
        let now = cx.now();
        let before = Timestamp::from_jiff(
            now.as_jiff()
                .checked_add(jiff::SignedDuration::from_millis(1))
                .map_err(|_| FilesError::Internal)?,
        );
        let mut tx = self.begin(cx).await?;
        for prefix in prefixes {
            sqlx::query(
                "INSERT INTO files.media_revocation (prefix, revoked_before, updated_at) \
                 VALUES ($1, $2, $3) \
                 ON CONFLICT (prefix) DO UPDATE SET \
                   revoked_before = GREATEST(files.media_revocation.revoked_before, \
                                             EXCLUDED.revoked_before), \
                   updated_at = EXCLUDED.updated_at",
            )
            .bind(prefix)
            .bind(before)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(error::sql)?;
        }
        Self::commit(tx).await?;
        if let Ok(mut cache) = NOT_REVOKED.lock() {
            cache.retain(|(cached, _), _| !prefixes.contains(cached));
        }
        Ok(())
    }

    /// Whether a grant issued at `issued_at_ms` for `prefix` has been revoked. A positive answer
    /// is never cached; a negative one is trusted for [`REVOCATION_CACHE`].
    pub(crate) async fn grant_revoked(
        &self,
        prefix: &str,
        issued_at_ms: i64,
    ) -> Result<bool, FilesError> {
        let key = (prefix.to_owned(), issued_at_ms);
        if let Ok(cache) = NOT_REVOKED.lock()
            && cache
                .get(&key)
                .is_some_and(|at| at.elapsed() < REVOCATION_CACHE)
        {
            return Ok(false);
        }
        let cx = Ctx::system("files.media_origin", self.clock.clone());
        let mut tx = self.begin(&cx).await?;
        let before: Option<Timestamp> = sqlx::query_scalar(
            "SELECT revoked_before FROM files.media_revocation WHERE prefix = $1",
        )
        .bind(prefix)
        .fetch_optional(&mut *tx)
        .await
        .map_err(error::sql)?;
        Self::commit(tx).await?;
        let revoked = before.is_some_and(|b| issued_at_ms < b.as_jiff().as_millisecond());
        if !revoked && let Ok(mut cache) = NOT_REVOKED.lock() {
            if cache.len() > 10_000 {
                cache.retain(|_, at| at.elapsed() < REVOCATION_CACHE);
            }
            cache.insert(key, std::time::Instant::now());
        }
        Ok(revoked)
    }
}

/// How a packaging attempt failed.
enum PackageFailure {
    /// The scratch space or a file could not be used.
    Unavailable,
    Pipeline(PipelineError),
    Files(FilesError),
}

impl PackageFailure {
    fn into_error(self) -> FilesError {
        match self {
            Self::Unavailable => FilesError::Unavailable,
            Self::Files(e) => e,
            Self::Pipeline(PipelineError::Unavailable(why)) => {
                tracing::warn!(reason = %why, "files media: the toolchain is unavailable");
                FilesError::toolchain_unavailable()
            }
            Self::Pipeline(PipelineError::Unreadable(why)) => {
                tracing::warn!(reason = %why, "files media: the source is not usable media");
                FilesError::UnsupportedMedia
            }
            Self::Pipeline(PipelineError::Failed(why)) => {
                tracing::error!(reason = %why, "files media: packaging failed");
                FilesError::Internal
            }
        }
    }
}

fn validate(draft: &MediaPackageDraft) -> Result<(), FilesError> {
    let mut errors = Vec::new();
    if !valid_package_ref(&draft.package_ref) {
        errors.push(wrapt_core::FieldError::new(
            "/package_ref",
            "invalid",
            "must be media/v1/<name> with a name of a-z, 0-9, '.', '_' and '-'",
        ));
    }
    if draft.profile_version != MEDIA_PROFILE_V1 {
        errors.push(wrapt_core::FieldError::new(
            "/profile_version",
            "invalid",
            "only profile version 1 exists",
        ));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(FilesError::Invalid(errors))
    }
}

async fn bundle_meta(tx: &mut wrapt_db::Tx, id: Uuid) -> Result<serde_json::Value, FilesError> {
    let meta: Option<sqlx::types::Json<serde_json::Value>> =
        sqlx::query_scalar("SELECT bundle_meta FROM files.object WHERE id = $1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await
            .map_err(error::sql)?;
    meta.map(|m| m.0).ok_or(FilesError::Internal)
}

/// The grant base URL: absolute on the blob origin with the local backend (the app origin does
/// not serve stored bytes then, plan D8), a path on the app origin otherwise.
fn grant_base_url(blob_origin: Option<&str>, token: &str) -> String {
    let path = format!("/api/v1/media/g/{token}/");
    match blob_origin {
        Some(origin) => format!("{}{path}", origin.trim_end_matches('/')),
        None => path,
    }
}

#[cfg(test)]
mod grant_url_tests {
    use super::grant_base_url;

    #[test]
    fn local_backend_grants_are_absolute_on_the_blob_origin() {
        assert_eq!(
            grant_base_url(Some("https://blobs.example/"), "tok"),
            "https://blobs.example/api/v1/media/g/tok/"
        );
    }

    #[test]
    fn other_backends_keep_the_relative_path() {
        assert_eq!(grant_base_url(None, "tok"), "/api/v1/media/g/tok/");
    }
}
