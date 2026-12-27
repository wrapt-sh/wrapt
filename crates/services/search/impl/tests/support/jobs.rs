//! A jobs registry with the search backfill job, over a migrated database.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{Value, json};
use wrapt_core::Ctx;
use wrapt_core::time::ManualClock;
use wrapt_db::{Schema, Tx};
use wrapt_jobs::{Generation, JobDraft, JobId, Jobs, QueueSpec};
use wrapt_search::{Providers, backfill_job, backfill_missing_schedule, backfill_nightly_schedule};
use wrapt_testkit::jobs::{DrainOptions, DrainReport, drain_until_idle};
use wrapt_testkit::{manual_clock, user_ctx};

use super::{Env, env};

pub const FX_WIDGETS: Schema = Schema::new("fx_widgets");

pub struct JobsEnv {
    pub env: Env,
    pub jobs: Jobs,
    pub clock: Arc<ManualClock>,
    generation: u64,
}

/// A database and a `Jobs` handle with queue `bulk`, the backfill job over `providers` and both
/// schedules, reconciled at generation 1.
pub async fn jobs_env(providers: Providers) -> JobsEnv {
    let env = env().await;
    let clock = manual_clock();
    let (spec, handler) = backfill_job(providers);
    let jobs = Jobs::builder(clock.clone())
        .queue(QueueSpec::new("bulk", 2))
        .job_kind(spec, handler)
        .schedule(backfill_missing_schedule())
        .schedule(backfill_nightly_schedule())
        .build()
        .unwrap();
    jobs.sync(
        &env.db,
        &Ctx::system("deploy", clock.clone()),
        Generation(1),
    )
    .await
    .unwrap();
    JobsEnv {
        env,
        jobs,
        clock,
        generation: 1,
    }
}

impl JobsEnv {
    /// Registers the backfill job over another provider set (a later deploy) and reconciles it
    /// at the next generation.
    pub async fn reregister(&mut self, providers: Providers) {
        let (spec, handler) = backfill_job(providers);
        self.generation += 1;
        self.jobs = Jobs::builder(self.clock.clone())
            .queue(QueueSpec::new("bulk", 2))
            .job_kind(spec, handler)
            .schedule(backfill_missing_schedule())
            .schedule(backfill_nightly_schedule())
            .build()
            .unwrap();
        self.jobs
            .sync(
                &self.env.db,
                &Ctx::system("deploy", self.clock.clone()),
                Generation(self.generation),
            )
            .await
            .unwrap();
    }

    /// Enqueues `search.backfill` with `args` in an `fx_widgets` transaction.
    pub async fn enqueue(&self, args: Value) -> JobId {
        let mut tx = Tx::begin(&self.env.db, FX_WIDGETS, &user_ctx(self.clock.clone()))
            .await
            .unwrap();
        let id = self
            .jobs
            .enqueue(&mut tx, JobDraft::new("search.backfill", &args))
            .await
            .unwrap()
            .id();
        tx.commit().await.unwrap();
        id
    }

    pub async fn drain(&self) -> DrainReport {
        drain_until_idle(&self.jobs, &self.env.db, DrainOptions::new())
            .await
            .unwrap()
    }

    /// Enqueues a backfill and runs it to idle.
    pub async fn run(&self, args: Value) -> DrainReport {
        self.enqueue(args).await;
        self.drain().await
    }

    pub async fn run_mode(&self, mode: &str) -> DrainReport {
        self.run(json!({"mode": mode})).await
    }
}
