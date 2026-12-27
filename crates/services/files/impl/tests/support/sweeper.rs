//! A job runner with only `files.sweep` registered, run through the real job queue with the
//! World's manual clock.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::json;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::Tx;
use wrapt_files::{sweep_job, sweep_schedule};
use wrapt_jobs::{Generation, JobDraft, Jobs};
use wrapt_testkit::jobs::{DrainOptions, DrainReport, drain_until_idle};

use super::ALICE;
use super::service::World;

/// A job runner with only `files.sweep` registered.
pub struct Sweeper {
    pub jobs: Jobs,
    pub db: wrapt_db::Db,
}

impl Sweeper {
    pub async fn new(w: &World) -> Self {
        let (spec, handler) = sweep_job(w.deps.clone());
        let clock: Arc<dyn Clock> = w.env.clock.clone();
        let jobs = Jobs::builder(clock.clone())
            .job_kind(spec, handler)
            .schedule(sweep_schedule())
            .build()
            .unwrap();
        let db = w.env.db().clone();
        jobs.sync(&db, &Ctx::system("deploy", clock), Generation(1))
            .await
            .unwrap();
        Self { jobs, db }
    }

    /// Enqueues one sweep and runs the queue until nothing is due.
    pub async fn run(&self, w: &World) -> DrainReport {
        let mut tx = Tx::begin(&self.db, wrapt_files::SCHEMA, &w.cx(ALICE))
            .await
            .unwrap();
        self.jobs
            .enqueue(&mut tx, JobDraft::new("files.sweep", &json!({})))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        drain_until_idle(&self.jobs, &self.db, DrainOptions::new())
            .await
            .unwrap()
    }
}
