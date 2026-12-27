//! Tasks as a removable plugin (PL7, ADR-0115): the purge fence and the purge handler
//! (`TasksPluginPurge`). Fictional data only. Mirrors the Meetings tests of PL5.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_files_api::{AttachmentAction, Owner, PolicyDenial};
use wrapt_jobs::{Generation, JobDraft, Jobs, LateJobs};
use wrapt_plugins_api::{PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_search_api::{SearchError, SearchRequest, SearchResults, SearchService};
use wrapt_tasks::{LateAttachments, TasksPluginPurge};
use wrapt_tasks_api::TasksError;

use super::support::github::G;
use super::support::{Fx, create, member};

#[derive(Default)]
struct FakeSearch {
    purged: Mutex<Vec<String>>,
    /// The pool to look at the Tasks rows with, and how many tasks each purge call saw.
    pool: Mutex<Option<sqlx::PgPool>>,
    tasks_at_purge: Mutex<Vec<i64>>,
    /// Makes the next purge call fail (a search store failure, after the rows are gone).
    fail: Mutex<bool>,
}

#[async_trait]
impl SearchService for FakeSearch {
    async fn query(&self, _: &Ctx, _: SearchRequest) -> Result<SearchResults, SearchError> {
        Err(SearchError::Internal(String::new()))
    }

    async fn purge_module(&self, _: &Ctx, module: &str) -> Result<u64, SearchError> {
        let pool = self.pool.lock().unwrap().clone();
        if let Some(pool) = pool {
            let n: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.task")
                .fetch_one(&pool)
                .await
                .unwrap();
            self.tasks_at_purge.lock().unwrap().push(n);
        }
        if std::mem::take(&mut *self.fail.lock().unwrap()) {
            return Err(SearchError::Internal("the search store is down".into()));
        }
        self.purged.lock().unwrap().push(module.to_owned());
        Ok(1)
    }
}

/// A handler over the fixture and a real `Jobs` it can cancel in (kept alive by the caller).
fn handler(f: &Fx) -> (Arc<TasksPluginPurge>, Arc<FakeSearch>, Jobs) {
    let search = Arc::new(FakeSearch::default());
    *search.pool.lock().unwrap() = Some(f.test.admin().clone());
    let mut builder = Jobs::builder(f.clock.clone());
    for (spec, handler) in [
        wrapt_tasks::suggestions_job(f.deps.clone()),
        wrapt_tasks::due_job(f.deps.clone()),
        wrapt_tasks::housekeeping_job(f.deps.clone()),
        wrapt_tasks::project_backfill_job(&f.deps),
    ] {
        builder = builder.job_kind(spec, handler);
    }
    let jobs = builder.build().unwrap();
    let late = LateJobs::new();
    late.bind(&jobs);
    (
        Arc::new(TasksPluginPurge::new(f.deps.clone(), search.clone(), late)),
        search,
        jobs,
    )
}

async fn run(h: &TasksPluginPurge, f: &Fx) -> Result<(), PurgeFailure> {
    let cx = Ctx::system("tasks.tests.purge", f.clock.clone());
    h.purge(PurgeCtx {
        plugin: "tasks",
        cx: &cx,
    })
    .await
}

async fn fence_set(f: &Fx) -> bool {
    sqlx::query_scalar("SELECT purging_since IS NOT NULL FROM tasks.purge_fence")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn set_fence(f: &Fx) {
    sqlx::query("UPDATE tasks.purge_fence SET purging_since = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
}

/// Every table of the schema except the fence and the migration history.
async fn data_tables(f: &Fx) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'tasks' AND table_type = 'BASE TABLE' \
           AND table_name NOT LIKE '\\_%' AND table_name <> 'purge_fence' ORDER BY table_name",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

async fn rows_left(f: &Fx) -> Vec<(String, i64)> {
    let mut left = Vec::new();
    for table in data_tables(f).await {
        let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM tasks.\"{table}\""
        )))
        .fetch_one(f.test.admin())
        .await
        .unwrap();
        if n > 0 {
            left.push((table, n));
        }
    }
    left
}

/// Two tasks, so several tables hold rows (the seeded catalog is Tasks data too).
async fn seeded(f: &Fx) -> (wrapt_tasks_api::Task, wrapt_tasks_api::Task) {
    let a = f
        .service
        .create(&f.cx(member(1)), create("Quarterly planning review"))
        .await
        .unwrap();
    let b = f
        .service
        .create(&f.cx(member(1)), create("Ship the changelog"))
        .await
        .unwrap();
    (a, b)
}

// ---- the fence --------------------------------------------------------------------------------

#[tokio::test]
async fn a_set_fence_refuses_service_writes_and_clearing_it_resumes_them() {
    let f = Fx::new().await;
    let (a, _) = seeded(&f).await;
    set_fence(&f).await;
    let before = f.count().await;
    let made = f
        .service
        .create(&f.cx(member(1)), create("Written during a purge"))
        .await;
    assert_eq!(made.unwrap_err(), TasksError::Unavailable);
    assert_eq!(f.count().await, before, "nothing was written");
    let renamed = f
        .service
        .update(
            &f.cx(member(1)),
            &a.key,
            serde_json::from_value(serde_json::json!({"title": "Renamed during a purge"})).unwrap(),
            Some(a.version),
        )
        .await;
    assert_eq!(renamed.unwrap_err(), TasksError::Unavailable);
    wrapt_tasks::clear_purge_fence(&f.deps, &Ctx::system("tasks.tests", f.clock.clone()))
        .await
        .unwrap();
    assert!(!fence_set(&f).await);
    f.service
        .create(&f.cx(member(1)), create("Written after the enable"))
        .await
        .unwrap();
    assert_eq!(f.count().await, before + 1, "the work resumes");
}

#[tokio::test]
async fn clearing_the_fence_before_a_time_keeps_a_later_purge() {
    let f = Fx::new().await;
    set_fence(&f).await;
    let cx = Ctx::system("tasks.tests", f.clock.clone());
    let earlier = "2020-01-01T00:00:00Z".parse().unwrap();
    wrapt_tasks::clear_purge_fence_before(&f.deps, &cx, earlier)
        .await
        .unwrap();
    assert!(
        fence_set(&f).await,
        "a fence set after the enable began stays"
    );
    let later = "2999-01-01T00:00:00Z".parse().unwrap();
    wrapt_tasks::clear_purge_fence_before(&f.deps, &cx, later)
        .await
        .unwrap();
    assert!(!fence_set(&f).await);
}

#[tokio::test]
async fn a_set_fence_refuses_an_attachment_upload() {
    let f = Fx::new().await;
    let (a, _) = seeded(&f).await;
    let late = LateAttachments::new();
    late.set(f.deps.clone());
    let policy = wrapt_tasks::attachment_policy(late);
    let owner = Owner {
        id: a.id.as_uuid(),
        reference: a.key.parse().unwrap(),
        module: "tasks".into(),
        visibility: wrapt_authz::Visibility::Org,
        acl_principals: a.principals.clone(),
        data_class: None,
    };
    assert_eq!(
        policy
            .authorize(&f.cx(member(1)), &owner, AttachmentAction::Read)
            .await,
        Ok(())
    );
    set_fence(&f).await;
    assert_eq!(
        policy
            .authorize(&f.cx(member(1)), &owner, AttachmentAction::Read)
            .await,
        Err(PolicyDenial::Forbidden),
        "an upload that overlaps a purge is refused"
    );
}

#[tokio::test]
async fn the_search_provider_reads_nothing_while_the_fence_is_set() {
    let f = Fx::new().await;
    let (a, _) = seeded(&f).await;
    let provider = wrapt_tasks::search_provider(f.test.db().clone());
    let cx = Ctx::system("tasks.tests.search", f.clock.clone());
    let before = provider.documents(&cx, a.id.as_uuid()).await.unwrap();
    assert!(before.is_some(), "a live task has documents");
    assert!(
        !provider
            .list_ids(&cx, "task", None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    set_fence(&f).await;
    let during = provider.documents(&cx, a.id.as_uuid()).await.unwrap();
    assert!(during.is_none(), "a delayed index operation finds nothing");
    assert!(
        provider
            .list_ids(&cx, "task", None, 10)
            .await
            .unwrap()
            .is_empty(),
        "a reindex lists nothing"
    );
}

#[tokio::test]
async fn an_indexer_that_runs_after_a_purge_leaves_no_document() {
    let f = Fx::new().await;
    let (a, _) = seeded(&f).await;
    let (h, _search, _jobs) = handler(&f);
    run(&h, &f).await.unwrap();
    let provider = wrapt_tasks::search_provider(f.test.db().clone());
    let cx = Ctx::system("tasks.tests.search", f.clock.clone());
    assert!(
        provider
            .documents(&cx, a.id.as_uuid())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        provider
            .list_ids(&cx, "task", None, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_github_link_paused_in_its_provider_call_writes_nothing_after_the_purge() {
    let g = G::new().await;
    let f = &g.fx;
    let t = g.task("Add widget").await;
    f.github.set(
        "acme-example/app",
        418,
        G::item(
            "pr_opened",
            &[],
            &serde_json::json!({"title": "Add widget"}),
        ),
    );
    let (h, _search, _jobs) = handler(f);
    let outcome: Arc<Mutex<Option<Result<(), PurgeFailure>>>> = Arc::default();
    {
        let (h, outcome, clock) = (h.clone(), outcome.clone(), f.clock.clone());
        f.github.pause_next_read(Box::new(move || {
            Box::pin(async move {
                let cx = Ctx::system("tasks.tests.purge", clock);
                let r = h
                    .purge(PurgeCtx {
                        plugin: "tasks",
                        cx: &cx,
                    })
                    .await;
                *outcome.lock().unwrap() = Some(r);
            })
        }));
    }
    let linked = f
        .service
        .link_pull_request(
            &f.cx(member(1)),
            &t.key,
            wrapt_tasks_api::LinkPullRequest {
                repository: "acme-example/app".into(),
                number: 418,
                closing: None,
                source: wrapt_tasks_api::LinkOrigin::Api,
            },
            None,
        )
        .await;
    outcome
        .lock()
        .unwrap()
        .take()
        .expect("the purge ran inside the provider call")
        .unwrap();
    assert_eq!(linked.unwrap_err(), TasksError::Unavailable);
    let remaining = rows_left(f).await;
    assert!(remaining.is_empty(), "the resumed link wrote {remaining:?}");
    let outbox: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.outbox WHERE type LIKE 'tasks.%' AND published_at IS NULL",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(outbox, 0, "no event was emitted after the purge");
}

// ---- the purge handler ---------------------------------------------------------------------------

#[tokio::test]
async fn the_purge_deletes_every_row_and_leaves_graph_tombstones() {
    let f = Fx::new().await;
    let (a, _) = seeded(&f).await;
    let (h, search, _jobs) = handler(&f);
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty(), "{:?}", rows_left(&f).await);
    assert!(
        fence_set(&f).await,
        "the fence stays until the plugin is enabled"
    );
    let tombstone: (String, String) =
        sqlx::query_as("SELECT state, title FROM graph.entity WHERE id = $1")
            .bind(a.id.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(tombstone, ("purged".to_owned(), String::new()));
    assert_eq!(search.purged.lock().unwrap().as_slice(), ["tasks"]);
    assert_eq!(
        f.files.purges(),
        vec!["tasks/task/".to_owned(), "tasks/task/".to_owned()],
        "the attachments are purged before and after the rows"
    );
}

#[tokio::test]
async fn the_purge_is_idempotent() {
    let f = Fx::new().await;
    seeded(&f).await;
    let (h, _search, _jobs) = handler(&f);
    run(&h, &f).await.unwrap();
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

#[tokio::test]
async fn an_object_store_failure_fails_the_purge_and_a_second_call_resumes() {
    let f = Fx::new().await;
    seeded(&f).await;
    let (h, search, _jobs) = handler(&f);
    f.files.fail_purges(1);
    let first = run(&h, &f).await;
    assert_eq!(
        first,
        Err(PurgeFailure("a store did not answer".to_owned()))
    );
    assert!(fence_set(&f).await, "the fence was set before the failure");
    assert!(search.purged.lock().unwrap().is_empty(), "search is last");
    assert!(f.count().await > 0, "no row was deleted before the files");
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
    assert_eq!(search.purged.lock().unwrap().as_slice(), ["tasks"]);
}

#[tokio::test]
async fn files_that_remain_or_are_held_keep_the_purge_failing_until_they_are_gone() {
    let f = Fx::new().await;
    seeded(&f).await;
    let (h, _search, _jobs) = handler(&f);
    f.files.set_purge_progress(2, 0);
    assert_eq!(
        run(&h, &f).await,
        Err(PurgeFailure("files are still being deleted".to_owned()))
    );
    f.files.set_purge_progress(0, 1);
    assert_eq!(
        run(&h, &f).await,
        Err(PurgeFailure("files under legal hold remain".to_owned()))
    );
    f.files.set_purge_progress(0, 0);
    run(&h, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

#[tokio::test]
async fn queued_tasks_jobs_are_cancelled() {
    let f = Fx::new().await;
    seeded(&f).await;
    let (h, _search, jobs) = handler(&f);
    let cx = Ctx::system("tasks.tests.jobs", f.clock.clone());
    jobs.sync(f.test.db(), &cx, Generation(1)).await.unwrap();
    let mut tx = f.tx().await;
    jobs.enqueue(&mut tx, JobDraft::new("tasks.due", &serde_json::json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let live = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'tasks.%' \
             AND state IN ('available', 'retryable')",
        )
        .fetch_one(f.test.admin())
        .await
        .unwrap()
    };
    assert_eq!(live().await, 1);
    run(&h, &f).await.unwrap();
    assert_eq!(live().await, 0);
}

#[tokio::test]
async fn the_purge_drops_unpublished_tasks_outbox_rows() {
    let f = Fx::new().await;
    seeded(&f).await;
    let count = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM events.outbox WHERE type LIKE 'tasks.%' AND published_at IS NULL",
        )
        .fetch_one(f.test.admin())
        .await
        .unwrap()
    };
    assert!(count().await > 0);
    let (h, _search, _jobs) = handler(&f);
    run(&h, &f).await.unwrap();
    assert_eq!(count().await, 0);
}

#[tokio::test]
async fn the_search_documents_are_purged_after_the_tasks_rows_are_gone() {
    let f = Fx::new().await;
    seeded(&f).await;
    let (h, search, _jobs) = handler(&f);
    run(&h, &f).await.unwrap();
    let seen = search.tasks_at_purge.lock().unwrap().clone();
    assert!(!seen.is_empty(), "search was purged");
    assert_eq!(
        seen.last(),
        Some(&0),
        "the last purge ran after the rows went: {seen:?}"
    );
}

#[tokio::test]
async fn the_delete_order_names_every_table_of_the_schema() {
    let f = Fx::new().await;
    let mut listed: Vec<String> = wrapt_tasks::PURGE_DELETE_ORDER
        .iter()
        .map(|t| (*t).to_owned())
        .collect();
    listed.sort();
    let mut tables = data_tables(&f).await;
    tables.sort();
    assert_eq!(
        listed, tables,
        "PURGE_DELETE_ORDER must name every table except purge_fence"
    );
}

// ---- privacy keeps working while a purge failed ------------------------------------------------------

#[tokio::test]
async fn expiry_and_erasure_still_run_while_the_fence_is_set() {
    use wrapt_privacy_api::{
        EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
    };
    let f = Fx::new().await;
    let (a, _) = seeded(&f).await;
    f.service
        .delete(&f.cx(member(1)), &a.key, None)
        .await
        .unwrap();
    sqlx::query("UPDATE tasks.task SET deleted_at = now() - interval '400 days' WHERE id = $1")
        .bind(a.id.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    set_fence(&f).await;
    let report = super::support::jobs::expire(&f, LegalHolds::default()).await;
    assert!(
        report.entries.iter().any(|e| e.deleted > 0),
        "the sweeper purged the trash: {report:?}"
    );
    let mut subject = SubjectIdentifiers::new(SubjectKind::Staff);
    subject.user_ids = vec![super::support::user(1).as_uuid()];
    let cx = PrivacyCtx::system("tasks", f.clock.clone(), LegalHolds::default(), None);
    wrapt_tasks::TasksPrivacy::new(f.deps.clone())
        .erase(&cx, &subject.normalized(), EraseMode::Pseudonymize)
        .await
        .unwrap();
}

// ---- structure: every write goes through the fence ---------------------------------------------------

/// Every `Tx::begin(` and `retry_tx(` in the module's sources, outside the fence itself, is either
/// followed by a fence call in the same function or annotated `// fence-ok: <why>` (a read, or a
/// privacy transaction that marks itself exempt). A write path that bypassed the fence shows up.
#[test]
fn every_pool_transaction_in_the_module_passes_through_the_fence_or_says_why_not() {
    fn files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut all = Vec::new();
    files(&root, &mut all);
    let mut bad = Vec::new();
    for path in all {
        let name = path
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        if name == "fence.rs" {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let tests_from = lines
            .iter()
            .position(|l| l.trim() == "#[cfg(test)]")
            .unwrap_or(lines.len());
        for (i, line) in lines.iter().enumerate().take(tests_from) {
            let code = line.split("//").next().unwrap_or("");
            let begins = code.contains("Tx::begin(")
                || code.contains("Tx::begin_with(")
                || code.contains("retry_tx(")
                || code.contains("retry_tx_with(");
            if !begins || code.trim_start().starts_with("use ") || code.contains("fn ") {
                continue;
            }
            let before = lines[i.saturating_sub(4)..=i].join("\n");
            let after = lines[i..lines.len().min(i + 14)].join("\n");
            if before.contains("fence-ok:") || after.contains("fence::") {
                continue;
            }
            bad.push(format!("{name}:{}", i + 1));
        }
    }
    assert!(
        bad.is_empty(),
        "these transactions neither pass through the fence nor say why not: {bad:#?}"
    );
}

// ---- review findings 3 and 4 ---------------------------------------------------------------------------

#[tokio::test]
async fn a_failed_purge_still_expires_the_tool_request_ledger() {
    let f = Fx::new().await;
    seeded(&f).await;
    let (h, _search, _jobs) = handler(&f);
    f.files.fail_purges(1);
    assert!(run(&h, &f).await.is_err());
    assert!(fence_set(&f).await, "the plugin is in maintenance");
    let insert = |key: &'static str| {
        let created = f.clock.now();
        let pool = f.test.admin().clone();
        async move {
            sqlx::query(
                "INSERT INTO tasks.tool_request (actor_key, idempotency_key, tool, request_hash, result, created_at) \
                 VALUES ('agent:fictional', $1, 'tasks.create', 'h', '{}'::jsonb, $2)",
            )
            .bind(key)
            .bind(created)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    insert("old").await;
    f.clock.advance(jiff::SignedDuration::from_hours(25));
    insert("fresh").await;
    super::support::jobs::run_report(&f, "tasks.housekeeping").await;
    let keys: Vec<String> = sqlx::query_scalar("SELECT idempotency_key FROM tasks.tool_request")
        .fetch_all(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        keys,
        ["fresh"],
        "the 24-hour ledger expires while the fence is set"
    );
}

#[tokio::test]
async fn enabling_after_a_purge_that_failed_after_its_rows_restores_the_default_catalog() {
    let f = Fx::new().await;
    seeded(&f).await;
    let (h, search, _jobs) = handler(&f);
    *search.fail.lock().unwrap() = true;
    assert!(run(&h, &f).await.is_err(), "search fails after the rows");
    assert!(
        rows_left(&f).await.is_empty(),
        "the rows and the catalog are gone"
    );
    assert!(fence_set(&f).await);
    let cx = Ctx::system("tasks.tests.enable", f.clock.clone());
    let later = "2999-01-01T00:00:00Z".parse().unwrap();
    wrapt_tasks::clear_purge_fence_before(&f.deps, &cx, later)
        .await
        .unwrap();
    assert!(!fence_set(&f).await);
    f.service
        .create(&f.cx(member(1)), create("A task after the failed purge"))
        .await
        .expect("the default project has its types again");
}

#[tokio::test]
async fn a_second_purge_attempt_restamps_the_fence_and_a_stale_enable_cannot_clear_it() {
    let f = Fx::new().await;
    let (h, _search, _jobs) = handler(&f);
    let stamp = || async {
        let t: wrapt_core::Timestamp =
            sqlx::query_scalar("SELECT purging_since FROM tasks.purge_fence")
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
    wrapt_tasks::clear_purge_fence_before(
        &f.deps,
        &Ctx::system("tasks.tests", f.clock.clone()),
        between,
    )
    .await
    .unwrap();
    assert!(
        fence_set(&f).await,
        "a stale enable leaves the restamped fence set"
    );
    let after =
        wrapt_core::Timestamp::from_jiff(t2.as_jiff() + jiff::SignedDuration::from_millis(1));
    wrapt_tasks::clear_purge_fence_before(
        &f.deps,
        &Ctx::system("tasks.tests", f.clock.clone()),
        after,
    )
    .await
    .unwrap();
    assert!(
        !fence_set(&f).await,
        "an enable that started after it clears it"
    );
}
