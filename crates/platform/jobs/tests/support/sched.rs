//! Scheduler test environment: a manual clock set to a chosen instant, the fixture registry with
//! the given static schedules reconciled, and helpers to read schedules and jobs.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use sqlx::{PgPool, Row};
use wrapt_core::time::{ManualClock, Timestamp};
use wrapt_db::Db;
use wrapt_jobs::{
    Generation, Jobs, Misfire, Overlap, Scheduler, SchedulerConfig, StaticSchedule, TickReport,
};
use wrapt_testkit::TestDb;

use super::{builder, db, schedule, system_cx};

pub struct SEnv {
    pub test: TestDb,
    pub db: Db,
    pub clock: Arc<ManualClock>,
    pub jobs: Jobs,
}

pub fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

/// A static schedule of kind `fx.ok` in `zone`.
pub fn sched(
    name: &'static str,
    cron: &'static str,
    zone: &'static str,
    misfire: Misfire,
    overlap: Overlap,
) -> StaticSchedule {
    StaticSchedule {
        timezone: zone,
        misfire,
        overlap,
        ..schedule(name, "fx.ok", cron)
    }
}

/// The clock starts at `start`; `schedules` are reconciled at that instant.
pub async fn senv(start: &str, schedules: Vec<StaticSchedule>) -> SEnv {
    let test = TestDb::new().await.unwrap();
    let clock = Arc::new(ManualClock::new(ts(start)));
    let mut b = builder(clock.clone());
    for s in schedules {
        b = b.schedule(s);
    }
    let jobs = b.build().unwrap();
    let db = db(&test);
    jobs.sync(&db, &system_cx(clock.clone()), Generation(1))
        .await
        .unwrap();
    SEnv {
        test,
        db,
        clock,
        jobs,
    }
}

impl SEnv {
    pub fn admin(&self) -> &PgPool {
        self.test.admin()
    }

    pub fn scheduler(&self) -> Scheduler {
        self.scheduler_with(SchedulerConfig::default())
    }

    pub fn scheduler_with(&self, config: SchedulerConfig) -> Scheduler {
        self.scheduler_on(self.db.clone(), config)
    }

    pub fn scheduler_on(&self, db: Db, config: SchedulerConfig) -> Scheduler {
        self.jobs
            .scheduler(db, system_cx(self.clock.clone()), config)
    }

    /// Another pool on the same database.
    pub fn extra_db(&self) -> Db {
        Db::from_pool(
            Db::pool_options(4, Duration::from_secs(30))
                .connect_lazy_with(self.test.connect_options()),
            Duration::from_secs(60),
        )
    }

    pub fn set_clock(&self, at: &str) {
        self.clock.set(ts(at));
    }

    pub async fn schedule_id(&self, name: &str) -> uuid::Uuid {
        sqlx::query_scalar("SELECT id FROM jobs.schedule WHERE name = $1")
            .bind(name)
            .fetch_one(self.admin())
            .await
            .unwrap()
    }

    pub async fn state_of(&self, name: &str) -> SchedRow {
        let r = sqlx::query(
            "SELECT next_run_at, next_fire_local, last_fire_local, last_run_at, actor \
             FROM jobs.schedule WHERE name = $1",
        )
        .bind(name)
        .fetch_one(self.admin())
        .await
        .unwrap();
        SchedRow {
            next_run_at: r.get("next_run_at"),
            next_fire_local: r.get("next_fire_local"),
            last_fire_local: r.get("last_fire_local"),
            last_run_at: r.get("last_run_at"),
            actor: r.get("actor"),
        }
    }

    /// Jobs fired by schedule `name`, oldest key first.
    pub async fn jobs_of(&self, name: &str) -> Vec<FiredJob> {
        sqlx::query(
            "SELECT id, kind, queue, args, state, schedule_name, unique_key, actor, \
               cancel_requested FROM jobs.job WHERE schedule_name = $1 \
             ORDER BY unique_key, id",
        )
        .bind(name)
        .fetch_all(self.admin())
        .await
        .unwrap()
        .into_iter()
        .map(|r| FiredJob {
            id: r.get("id"),
            kind: r.get("kind"),
            queue: r.get("queue"),
            args: r.get("args"),
            state: r.get("state"),
            unique_key: r.get("unique_key"),
            actor: r.get("actor"),
            cancel_requested: r.get("cancel_requested"),
        })
        .collect()
    }

    /// The wall-clock parts of the unique keys of `name`'s jobs, sorted.
    pub async fn keys_of(&self, name: &str) -> Vec<String> {
        let id = self.schedule_id(name).await;
        let prefix = format!("sched:{id}:");
        self.jobs_of(name)
            .await
            .into_iter()
            .map(|j| {
                j.unique_key
                    .strip_prefix(&prefix)
                    .unwrap_or_else(|| panic!("unexpected key {}", j.unique_key))
                    .to_owned()
            })
            .collect()
    }

    pub async fn set_job_state(&self, id: uuid::Uuid, state: &str) {
        sqlx::query(
            "UPDATE jobs.job SET state = $2, worker_id = CASE WHEN $2 = 'running' THEN 'w' END, \
               lease_until = CASE WHEN $2 = 'running' THEN run_at + interval '1 day' END, \
               attempt = CASE WHEN $2 = 'running' THEN 1 ELSE attempt END, \
               finished_at = CASE WHEN $2 IN ('completed', 'cancelled', 'discarded') \
                 THEN run_at END WHERE id = $1",
        )
        .bind(id)
        .bind(state)
        .execute(self.admin())
        .await
        .unwrap();
    }

    /// Sets the schedule's bookkeeping directly, as a restart after downtime would find it.
    pub async fn set_position(&self, name: &str, last: Option<&str>, next_local: &str, next: &str) {
        sqlx::query(
            "UPDATE jobs.schedule SET last_fire_local = $2, next_fire_local = $3, \
               next_run_at = $4 WHERE name = $1",
        )
        .bind(name)
        .bind(last)
        .bind(next_local)
        .bind(ts(next))
        .execute(self.admin())
        .await
        .unwrap();
    }

    /// Steps the clock to each due instant of `name` up to and including `until`, ticking just
    /// before (nothing may fire) and at it (exactly one fire). Returns the reports at the fires.
    pub async fn drive(&self, name: &str, until: &str) -> Vec<TickReport> {
        let until = ts(until);
        let scheduler = self.scheduler();
        let mut reports = Vec::new();
        loop {
            let next = self.state_of(name).await.next_run_at;
            if next > until {
                return reports;
            }
            self.clock.set(Timestamp::from_jiff(
                next.as_jiff()
                    .checked_sub(jiff::SignedDuration::from_secs(1))
                    .unwrap(),
            ));
            let early = scheduler.tick().await.unwrap();
            assert_eq!(early.processed, 0, "nothing is due a second early");
            self.clock.set(next);
            let report = scheduler.tick().await.unwrap();
            assert_eq!((report.processed, report.fired), (1, 1), "at {next}");
            reports.push(report);
        }
    }
}

#[derive(Debug, Clone)]
pub struct SchedRow {
    pub next_run_at: Timestamp,
    pub next_fire_local: String,
    pub last_fire_local: Option<String>,
    pub last_run_at: Option<Timestamp>,
    pub actor: Value,
}

#[derive(Debug, Clone)]
pub struct FiredJob {
    pub id: uuid::Uuid,
    pub kind: String,
    pub queue: String,
    pub args: Value,
    pub state: String,
    pub unique_key: String,
    pub actor: Value,
    pub cancel_requested: bool,
}
