//! The projection job (plan D11, WK2a F1): `notes.project` runs 2 s after a flush of people's
//! changes, never overwrites a newer projection, enqueues the next run when its last look finds
//! newer updates, never loses a flush that arrives while it runs, is found by the housekeeping
//! sweep when its job is lost, keeps history for 24 hours, and publishes `edited` events, graph
//! links and user mentions in the projecting transaction.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::time::Clock;
use wrapt_jobs::{Generation, JobDraft, Jobs};
use wrapt_notes::{ProjectArgs, ProjectionHooks};
use wrapt_testkit::events::drain;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle, jobs_of_kind};

use crate::support::{Fx, user};

const MAYA: u128 = 2;
const TOM: u128 = 3;

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn advance(fx: &Fx, by: Duration) {
    fx.clock
        .advance(jiff::SignedDuration::try_from(by).unwrap());
}

#[tokio::test]
async fn the_projection_is_written_two_seconds_after_an_edit() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.page_with(MAYA, &space, "Plan", "Intro").await;
    let note = page.id.as_uuid();
    let (created_version, _) = fx.version_of(note).await;
    let (created_seq, _, _) = fx.projection(note).await;
    let seq = fx.flush(note, MAYA, "Added by hand").await;

    // The job exists, is unique per note and stored projection, and waits.
    let pending = jobs_of_kind(&fx.jobs, fx.test.db(), "notes.project")
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(
        pending[0].unique_key.as_deref(),
        Some(format!("notes.project:{note}:{created_seq}").as_str())
    );
    let report = fx.drain_now().await;
    assert_eq!(report.completed, 0, "{report:?}");
    assert!(!fx.projection(note).await.1.contains("Added by hand"));

    advance(&fx, Duration::from_millis(2_100));
    let report = fx.drain_now().await;
    assert_eq!(report.completed, 1, "{report:?}");
    let (doc_seq, markdown, plain) = fx.projection(note).await;
    assert_eq!(doc_seq, seq);
    assert!(markdown.contains("Intro") && markdown.contains("Added by hand"));
    assert!(plain.contains("Added by hand"));
    // The published projection moved the page's version and `updated_at`.
    let (version, updated_at) = fx.version_of(note).await;
    assert_eq!(version, created_version + 1);
    assert_eq!(updated_at, fx.clock.now());
}

#[tokio::test]
async fn a_second_flush_while_the_job_waits_is_absorbed_by_it() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.page_with(MAYA, &space, "Plan", "Intro").await;
    let note = page.id.as_uuid();
    fx.flush(note, MAYA, "One").await;
    let last = fx.flush(note, MAYA, "Two").await;
    let pending = jobs_of_kind(&fx.jobs, fx.test.db(), "notes.project")
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    let report = fx.drain().await;
    assert_eq!(report.completed, 1, "{report:?}");
    let (doc_seq, markdown, _) = fx.projection(note).await;
    assert_eq!(doc_seq, last);
    assert!(markdown.contains("One") && markdown.contains("Two"));
}

#[tokio::test]
async fn an_older_run_never_overwrites_a_newer_projection() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.page_with(MAYA, &space, "Plan", "Intro").await;
    let note = page.id.as_uuid();
    let seq = fx.flush(note, MAYA, "Old news").await;
    // Somebody (an agent operation, another run) already stored a newer projection.
    sqlx::query("UPDATE notes.projection SET doc_seq = $2, markdown = 'NEWER' WHERE note_id = $1")
        .bind(note)
        .bind(seq + 1_000)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let before = fx.version_of(note).await;
    let edited_before = fx.events_of("notes.note.edited").await.len();
    let report = fx.drain().await;
    assert_eq!(report.completed, 1, "{report:?}");
    let (doc_seq, markdown, _) = fx.projection(note).await;
    assert_eq!((doc_seq, markdown.as_str()), (seq + 1_000, "NEWER"));
    assert_eq!(fx.version_of(note).await, before, "no version bump");
    assert_eq!(fx.events_of("notes.note.edited").await.len(), edited_before);
}

/// Inserts a second update between the job's load and its write, once.
struct Interleave {
    fx_pool: sqlx::PgPool,
    update: Vec<u8>,
    done: AtomicBool,
}

#[async_trait::async_trait]
impl ProjectionHooks for Interleave {
    async fn after_load(&self, note: Uuid) {
        if self.done.swap(true, Ordering::SeqCst) {
            return;
        }
        sqlx::query(
            "INSERT INTO notes.doc_update (note_id, update, actor_ids, created_at)
             VALUES ($1, $2, ARRAY[$3]::uuid[], now())",
        )
        .bind(note)
        .bind(&self.update)
        .bind(user(TOM).as_uuid())
        .execute(&self.fx_pool)
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn a_run_whose_last_look_finds_newer_updates_enqueues_the_next_run() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.page_with(MAYA, &space, "Plan", "Intro").await;
    let note = page.id.as_uuid();
    let first = fx.append_update(note, "First change").await;
    let first_seq = fx.write_update(note, MAYA, &first, false).await;
    // The second update builds on the first.
    let second = fx.append_update(note, "Second change").await;
    // Take the second out of the database again: it arrives during the run.
    let hook = Arc::new(Interleave {
        fx_pool: fx.test.admin().clone(),
        update: second,
        done: AtomicBool::new(false),
    });
    let jobs = {
        let (spec, handler) = wrapt_notes::project_job_with(fx.deps.clone(), Some(hook));
        let jobs = Jobs::builder(fx.clock.clone())
            .job_kind(spec, handler)
            .build()
            .unwrap();
        jobs.sync(
            fx.test.db(),
            &wrapt_core::Ctx::system("notes.tests.jobs", fx.clock.clone()),
            Generation(2),
        )
        .await
        .unwrap();
        jobs
    };
    let cx = wrapt_core::Ctx::system("notes.tests.jobs", fx.clock.clone());
    let mut tx = wrapt_db::Tx::begin(fx.test.db(), wrapt_notes::SCHEMA, &cx)
        .await
        .unwrap();
    jobs.enqueue(
        &mut tx,
        JobDraft::new("notes.project", &ProjectArgs { note_id: note }),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let report = drain_until_idle(
        &jobs,
        fx.test.db(),
        DrainOptions::new().with_clock(fx.clock.clone()),
    )
    .await
    .unwrap();
    // No snooze: the first run finishes and a second job, keyed by the projection the first
    // published, projects the rest.
    assert_eq!(report.snoozed, 0, "{report:?}");
    assert_eq!(report.completed, 2, "{report:?}");
    let (doc_seq, markdown, _) = fx.projection(note).await;
    assert!(doc_seq > first_seq);
    assert!(markdown.contains("First change") && markdown.contains("Second change"));
}

/// A job registry whose `notes.project` runs with `hooks`, synced into the fixture's database.
async fn project_jobs_with(fx: &Fx, hooks: Arc<dyn ProjectionHooks>) -> Jobs {
    let (spec, handler) = wrapt_notes::project_job_with(fx.deps.clone(), Some(hooks));
    let jobs = Jobs::builder(fx.clock.clone())
        .job_kind(spec, handler)
        .build()
        .unwrap();
    jobs.sync(
        fx.test.db(),
        &wrapt_core::Ctx::system("notes.tests.jobs", fx.clock.clone()),
        Generation(2),
    )
    .await
    .unwrap();
    jobs
}

/// When Tom's flush (`support::proj::begin_flush`, the collaboration actor's transaction) runs
/// relative to the projection job.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FlushAt {
    /// Begins after the job's projection transaction committed, so its enqueue finds the job
    /// running; it commits once the job waits for the document's write barrier, or when the job
    /// is about to finish, whichever comes first. (A flush that begins before the projection
    /// transaction holds a key lock on the page row until it commits, which the projection
    /// transaction's `FOR UPDATE` waits for.)
    AcrossTheLastLook,
    /// Begins and commits after the job's last look for newer updates, before the job finishes.
    AfterTheLastLook,
}

/// Writes Tom's flush while the projection job runs (see [`FlushAt`]).
struct TomFlushes {
    at: FlushAt,
    db: wrapt_db::Db,
    admin: sqlx::PgPool,
    clock: Arc<dyn wrapt_core::time::Clock>,
    jobs: wrapt_jobs::LateJobs,
    update: Vec<u8>,
    started: AtomicBool,
    held: Arc<tokio::sync::Mutex<Option<wrapt_db::Tx>>>,
}

impl TomFlushes {
    fn new(fx: &Fx, at: FlushAt, update: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            at,
            db: fx.test.db().clone(),
            admin: fx.test.admin().clone(),
            clock: fx.clock.clone(),
            jobs: fx.deps.jobs.clone(),
            update,
            started: AtomicBool::new(false),
            held: Arc::new(tokio::sync::Mutex::new(None)),
        })
    }

    async fn begin(&self, note: Uuid) -> wrapt_db::Tx {
        let (tx, _) = crate::support::proj::begin_flush(
            &self.db,
            self.clock.clone(),
            &self.jobs,
            note,
            TOM,
            &self.update,
        )
        .await;
        tx
    }
}

/// Whether a session of this database waits for the document's write barrier of `note`.
async fn waits_for_the_barrier(admin: &sqlx::PgPool, note: Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM pg_locks l, hashtextextended('notes.doc:' || $1, 0) AS k(key)
             WHERE l.locktype = 'advisory' AND NOT l.granted
               AND l.database = (SELECT oid FROM pg_database WHERE datname = current_database())
               AND l.classid::bigint = (k.key >> 32) & 4294967295
               AND l.objid::bigint = k.key & 4294967295)",
    )
    .bind(note.to_string())
    .fetch_one(admin)
    .await
    .unwrap()
}

#[async_trait::async_trait]
impl ProjectionHooks for TomFlushes {
    async fn after_publish(&self, note: Uuid) {
        if self.at != FlushAt::AcrossTheLastLook || self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        *self.held.lock().await = Some(self.begin(note).await);
        // Commit as soon as the job waits for the barrier the flush holds.
        let (held, admin) = (Arc::clone(&self.held), self.admin.clone());
        tokio::spawn(async move {
            loop {
                if held.lock().await.is_none() {
                    return;
                }
                if waits_for_the_barrier(&admin, note).await {
                    if let Some(tx) = held.lock().await.take() {
                        tx.commit().await.unwrap();
                    }
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });
    }

    async fn before_finish(&self, note: Uuid) {
        match self.at {
            FlushAt::AcrossTheLastLook => {
                if let Some(tx) = self.held.lock().await.take() {
                    tx.commit().await.unwrap();
                }
            }
            FlushAt::AfterTheLastLook => {
                if !self.started.swap(true, Ordering::SeqCst) {
                    self.begin(note).await.commit().await.unwrap();
                }
            }
        }
    }
}

/// Maya's flush enqueues the job; Tom's flush arrives while it runs (see [`FlushAt`]). Whatever
/// the interleaving, the stored projection ends up with both.
async fn a_flush_during_the_run_is_projected(at: FlushAt) {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.page_with(MAYA, &space, "Plan", "Intro").await;
    let note = page.id.as_uuid();
    fx.flush(note, MAYA, "Maya writes first").await;
    let tom = fx.append_update(note, "Tom writes during the run").await;
    let hook = TomFlushes::new(&fx, at, tom);
    let jobs = project_jobs_with(&fx, hook.clone()).await;
    let report = drain_until_idle(
        &jobs,
        fx.test.db(),
        DrainOptions::new().with_clock(fx.clock.clone()),
    )
    .await
    .unwrap();
    assert!(hook.started.load(Ordering::SeqCst), "Tom's flush ran");
    assert!(hook.held.lock().await.is_none(), "Tom's flush committed");
    assert_eq!(report.discarded, 0, "{report:?}");
    let newest: i64 =
        sqlx::query_scalar("SELECT max(seq) FROM notes.doc_update WHERE note_id = $1")
            .bind(note)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    let (doc_seq, markdown, _) = fx.projection(note).await;
    assert!(
        markdown.contains("Maya writes first") && markdown.contains("Tom writes during the run"),
        "the projection lost Tom's flush ({report:?}): {markdown}"
    );
    assert_eq!(doc_seq, newest);
    // Maya's run and one more: the flush's job and the last look's follow-up share a key.
    assert_eq!(report.by_kind.get("notes.project"), Some(&2), "{report:?}");
}

/// e2e run 40446115102 (`notes.spec.ts:132`): the flush's enqueue found the job running, so the
/// job absorbed it, but the job had already made its last look and finished without it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flush_absorbed_by_the_job_after_its_last_look_is_projected() {
    a_flush_during_the_run_is_projected(FlushAt::AfterTheLastLook).await;
}

/// The flush's enqueue found the job running, and its commit landed after the job's last look
/// had read the updates.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flush_that_commits_during_the_jobs_last_look_is_projected() {
    a_flush_during_the_run_is_projected(FlushAt::AcrossTheLastLook).await;
}

#[tokio::test]
async fn the_sweep_finds_a_page_whose_job_was_lost() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.page_with(MAYA, &space, "Plan", "Intro").await;
    let note = page.id.as_uuid();
    // A flush whose enqueue was lost (the trigger never ran).
    let update = fx.append_update(note, "Lost job").await;
    let seq = fx.write_update(note, MAYA, &update, false).await;
    assert!(
        jobs_of_kind(&fx.jobs, fx.test.db(), "notes.project")
            .await
            .unwrap()
            .is_empty()
    );
    // Younger than 10 s: left alone.
    advance(&fx, secs(5));
    let report = fx.run_housekeeping().await;
    assert_eq!(report.by_kind.get("notes.project"), None, "{report:?}");
    // Older: enqueued and projected in the same drain.
    advance(&fx, secs(6));
    let report = fx.run_housekeeping().await;
    assert_eq!(report.by_kind.get("notes.project"), Some(&1), "{report:?}");
    let (doc_seq, markdown, _) = fx.projection(note).await;
    assert_eq!(doc_seq, seq);
    assert!(markdown.contains("Lost job"));
    // Nothing more to sweep.
    let report = fx.run_housekeeping().await;
    assert_eq!(report.by_kind.get("notes.project"), None, "{report:?}");
}

#[tokio::test]
async fn trashed_pages_are_not_projected() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.page_with(MAYA, &space, "Plan", "Intro").await;
    let note = page.id.as_uuid();
    let update = fx.append_update(note, "Written before the trash").await;
    fx.write_update(note, MAYA, &update, true).await;
    let cx = fx.cx_of(MAYA).await;
    fx.service.trash(&cx, &page.key).await.unwrap();
    let report = fx.drain().await;
    assert_eq!(report.discarded + report.retried, 0, "{report:?}");
    assert!(!fx.projection(note).await.1.contains("before the trash"));
    // The sweep skips it too.
    advance(&fx, secs(60));
    let report = fx.run_housekeeping().await;
    assert_eq!(report.by_kind.get("notes.project"), None, "{report:?}");
}

#[tokio::test]
async fn projection_history_is_kept_for_a_day() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.page_with(MAYA, &space, "Plan", "Intro").await;
    let note = page.id.as_uuid();
    let first = fx.flush(note, MAYA, "One").await;
    fx.drain().await;
    advance(&fx, secs(3_600));
    let second = fx.flush(note, MAYA, "Two").await;
    fx.drain().await;
    let rows = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT doc_seq FROM notes.projection_history WHERE note_id = $1 ORDER BY doc_seq",
        )
        .bind(note)
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
    };
    let all = rows().await;
    assert_eq!(all.len(), 3, "creation, first and second: {all:?}");
    // 23 hours after the creation row: all kept.
    advance(&fx, secs(22 * 3_600));
    fx.run_housekeeping().await;
    assert_eq!(rows().await.len(), 3);
    // 25 hours after the creation: the creation row is gone; the one older than a day is gone;
    // the projection the page serves now stays whatever its age.
    advance(&fx, secs(3 * 3_600));
    fx.run_housekeeping().await;
    assert_eq!(rows().await, vec![second]);
    let _ = first;
}

#[tokio::test]
async fn the_edited_event_names_authors_counts_blocks_and_carries_the_new_version() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.page_with(MAYA, &space, "Plan", "Intro").await;
    let note = page.id.as_uuid();
    let before = fx.events_of("notes.note.edited").await.len();
    // Two people write; both flushes fall in one projection range.
    fx.flush(note, MAYA, "Maya adds this").await;
    let last = fx.flush(note, TOM, "Tom adds that\n\nand this").await;
    fx.drain().await;
    let events = fx.events_of("notes.note.edited").await;
    assert_eq!(events.len(), before + 1, "one event for the range");
    let event = events.last().unwrap();
    let mut authors: Vec<Value> = event["payload"]["authors"].as_array().unwrap().clone();
    authors.sort_by_key(|a| a["user_id"].to_string());
    let mut expected = vec![
        json!({"user_id": user(MAYA).as_uuid(), "agent": null}),
        json!({"user_id": user(TOM).as_uuid(), "agent": null}),
    ];
    expected.sort_by_key(|a| a["user_id"].to_string());
    assert_eq!(authors, expected);
    assert_eq!(event["payload"]["blocks_changed"], 3);
    assert_eq!(event["payload"]["doc_version"], last);
    assert_eq!(event["payload"]["agent_edit_id"], Value::Null);
    // The event carries the version the bump produced; the actor is the projection job.
    let (version, _) = fx.version_of(note).await;
    assert_eq!(event["subject_version"], version);
    assert_eq!(event["actor"]["component"], "notes.projection");
    assert!(event["payload"].get("markdown").is_none());
}

#[tokio::test]
async fn consecutive_edited_events_coalesce_in_the_activity() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.page_with(MAYA, &space, "Plan", "Intro").await;
    let note = page.id.as_uuid();
    fx.flush(note, MAYA, "Round one").await;
    fx.drain().await;
    advance(&fx, secs(60));
    fx.flush(note, TOM, "Round two").await;
    fx.drain().await;
    drain(&fx.events, fx.test.db()).await.unwrap();
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT summary, data FROM events.activity WHERE subject_id = $1 AND kind = 'edited'",
    )
    .bind(note)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].1["authors"].as_array().unwrap().len(), 2);
    assert_eq!(rows[0].1["edits"], 2);
}

#[tokio::test]
async fn references_and_mentions_of_the_document_are_synced_as_links_and_user_mentions() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let other = fx.note(MAYA, &space, "Other").await;
    let page = fx.page_with(MAYA, &space, "Plan", "Intro").await;
    let note = page.id.as_uuid();
    fx.flush(
        note,
        MAYA,
        &format!("See [[{}]] and thank @user3.", other.key),
    )
    .await;
    fx.drain().await;
    let links: Vec<Uuid> =
        sqlx::query_scalar("SELECT to_id FROM graph.link WHERE from_id = $1 AND kind = 'mentions'")
            .bind(note)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(links, vec![other.id.as_uuid()]);
    let mentioned: Vec<Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM graph.user_mention WHERE entity_id = $1 AND field = 'body'",
    )
    .bind(note)
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(mentioned, vec![user(TOM).as_uuid()]);
    let events = fx.events_of("graph.user.mentioned").await;
    assert!(events.iter().any(|e| e["subject_id"] == json!(note)
        && e["payload"]["user_id"] == json!(user(TOM).as_uuid())
        && e["payload"]["field"] == "body"));
}

#[tokio::test]
async fn projection_keeps_running_while_the_module_is_off() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.page_with(MAYA, &space, "Plan", "Intro").await;
    let note = page.id.as_uuid();
    fx.flush(note, MAYA, "Written while off").await;
    fx.gate(false).await;
    let report = fx.drain().await;
    assert_eq!(report.completed, 1, "{report:?}");
    assert!(fx.projection(note).await.1.contains("Written while off"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_real_flush_of_people_enqueues_one_delayed_job_per_note() {
    use crate::support::collab::{Client, Collab, fast};
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.page_with(MAYA, &space, "Plan", "Intro").await;
    let note = page.id.as_uuid();
    let config = wrapt_notes::collab::CollabConfig {
        projection: Arc::new(wrapt_notes::JobTrigger::new(fx.deps.jobs.clone())),
        ..fast()
    };
    let mut collab = Collab::leader(&fx.deps, config).await;
    let mut client = Client::new(note, user(MAYA).as_uuid());
    client.join(collab.registry(), true, false).await;
    client.insert(0, "typed").await;
    client.await_persisted(1, Duration::from_secs(10)).await;
    client.insert(5, " more").await;
    client.await_persisted(2, Duration::from_secs(10)).await;
    let pending = jobs_of_kind(&fx.jobs, fx.test.db(), "notes.project")
        .await
        .unwrap();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].args["note_id"], json!(note));
    let due = pending[0].run_at;
    assert!(due > fx.clock.now(), "delayed: {due}");
    drop(client);
    collab.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn saving_never_depends_on_the_queue() {
    use crate::support::collab::{Client, Collab, fast, stored_text};
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.page_with(MAYA, &space, "Plan", "Intro").await;
    let note = page.id.as_uuid();
    // A registry whose queues were never synced into the database: every enqueue fails.
    let (spec, handler) = wrapt_notes::project_job(fx.deps.clone());
    let broken = Jobs::builder(fx.clock.clone())
        .job_kind(spec, handler)
        .build()
        .unwrap();
    let late = wrapt_jobs::LateJobs::new();
    late.bind(&broken);
    let config = wrapt_notes::collab::CollabConfig {
        projection: Arc::new(wrapt_notes::JobTrigger::new(late)),
        ..fast()
    };
    let mut collab = Collab::leader(&fx.deps, config).await;
    let mut client = Client::new(note, user(MAYA).as_uuid());
    client.join(collab.registry(), true, false).await;
    client.insert(0, "kept").await;
    client.await_persisted(1, Duration::from_secs(10)).await;
    assert_eq!(stored_text(&fx, note).await, "kept");
    drop(client);
    collab.stop().await;
    // The sweep projects it later.
    advance(&fx, secs(30));
    let report = fx.run_housekeeping().await;
    assert_eq!(report.by_kind.get("notes.project"), Some(&1), "{report:?}");
}
