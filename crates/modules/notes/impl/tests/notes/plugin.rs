//! Notes as a removable plugin (PL7, ADR-0115): the purge fence (a trigger on every Notes table),
//! the purge handler (`NotesPluginPurge`), privacy and retention under the fence, the Files
//! policy and the collaboration availability. Fictional data only.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation
)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Clock as _;
use wrapt_files_api::{
    AttachmentAction, FilesError, FilesService, Owner, PolicyDenial, PurgeProgress, Purpose,
    UploadFacts,
};
use wrapt_notes::collab::{Caller, DocOps, DocRequest, OpError, OpenError, OpenPurpose};
use wrapt_notes::{
    LateAttachments, NotesPluginPurge, NotesPrivacy, PURGE_DELETE_ORDER, attachment_policy,
};
use wrapt_notes_api::{Space, SpaceKind, SpaceRole};
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_privacy_api::{EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers};
use wrapt_search_api::{SearchError, SearchRequest, SearchResults, SearchService};

use crate::support::collab::{Client, Collab, fast};
use crate::support::{ADMIN, Fx, user};

const NAME: &str = "Rowan Vale";
const EMAIL: &str = "rowan.vale@wrapt.example";
const SUBJECT: u128 = 2;
const OTHER: u128 = 3;

// ---- doubles ---------------------------------------------------------------------------------

/// A files service that answers `purge_owner_prefix` from a script and records the prefixes.
#[derive(Default)]
struct FakeFiles {
    prefix_calls: Mutex<Vec<String>>,
    prefix_answers: Mutex<VecDeque<Result<PurgeProgress, FilesError>>>,
}

#[async_trait]
impl FilesService for FakeFiles {
    async fn register_upload(
        &self,
        _: &Ctx,
        _: wrapt_files_api::RegisterUpload,
    ) -> Result<wrapt_files_api::UploadTicket, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn upload(&self, _: &Ctx, _: Uuid) -> Result<wrapt_files_api::UploadState, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn refresh_upload(
        &self,
        _: &Ctx,
        _: Uuid,
        _: Option<Vec<u32>>,
    ) -> Result<wrapt_files_api::UploadUrls, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn complete_upload(
        &self,
        _: &Ctx,
        _: Uuid,
        _: Vec<wrapt_files_api::CompletedPart>,
    ) -> Result<wrapt_files_api::FileMeta, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn get(&self, _: &Ctx, _: Uuid) -> Result<wrapt_files_api::FileMeta, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn list_for_owner(
        &self,
        _: &Ctx,
        _: &wrapt_core::refs::Ref,
    ) -> Result<Vec<wrapt_files_api::FileMeta>, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn download_url(
        &self,
        _: &Ctx,
        _: Uuid,
    ) -> Result<wrapt_files_api::DownloadUrl, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn delete(&self, _: &Ctx, _: Uuid) -> Result<(), FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn set_legal_hold(
        &self,
        _: &Ctx,
        _: Uuid,
        _: bool,
    ) -> Result<wrapt_files_api::FileMeta, FilesError> {
        Err(FilesError::Unavailable)
    }

    async fn purge_owner_prefix(&self, _: &Ctx, prefix: &str) -> Result<PurgeProgress, FilesError> {
        self.prefix_calls.lock().unwrap().push(prefix.to_owned());
        self.prefix_answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(PurgeProgress {
                remaining: 0,
                held: 0,
            }))
    }
}

/// A search service that records `purge_module` and how many pages existed at that moment.
#[derive(Default)]
struct FakeSearch {
    purged: Mutex<Vec<String>>,
    pool: Mutex<Option<sqlx::PgPool>>,
    pages_at_purge: Mutex<Vec<i64>>,
}

#[async_trait]
impl SearchService for FakeSearch {
    async fn query(&self, _: &Ctx, _: SearchRequest) -> Result<SearchResults, SearchError> {
        Err(SearchError::Internal(String::new()))
    }

    async fn purge_module(&self, _: &Ctx, module: &str) -> Result<u64, SearchError> {
        let pool = self.pool.lock().unwrap().clone();
        if let Some(pool) = pool {
            let n: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.note")
                .fetch_one(&pool)
                .await
                .unwrap();
            self.pages_at_purge.lock().unwrap().push(n);
        }
        self.purged.lock().unwrap().push(module.to_owned());
        Ok(1)
    }
}

type Parts = (Arc<NotesPluginPurge>, Arc<FakeSearch>, Arc<FakeFiles>);

fn handler(f: &Fx) -> Parts {
    let search = Arc::new(FakeSearch::default());
    *search.pool.lock().unwrap() = Some(f.test.admin().clone());
    let files = Arc::new(FakeFiles::default());
    (
        Arc::new(NotesPluginPurge::new(
            f.deps.clone(),
            search.clone(),
            files.clone(),
        )),
        search,
        files,
    )
}

fn system(f: &Fx) -> Ctx {
    Ctx::system("notes.tests", f.clock.clone())
}

async fn run(h: &NotesPluginPurge, f: &Fx) -> Result<(), PurgeFailure> {
    let cx = system(f);
    h.purge(PurgeCtx {
        plugin: "notes",
        cx: &cx,
    })
    .await
}

async fn fence_set(f: &Fx) -> bool {
    sqlx::query_scalar("SELECT purging_since IS NOT NULL FROM notes.purge_fence")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

/// Every table of the schema except the fence and the migration history.
async fn data_tables(f: &Fx) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'notes' AND table_type = 'BASE TABLE' \
           AND table_name NOT LIKE '\\_%' AND table_name <> 'purge_fence' ORDER BY table_name",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

async fn count(f: &Fx, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM notes.{table}"
    )))
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

async fn rows_left(f: &Fx) -> Vec<(String, i64)> {
    let mut left = Vec::new();
    for table in data_tables(f).await {
        let n = count(f, &table).await;
        if n > 0 {
            left.push((table, n));
        }
    }
    left
}

/// A purge that failed at Files: the fence is set, the plugin would stay in maintenance.
async fn failed_purge(h: &NotesPluginPurge, f: &Fx, files: &FakeFiles) {
    files
        .prefix_answers
        .lock()
        .unwrap()
        .push_back(Err(FilesError::Unavailable));
    assert!(run(h, f).await.is_err());
    assert!(fence_set(f).await);
}

async fn set_fence(f: &Fx) {
    sqlx::query("UPDATE notes.purge_fence SET purging_since = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
}

fn text() -> String {
    format!("Ask {NAME} at {EMAIL} today.\n\nThe second block stays.")
}

fn subject() -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(wrapt_privacy_api::SubjectKind::Staff);
    s.user_ids = vec![user(SUBJECT).as_uuid()];
    s.emails = vec![EMAIL.to_owned()];
    s.names = vec![NAME.to_owned()];
    s.handles = vec!["@rowan".to_owned()];
    s.normalized()
}

/// Another person, whose pages name them in other words than the subject's.
fn mira() -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(wrapt_privacy_api::SubjectKind::Staff);
    s.user_ids = vec![user(4).as_uuid()];
    s.emails = vec!["mira.stone@wrapt.example".to_owned()];
    s.names = vec!["Mira Stone".to_owned()];
    s.handles = vec!["@mira".to_owned()];
    s.normalized()
}

fn pcx(f: &Fx) -> PrivacyCtx {
    PrivacyCtx::system("notes", f.clock.clone(), LegalHolds::empty(), None)
}

async fn raw_document(f: &Fx, note: Uuid) -> String {
    let mut out = Vec::new();
    let state: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT state FROM notes.doc_snapshot WHERE note_id = $1")
            .bind(note)
            .fetch_optional(f.test.admin())
            .await
            .unwrap();
    if let Some(state) = state.filter(|s| !s.is_empty()) {
        out.extend(zstd::bulk::decompress(&state, 64 * 1024 * 1024).unwrap());
    }
    let updates: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT update FROM notes.doc_update WHERE note_id = $1 ORDER BY seq")
            .bind(note)
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    for u in updates {
        out.extend(u);
    }
    String::from_utf8_lossy(&out).to_lowercase()
}

async fn private_space(f: &Fx, by: u128) -> Space {
    let cx = f.cx_of(by).await;
    f.service
        .list_spaces(&cx)
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.kind == SpaceKind::Private)
        .expect("a private space")
}

/// A world with spaces, a page tree, documents and a row in every table.
async fn seeded() -> (Fx, Vec<Uuid>) {
    let f = Fx::new().await;
    let space = f.workspace("Product").await;
    let root = f.page_with(OTHER, &space, "Plan", "Plain text.").await;
    let child = f.child(OTHER, &space, Some(&root), "Child").await;
    let grandchild = f.child(OTHER, &space, Some(&child), "Grandchild").await;
    let board = f.restricted(OTHER, "Board").await;
    f.member(&board, OTHER, SUBJECT, SpaceRole::Editor).await;
    let secret = f.page_with(OTHER, &board, "Board page", "Secret.").await;
    let ids: Vec<Uuid> = [&root, &child, &grandchild, &secret]
        .iter()
        .map(|n| n.id.as_uuid())
        .collect();
    let id = ids[0];
    let pool = f.test.admin();
    sqlx::query(
        "INSERT INTO notes.version (id, note_id, kind, doc_seq, state, authors, created_at, created_by)
         VALUES ($1, $2, 'agent_before', 1, 'x'::bytea, '[]'::jsonb, $3, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(f.clock.now())
    .bind(user(ADMIN).as_uuid())
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO notes.doc_request (id, note_id, kind, body, caller, created_at, deadline, result, finished_at)
         VALUES ($1, $2, 'apply_ops', '{}'::jsonb, '{}'::jsonb, $3, $3, '{}'::jsonb, $3)",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(f.clock.now())
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO notes.agent_edit (id, note_id, actor, source_ref, ops, before, after_hashes,
             inserted, doc_seq_before, doc_seq_after, summary, created_at)
         VALUES ($1, $2, '{}'::jsonb, 'TH-1', '[]'::jsonb, '{}'::jsonb, '{}'::jsonb, '{}', 1, 2,
             '{}'::jsonb, $3)",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(f.clock.now())
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO notes.doc_client (note_id, client_id, actor_id, seen_at) VALUES ($1, 7, $2, now())")
        .bind(id)
        .bind(user(ADMIN).as_uuid())
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO notes.apply_ledger (proposal_id, operation) VALUES ($1, 'apply')")
        .bind(Uuid::now_v7())
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO notes.processed_event (consumer, event_id) VALUES ('notes.x', $1)")
        .bind(Uuid::now_v7())
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO notes.create_request (actor_key, idempotency_key, note_id, request_hash, created_at)
         VALUES ('k', 'i', $1, 'h'::bytea, now())",
    )
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO notes.tool_request (actor_key, idempotency_key, tool, request_hash, result)
         VALUES ('k', 'i', 't', 'h', '{}'::jsonb)",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO notes.collab_leader (id, epoch, instance, acquired_at) VALUES (1, 1, 'x', now())
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(pool)
    .await
    .unwrap();
    (f, ids)
}

// ---- the schema and the fence ------------------------------------------------------------------

#[tokio::test]
async fn the_delete_order_names_every_table_of_the_schema() {
    let f = Fx::new().await;
    let mut tables = data_tables(&f).await;
    let mut ordered: Vec<String> = PURGE_DELETE_ORDER.iter().map(|t| (*t).to_owned()).collect();
    tables.sort();
    ordered.sort();
    assert_eq!(ordered, tables);
    assert_eq!(ordered.len(), 18);
}

#[tokio::test]
async fn every_table_but_the_fence_carries_the_guard_trigger() {
    let f = Fx::new().await;
    let guarded: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT event_object_table::text FROM information_schema.triggers \
         WHERE event_object_schema = 'notes' AND trigger_name LIKE 'purge_fence_%' \
         ORDER BY 1",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    let mut tables = data_tables(&f).await;
    tables.sort();
    assert_eq!(guarded, tables);
}

#[tokio::test]
async fn a_set_fence_refuses_writes_on_every_table_and_clearing_it_lets_them_pass() {
    let f = Fx::new().await;
    set_fence(&f).await;
    for table in PURGE_DELETE_ORDER {
        for sql in [
            format!("DELETE FROM notes.{table}"),
            format!(
                "UPDATE notes.{table} SET {} = {} WHERE false",
                first_column(&f, table).await,
                first_column(&f, table).await
            ),
        ] {
            let error = sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
                .execute(f.test.admin())
                .await
                .unwrap_err();
            let code = error
                .as_database_error()
                .and_then(|e| e.code().map(|c| c.to_string()));
            assert_eq!(code.as_deref(), Some("55000"), "{sql}: {error}");
        }
    }
    let truncate = sqlx::query("TRUNCATE notes.apply_ledger")
        .execute(f.test.admin())
        .await;
    assert!(truncate.is_err(), "a truncate is fenced too");
    // The fence row itself stays writable: that is how it is cleared.
    sqlx::query("UPDATE notes.purge_fence SET purging_since = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("DELETE FROM notes.apply_ledger")
        .execute(f.test.admin())
        .await
        .unwrap();
}

async fn first_column(f: &Fx, table: &str) -> String {
    sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_schema = 'notes' AND table_name = $1 AND is_identity = 'NO' \
           AND is_generated = 'NEVER' ORDER BY ordinal_position LIMIT 1",
    )
    .bind(table)
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn an_exempt_transaction_passes_and_the_mark_ends_with_it() {
    let f = Fx::new().await;
    set_fence(&f).await;
    let mut tx = f.test.admin().begin().await.unwrap();
    sqlx::query("SELECT set_config('notes.fence_exempt', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM notes.apply_ledger")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    // The next transaction on the same connection is not exempt.
    assert!(
        sqlx::query("DELETE FROM notes.apply_ledger")
            .execute(f.test.admin())
            .await
            .is_err()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_fence_waits_for_a_writer_in_flight_and_the_writer_commits_first() {
    let f = Fx::new().await;
    let (h, _, _) = handler(&f);
    let mut tx = f.test.admin().begin().await.unwrap();
    sqlx::query("INSERT INTO notes.processed_event (consumer, event_id) VALUES ('notes.x', $1)")
        .bind(Uuid::now_v7())
        .execute(&mut *tx)
        .await
        .unwrap();
    let purge = {
        let (h, cx) = (h.clone(), system(&f));
        tokio::spawn(async move {
            h.purge(PurgeCtx {
                plugin: "notes",
                cx: &cx,
            })
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!purge.is_finished(), "the purge waits for the writer");
    assert!(!fence_set(&f).await, "the fence is not set yet");
    tx.commit().await.unwrap();
    purge.await.unwrap().unwrap();
    assert!(fence_set(&f).await);
    assert_eq!(
        count(&f, "processed_event").await,
        0,
        "the write was purged"
    );
}

#[tokio::test]
async fn clearing_the_fence_before_a_time_keeps_a_later_purges_fence() {
    let f = Fx::new().await;
    // The fence is stamped with the database's real clock, not the fixture's.
    let real: wrapt_core::Timestamp = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    let real = real.as_jiff();
    set_fence(&f).await;
    let cx = system(&f);
    // The fence was set after the enable started: it stays.
    let earlier = wrapt_core::Timestamp::from_jiff(real - jiff::SignedDuration::from_secs(3600));
    let later = wrapt_core::Timestamp::from_jiff(real + jiff::SignedDuration::from_secs(3600));
    wrapt_notes::clear_purge_fence_before(&f.deps, &cx, earlier)
        .await
        .unwrap();
    assert!(fence_set(&f).await);
    wrapt_notes::clear_purge_fence_before(&f.deps, &cx, later)
        .await
        .unwrap();
    assert!(!fence_set(&f).await);
    set_fence(&f).await;
    wrapt_notes::clear_purge_fence(&f.deps, &cx).await.unwrap();
    assert!(!fence_set(&f).await);
}

#[tokio::test]
async fn a_service_write_is_refused_while_the_fence_is_set() {
    let f = Fx::new().await;
    let space = f.workspace("Product").await;
    set_fence(&f).await;
    let cx = f.cx_of(ADMIN).await;
    let result = f
        .service
        .create(&cx, crate::support::pages::create(&space, None, "Blocked"))
        .await;
    assert!(result.is_err());
    assert_eq!(count(&f, "note").await, 0);
}

// ---- the purge handler -------------------------------------------------------------------------

#[tokio::test]
async fn the_purge_deletes_every_row_and_leaves_graph_tombstones() {
    let (f, ids) = seeded().await;
    assert!(rows_left(&f).await.len() >= 10, "{:?}", rows_left(&f).await);
    let (h, search, files) = handler(&f);
    run(&h, &f).await.unwrap();

    assert_eq!(rows_left(&f).await, Vec::<(String, i64)>::new());
    assert!(fence_set(&f).await, "the fence stays until enable");
    assert_eq!(
        files
            .prefix_calls
            .lock()
            .unwrap()
            .first()
            .map(String::as_str),
        Some("notes/")
    );
    assert_eq!(search.purged.lock().unwrap().as_slice(), ["notes"]);
    assert_eq!(
        search.pages_at_purge.lock().unwrap().last(),
        Some(&0),
        "search is purged last, after the rows"
    );
    for id in ids {
        let entity = sqlx::query("SELECT state, title FROM graph.entity WHERE id = $1")
            .bind(id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
        assert_eq!(entity.get::<String, _>("state"), "purged");
        assert_eq!(entity.get::<String, _>("title"), "");
        let links: i64 =
            sqlx::query_scalar("SELECT count(*) FROM graph.link WHERE from_id = $1 OR to_id = $1")
                .bind(id)
                .fetch_one(f.test.admin())
                .await
                .unwrap();
        assert_eq!(links, 0);
    }
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs.job WHERE kind LIKE 'notes.%' \
           AND state IN ('available', 'retryable')",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(queued, 0);
    let outbox: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events.outbox WHERE type LIKE 'notes.%'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(outbox, 0, "the unpublished events are dropped");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_after_the_purge_does_not_recreate_the_leader_row_or_lead() {
    let (f, _) = seeded().await;
    let (h, _, _) = handler(&f);
    let mut collab = Collab::leader(&f.deps, fast()).await;
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
    collab.stop().await;

    // The server restarts: the new runtime stands by and writes nothing.
    let restarted = Collab::start(&f.deps, fast());
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!restarted.rt.is_leader(), "a purged Notes has no leader");
    assert_eq!(rows_left(&f).await, Vec::<(String, i64)>::new());
}

#[tokio::test]
async fn the_purge_is_idempotent() {
    let (f, _) = seeded().await;
    let (h, _, _) = handler(&f);
    run(&h, &f).await.unwrap();
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

#[tokio::test]
async fn files_that_remain_or_are_held_or_fail_keep_the_purge_failing_until_they_are_gone() {
    let (f, _) = seeded().await;
    let (h, _, files) = handler(&f);
    {
        let mut answers = files.prefix_answers.lock().unwrap();
        answers.push_back(Ok(PurgeProgress {
            remaining: 2,
            held: 0,
        }));
        answers.push_back(Ok(PurgeProgress {
            remaining: 0,
            held: 1,
        }));
        answers.push_back(Err(FilesError::Unavailable));
    }
    for _ in 0..3 {
        assert!(run(&h, &f).await.is_err());
        assert!(!rows_left(&f).await.is_empty(), "no row is deleted yet");
    }
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

#[tokio::test]
async fn a_second_files_check_runs_after_the_rows_and_a_late_upload_fails_the_purge() {
    let (f, _) = seeded().await;
    let (h, _, files) = handler(&f);
    {
        let mut answers = files.prefix_answers.lock().unwrap();
        answers.push_back(Ok(PurgeProgress {
            remaining: 0,
            held: 0,
        }));
        // An upload that completed while the rows went.
        answers.push_back(Ok(PurgeProgress {
            remaining: 1,
            held: 0,
        }));
    }
    assert_eq!(
        run(&h, &f).await,
        Err(PurgeFailure("files are still being deleted".to_owned()))
    );
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

#[tokio::test]
async fn queued_jobs_are_cancelled_and_a_running_one_fails_the_purge_until_it_ends() {
    let (f, _) = seeded().await;
    let (h, _, _) = handler(&f);
    f.run_housekeeping_enqueue_only().await;
    let running: Uuid = sqlx::query_scalar(
        "UPDATE jobs.job SET state = 'running' WHERE id = \
           (SELECT id FROM jobs.job WHERE kind = 'notes.housekeeping' LIMIT 1) RETURNING id",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(
        run(&h, &f).await,
        Err(PurgeFailure("notes jobs are still running".to_owned()))
    );
    assert!(fence_set(&f).await, "the fence was set before the check");
    assert!(!rows_left(&f).await.is_empty(), "nothing was deleted");
    sqlx::query("UPDATE jobs.job SET state = 'completed' WHERE id = $1")
        .bind(running)
        .execute(f.test.admin())
        .await
        .unwrap();
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

impl Fx {
    /// Enqueues one `notes.housekeeping` job without running it.
    async fn run_housekeeping_enqueue_only(&self) {
        use wrapt_jobs::JobDraft;
        let cx = Ctx::system("notes.tests.jobs", self.clock.clone());
        let mut tx = wrapt_db::Tx::begin(self.test.db(), wrapt_notes::SCHEMA, &cx)
            .await
            .unwrap();
        self.jobs
            .enqueue(
                &mut tx,
                JobDraft::new("notes.housekeeping", &serde_json::json!({})),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
}

#[tokio::test]
async fn a_nested_page_tree_across_several_batches_is_deleted_leaf_first_and_a_partial_run_resumes()
{
    let f = Fx::new().await;
    let space = f.workspace("Deep").await;
    let root = f.page_with(OTHER, &space, "Root", "Root text.").await;
    let child = f.child(OTHER, &space, Some(&root), "Child").await;
    f.child(OTHER, &space, Some(&child), "Grandchild").await;
    f.bulk_children(&space, &root, 20).await;
    assert_eq!(count(&f, "note").await, 23);
    // A tiny batch, so the tree takes many statements; the store fails once half is gone.
    let h = NotesPluginPurge::new(
        f.deps.clone(),
        Arc::new(FakeSearch::default()),
        Arc::new(FakeFiles::default()),
    )
    .with_batch(2);
    sqlx::raw_sql(
        "CREATE FUNCTION public.notes_test_boom() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF (SELECT count(*) FROM notes.note) <= 12 THEN RAISE EXCEPTION 'the store failed'; END IF;
           RETURN OLD;
         END $$;
         CREATE TRIGGER notes_test_boom BEFORE DELETE ON notes.note
           FOR EACH ROW EXECUTE FUNCTION public.notes_test_boom();",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    assert!(run(&h, &f).await.is_err());
    let left = count(&f, "note").await;
    assert!(
        (1..23).contains(&left),
        "partial progress, {left} pages left"
    );
    // No parent went before its children: the rest still forms a tree.
    let orphans: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM notes.note c WHERE c.parent_id IS NOT NULL \
           AND NOT EXISTS (SELECT 1 FROM notes.note p WHERE p.id = c.parent_id)",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(orphans, 0);
    sqlx::raw_sql("DROP TRIGGER notes_test_boom ON notes.note")
        .execute(f.test.admin())
        .await
        .unwrap();
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

// ---- privacy and retention under the fence -----------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn erasure_of_a_shared_unopened_page_completes_under_the_fence_and_after_a_leader_restart() {
    let f = Fx::new().await;
    let space = f.workspace("Product").await;
    let first = f
        .page_with(OTHER, &space, &format!("Call {NAME} back"), &text())
        .await;
    let second = f.page_with(OTHER, &space, "Second", &text()).await;
    let third = f
        .page_with(
            OTHER,
            &space,
            "Third",
            "Ask Mira Stone at mira.stone@wrapt.example.",
        )
        .await;
    let (h, _, files) = handler(&f);
    failed_purge(&h, &f, &files).await;
    f.probe.set(false);

    // A leader that takes over under the fence, and a request queued from another process.
    let mut config = fast();
    config.request_poll_interval = Duration::from_millis(100);
    let mut collab = Collab::leader(&f.deps, config.clone()).await;
    let queued = NotesPrivacy::new(
        f.deps.clone(),
        DocOps::queue_only(
            f.deps.db.clone(),
            f.deps.clock.clone(),
            Duration::from_secs(8),
        ),
    );
    queued
        .erase(&pcx(&f), &subject(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert!(!raw_document(&f, first.id.as_uuid()).await.contains("rowan"));
    assert!(
        !raw_document(&f, second.id.as_uuid())
            .await
            .contains("rowan")
    );

    // The leader restarts; another person's page is erased through the new leader.
    assert!(raw_document(&f, third.id.as_uuid()).await.contains("mira"));
    collab.stop().await;
    let collab = Collab::leader(&f.deps, config).await;
    let local = NotesPrivacy::new(f.deps.clone(), DocOps::with_runtime(collab.rt.clone()));
    local
        .erase(&pcx(&f), &mira(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert!(!raw_document(&f, third.id.as_uuid()).await.contains("mira"));

    // The request is over: the purge is no longer circular and finishes.
    drop(collab);
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_system_operation_settles_buffered_editor_changes_under_the_fence() {
    let f = Fx::new().await;
    let space = f.workspace("Product").await;
    let page = f
        .page_with(OTHER, &space, &format!("Call {NAME} back"), &text())
        .await
        .id
        .as_uuid();
    let mut config = fast();
    // Only a settlement can save the editor's change.
    config.flush_interval = Duration::from_secs(3600);
    let collab = Collab::leader(&f.deps, config).await;
    let mut client = Client::new(page, user(ADMIN).as_uuid());
    client.join(collab.registry(), true, false).await;
    client.insert(0, "A buffered edit. ").await;
    client.pump_for(Duration::from_millis(100)).await;
    assert!(
        !raw_document(&f, page).await.contains("buffered edit"),
        "the change is still buffered"
    );

    let (h, _, files) = handler(&f);
    failed_purge(&h, &f, &files).await;
    f.probe.set(false);

    // The same leader, no restart: the dirty actor settles under the fence for a system
    // caller (the replacing rewrite itself waits for people to stop editing, so it retries).
    let ops = DocOps::with_runtime(collab.rt.clone());
    let sys = system(&f);
    let caller = Caller::new(sys.actor().clone(), sys.principal().clone());
    ops.render_live(page, &caller).await.unwrap();
    assert!(raw_document(&f, page).await.contains("buffered edit"));
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_persons_private_pages_completes_under_the_fence() {
    let f = Fx::new().await;
    let collab = Collab::leader(&f.deps, fast()).await;
    let private = private_space(&f, SUBJECT).await;
    let root = f.page_with(SUBJECT, &private, "My notes", &text()).await;
    let child = f.child(SUBJECT, &private, Some(&root), "Mine too").await;
    let (h, _, files) = handler(&f);
    failed_purge(&h, &f, &files).await;
    let privacy = NotesPrivacy::new(f.deps.clone(), DocOps::with_runtime(collab.rt.clone()));
    privacy
        .erase(&pcx(&f), &subject(), EraseMode::Delete)
        .await
        .unwrap();
    for page in [&root, &child] {
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.note WHERE id = $1")
            .bind(page.id.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
        assert_eq!(n, 0, "the private page is gone under the fence");
    }
    let members: i64 =
        sqlx::query_scalar("SELECT count(*) FROM notes.space_member WHERE user_id = $1")
            .bind(user(SUBJECT).as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(members, 0);
}

#[tokio::test]
async fn retention_cleanup_runs_under_the_fence() {
    let f = Fx::new().await;
    let space = f.workspace("Product").await;
    let page = f.page_with(OTHER, &space, "Old", "Old text.").await;
    let cx = f.cx_of(OTHER).await;
    f.service.trash(&cx, &page.key).await.unwrap();
    sqlx::query(
        "INSERT INTO notes.tool_request (actor_key, idempotency_key, tool, request_hash, result, created_at)
         VALUES ('k', 'old', 't', 'h', '{}'::jsonb, now() - interval '3 days')",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO notes.doc_request (id, note_id, kind, body, caller, created_at, deadline, result, finished_at)
         VALUES ($1, $2, 'apply_ops', '{}'::jsonb, '{}'::jsonb, now() - interval '3 days',
                 now() - interval '3 days', '{}'::jsonb, now() - interval '3 days')",
    )
    .bind(Uuid::now_v7())
    .bind(page.id.as_uuid())
    .execute(f.test.admin())
    .await
    .unwrap();
    set_fence(&f).await;

    // notes.housekeeping prunes the request ledgers.
    f.run_housekeeping().await;
    assert_eq!(count(&f, "tool_request").await, 0);
    assert_eq!(count(&f, "doc_request").await, 0);
    // The sweeper rule `notes.trash` purges the page after 30 days.
    f.clock.advance(jiff::SignedDuration::from_hours(24 * 40));
    let report = f.sweep().await;
    assert!(!report.entries.is_empty(), "{report:?}");
    assert_eq!(count(&f, "note").await, 0);
}

// ---- the Files policy --------------------------------------------------------------------------

#[tokio::test]
async fn the_attachment_policy_refuses_every_action_while_notes_is_not_enabled() {
    let f = Fx::new().await;
    let space = f.restricted(ADMIN, "Team").await;
    let page = f.note(ADMIN, &space, "Page").await;
    let late = LateAttachments::new();
    assert!(late.set(f.deps.clone()));
    let policy = attachment_policy(late);
    let owner = Owner {
        id: page.id.as_uuid(),
        reference: page.key.parse().unwrap(),
        module: "notes".to_owned(),
        visibility: wrapt_authz::Visibility::Restricted,
        acl_principals: vec![space.id.as_uuid()],
        data_class: None,
    };
    let upload = || {
        AttachmentAction::Upload(UploadFacts {
            purpose: Purpose::Attachment,
            size: 10,
            content_type: "image/png".to_owned(),
            filename: "fictional.png".to_owned(),
            verified: false,
        })
    };
    let cx = f.cx_of(ADMIN).await;
    for action in [AttachmentAction::Read, upload(), AttachmentAction::Delete] {
        assert_eq!(policy.authorize(&cx, &owner, action).await, Ok(()));
    }
    f.probe.set(false);
    for action in [AttachmentAction::Read, upload(), AttachmentAction::Delete] {
        assert_eq!(
            policy.authorize(&cx, &owner, action).await,
            Err(PolicyDenial::Forbidden)
        );
    }
    f.probe.set(true);
    assert_eq!(
        policy.authorize(&cx, &owner, AttachmentAction::Read).await,
        Ok(())
    );
}

// ---- collaboration availability ----------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn an_editor_open_is_refused_when_notes_is_not_enabled_and_a_maintenance_open_is_allowed() {
    let f = Fx::new().await;
    let note = f.page().await;
    let collab = Collab::leader(&f.deps, fast()).await;
    let registry = collab.registry();
    assert!(registry.open_for(note, OpenPurpose::Editor).await.is_ok());
    f.probe.set(false);
    assert!(matches!(
        registry.open_for(note, OpenPurpose::Editor).await,
        Err(OpenError::Disabled)
    ));
    assert!(matches!(
        registry.open(note).await,
        Err(OpenError::Disabled)
    ));
    assert!(
        registry
            .open_for(note, OpenPurpose::Maintenance)
            .await
            .is_ok()
    );
    f.probe.set(true);
    assert!(registry.open(note).await.is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn queued_requests_of_a_system_caller_are_served_while_not_enabled_and_others_are_not() {
    let f = Fx::new().await;
    let note = f.page().await;
    let mut config = fast();
    config.request_poll_interval = Duration::from_millis(100);
    let _collab = Collab::leader(&f.deps, config).await;
    let ops = DocOps::queue_only(
        f.deps.db.clone(),
        f.deps.clock.clone(),
        Duration::from_millis(1500),
    );
    let admin = f.cx_of(ADMIN).await;
    let member = Caller::new(admin.actor().clone(), admin.principal().clone());
    let sys = system(&f);
    let system_caller = Caller::new(sys.actor().clone(), sys.principal().clone());

    assert!(
        ops.call(note, DocRequest::RenderLive, &member)
            .await
            .is_ok()
    );
    f.probe.set(false);
    assert!(
        ops.call(note, DocRequest::RenderLive, &system_caller)
            .await
            .is_ok(),
        "privacy maintenance is served"
    );
    assert_eq!(
        ops.call(note, DocRequest::RenderLive, &member).await,
        Err(OpError::Unavailable),
        "an ordinary caller is not served"
    );
}

#[tokio::test]
async fn a_second_purge_attempt_restamps_the_fence_and_a_stale_enable_cannot_clear_it() {
    let f = Fx::new().await;
    let (h, _search, _files) = handler(&f);
    let stamp = || async {
        let t: wrapt_core::Timestamp =
            sqlx::query_scalar("SELECT purging_since FROM notes.purge_fence")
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
    wrapt_notes::clear_purge_fence_before(&f.deps, &system(&f), between)
        .await
        .unwrap();
    assert!(
        fence_set(&f).await,
        "a stale enable leaves the restamped fence set"
    );
    let after =
        wrapt_core::Timestamp::from_jiff(t2.as_jiff() + jiff::SignedDuration::from_millis(1));
    wrapt_notes::clear_purge_fence_before(&f.deps, &system(&f), after)
        .await
        .unwrap();
    assert!(
        !fence_set(&f).await,
        "an enable that started after it clears it"
    );
}
