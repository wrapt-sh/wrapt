//! Campaigns as a removable plugin (PL7, ADR-0115, plan T1/T3): the purge fence, the purge handler
//! (`CampaignsPluginPurge`), the Tasks obligations the purge settles before it deletes, and the
//! privacy transactions that stay exempt. Fictional data only. Mirrors the Tasks and Product tests.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::json;
use wrapt_campaigns::{CampaignsPluginPurge, TasksState};
use wrapt_campaigns_api::{
    Campaign, CampaignsError, LifecycleCommand as C, OpenTasks, StopCampaign, StopReason,
};
use wrapt_core::Ctx;
use wrapt_jobs::JobDraft;
use wrapt_plugins_api::{ModuleProbe, Optional, PluginPurge, PurgeCtx, PurgeFailure};
use wrapt_search_api::{SearchError, SearchRequest, SearchResults, SearchService};

use crate::support::{Fx, cmd, create, member, patch};

// ---- fixtures -----------------------------------------------------------------------------------

#[derive(Default)]
struct FakeSearch {
    purged: Mutex<Vec<String>>,
    /// The pool to look at the Campaigns rows with, and how many campaigns each purge call saw.
    pool: Mutex<Option<sqlx::PgPool>>,
    campaigns_at_purge: Mutex<Vec<i64>>,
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
            let n: i64 = sqlx::query_scalar("SELECT count(*) FROM campaigns.campaign")
                .fetch_one(&pool)
                .await
                .unwrap();
            self.campaigns_at_purge.lock().unwrap().push(n);
        }
        if std::mem::take(&mut *self.fail.lock().unwrap()) {
            return Err(SearchError::Internal("the search store is down".into()));
        }
        self.purged.lock().unwrap().push(module.to_owned());
        Ok(1)
    }
}

/// Whether the Tasks plugin is enabled (a probe) and whether it is purged (the purge's input).
#[derive(Default)]
struct TasksToggle {
    off: AtomicBool,
    purged: AtomicBool,
}

impl ModuleProbe for TasksToggle {
    fn enabled(&self, _: &str) -> bool {
        !self.off.load(Ordering::SeqCst)
    }
}

impl TasksState for TasksToggle {
    fn purged(&self) -> bool {
        self.purged.load(Ordering::SeqCst)
    }
}

struct Handler {
    purge: Arc<CampaignsPluginPurge>,
    search: Arc<FakeSearch>,
    tasks: Arc<TasksToggle>,
    jobs: wrapt_jobs::Jobs,
}

/// A handler over the fixture and a toggle for Tasks (enabled until told otherwise).
fn handler(f: &Fx) -> Handler {
    let search = Arc::new(FakeSearch::default());
    *search.pool.lock().unwrap() = Some(f.test.admin().clone());
    let tasks = Arc::new(TasksToggle::default());
    let mut deps = f.deps.clone();
    deps.tasks = Optional::bound("tasks", tasks.clone(), f.tasks.clone());
    Handler {
        purge: Arc::new(CampaignsPluginPurge::new(
            deps,
            search.clone(),
            f.deps.jobs.clone(),
            tasks.clone(),
        )),
        search,
        tasks,
        jobs: f.jobs.clone(),
    }
}

async fn run(h: &CampaignsPluginPurge, f: &Fx) -> Result<(), PurgeFailure> {
    let cx = Ctx::system("campaigns.tests.purge", f.clock.clone());
    h.purge(PurgeCtx {
        plugin: "campaigns",
        cx: &cx,
    })
    .await
}

async fn fence_set(f: &Fx) -> bool {
    sqlx::query_scalar("SELECT purging_since IS NOT NULL FROM campaigns.purge_fence")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn set_fence(f: &Fx) {
    sqlx::query("UPDATE campaigns.purge_fence SET purging_since = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
}

/// Every table of the schema except the fence and the migration history.
async fn data_tables(f: &Fx) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'campaigns' AND table_type = 'BASE TABLE' \
           AND table_name NOT LIKE '\\_%' AND table_name <> 'purge_fence' ORDER BY table_name",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

/// The tables that hold rows. The eleven built-in templates are configuration that the migration
/// seeds, not data (like the settings), so they stay.
async fn rows_left(f: &Fx) -> Vec<(String, i64)> {
    let mut left = Vec::new();
    for table in data_tables(f).await {
        let filter = if table == "template" {
            " WHERE NOT built_in"
        } else {
            ""
        };
        let n: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM campaigns.\"{table}\"{filter}"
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

async fn total_rows(f: &Fx) -> i64 {
    let mut n = 0;
    for table in data_tables(f).await {
        n += sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM campaigns.\"{table}\""
        )))
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    }
    n
}

fn usd(date: &str, minor: i64) -> wrapt_campaigns_api::NewSpend {
    cmd(
        json!({"date": date, "amount": {"amount_minor": minor, "currency": "USD"},
        "channel": "LinkedIn", "note": "Sponsored posts"}),
    )
}

/// A live campaign with a goal, a link, spend, a task, a partner with feedback and a lead, so
/// that most tables hold rows.
async fn seeded(f: &Fx) -> Campaign {
    let owner = member(1);
    let cx = f.cx(owner.clone());
    f.people.person("P-1", "Maya Fictional");
    f.keys.person("P-1");
    f.keys.person("P-7");
    let c = f.live(&owner, "Quarterly webinar").await;
    f.service
        .add_spend(&cx, &c.key, usd("2026-11-02", 120_000))
        .await
        .unwrap();
    f.service
        .add_link(
            &cx,
            &c.key,
            cmd(json!({"destination_url": "https://www.example.com/webinar",
                "utm_source": "linkedin", "utm_medium": "social"})),
        )
        .await
        .unwrap();
    f.service
        .add_task(
            &cx,
            &c.key,
            cmd(json!({"title": "Write the reminder emails"})),
        )
        .await
        .unwrap();
    let partner = f
        .partners
        .create_partner(
            &cx,
            &c.key,
            cmd(json!({"person_key": "P-1", "outlet": "Fictional Blog"})),
        )
        .await
        .unwrap();
    f.partners
        .add_feedback(
            &cx,
            &c.key,
            partner.id,
            cmd(json!({"quote": "The importer saved us a day.", "source": "Call"})),
        )
        .await
        .unwrap();
    f.service
        .add_lead(
            &cx,
            &c.key,
            cmd(json!({"person_key": "P-7", "evidence": {"text": "Replied to the webinar"}})),
        )
        .await
        .unwrap();
    c
}

// ---- the fence ----------------------------------------------------------------------------------

#[tokio::test]
async fn a_set_fence_refuses_every_service_write_and_clearing_it_resumes_them() {
    let f = Fx::new().await;
    let c = seeded(&f).await;
    let cx = f.cx(member(1));
    set_fence(&f).await;
    let before = total_rows(&f).await;
    let outbox = f.event_count("campaigns.campaign.created").await;

    let made = f
        .service
        .create(&cx, create(json!({"name": "During a purge"})))
        .await;
    assert_eq!(made.unwrap_err(), CampaignsError::Disabled);
    let renamed = f
        .service
        .update(
            &cx,
            &c.key,
            patch(json!({"name": "Renamed during a purge"})),
            None,
        )
        .await;
    assert_eq!(renamed.map(|_| ()).unwrap_err(), CampaignsError::Disabled);
    let spent = f
        .service
        .add_spend(&cx, &c.key, usd("2026-11-03", 5_000))
        .await;
    assert_eq!(spent.map(|_| ()).unwrap_err(), CampaignsError::Disabled);
    let linked = f
        .service
        .add_link(
            &cx,
            &c.key,
            cmd(json!({"destination_url": "https://www.example.com/late",
                "utm_source": "linkedin", "utm_medium": "social"})),
        )
        .await;
    assert_eq!(linked.map(|_| ()).unwrap_err(), CampaignsError::Disabled);
    f.keys.person("P-8");
    let lead = f
        .service
        .add_lead(
            &cx,
            &c.key,
            cmd(json!({"person_key": "P-8", "evidence": {"text": "Late reply"}})),
        )
        .await;
    assert_eq!(lead.map(|_| ()).unwrap_err(), CampaignsError::Disabled);
    f.people.person("P-2", "Omar Fictional");
    f.keys.person("P-2");
    let partner = f
        .partners
        .create_partner(
            &cx,
            &c.key,
            cmd(json!({"person_key": "P-2", "outlet": "Late Blog"})),
        )
        .await;
    assert_eq!(partner.map(|_| ()).unwrap_err(), CampaignsError::Disabled);
    let task = f
        .service
        .add_task(&cx, &c.key, cmd(json!({"title": "Late task"})))
        .await;
    assert!(task.is_err(), "a task is not made during a purge");
    assert_eq!(total_rows(&f).await, before, "nothing was written");
    assert_eq!(f.event_count("campaigns.campaign.created").await, outbox);
    assert_eq!(
        f.tasks.created().len(),
        1,
        "only the seed's task exists in Tasks"
    );

    // Reads still answer.
    f.service.campaign(&cx, &c.key).await.unwrap();

    let system = Ctx::system("campaigns.tests", f.clock.clone());
    wrapt_campaigns::clear_purge_fence_before(
        &f.deps,
        &system,
        "2999-01-01T00:00:00Z".parse().unwrap(),
    )
    .await
    .unwrap();
    assert!(!fence_set(&f).await);
    f.service
        .create(&cx, create(json!({"name": "After the enable"})))
        .await
        .unwrap();
}

#[tokio::test]
async fn clearing_the_fence_before_a_time_keeps_a_later_purge() {
    let f = Fx::new().await;
    set_fence(&f).await;
    let cx = Ctx::system("campaigns.tests", f.clock.clone());
    wrapt_campaigns::clear_purge_fence_before(
        &f.deps,
        &cx,
        "2020-01-01T00:00:00Z".parse().unwrap(),
    )
    .await
    .unwrap();
    assert!(
        fence_set(&f).await,
        "a fence set after the enable began stays"
    );
    wrapt_campaigns::clear_purge_fence_before(
        &f.deps,
        &cx,
        "2999-01-01T00:00:00Z".parse().unwrap(),
    )
    .await
    .unwrap();
    assert!(!fence_set(&f).await);
}

#[tokio::test]
async fn each_job_snoozes_under_the_fence_writes_nothing_and_runs_after_it_is_cleared() {
    let f = Fx::new().await;
    let c = seeded(&f).await;
    let owner = member(1);
    let cx = f.cx(owner.clone());
    // Owed work: an access change for the task, and a stop that cancels it.
    f.service
        .update(
            &cx,
            &c.key,
            patch(json!({"visibility": "restricted"})),
            None,
        )
        .await
        .unwrap();
    f.service
        .act(
            &cx,
            &c.key,
            C::Stop(StopCampaign {
                reason: StopReason::Budget,
                note: None,
                open_tasks: OpenTasks::Cancel,
            }),
            None,
        )
        .await
        .unwrap();
    f.enqueue("campaigns.annotate_launch", &c.key).await;
    for kind in [
        "campaigns.date_reminders",
        "campaigns.readouts_due",
        "campaigns.pacing",
        "campaigns.access_reminders",
    ] {
        let mut tx = wrapt_db::Tx::begin(
            f.test.db(),
            wrapt_campaigns::SCHEMA,
            &Ctx::system("campaigns.tests", f.clock.clone()),
        )
        .await
        .unwrap();
        f.jobs
            .enqueue(&mut tx, JobDraft::new(kind, &json!({})))
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    set_fence(&f).await;
    let rows = total_rows(&f).await;
    let report = f.run_jobs(false).await;
    assert_eq!(
        report.by_kind.values().sum::<u32>(),
        0,
        "no job completed under the fence: {report:?}"
    );
    assert!(f.tasks.acl_calls().is_empty(), "no task was narrowed");
    assert!(f.tasks.cancel_calls().is_empty(), "no task was cancelled");
    assert_eq!(
        f.annotation_id(&c.key).await,
        None,
        "no annotation was made"
    );
    assert_eq!(total_rows(&f).await, rows);
    // None burned an attempt or failed: all are still waiting.
    let waiting: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs.job WHERE kind LIKE 'campaigns.%' \
         AND state IN ('available', 'retryable') AND attempt = 0",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert!(
        waiting >= 7,
        "every job is waiting without an attempt used: {waiting}"
    );

    let system = Ctx::system("campaigns.tests", f.clock.clone());
    wrapt_campaigns::clear_purge_fence_before(
        &f.deps,
        &system,
        "2999-01-01T00:00:00Z".parse().unwrap(),
    )
    .await
    .unwrap();
    f.run_jobs(true).await;
    assert!(
        !f.tasks.acl_calls().is_empty(),
        "the access reaches the task after the enable"
    );
    assert!(
        !f.tasks.cancel_calls().is_empty(),
        "the cancel runs after the enable"
    );
}

#[tokio::test]
async fn a_fenced_project_backfill_writes_nothing() {
    let f = Fx::new().await;
    seeded(&f).await;
    sqlx::raw_sql(
        "ALTER TABLE campaigns.campaign ALTER COLUMN project_id DROP NOT NULL; \
         UPDATE campaigns.campaign SET project_id = NULL",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    set_fence(&f).await;
    let backfill =
        wrapt_campaigns::CampaignsProjectBackfill::new(f.test.db().clone(), f.graph.clone());
    let system = Ctx::system("campaigns.tests", f.clock.clone());
    let late = backfill.backfill(&system, 0, || false).await;
    assert!(late.is_err(), "a fenced backfill is refused: {late:?}");
    let unscoped: i64 =
        sqlx::query_scalar("SELECT count(*) FROM campaigns.campaign WHERE project_id IS NULL")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(unscoped > 0, "nothing was written");
}

#[tokio::test]
async fn a_fenced_seed_writes_nothing() {
    let f = Fx::new().await;
    set_fence(&f).await;
    let system = Ctx::system("campaigns.tests", f.clock.clone());
    let late = wrapt_campaigns::seed(&f.deps, &system).await;
    assert!(late.is_err(), "a fenced seed is refused");
    assert_eq!(total_rows(&f).await, total_rows_templates(&f).await);
}

/// The rows the migration seeds (the built-in templates).
async fn total_rows_templates(f: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM campaigns.template")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_fenced_touch_delivery_is_deferred_and_applies_once_the_fence_is_cleared() {
    let f = Fx::new().await;
    let c = seeded(&f).await;
    f.keys.person("P-9");
    let links = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM campaigns.lead_link")
            .fetch_one(f.test.admin())
            .await
            .unwrap()
    };
    let before = links().await;
    set_fence(&f).await;
    for round in 0..4 {
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            f.touch("P-9", Some((&c.slug, "2026-10-21T10:00:00Z")), None, None),
        )
        .await
        .unwrap_or_else(|_| panic!("round {round}: the delivery was retried, not deferred"));
    }
    assert_eq!(links().await, before, "nothing was linked under the fence");
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM events.dead_letter WHERE consumer = 'campaigns.touch'"
        )
        .fetch_one(f.test.admin())
        .await
        .unwrap(),
        0,
        "nothing was parked"
    );
    let system = Ctx::system("campaigns.tests", f.clock.clone());
    wrapt_campaigns::clear_purge_fence_before(
        &f.deps,
        &system,
        "2999-01-01T00:00:00Z".parse().unwrap(),
    )
    .await
    .unwrap();
    wrapt_testkit::events::drain(&f.events, f.test.db())
        .await
        .unwrap();
    assert_eq!(links().await, before + 1, "the event was not lost");
}

#[tokio::test]
async fn the_task_merge_and_partner_merge_consumers_defer_under_the_fence() {
    let f = Fx::new().await;
    let c = seeded(&f).await;
    let key = f.tasks.add(&c.key, "Outside task", "todo");
    let indexed = || async { f.indexed(&c.key).await.len() };
    let before = indexed().await;
    set_fence(&f).await;
    f.task_event("tasks.task.created", &key).await;
    assert_eq!(
        indexed().await,
        before,
        "the index did not change under the fence"
    );
    // A merge of two CRM people repoints leads and partners: nothing moves while fenced.
    f.merged("P-7", "P-8").await;
    let moved: i64 =
        sqlx::query_scalar("SELECT count(*) FROM campaigns.lead_link WHERE person_key = 'P-8'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(moved, 0, "the merge is deferred");
    let system = Ctx::system("campaigns.tests", f.clock.clone());
    wrapt_campaigns::clear_purge_fence_before(
        &f.deps,
        &system,
        "2999-01-01T00:00:00Z".parse().unwrap(),
    )
    .await
    .unwrap();
    wrapt_testkit::events::drain(&f.events, f.test.db())
        .await
        .unwrap();
    assert_eq!(
        indexed().await,
        before + 1,
        "the task is indexed after the enable"
    );
    let moved: i64 =
        sqlx::query_scalar("SELECT count(*) FROM campaigns.lead_link WHERE person_key = 'P-8'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(moved, 1, "the merge applies after the enable");
}

#[tokio::test]
async fn the_search_provider_reads_nothing_while_the_fence_is_set() {
    let f = Fx::new().await;
    let c = seeded(&f).await;
    let provider = wrapt_campaigns::search_provider(f.test.db().clone());
    let cx = Ctx::system("campaigns.tests.search", f.clock.clone());
    let id = f
        .service
        .campaign(&f.cx(member(1)), &c.key)
        .await
        .unwrap()
        .id
        .as_uuid();
    assert!(provider.documents(&cx, id).await.unwrap().is_some());
    assert!(
        !provider
            .list_ids(&cx, "campaign", None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    set_fence(&f).await;
    assert!(
        provider.documents(&cx, id).await.unwrap().is_none(),
        "a delayed index operation finds nothing"
    );
    assert!(
        provider
            .list_ids(&cx, "campaign", None, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_task_created_inside_the_fence_hold_makes_the_purge_wait_and_nothing_is_written_after_it()
{
    let f = Arc::new(Fx::new().await);
    let c = seeded(&f).await;
    let h = handler(&f);
    let hold = f.tasks.hold_next_create();
    let adding = {
        let (f, key) = (f.clone(), c.key.clone());
        tokio::spawn(async move {
            f.service
                .add_task(
                    &f.cx(member(1)),
                    &key,
                    cmd(json!({"title": "Paused in Tasks"})),
                )
                .await
                .map(|_| ())
        })
    };
    hold.entered().await;
    let purging = {
        let (f, purge) = (f.clone(), h.purge.clone());
        tokio::spawn(async move { run(&purge, &f).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert!(
        !purging.is_finished(),
        "the purge waits for the writer inside its call"
    );
    hold.release();
    let added = adding.await.unwrap();
    // The task exists in Tasks; its index row is Campaigns data and the fence refused it.
    let _ = added;
    purging.await.unwrap().unwrap();
    assert!(rows_left(&f).await.is_empty(), "{:?}", rows_left(&f).await);
}

#[tokio::test]
async fn the_fence_hold_outlives_the_idle_in_transaction_timeout() {
    let f = Arc::new(Fx::new().await);
    let c = seeded(&f).await;
    // The role's idle timeout is shorter than the paused call.
    sqlx::raw_sql("ALTER ROLE harness_app SET idle_in_transaction_session_timeout = '700ms'")
        .execute(f.test.admin())
        .await
        .unwrap();
    let h = handler(&f);
    let hold = f.tasks.hold_next_create();
    let adding = {
        let (f, key) = (f.clone(), c.key.clone());
        tokio::spawn(async move {
            f.service
                .add_task(&f.cx(member(1)), &key, cmd(json!({"title": "Slow Tasks"})))
                .await
                .map(|_| ())
        })
    };
    hold.entered().await;
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let purging = {
        let (f, purge) = (f.clone(), h.purge.clone());
        tokio::spawn(async move { run(&purge, &f).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert!(!purging.is_finished(), "the hold still holds the fence row");
    hold.release();
    let _ = adding.await.unwrap();
    purging.await.unwrap().unwrap();
}

// ---- the purge handler ---------------------------------------------------------------------------

#[tokio::test]
async fn the_purge_deletes_every_row_and_leaves_graph_tombstones() {
    let f = Fx::new().await;
    let c = seeded(&f).await;
    assert!(!rows_left(&f).await.is_empty());
    let id = f
        .service
        .campaign(&f.cx(member(1)), &c.key)
        .await
        .unwrap()
        .id
        .as_uuid();
    let h = handler(&f);
    run(&h.purge, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty(), "{:?}", rows_left(&f).await);
    assert!(
        fence_set(&f).await,
        "the fence stays until the plugin is enabled"
    );
    let tombstone: (String, String) =
        sqlx::query_as("SELECT state, title FROM graph.entity WHERE id = $1")
            .bind(id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(tombstone, ("purged".to_owned(), String::new()));
    let links: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM graph.link l JOIN graph.entity e ON e.id IN (l.from_id, l.to_id) \
         WHERE e.module = 'campaigns'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(
        links, 0,
        "no link of a Campaigns entity (sourced_from, partner_of)"
    );
    assert_eq!(h.search.purged.lock().unwrap().as_slice(), ["campaigns"]);
    // The built-in templates are configuration and stay.
    assert_eq!(total_rows_templates(&f).await, 11);
}

#[tokio::test]
async fn the_purge_is_idempotent() {
    let f = Fx::new().await;
    seeded(&f).await;
    let h = handler(&f);
    run(&h.purge, &f).await.unwrap();
    run(&h.purge, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

#[tokio::test]
async fn a_search_failure_after_the_rows_fails_the_purge_and_a_second_call_resumes() {
    let f = Fx::new().await;
    seeded(&f).await;
    let h = handler(&f);
    *h.search.fail.lock().unwrap() = true;
    assert_eq!(
        run(&h.purge, &f).await,
        Err(PurgeFailure("a store did not answer".to_owned()))
    );
    assert!(fence_set(&f).await);
    assert!(
        rows_left(&f).await.is_empty(),
        "the rows were deleted before search"
    );
    run(&h.purge, &f).await.unwrap();
    assert_eq!(h.search.purged.lock().unwrap().as_slice(), ["campaigns"]);
}

#[tokio::test]
async fn the_search_documents_are_purged_last_after_the_rows_are_gone() {
    let f = Fx::new().await;
    seeded(&f).await;
    let h = handler(&f);
    run(&h.purge, &f).await.unwrap();
    let seen = h.search.campaigns_at_purge.lock().unwrap().clone();
    assert_eq!(
        seen.last(),
        Some(&0),
        "the last search purge ran after the rows went: {seen:?}"
    );
}

#[tokio::test]
async fn queued_campaign_jobs_are_cancelled_and_a_running_one_fails_the_purge_until_it_ends() {
    let f = Fx::new().await;
    let c = seeded(&f).await;
    f.enqueue("campaigns.annotate_launch", &c.key).await;
    let h = handler(&f);
    let live = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'campaigns.%' \
             AND state IN ('available', 'retryable')",
        )
        .fetch_one(f.test.admin())
        .await
        .unwrap()
    };
    assert!(live().await >= 1);
    sqlx::query("UPDATE jobs.job SET state = 'running' WHERE kind = 'campaigns.annotate_launch'")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        run(&h.purge, &f).await,
        Err(PurgeFailure("campaigns jobs are still running".to_owned()))
    );
    assert!(
        fence_set(&f).await,
        "the fence stays set so the job writes nothing more"
    );
    assert!(total_rows(&f).await > 11, "nothing was deleted yet");
    sqlx::query("UPDATE jobs.job SET state = 'completed' WHERE kind = 'campaigns.annotate_launch'")
        .execute(f.test.admin())
        .await
        .unwrap();
    run(&h.purge, &f).await.unwrap();
    assert_eq!(live().await, 0);
    let _ = &h.jobs;
}

#[tokio::test]
async fn the_purge_drops_unpublished_campaigns_outbox_rows() {
    let f = Fx::new().await;
    seeded(&f).await;
    let count = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM events.outbox WHERE module = 'campaigns' AND published_at IS NULL",
        )
        .fetch_one(f.test.admin())
        .await
        .unwrap()
    };
    assert!(count().await > 0);
    let h = handler(&f);
    run(&h.purge, &f).await.unwrap();
    assert_eq!(count().await, 0);
}

#[tokio::test]
async fn the_delete_order_names_every_table_of_the_schema() {
    let f = Fx::new().await;
    let mut listed: Vec<String> = wrapt_campaigns::PURGE_DELETE_ORDER
        .iter()
        .map(|t| (*t).to_owned())
        .collect();
    let order = listed.clone();
    listed.sort();
    assert_eq!(
        listed.len(),
        32,
        "the 23 tables of the plan, the 7 of the ad-spend import and the 2 of the directory merges"
    );
    let pos = |t: &str| order.iter().position(|x| x == t).unwrap();
    for child in [
        "ad_stage_day",
        "ad_spend_day",
        "ad_reach_window",
        "ad_mapping",
        "import_run",
        "platform_object",
        "ad_account",
    ] {
        assert!(
            pos(child) < pos("campaign"),
            "{child} is deleted before campaign"
        );
    }
    assert!(pos("ad_spend_day") < pos("spend_entry"));
    assert!(pos("ad_stage_day") < pos("import_run") && pos("import_run") < pos("ad_account"));
    assert!(pos("ad_mapping") < pos("platform_object"));
    let mut tables = data_tables(&f).await;
    tables.sort();
    assert_eq!(
        listed, tables,
        "PURGE_DELETE_ORDER must name every table except purge_fence"
    );
}

// ---- Tasks obligations ------------------------------------------------------------------------------

#[tokio::test]
async fn a_pending_access_change_reaches_the_tasks_before_the_purge_deletes_the_campaign() {
    let f = Fx::new().await;
    let c = seeded(&f).await;
    let owner = member(1);
    let task = f.tasks.all().pop().unwrap().key;
    f.service
        .update(
            &f.cx(owner.clone()),
            &c.key,
            patch(json!({"visibility": "restricted"})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        f.tasks.task(&task).unwrap().visibility,
        "org",
        "the job has not run"
    );
    let h = handler(&f);
    run(&h.purge, &f).await.unwrap();
    let t = f.tasks.task(&task).unwrap();
    assert_eq!(
        t.visibility, "restricted",
        "the surviving task keeps the campaign's access"
    );
    assert_eq!(t.principals, vec![owner.user_id.as_uuid()]);
    assert!(rows_left(&f).await.is_empty());
    // A second purge settles nothing more and changes nothing.
    let calls = f.tasks.acl_calls().len();
    run(&h.purge, &f).await.unwrap();
    assert_eq!(f.tasks.acl_calls().len(), calls);
}

#[tokio::test]
async fn a_pending_stop_cancel_runs_before_the_purge_deletes_the_campaign() {
    let f = Fx::new().await;
    let c = seeded(&f).await;
    let task = f.tasks.all().pop().unwrap().key;
    f.service
        .act(
            &f.cx(member(1)),
            &c.key,
            C::Stop(StopCampaign {
                reason: StopReason::Budget,
                note: None,
                open_tasks: OpenTasks::Cancel,
            }),
            None,
        )
        .await
        .unwrap();
    let h = handler(&f);
    run(&h.purge, &f).await.unwrap();
    assert_eq!(f.tasks.task(&task).unwrap().status, "canceled");
    assert!(rows_left(&f).await.is_empty());
}

#[tokio::test]
async fn the_purge_keeps_its_obligations_and_fails_while_tasks_is_only_disabled() {
    let f = Fx::new().await;
    let c = seeded(&f).await;
    f.service
        .update(
            &f.cx(member(1)),
            &c.key,
            patch(json!({"visibility": "restricted"})),
            None,
        )
        .await
        .unwrap();
    let h = handler(&f);
    h.tasks.off.store(true, Ordering::SeqCst);
    assert_eq!(
        run(&h.purge, &f).await,
        Err(PurgeFailure("tasks obligations pending".to_owned()))
    );
    assert!(
        total_rows(&f).await > 11,
        "the campaign rows that record the obligation stay"
    );
    // Tasks comes back: the obligation is settled and the purge finishes.
    h.tasks.off.store(false, Ordering::SeqCst);
    run(&h.purge, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

#[tokio::test]
async fn with_tasks_purged_the_obligations_are_settled_against_the_tombstones() {
    let f = Fx::new().await;
    let c = seeded(&f).await;
    f.service
        .update(
            &f.cx(member(1)),
            &c.key,
            patch(json!({"visibility": "restricted"})),
            None,
        )
        .await
        .unwrap();
    let h = handler(&f);
    h.tasks.off.store(true, Ordering::SeqCst);
    h.tasks.purged.store(true, Ordering::SeqCst);
    run(&h.purge, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
    assert!(
        f.tasks.acl_calls().is_empty(),
        "nothing is asked of a purged Tasks"
    );
}

#[tokio::test]
async fn a_campaign_without_pending_work_purges_with_tasks_disabled() {
    let f = Fx::new().await;
    seeded(&f).await;
    let h = handler(&f);
    h.tasks.off.store(true, Ordering::SeqCst);
    run(&h.purge, &f).await.unwrap();
    assert!(rows_left(&f).await.is_empty());
}

// ---- privacy keeps working while a purge failed -----------------------------------------------------

#[tokio::test]
async fn erasure_and_retention_still_run_while_the_fence_is_set() {
    use wrapt_core::time::Clock;
    use wrapt_privacy_api::{
        Cutoffs, EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
    };
    let f = Fx::new().await;
    seeded(&f).await;
    let ago = |days: i64| {
        wrapt_core::time::Timestamp::from_jiff(
            f.clock.now().as_jiff() - jiff::SignedDuration::from_secs(86_400 * days),
        )
    };
    sqlx::query(
        "INSERT INTO campaigns.self_report_unmapped (answer, count, first_seen_at, last_seen_at)          VALUES ('podcast', 1, $1, $1)",
    )
    .bind(ago(200))
    .execute(f.test.admin())
    .await
    .unwrap();
    set_fence(&f).await;
    let cx = PrivacyCtx::system("campaigns", f.clock.clone(), LegalHolds::empty(), None);
    let privacy = wrapt_campaigns::CampaignsPrivacy::new(&f.deps);
    let mut subject = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    subject.person_refs = vec!["P-7".to_owned()];
    privacy
        .erase(&cx, &subject.normalized(), EraseMode::Delete)
        .await
        .unwrap();
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM campaigns.lead_link WHERE person_key = 'P-7'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(
        left, 0,
        "the erased person's lead link is gone under the fence"
    );
    let cutoffs = Cutoffs {
        now: f.clock.now(),
        before: [("campaigns.self_report_unmapped".to_owned(), ago(180))].into(),
        holds: LegalHolds::empty(),
    };
    let report = privacy.expire(&cx, &cutoffs).await.unwrap();
    assert_eq!(report.total_deleted(), 1, "{report:?}");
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
