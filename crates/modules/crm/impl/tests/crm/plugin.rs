//! CRM as a removable plugin (PL7): the purge fence, the purge handler (`CrmPluginPurge`) and
//! what it keeps and deletes in which order. Fictional data only.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::json;
use wrapt_analytics_api::{AnalyticsError, CrmDimensionsPurge};
use wrapt_core::Ctx;
use wrapt_crm::{CrmPluginPurge, DELETE_ORDER};
use wrapt_crm_api::{CrmError, EraseMode, SubjectIdentifiers};
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_search_api::{SearchError, SearchRequest, SearchResults, SearchService};

use crate::support::{Fx, cmd, pii_member};

/// Records the purge calls, how many CRM rows each saw, and fails the first call on request.
#[derive(Default)]
struct FakeSearch {
    purged: Mutex<Vec<String>>,
    pool: Mutex<Option<sqlx::PgPool>>,
    rows_at_purge: Mutex<Vec<i64>>,
    fail_first: AtomicBool,
    /// When set, `purge_module` signals "reached" and waits for "resume" (taken once).
    pause: Mutex<Option<Pause>>,
}

type Pause = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);

#[async_trait]
impl SearchService for FakeSearch {
    async fn query(&self, _: &Ctx, _: SearchRequest) -> Result<SearchResults, SearchError> {
        Err(SearchError::Internal(String::new()))
    }

    async fn purge_module(&self, _: &Ctx, module: &str) -> Result<u64, SearchError> {
        let pool = self.pool.lock().unwrap().clone();
        if let Some(pool) = pool {
            let n: i64 = sqlx::query_scalar("SELECT count(*) FROM crm.company")
                .fetch_one(&pool)
                .await
                .unwrap();
            self.rows_at_purge.lock().unwrap().push(n);
        }
        let pause = self.pause.lock().unwrap().take();
        if let Some((reached, resume)) = pause {
            let _ = reached.send(());
            let _ = resume.await;
        }
        if self.fail_first.swap(false, Ordering::SeqCst) {
            return Err(SearchError::Internal("injected".into()));
        }
        self.purged.lock().unwrap().push(module.to_owned());
        Ok(1)
    }
}

/// The Analytics-side cleanup port: counts the calls.
#[derive(Default)]
struct FakeDims {
    calls: AtomicUsize,
    fail: AtomicBool,
}

#[async_trait]
impl CrmDimensionsPurge for FakeDims {
    async fn purge_crm_dimensions(&self, _: &Ctx) -> Result<(), AnalyticsError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            return Err(AnalyticsError::Unavailable);
        }
        Ok(())
    }
}

fn handler(f: &Fx) -> (Arc<CrmPluginPurge>, Arc<FakeSearch>, Arc<FakeDims>) {
    let search = Arc::new(FakeSearch::default());
    *search.pool.lock().unwrap() = Some(f.test.admin().clone());
    let dims = Arc::new(FakeDims::default());
    (
        Arc::new(CrmPluginPurge::new(
            f.deps.clone(),
            search.clone(),
            dims.clone(),
        )),
        search,
        dims,
    )
}

async fn run(h: &CrmPluginPurge, f: &Fx) -> Result<(), PurgeFailure> {
    let cx = f.system_cx();
    h.purge(PurgeCtx {
        plugin: "crm",
        cx: &cx,
    })
    .await
}

async fn fence_set(f: &Fx) -> bool {
    sqlx::query_scalar("SELECT purging_since IS NOT NULL FROM crm.purge_fence")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn set_fence(f: &Fx) {
    sqlx::query("UPDATE crm.purge_fence SET purging_since = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
}

/// Every table of the schema except the fence and the migration history.
async fn data_tables(f: &Fx) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'crm' AND table_name NOT LIKE '\\_%' \
           AND table_name <> 'purge_fence' ORDER BY table_name",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

async fn rows(f: &Fx, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM crm.{table}"
    )))
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

async fn rows_left(f: &Fx) -> Vec<(String, i64)> {
    let mut left = Vec::new();
    for table in data_tables(f).await {
        let n = rows(f, &table).await;
        if n > 0 {
            left.push((table, n));
        }
    }
    left
}

fn by_ref(key: &str) -> SubjectIdentifiers {
    SubjectIdentifiers {
        emails: Vec::new(),
        person_refs: vec![key.to_owned()],
    }
}

/// Kestrel (C-1, D-1) with Jonas (P-1) and Maya (P-2); P-1 was erased first so the erasure
/// tables hold rows. Timeline items arrive through the consumers.
async fn seeded() -> Fx {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_member(1));
    fx.service
        .create_company(
            &cx,
            cmd(
                json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example",
                "domains": ["kestrel.example"], "deal": {}}),
            ),
        )
        .await
        .unwrap();
    for (name, email) in [
        ("Jonas Example", "jonas@kestrel-robotics.example"),
        ("Maya Example", "maya@kestrel-robotics.example"),
    ] {
        fx.service
            .add_contact(
                &cx,
                "C-1",
                cmd(json!({"person": {"full_name": name, "emails": [{"email": email}]}})),
            )
            .await
            .unwrap();
    }
    wrapt_crm::privacy(fx.deps.clone())
        .erase(&fx.system_cx(), &by_ref("P-1"), EraseMode::Delete)
        .await
        .unwrap();
    fx.run_jobs(true).await;
    fx
}

// ---- the handler ---------------------------------------------------------------------------

#[tokio::test]
async fn the_purge_deletes_every_row_clears_the_graph_and_purges_search_after_the_rows() {
    let f = seeded().await;
    assert!(rows(&f, "company").await > 0 && rows(&f, "person").await > 0);
    assert!(rows(&f, "erasure_key").await > 0);
    let (h, search, dims) = handler(&f);
    run(&h, &f).await.unwrap();

    assert_eq!(rows_left(&f).await, Vec::<(String, i64)>::new());
    assert!(fence_set(&f).await, "the fence stays set until an enable");
    let live: i64 = f
        .scalar("SELECT count(*) FROM graph.entity WHERE module IN ('crm', 'directory') AND state NOT IN ('purged', 'erased')")
        .await;
    assert_eq!(live, 0);
    let tombstones: i64 = f
        .scalar("SELECT count(*) FROM graph.entity WHERE module IN ('crm', 'directory') AND state = 'purged'")
        .await;
    assert!(tombstones >= 3, "C, D and P keep tombstones");
    // The CRM's deals, and (release R2) the Directory's documents of the people and companies the
    // CRM asserted: its provider indexes only records with the `crm` source.
    assert_eq!(
        *search.purged.lock().unwrap(),
        vec!["crm".to_owned(), "directory".to_owned()]
    );
    assert_eq!(
        search.rows_at_purge.lock().unwrap().last(),
        Some(&0),
        "search was purged after the rows went"
    );
    assert_eq!(
        dims.calls.load(Ordering::SeqCst),
        1,
        "the Analytics cleanup ran"
    );
    let outbox: i64 = f
        .scalar("SELECT count(*) FROM events.outbox WHERE module = 'crm' AND feed_seq IS NULL")
        .await;
    assert_eq!(outbox, 0);
}

#[tokio::test]
async fn the_purge_is_idempotent() {
    let f = seeded().await;
    let (h, _, _) = handler(&f);
    run(&h, &f).await.unwrap();
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

#[tokio::test]
async fn the_delete_order_names_every_table_of_the_schema() {
    let f = Fx::new().await;
    let mut listed: Vec<String> = DELETE_ORDER.iter().map(|t| (*t).to_owned()).collect();
    listed.sort();
    assert_eq!(listed, data_tables(&f).await);
}

#[tokio::test]
async fn a_failure_between_the_rows_and_search_keeps_the_erasure_keys_and_a_retry_finishes() {
    let f = seeded().await;
    let keys = rows(&f, "erasure_key").await;
    let erased = rows(&f, "erased_identifier").await;
    assert!(keys > 0 && erased > 0);
    let (h, search, _) = handler(&f);
    search.fail_first.store(true, Ordering::SeqCst);
    assert!(run(&h, &f).await.is_err());
    // The data rows are gone, the erasure keys are not: C15 stays operational.
    assert_eq!(rows(&f, "company").await, 0);
    assert_eq!(rows(&f, "person").await, 0);
    assert_eq!(rows(&f, "erasure_key").await, keys);
    assert_eq!(rows(&f, "erased_identifier").await, erased);
    // An erasure request arriving now succeeds (nothing matches any more), and a request for
    // a person erased before still finds its key.
    let report = wrapt_crm::privacy(f.deps.clone())
        .erase(&f.system_cx(), &by_ref("P-2"), EraseMode::Delete)
        .await
        .unwrap();
    assert!(report.subjects.is_empty(), "{report:?}");
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

#[tokio::test]
async fn a_failing_analytics_cleanup_fails_the_purge_before_any_row_is_deleted() {
    let f = seeded().await;
    let (h, search, dims) = handler(&f);
    dims.fail.store(true, Ordering::SeqCst);
    assert!(run(&h, &f).await.is_err());
    assert!(rows(&f, "company").await > 0, "nothing deleted yet");
    assert!(search.purged.lock().unwrap().is_empty());
    dims.fail.store(false, Ordering::SeqCst);
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

#[tokio::test]
async fn a_running_crm_job_fails_the_purge_and_queued_ones_are_cancelled() {
    let f = seeded().await;
    let cx = f.system_cx();
    let mut tx = wrapt_db::Tx::begin(&f.deps.db, wrapt_crm::SCHEMA, &cx)
        .await
        .unwrap();
    for kind in ["crm.complete_task", "crm.reconcile"] {
        f.jobs
            .enqueue(
                &mut tx,
                wrapt_jobs::JobDraft::new(
                    kind,
                    &json!({"task_id": uuid::Uuid::now_v7(), "task_key": "T-1"}),
                ),
            )
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    sqlx::query("UPDATE jobs.job SET state = 'running' WHERE kind = 'crm.complete_task'")
        .execute(f.test.admin())
        .await
        .unwrap();
    let (h, _, _) = handler(&f);
    assert!(run(&h, &f).await.is_err(), "a job runs: not yet");
    assert!(rows(&f, "company").await > 0, "no destructive step ran");
    let queued: i64 = f
        .scalar("SELECT count(*) FROM jobs.job WHERE kind = 'crm.reconcile' AND state IN ('available','retryable','scheduled')")
        .await;
    assert_eq!(queued, 0, "the queued job was cancelled");
    sqlx::query("UPDATE jobs.job SET state = 'completed' WHERE kind = 'crm.complete_task'")
        .execute(f.test.admin())
        .await
        .unwrap();
    run(&h, &f).await.unwrap();
}

#[tokio::test]
async fn a_writer_in_flight_holds_the_purge_back_until_it_ends() {
    let f = seeded().await;
    let (h, _, _) = handler(&f);
    // An in-flight writer holds the fence row shared (as every fenced write path does).
    let mut writer = f.test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM crm.purge_fence WHERE id FOR SHARE")
        .execute(&mut *writer)
        .await
        .unwrap();
    let cx = f.system_cx();
    let task = {
        let h = h.clone();
        tokio::spawn(async move {
            h.purge(PurgeCtx {
                plugin: "crm",
                cx: &cx,
            })
            .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert!(!task.is_finished(), "the purge waits for the writer");
    assert!(rows(&f, "company").await > 0);
    writer.commit().await.unwrap();
    task.await.unwrap().unwrap();
    assert!(rows_left(&f).await.is_empty());
}

// ---- the fence -----------------------------------------------------------------------------

#[tokio::test]
async fn a_set_fence_stops_writes_jobs_consumers_and_the_search_provider_and_clearing_it_resumes() {
    let f = seeded().await;
    let cx = f.cx(pii_member(1));
    let docs_before = {
        let provider = wrapt_crm::search_provider(f.deps.db.clone());
        let id: uuid::Uuid = f.scalar("SELECT id FROM crm.deal WHERE number = 1").await;
        (provider.documents(&f.system_cx(), id).await.unwrap(), id)
    };
    assert!(docs_before.0.is_some(), "a deal has documents");
    set_fence(&f).await;

    // A route write is refused and writes nothing.
    let before = rows(&f, "company").await;
    let refused = f
        .service
        .create_company(&cx, cmd(json!({"name": "Northwind Logistics"})))
        .await;
    assert!(
        matches!(refused, Err(CrmError::Disabled | CrmError::Unavailable)),
        "{refused:?}"
    );
    assert_eq!(rows(&f, "company").await, before);

    // A job writes nothing: the mirror's reconcile leaves the summaries alone.
    sqlx::query("DELETE FROM crm.company_summary")
        .execute(f.test.admin())
        .await
        .unwrap();
    f.run_job("crm.reconcile").await;
    assert_eq!(rows(&f, "company_summary").await, 0);

    // A consumer acknowledges and writes nothing.
    let items = rows(&f, "timeline_item").await;
    f.service
        .update_company(
            &f.cx(pii_member(1)),
            "C-1",
            cmd(json!({"name": "Kestrel Labs"})),
            None,
        )
        .await
        .ok();
    f.run_jobs(true).await;
    assert_eq!(rows(&f, "timeline_item").await, items);

    // The search provider reads nothing.
    let provider = wrapt_crm::search_provider(f.deps.db.clone());
    assert!(
        provider
            .documents(&f.system_cx(), docs_before.1)
            .await
            .unwrap()
            .is_none()
    );
    for kind in ["deal"] {
        assert!(
            provider
                .list_ids(&f.system_cx(), kind, None, 100)
                .await
                .unwrap()
                .is_empty()
        );
    }

    wrapt_crm::clear_purge_fence(&f.deps, &f.system_cx())
        .await
        .unwrap();
    f.run_job("crm.reconcile").await;
    assert!(rows(&f, "company_summary").await > 0, "resumed");
}

#[tokio::test]
async fn a_clear_for_an_enable_that_started_before_a_later_fence_leaves_it_set() {
    let f = Fx::new().await;
    // The fence is stamped with the database clock: an enable that began long ago does not
    // clear it, one that began after it was set does.
    let long_ago: wrapt_core::Timestamp = "2020-01-01T00:00:00Z".parse().unwrap();
    let later: wrapt_core::Timestamp = "2100-01-01T00:00:00Z".parse().unwrap();
    set_fence(&f).await;
    wrapt_crm::clear_purge_fence_before(&f.deps, &f.system_cx(), long_ago)
        .await
        .unwrap();
    assert!(
        fence_set(&f).await,
        "a fence set after the enable began stays"
    );
    wrapt_crm::clear_purge_fence_before(&f.deps, &f.system_cx(), later)
        .await
        .unwrap();
    assert!(!fence_set(&f).await);
}

// ---- privacy under the fence (erase during a purge, both orders) ---------------------------

#[tokio::test]
async fn an_erasure_runs_under_a_set_fence_and_the_purge_then_finishes() {
    let f = seeded().await;
    let (h, search, _) = handler(&f);
    search.fail_first.store(true, Ordering::SeqCst);
    assert!(run(&h, &f).await.is_err());
    assert!(fence_set(&f).await);
    // Order 1: the purge started (fence set), then the erasure arrives.
    let report = wrapt_crm::privacy(f.deps.clone())
        .erase(&f.system_cx(), &by_ref("P-2"), EraseMode::Delete)
        .await
        .unwrap();
    assert!(
        report.subjects.is_empty() || report.subjects == ["P-2"],
        "{report:?}"
    );
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

#[tokio::test]
async fn an_erasure_in_flight_when_the_purge_starts_completes_before_the_purge_deletes() {
    let f = seeded().await;
    let (h, _, _) = handler(&f);
    // Order 2: the erasure transaction holds its locks (it ignores the fence); the purge,
    // running meanwhile, neither deadlocks nor leaves rows. The purge's row-changing
    // transactions hold the merge/erasure lock shared, so they wait for the erasure;
    // `an_erasure_in_flight_holds_the_purge_back_until_it_commits` is the deterministic form.
    let privacy = wrapt_crm::privacy(f.deps.clone());
    let erase = {
        let (cx, privacy) = (f.system_cx(), privacy.clone());
        tokio::spawn(async move { privacy.erase(&cx, &by_ref("P-2"), EraseMode::Delete).await })
    };
    let purge = {
        let (h, cx) = (h.clone(), f.system_cx());
        tokio::spawn(async move {
            h.purge(PurgeCtx {
                plugin: "crm",
                cx: &cx,
            })
            .await
        })
    };
    let erased = erase.await.unwrap();
    assert!(erased.is_ok(), "{erased:?}");
    // The purge either finished or reported a retryable failure; a second run finishes it.
    let _ = purge.await.unwrap();
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

/// Waits (bounded) until a session of the test database waits for a lock of `locktype`
/// (`relation` names the table, or `None` for any). Sessions are matched by their database
/// (a `transactionid` wait has none in `pg_locks`), so other tests' databases do not count.
async fn lock_waited(f: &Fx, locktype: &str, relation: Option<&str>) -> bool {
    for _ in 0..200 {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
             WHERE l.locktype = $1 AND NOT l.granted AND a.datname = current_database() \
             AND ($2::text IS NULL OR l.relation = $2::regclass)",
        )
        .bind(locktype)
        .bind(relation)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
        if n > 0 {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    false
}

/// The Directory rows the CRM asserted: entities with `crm` among their sources, and the
/// assertions and attributes of source `crm`.
async fn directory_rows_of_crm(f: &Fx) -> i64 {
    let mut total = 0;
    for sql in [
        "SELECT count(*) FROM directory.person WHERE 'crm' = ANY(sources)",
        "SELECT count(*) FROM directory.organization WHERE 'crm' = ANY(sources)",
        "SELECT count(*) FROM directory.account WHERE 'crm' = ANY(sources)",
        "SELECT count(*) FROM directory.identifier_assertion WHERE source_plugin = 'crm'",
        "SELECT count(*) FROM directory.relation_assertion WHERE source_plugin = 'crm'",
        "SELECT count(*) FROM directory.attribute WHERE source_plugin = 'crm'",
    ] {
        let n: i64 = sqlx::query_scalar(sql)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
        total += n;
    }
    total
}

fn spawn_erase(f: &Fx) -> tokio::task::JoinHandle<Result<wrapt_crm_api::EraseReport, CrmError>> {
    let (cx, privacy) = (f.system_cx(), wrapt_crm::privacy(f.deps.clone()));
    tokio::spawn(async move { privacy.erase(&cx, &by_ref("P-2"), EraseMode::Delete).await })
}

fn spawn_purge(
    f: &Fx,
    h: &Arc<CrmPluginPurge>,
) -> tokio::task::JoinHandle<Result<(), PurgeFailure>> {
    let (h, cx) = (h.clone(), f.system_cx());
    tokio::spawn(async move {
        h.purge(PurgeCtx {
            plugin: "crm",
            cx: &cx,
        })
        .await
    })
}

/// The deterministic form of the test above: the erasure is held at its first write, and the
/// purge must not delete anything until the erasure commits.
#[tokio::test]
async fn an_erasure_in_flight_holds_the_purge_back_until_it_commits() {
    let f = seeded().await;
    let (h, _, _) = handler(&f);
    let before = rows_left(&f).await;
    let dir_before = directory_rows_of_crm(&f).await;
    assert!(!before.is_empty());
    assert!(dir_before > 0, "the fixture mirrors into the Directory");
    // Hold the erasure at its first write (the `erased_identifier` insert), after it took the
    // merge/erasure lock and read everything.
    let mut gate = f.test.admin().begin().await.unwrap();
    sqlx::query("LOCK TABLE crm.erased_identifier IN SHARE MODE")
        .execute(&mut *gate)
        .await
        .unwrap();
    let erase = spawn_erase(&f);
    assert!(
        lock_waited(&f, "relation", Some("crm.erased_identifier")).await,
        "the erasure reaches its first write"
    );
    let purge = spawn_purge(&f, &h);
    assert!(
        lock_waited(&f, "advisory", None).await,
        "the purge's first row-changing transaction waits for the erasure"
    );
    assert!(!purge.is_finished());
    assert_eq!(
        rows_left(&f).await,
        before,
        "nothing is deleted while the erasure is in flight"
    );
    assert_eq!(directory_rows_of_crm(&f).await, dir_before);
    gate.commit().await.unwrap();
    let report = erase.await.unwrap().expect("the erasure succeeds");
    assert_eq!(report.subjects, ["P-2"], "{report:?}");
    purge.await.unwrap().expect("the purge succeeds");
    assert!(rows_left(&f).await.is_empty());
    assert_eq!(directory_rows_of_crm(&f).await, 0);
}

/// An erasure that arrives while a purge batch runs waits for that batch only, then runs
/// before the next one; nothing of the CRM outlives the purge.
#[tokio::test]
async fn an_erasure_that_arrives_mid_purge_waits_for_the_current_batch_and_completes() {
    let f = seeded().await;
    let (h, _, _) = handler(&f);
    // The first table of the delete order that has rows and that the erasure never touches.
    let mut table = None;
    for t in DELETE_ORDER {
        if rows(&f, t).await > 0 {
            table = Some(*t);
            break;
        }
    }
    let table = table.expect("the fixture has rows");
    assert_eq!(table, "deal_stage_entry", "the premise of the test");
    let mut stall = f.test.admin().begin().await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT 1 FROM crm.{table} LIMIT 1 FOR UPDATE"
    )))
    .execute(&mut *stall)
    .await
    .unwrap();
    let purge = spawn_purge(&f, &h);
    assert!(
        lock_waited(&f, "transactionid", None).await,
        "the purge is blocked inside its delete batch"
    );
    let erase = spawn_erase(&f);
    assert!(
        lock_waited(&f, "advisory", None).await,
        "the erasure waits for the batch in flight"
    );
    assert!(!erase.is_finished());
    stall.commit().await.unwrap();
    let report = erase.await.unwrap().expect("the erasure succeeds");
    assert_eq!(report.subjects, ["P-2"], "{report:?}");
    purge.await.unwrap().expect("the purge succeeds");
    assert!(rows_left(&f).await.is_empty());
    assert_eq!(directory_rows_of_crm(&f).await, 0);
}

#[tokio::test]
async fn retention_trash_purge_runs_under_the_fence() {
    let f = seeded().await;
    // A company in the trash for more than 30 days is purged by the sweeper's `crm.trash` rule.
    f.service
        .delete_company(&f.cx(pii_member(1)), "C-1", None)
        .await
        .unwrap();
    f.clock.set("2099-01-01T00:00:00Z".parse().unwrap());
    set_fence(&f).await;
    f.sweep_trash(wrapt_privacy_api::LegalHolds::empty()).await;
    assert_eq!(
        rows(&f, "company").await,
        0,
        "the retention job is exempt from the fence"
    );
}

// ---- review findings -------------------------------------------------------

#[tokio::test]
async fn merged_companies_people_and_deals_do_not_stop_the_purge() {
    let f = seeded().await;
    let cx = f.cx(pii_member(1));
    for name in ["Heron Freight", "Osprey Logistics"] {
        f.service
            .create_company(&cx, cmd(json!({"name": name, "deal": {}})))
            .await
            .unwrap();
    }
    // A merged deal points at a surviving deal; a merged company and a merged person likewise.
    sqlx::query(
        "UPDATE crm.deal SET status = 'merged', closed_at = NULL, \
         merged_into_id = (SELECT id FROM crm.deal WHERE number = 1) WHERE number = 2",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE crm.company SET status = 'merged', \
         merged_into_id = (SELECT id FROM crm.company WHERE number = 1) WHERE number = 3",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE crm.person SET status = 'merged', \
         merged_into_id = (SELECT id FROM crm.person WHERE number = 1) WHERE number = 2",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    let merged_deals: i64 = f
        .scalar("SELECT count(*) FROM crm.deal WHERE merged_into_id IS NOT NULL")
        .await;
    assert_eq!(merged_deals, 1, "the fixture holds a merged deal");
    let (h, _, _) = handler(&f);
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

/// An erasure that holds the merge/erasure lock (it read the key and may still
/// insert an `erased_identifier`) must finish before the final purge transaction deletes the two
/// erasure tables, so no such row outlives the purge. The purge is paused in the Directory
/// cleanup that precedes the final transaction, so every earlier transaction has committed and
/// the erasure takes the lock without contention; the only wait left to observe is the final
/// transaction's own.
#[tokio::test]
async fn the_final_purge_transaction_waits_for_an_erasure_holding_the_erasure_lock() {
    const MERGE_ERASURE_LOCK: i64 = 0x4352_4d5f_4d45_5247;
    let f = seeded().await;
    let (h, search, _) = handler(&f);
    let (reached_tx, reached_rx) = tokio::sync::oneshot::channel();
    let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
    *search.pause.lock().unwrap() = Some((reached_tx, resume_rx));
    let purge = {
        let (h, cx) = (h.clone(), f.system_cx());
        tokio::spawn(async move {
            h.purge(PurgeCtx {
                plugin: "crm",
                cx: &cx,
            })
            .await
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), reached_rx)
        .await
        .expect("the purge reaches the Directory cleanup")
        .unwrap();
    let left: Vec<String> = rows_left(&f).await.into_iter().map(|(t, _)| t).collect();
    assert!(
        left.iter()
            .all(|t| t == "erased_identifier" || t == "erasure_key"),
        "only the erasure tables remain before the final transaction: {left:?}"
    );
    // An erasure in flight: it holds the lock exclusively and has read the key.
    let mut erasing = f.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(MERGE_ERASURE_LOCK)
        .execute(&mut *erasing)
        .await
        .unwrap();
    resume_tx.send(()).unwrap();
    // The purge reaches its final transaction and blocks on the lock (an advisory lock wait).
    assert!(
        lock_waited(&f, "advisory", None).await,
        "the final purge transaction must wait for the erasure lock"
    );
    assert!(!purge.is_finished(), "the purge is still waiting");
    // The erasure finishes: it tombstones an identifier and commits, releasing the lock.
    sqlx::query(
        "INSERT INTO crm.erased_identifier (key_hash, erased_at) VALUES ('\\x01'::bytea, now())",
    )
    .execute(&mut *erasing)
    .await
    .unwrap();
    erasing.commit().await.unwrap();
    purge.await.unwrap().unwrap();
    assert!(
        rows_left(&f).await.is_empty(),
        "no erased_identifier outlives the purge"
    );
}

#[tokio::test]
async fn a_second_purge_attempt_restamps_the_fence_and_a_stale_enable_cannot_clear_it() {
    let f = Fx::new().await;
    let (h, _search, _dims) = handler(&f);
    let stamp = || async {
        let t: wrapt_core::Timestamp =
            sqlx::query_scalar("SELECT purging_since FROM crm.purge_fence")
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
    wrapt_crm::clear_purge_fence_before(&f.deps, &f.system_cx(), between)
        .await
        .unwrap();
    assert!(
        fence_set(&f).await,
        "a stale enable leaves the restamped fence set"
    );
    let after =
        wrapt_core::Timestamp::from_jiff(t2.as_jiff() + jiff::SignedDuration::from_millis(1));
    wrapt_crm::clear_purge_fence_before(&f.deps, &f.system_cx(), after)
        .await
        .unwrap();
    assert!(
        !fence_set(&f).await,
        "an enable that started after it clears it"
    );
}
