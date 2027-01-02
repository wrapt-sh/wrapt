//! The form in which these tests meet Boards: here it is a part of the server.
//!
//! `crates/plugins/boards` runs the same tests with Boards as a program of its own, which the
//! server installs from a package. It has this module in another version, and nothing else is
//! different.

// Each test program uses a part of it.
#![allow(dead_code, clippy::unwrap_used)]

use std::time::Duration;

use serde_json::Value;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use wrapt_app::supervise::{SuperviseError, supervise};
use wrapt_testkit::TestDb;

use crate::support::TestApp;

pub struct Boards;

/// The engine that has the open boards.
pub struct Engine {
    stop: CancellationToken,
    run: JoinHandle<Result<(), SuperviseError>>,
}

impl Engine {
    pub async fn stop(self) {
        self.stop.cancel();
        self.run.await.unwrap().unwrap();
    }
}

/// A database for a server with Boards.
pub async fn database() -> TestDb {
    TestDb::new().await.unwrap()
}

impl Boards {
    /// Makes Boards ready in the server `t`, which knows its people already.
    pub async fn start(_: &TestApp) -> Self {
        Self
    }

    /// The API with the routes of Boards.
    pub fn document(&self, t: &TestApp) -> Value {
        serde_json::to_value(wrapt_app::http::document(&t.app).unwrap()).unwrap()
    }

    /// Runs the engine and waits until it has the boards.
    pub async fn engine(&self, t: &TestApp) -> Engine {
        let extensions = t.app.server_extensions().into_iter();
        let tasks: Vec<_> = extensions.flat_map(|e| e.tasks).collect();
        let stop = CancellationToken::new();
        let run = tokio::spawn(supervise(stop.clone(), Duration::from_secs(10), tasks));
        for _ in 0..400 {
            let ready = "SELECT EXISTS (SELECT 1 FROM boards.collab_leader)";
            let ready = sqlx::query_scalar(ready).fetch_one(t.test.admin()).await;
            if ready.unwrap() {
                return Engine { stop, run };
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("the engine of the boards did not start");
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

    /// Boards knows the settings as they are now.
    pub async fn knows_the_settings(&self, t: &TestApp) {
        t.app.platform.settings.load().await.unwrap();
    }
}
