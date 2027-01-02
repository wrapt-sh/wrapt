//! Boards as a removable plugin (PL7): the purge fence, the fenced writers and the purge handler
//! (`BoardsPluginPurge`). Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_boards::{
    BoardDocs, BoardsPluginPurge, BoardsPrivacy, DELETE_ORDER, clear_purge_fence,
    clear_purge_fence_before, search_provider,
};
use wrapt_boards_api::{
    AddBoardMember, BoardItem, BoardPatch, BoardRole, BoardShortcuts, BoardsError, CreateBoard,
    CreateBoardFolder, DuplicateBoard,
};
use wrapt_core::Ctx;
use wrapt_files_api::{
    CompletedPart, DownloadUrl, FileMeta, FilesError, FilesService, PurgeProgress, RegisterUpload,
    UploadState, UploadTicket, UploadUrls,
};
use wrapt_jobs::LateJobs;
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_privacy_api::{EraseMode, LegalHolds, PrivacyHandler, SubjectIdentifiers, SubjectKind};
use wrapt_search_api::{SearchError, SearchRequest, SearchResults, SearchService};

use crate::support::{ADMIN, Fx, expire, pcx, user};

const MAYA: u128 = 2;
const NOOR: u128 = 3;
const A: &str = "aaaaaaaaaaaa";

// ---- doubles ----------------------------------------------------------------------------------

#[derive(Default)]
struct FakeSearch {
    purged: Mutex<Vec<String>>,
    pool: Mutex<Option<sqlx::PgPool>>,
    boards_at_purge: Mutex<Vec<i64>>,
}

#[async_trait]
impl SearchService for FakeSearch {
    async fn query(&self, _: &Ctx, _: SearchRequest) -> Result<SearchResults, SearchError> {
        Err(SearchError::Internal(String::new()))
    }

    async fn purge_module(&self, _: &Ctx, module: &str) -> Result<u64, SearchError> {
        let pool = self.pool.lock().unwrap().clone();
        if let Some(pool) = pool {
            let n: i64 = sqlx::query_scalar("SELECT count(*) FROM boards.board")
                .fetch_one(&pool)
                .await
                .unwrap();
            self.boards_at_purge.lock().unwrap().push(n);
        }
        self.purged.lock().unwrap().push(module.to_owned());
        Ok(1)
    }
}

/// A files service that only answers `purge_owner_prefix`, in the order it is told to.
#[derive(Default)]
struct FakeFiles {
    answers: Mutex<Vec<Result<PurgeProgress, FilesError>>>,
    calls: Mutex<Vec<String>>,
    pool: Mutex<Option<sqlx::PgPool>>,
    boards_at_call: Mutex<Vec<i64>>,
}

#[async_trait]
impl FilesService for FakeFiles {
    async fn register_upload(
        &self,
        _: &Ctx,
        _: RegisterUpload,
    ) -> Result<UploadTicket, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn upload(&self, _: &Ctx, _: Uuid) -> Result<UploadState, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn refresh_upload(
        &self,
        _: &Ctx,
        _: Uuid,
        _: Option<Vec<u32>>,
    ) -> Result<UploadUrls, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn complete_upload(
        &self,
        _: &Ctx,
        _: Uuid,
        _: Vec<CompletedPart>,
    ) -> Result<FileMeta, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn get(&self, _: &Ctx, _: Uuid) -> Result<FileMeta, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn list_for_owner(
        &self,
        _: &Ctx,
        _: &wrapt_core::refs::Ref,
    ) -> Result<Vec<FileMeta>, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn download_url(&self, _: &Ctx, _: Uuid) -> Result<DownloadUrl, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn delete(&self, _: &Ctx, _: Uuid) -> Result<(), FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn set_legal_hold(&self, _: &Ctx, _: Uuid, _: bool) -> Result<FileMeta, FilesError> {
        Err(FilesError::Unavailable)
    }
    async fn purge_owner_prefix(&self, _: &Ctx, prefix: &str) -> Result<PurgeProgress, FilesError> {
        let pool = self.pool.lock().unwrap().clone();
        if let Some(pool) = pool {
            let n: i64 = sqlx::query_scalar("SELECT count(*) FROM boards.board")
                .fetch_one(&pool)
                .await
                .unwrap();
            self.boards_at_call.lock().unwrap().push(n);
        }
        self.calls.lock().unwrap().push(prefix.to_owned());
        let mut answers = self.answers.lock().unwrap();
        if answers.is_empty() {
            Ok(PurgeProgress::default())
        } else {
            answers.remove(0)
        }
    }
}

struct Rig {
    fx: Fx,
    handler: Arc<BoardsPluginPurge>,
    search: Arc<FakeSearch>,
    files: Arc<FakeFiles>,
}

async fn rig() -> Rig {
    let fx = Fx::new().await;
    let search = Arc::new(FakeSearch::default());
    *search.pool.lock().unwrap() = Some(fx.test.admin().clone());
    let files = Arc::new(FakeFiles::default());
    *files.pool.lock().unwrap() = Some(fx.test.admin().clone());
    let jobs = LateJobs::new();
    jobs.bind(&fx.jobs);
    let handler = Arc::new(BoardsPluginPurge::new(
        fx.deps.clone(),
        search.clone(),
        files.clone(),
        jobs,
    ));
    Rig {
        fx,
        handler,
        search,
        files,
    }
}

async fn run(r: &Rig) -> Result<(), PurgeFailure> {
    let cx = r.fx.cx_of(ADMIN).await;
    r.handler
        .purge(PurgeCtx {
            plugin: "boards",
            cx: &cx,
        })
        .await
}

async fn fence_set(fx: &Fx) -> bool {
    sqlx::query_scalar("SELECT purging_since IS NOT NULL FROM boards.purge_fence")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn set_fence(fx: &Fx) {
    sqlx::query("UPDATE boards.purge_fence SET purging_since = clock_timestamp()")
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn count(fx: &Fx, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM boards.{table}"
    )))
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

/// Every table of the schema except the fence, the leader row and the migration history.
async fn data_tables(fx: &Fx) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'boards' AND table_name NOT LIKE '\\_%' \
           AND table_name NOT IN ('purge_fence', 'collab_leader') ORDER BY table_name",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

async fn rows_left(fx: &Fx) -> Vec<(String, i64)> {
    let mut left = Vec::new();
    for table in data_tables(fx).await {
        let n = count(fx, &table).await;
        if n > 0 {
            left.push((table, n));
        }
    }
    left
}

fn item(id: &str, text: &str, by: u128) -> BoardItem {
    serde_json::from_value(serde_json::json!({
        "id": id, "t": "sticky", "x": 10.0, "y": 20.0, "w": 100.0, "h": 100.0,
        "z": "a0", "s": {"c": "yellow"}, "text": text,
        "by": format!("user:{}", user(by).as_uuid()),
    }))
    .unwrap()
}

/// A board with rows in the tables a purge has to empty.
async fn seeded(fx: &Fx) -> Uuid {
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Fictional launch plan").await;
    let id = board.id.as_uuid();
    fx.docs
        .seed(id, &[item(A, "Ask Rowan Vale about the launch", NOOR)]);
    fx.service
        .add_member(
            &cx,
            &board.key,
            AddBoardMember {
                principal: user(NOOR).as_uuid(),
                role: BoardRole::Editor,
            },
        )
        .await
        .unwrap();
    fx.project(id).await;
    fx.service
        .create_version(&cx, &board.key, "First cut")
        .await
        .unwrap();
    fx.service
        .create_folder(
            &cx,
            CreateBoardFolder {
                name: "Launch".to_owned(),
                project: None,
            },
        )
        .await
        .unwrap();
    let mut shortcuts = BoardShortcuts::default();
    shortcuts
        .bindings
        .insert("select".to_owned(), "w".to_owned());
    fx.service.replace_shortcuts(&cx, shortcuts).await.unwrap();
    sqlx::query(
        "INSERT INTO boards.doc_update (doc_id, update, actor_ids) VALUES ($1, '\\x00'::bytea, $2)",
    )
    .bind(id)
    .bind(vec![user(MAYA).as_uuid()])
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO boards.doc_snapshot (doc_id, upto_seq, state, state_vector, created_at) \
         VALUES ($1, 1, '\\x00'::bytea, '\\x00'::bytea, now())",
    )
    .bind(id)
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO boards.doc_client (doc_id, client_id, actor_id, seen_at) \
         VALUES ($1, 7, $2, now())",
    )
    .bind(id)
    .bind(user(MAYA).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO boards.doc_request (id, doc_id, kind, body, caller, created_at, deadline) \
         VALUES (gen_random_uuid(), $1, 'items', '{}', '{}', now(), now())",
    )
    .bind(id)
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

// ---- the fence ----------------------------------------------------------------------------------

#[tokio::test]
async fn a_set_fence_refuses_every_write_and_clearing_it_resumes_them() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Kept").await;
    set_fence(&fx).await;
    let unavailable = |e: BoardsError| assert!(matches!(e, BoardsError::Unavailable), "{e:?}");

    unavailable(
        fx.service
            .create(&cx, CreateBoard::default())
            .await
            .unwrap_err(),
    );
    unavailable(
        fx.service
            .update(
                &cx,
                &board.key,
                BoardPatch {
                    title: Some("Renamed".to_owned()),
                    ..BoardPatch::default()
                },
                None,
            )
            .await
            .unwrap_err(),
    );
    unavailable(
        fx.service
            .add_member(
                &cx,
                &board.key,
                AddBoardMember {
                    principal: user(NOOR).as_uuid(),
                    role: BoardRole::Viewer,
                },
            )
            .await
            .unwrap_err(),
    );
    unavailable(fx.service.archive(&cx, &board.key, None).await.unwrap_err());
    unavailable(fx.service.delete(&cx, &board.key, None).await.unwrap_err());
    unavailable(
        fx.service
            .create_version(&cx, &board.key, "Nope")
            .await
            .unwrap_err(),
    );
    unavailable(
        fx.service
            .duplicate(&cx, &board.key, DuplicateBoard::default())
            .await
            .unwrap_err(),
    );
    unavailable(
        fx.service
            .create_folder(
                &cx,
                CreateBoardFolder {
                    name: "Nope".to_owned(),
                    project: None,
                },
            )
            .await
            .unwrap_err(),
    );
    unavailable(
        fx.service
            .replace_shortcuts(&cx, BoardShortcuts::default())
            .await
            .unwrap_err(),
    );
    // Reads are never fenced.
    assert!(fx.service.get(&cx, &board.key).await.is_ok());
    assert_eq!(count(&fx, "board").await, 1);

    clear_purge_fence(&fx.deps, &cx).await.unwrap();
    assert!(!fence_set(&fx).await);
    fx.service
        .create(&cx, CreateBoard::default())
        .await
        .unwrap();
    assert_eq!(count(&fx, "board").await, 2);
}

/// The wall clock: the fence is stamped with the database clock, so this one test compares with it.
fn real_now() -> jiff::Timestamp {
    use wrapt_core::time::Clock as _;
    wrapt_core::time::SystemClock.now().as_jiff()
}

#[tokio::test]
async fn a_stale_enable_clears_only_a_fence_set_before_it_began() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(ADMIN).await;
    let before =
        wrapt_core::time::Timestamp::from_jiff(real_now() - jiff::SignedDuration::from_secs(60));
    set_fence(&fx).await;
    // The purge set the fence after the enable began (`before` is earlier): it stays.
    clear_purge_fence_before(&fx.deps, &cx, before)
        .await
        .unwrap();
    assert!(fence_set(&fx).await);
    let after =
        wrapt_core::time::Timestamp::from_jiff(real_now() + jiff::SignedDuration::from_secs(60));
    clear_purge_fence_before(&fx.deps, &cx, after)
        .await
        .unwrap();
    assert!(!fence_set(&fx).await);
    // Idempotent.
    clear_purge_fence_before(&fx.deps, &cx, after)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_purge_after_an_enable_began_keeps_its_fence_even_when_an_older_one_was_left() {
    let r = rig().await;
    let cx = r.fx.cx_of(ADMIN).await;
    // A failed purge left the fence set.
    set_fence(&r.fx).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    // An enable starts (it captures its start time) and stalls.
    let started = wrapt_core::time::Timestamp::from_jiff(real_now());
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    // Another remove runs its purge in the meantime.
    run(&r).await.unwrap();
    assert!(fence_set(&r.fx).await);
    // The delayed enable finishes: the later purge's fence stays.
    clear_purge_fence_before(&r.fx.deps, &cx, started)
        .await
        .unwrap();
    assert!(
        fence_set(&r.fx).await,
        "a stale enable cleared the fence of a later purge"
    );
}

#[tokio::test]
async fn setting_the_fence_waits_for_a_writer_that_is_already_inside() {
    let r = rig().await;
    // A writer in flight holds the fence row FOR SHARE in its own transaction.
    let mut writer = r.fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM boards.purge_fence WHERE id FOR SHARE")
        .execute(&mut *writer)
        .await
        .unwrap();
    let done = Arc::new(Mutex::new(false));
    let task = {
        let (handler, done) = (r.handler.clone(), done.clone());
        let cx = r.fx.cx_of(ADMIN).await;
        tokio::spawn(async move {
            let out = handler
                .purge(PurgeCtx {
                    plugin: "boards",
                    cx: &cx,
                })
                .await;
            *done.lock().unwrap() = true;
            out
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert!(!*done.lock().unwrap(), "the purge waits for the writer");
    assert!(!fence_set(&r.fx).await);
    writer.commit().await.unwrap();
    task.await.unwrap().unwrap();
    assert!(fence_set(&r.fx).await);
}

#[tokio::test]
async fn jobs_write_nothing_while_the_fence_is_set() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Projected").await;
    let id = board.id.as_uuid();
    fx.docs.seed(id, &[item(A, "Text to index", MAYA)]);
    set_fence(&fx).await;
    fx.project(id).await;
    assert_eq!(
        count(&fx, "item_index").await,
        0,
        "the projection wrote nothing"
    );
    clear_purge_fence(&fx.deps, &fx.cx_of(ADMIN).await)
        .await
        .unwrap();
    fx.project(id).await;
    assert_eq!(count(&fx, "item_index").await, 1, "it resumes");
}

#[tokio::test]
async fn the_search_provider_reads_nothing_while_the_fence_is_set() {
    let fx = Fx::new().await;
    let board = fx.board(MAYA, "Searchable").await;
    let id = board.id.as_uuid();
    let provider = search_provider(fx.deps.db.clone());
    let cx = Ctx::system("boards.tests.search", fx.clock.clone());
    assert!(provider.documents(&cx, id).await.unwrap().is_some());
    assert_eq!(
        provider.list_ids(&cx, "board", None, 10).await.unwrap(),
        [id]
    );
    set_fence(&fx).await;
    assert!(provider.documents(&cx, id).await.unwrap().is_none());
    assert!(
        provider
            .list_ids(&cx, "board", None, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

// ---- privacy under the fence ----------------------------------------------------------------------

#[tokio::test]
async fn erasure_and_expiry_run_under_the_fence() {
    let fx = Fx::new().await;
    let cx = fx.cx_of(MAYA).await;
    let board = fx.board(MAYA, "Planning with Rowan Vale").await;
    let id = board.id.as_uuid();
    fx.docs
        .seed(id, &[item(A, "Ask Rowan Vale about the launch", NOOR)]);
    fx.project(id).await;
    let trashed = fx.board(MAYA, "Old").await;
    fx.service.delete(&cx, &trashed.key, None).await.unwrap();
    set_fence(&fx).await;

    let mut subject = SubjectIdentifiers::new(SubjectKind::Staff);
    subject.user_ids = vec![user(NOOR).as_uuid()];
    subject.names = vec!["Rowan Vale".to_owned()];
    let subject = subject.normalized();
    let handler = BoardsPrivacy::new(fx.deps.clone());
    let report = handler
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject,
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    assert!(
        report.total_changed() > 0,
        "the fence did not stop the erasure"
    );
    let after = fx.docs.load_items(id).await.unwrap();
    assert!(
        after
            .iter()
            .all(|i| !i.text.clone().unwrap_or_default().contains("Rowan"))
    );
    let title: String = sqlx::query_scalar("SELECT title FROM boards.board WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert!(!title.contains("Rowan"), "{title}");

    // Retention expiry purges the trashed board past its window.
    fx.clock.advance(jiff::SignedDuration::from_hours(40 * 24));
    let _expired = expire(&fx, LegalHolds::empty()).await;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM boards.board WHERE id = $1")
        .bind(trashed.id.as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(left, 0);
    assert!(fence_set(&fx).await, "the fence itself is untouched");
}

// ---- the purge handler ----------------------------------------------------------------------------

#[tokio::test]
async fn delete_order_names_every_table_but_the_fence_and_the_leader_row() {
    let fx = Fx::new().await;
    let mut listed: Vec<String> = DELETE_ORDER.iter().map(|s| (*s).to_owned()).collect();
    listed.sort();
    assert_eq!(listed, data_tables(&fx).await);
    assert!(!DELETE_ORDER.contains(&"collab_leader"));
    assert!(!DELETE_ORDER.contains(&"purge_fence"));
}

#[tokio::test]
async fn the_purge_deletes_every_row_and_leaves_graph_tombstones() {
    let r = rig().await;
    let id = seeded(&r.fx).await;
    assert!(!rows_left(&r.fx).await.is_empty());
    run(&r).await.unwrap();

    assert_eq!(rows_left(&r.fx).await, Vec::<(String, i64)>::new());
    assert!(fence_set(&r.fx).await, "the fence stays until enable");
    assert_eq!(
        r.files.calls.lock().unwrap().first().map(String::as_str),
        Some("boards/board/")
    );
    assert_eq!(r.search.purged.lock().unwrap().as_slice(), ["boards"]);
    // Order: files while the rows exist; search after they are gone.
    assert!(r.files.boards_at_call.lock().unwrap()[0] > 0);
    assert_eq!(r.search.boards_at_purge.lock().unwrap().as_slice(), [0]);
    let (state, title): (String, String) =
        sqlx::query_as("SELECT state, title FROM graph.entity WHERE id = $1")
            .bind(id)
            .fetch_one(r.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(state, "purged");
    assert_eq!(title, "");
    let links: i64 =
        sqlx::query_scalar("SELECT count(*) FROM graph.link WHERE from_id = $1 OR to_id = $1")
            .bind(id)
            .fetch_one(r.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(links, 0);
    // The kept tables survive: the leader row is runtime state, the fence is the quiesce row.
    assert_eq!(count(&r.fx, "purge_fence").await, 1);
}

#[tokio::test]
async fn the_purge_cancels_queued_jobs_and_drops_unpublished_outbox_rows() {
    let r = rig().await;
    seeded(&r.fx).await;
    {
        let cx = Ctx::system("boards.tests.jobs", r.fx.clock.clone());
        let mut tx = wrapt_db::Tx::begin(r.fx.test.db(), wrapt_boards::SCHEMA, &cx)
            .await
            .unwrap();
        r.fx.jobs
            .enqueue(
                &mut tx,
                wrapt_jobs::JobDraft::new(wrapt_boards::AUTOVERSION_KIND, &serde_json::json!({})),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs.job WHERE kind LIKE 'boards.%' \
           AND state IN ('available', 'retryable', 'scheduled')",
    )
    .fetch_one(r.fx.test.admin())
    .await
    .unwrap();
    assert!(queued > 0, "a write queued a Boards job");
    run(&r).await.unwrap();
    let after: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs.job WHERE kind LIKE 'boards.%' \
           AND state IN ('available', 'retryable', 'scheduled')",
    )
    .fetch_one(r.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(after, 0);
    let outbox: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.outbox WHERE type LIKE 'boards.%' AND published_at IS NULL",
    )
    .fetch_one(r.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(outbox, 0);
}

#[tokio::test]
async fn the_purge_is_idempotent() {
    let r = rig().await;
    seeded(&r.fx).await;
    run(&r).await.unwrap();
    run(&r).await.unwrap();
    assert!(rows_left(&r.fx).await.is_empty());
    assert_eq!(r.search.purged.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn files_that_remain_are_held_or_fail_keep_the_purge_failing_until_they_are_gone() {
    let r = rig().await;
    seeded(&r.fx).await;
    {
        let mut answers = r.files.answers.lock().unwrap();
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
        assert!(run(&r).await.is_err());
        assert!(!rows_left(&r.fx).await.is_empty(), "no row is deleted yet");
        assert!(
            fence_set(&r.fx).await,
            "the fence stays set after a failure"
        );
    }
    run(&r).await.unwrap();
    assert!(rows_left(&r.fx).await.is_empty());
}

#[tokio::test]
async fn a_late_upload_after_the_rows_are_gone_fails_the_purge_and_a_retry_finishes_it() {
    let r = rig().await;
    seeded(&r.fx).await;
    {
        // The first check is clean; the second (after the rows) finds a file that arrived late.
        let mut answers = r.files.answers.lock().unwrap();
        answers.push(Ok(PurgeProgress::default()));
        answers.push(Ok(PurgeProgress {
            remaining: 1,
            held: 0,
        }));
    }
    assert!(run(&r).await.is_err());
    assert!(r.search.purged.lock().unwrap().is_empty(), "search is last");
    run(&r).await.unwrap();
    assert_eq!(r.search.purged.lock().unwrap().as_slice(), ["boards"]);
}

#[tokio::test]
async fn a_failing_store_returns_a_failure_and_leaves_the_data_for_the_retry() {
    let r = rig().await;
    seeded(&r.fx).await;
    // Boards jobs are not bound: the handler refuses before it deletes anything.
    let unbound = BoardsPluginPurge::new(
        r.fx.deps.clone(),
        r.search.clone(),
        r.files.clone(),
        LateJobs::new(),
    );
    let cx = r.fx.cx_of(ADMIN).await;
    let out = unbound
        .purge(PurgeCtx {
            plugin: "boards",
            cx: &cx,
        })
        .await;
    assert!(out.is_err());
    assert!(!rows_left(&r.fx).await.is_empty());
    run(&r).await.unwrap();
}

// ---- the write call sites ---------------------------------------------------------------------------

/// The plain `begin(` sites that remain in the modules that write: each is a read, listed by file
/// and function with the number of plain begins it keeps. A new write path that opens a plain
/// `begin(` (instead of `begin_write(`) fails here until somebody classifies it.
const READS: &[(&str, &str, usize)] = &[
    ("boards.rs", "board_get", 1),
    ("boards.rs", "board_list", 1),
    ("boards.rs", "link_preview", 1),
    ("templates.rs", "templates_of", 1),
    ("templates.rs", "template_content", 1),
    ("folders.rs", "folder_list", 1),
    ("sharing.rs", "members_list", 1),
    ("versions.rs", "versions_list", 1),
    ("versions.rs", "version_detail", 1),
    ("versions.rs", "take_auto_versions", 1),
    ("shortcuts.rs", "shortcuts_get", 1),
    ("viewers.rs", "viewers_history", 1),
    ("files.rs", "authorize", 1),
    ("agent/api.rs", "agent_board", 1),
    ("agent/api.rs", "recorded", 1),
    ("agent/api.rs", "admit_gated", 1),
    ("housekeeping.rs", "purge_due", 1),
    ("projection.rs", "project_board", 1),
    ("projection.rs", "newer_updates", 1),
    ("projection.rs", "project_stale", 1),
];

/// The files that hold write operations (`Service::begin_write`).
const WRITERS: &[&str] = &[
    "boards.rs",
    "templates.rs",
    "folders.rs",
    "sharing.rs",
    "versions.rs",
    "shortcuts.rs",
    "viewers.rs",
    "files.rs",
    "apply.rs",
    "agent/api.rs",
    "agent/create.rs",
    "housekeeping.rs",
    "projection.rs",
    "demo.rs",
    "migrate_projects.rs",
];

fn enclosing_fn(lines: &[&str], upto: usize) -> String {
    for line in lines[..upto].iter().rev() {
        if let Some(at) = line.find("fn ") {
            let name: String = line[at + 3..]
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                return name;
            }
        }
    }
    String::new()
}

#[test]
fn every_plain_begin_in_a_writing_module_is_a_classified_read() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found: std::collections::BTreeMap<(String, String), usize> = Default::default();
    let mut writes = 0;
    for file in WRITERS {
        let text = std::fs::read_to_string(src.join(file)).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        for (n, line) in lines.iter().enumerate() {
            let t = line.trim();
            if t.starts_with("//") {
                continue;
            }
            if t.contains("begin_write(") {
                writes += 1;
            } else if t.contains("self.begin(")
                || t.contains("service.begin(")
                || t.starts_with(".begin(")
            {
                *found
                    .entry(((*file).to_owned(), enclosing_fn(&lines, n)))
                    .or_default() += 1;
            }
        }
    }
    assert!(writes >= 30, "the write paths use begin_write ({writes})");
    let expected: std::collections::BTreeMap<(String, String), usize> = READS
        .iter()
        .map(|(f, n, c)| (((*f).to_owned(), (*n).to_owned()), *c))
        .collect();
    assert_eq!(found, expected);
}

#[test]
fn the_collab_request_handler_and_flush_hook_check_the_fence() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/collab");
    for file in ["hooks.rs", "requests.rs"] {
        let text = std::fs::read_to_string(src.join(file)).unwrap();
        assert!(text.contains("fence::"), "{file} reads the purge fence");
    }
}

// ---- erasure of a board whose open document holds unflushed edits -----------------------------------

/// A leader that flushes only when asked (an hour between flushes), so a live edit stays buffered
/// until a server operation makes the actor flush; `queued` is the docs handle of a worker that is
/// not the leader.
struct DirtyWorld {
    fx: Fx,
    rt: wrapt_collab::CollabRuntime,
    token: tokio_util::sync::CancellationToken,
    task: Option<tokio::task::JoinHandle<Result<(), wrapt_collab::NotSaved>>>,
}

impl DirtyWorld {
    async fn new(via_queue: bool) -> Self {
        use std::time::Duration;
        use wrapt_boards::collab::{DocOps, NoProjection, YrsDocs, collab_config};
        let fx = Fx::new().await;
        let mut config = collab_config(Arc::new(NoProjection), fx.deps.events.clone());
        config.poll_interval = Duration::from_millis(50);
        config.heartbeat_interval = Duration::from_millis(100);
        config.flush_interval = Duration::from_secs(3600);
        config.request_poll_interval = Duration::from_millis(50);
        let authority: Arc<dyn wrapt_collab::CollabAuthority> =
            Arc::new(wrapt_boards::collab::BoardsAuthority::new(
                fx.deps.db.clone(),
                fx.deps.clock.clone(),
                fx.deps.settings.clone(),
            ));
        let rt = wrapt_collab::CollabRuntime::with_config(
            wrapt_collab::CollabDeps {
                db: fx.deps.db.clone(),
                clock: fx.deps.clock.clone(),
                store: wrapt_boards::collab::collab_store(),
                authority,
            },
            config,
        );
        let token = tokio_util::sync::CancellationToken::new();
        let task = {
            let (rt, token) = (rt.clone(), token.clone());
            tokio::spawn(async move { rt.run(token).await })
        };
        for _ in 0..200 {
            if rt.is_leader() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(rt.is_leader(), "the runtime leads");
        let docs: Arc<dyn BoardDocs> = if via_queue {
            Arc::new(YrsDocs::new(DocOps::queue_only(
                fx.deps.db.clone(),
                fx.deps.clock.clone(),
                wrapt_boards::collab::collab_store(),
                Duration::from_secs(10),
            )))
        } else {
            Arc::new(YrsDocs::new(DocOps::with_runtime(rt.clone())))
        };
        let fx = fx.with_docs(docs).await;
        Self {
            fx,
            rt,
            token,
            task: Some(task),
        }
    }

    async fn stop(mut self) {
        self.token.cancel();
        if let Some(task) = self.task.take() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(20), task).await;
        }
    }
}

async fn erase_dirty_board_under_the_fence(via_queue: bool) {
    use wrapt_boards::ItemOp;
    use wrapt_collab::contract::support::Client;
    let w = DirtyWorld::new(via_queue).await;
    let fx = &w.fx;
    let board = fx.board(MAYA, "Planning with Rowan Vale").await;
    let id = board.id.as_uuid();
    fx.deps
        .docs
        .apply_ops(
            id,
            vec![ItemOp::Add(Box::new(item(
                A,
                "Ask Rowan Vale about the launch",
                NOOR,
            )))],
            &fx.cx_of(MAYA).await.actor().clone(),
        )
        .await
        .unwrap();
    fx.project(id).await;
    // A person edits the open document; the leader holds the edit unflushed.
    let mut editor = Client::new(id, user(MAYA).as_uuid());
    editor.join(w.rt.registry(), true, false).await;
    editor.insert(0, "scribble").await;
    set_fence(fx).await;

    let mut subject = SubjectIdentifiers::new(SubjectKind::Staff);
    subject.user_ids = vec![user(NOOR).as_uuid()];
    subject.names = vec!["Rowan Vale".to_owned()];
    let report = BoardsPrivacy::new(fx.deps.clone())
        .erase(
            &pcx(fx, LegalHolds::empty()),
            &subject.normalized(),
            EraseMode::Pseudonymize,
        )
        .await
        .expect("the fence does not stop the erasure of a board with a dirty document");
    assert!(report.total_changed() > 0);
    let after = fx.deps.docs.load_items(id).await.unwrap();
    assert!(
        after
            .iter()
            .all(|i| !i.text.clone().unwrap_or_default().contains("Rowan")),
        "{after:?}"
    );
    assert!(fence_set(fx).await, "the fence itself is untouched");
    drop(editor);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn erasure_reaches_a_board_whose_document_is_dirty_while_the_fence_is_set() {
    erase_dirty_board_under_the_fence(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn erasure_through_the_request_queue_reaches_a_dirty_document_under_the_fence() {
    erase_dirty_board_under_the_fence(true).await;
}
