//! The scheduler (plan D12, T12): due schedules become jobs, once per fire, under the misfire
//! and overlap policies. The manual clock decides every scheduling question; real time is only
//! used by `eventually`-style polls with a generous cap.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use support::fixtures::{CAP_SECS, eventually};
use support::log;
use support::sched::{SEnv, sched, senv, ts};
use tokio::sync::oneshot;
use wrapt_jobs::{Misfire, Overlap, SchedulerConfig, SingletonConfig, Singletons, StaticSchedule};

const UTC: &str = "UTC";

/// A UTC schedule `name` that fires every minute with the given policies.
fn minutely(name: &'static str, misfire: Misfire, overlap: Overlap) -> StaticSchedule {
    sched(name, "* * * * *", UTC, misfire, overlap)
}

async fn count_jobs(env: &SEnv) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM jobs.job")
        .fetch_one(env.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_due_schedule_enqueues_one_job_and_advances() {
    let s = StaticSchedule {
        queue: Some("llm"),
        args: json!({"scope": "all", "n": 7}),
        ..minutely("t.digest", Misfire::RunOnce, Overlap::Skip)
    };
    let env = senv("2026-06-10T09:00:30Z", vec![s]).await;
    let id = env.schedule_id("t.digest").await;
    assert_eq!(
        env.state_of("t.digest").await.next_run_at,
        ts("2026-06-10T09:01:00Z")
    );

    // Not due yet.
    let report = env.scheduler().tick().await.unwrap();
    assert_eq!((report.processed, report.fired), (0, 0));
    assert_eq!(count_jobs(&env).await, 0);

    env.set_clock("2026-06-10T09:01:00Z");
    let report = env.scheduler().tick().await.unwrap();
    assert_eq!((report.processed, report.fired), (1, 1));
    let jobs = env.jobs_of("t.digest").await;
    assert_eq!(jobs.len(), 1);
    let job = &jobs[0];
    assert_eq!((job.kind.as_str(), job.queue.as_str()), ("fx.ok", "llm"));
    assert_eq!(job.args, json!({"scope": "all", "n": 7}));
    assert_eq!(job.state, "available");
    assert_eq!(job.unique_key, format!("sched:{id}:2026-06-10T09:01:00"));
    let row = env.state_of("t.digest").await;
    assert_eq!(job.actor, row.actor, "the job acts as the schedule's actor");
    assert_eq!(job.actor["type"], "system");
    assert_eq!(row.last_fire_local.as_deref(), Some("2026-06-10T09:01:00"));
    assert_eq!(row.last_run_at, Some(ts("2026-06-10T09:01:00Z")));
    assert_eq!(row.next_fire_local, "2026-06-10T09:02:00");
    assert_eq!(row.next_run_at, ts("2026-06-10T09:02:00Z"));

    // A second tick at the same instant has nothing to do.
    let report = env.scheduler().tick().await.unwrap();
    assert_eq!((report.processed, report.fired), (0, 0));
    assert_eq!(count_jobs(&env).await, 1);
}

#[tokio::test]
async fn a_job_without_a_schedule_queue_runs_on_its_kinds_queue() {
    let env = senv(
        "2026-06-10T09:00:30Z",
        vec![minutely("t.plain", Misfire::RunOnce, Overlap::Skip)],
    )
    .await;
    env.set_clock("2026-06-10T09:01:00Z");
    env.scheduler().tick().await.unwrap();
    assert_eq!(env.jobs_of("t.plain").await[0].queue, "default");
}

#[tokio::test]
async fn a_disabled_schedule_never_fires() {
    let env = senv(
        "2026-06-10T09:00:30Z",
        vec![minutely("t.off", Misfire::RunOnce, Overlap::Skip)],
    )
    .await;
    sqlx::query("UPDATE jobs.schedule SET enabled = false WHERE name = 't.off'")
        .execute(env.admin())
        .await
        .unwrap();
    env.set_clock("2026-06-10T10:00:00Z");
    let report = env.scheduler().tick().await.unwrap();
    assert_eq!(report.processed, 0);
    assert_eq!(count_jobs(&env).await, 0);
}

#[tokio::test]
async fn four_schedulers_on_four_pools_enqueue_each_fire_exactly_once() {
    // `queue` overlap and no unique-key help: a second enqueue would show as a second job or as
    // a second processed row.
    let env = senv(
        "2026-06-10T09:00:30Z",
        vec![minutely("t.race", Misfire::RunOnce, Overlap::Queue)],
    )
    .await;
    let schedulers: Vec<_> = (0..4)
        .map(|_| env.scheduler_on(env.extra_db(), SchedulerConfig::default()))
        .collect();
    for minute in 1..=20 {
        env.set_clock(&format!("2026-06-10T09:{minute:02}:00Z"));
        let (a, b, c, d) = tokio::join!(
            schedulers[0].tick(),
            schedulers[1].tick(),
            schedulers[2].tick(),
            schedulers[3].tick(),
        );
        let reports = [a.unwrap(), b.unwrap(), c.unwrap(), d.unwrap()];
        let processed: u32 = reports.iter().map(|r| r.processed).sum();
        let fired: u32 = reports.iter().map(|r| r.fired).sum();
        assert_eq!((processed, fired), (1, 1), "minute {minute}");
    }
    let keys = env.keys_of("t.race").await;
    assert_eq!(keys.len(), 20);
    let distinct: std::collections::BTreeSet<_> = keys.iter().collect();
    assert_eq!(distinct.len(), 20);
}

#[tokio::test]
async fn a_stale_scheduler_does_not_fire_again_after_the_first_fire_completed() {
    let env = senv(
        "2026-06-10T09:00:30Z",
        vec![minutely("t.stale", Misfire::RunOnce, Overlap::Queue)],
    )
    .await;
    let first = env.scheduler();
    let stale = env.scheduler_on(env.extra_db(), SchedulerConfig::default());
    env.set_clock("2026-06-10T09:01:00Z");
    assert_eq!(first.tick().await.unwrap().fired, 1);
    // The job ran to completion at once, so no non-final job is left to guard a second fire.
    let job = env.jobs_of("t.stale").await.remove(0);
    env.set_job_state(job.id, "completed").await;
    let report = stale.tick().await.unwrap();
    assert_eq!((report.processed, report.fired), (0, 0));
    assert_eq!(env.jobs_of("t.stale").await.len(), 1);
}

#[tokio::test]
async fn after_a_three_hour_downtime_run_once_fires_once_and_skip_fires_none() {
    let hourly = |name, misfire| sched(name, "0 * * * *", "Europe/Berlin", misfire, Overlap::Queue);
    let env = senv(
        "2026-06-10T09:30:00Z",
        vec![
            hourly("t.once", Misfire::RunOnce),
            hourly("t.skip", Misfire::Skip),
        ],
    )
    .await;
    // Due at 10:00Z (12:00 CEST); the scheduler was down until 13:30Z (15:30 CEST).
    env.set_clock("2026-06-10T13:30:00Z");
    let report = env.scheduler().tick().await.unwrap();
    assert_eq!(
        (report.processed, report.fired, report.skipped_misfire),
        (2, 1, 1)
    );
    assert_eq!(env.keys_of("t.once").await, ["2026-06-10T15:00:00"]);
    assert!(env.keys_of("t.skip").await.is_empty());
    for name in ["t.once", "t.skip"] {
        let row = env.state_of(name).await;
        assert_eq!(row.last_fire_local.as_deref(), Some("2026-06-10T15:00:00"));
        assert_eq!(row.next_fire_local, "2026-06-10T16:00:00");
        assert_eq!(row.next_run_at, ts("2026-06-10T14:00:00Z"));
    }
    assert!(env.state_of("t.skip").await.last_run_at.is_none());

    // Both resume on the next hour.
    env.set_clock("2026-06-10T14:00:00Z");
    assert_eq!(env.scheduler().tick().await.unwrap().fired, 2);
    assert_eq!(
        env.keys_of("t.once").await,
        ["2026-06-10T15:00:00", "2026-06-10T16:00:00"]
    );
    assert_eq!(env.keys_of("t.skip").await, ["2026-06-10T16:00:00"]);
}

#[tokio::test]
async fn a_tick_inside_the_grace_fires_a_skip_schedule() {
    let env = senv(
        "2026-06-10T09:00:30Z",
        vec![minutely("t.grace", Misfire::Skip, Overlap::Skip)],
    )
    .await;
    env.set_clock("2026-06-10T09:01:30Z");
    assert_eq!(env.scheduler().tick().await.unwrap().fired, 1);
    assert_eq!(env.keys_of("t.grace").await, ["2026-06-10T09:01:00"]);
    // Past the grace it does not.
    env.set_clock("2026-06-10T09:03:01Z");
    let report = env.scheduler().tick().await.unwrap();
    assert_eq!((report.fired, report.skipped_misfire), (0, 1));
}

/// Fires the schedule once at the next minute and returns the job.
async fn fire_next(env: &SEnv, name: &str, at: &str) -> support::sched::FiredJob {
    env.set_clock(at);
    let before = env.jobs_of(name).await.len();
    env.scheduler().tick().await.unwrap();
    let jobs = env.jobs_of(name).await;
    assert_eq!(jobs.len(), before + 1, "a job was enqueued at {at}");
    jobs.into_iter()
        .find(|j| j.unique_key.ends_with(&at.replace('Z', "")))
        .unwrap()
}

#[tokio::test]
async fn overlap_skip_enqueues_nothing_while_the_previous_job_runs() {
    let env = senv(
        "2026-06-10T09:00:30Z",
        vec![minutely("t.skip", Misfire::RunOnce, Overlap::Skip)],
    )
    .await;
    let first = fire_next(&env, "t.skip", "2026-06-10T09:01:00Z").await;
    env.set_job_state(first.id, "running").await;
    env.set_clock("2026-06-10T09:02:00Z");
    let report = env.scheduler().tick().await.unwrap();
    assert_eq!(
        (report.processed, report.fired, report.skipped_overlap),
        (1, 0, 1)
    );
    assert_eq!(env.jobs_of("t.skip").await.len(), 1);
    // The occurrence was consumed all the same.
    let row = env.state_of("t.skip").await;
    assert_eq!(row.last_fire_local.as_deref(), Some("2026-06-10T09:02:00"));
    assert_eq!(row.next_fire_local, "2026-06-10T09:03:00");
    // Once the job is final the next occurrence fires.
    env.set_job_state(first.id, "completed").await;
    env.set_clock("2026-06-10T09:03:00Z");
    assert_eq!(env.scheduler().tick().await.unwrap().fired, 1);
    assert_eq!(env.jobs_of("t.skip").await.len(), 2);
}

#[tokio::test]
async fn overlap_queue_enqueues_a_second_job() {
    let env = senv(
        "2026-06-10T09:00:30Z",
        vec![minutely("t.queue", Misfire::RunOnce, Overlap::Queue)],
    )
    .await;
    let first = fire_next(&env, "t.queue", "2026-06-10T09:01:00Z").await;
    env.set_job_state(first.id, "running").await;
    env.set_clock("2026-06-10T09:02:00Z");
    assert_eq!(env.scheduler().tick().await.unwrap().fired, 1);
    let jobs = env.jobs_of("t.queue").await;
    assert_eq!(jobs.len(), 2);
    assert!(jobs.iter().all(|j| !j.cancel_requested));
}

#[tokio::test]
async fn overlap_cancel_previous_cancels_pending_and_requests_cancellation_of_running() {
    let env = senv(
        "2026-06-10T09:00:30Z",
        vec![minutely(
            "t.cancel",
            Misfire::RunOnce,
            Overlap::CancelPrevious,
        )],
    )
    .await;
    let running = fire_next(&env, "t.cancel", "2026-06-10T09:01:00Z").await;
    env.set_job_state(running.id, "running").await;
    // A second, pending job of the same schedule (an earlier `queue` period, say).
    sqlx::query(
        "INSERT INTO jobs.job (id, queue, kind, args, state, attempt, max_attempts, run_at, \
           schedule_name, unique_key, actor, correlation_id, created_at, updated_at) \
         SELECT $1, 'default', 'fx.ok', '{}', 'available', 0, 3, now(), 't.cancel', 'manual:1', \
           actor, $1, now(), now() FROM jobs.schedule WHERE name = 't.cancel'",
    )
    .bind(uuid::Uuid::now_v7())
    .execute(env.admin())
    .await
    .unwrap();
    env.set_clock("2026-06-10T09:02:00Z");
    let report = env.scheduler().tick().await.unwrap();
    assert_eq!((report.fired, report.cancelled_previous), (1, 2));
    let jobs = env.jobs_of("t.cancel").await;
    assert_eq!(jobs.len(), 3);
    let by_state = |state: &str| jobs.iter().filter(|j| j.state == state).count();
    assert_eq!(
        (
            by_state("available"),
            by_state("cancelled"),
            by_state("running")
        ),
        (1, 1, 1)
    );
    let old = jobs.iter().find(|j| j.id == running.id).unwrap();
    assert!(old.cancel_requested && old.state == "running");
    let fresh = jobs.iter().find(|j| j.state == "available").unwrap();
    assert!(!fresh.cancel_requested);
}

/// Runs a `cancel_previous` tick at 09:02 while a worker's outcome for the schedule's running
/// job (`outcome_sql`, applied by an admin transaction) is written but not yet committed. The
/// tick must be waiting on that row lock before the outcome commits.
async fn tick_across_a_concurrent_outcome(outcome_sql: &'static str) -> (SEnv, uuid::Uuid) {
    let env = senv(
        "2026-06-10T09:00:30Z",
        vec![minutely(
            "t.race",
            Misfire::RunOnce,
            Overlap::CancelPrevious,
        )],
    )
    .await;
    let running = fire_next(&env, "t.race", "2026-06-10T09:01:00Z").await;
    env.set_job_state(running.id, "running").await;
    env.set_clock("2026-06-10T09:02:00Z");

    let mut outcome = env.admin().begin().await.unwrap();
    sqlx::query(outcome_sql)
        .bind(running.id)
        .execute(&mut *outcome)
        .await
        .unwrap();

    let scheduler = env.scheduler();
    let tick = tokio::spawn(async move { scheduler.tick().await.unwrap() });
    // The tick is blocked on the uncommitted row (no fixed sleep: poll the lock wait).
    eventually(CAP_SECS, || async {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
               WHERE datname = current_database() AND wait_event_type = 'Lock' \
                 AND pid <> pg_backend_pid())",
        )
        .fetch_one(env.admin())
        .await
        .unwrap()
    })
    .await;
    assert!(!tick.is_finished(), "the tick waits for the row lock");
    outcome.commit().await.unwrap();
    let report = tokio::time::timeout(Duration::from_secs(CAP_SECS), tick)
        .await
        .expect("the tick finishes once the outcome commits")
        .unwrap();
    assert_eq!(report.fired, 1);
    assert_eq!(count_jobs(&env).await, 2, "exactly one new job");
    (env, running.id)
}

#[tokio::test]
async fn cancel_previous_cancels_a_job_requeued_while_the_tick_waits() {
    // A worker's `Retryable`/`Snooze` outcome: back to the queue, lease cleared.
    let (env, id) = tick_across_a_concurrent_outcome(
        "UPDATE jobs.job SET state = 'retryable', worker_id = NULL, lease_until = NULL, \
           run_at = now() + interval '1 hour', updated_at = now() WHERE id = $1",
    )
    .await;
    let jobs = env.jobs_of("t.race").await;
    let old = jobs.iter().find(|j| j.id == id).unwrap();
    assert_eq!(old.state, "cancelled");
    let finished_at: bool =
        sqlx::query_scalar("SELECT finished_at IS NOT NULL FROM jobs.job WHERE id = $1")
            .bind(id)
            .fetch_one(env.admin())
            .await
            .unwrap();
    assert!(finished_at, "the cancelled job has finished_at");
    let others: Vec<_> = jobs.iter().filter(|j| j.id != id).collect();
    assert_eq!(others.len(), 1);
    assert_eq!(others[0].state, "available");
    assert!(!others[0].cancel_requested);
}

#[tokio::test]
async fn cancel_previous_leaves_a_job_that_completed_while_the_tick_waits() {
    let (env, id) = tick_across_a_concurrent_outcome(
        "UPDATE jobs.job SET state = 'completed', worker_id = NULL, lease_until = NULL, \
           finished_at = now(), updated_at = now() WHERE id = $1",
    )
    .await;
    let jobs = env.jobs_of("t.race").await;
    let old = jobs.iter().find(|j| j.id == id).unwrap();
    assert_eq!(old.state, "completed");
    assert!(!old.cancel_requested);
}

#[tokio::test]
async fn unknown_kinds_do_not_starve_known_ones() {
    let env = senv(
        "2026-06-10T09:00:30Z",
        vec![minutely("t.known", Misfire::RunOnce, Overlap::Skip)],
    )
    .await;
    // 150 due schedules of a kind this binary does not register, all due before the known one.
    sqlx::query(
        "INSERT INTO jobs.schedule (id, name, source, cron, timezone, kind, args, enabled, \
           misfire, overlap, next_run_at, next_fire_local, actor, created_at, updated_at) \
         SELECT gen_random_uuid(), 'other.s' || n, 'dynamic', '* * * * *', 'UTC', \
           'other.kind', '{}', true, 'run_once', 'skip', \
           '2026-06-10T08:00:00Z'::timestamptz + n * interval '1 second', \
           '2026-06-10T08:00:00', '{\"type\":\"system\"}', now(), now() \
         FROM generate_series(1, 150) n",
    )
    .execute(env.admin())
    .await
    .unwrap();
    let before = support::snapshot(env.admin(), "jobs.schedule").await;
    let logs = log::capture();
    env.set_clock("2026-06-10T09:01:00Z");
    let scheduler = env.scheduler_with(SchedulerConfig {
        batch: 100,
        ..SchedulerConfig::default()
    });
    let report = scheduler.tick().await.unwrap();
    assert_eq!((report.processed, report.fired), (1, 1));
    assert_eq!(env.keys_of("t.known").await, ["2026-06-10T09:01:00"]);
    // The unknown ones were not touched or locked: the rows are as they were.
    let after = support::snapshot(env.admin(), "jobs.schedule").await;
    let changed = before.iter().filter(|r| !after.contains(r)).count();
    assert_eq!(changed, 1, "only the known schedule changed");
    let due_unknown: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs.schedule WHERE kind = 'other.kind' AND next_run_at <= $1",
    )
    .bind(ts("2026-06-10T09:01:00Z"))
    .fetch_one(env.admin())
    .await
    .unwrap();
    assert_eq!(due_unknown, 150);
    // Logged at warn, once a minute at most.
    let warns = |logs: &log::Capture| {
        logs.events()
            .into_iter()
            .filter(|e| e.level == tracing::Level::WARN && e.text.contains("unknown=150"))
            .count()
    };
    assert_eq!(warns(&logs), 1);
    scheduler.tick().await.unwrap();
    assert_eq!(warns(&logs), 1, "not again within a minute");
    env.set_clock("2026-06-10T09:02:01Z");
    scheduler.tick().await.unwrap();
    assert_eq!(warns(&logs), 2, "again after a minute");
}

#[tokio::test]
async fn a_thirty_day_outage_fires_once_in_one_quick_tick() {
    let env = senv(
        "2026-06-10T09:00:30Z",
        vec![
            minutely("t.minutely", Misfire::RunOnce, Overlap::Queue),
            sched(
                "t.hourly",
                "0 * * * *",
                UTC,
                Misfire::RunOnce,
                Overlap::Queue,
            ),
        ],
    )
    .await;
    env.set_clock("2026-07-10T09:00:30Z");
    let started = Instant::now();
    let report = env.scheduler().tick().await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "one constant-work tick"
    );
    assert_eq!((report.processed, report.fired), (2, 2));
    assert_eq!(env.keys_of("t.minutely").await, ["2026-07-10T09:00:00"]);
    assert_eq!(env.keys_of("t.hourly").await, ["2026-07-10T09:00:00"]);
    assert_eq!(
        env.state_of("t.minutely").await.next_run_at,
        ts("2026-07-10T09:01:00Z")
    );
    assert_eq!(
        env.state_of("t.hourly").await.next_run_at,
        ts("2026-07-10T10:00:00Z")
    );
    // The next tick fires the next minute normally, and only the minutely schedule.
    env.set_clock("2026-07-10T09:01:00Z");
    let report = env.scheduler().tick().await.unwrap();
    assert_eq!((report.processed, report.fired), (1, 1));
    assert_eq!(
        env.keys_of("t.minutely").await,
        ["2026-07-10T09:00:00", "2026-07-10T09:01:00"]
    );
}

fn quarter(name: &'static str, misfire: Misfire) -> StaticSchedule {
    sched(
        name,
        "*/15 * * * *",
        "Europe/Berlin",
        misfire,
        Overlap::Queue,
    )
}

#[tokio::test]
async fn a_restart_in_the_repeated_hour_fires_the_latest_first_pass_slot_or_nothing() {
    for (misfire, expected) in [
        (Misfire::RunOnce, vec!["2026-10-25T02:45:00"]),
        (Misfire::Skip, vec![]),
    ] {
        let env = senv("2026-10-25T00:20:00Z", vec![quarter("t.fold", misfire)]).await;
        // Last consumed 02:30 CEST; 02:45 CEST (00:45Z) is due, but the scheduler was down until
        // 02:05 CET (01:05Z), the second pass of the repeated hour.
        env.set_position(
            "t.fold",
            Some("2026-10-25T02:30:00"),
            "2026-10-25T02:45:00",
            "2026-10-25T00:45:00Z",
        )
        .await;
        env.set_clock("2026-10-25T01:05:00Z");
        let report = env.scheduler().tick().await.unwrap();
        assert_eq!(report.processed, 1);
        assert_eq!(env.keys_of("t.fold").await, expected, "{misfire:?}");
        let row = env.state_of("t.fold").await;
        assert_eq!(row.last_fire_local.as_deref(), Some("2026-10-25T02:45:00"));
        assert_eq!(row.next_fire_local, "2026-10-25T03:00:00");
        assert_eq!(row.next_run_at, ts("2026-10-25T02:00:00Z"), "03:00 CET");
        // Nothing fires for a repeated wall-clock time; 03:00 CET is next.
        env.set_clock("2026-10-25T01:50:00Z");
        assert_eq!(env.scheduler().tick().await.unwrap().processed, 0);
        env.set_clock("2026-10-25T02:00:00Z");
        assert_eq!(env.scheduler().tick().await.unwrap().fired, 1);
        let mut all = expected.clone();
        all.push("2026-10-25T03:00:00");
        assert_eq!(env.keys_of("t.fold").await, all);
    }
}

#[tokio::test]
async fn a_restart_in_the_first_pass_within_the_grace_fires_normally() {
    for misfire in [Misfire::RunOnce, Misfire::Skip] {
        let env = senv("2026-10-24T23:50:00Z", vec![quarter("t.first", misfire)]).await;
        env.set_position(
            "t.first",
            Some("2026-10-25T02:00:00"),
            "2026-10-25T02:15:00",
            "2026-10-25T00:15:00Z",
        )
        .await;
        env.set_clock("2026-10-25T00:15:30Z"); // 02:15:30 CEST
        assert_eq!(
            env.scheduler().tick().await.unwrap().fired,
            1,
            "{misfire:?}"
        );
        assert_eq!(env.keys_of("t.first").await, ["2026-10-25T02:15:00"]);
        let row = env.state_of("t.first").await;
        assert_eq!(row.next_fire_local, "2026-10-25T02:30:00");
        assert_eq!(row.next_run_at, ts("2026-10-25T00:30:00Z"), "02:30 CEST");
    }
}

#[tokio::test]
async fn run_ticks_by_itself_and_stops_on_shutdown() {
    let env = senv(
        "2026-06-10T09:00:30Z",
        vec![minutely("t.run", Misfire::RunOnce, Overlap::Queue)],
    )
    .await;
    env.set_clock("2026-06-10T09:01:00Z");
    let scheduler = env.scheduler_with(SchedulerConfig {
        tick: Duration::from_millis(10),
        ..SchedulerConfig::default()
    });
    let (stop, rx) = oneshot::channel::<()>();
    let run = tokio::spawn(scheduler.run(async move {
        let _ = rx.await;
    }));
    eventually(CAP_SECS, || async { env.jobs_of("t.run").await.len() == 1 }).await;
    // The clock moves on and the running scheduler picks the next minute up.
    env.set_clock("2026-06-10T09:02:00Z");
    eventually(CAP_SECS, || async { env.jobs_of("t.run").await.len() == 2 }).await;
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(CAP_SECS), run)
        .await
        .expect("the scheduler did not stop")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn run_ticks_again_at_once_while_batches_are_full() {
    let names = ["t.b1", "t.b2", "t.b3", "t.b4", "t.b5"];
    let env = senv(
        "2026-06-10T09:00:30Z",
        names
            .iter()
            .map(|n| minutely(n, Misfire::RunOnce, Overlap::Skip))
            .collect(),
    )
    .await;
    env.set_clock("2026-06-10T09:01:00Z");
    // A tick interval of an hour: only the full-batch rule can get five schedules through
    // batches of two.
    let scheduler = env.scheduler_with(SchedulerConfig {
        tick: Duration::from_secs(3600),
        batch: 2,
        ..SchedulerConfig::default()
    });
    let (stop, rx) = oneshot::channel::<()>();
    let run = tokio::spawn(scheduler.run(async move {
        let _ = rx.await;
    }));
    eventually(CAP_SECS, || async { count_jobs(&env).await == 5 }).await;
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(CAP_SECS), run)
        .await
        .expect("the scheduler did not stop")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn run_as_singleton_fires_under_the_scheduler_lease() {
    let env = senv(
        "2026-06-10T09:00:30Z",
        vec![minutely("t.single", Misfire::RunOnce, Overlap::Queue)],
    )
    .await;
    env.set_clock("2026-06-10T09:01:00Z");
    let clock: Arc<dyn wrapt_core::time::Clock> = env.clock.clone();
    let singletons = Singletons::new(
        env.db.clone(),
        support::system_cx(env.clock.clone()),
        clock,
        SingletonConfig {
            holder: "scheduler-test".to_owned(),
            ttl: Duration::from_secs(600),
            heartbeat: Duration::from_secs(60),
            poll: Duration::from_millis(20),
        },
    );
    let scheduler = env.scheduler_with(SchedulerConfig {
        tick: Duration::from_millis(10),
        ..SchedulerConfig::default()
    });
    let (stop, rx) = oneshot::channel::<()>();
    let run = {
        let singletons = singletons.clone();
        tokio::spawn(async move {
            scheduler
                .run_as_singleton(&singletons, async move {
                    let _ = rx.await;
                })
                .await
        })
    };
    eventually(CAP_SECS, || async {
        env.jobs_of("t.single").await.len() == 1
    })
    .await;
    let rows = singletons.list().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].name.as_str(), rows[0].holder.as_str()),
        ("jobs.scheduler", "scheduler-test")
    );
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(CAP_SECS), run)
        .await
        .expect("the scheduler did not stop")
        .unwrap()
        .unwrap();
}
