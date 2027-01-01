//! The files service (plan D3, D6–D8, D10, D12 legal hold).
//!
//! Every method authorizes itself ([`OwnerAuth`]: the base check on the owner entity, then the
//! owner module's policy). **No database transaction is open while a store call runs**: a
//! completion reads and tracks in one transaction, talks to the store, and decides in a second
//! transaction that locks the row.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_authz::require_admin;
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, FieldError, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_events::Events;
use wrapt_files_api::{
    AttachmentAction, AttachmentPolicies, CompletedPart, DownloadUrl, FileMeta, FileRemovedV1,
    FileStatus, FileUploadedV1, FilesError, FilesService, PartUrl, Purpose, RegisterUpload,
    UploadFacts, UploadMode, UploadState, UploadTicket, UploadUrls, UploadedPart,
};
use wrapt_files_api::{
    IngestBody, IngestDraft, MediaGrant, MediaPackageDraft, MediaToolchainStatus, PackagedMedia,
    PurgeOutcome,
};
use wrapt_graph::Graph;

use crate::config::FilesConfig;
use crate::limits::{UploadPlan, expected_part_size};
use crate::media::MediaToolchain;
use crate::owner::{LoadedOwner, OwnerAuth};
use crate::repo::{self, Filter, ObjectRow, PendingRow, Reason};
use crate::store::{ObjectStore, StoreError};
use crate::{SCHEMA, audit, error, events, keys, sniff};

/// What the service is built from.
#[derive(Clone)]
pub struct FilesDeps {
    /// The database.
    pub db: Db,
    /// The link graph (owner resolution and ACLs).
    pub graph: Graph,
    /// The events handle (`files.file.*` are emitted in the writing transaction).
    pub events: Events,
    /// The clock for system work; service methods use `cx.now()`.
    pub clock: Arc<dyn wrapt_core::time::Clock>,
    /// The object store (an [`UnavailableStore`](crate::UnavailableStore) when none is configured).
    pub store: Arc<dyn ObjectStore>,
    /// The `[files]` configuration.
    pub config: Arc<FilesConfig>,
    /// The owner modules' attachment policies; a module without one accepts no files.
    pub policies: Arc<dyn AttachmentPolicies>,
    /// The ffmpeg toolchain; `None` builds the one `config.media` describes (tests inject a
    /// scripted one).
    pub media_toolchain: Option<Arc<dyn MediaToolchain>>,
}

impl std::fmt::Debug for FilesDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FilesDeps").finish_non_exhaustive()
    }
}

/// Builds the service.
#[must_use]
pub fn service(deps: FilesDeps) -> Arc<dyn FilesService> {
    Arc::new(Files::new(deps))
}

/// How many bytes of the head are sniffed.
const SNIFF_BYTES: u64 = 8 * 1024;

pub(crate) struct Files {
    pub(crate) db: Db,
    events: Events,
    pub(crate) store: Arc<dyn ObjectStore>,
    pub(crate) config: Arc<FilesConfig>,
    pub(crate) auth: OwnerAuth,
    bucket: String,
    pub(crate) clock: Arc<dyn wrapt_core::time::Clock>,
    pub(crate) toolchain: Arc<dyn MediaToolchain>,
    /// The HMAC key of playback grants; `None` when none is configured (grants are unavailable).
    pub(crate) grant_key: Option<Vec<u8>>,
}

pub(crate) fn plus(ts: Timestamp, secs: u64) -> Timestamp {
    let secs = i64::try_from(secs).unwrap_or(i64::MAX / 4);
    Timestamp::from_jiff(
        ts.as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(secs))
            .unwrap_or(jiff::Timestamp::MAX),
    )
}

pub(crate) fn field(pointer: &str, code: &str, message: impl Into<String>) -> FilesError {
    FilesError::Invalid(vec![FieldError::new(pointer, code, message)])
}

fn lowercase_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

fn parse_sha256(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64
        || !text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

fn to_i64(value: u64) -> Result<i64, FilesError> {
    i64::try_from(value).map_err(|_| field("/size", "too_large", "the size is out of range"))
}

pub(crate) fn parse_ref(row: &ObjectRow) -> Result<Ref, FilesError> {
    row.owner_ref.parse::<Ref>().map_err(|_| {
        tracing::error!(file_id = %row.id, "files: a row holds an unreadable owner ref");
        FilesError::Internal
    })
}

fn purpose_of(row: &ObjectRow) -> Result<Purpose, FilesError> {
    Purpose::parse(&row.purpose).ok_or(FilesError::Internal)
}

pub(crate) fn meta(row: &ObjectRow) -> Result<FileMeta, FilesError> {
    Ok(FileMeta {
        id: row.id,
        owner_ref: row.owner_ref.clone(),
        purpose: purpose_of(row)?,
        filename: row.filename.clone(),
        content_type: row.content_type.clone(),
        size_bytes: u64::try_from(row.size_bytes.unwrap_or(0)).unwrap_or(0),
        sha256: row.sha256.as_deref().map(lowercase_hex),
        status: FileStatus::parse(&row.status).ok_or(FilesError::Internal)?,
        legal_hold: row.legal_hold,
        created_at: row.created_at,
        created_by: row.created_by,
        agent_ref: row.agent_ref.clone(),
        content_url: format!("/api/v1/files/{}/content", row.id),
    })
}

/// The request after validation.
struct Validated {
    filename: String,
    content_type: String,
    sha256: Option<[u8; 32]>,
    plan: UploadPlan,
    owner_ref: Ref,
}

/// What step 1 of a completion found.
#[allow(clippy::large_enum_variant, reason = "short-lived and used once")]
enum Started {
    /// The upload is already complete: the winner's file.
    Done(FileMeta),
    /// Verify and decide.
    Go {
        pending: PendingRow,
        /// A single upload's attempt (id and key).
        attempt: Option<(Uuid, String)>,
    },
}

/// What step 3 decided.
#[allow(clippy::large_enum_variant, reason = "short-lived and used once")]
enum Decision {
    /// The row was already `ready`: another completion won.
    AlreadyReady(ObjectRow),
    /// This attempt wins.
    Win(ObjectRow, LoadedOwner),
}

/// A check of the verified bytes of a completion.
struct Verified {
    content_type: String,
    size: u64,
}

/// How far a failed single completion got with its own attempt key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Nothing was written to the attempt key.
    BeforeCopy,
    /// The copy may or may not have been written (its outcome is unknown).
    CopyUnknown,
    /// The copy exists.
    AfterCopy,
}

struct Failed {
    error: FilesError,
    phase: Phase,
}

fn failed(error: FilesError, phase: Phase) -> Failed {
    Failed { error, phase }
}

/// The result of the store work of a multipart completion.
enum MultipartVerdict {
    /// The assembled object passed.
    Pass(Verified),
    /// Fixable by the client; nothing changed.
    Retry(FilesError),
    /// The assembled bytes can never pass: the upload ends.
    Terminal(FilesError),
    /// The store no longer knows the upload and has no object of the declared size.
    Gone,
}

impl Files {
    pub(crate) fn new(deps: FilesDeps) -> Self {
        let bucket = deps.config.bucket();
        let toolchain = deps
            .media_toolchain
            .unwrap_or_else(|| deps.config.media.toolchain());
        let grant_key = deps
            .config
            .media
            .grant_key
            .as_ref()
            .map(|k| k.expose().as_bytes().to_vec());
        Self {
            auth: OwnerAuth::new(deps.graph, deps.policies),
            db: deps.db,
            events: deps.events,
            store: deps.store,
            config: deps.config,
            bucket,
            clock: deps.clock,
            toolchain,
            grant_key,
        }
    }

    pub(crate) fn guard(&self) -> Result<(), FilesError> {
        if self.store.is_available() {
            Ok(())
        } else {
            Err(FilesError::Unavailable)
        }
    }

    pub(crate) async fn begin(&self, cx: &Ctx) -> Result<Tx, FilesError> {
        Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| error::internal(&e))
    }

    pub(crate) async fn commit(tx: Tx) -> Result<(), FilesError> {
        tx.commit().await.map_err(|e| error::internal(&e))
    }

    pub(crate) fn settle(&self) -> u64 {
        self.config.settle_s
    }

    fn validate(&self, req: &RegisterUpload) -> Result<Validated, FilesError> {
        let mut errors = Vec::new();
        let filename = sniff::sanitize_filename(&req.filename);
        if filename.is_none() {
            errors.push(FieldError::new(
                "/filename",
                "invalid",
                "the file name is empty after removing paths and control characters",
            ));
        }
        let content_type = sniff::parse_mime(&req.content_type);
        if content_type.is_none() {
            errors.push(FieldError::new(
                "/content_type",
                "invalid",
                "not a valid MIME type",
            ));
        }
        let owner_ref = req.owner_ref.parse::<Ref>().ok();
        if owner_ref.is_none() {
            errors.push(FieldError::new(
                "/owner_ref",
                "invalid",
                "not a valid reference",
            ));
        }
        let sha256 = match req.sha256.as_deref() {
            None => None,
            Some(text) => {
                let parsed = parse_sha256(text);
                if parsed.is_none() {
                    errors.push(FieldError::new(
                        "/sha256",
                        "invalid",
                        "expected 64 lowercase hexadecimal characters",
                    ));
                }
                parsed
            }
        };
        let plan = match self.config.limits.plan(req.size, req.sha256.is_some()) {
            Ok(plan) => Some(plan),
            Err(plan_errors) => {
                // A malformed digest is already reported; do not report it twice.
                errors.extend(plan_errors.into_iter().filter(|e| {
                    !(e.pointer == "/sha256" && sha256.is_none() && req.sha256.is_some())
                }));
                None
            }
        };
        match (filename, content_type, owner_ref, plan) {
            (Some(filename), Some(content_type), Some(owner_ref), Some(plan))
                if errors.is_empty() =>
            {
                Ok(Validated {
                    filename,
                    content_type,
                    sha256,
                    plan,
                    owner_ref,
                })
            }
            _ => Err(FilesError::Invalid(errors)),
        }
    }

    fn declared_facts(row: &PendingRow, purpose: Purpose) -> UploadFacts {
        UploadFacts {
            purpose,
            size: u64::try_from(row.declared_size).unwrap_or(0),
            content_type: row.declared_content_type.clone(),
            filename: row.object.filename.clone(),
            verified: false,
        }
    }

    /// Best effort: deletes a key outside any transaction. The ledger finishes the job.
    async fn best_effort_delete(&self, key: &str) {
        if let Err(e) = self.store.delete_all_versions(&self.bucket, key).await {
            tracing::warn!(error = %e, "files: an immediate delete failed; the ledger will retry");
        }
    }

    /// `ttl` capped at what the store's credentials allow, so a reported expiry is the URL's.
    async fn url_ttl(&self, ttl: Duration, now: Timestamp) -> Result<Duration, FilesError> {
        let cap = self
            .store
            .presign_ttl_cap(now)
            .await
            .map_err(|e| error::store(&e))?;
        Ok(cap.map_or(ttl, |cap| ttl.min(cap)))
    }

    async fn presign_parts(
        &self,
        row: &PendingRow,
        numbers: &[u32],
        now: Timestamp,
    ) -> Result<(Vec<PartUrl>, Timestamp), FilesError> {
        let ttl = self
            .url_ttl(self.config.limits.url_ttl(now, row.expires_at), now)
            .await?;
        let expiry = plus(now, ttl.as_secs());
        let mode = UploadMode::parse(&row.mode).ok_or(FilesError::Internal)?;
        let mut parts = Vec::with_capacity(numbers.len());
        for &n in numbers {
            let url = match mode {
                UploadMode::Single => {
                    self.store
                        .presign_put(&self.bucket, &row.object.key, ttl, now)
                        .await
                }
                UploadMode::Multipart => {
                    let id = row.multipart_id.as_deref().ok_or_else(|| {
                        FilesError::Conflict("the upload is still being prepared".to_owned())
                    })?;
                    self.store
                        .presign_part(&self.bucket, &row.object.key, id, n, ttl, now)
                        .await
                }
            }
            .map_err(|e| error::store(&e))?;
            parts.push(PartUrl { n, url });
        }
        Ok((parts, expiry))
    }

    /// The parts of a pending upload the store holds.
    async fn stored_parts(&self, row: &PendingRow) -> Result<Vec<UploadedPart>, FilesError> {
        let mode = UploadMode::parse(&row.mode).ok_or(FilesError::Internal)?;
        match mode {
            UploadMode::Single => {
                let head = self
                    .store
                    .head(&self.bucket, &row.object.key)
                    .await
                    .map_err(|e| error::store(&e))?;
                Ok(head
                    .map(|h| {
                        vec![UploadedPart {
                            n: 1,
                            etag: h.etag,
                            size: h.size,
                        }]
                    })
                    .unwrap_or_default())
            }
            UploadMode::Multipart => {
                let Some(id) = row.multipart_id.as_deref() else {
                    return Ok(Vec::new());
                };
                match self
                    .store
                    .list_parts(&self.bucket, &row.object.key, id)
                    .await
                {
                    Ok(parts) => Ok(parts
                        .into_iter()
                        .map(|p| UploadedPart {
                            n: p.n,
                            etag: p.etag,
                            size: p.size,
                        })
                        .collect()),
                    Err(StoreError::NoSuchUpload) => Ok(Vec::new()),
                    Err(e) => Err(error::store(&e)),
                }
            }
        }
    }

    // ------------------------------------------------------------------ completion

    /// Step 1: read, authorize, track the attempt. `Ok(Err(meta))` is an upload that is already
    /// complete.
    async fn begin_completion(
        &self,
        cx: &Ctx,
        upload_id: Uuid,
        parts: &[CompletedPart],
    ) -> Result<Started, FilesError> {
        let creator = cx.actor().user_id().as_uuid();
        let now = cx.now();
        let mut tx = self.begin(cx).await?;
        let Some(pending) =
            repo::select_pending(&mut tx, cx.principal(), upload_id, creator, now, false).await?
        else {
            // Completing twice answers the same file.
            let row = repo::select_object(
                &mut tx,
                cx.principal(),
                upload_id,
                Filter {
                    creator: Some(creator),
                    statuses: Some(&["ready"]),
                    lock: false,
                },
            )
            .await?
            .ok_or(FilesError::NotFound)?;
            self.auth
                .for_existing(
                    &mut tx,
                    cx,
                    row.owner_id,
                    &parse_ref(&row)?,
                    AttachmentAction::Read,
                )
                .await?;
            let meta = meta(&row)?;
            Self::commit(tx).await?;
            return Ok(Started::Done(meta));
        };
        let mode = UploadMode::parse(&pending.mode).ok_or(FilesError::Internal)?;
        match (mode, parts.is_empty()) {
            (UploadMode::Single, false) => {
                return Err(field(
                    "/parts",
                    "not_allowed",
                    "parts are only for multipart uploads",
                ));
            }
            (UploadMode::Multipart, true) => {
                return Err(field("/parts", "required", "list every part with its ETag"));
            }
            _ => {}
        }
        let purpose = purpose_of(&pending.object)?;
        let owner_ref = parse_ref(&pending.object)?;
        let loaded = self
            .auth
            .for_upload(
                &mut tx,
                cx,
                &owner_ref,
                Some(pending.object.owner_id),
                Self::declared_facts(&pending, purpose),
            )
            .await?;
        let attempt = if mode == UploadMode::Single {
            let entity_type = loaded.entity_type.as_deref().ok_or(FilesError::Internal)?;
            let attempt_id = Uuid::now_v7();
            let key = keys::attempt_key(
                &loaded.owner.module,
                entity_type,
                loaded.owner.id,
                purpose,
                pending.object.id,
                attempt_id,
            );
            repo::insert_attempt(
                &mut tx,
                attempt_id,
                pending.object.id,
                &pending.object.bucket,
                &key,
                now,
            )
            .await?;
            Some((attempt_id, key))
        } else {
            None
        };
        Self::commit(tx).await?;
        Ok(Started::Go { pending, attempt })
    }

    /// Sniffs the first bytes of `key` and checks the purpose.
    async fn sniff_key(
        &self,
        key: &str,
        declared_type: &str,
        purpose: Purpose,
    ) -> Result<Result<String, FilesError>, StoreError> {
        let head = self
            .store
            .read_range(&self.bucket, key, 0..SNIFF_BYTES)
            .await?;
        let content_type = sniff::sniff(declared_type, &head);
        if sniff::purpose_accepts(purpose, &content_type) {
            Ok(Ok(content_type))
        } else {
            Ok(Err(field(
                "/purpose",
                "wrong_type",
                "the file is not an image this service accepts",
            )))
        }
    }

    /// Step 2 of a single upload: copy staging to the attempt key and verify the copy.
    async fn verify_single(
        &self,
        row: &PendingRow,
        purpose: Purpose,
        attempt_key: &str,
    ) -> Result<Verified, Failed> {
        let unavailable = |e: &StoreError, phase| failed(error::store(e), phase);
        let declared = u64::try_from(row.declared_size).unwrap_or(0);
        let staging = &row.object.key;
        let head = self
            .store
            .head(&self.bucket, staging)
            .await
            .map_err(|e| unavailable(&e, Phase::BeforeCopy))?
            .ok_or_else(|| {
                failed(
                    FilesError::Conflict("nothing has been uploaded yet".to_owned()),
                    Phase::BeforeCopy,
                )
            })?;
        if head.size != declared {
            return Err(failed(
                field(
                    "/size",
                    "mismatch",
                    "the uploaded size differs from the declared size",
                ),
                Phase::BeforeCopy,
            ));
        }
        match self
            .store
            .copy(&self.bucket, staging, attempt_key, &head.etag)
            .await
        {
            Ok(()) => {}
            Err(StoreError::PreconditionFailed) => {
                return Err(failed(
                    FilesError::Conflict(
                        "the uploaded object changed during completion; complete again".to_owned(),
                    ),
                    Phase::BeforeCopy,
                ));
            }
            Err(StoreError::NotFound) => {
                return Err(failed(
                    FilesError::Conflict("nothing has been uploaded yet".to_owned()),
                    Phase::BeforeCopy,
                ));
            }
            Err(e) => return Err(unavailable(&e, Phase::CopyUnknown)),
        }
        // From here on only the attempt's own copy is read.
        let copy_head = self
            .store
            .head(&self.bucket, attempt_key)
            .await
            .map_err(|e| unavailable(&e, Phase::AfterCopy))?
            .ok_or_else(|| {
                tracing::error!("files: the attempt copy vanished");
                failed(FilesError::Unavailable, Phase::AfterCopy)
            })?;
        if copy_head.size != declared {
            return Err(failed(
                field(
                    "/size",
                    "mismatch",
                    "the uploaded size differs from the declared size",
                ),
                Phase::AfterCopy,
            ));
        }
        let content_type = self
            .sniff_key(attempt_key, &row.declared_content_type, purpose)
            .await
            .map_err(|e| unavailable(&e, Phase::AfterCopy))?
            .map_err(|e| failed(e, Phase::AfterCopy))?;
        if let Some(want) = row.declared_sha256.as_deref() {
            let got = self
                .store
                .sha256(&self.bucket, attempt_key)
                .await
                .map_err(|e| unavailable(&e, Phase::AfterCopy))?;
            if got.as_slice() != want {
                return Err(failed(
                    field(
                        "/sha256",
                        "mismatch",
                        "the uploaded content has a different sha256",
                    ),
                    Phase::AfterCopy,
                ));
            }
        }
        Ok(Verified {
            content_type,
            size: declared,
        })
    }

    /// Step 2 of a multipart upload.
    async fn verify_multipart(
        &self,
        row: &PendingRow,
        purpose: Purpose,
        client: &[CompletedPart],
    ) -> Result<MultipartVerdict, FilesError> {
        let key = &row.object.key;
        let declared = u64::try_from(row.declared_size).unwrap_or(0);
        let part_size = u64::try_from(row.part_size).unwrap_or(1);
        let part_count = u32::try_from(row.part_count).unwrap_or(0);
        let mpu = row
            .multipart_id
            .as_deref()
            .ok_or_else(|| FilesError::Conflict("the upload is still being prepared".to_owned()))?;
        let mut finished_elsewhere = false;
        match self.store.list_parts(&self.bucket, key, mpu).await {
            Ok(stored) => {
                let bad = bad_parts(&stored, client, declared, part_size, part_count);
                if !bad.is_empty() {
                    let list = bad
                        .iter()
                        .map(u32::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Ok(MultipartVerdict::Retry(field(
                        "/parts",
                        "invalid",
                        format!(
                            "parts {list} are missing, have the wrong size or a different ETag; \
                             upload them again (refresh the upload for new URLs) and complete"
                        ),
                    )));
                }
                let ordered: Vec<CompletedPart> = stored
                    .iter()
                    .map(|p| CompletedPart {
                        n: p.n,
                        etag: p.etag.clone(),
                    })
                    .collect();
                match self
                    .store
                    .complete_multipart(&self.bucket, key, mpu, &ordered)
                    .await
                {
                    Ok(()) => {}
                    Err(StoreError::NoSuchUpload) => finished_elsewhere = true,
                    Err(e) => return Err(error::store(&e)),
                }
            }
            Err(StoreError::NoSuchUpload) => finished_elsewhere = true,
            Err(e) => return Err(error::store(&e)),
        }
        let head = self
            .store
            .head(&self.bucket, key)
            .await
            .map_err(|e| error::store(&e))?;
        let Some(head) = head else {
            return Ok(MultipartVerdict::Gone);
        };
        if finished_elsewhere && head.size != declared {
            return Ok(MultipartVerdict::Gone);
        }
        let again = "The upload cannot be repaired: register a new upload.";
        if head.size != declared {
            return Ok(MultipartVerdict::Terminal(field(
                "/size",
                "mismatch",
                format!("the assembled size differs from the declared size. {again}"),
            )));
        }
        match self
            .sniff_key(key, &row.declared_content_type, purpose)
            .await
            .map_err(|e| error::store(&e))?
        {
            Ok(content_type) => Ok(MultipartVerdict::Pass(Verified {
                content_type,
                size: declared,
            })),
            Err(_) => Ok(MultipartVerdict::Terminal(field(
                "/purpose",
                "wrong_type",
                format!("the file is not an image this service accepts. {again}"),
            ))),
        }
    }

    /// What happens to a completion attempt's row when the attempt did not win.
    async fn retire_attempt(
        &self,
        tx: &mut Tx,
        attempt: &(Uuid, String),
        phase: Phase,
        now: Timestamp,
    ) -> Result<(), FilesError> {
        match phase {
            Phase::BeforeCopy => {
                repo::delete_attempt(tx, attempt.0).await?;
            }
            Phase::CopyUnknown => {
                repo::ledger_attempt(tx, attempt.0, plus(now, self.settle())).await?;
            }
            Phase::AfterCopy => {
                repo::ledger_attempt(tx, attempt.0, now).await?;
            }
        }
        Ok(())
    }

    /// Step 3 for a single upload: lock the row and decide winner or loser.
    async fn finish_single(
        &self,
        cx: &Ctx,
        pending: &PendingRow,
        attempt: &(Uuid, String),
        outcome: Result<Verified, Failed>,
    ) -> Result<FileMeta, FilesError> {
        let creator = cx.actor().user_id().as_uuid();
        let now = cx.now();
        let upload_id = pending.object.id;
        let phase = outcome
            .as_ref()
            .map_or_else(|f| f.phase, |_| Phase::AfterCopy);
        let mut tx = self.begin(cx).await?;
        let row = repo::select_object(
            &mut tx,
            cx.principal(),
            upload_id,
            Filter {
                creator: Some(creator),
                statuses: None,
                lock: true,
            },
        )
        .await?;
        let decision = self
            .decide_single(&mut tx, cx, row, &outcome, now, upload_id)
            .await;
        match decision {
            Ok(Decision::AlreadyReady(row)) => {
                // A concurrent or earlier completion won; this attempt is retired.
                self.retire_attempt(&mut tx, attempt, phase, now).await?;
                let answer = meta(&row)?;
                Self::commit(tx).await?;
                self.delete_if_written(&attempt.1, phase).await;
                Ok(answer)
            }
            Ok(Decision::Win(row, loaded)) => {
                let Ok(verified) = outcome else {
                    return Err(FilesError::Internal);
                };
                // Own the attempt first: when the sweeper already retired it into the ledger, its
                // key is scheduled for deletion and must not be published. Dropping the
                // transaction rolls back; the ledger keeps the key.
                if !repo::delete_attempt(&mut tx, attempt.0).await? {
                    return Err(FilesError::Conflict(
                        "the completion was superseded; retry it".to_owned(),
                    ));
                }
                let sha = pending.declared_sha256.clone();
                let size = to_i64(verified.size)?;
                let published = repo::publish(
                    &mut tx,
                    row.id,
                    &repo::Publish {
                        key: Some(&attempt.1),
                        content_type: &verified.content_type,
                        size,
                        sha256: sha.as_deref(),
                        now,
                    },
                )
                .await?;
                if !published {
                    return Err(FilesError::Internal);
                }
                let url_expires = repo::delete_upload(&mut tx, row.id).await?.unwrap_or(now);
                // The still-valid PUT URL can recreate the staging key: ledger it until the URL
                // and the settle time are over.
                let staging = row.key.clone();
                repo::ledger_insert(
                    &mut tx,
                    &row.bucket,
                    &staging,
                    Some(row.id),
                    None,
                    plus(url_expires, self.settle()),
                    Reason::Staging,
                )
                .await?;
                let mut done = row;
                done.key = attempt.1.clone();
                done.status = "ready".to_owned();
                done.content_type = verified.content_type.clone();
                done.size_bytes = Some(size);
                done.sha256 = sha;
                events::uploaded(
                    &self.events,
                    &mut tx,
                    &loaded,
                    &FileUploadedV1 {
                        file_id: done.id,
                        owner_ref: done.owner_ref.clone(),
                        purpose: purpose_of(&done)?,
                        filename: done.filename.clone(),
                        content_type: done.content_type.clone(),
                        size_bytes: verified.size,
                    },
                )
                .await?;
                let answer = meta(&done)?;
                Self::commit(tx).await?;
                self.best_effort_delete(&staging).await;
                Ok(answer)
            }
            Err(error) => {
                // Not the winner: retire the attempt and commit the bookkeeping.
                self.retire_attempt(&mut tx, attempt, phase, now).await?;
                Self::commit(tx).await?;
                self.delete_if_written(&attempt.1, phase).await;
                Err(error)
            }
        }
    }

    async fn decide_single(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: Option<ObjectRow>,
        outcome: &Result<Verified, Failed>,
        now: Timestamp,
        upload_id: Uuid,
    ) -> Result<Decision, FilesError> {
        let row = row.ok_or(FilesError::NotFound)?;
        match row.status.as_str() {
            "ready" => {
                let owner_ref = parse_ref(&row)?;
                self.auth
                    .for_existing(tx, cx, row.owner_id, &owner_ref, AttachmentAction::Read)
                    .await?;
                return Ok(Decision::AlreadyReady(row));
            }
            "pending" => {}
            _ => return Err(FilesError::NotFound),
        }
        let expires = repo::upload_expires_at(tx, upload_id).await?;
        if expires.is_none_or(|e| e <= now) {
            return Err(FilesError::NotFound);
        }
        let verified = match outcome {
            Ok(verified) => verified,
            Err(failed) => return Err(failed.error.clone()),
        };
        let loaded = self
            .auth
            .for_upload(
                tx,
                cx,
                &parse_ref(&row)?,
                Some(row.owner_id),
                UploadFacts {
                    purpose: purpose_of(&row)?,
                    size: verified.size,
                    content_type: verified.content_type.clone(),
                    filename: row.filename.clone(),
                    verified: true,
                },
            )
            .await?;
        Ok(Decision::Win(row, loaded))
    }

    async fn delete_if_written(&self, key: &str, phase: Phase) {
        if phase == Phase::AfterCopy {
            self.best_effort_delete(key).await;
        }
    }

    /// Step 3 for a multipart upload.
    async fn finish_multipart(
        &self,
        cx: &Ctx,
        pending: &PendingRow,
        verdict: MultipartVerdict,
    ) -> Result<FileMeta, FilesError> {
        let creator = cx.actor().user_id().as_uuid();
        let now = cx.now();
        let id = pending.object.id;
        let mut tx = self.begin(cx).await?;
        let row = repo::select_object(
            &mut tx,
            cx.principal(),
            id,
            Filter {
                creator: Some(creator),
                statuses: None,
                lock: true,
            },
        )
        .await?
        .ok_or(FilesError::NotFound)?;
        if row.status == "ready" {
            // Another completion won; nothing is deleted.
            let owner_ref = parse_ref(&row)?;
            self.auth
                .for_existing(
                    &mut tx,
                    cx,
                    row.owner_id,
                    &owner_ref,
                    AttachmentAction::Read,
                )
                .await?;
            let answer = meta(&row)?;
            Self::commit(tx).await?;
            return Ok(answer);
        }
        if row.status != "pending" {
            return Err(FilesError::NotFound);
        }
        let expires = repo::upload_expires_at(&mut tx, id).await?;
        if expires.is_none_or(|e| e <= now) {
            return Err(FilesError::NotFound);
        }
        let purpose = purpose_of(&row)?;
        let owner_ref = parse_ref(&row)?;
        let verdict = match verdict {
            MultipartVerdict::Pass(verified) => {
                // The owner is judged again with the verified facts; a refusal ends the upload.
                match self
                    .auth
                    .for_upload(
                        &mut tx,
                        cx,
                        &owner_ref,
                        Some(row.owner_id),
                        UploadFacts {
                            purpose,
                            size: verified.size,
                            content_type: verified.content_type.clone(),
                            filename: row.filename.clone(),
                            verified: true,
                        },
                    )
                    .await
                {
                    Ok(loaded) => Ok((verified, loaded)),
                    // Only a refusal of the verified facts is terminal; the rest leaves the
                    // upload pending, so a retry can finish it.
                    Err(e @ FilesError::Invalid(_)) => Err(e),
                    Err(other) => return Err(other),
                }
            }
            MultipartVerdict::Terminal(e) => Err(e),
            MultipartVerdict::Gone => {
                return Err(FilesError::Conflict(
                    "the multipart upload no longer exists; register a new upload".to_owned(),
                ));
            }
            MultipartVerdict::Retry(e) => return Err(e),
        };

        match verdict {
            Ok((verified, loaded)) => {
                let sha: Option<Vec<u8>> = None;
                let published = repo::publish(
                    &mut tx,
                    id,
                    &repo::Publish {
                        key: None,
                        content_type: &verified.content_type,
                        size: to_i64(verified.size)?,
                        sha256: sha.as_deref(),
                        now,
                    },
                )
                .await?;
                if !published {
                    return Err(FilesError::Internal);
                }
                repo::delete_upload(&mut tx, id).await?;
                let mut done = row.clone();
                done.status = "ready".to_owned();
                done.content_type = verified.content_type.clone();
                done.size_bytes = Some(to_i64(verified.size)?);
                events::uploaded(
                    &self.events,
                    &mut tx,
                    &loaded,
                    &FileUploadedV1 {
                        file_id: done.id,
                        owner_ref: done.owner_ref.clone(),
                        purpose,
                        filename: done.filename.clone(),
                        content_type: done.content_type.clone(),
                        size_bytes: verified.size,
                    },
                )
                .await?;
                let answer = meta(&done)?;
                Self::commit(tx).await?;
                Ok(answer)
            }
            Err(error) => {
                // Terminal: the row becomes a tombstone and the multipart key is ledgered with
                // its upload id.
                repo::tombstone(&mut tx, id, now).await?;
                repo::delete_upload(&mut tx, id).await?;
                repo::ledger_insert(
                    &mut tx,
                    &row.bucket,
                    &row.key,
                    Some(id),
                    pending.multipart_id.as_deref(),
                    now,
                    Reason::Deleted,
                )
                .await?;
                Self::commit(tx).await?;
                if let Some(mpu) = pending.multipart_id.as_deref()
                    && let Err(e) = self
                        .store
                        .abort_multipart(&self.bucket, &row.key, mpu)
                        .await
                {
                    tracing::warn!(error = %e, "files: abort after a terminal failure failed");
                }
                self.best_effort_delete(&row.key).await;
                Err(error)
            }
        }
    }
}

/// The numbers of the parts that are not as the upload needs them: missing, of the wrong size,
/// or with an ETag other than the one the client sent; client parts outside the upload and
/// repeated parts count as wrong too.
fn bad_parts(
    stored: &[crate::store::StoredPart],
    client: &[CompletedPart],
    size: u64,
    part_size: u64,
    part_count: u32,
) -> Vec<u32> {
    let unquote = |etag: &str| etag.trim_matches('"').to_owned();
    let mut bad = Vec::new();
    for n in 1..=part_count {
        let want = expected_part_size(size, part_size, part_count, n);
        let stored_part = stored.iter().find(|p| p.n == n);
        let sent: Vec<&CompletedPart> = client.iter().filter(|p| p.n == n).collect();
        let ok = match (stored_part, sent.as_slice(), want) {
            (Some(s), [c], Some(want)) => s.size == want && unquote(&s.etag) == unquote(&c.etag),
            _ => false,
        };
        if !ok {
            bad.push(n);
        }
    }
    for c in client {
        if c.n == 0 || c.n > part_count {
            bad.push(c.n);
        }
    }
    bad.sort_unstable();
    bad.dedup();
    bad
}

#[async_trait]
impl FilesService for Files {
    #[tracing::instrument(skip_all, fields(size = req.size))]
    async fn register_upload(
        &self,
        cx: &Ctx,
        req: RegisterUpload,
    ) -> Result<UploadTicket, FilesError> {
        self.guard()?;
        if req.purpose == Purpose::Media {
            return Err(field(
                "/purpose",
                "not_allowed",
                "media is ingested by the owning module, not uploaded",
            ));
        }
        let v = self.validate(&req)?;
        let now = cx.now();
        let expires_at = plus(now, self.config.upload_ttl_s);
        let ttl = self
            .url_ttl(self.config.limits.url_ttl(now, expires_at), now)
            .await?;
        let url_expires_at = plus(now, ttl.as_secs());
        let mut tx = self.begin(cx).await?;
        let loaded = self
            .auth
            .for_upload(
                &mut tx,
                cx,
                &v.owner_ref,
                None,
                UploadFacts {
                    purpose: req.purpose,
                    size: req.size,
                    content_type: v.content_type.clone(),
                    filename: v.filename.clone(),
                    verified: false,
                },
            )
            .await?;
        let entity_type = loaded.entity_type.as_deref().ok_or(FilesError::Internal)?;
        let file_id = Uuid::now_v7();
        let key = match v.plan.mode {
            UploadMode::Single => keys::staging_key(file_id),
            UploadMode::Multipart => keys::multipart_key(
                &loaded.owner.module,
                entity_type,
                loaded.owner.id,
                req.purpose,
                file_id,
            ),
        };
        let owner_ref = loaded.owner.reference.to_string();
        let data_class = loaded.acl.data_class.map(wrapt_authz::DataClass::as_str);
        let agent_ref = cx.principal().agent.as_ref().map(|a| a.subject.to_string());
        repo::insert_object(
            &mut tx,
            &repo::NewObject {
                id: file_id,
                bucket: &self.bucket,
                key: &key,
                owner_ref: &owner_ref,
                owner_id: loaded.owner.id,
                owner_prefix: &keys::owner_prefix(
                    &loaded.owner.module,
                    entity_type,
                    loaded.owner.id,
                ),
                purpose: req.purpose.as_str(),
                filename: &v.filename,
                data_class,
                content_type: &v.content_type,
                created_by: cx.actor().user_id().as_uuid(),
                agent_ref: agent_ref.as_deref(),
                now,
            },
        )
        .await?;
        repo::insert_upload(
            &mut tx,
            &repo::NewUpload {
                object_id: file_id,
                mode: v.plan.mode.as_str(),
                declared_size: to_i64(req.size)?,
                declared_sha256: v.sha256.as_ref().map(<[u8; 32]>::as_slice),
                declared_content_type: &v.content_type,
                part_size: to_i64(v.plan.part_size)?,
                part_count: i32::try_from(v.plan.part_count).map_err(|_| FilesError::Internal)?,
                expires_at,
                url_expires_at,
            },
        )
        .await?;
        match v.plan.mode {
            UploadMode::Single => {
                let url = self
                    .store
                    .presign_put(&self.bucket, &key, ttl, now)
                    .await
                    .map_err(|e| error::store(&e))?;
                Self::commit(tx).await?;
                Ok(UploadTicket {
                    upload_id: file_id,
                    mode: UploadMode::Single,
                    part_size: v.plan.part_size,
                    parts: vec![PartUrl { n: 1, url }],
                    expires_at,
                })
            }
            UploadMode::Multipart => {
                // The row is tracked before anything exists in the store.
                Self::commit(tx).await?;
                let upload_id = match self.store.create_multipart(&self.bucket, &key).await {
                    Ok(id) => id,
                    Err(e) => {
                        let mut tx = self.begin(cx).await?;
                        repo::tombstone(&mut tx, file_id, now).await?;
                        repo::delete_upload(&mut tx, file_id).await?;
                        Self::commit(tx).await?;
                        return Err(error::store(&e));
                    }
                };
                let mut tx = self.begin(cx).await?;
                if !repo::set_multipart_id(&mut tx, file_id, &upload_id).await? {
                    // A purge removed the row while the store was creating the upload: nothing
                    // knows the upload id, so it ends here. If the abort fails the ledger keeps it
                    // (it aborts again until the store no longer knows the upload).
                    drop(tx);
                    if self
                        .store
                        .abort_multipart(&self.bucket, &key, &upload_id)
                        .await
                        .is_err()
                    {
                        let mut tx = self.begin(cx).await?;
                        repo::ledger_insert(
                            &mut tx,
                            &self.bucket,
                            &key,
                            Some(file_id),
                            Some(&upload_id),
                            now,
                            Reason::Erased,
                        )
                        .await?;
                        Self::commit(tx).await?;
                    }
                    return Err(FilesError::NotFound);
                }
                Self::commit(tx).await?;
                let mut parts = Vec::with_capacity(v.plan.part_count as usize);
                for n in 1..=v.plan.part_count {
                    let url = self
                        .store
                        .presign_part(&self.bucket, &key, &upload_id, n, ttl, now)
                        .await
                        .map_err(|e| error::store(&e))?;
                    parts.push(PartUrl { n, url });
                }
                Ok(UploadTicket {
                    upload_id: file_id,
                    mode: UploadMode::Multipart,
                    part_size: v.plan.part_size,
                    parts,
                    expires_at,
                })
            }
        }
    }

    #[tracing::instrument(skip_all, fields(upload_id = %upload_id))]
    async fn upload(&self, cx: &Ctx, upload_id: Uuid) -> Result<UploadState, FilesError> {
        self.guard()?;
        let mut tx = self.begin(cx).await?;
        let pending = repo::select_pending(
            &mut tx,
            cx.principal(),
            upload_id,
            cx.actor().user_id().as_uuid(),
            cx.now(),
            false,
        )
        .await?
        .ok_or(FilesError::NotFound)?;
        self.auth
            .for_existing(
                &mut tx,
                cx,
                pending.object.owner_id,
                &parse_ref(&pending.object)?,
                AttachmentAction::Read,
            )
            .await?;
        Self::commit(tx).await?;
        let uploaded_parts = self.stored_parts(&pending).await?;
        Ok(UploadState {
            upload_id,
            file_id: upload_id,
            mode: UploadMode::parse(&pending.mode).ok_or(FilesError::Internal)?,
            status: FileStatus::Pending,
            part_size: u64::try_from(pending.part_size).unwrap_or(0),
            part_count: u32::try_from(pending.part_count).unwrap_or(0),
            uploaded_parts,
            expires_at: pending.expires_at,
        })
    }

    #[tracing::instrument(skip_all, fields(upload_id = %upload_id))]
    async fn refresh_upload(
        &self,
        cx: &Ctx,
        upload_id: Uuid,
        parts: Option<Vec<u32>>,
    ) -> Result<UploadUrls, FilesError> {
        self.guard()?;
        let creator = cx.actor().user_id().as_uuid();
        let mut tx = self.begin(cx).await?;
        let pending =
            repo::select_pending(&mut tx, cx.principal(), upload_id, creator, cx.now(), false)
                .await?
                .ok_or(FilesError::NotFound)?;
        let purpose = purpose_of(&pending.object)?;
        self.auth
            .for_upload(
                &mut tx,
                cx,
                &parse_ref(&pending.object)?,
                Some(pending.object.owner_id),
                Self::declared_facts(&pending, purpose),
            )
            .await?;
        Self::commit(tx).await?;
        let count = u32::try_from(pending.part_count).unwrap_or(0);
        let numbers = if let Some(mut wanted) = parts {
            wanted.sort_unstable();
            wanted.dedup();
            if wanted.is_empty() || wanted.iter().any(|n| *n == 0 || *n > count) {
                return Err(field(
                    "/parts",
                    "invalid",
                    format!("part numbers run from 1 to {count}"),
                ));
            }
            wanted
        } else {
            let have = self.stored_parts(&pending).await?;
            (1..=count)
                .filter(|n| !have.iter().any(|p| p.n == *n))
                .collect()
        };
        let now = cx.now();
        let (urls, expiry) = self.presign_parts(&pending, &numbers, now).await?;
        // The ledger and the sweeper rely on `url_expires_at` covering every URL issued.
        let mut tx = self.begin(cx).await?;
        repo::select_pending(&mut tx, cx.principal(), upload_id, creator, now, true)
            .await?
            .ok_or(FilesError::NotFound)?;
        repo::raise_url_expiry(&mut tx, upload_id, expiry).await?;
        Self::commit(tx).await?;
        Ok(UploadUrls {
            parts: urls,
            expires_at: pending.expires_at,
        })
    }

    #[tracing::instrument(skip_all, fields(upload_id = %upload_id))]
    async fn complete_upload(
        &self,
        cx: &Ctx,
        upload_id: Uuid,
        parts: Vec<CompletedPart>,
    ) -> Result<FileMeta, FilesError> {
        self.guard()?;
        // Step 1: read, authorize and track the attempt (one transaction, committed).
        let (pending, attempt) = match self.begin_completion(cx, upload_id, &parts).await? {
            Started::Done(done) => return Ok(done),
            Started::Go { pending, attempt } => (pending, attempt),
        };
        let purpose = purpose_of(&pending.object)?;
        // Step 2: store work, no transaction open. Step 3: decide.
        if let Some(attempt) = attempt {
            let outcome = self.verify_single(&pending, purpose, &attempt.1).await;
            self.finish_single(cx, &pending, &attempt, outcome).await
        } else {
            match self.verify_multipart(&pending, purpose, &parts).await? {
                MultipartVerdict::Retry(e) => Err(e),
                verdict => self.finish_multipart(cx, &pending, verdict).await,
            }
        }
    }

    #[tracing::instrument(skip_all, fields(file_id = %file_id))]
    async fn get(&self, cx: &Ctx, file_id: Uuid) -> Result<FileMeta, FilesError> {
        self.guard()?;
        let mut tx = self.begin(cx).await?;
        let row = repo::select_object(
            &mut tx,
            cx.principal(),
            file_id,
            Filter {
                creator: None,
                statuses: Some(&["ready"]),
                lock: false,
            },
        )
        .await?
        .ok_or(FilesError::NotFound)?;
        self.auth
            .for_existing(
                &mut tx,
                cx,
                row.owner_id,
                &parse_ref(&row)?,
                AttachmentAction::Read,
            )
            .await?;
        let answer = meta(&row)?;
        Self::commit(tx).await?;
        Ok(answer)
    }

    #[tracing::instrument(skip_all)]
    async fn list_for_owner(&self, cx: &Ctx, owner_ref: &Ref) -> Result<Vec<FileMeta>, FilesError> {
        self.guard()?;
        let mut tx = self.begin(cx).await?;
        let loaded = self.auth.for_list(&mut tx, cx, owner_ref).await?;
        let rows = repo::list_ready(&mut tx, cx.principal(), loaded.owner.id).await?;
        let metas = rows.iter().map(meta).collect::<Result<Vec<_>, _>>()?;
        Self::commit(tx).await?;
        Ok(metas)
    }

    #[tracing::instrument(skip_all, fields(file_id = %file_id))]
    async fn download_url(&self, cx: &Ctx, file_id: Uuid) -> Result<DownloadUrl, FilesError> {
        self.guard()?;
        let mut tx = self.begin(cx).await?;
        let row = repo::select_object(
            &mut tx,
            cx.principal(),
            file_id,
            Filter {
                creator: None,
                statuses: Some(&["ready"]),
                lock: false,
            },
        )
        .await?
        .ok_or(FilesError::NotFound)?;
        let owner_ref = parse_ref(&row)?;
        let loaded = self
            .auth
            .for_existing(
                &mut tx,
                cx,
                row.owner_id,
                &owner_ref,
                AttachmentAction::Read,
            )
            .await?;
        // Restricted downloads are audited in the read transaction, before a URL exists.
        let owner = &loaded.owner;
        if owner.visibility == wrapt_authz::Visibility::Restricted || owner.data_class.is_some() {
            audit::download(
                &mut tx,
                cx,
                (owner.reference.clone(), owner.id),
                row.id,
                &row.purpose,
                owner.data_class.map(wrapt_authz::DataClass::as_str),
            )
            .await?;
        }
        let now = cx.now();
        let ttl = self
            .url_ttl(Duration::from_secs(self.config.limits.download_ttl_s), now)
            .await?;
        let url = self
            .store
            .presign_get(
                &row.bucket,
                &row.key,
                ttl,
                now,
                &row.content_type,
                &sniff::content_disposition(&row.content_type, &row.filename),
            )
            .await
            .map_err(|e| error::store(&e))?;
        Self::commit(tx).await?;
        Ok(DownloadUrl {
            url,
            expires_at: plus(now, ttl.as_secs()),
        })
    }

    #[tracing::instrument(skip_all, fields(file_id = %file_id))]
    async fn delete(&self, cx: &Ctx, file_id: Uuid) -> Result<(), FilesError> {
        self.guard()?;
        let mut tx = self.begin(cx).await?;
        let row = repo::select_object(
            &mut tx,
            cx.principal(),
            file_id,
            Filter {
                creator: None,
                statuses: Some(&["ready"]),
                lock: true,
            },
        )
        .await?
        .ok_or(FilesError::NotFound)?;
        let loaded = self
            .auth
            .for_existing(
                &mut tx,
                cx,
                row.owner_id,
                &parse_ref(&row)?,
                AttachmentAction::Delete,
            )
            .await?;
        if row.legal_hold {
            return Err(FilesError::Conflict(
                "the file is under legal hold".to_owned(),
            ));
        }
        repo::tombstone(&mut tx, file_id, cx.now()).await?;
        events::removed(
            &self.events,
            &mut tx,
            &loaded,
            purpose_of(&row)?,
            &FileRemovedV1 {
                file_id,
                owner_ref: row.owner_ref.clone(),
                filename: row.filename.clone(),
            },
        )
        .await?;
        Self::commit(tx).await
    }

    #[tracing::instrument(skip_all, fields(file_id = %file_id, hold = hold))]
    async fn set_legal_hold(
        &self,
        cx: &Ctx,
        file_id: Uuid,
        hold: bool,
    ) -> Result<FileMeta, FilesError> {
        self.guard()?;
        require_admin(cx.principal()).map_err(error::authz)?;
        let mut tx = self.begin(cx).await?;
        let mut row = repo::select_object_admin(&mut tx, file_id, &["ready", "deleted"])
            .await?
            .ok_or(FilesError::NotFound)?;
        // A purge is irreversible from the moment its claim committed.
        if row.purge_claimed_at.is_some() {
            return Err(FilesError::Conflict(
                "the content is being or has been purged".to_owned(),
            ));
        }
        // Only published bytes can be held: an upload that never became ready is cleaned up
        // from the ledger without the hold check.
        if hold && row.ready_at.is_none() {
            return Err(FilesError::Conflict(
                "the file was never published; a legal hold applies to published files only"
                    .to_owned(),
            ));
        }
        if row.legal_hold != hold {
            repo::set_hold(&mut tx, file_id, hold, cx.now()).await?;
            audit::legal_hold(&mut tx, cx, (parse_ref(&row)?, row.owner_id), file_id, hold).await?;
            row.legal_hold = hold;
        }
        let answer = meta(&row)?;
        Self::commit(tx).await?;
        Ok(answer)
    }

    #[tracing::instrument(skip_all, fields(owner = %draft.owner))]
    async fn ingest(
        &self,
        cx: &Ctx,
        draft: IngestDraft,
        body: IngestBody,
    ) -> Result<FileMeta, FilesError> {
        self.ingest_impl(cx, draft, body).await
    }

    #[tracing::instrument(skip_all, fields(file_id = %file_id))]
    async fn content(
        &self,
        cx: &Ctx,
        file_id: Uuid,
    ) -> Result<wrapt_files_api::FileContent, FilesError> {
        self.content_impl(cx, file_id).await
    }

    #[tracing::instrument(skip_all)]
    async fn ingested(
        &self,
        cx: &Ctx,
        owner: &Ref,
        ingest_ref: &str,
    ) -> Result<Option<FileMeta>, FilesError> {
        self.ingested_impl(cx, owner, ingest_ref).await
    }

    #[tracing::instrument(skip_all, fields(file_id = %file_id))]
    async fn purge(&self, cx: &Ctx, file_id: Uuid) -> Result<PurgeOutcome, FilesError> {
        self.purge_impl(cx, file_id).await
    }

    #[tracing::instrument(skip_all)]
    async fn purge_owner_prefix(
        &self,
        cx: &Ctx,
        prefix: &str,
    ) -> Result<wrapt_files_api::PurgeProgress, FilesError> {
        self.purge_owner_prefix_impl(cx, prefix).await
    }

    #[tracing::instrument(skip_all, fields(package_ref = %draft.package_ref))]
    async fn package_media(
        &self,
        cx: &Ctx,
        draft: MediaPackageDraft,
    ) -> Result<PackagedMedia, FilesError> {
        self.package_media_impl(cx, draft).await
    }

    #[tracing::instrument(skip_all)]
    async fn packaged(
        &self,
        cx: &Ctx,
        owner: &Ref,
        package_ref: &str,
    ) -> Result<Option<PackagedMedia>, FilesError> {
        self.packaged_impl(cx, owner, package_ref).await
    }

    #[tracing::instrument(skip_all)]
    async fn media_grant(
        &self,
        cx: &Ctx,
        owner_ref: &Ref,
        prefix: &str,
        ttl: Duration,
    ) -> Result<MediaGrant, FilesError> {
        self.media_grant_at(cx, owner_ref, prefix, ttl, None).await
    }

    #[tracing::instrument(skip_all)]
    async fn media_grant_authorized(
        &self,
        cx: &Ctx,
        owner_ref: &Ref,
        prefix: &str,
        ttl: Duration,
        authorized_at: Timestamp,
    ) -> Result<MediaGrant, FilesError> {
        self.media_grant_at(cx, owner_ref, prefix, ttl, Some(authorized_at))
            .await
    }

    #[tracing::instrument(skip_all)]
    async fn revoke_media_grants(&self, cx: &Ctx, prefixes: &[String]) -> Result<(), FilesError> {
        self.revoke_media_grants_impl(cx, prefixes).await
    }

    fn media_toolchain(&self) -> MediaToolchainStatus {
        self.toolchain.status()
    }
}
