//! The projection job `notes.project` and the flush trigger that enqueues it (plan D11,
//! ADR-0033 "Projection job").
//!
//! A flush of people's changes enqueues `notes.project {note_id}` in its own transaction, delayed
//! 2 s. The job loads the persisted state, projects it and, in one Notes transaction, publishes
//! the projection (only when it is newer than the stored one), mirrors the references and
//! `@mentions` into the graph and emits `notes.note.edited`. Its last look, under the document's
//! write barrier, enqueues the next run when updates newer than the stored projection exist. A
//! lost job is found by the housekeeping sweep. Projection keeps running while `notes.enabled` is
//! off (plan D22).
//!
//! **No flush is left behind.** The unique key names the page and the `doc_seq` of the projection
//! stored when the job was enqueued ([`project_key`]), and every enqueue reads that projection in
//! the same statement as the newest update ([`enqueue`]):
//! - a waiting job absorbs the flushes that follow, as before, and loads them: its load takes the
//!   document's barrier, which each flush holds from its enqueue to its commit;
//! - a running job absorbs a flush only while the flush still reads the projection the job was
//!   enqueued for, that is before the job publishes. The job's last look takes the barrier after
//!   publishing, so such a flush has committed by then; the look sees it and enqueues a run;
//! - a flush after the last look reads the newer projection (a run publishes, or finds stored, a
//!   `doc_seq` above its key) and enqueues a job of its own, even while the finished run is still
//!   `running`. A run that finds the page trashed publishes nothing and does not look; the sweep
//!   projects the page once it is restored.
//!
//! A single per-note key could not give the last point: a flush between the last look and the
//! worker recording the outcome was absorbed by a job that would never look again.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_doc_format::{Projection, project, yjs};
use wrapt_events::AclSnapshot;
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec, LateJobs};
use wrapt_notes_api::{EditAuthor, NoteEditedV1, NotesError, SpaceKind};

use crate::collab::{FlushEvent, LoadError, LoadOptions, ProjectionTrigger, load_document};
use crate::events::NOTE_EDITED;
use crate::page_sql;
use crate::pages::row_acl;
use crate::projection::{block_index_json, publish_projected};
use crate::service::{Failure, Service, unavailable};
use crate::{NotesDeps, SCHEMA};

/// The job kind.
pub const PROJECT_KIND: &str = "notes.project";

/// How long a projection waits after a flush, and how long the next run waits when a run's last
/// look finds newer updates (plan D11: 2 s).
pub const PROJECT_DELAY: Duration = Duration::from_secs(2);

/// The arguments of `notes.project`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ProjectArgs {
    /// The page.
    pub note_id: Uuid,
}

/// The unique key of the projection job of `note` enqueued while the stored projection was at
/// `projected` (its `doc_seq`, 0 without one).
#[must_use]
pub fn project_key(note: Uuid, projected: i64) -> String {
    format!("{PROJECT_KIND}:{note}:{projected}")
}

/// The draft of a projection job for `note`, `delay` from now.
fn draft(note: Uuid, projected: i64, delay: Duration) -> JobDraft {
    let mut draft = JobDraft::new(PROJECT_KIND, &ProjectArgs { note_id: note })
        .unique_key(&project_key(note, projected));
    if !delay.is_zero() {
        draft = draft.delay(delay);
    }
    draft
}

/// Enqueues `notes.project` for `note` in `tx` (a flush, a run's last look or the housekeeping
/// sweep) when an update newer than the stored projection exists, keyed by that projection; a
/// pending or running job of the same key absorbs it. Returns whether the page needed it.
///
/// The newest update and the projection are read in one statement, so a job is only ever
/// enqueued for a projection that a visible update is newer than, and a run therefore always
/// publishes (or finds stored) a `doc_seq` above its key.
///
/// # Errors
/// [`NotesError::Unavailable`] when the jobs handle is not bound, the read fails or the enqueue
/// fails.
pub(crate) async fn enqueue(
    jobs: &LateJobs,
    tx: &mut Tx,
    note: Uuid,
    delay: Duration,
) -> Result<bool, NotesError> {
    let Some(jobs) = jobs.get() else {
        return Err(unavailable("the jobs handle is not bound"));
    };
    let (newest, projected): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE((SELECT max(seq) FROM notes.doc_update WHERE note_id = $1), 0),
                COALESCE((SELECT doc_seq FROM notes.projection WHERE note_id = $1), 0)",
    )
    .bind(note)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    if newest <= projected {
        return Ok(false);
    }
    jobs.enqueue(tx, draft(note, projected, delay))
        .await
        .map(|_| true)
        .map_err(unavailable)
}

/// The [`ProjectionTrigger`] of production: a flush of people's changes enqueues the job.
///
/// Without a bound jobs handle (a process without a worker registry, a test) the trigger does
/// nothing and the housekeeping sweep finds the unprojected page.
#[derive(Clone)]
pub struct JobTrigger {
    jobs: LateJobs,
}

impl std::fmt::Debug for JobTrigger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobTrigger").finish_non_exhaustive()
    }
}

impl JobTrigger {
    /// A trigger over `jobs`.
    #[must_use]
    pub fn new(jobs: LateJobs) -> Self {
        Self { jobs }
    }
}

impl ProjectionTrigger for JobTrigger {
    fn after_flush<'a>(
        &'a self,
        tx: &'a mut Tx,
        event: &'a FlushEvent,
    ) -> BoxFuture<'a, Result<(), NotesError>> {
        Box::pin(async move {
            if !event.human {
                return Ok(());
            }
            if self.jobs.get().is_none() {
                tracing::debug!(note = %event.note_id, "no jobs handle; the sweep will project");
                return Ok(());
            }
            // Saving people's work never depends on the queue: a failed enqueue is rolled back
            // to a savepoint and the housekeeping sweep projects the page instead.
            sqlx::query("SAVEPOINT notes_project_enqueue")
                .execute(&mut **tx)
                .await
                .map_err(unavailable)?;
            if let Err(error) = enqueue(&self.jobs, tx, event.note_id, PROJECT_DELAY).await {
                tracing::warn!(note = %event.note_id, %error, "the projection job cannot be enqueued; the sweep will project");
                sqlx::query("ROLLBACK TO SAVEPOINT notes_project_enqueue")
                    .execute(&mut **tx)
                    .await
                    .map_err(unavailable)?;
            }
            sqlx::query("RELEASE SAVEPOINT notes_project_enqueue")
                .execute(&mut **tx)
                .await
                .map_err(unavailable)?;
            Ok(())
        })
    }
}

/// Test seam of the projection job: runs between loading the document and writing.
#[async_trait::async_trait]
pub trait ProjectionHooks: Send + Sync {
    /// Called after the document was loaded, before the projection transaction begins.
    async fn after_load(&self, _note: Uuid) {}

    /// Called after the projection transaction committed, before the run looks for newer
    /// updates.
    async fn after_publish(&self, _note: Uuid) {}

    /// Called after the run's last look for newer updates, just before it finishes: the job is
    /// still `running` until the worker records its outcome.
    async fn before_finish(&self, _note: Uuid) {}
}

struct Project {
    deps: NotesDeps,
    hooks: Option<Arc<dyn ProjectionHooks>>,
}

/// What one run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The page is gone or in the trash.
    Skipped,
    /// A projection at least as new was stored already.
    Current,
    /// A projection was published.
    Published,
}

pub(crate) fn blocks_changed(old: &Value, new: &Value) -> i64 {
    fn signatures(index: &Value) -> BTreeMap<(String, String, String), i64> {
        let mut map = BTreeMap::new();
        for block in index.as_array().into_iter().flatten() {
            let identity = block["id"]
                .as_str()
                .or_else(|| block["key"].as_str())
                .unwrap_or_default()
                .to_owned();
            let kind = block["type"].as_str().unwrap_or_default().to_owned();
            let hash = block["text_hash"].as_str().unwrap_or_default().to_owned();
            *map.entry((identity, kind, hash)).or_insert(0) += 1;
        }
        map
    }
    let (old, new) = (signatures(old), signatures(new));
    let surplus = |a: &BTreeMap<_, i64>, b: &BTreeMap<_, i64>| -> i64 {
        a.iter()
            .map(|(signature, count)| (count - b.get(signature).copied().unwrap_or(0)).max(0))
            .sum()
    };
    surplus(&new, &old).max(surplus(&old, &new))
}

impl Project {
    /// The run's last look, after it published: under the document's write barrier, enqueues the
    /// next run when updates newer than the stored projection exist.
    ///
    /// Every flush holds the barrier from before its enqueue until it commits, so this sees each
    /// flush that this running job absorbed. A flush that takes the barrier after this look reads
    /// the projection this run published, whose `doc_seq` is above this job's key, so this job,
    /// which no longer looks, never absorbs it.
    async fn last_look(&self, note: Uuid) -> Result<(), JobError> {
        let unavailable = |_: wrapt_db::DbError| JobError::retryable("the store is unavailable");
        let cx = Ctx::system("notes.projection", Arc::clone(&self.deps.clock));
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &cx)
            .await
            .map_err(unavailable)?;
        // Its own statement: in READ COMMITTED the reads below take their snapshot after the
        // wait, so they see the flushes that held the barrier.
        sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended('notes.doc:' || $1, 0))")
            .bind(note.to_string())
            .execute(&mut *tx)
            .await
            .map_err(|_| JobError::retryable("the document barrier cannot be taken"))?;
        let enqueued = enqueue(&self.deps.jobs, &mut tx, note, PROJECT_DELAY)
            .await
            .map_err(|_| JobError::retryable("the next projection cannot be enqueued"))?;
        tx.commit().await.map_err(unavailable)?;
        if enqueued {
            tracing::debug!(%note, "newer updates after the projection; the next run is enqueued");
        }
        Ok(())
    }

    async fn run_note(&self, note: Uuid) -> Result<Outcome, JobError> {
        let options = LoadOptions::default();
        let loaded = match load_document(&self.deps.db, note, &options).await {
            Ok(loaded) => loaded,
            Err(LoadError::NotFound) => return Ok(Outcome::Skipped),
            Err(LoadError::Corrupt(_)) => {
                return Err(JobError::permanent(
                    "corrupt_document",
                    "the stored document cannot be read",
                ));
            }
            Err(LoadError::Timeout | LoadError::Db(_)) => {
                return Err(JobError::retryable("the document cannot be loaded now"));
            }
        };
        if let Some(hooks) = &self.hooks {
            hooks.after_load(note).await;
        }
        let doc_seq = loaded.doc_seq;
        let projection = tokio::task::spawn_blocking(move || project(&yjs::read_doc(&loaded.doc)))
            .await
            .map_err(|_| JobError::retryable("the projection task failed"))?;
        let service = Service::new(self.deps.clone());
        let projection = Arc::new(projection);
        let cx = Ctx::system("notes.projection", Arc::clone(&self.deps.clock));
        let outcome = retry_tx(&self.deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
            let (service, projection) = (service.clone(), Arc::clone(&projection));
            Box::pin(async move { service.publish_in(tx, note, doc_seq, &projection).await })
        })
        .await
        .map_err(|error: Failure| {
            tracing::warn!(%note, error = ?error, "the projection transaction failed");
            JobError::retryable("the projection cannot be written now")
        })?;
        Ok(outcome)
    }
}

impl Service {
    /// The projection transaction: publish when newer, sync graph links, emit the event.
    async fn publish_in(
        &self,
        tx: &mut Tx,
        note: Uuid,
        doc_seq: i64,
        projection: &Projection,
    ) -> Result<Outcome, Failure> {
        let Some(_) = lock_live(tx, note).await? else {
            return Ok(Outcome::Skipped);
        };
        let stored: Option<(i64, Value)> = sqlx::query_as(
            "SELECT doc_seq, block_index FROM notes.projection WHERE note_id = $1 FOR UPDATE",
        )
        .bind(note)
        .fetch_optional(&mut **tx)
        .await?;
        let (previous, old_index) = match &stored {
            Some((seq, index)) => (*seq, index.clone()),
            None => (0, Value::Array(Vec::new())),
        };
        if stored.is_some() && previous >= doc_seq {
            return Ok(Outcome::Current);
        }
        let now = self.deps.clock.now();
        publish_projected(tx, note, doc_seq, projection, now).await?;
        self.sync_refs(tx, note, projection).await?;
        let authors: Vec<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT a FROM notes.doc_update u, unnest(u.actor_ids) AS a
             WHERE u.note_id = $1 AND u.seq > $2 AND u.seq <= $3 ORDER BY a",
        )
        .bind(note)
        .bind(previous)
        .bind(doc_seq)
        .fetch_all(&mut **tx)
        .await?;
        let payload = NoteEditedV1 {
            authors: authors
                .into_iter()
                .map(|user_id| EditAuthor {
                    user_id,
                    agent: None,
                })
                .collect(),
            blocks_changed: blocks_changed(&old_index, &Value::Array(block_index_json(projection))),
            doc_version: doc_seq,
            agent_edit_id: None,
        };
        self.emit_edited(tx, note, &payload, None).await?;
        Ok(Outcome::Published)
    }
}

impl Service {
    /// Emits `notes.note.edited` for `note` in `tx` (see [`Service::emit_for_note`]).
    pub(crate) async fn emit_edited(
        &self,
        tx: &mut Tx,
        note: Uuid,
        payload: &NoteEditedV1,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        self.emit_for_note(tx, note, NOTE_EDITED, payload, client_key)
            .await
    }

    /// Emits `event_type` about `note` in `tx`. The note row is read after its version moved, so
    /// the event's subject version is the new one; the actor is the transaction's.
    pub(crate) async fn emit_for_note(
        &self,
        tx: &mut Tx,
        note: Uuid,
        event_type: &str,
        payload: &impl serde::Serialize,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        let page = page_sql::row(tx, note)
            .await?
            .ok_or_else(|| unavailable("a page vanished inside its transaction"))?;
        let kind: String = sqlx::query_scalar("SELECT kind FROM notes.space WHERE id = $1")
            .bind(page.space_id)
            .fetch_one(&mut **tx)
            .await?;
        let kind = SpaceKind::parse(&kind).ok_or_else(|| unavailable("an unknown space kind"))?;
        let acl: AclSnapshot = row_acl(&page)?;
        self.emit_note(tx, event_type, &page, kind, payload, acl, client_key)
            .await
    }
}

/// Locks the live page; `None` when it is gone or in the trash.
async fn lock_live(tx: &mut Tx, note: Uuid) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM notes.note WHERE id = $1 AND deleted_at IS NULL FOR UPDATE")
        .bind(note)
        .fetch_optional(&mut **tx)
        .await
}

impl JobHandler for Project {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: ProjectArgs = cx.args()?;
            let outcome = self.run_note(args.note_id).await?;
            if outcome == Outcome::Skipped {
                return Ok(());
            }
            if let Some(hooks) = &self.hooks {
                hooks.after_publish(args.note_id).await;
            }
            // A flush that this running job absorbed may have committed after the load: look
            // again before finishing.
            self.last_look(args.note_id).await?;
            if let Some(hooks) = &self.hooks {
                hooks.before_finish(args.note_id).await;
            }
            Ok(())
        })
    }
}

/// The `notes.project` kind and its handler (default queue).
#[must_use]
pub fn project_job(deps: NotesDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    project_job_with(deps, None)
}

/// [`project_job`] with a test seam.
#[must_use]
pub fn project_job_with(
    deps: NotesDeps,
    hooks: Option<Arc<dyn ProjectionHooks>>,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: PROJECT_KIND,
            queue: "default",
            max_attempts: 5,
            timeout: Duration::from_secs(60),
            critical: false,
        },
        Arc::new(Project { deps, hooks }),
    )
}
