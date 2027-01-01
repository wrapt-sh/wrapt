//! The form in which these tests meet Tasks: here it is a part of the server.
//!
//! `crates/plugins/tasks` runs the same tests with Tasks as a program of its own, which the server
//! installs from a package. It has this module in another version, and nothing else is different.

// Each test program uses a part of it.
#![allow(dead_code, clippy::unwrap_used)]

use std::sync::Arc;

use serde_json::Value;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_jobs::{Generation, JobDraft};
use wrapt_tasks::TasksDeps;
use wrapt_tasks_api::TasksService;
use wrapt_testkit::TestDb;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

use crate::support::TestApp;

#[path = "../../../../modules/tasks/impl/tests/tasks/support/files.rs"]
mod files;

/// Whether the server has the plugin Notes.
pub const HAS_NOTES: bool = true;

pub struct Tasks;

/// A database for a server with Tasks.
pub async fn database() -> TestDb {
    TestDb::new().await.unwrap()
}

impl Tasks {
    /// Makes Tasks ready in the server `t`, which knows its people already.
    pub async fn start(_: &TestApp) -> Self {
        Self
    }

    /// The service, as the rest of the server calls it, but with every method.
    pub fn service(&self, t: &TestApp) -> Arc<dyn TasksService> {
        let p = &t.app.platform;
        wrapt_tasks::service(TasksDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            events: p.events.clone(),
            people: Arc::new(p.identity.clone()),
            zones: wrapt_shell::time_zones(p.db.clone(), p.identity.clone(), p.zone_cache.clone()),
            files: Arc::new(files::TestFiles::default()),
            settings: p.settings.clone(),
            clock: p.clock.clone(),
            github: p.github_api(),
            directory: Arc::new(p.projects.clone()),
            directory_reads: None,
        })
    }

    /// The API with the routes of Tasks.
    pub fn document(&self, t: &TestApp) -> Value {
        serde_json::to_value(wrapt_app::http::document(&t.app).unwrap()).unwrap()
    }

    /// Everybody has read every event, and nobody had a problem with one.
    pub async fn drain(&self, t: &TestApp) {
        let report = wrapt_testkit::events::drain(&t.app.platform.events, &t.app.platform.db);
        let report = report.await.unwrap();
        assert!(
            report.blocked.is_empty() && report.parked.values().all(|n| *n == 0),
            "{report:?}"
        );
    }

    /// The consumer reads every event again.
    pub async fn replay(&self, t: &TestApp, consumer: &str) {
        let p = &t.app.platform;
        let report = wrapt_testkit::events::replay(&p.events, &p.db, consumer);
        let report = report.await.unwrap();
        assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    }

    /// Runs one job of the kind now.
    pub async fn run_job(&self, t: &TestApp, kind: &str) {
        let cx = Ctx::system("tasks.composed.jobs", t.clock.clone());
        let (db, jobs) = (&t.app.platform.db, &t.app.jobs);
        jobs.sync(db, &cx, Generation(1)).await.unwrap();
        let mut tx = Tx::begin(db, wrapt_tasks::SCHEMA, &cx).await.unwrap();
        let job = JobDraft::new(kind, &serde_json::json!({}));
        jobs.enqueue(&mut tx, job).await.unwrap();
        tx.commit().await.unwrap();
        let options = DrainOptions::new().with_clock(t.clock.clone());
        let report = drain_until_idle(jobs, db, options).await.unwrap();
        assert_eq!(report.by_kind.get(kind), Some(&1), "{report:?}");
        assert_eq!((report.discarded, report.retried), (0, 0), "{report:?}");
    }

    /// Tasks knows the settings as they are now.
    pub async fn knows_the_settings(&self, t: &TestApp) {
        t.app.platform.settings.load().await.unwrap();
    }
}
