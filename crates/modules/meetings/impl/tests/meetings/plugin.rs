//! Meetings as a removable plugin (PL5): optional Tasks and CRM neighbours, the purge fence and
//! the purge handler (`MeetingsPluginPurge`). Fictional data only.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_files_api::{FilesError, PurgeProgress};
use wrapt_meetings::MeetingsPluginPurge;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_search_api::{SearchError, SearchRequest, SearchResults, SearchService};

use super::support::Fx;
use super::support::ai::growth_insights;
use super::support::notes::{ADA, BEN, NoteSpec, PAT};

#[derive(Default)]
struct FakeSearch {
    purged: Mutex<Vec<String>>,
    /// The pool to look at the Meetings rows with, and how many meetings each purge call saw.
    pool: Mutex<Option<sqlx::PgPool>>,
    meetings_at_purge: Mutex<Vec<i64>>,
}

#[async_trait]
impl SearchService for FakeSearch {
    async fn query(&self, _: &Ctx, _: SearchRequest) -> Result<SearchResults, SearchError> {
        Err(SearchError::Internal(String::new()))
    }

    async fn purge_module(&self, _: &Ctx, module: &str) -> Result<u64, SearchError> {
        let pool = self.pool.lock().unwrap().clone();
        if let Some(pool) = pool {
            let n: i64 = sqlx::query_scalar("SELECT count(*) FROM meetings.meeting")
                .fetch_one(&pool)
                .await
                .unwrap();
            self.meetings_at_purge.lock().unwrap().push(n);
        }
        self.purged.lock().unwrap().push(module.to_owned());
        Ok(1)
    }
}

fn growth() -> NoteSpec {
    NoteSpec::growth("not_aaa", "evt-1")
}

/// A growth sync with one external guest, so the CRM has somebody to match.
fn with_guest() -> NoteSpec {
    let mut spec = growth();
    spec.attendees = vec![ADA, BEN, PAT];
    spec.event.as_mut().unwrap().invitees = vec![ADA.1, BEN.1, PAT.1];
    spec
}

fn handler(f: &Fx) -> (Arc<MeetingsPluginPurge>, Arc<FakeSearch>) {
    let search = Arc::new(FakeSearch::default());
    *search.pool.lock().unwrap() = Some(f.test.admin().clone());
    (
        Arc::new(MeetingsPluginPurge::new(f.deps.clone(), search.clone())),
        search,
    )
}

async fn run(h: &MeetingsPluginPurge, f: &Fx) -> Result<(), PurgeFailure> {
    let cx = f.cx();
    h.purge(PurgeCtx {
        plugin: "meetings",
        cx: &cx,
    })
    .await
}

async fn fence_set(f: &Fx) -> bool {
    sqlx::query_scalar("SELECT purging_since IS NOT NULL FROM meetings.purge_fence")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

/// Every table of the schema except the fence and the migration history.
async fn data_tables(f: &Fx) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'meetings' AND table_name NOT LIKE '\\_%' \
           AND table_name <> 'purge_fence' ORDER BY table_name",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

async fn rows_left(f: &Fx) -> Vec<(String, i64)> {
    let mut left = Vec::new();
    for table in data_tables(f).await {
        let n = f.count(&table).await;
        if n > 0 {
            left.push((table, n));
        }
    }
    left
}

// ---- optional neighbours -------------------------------------------------------------------

#[tokio::test]
async fn a_process_run_completes_without_tasks_and_crm() {
    let f = Fx::new().await;
    f.availability.set_tasks(false);
    f.availability.set_crm(false);
    let meeting = f.process(&with_guest(), growth_insights()).await;
    assert_eq!(f.insights_state(meeting).await, "done");
    assert!(!f.actions(meeting).await.is_empty(), "the items are stored");
    assert_eq!(f.tasks.create_count(), 0, "no task was suggested");
    assert!(f.crm.requests().is_empty(), "the CRM was not asked");
    let state: String = sqlx::query_scalar("SELECT crm_state FROM meetings.meeting WHERE id = $1")
        .bind(meeting)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "disabled", "matching waits for the CRM");
}

#[tokio::test]
async fn the_task_back_fill_and_the_restriction_wait_for_tasks() {
    let f = Fx::new().await;
    let meeting = f.process(&growth(), growth_insights()).await;
    assert_eq!(f.tasks.create_count(), 2);
    f.availability.set_tasks(false);
    // The restriction obligation stays set while Tasks is off, and the job ends cleanly.
    sqlx::query("UPDATE meetings.meeting SET privacy = 'private', privacy_manual = true, tasks_restrict_due_at = now() WHERE id = $1")
        .bind(meeting)
        .execute(f.test.admin())
        .await
        .unwrap();
    wrapt_meetings::restrict_derived_tasks(&f.deps, meeting)
        .await
        .unwrap();
    assert!(f.tasks.visibility.lock().unwrap().is_empty());
    let owed: Option<Option<wrapt_core::Timestamp>> =
        sqlx::query_scalar("SELECT tasks_restrict_due_at FROM meetings.meeting WHERE id = $1")
            .bind(meeting)
            .fetch_optional(f.test.admin())
            .await
            .unwrap();
    assert!(owed.flatten().is_some(), "the obligation is kept");
}

// ---- the fence -------------------------------------------------------------------------------

#[tokio::test]
async fn a_set_fence_stops_consumers_and_clearing_it_resumes_them() {
    let f = Fx::new().await;
    sqlx::query("UPDATE meetings.purge_fence SET purging_since = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
    f.notes.put(growth().build());
    f.emit_synced("not_aaa").await;
    f.drain_events().await;
    f.drain_jobs_now().await;
    assert_eq!(f.count("note_sync").await, 0, "the consumer wrote nothing");
    assert_eq!(f.count("processed_event").await, 0);
    assert_eq!(f.count("meeting").await, 0);
    wrapt_meetings::clear_purge_fence(&f.deps, &f.cx())
        .await
        .unwrap();
    assert!(!fence_set(&f).await);
    f.emit_synced("not_aaa").await;
    f.drain_events().await;
    f.drain_jobs_now().await;
    assert_eq!(f.count("meeting").await, 1, "the work resumes");
}

/// An event delivered in the window where the fence is still set (ADR-0115: enable clears it
/// asynchronously) must wait with its cursor kept, not be acknowledged and lost.
#[tokio::test]
async fn an_event_that_meets_a_set_fence_waits_and_is_processed_once_it_clears() {
    let f = Fx::new().await;
    sqlx::query("UPDATE meetings.purge_fence SET purging_since = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
    f.notes.put(growth().build());
    f.emit_synced("not_aaa").await;
    f.drain_events().await;
    assert_eq!(
        f.count("note_sync").await,
        0,
        "nothing written under the fence"
    );
    assert_eq!(f.count("processed_event").await, 0);
    wrapt_meetings::clear_purge_fence(&f.deps, &f.cx())
        .await
        .unwrap();
    // The same event, not emitted again: the runner still holds it.
    f.drain_events().await;
    f.drain_jobs_now().await;
    assert_eq!(
        f.count("meeting").await,
        1,
        "the event delivered under the fence was not lost"
    );
}

#[tokio::test]
async fn an_import_paused_in_its_provider_call_writes_nothing_after_a_purge_started() {
    let f = Fx::new().await;
    let (h, _search) = handler(&f);
    f.notes.put(growth().build());
    f.emit_synced("not_aaa").await;
    f.drain_events().await;
    let outcome: Arc<Mutex<Option<Result<(), PurgeFailure>>>> = Arc::default();
    {
        let (h, outcome, cx) = (h.clone(), outcome.clone(), f.cx());
        f.notes.after_next_fetch(move || {
            Box::pin(async move {
                let r = h
                    .purge(PurgeCtx {
                        plugin: "meetings",
                        cx: &cx,
                    })
                    .await;
                *outcome.lock().unwrap() = Some(r);
            })
        });
    }
    f.drain_jobs_now().await;
    // The import was running, so the purge could not finish; it had set the fence already.
    let first = outcome.lock().unwrap().take().expect("the purge ran");
    assert_eq!(
        first,
        Err(PurgeFailure("meetings jobs are still running".to_owned()))
    );
    assert!(fence_set(&f).await);
    for table in [
        "meeting",
        "capture",
        "transcript",
        "participant",
        "note_sync",
    ] {
        let n = f.count(table).await;
        // note_sync was written by the consumer before the purge began.
        let allowed = i64::from(table == "note_sync");
        assert_eq!(n, allowed, "the paused import wrote to {table}");
    }
    let imported: Option<Option<i64>> =
        sqlx::query_scalar("SELECT imported_version FROM meetings.note_sync")
            .fetch_optional(f.test.admin())
            .await
            .unwrap();
    assert!(imported.flatten().is_none(), "no version was recorded");
    // With the job over, the purge finishes.
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

// ---- the purge handler -----------------------------------------------------------------------

/// One processed meeting with an accepted and a suggested task, and a few extra rows.
async fn seeded() -> (Fx, Uuid, String, String) {
    let f = Fx::new().await;
    let meeting = f.process(&growth(), growth_insights()).await;
    let accepted: String = sqlx::query_scalar(
        "UPDATE meetings.action_item SET state = 'accepted' \
         WHERE text = 'Ship the pricing page' RETURNING task_ref",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    let suggested: String = sqlx::query_scalar(
        "SELECT task_ref FROM meetings.action_item WHERE text = 'Update the launch checklist'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    (f, meeting, accepted, suggested)
}

#[tokio::test]
async fn the_purge_deletes_every_row_settles_tasks_and_leaves_graph_tombstones() {
    let (f, meeting, accepted, suggested) = seeded().await;
    assert!(!rows_left(&f).await.is_empty());
    let (h, search) = handler(&f);
    run(&h, &f).await.unwrap();

    assert_eq!(rows_left(&f).await, Vec::<(String, i64)>::new());
    assert!(fence_set(&f).await, "the fence stays until enable");
    let dismissals = f.tasks.dismissals.lock().unwrap().clone();
    assert_eq!(dismissals.len(), 1);
    assert_eq!(dismissals[0].key, suggested);
    assert_eq!(f.tasks.cleared.lock().unwrap().as_slice(), [accepted]);
    assert_eq!(
        f.files
            .prefix_calls
            .lock()
            .unwrap()
            .first()
            .map(String::as_str),
        Some("meetings/meeting/")
    );
    assert_eq!(search.purged.lock().unwrap().as_slice(), ["meetings"]);
    // The graph keeps the tombstone: purged, no title, no links.
    let entity = sqlx::query("SELECT state, title FROM graph.entity WHERE id = $1")
        .bind(meeting)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(entity.get::<String, _>("state"), "purged");
    assert_eq!(entity.get::<String, _>("title"), "");
    let links: i64 =
        sqlx::query_scalar("SELECT count(*) FROM graph.link WHERE from_id = $1 OR to_id = $1")
            .bind(meeting)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(links, 0);
    // No queued Meetings job remains.
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs.job WHERE kind LIKE 'meetings.%' \
           AND state IN ('available', 'retryable')",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(queued, 0);
}

#[tokio::test]
async fn the_purge_is_idempotent() {
    let (f, _, _, _) = seeded().await;
    let (h, _) = handler(&f);
    run(&h, &f).await.unwrap();
    run(&h, &f).await.unwrap();
    assert_eq!(f.tasks.dismissals.lock().unwrap().len(), 1, "settled once");
    assert!(rows_left(&f).await.is_empty());
}

#[tokio::test]
async fn a_second_purge_attempt_restamps_the_fence_and_a_stale_enable_cannot_clear_it() {
    let (f, _, _, _) = seeded().await;
    let (h, _) = handler(&f);
    let stamp = || async {
        let t: wrapt_core::Timestamp =
            sqlx::query_scalar("SELECT purging_since FROM meetings.purge_fence")
                .fetch_one(f.test.admin())
                .await
                .unwrap();
        t
    };
    run(&h, &f).await.expect("attempt 1");
    let t1 = stamp().await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    run(&h, &f).await.expect("attempt 2");
    let t2 = stamp().await;
    assert!(
        t2.as_jiff() > t1.as_jiff(),
        "a retried purge advances the fence time"
    );
    // An enable that started between the two attempts must not clear the fence.
    let between =
        wrapt_core::Timestamp::from_jiff(t1.as_jiff() + jiff::SignedDuration::from_millis(1));
    wrapt_meetings::clear_purge_fence_before(&f.deps, &f.cx(), between)
        .await
        .unwrap();
    assert!(
        fence_set(&f).await,
        "a stale enable leaves the restamped fence set"
    );
    let after =
        wrapt_core::Timestamp::from_jiff(t2.as_jiff() + jiff::SignedDuration::from_millis(1));
    wrapt_meetings::clear_purge_fence_before(&f.deps, &f.cx(), after)
        .await
        .unwrap();
    assert!(
        !fence_set(&f).await,
        "an enable that started after it clears it"
    );
}

#[tokio::test]
async fn pending_tasks_obligations_block_the_purge_until_tasks_is_back() {
    let (f, _, accepted, suggested) = seeded().await;
    let (h, _) = handler(&f);
    f.availability.set_tasks(false);
    assert_eq!(
        run(&h, &f).await,
        Err(PurgeFailure("tasks obligations pending".to_owned()))
    );
    assert!(!rows_left(&f).await.is_empty(), "nothing was deleted");
    assert!(f.tasks.dismissals.lock().unwrap().is_empty());
    f.availability.set_tasks(true);
    // A refusal that is not final keeps the obligation and the purge failing.
    f.tasks
        .dismiss_errors
        .lock()
        .unwrap()
        .push_back(wrapt_tasks_api::TasksError::Unavailable);
    assert!(run(&h, &f).await.is_err());
    assert!(!rows_left(&f).await.is_empty());
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
    assert!(
        f.tasks
            .dismissals
            .lock()
            .unwrap()
            .iter()
            .any(|d| d.key == suggested)
    );
    assert_eq!(f.tasks.cleared.lock().unwrap().as_slice(), [accepted]);
}

#[tokio::test]
async fn files_that_remain_or_are_held_keep_the_purge_failing_until_they_are_gone() {
    let (f, _, _, _) = seeded().await;
    let (h, _) = handler(&f);
    {
        let mut answers = f.files.prefix_answers.lock().unwrap();
        answers.push(Ok(PurgeProgress {
            remaining: 2,
            held: 0,
        }));
        answers.push(Ok(PurgeProgress {
            remaining: 0,
            held: 1,
        }));
        answers.push(Err(FilesError::Unavailable));
    }
    for _ in 0..3 {
        assert!(run(&h, &f).await.is_err());
        assert!(!rows_left(&f).await.is_empty(), "no row is deleted yet");
    }
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

#[tokio::test]
async fn the_delete_order_names_every_table_of_the_schema() {
    let f = Fx::new().await;
    let mut tables = data_tables(&f).await;
    let mut ordered: Vec<String> = wrapt_meetings::PURGE_DELETE_ORDER
        .iter()
        .map(|t| (*t).to_owned())
        .collect();
    tables.sort();
    ordered.sort();
    assert_eq!(ordered, tables);
}

#[tokio::test]
async fn a_route_write_is_refused_while_the_fence_is_set() {
    let f = Fx::new().await;
    f.process(&growth(), growth_insights()).await;
    sqlx::query("UPDATE meetings.purge_fence SET purging_since = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
    let owner = f.session(1, wrapt_core::principal::Role::Member);
    let err = f
        .svc
        .skip(
            &owner,
            "M-1",
            wrapt_meetings_api::dto::SkipRequest {
                reason: wrapt_meetings_api::SkipReason::ManualSkip,
                objector_participant_id: None,
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err, wrapt_meetings_api::MeetingsError::Unavailable);
    let decision: String =
        sqlx::query_scalar("SELECT record_decision FROM meetings.meeting WHERE number = 1")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_ne!(decision, "skip", "nothing was written");
}

// ---- privacy keeps working while the fence is set (review finding 1) ---------------------------

/// A purge that failed at Files: the fence is set, the plugin would stay in maintenance.
async fn failed_purge(h: &MeetingsPluginPurge, f: &Fx) {
    f.files
        .prefix_answers
        .lock()
        .unwrap()
        .push(Err(FilesError::Unavailable));
    assert!(run(h, f).await.is_err());
    assert!(fence_set(f).await);
}

#[tokio::test]
async fn a_c15_erasure_completes_after_a_failed_purge_and_the_purge_then_finishes() {
    use wrapt_privacy_api::{EraseMode, PrivacyHandler};
    let f = Fx::new().await;
    let meeting = f.pat_meeting("not_pat", "evt-pat").await;
    let (h, _) = handler(&f);
    failed_purge(&h, &f).await;

    let report = f
        .handler()
        .erase(
            &f.pcx(&[]),
            &super::support::privacy::pat(),
            EraseMode::Delete,
        )
        .await
        .unwrap();
    assert!(report.total_changed() > 0, "{report:?}");
    let deleted: Option<wrapt_core::Timestamp> =
        sqlx::query_scalar("SELECT deleted_at FROM meetings.meeting WHERE id = $1")
            .bind(meeting)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(deleted.is_some(), "the erasure ran under the fence");
    assert_eq!(f.count("participant").await, 0);

    // The request is over: the purge is no longer circular and finishes.
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

#[tokio::test]
async fn a_transcript_expiry_completes_after_a_failed_purge() {
    use wrapt_privacy_api::PrivacyHandler;
    let f = Fx::new().await;
    let meeting = f.process(&growth(), growth_insights()).await;
    sqlx::query(
        "UPDATE meetings.meeting SET actual_start = now() - interval '101 months', \
           actual_end = now() - interval '100 months', \
           scheduled_start = now() - interval '101 months', \
           scheduled_end = now() - interval '100 months' WHERE id = $1",
    )
    .bind(meeting)
    .execute(f.test.admin())
    .await
    .unwrap();
    let (h, _) = handler(&f);
    failed_purge(&h, &f).await;

    let c = f.cutoffs();
    f.handler().expire(&f.pcx(&[]), &c).await.unwrap();
    let purged: bool =
        sqlx::query_scalar("SELECT purged_at IS NOT NULL FROM meetings.meeting WHERE id = $1")
            .bind(meeting)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(purged, "the expiry ran under the fence");
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

// ---- a task created while a purge runs does not escape cleanup (review finding 2) --------------

#[tokio::test]
async fn a_task_created_across_a_purge_is_withdrawn_by_the_next_purge() {
    let f = Fx::new().await;
    let (h, _search) = handler(&f);
    f.script_run(growth_insights(), super::support::ai::no_topics());
    f.notes.put(growth().build());
    f.emit_synced("not_aaa").await;
    f.drain_events().await;
    let outcome: Arc<Mutex<Option<Result<(), PurgeFailure>>>> = Arc::default();
    {
        let (h, outcome, cx) = (h.clone(), outcome.clone(), f.cx());
        f.tasks.after_next_create(move || {
            Box::pin(async move {
                let r = h
                    .purge(PurgeCtx {
                        plugin: "meetings",
                        cx: &cx,
                    })
                    .await;
                *outcome.lock().unwrap() = Some(r);
            })
        });
    }
    f.drain_jobs_now().await;
    let first = outcome.lock().unwrap().take().expect("the purge ran");
    assert_eq!(
        first,
        Err(PurgeFailure("meetings jobs are still running".to_owned()))
    );
    assert!(
        f.tasks.create_count() > 0,
        "a task was created across the purge"
    );
    // The job is over: the next purge settles every task that was created.
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
    let settled: Vec<String> = f
        .tasks
        .dismissals
        .lock()
        .unwrap()
        .iter()
        .map(|d| d.key.clone())
        .chain(f.tasks.cleared.lock().unwrap().iter().cloned())
        .collect();
    for create in f.tasks.created() {
        let key = f.tasks.key_of(&create.idempotency_key.unwrap());
        assert!(
            settled.contains(&key),
            "{key} was left in Tasks: {settled:?}"
        );
    }
}

// ---- search does not outlive a purge (review finding 3) ------------------------------------------

#[tokio::test]
async fn the_search_documents_are_purged_after_the_meetings_rows_are_gone() {
    let (f, _, _, _) = seeded().await;
    let (h, search) = handler(&f);
    run(&h, &f).await.unwrap();
    let seen = search.meetings_at_purge.lock().unwrap().clone();
    assert!(!seen.is_empty(), "search was purged");
    assert_eq!(
        seen.last(),
        Some(&0),
        "the last purge ran after the rows went: {seen:?}"
    );
}

#[tokio::test]
async fn the_search_provider_reads_nothing_while_the_fence_is_set() {
    let (f, meeting, _, _) = seeded().await;
    let provider = wrapt_meetings::search_provider(f.test.db().clone());
    let before = provider.documents(&f.cx(), meeting).await.unwrap();
    assert!(before.is_some(), "a published meeting has documents");
    sqlx::query("UPDATE meetings.purge_fence SET purging_since = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
    let during = provider.documents(&f.cx(), meeting).await.unwrap();
    assert!(during.is_none(), "a delayed index operation finds nothing");
}
