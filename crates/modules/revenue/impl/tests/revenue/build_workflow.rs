//! The `revenue.build` workflow (plan DT7c D12, D13, task F3): the tick queues a build, the
//! workflow runs the fake dbt, tests, publishes and finishes. Needs `WRAPT_TEST_CLICKHOUSE_*`
//! (the tests skip without it, and fail under `CI`).

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use sqlx::PgPool;
use wrapt_core::Timestamp;
#[allow(non_upper_case_globals)]
const Revenue: wrapt_core::principal::DataClass = wrapt_core::principal::DataClass::Revenue;
use wrapt_revenue::testing::RunScript;
use wrapt_revenue::{
    AfterPublish, DbtCommand, PublishFaults, PublishPoint, PublishTarget, RevenueDeps,
};
use wrapt_revenue_api::{RevenueBuilds, RevenueError, RevenueService};

use crate::marts;
use crate::support::{Ch, WorkflowOptions, World, admin};

type Log = Arc<Mutex<Vec<String>>>;

async fn status_of(pool: &PgPool) -> String {
    sqlx::query_scalar(
        "SELECT status || CASE WHEN is_current THEN '+current' ELSE '' END FROM revenue.build ORDER BY number DESC LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Records the build's status when publishing reaches step 2.
struct Recorder {
    pool: PgPool,
    log: Log,
    always_fail: bool,
}

#[async_trait]
impl PublishFaults for Recorder {
    async fn at(&self, point: PublishPoint) -> Result<(), String> {
        if point == PublishPoint::AfterViews {
            let status = status_of(&self.pool).await;
            self.log.lock().unwrap().push(status);
            if self.always_fail {
                return Err("scripted publish failure".to_owned());
            }
        }
        Ok(())
    }
}

/// Records the build's status when the after-publish step runs.
struct AfterRecorder {
    pool: PgPool,
    log: Log,
}

#[async_trait]
impl AfterPublish for AfterRecorder {
    async fn run(&self, _deps: &RevenueDeps, build: &PublishTarget) -> Result<(), RevenueError> {
        let status = status_of(&self.pool).await;
        self.log
            .lock()
            .unwrap()
            .push(format!("after:{}:{status}", build.number));
        Ok(())
    }
}

struct Setup {
    w: World,
    log: Log,
}

async fn setup(name: &str, always_fail_publish: bool) -> Option<Setup> {
    let log: Log = Arc::default();
    // The recorders need the Postgres pool, which exists once the world does: a first world is not
    // possible, so they read the pool through a late slot.
    let slot: Arc<Mutex<Option<PgPool>>> = Arc::default();
    struct Late(Arc<Mutex<Option<PgPool>>>);
    impl Late {
        fn pool(&self) -> PgPool {
            self.0.lock().unwrap().clone().unwrap()
        }
    }
    struct LateFaults(Late, Log, bool);
    #[async_trait]
    impl PublishFaults for LateFaults {
        async fn at(&self, point: PublishPoint) -> Result<(), String> {
            Recorder {
                pool: self.0.pool(),
                log: self.1.clone(),
                always_fail: self.2,
            }
            .at(point)
            .await
        }
    }
    struct LateAfter(Late, Log);
    #[async_trait]
    impl AfterPublish for LateAfter {
        async fn run(&self, deps: &RevenueDeps, build: &PublishTarget) -> Result<(), RevenueError> {
            AfterRecorder {
                pool: self.0.pool(),
                log: self.1.clone(),
            }
            .run(deps, build)
            .await
        }
    }
    let w = World::with_workflow(
        name,
        WorkflowOptions {
            after: Some(Arc::new(LateAfter(Late(slot.clone()), log.clone()))),
            faults: Some(Arc::new(LateFaults(
                Late(slot.clone()),
                log.clone(),
                always_fail_publish,
            ))),
        },
    )
    .await?;
    *slot.lock().unwrap() = Some(w.test.admin().clone());
    // The fake dbt builds fixture marts in the build database, and records the status it sees.
    let handle = w.ch.as_ref().unwrap().handle.clone();
    let pool = w.test.admin().clone();
    let l = log.clone();
    w.runner.on_start(Arc::new(move |inv| {
        let handle = handle.clone();
        let pool = pool.clone();
        let l = l.clone();
        Box::pin(async move {
            let status = status_of(&pool).await;
            l.lock()
                .unwrap()
                .push(format!("dbt:{:?}:{status}", inv.command.args()[0]));
            if !matches!(inv.command, DbtCommand::Test { .. }) {
                let scale: i64 = inv.build_db.rsplit_once("_b").unwrap().1.parse().unwrap();
                marts::create(&handle, &inv.build_db).await;
                marts::fill(&handle, &inv.build_db, scale).await;
            }
            Ok(())
        })
    }));
    marts::link(w.ch.as_ref().unwrap(), "quince:ws_a").await;
    Some(Setup { w, log })
}

fn ch(w: &World) -> &Ch {
    w.ch.as_ref().unwrap()
}

/// Marks the data dirty long enough ago, lets the tick queue the build and runs the jobs.
async fn build(w: &World, rounds: u32) {
    build_of(w, jiff::SignedDuration::from_secs(30), rounds).await;
}

/// [`build`] for data that arrived `age` ago. A build covers what is older than its cutoff (two
/// minutes), and only that stops being due when it starts.
async fn build_of(w: &World, age: jiff::SignedDuration, rounds: u32) {
    w.clock.advance(jiff::SignedDuration::from_secs(2 * 3600));
    let now = w.clock_now();
    let dirty = now.as_jiff() - age;
    sqlx::query("UPDATE revenue.build_state SET dirty_since = $1, last_started_at = NULL")
        .bind(Timestamp::from_jiff(dirty))
        .execute(w.test.admin())
        .await
        .unwrap();
    let started = wrapt_revenue::service(w.deps.clone())
        .run_build_tick()
        .await
        .unwrap();
    assert!(started.is_some(), "the tick queues a build");
    drain(w, rounds).await;
}

async fn drain(w: &World, rounds: u32) {
    let opts = wrapt_testkit::jobs::DrainOptions::new()
        .with_clock(w.clock.clone())
        .with_max_rounds(rounds);
    wrapt_testkit::jobs::drain_until_idle(&w.jobs, w.test.db(), opts)
        .await
        .unwrap();
}

fn passing(models: usize, tests: usize) -> Vec<u8> {
    let mut results = Vec::new();
    for i in 0..models {
        results.push(format!(
            r#"{{"status":"success","unique_id":"model.p.m{i}"}}"#
        ));
    }
    for i in 0..tests {
        results.push(format!(
            r#"{{"status":"pass","unique_id":"test.p.t{i}.abc"}}"#
        ));
    }
    format!(r#"{{"results":[{}]}}"#, results.join(",")).into_bytes()
}

fn failing_test() -> Vec<u8> {
    br#"{"results":[{"status":"pass","unique_id":"test.p.mrr_events_sum_matches_current.a1"},{"status":"fail","unique_id":"test.p.no_double_churn.b2"}]}"#.to_vec()
}

async fn build_row(w: &World, number: i64) -> sqlx::postgres::PgRow {
    sqlx::query(
        "SELECT status, is_current, error_code, error_summary, models_ok, tests_passed, tests_failed, tests_warned, artefacts, finished_at, started_at FROM revenue.build WHERE number = $1",
    )
    .bind(number)
    .fetch_one(w.test.admin())
    .await
    .unwrap()
}

async fn pointer(w: &World) -> u64 {
    let c = ch(w);
    c.count(&format!(
        "SELECT argMax(build, generation) FROM {}.publication",
        c.dbs.get("revenue_api").unwrap()
    ))
    .await
}

async fn database_exists(w: &World, number: i64) -> bool {
    let c = ch(w);
    c.count(&format!(
        "SELECT count() FROM system.databases WHERE name = '{}'",
        marts::build_db(c, number)
    ))
    .await
        == 1
}

use sqlx::Row;

#[tokio::test]
async fn an_incremental_build_runs_tests_publishes_and_keeps_the_previous_build() {
    let Some(Setup { w, log }) = setup("wf_happy", false).await else {
        return;
    };
    w.runner.script(RunScript {
        running_polls: 2,
        run_results: passing(40, 0),
        ..RunScript::default()
    });
    w.runner.script(RunScript {
        run_results: passing(0, 18),
        ..RunScript::default()
    });
    let now = w.clock_now();
    build(&w, 100).await;

    // queued -> running -> testing -> publishing -> published, in that order.
    assert_eq!(
        *log.lock().unwrap(),
        vec![
            "dbt:\"run\":running",
            "dbt:\"test\":testing",
            "publishing",
            "after:1:published+current"
        ]
    );
    let row = build_row(&w, 1).await;
    assert_eq!(row.get::<String, _>("status"), "published");
    assert!(row.get::<bool, _>("is_current"));
    assert_eq!(
        (
            row.get::<Option<i64>, _>("models_ok"),
            row.get::<Option<i64>, _>("tests_passed"),
            row.get::<Option<i64>, _>("tests_failed")
        ),
        (Some(40), Some(18), Some(0))
    );
    let inv = w.runner.invocations();
    assert_eq!(inv.len(), 2);
    assert_eq!(inv[0].command, DbtCommand::Run);
    assert_eq!(
        inv[1].command,
        DbtCommand::Test {
            select: "tag:critical".to_owned()
        }
    );
    // Frozen inputs: the cutoff is the build's data_through (two minutes before the start), in UTC
    // seconds; the isolation settings and the reporting zone reach dbt.
    let through = wrapt_revenue::service(w.deps.clone())
        .data_through(&w.cx(admin(&[Revenue])))
        .await
        .unwrap()
        .unwrap();
    assert!(through < w.clock_now() && through > now);
    assert_eq!(
        inv[0].vars["raw_cutoff"],
        through.as_jiff().strftime("%Y-%m-%d %H:%M:%S").to_string()
    );
    assert_eq!(inv[0].settings["max_threads"], "8");
    assert_eq!(inv[0].timezone, "Europe/London");
    assert_eq!(inv[0].build_db, marts::build_db(ch(&w), 1));
    // The artefacts are archived under builds/<number>/ and named in the build row.
    let keys = w.archive.keys();
    for k in [
        "builds/1/manifest.json",
        "builds/1/run_results.json",
        "builds/1/test_run_results.json",
    ] {
        assert!(keys.contains(&k.to_owned()), "{k} in {keys:?}");
    }
    assert_eq!(
        row.get::<serde_json::Value, _>("artefacts")["run_results"],
        "builds/1/run_results.json"
    );
    // The runner's resources are removed.
    assert_eq!(w.runner.cleaned().len(), 2);
    // The event carries the watermark.
    let events = w.events_of("revenue.build.published").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["data_through"], through.to_string().as_str());
    assert_eq!(pointer(&w).await, 1);

    // Two more builds: the previous build is kept, the older one is dropped.
    build(&w, 100).await;
    build(&w, 100).await;
    let cur: i64 = sqlx::query_scalar("SELECT number FROM revenue.build WHERE is_current")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(cur, 3);
    assert_eq!(pointer(&w).await, 3);
    assert!(!database_exists(&w, 1).await, "the older build is dropped");
    assert!(database_exists(&w, 2).await, "the previous build is kept");
    assert!(database_exists(&w, 3).await);
    let published: i64 =
        sqlx::query_scalar("SELECT count(*) FROM revenue.build WHERE status = 'published'")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(published, 3);
    marts::drop_all(ch(&w)).await;
}

#[tokio::test]
async fn failed_tests_keep_the_current_build_and_the_next_success_clears_the_failure() {
    let Some(Setup { w, .. }) = setup("wf_tests_failed", false).await else {
        return;
    };
    build(&w, 100).await;
    assert_eq!(status_of(w.test.admin()).await, "published+current");
    w.runner.script(RunScript::default());
    w.runner.script(RunScript {
        code: 1,
        run_results: failing_test(),
        ..RunScript::default()
    });
    build(&w, 100).await;
    let row = build_row(&w, 2).await;
    assert_eq!(row.get::<String, _>("status"), "failed");
    assert_eq!(row.get::<String, _>("error_code"), "tests_failed");
    assert_eq!(row.get::<i64, _>("tests_failed"), 1);
    assert!(!row.get::<bool, _>("is_current"));
    let current: i64 = sqlx::query_scalar("SELECT number FROM revenue.build WHERE is_current")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(current, 1, "the current build stays");
    assert_eq!(pointer(&w).await, 1);
    let failed = w.events_of("revenue.build.failed").await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["error_code"], "tests_failed");
    assert_eq!(failed[0]["number"], 2);
    let tests = w.events_of("revenue.tests.failed").await;
    assert_eq!(tests.len(), 1);
    assert_eq!(tests[0]["failed"], serde_json::json!(["no_double_churn"]));
    assert_eq!(w.events_of("revenue.build.published").await.len(), 1);
    // The status says the checks are failing since the failure.
    let svc = wrapt_revenue::service(w.deps.clone());
    let status = svc.status(&w.cx(admin(&[Revenue])), None).await.unwrap();
    assert_eq!(
        status.checks_failing_since,
        row.get::<Option<Timestamp>, _>("finished_at")
    );
    let last = status.last_failure.unwrap();
    assert_eq!((last.number, last.error_code.as_str()), (2, "tests_failed"));
    // The next success clears it.
    build(&w, 100).await;
    let status = svc.status(&w.cx(admin(&[Revenue])), None).await.unwrap();
    assert_eq!(status.checks_failing_since, None);
    assert!(status.last_failure.is_none());
    assert_eq!(status.current_build.unwrap().number, 3);
    marts::drop_all(ch(&w)).await;
}

#[tokio::test]
async fn a_dbt_run_that_exits_nonzero_fails_the_build_without_testing_or_publishing() {
    let Some(Setup { w, .. }) = setup("wf_run_failed", false).await else {
        return;
    };
    w.runner.script(RunScript {
        code: 1,
        run_results: br#"{"results":[{"status":"success","unique_id":"model.p.a"},{"status":"error","unique_id":"model.p.b"}]}"#.to_vec(),
        ..RunScript::default()
    });
    build(&w, 100).await;
    let row = build_row(&w, 1).await;
    assert_eq!(row.get::<String, _>("status"), "failed");
    assert_eq!(row.get::<String, _>("error_code"), "dbt_run_failed");
    assert_eq!(
        w.runner.invocations().len(),
        1,
        "no test step after a failed run"
    );
    assert!(w.events_of("revenue.build.published").await.is_empty());
    assert_eq!(w.events_of("revenue.build.failed").await.len(), 1);
    assert!(w.events_of("revenue.tests.failed").await.is_empty());
    assert_eq!(pointer(&w).await, 0);
    assert_eq!(w.runner.cleaned().len(), 1);
    marts::drop_all(ch(&w)).await;
}

#[tokio::test]
async fn a_build_that_runs_longer_than_forty_five_minutes_times_out() {
    let Some(Setup { w, .. }) = setup("wf_timeout", false).await else {
        return;
    };
    w.runner.script(RunScript {
        running_polls: 100_000,
        ..RunScript::default()
    });
    // dbt starts and keeps running; a few polls later the clock jumps 46 minutes (a job step
    // cannot hold the clock jump itself, so the drain stops first).
    w.clock.advance(jiff::SignedDuration::from_secs(2 * 3600));
    let dirty = Timestamp::from_jiff(w.clock_now().as_jiff() - jiff::SignedDuration::from_secs(30));
    sqlx::query("UPDATE revenue.build_state SET dirty_since = $1, last_started_at = NULL")
        .bind(dirty)
        .execute(w.test.admin())
        .await
        .unwrap();
    let started = wrapt_revenue::service(w.deps.clone())
        .run_build_tick()
        .await
        .unwrap();
    assert!(started.is_some());
    let opts = wrapt_testkit::jobs::DrainOptions::new()
        .with_clock(w.clock.clone())
        .with_max_rounds(6);
    let partial = wrapt_testkit::jobs::drain_until_idle(&w.jobs, w.test.db(), opts).await;
    assert!(partial.is_err(), "dbt is still running after six rounds");
    assert_eq!(status_of(w.test.admin()).await, "running");
    w.clock.advance(jiff::SignedDuration::from_mins(46));
    drain(&w, 100).await;
    let row = build_row(&w, 1).await;
    assert_eq!(row.get::<String, _>("status"), "failed");
    assert_eq!(row.get::<String, _>("error_code"), "timeout");
    let took = row
        .get::<Timestamp, _>("finished_at")
        .as_jiff()
        .duration_since(row.get::<Timestamp, _>("started_at").as_jiff());
    assert!(took > jiff::SignedDuration::from_mins(45), "{took}");
    assert_eq!(w.runner.cleaned().len(), 1, "the container is removed");
    assert_eq!(
        w.events_of("revenue.build.failed").await[0]["error_code"],
        "timeout"
    );
    marts::drop_all(ch(&w)).await;
}

#[tokio::test]
async fn the_nightly_build_runs_one_dbt_build_with_every_test_and_no_separate_test_step() {
    let Some(Setup { w, .. }) = setup("wf_nightly", false).await else {
        return;
    };
    w.runner.script(RunScript {
        run_results: passing(40, 60),
        ..RunScript::default()
    });
    sqlx::query("UPDATE revenue.build_state SET nightly_pending = true")
        .execute(w.test.admin())
        .await
        .unwrap();
    w.clock.advance(jiff::SignedDuration::from_secs(2 * 3600));
    let started = wrapt_revenue::service(w.deps.clone())
        .run_build_tick()
        .await
        .unwrap();
    assert_eq!(started.unwrap().kind, wrapt_revenue_api::BuildKind::Nightly);
    drain(&w, 100).await;
    let inv = w.runner.invocations();
    assert_eq!(inv.len(), 1);
    assert_eq!(
        inv[0].command,
        DbtCommand::Build {
            exclude: "tag:real_data".to_owned()
        }
    );
    let row = build_row(&w, 1).await;
    assert_eq!(row.get::<String, _>("status"), "published");
    assert_eq!(row.get::<i64, _>("tests_passed"), 60);
    marts::drop_all(ch(&w)).await;
}

#[tokio::test]
async fn a_runner_that_fails_to_start_is_retried_and_the_build_still_publishes() {
    let Some(Setup { w, .. }) = setup("wf_start_retry", false).await else {
        return;
    };
    w.runner.fail_next_start();
    build(&w, 100).await;
    assert_eq!(status_of(w.test.admin()).await, "published+current");
    marts::drop_all(ch(&w)).await;
}

/// Old enough for a build to cover it.
const COVERED: jiff::SignedDuration = jiff::SignedDuration::from_mins(10);

/// `dirty_since` of the build state: whether data waits for a build.
async fn dirty_since(w: &World) -> Option<Timestamp> {
    sqlx::query_scalar("SELECT dirty_since FROM revenue.build_state WHERE id = 1")
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

fn lost_after(polls: usize) -> RunScript {
    RunScript {
        running_polls: polls,
        lost: true,
        ..RunScript::default()
    }
}

/// The service that runs dbt restarts during `dbt run`, and again during the tests. No new data
/// arrives, so nothing else would start a build: this one has to finish.
#[tokio::test]
async fn a_build_whose_dbt_run_is_gone_starts_that_run_again_and_publishes() {
    let Some(Setup { w, .. }) = setup("wf_run_lost", false).await else {
        return;
    };
    w.runner.script(lost_after(2));
    w.runner.script(RunScript {
        run_results: passing(40, 0),
        ..RunScript::default()
    });
    w.runner.script(lost_after(1));
    w.runner.script(RunScript {
        run_results: passing(0, 7),
        ..RunScript::default()
    });
    build(&w, 100).await;
    let row = build_row(&w, 1).await;
    assert_eq!(row.get::<String, _>("status"), "published");
    assert_eq!(row.get::<i64, _>("models_ok"), 40);
    assert_eq!(row.get::<i64, _>("tests_passed"), 7);
    let started = w.runner.invocations();
    let commands: Vec<_> = started
        .iter()
        .map(|i| i.command.args()[0].clone())
        .collect();
    assert_eq!(commands, ["run", "run", "test", "test"]);
    assert!(
        started.iter().all(|i| i.build_db == started[0].build_db),
        "the same build database"
    );
    assert_eq!(started[0], started[1], "the same cutoff and settings");
    assert!(w.events_of("revenue.build.failed").await.is_empty());
    marts::drop_all(ch(&w)).await;
}

/// A runner that loses every run ends the build, and its data stays due: the next tick builds it
/// although nothing new arrived.
#[tokio::test]
async fn a_build_that_loses_three_runs_fails_and_its_data_is_built_next_time() {
    let Some(Setup { w, .. }) = setup("wf_run_lost_often", false).await else {
        return;
    };
    for _ in 0..3 {
        w.runner.script(lost_after(1));
    }
    build_of(&w, COVERED, 100).await;
    let row = build_row(&w, 1).await;
    assert_eq!(row.get::<String, _>("status"), "failed");
    assert_eq!(row.get::<String, _>("error_code"), "runner_unavailable");
    assert_eq!(w.runner.invocations().len(), 3);
    assert!(dirty_since(&w).await.is_some(), "the data still waits");

    w.clock.advance(jiff::SignedDuration::from_secs(2 * 3600));
    let next = wrapt_revenue::service(w.deps.clone())
        .run_build_tick()
        .await
        .unwrap();
    assert_eq!(next.expect("the tick builds it again").number, 2);
    drain(&w, 100).await;
    assert_eq!(status_of(w.test.admin()).await, "published+current");
    assert!(dirty_since(&w).await.is_none());
    marts::drop_all(ch(&w)).await;
}

/// Bad data is not built again and again: only a runner that could not work leaves it due.
#[tokio::test]
async fn a_build_that_dbt_itself_failed_does_not_stay_due() {
    let Some(Setup { w, .. }) = setup("wf_failed_not_due", false).await else {
        return;
    };
    w.runner.script(RunScript {
        code: 1,
        ..RunScript::default()
    });
    build_of(&w, COVERED, 100).await;
    assert_eq!(build_row(&w, 1).await.get::<String, _>("status"), "failed");
    assert!(dirty_since(&w).await.is_none());
    marts::drop_all(ch(&w)).await;
}

#[tokio::test]
async fn a_publish_that_keeps_failing_fails_the_build_and_leaves_the_pointer_on_the_current_build()
{
    let Some(Setup { w, .. }) = setup("wf_publish_failed", true).await else {
        return;
    };
    build(&w, 300).await;
    let row = build_row(&w, 1).await;
    assert_eq!(row.get::<String, _>("status"), "failed");
    assert_eq!(row.get::<String, _>("error_code"), "publish_failed");
    assert!(!row.get::<bool, _>("is_current"));
    assert_eq!(pointer(&w).await, 0, "no build was ever published");
    assert!(w.events_of("revenue.build.published").await.is_empty());
    marts::drop_all(ch(&w)).await;
}
