//! The worker runtime and its supervision (plan C3, D11). Real time with short intervals, every
//! wait polled and capped at 30 s. Needs `WRAPT_TEST_DATABASE_URL` for the database tests.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use schemars::JsonSchema;
use serde::Serialize;
use support::build::in_this_build;
use support::{TestApp, WIDGET_CREATED, WIDGETS, app_with, widgets};
use tokio_util::sync::CancellationToken;
use wrapt_app::supervise::{SuperviseError, Task, supervise};
use wrapt_app::worker::{self, WorkerError, WorkerOptions};
use wrapt_core::Ctx;
use wrapt_core::refs::Ref;
use wrapt_core::time::Clock;
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_jobs::{Generation, JobDraft, SingletonConfig};

const CAP: Duration = Duration::from_secs(30);

/// Polls `check` every 25 ms until it is true; panics after 30 s.
async fn wait_until<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let start = Instant::now();
    while !check().await {
        assert!(start.elapsed() < CAP, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn fast_singletons(holder: &str) -> SingletonConfig {
    SingletonConfig {
        holder: holder.to_owned(),
        ttl: Duration::from_secs(4),
        heartbeat: Duration::from_millis(100),
        poll: Duration::from_millis(50),
    }
}

fn options() -> WorkerOptions {
    WorkerOptions {
        singletons: Some(fast_singletons("test-worker")),
        drain_timeout: Duration::from_secs(5),
        ..WorkerOptions::default()
    }
}

/// A worker-side app: platform and widgets registered, jobs synced.
async fn ready() -> TestApp {
    let t = app_with(vec![widgets()]).await;
    let cx = Ctx::system("test", t.clock.clone());
    t.app
        .jobs
        .sync(t.test.db(), &cx, Generation(1))
        .await
        .unwrap();
    t
}

async fn singleton_names(t: &TestApp) -> Vec<String> {
    sqlx::query_scalar("SELECT name FROM jobs.singleton ORDER BY name")
        .fetch_all(t.test.admin())
        .await
        .unwrap()
}

async fn enqueue(t: &TestApp, draft: JobDraft) {
    let cx = Ctx::system("test", t.clock.clone());
    let mut tx = Tx::begin(t.test.db(), WIDGETS, &cx).await.unwrap();
    t.app.jobs.enqueue(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
}

async fn job_states(t: &TestApp, kind: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT state FROM jobs.job WHERE kind = $1 ORDER BY id")
        .bind(kind)
        .fetch_all(t.test.admin())
        .await
        .unwrap()
}

/// Runs the worker, runs `scenario` beside it, cancels, and returns the worker's result and how
/// long it took to stop after the cancellation.
async fn run_with<F, Fut>(
    t: &TestApp,
    options: WorkerOptions,
    scenario: F,
) -> (Result<(), WorkerError>, Duration)
where
    F: FnOnce(CancellationToken) -> Fut,
    Fut: Future<Output = ()>,
{
    let token = CancellationToken::new();
    let run = worker::run(&t.app, options, token.clone());
    let scenario = async {
        scenario(token.clone()).await;
        token.cancel();
        Instant::now()
    };
    let (result, cancelled_at) = tokio::join!(
        async {
            let result = run.await;
            (result, Instant::now())
        },
        scenario
    );
    let (result, stopped_at) = result;
    (result, stopped_at.saturating_duration_since(cancelled_at))
}

#[derive(Serialize, JsonSchema)]
struct Created {
    title: String,
}

#[tokio::test]
async fn the_worker_leads_every_singleton_and_cancelling_releases_every_lease() {
    let t = ready().await;
    let expected: Vec<&str> = [
        "events.consumer.ab.meetings",
        "events.consumer.ab.metrics",
        "events.consumer.ab.tasks",
        "events.consumer.activity",
        "events.consumer.analytics.annotations_tasks",
        "events.consumer.analytics.crm_sync",
        "events.consumer.audit.domain_writes",
        "events.consumer.campaigns.ad_import",
        "events.consumer.campaigns.directory_unmerged",
        "events.consumer.campaigns.merged",
        "events.consumer.campaigns.partner_merge",
        "events.consumer.campaigns.tasks",
        "events.consumer.campaigns.touch",
        "events.consumer.comments.merged",
        "events.consumer.crm.directory_adopt",
        "events.consumer.crm.directory_merged",
        "events.consumer.crm.directory_unmerged",
        "events.consumer.crm.prices",
        "events.consumer.crm.projects",
        "events.consumer.crm.tasks",
        "events.consumer.crm.timeline",
        "events.consumer.inbox.items",
        "events.consumer.loops.events",
        "events.consumer.loops.feedback",
        "events.consumer.meetings.calendar_connected",
        "events.consumer.meetings.calendar_ingest",
        "events.consumer.meetings.crm_domain",
        "events.consumer.meetings.crm_feed",
        "events.consumer.meetings.crm_merged",
        "events.consumer.meetings.directory_unmerged",
        "events.consumer.meetings.granola_import",
        "events.consumer.meetings.project_archived",
        "events.consumer.meetings.recording_ingest",
        "events.consumer.meetings.task_state",
        "events.consumer.outreach.draft_closed",
        "events.consumer.outreach.mail_log",
        "events.consumer.plugins.webhooks",
        "events.consumer.product.company_signals",
        "events.consumer.projects.principal_cache",
        "events.consumer.revenue.connections",
        "events.consumer.revenue.crm_merged",
        "events.consumer.revenue.directory_unmerged",
        "events.consumer.revenue.inbox",
        "events.consumer.revenue.projections",
        "events.consumer.revenue.signals",
        "events.consumer.review.acl",
        "events.consumer.search.indexer",
        "events.consumer.shell.email",
        "events.consumer.shell.notify",
        "events.consumer.shell.push",
        "events.consumer.tasks.crm_merged",
        "events.consumer.tasks.directory_unmerged",
        "events.consumer.tasks.github",
        "events.consumer.tasks.projects",
        "events.consumer.tasks.subscriptions",
        "events.consumer.tasks.thread_prs",
        "events.consumer.threads.acl_grant_changed",
        "events.consumer.threads.agents_frozen",
        "events.consumer.threads.github_check_suites",
        "events.consumer.threads.github_prs",
        "events.consumer.threads.grant_changed",
        "events.consumer.threads.user_deactivated",
        "events.consumer.web.company_signals",
        "events.consumer.web.crm_intake",
        "events.consumer.web.goal_metrics",
        "events.publisher",
        "jobs.reaper",
        "jobs.scheduler",
        "search.queue",
    ]
    .into_iter()
    .filter(|name| in_this_build(name.strip_prefix("events.consumer.").unwrap_or(name)))
    .collect();
    let (result, took) = run_with(&t, options(), |_| async {
        wait_until("every singleton", || async {
            singleton_names(&t).await == expected
        })
        .await;
        let holders: Vec<String> = sqlx::query_scalar("SELECT DISTINCT holder FROM jobs.singleton")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
        assert_eq!(holders, ["test-worker"]);
    })
    .await;
    result.unwrap();
    assert!(took < Duration::from_secs(5), "stopped after {took:?}");

    // Every lease ended at the clock's now (the manual clock does not move): none is in the future.
    let now = t.clock.now().as_jiff().as_second();
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs.singleton WHERE extract(epoch FROM lease_until) > $1",
    )
    .bind(now as f64)
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(live, 0);
}

#[tokio::test]
async fn an_enqueued_job_completes_and_an_emitted_event_gets_a_feed_seq() {
    let t = ready().await;
    enqueue(
        &t,
        JobDraft::new("graph.mentions.rederive", &serde_json::json!({})),
    )
    .await;
    let cx = Ctx::system("test", t.clock.clone());
    let mut tx = Tx::begin(t.test.db(), WIDGETS, &cx).await.unwrap();
    let draft = EventDraft::new(
        WIDGET_CREATED,
        Subject {
            reference: "WG-1".parse::<Ref>().unwrap(),
            id: uuid::Uuid::now_v7(),
            version: Some(wrapt_core::Version::try_from(1).unwrap()),
        },
        &Created {
            title: "A widget".into(),
        },
        AclSnapshot::org(),
    )
    .unwrap();
    t.app.platform.events.emit(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();

    let (result, _) = run_with(&t, options(), |_| async {
        wait_until("the job to complete", || async {
            job_states(&t, "graph.mentions.rederive").await == ["completed"]
        })
        .await;
        wait_until("the event to get a feed_seq", || async {
            let unpublished: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM events.outbox WHERE type = $1 AND feed_seq IS NULL",
            )
            .bind(WIDGET_CREATED)
            .fetch_one(t.test.admin())
            .await
            .unwrap();
            let published: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM events.outbox WHERE type = $1 AND feed_seq IS NOT NULL",
            )
            .bind(WIDGET_CREATED)
            .fetch_one(t.test.admin())
            .await
            .unwrap();
            unpublished == 0 && published == 1
        })
        .await;
    })
    .await;
    result.unwrap();
}

#[tokio::test]
async fn a_queue_list_serves_only_those_queues() {
    let t = ready().await;
    let other = t
        .app
        .jobs
        .queues()
        .into_iter()
        .map(|q| q.name)
        .find(|name| *name != "maintenance")
        .unwrap();
    enqueue(
        &t,
        JobDraft::new("graph.mentions.rederive", &serde_json::json!({})).queue(other),
    )
    .await;
    enqueue(
        &t,
        JobDraft::new("jobs.purge", &serde_json::json!({})).queue("maintenance"),
    )
    .await;

    let opts = WorkerOptions {
        queues: vec!["maintenance".to_owned()],
        ..options()
    };
    let (result, _) = run_with(&t, opts, |_| async {
        wait_until("the maintenance job", || async {
            job_states(&t, "jobs.purge").await == ["completed"]
        })
        .await;
        // The other queue is not served: give it a few poll intervals and look again.
        tokio::time::sleep(Duration::from_millis(800)).await;
        assert_eq!(
            job_states(&t, "graph.mentions.rederive").await,
            ["available"]
        );
    })
    .await;
    result.unwrap();
}

#[tokio::test]
async fn the_idempotency_purge_job_deletes_expired_keys_and_keeps_live_ones() {
    let t = ready().await;
    // Three expired keys and one live key, relative to the app's (manual) clock.
    let now = t.clock.now().as_jiff().as_second();
    for (n, expires_in) in [(1_u128, -172_800_i64), (2, -172_800), (3, -1), (4, 172_800)] {
        sqlx::query(
            "INSERT INTO api.idempotency (principal_id, key, method, path, request_hash, state, \
             attempt, access_fingerprint, created_at, updated_at, expires_at) \
             VALUES ($1, $2, 'POST', '/x', '\\x00', 'in_progress', $1, 'fp-fictional', \
             to_timestamp($3), to_timestamp($3), to_timestamp($4))",
        )
        .bind(uuid::Uuid::from_u128(n))
        .bind(format!("key-{n}"))
        .bind((now - 259_200) as f64)
        .bind((now + expires_in) as f64)
        .execute(t.test.admin())
        .await
        .unwrap();
    }
    enqueue(
        &t,
        JobDraft::new("http.idempotency.purge", &serde_json::json!({})).queue("maintenance"),
    )
    .await;
    let (result, _) = run_with(&t, options(), |_| async {
        wait_until("the purge job", || async {
            job_states(&t, "http.idempotency.purge").await == ["completed"]
        })
        .await;
    })
    .await;
    result.unwrap();
    let left: Vec<String> = sqlx::query_scalar("SELECT key FROM api.idempotency ORDER BY key")
        .fetch_all(t.test.admin())
        .await
        .unwrap();
    assert_eq!(left, ["key-4"]);
}

#[tokio::test]
async fn an_unknown_queue_fails_at_start_and_nothing_runs() {
    let t = ready().await;
    let opts = WorkerOptions {
        queues: vec!["maintenance".to_owned(), "nope".to_owned()],
        ..options()
    };
    let error = worker::run(&t.app, opts, CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, WorkerError::UnknownQueue(q) if q == "nope"),
        "{error}"
    );
    assert!(singleton_names(&t).await.is_empty());
}

// ------------------------------------------------------------------------------ supervision

#[tokio::test]
async fn a_failing_task_cancels_its_siblings_and_is_the_result() {
    let t = ready().await;
    let boom = Task::new("boom", |token: CancellationToken| async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = token;
        Err::<(), _>("injected failure")
    });
    let opts = WorkerOptions {
        extra_tasks: vec![boom],
        ..options()
    };
    let token = CancellationToken::new();
    let error = tokio::time::timeout(CAP, worker::run(&t.app, opts, token.clone()))
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        matches!(&error, WorkerError::Supervise(SuperviseError::Failed { task, error })
            if task == "boom" && error == "injected failure"),
        "{error}"
    );
    assert!(token.is_cancelled());
    // The siblings drained and released their leases.
    let now = t.clock.now().as_jiff().as_second();
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs.singleton WHERE extract(epoch FROM lease_until) > $1",
    )
    .bind(now as f64)
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(live, 0);
}

#[tokio::test]
async fn a_panicking_task_cancels_its_siblings_and_is_the_result() {
    let t = ready().await;
    let panics = Task::new("panics", |_token: CancellationToken| async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        panic!("injected panic");
        #[allow(unreachable_code)]
        Ok::<(), String>(())
    });
    let opts = WorkerOptions {
        extra_tasks: vec![panics],
        ..options()
    };
    let token = CancellationToken::new();
    let error = tokio::time::timeout(CAP, worker::run(&t.app, opts, token.clone()))
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        matches!(&error, WorkerError::Supervise(SuperviseError::Panicked { task }) if task == "panics"),
        "{error}"
    );
    assert!(token.is_cancelled());
}

#[tokio::test]
async fn a_task_that_ignores_cancellation_is_aborted_after_the_drain_timeout() {
    let token = CancellationToken::new();
    let stuck = Task::new("stuck", |_token: CancellationToken| async move {
        std::future::pending::<()>().await;
        Ok::<(), String>(())
    });
    let polite = Task::new("polite", |token: CancellationToken| async move {
        token.cancelled().await;
        Ok::<(), String>(())
    });
    let canceller = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        canceller.cancel();
    });
    let started = Instant::now();
    let error = supervise(token, Duration::from_millis(300), vec![stuck, polite])
        .await
        .unwrap_err();
    assert!(
        matches!(&error, SuperviseError::DrainTimeout { tasks } if tasks == &["stuck"]),
        "{error}"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn a_failing_worker_task_stops_the_http_stand_in() {
    let token = CancellationToken::new();
    let stopped = Arc::new(AtomicBool::new(false));
    let flag = stopped.clone();
    let http = Task::new("http", |token: CancellationToken| async move {
        token.cancelled().await;
        flag.store(true, Ordering::SeqCst);
        Ok::<(), String>(())
    });
    let worker_task = Task::new("worker", |_token: CancellationToken| async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        Err::<(), _>("worker down")
    });
    let error = supervise(
        token.clone(),
        Duration::from_secs(5),
        vec![http, worker_task],
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&error, SuperviseError::Failed { task, .. } if task == "worker"),
        "{error}"
    );
    assert!(
        stopped.load(Ordering::SeqCst),
        "the http stand-in was cancelled"
    );
    assert!(token.is_cancelled());
}

#[tokio::test]
async fn a_failing_http_stand_in_stops_the_worker_tasks() {
    let token = CancellationToken::new();
    let stopped = Arc::new(AtomicBool::new(false));
    let flag = stopped.clone();
    let worker_task = Task::new("worker", |token: CancellationToken| async move {
        token.cancelled().await;
        flag.store(true, Ordering::SeqCst);
        Ok::<(), String>(())
    });
    let http = Task::new("http", |_token: CancellationToken| async move {
        Err::<(), _>("listener down")
    });
    let error = supervise(token, Duration::from_secs(5), vec![worker_task, http])
        .await
        .unwrap_err();
    assert!(
        matches!(&error, SuperviseError::Failed { task, .. } if task == "http"),
        "{error}"
    );
    assert!(stopped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_task_that_returns_early_without_an_error_is_a_failure() {
    let token = CancellationToken::new();
    let early = Task::new("early", |_token: CancellationToken| async move {
        Ok::<(), String>(())
    });
    let error = supervise(token, Duration::from_secs(5), vec![early])
        .await
        .unwrap_err();
    assert!(
        matches!(&error, SuperviseError::Exited { task } if task == "early"),
        "{error}"
    );
}

#[tokio::test]
async fn tasks_that_stop_on_cancellation_end_cleanly() {
    let token = CancellationToken::new();
    let task = Task::new("polite", |token: CancellationToken| async move {
        token.cancelled().await;
        Ok::<(), String>(())
    });
    let canceller = token.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        canceller.cancel();
    });
    supervise(token, Duration::from_secs(5), vec![task])
        .await
        .unwrap();
}

/// A1: with the app's own wiring an idle worker sends no per-queue probe, and an enqueued job is
/// started by its wake (a few seconds at most), long before the 10 s fallback poll.
#[tokio::test]
async fn an_idle_worker_does_not_probe_and_an_enqueue_wakes_it() {
    let t = ready().await;
    let probes = |statements: &[String]| {
        statements
            .iter()
            .filter(|s| s.contains("job_next_due("))
            .count()
    };
    let (result, _) = run_with(&t, options(), |_| async {
        wait_until("the listener connection", || async {
            let n: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND application_name = $1",
            )
            .bind(wrapt_events::feed::LISTENER_APPLICATION_NAME)
            .fetch_one(t.test.admin())
            .await
            .unwrap();
            n == 1
        })
        .await;
        // The start-up wakes and the first claim rounds settle.
        tokio::time::sleep(Duration::from_secs(2)).await;

        let window = wrapt_testkit::statements::capture();
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        let statements = window.finish();
        assert_eq!(
            probes(&statements),
            0,
            "an idle window probed: {statements:#?}"
        );

        let started = Instant::now();
        enqueue(
            &t,
            JobDraft::new("graph.mentions.rederive", &serde_json::json!({})),
        )
        .await;
        wait_until("the job to complete", || async {
            job_states(&t, "graph.mentions.rederive").await == ["completed"]
        })
        .await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the job waited for the fallback poll: {:?}",
            started.elapsed()
        );
    })
    .await;
    result.unwrap();
}
