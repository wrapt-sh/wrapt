//! The form in which these tests meet Tasks: here the server installs it from a package and runs
//! its program. The same module in the tests of `wrapt-app` has Tasks compiled in.

use std::sync::Arc;

use serde_json::{Value, json};
use wrapt_core::remote::{Call, Carried, Carrier};
use wrapt_plugins::PluginCarrier;
use wrapt_tasks_api::{RemoteTasksService, TasksService};

pub use crate::server::{OFFICIAL, database};

use crate::program;
use crate::server::Installed;
use crate::support::TestApp;

/// Whether the server has the plugin Notes.
pub const HAS_NOTES: bool = false;

pub struct Tasks(Installed);

/// The contract with every method, under the name that the client does not know.
struct Whole(PluginCarrier);

impl Carrier for Whole {
    fn carry<'a>(&'a self, call: Call<'a>) -> Carried<'a> {
        let contract = program::WHOLE;
        self.0.carry(Call { contract, ..call })
    }
}

impl Tasks {
    /// Makes Tasks ready in the server `t`, which knows its people already.
    pub async fn start(t: &TestApp) -> Self {
        let installed = Installed::start(t, program::follow, program::script, |m| {
            m["provides"]["contracts"][program::WHOLE] = json!(1);
        });
        Self(installed.await)
    }

    /// The service, as the rest of the server calls it, but with every method.
    pub fn service(&self, t: &TestApp) -> Arc<dyn TasksService> {
        let carrier = Whole(t.app.platform.plugins.carrier(1));
        Arc::new(RemoteTasksService::new(Arc::new(carrier)))
    }

    /// The API with the routes of Tasks.
    pub fn document(&self, t: &TestApp) -> Value {
        self.0.document(t)
    }

    /// Everybody has read every event, and nobody had a problem with one.
    pub async fn drain(&self, t: &TestApp) {
        self.0.drain(t).await;
    }

    /// The consumer reads every event again. The items of the Inbox come from two consumers of the
    /// plugin.
    pub async fn replay(&self, t: &TestApp, consumer: &str) {
        let p = &t.app.platform;
        self.drain(t).await;
        let theirs: &[&str] = if consumer == "inbox.items" {
            let report = wrapt_testkit::events::replay(&p.events, &p.db, consumer);
            let report = report.await.unwrap();
            assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
            &["tasks.inbox", "tasks.inbox_of_others"]
        } else {
            &[consumer]
        };
        self.0.replay(t, theirs).await;
    }

    /// Runs one job of the kind now.
    pub async fn run_job(&self, t: &TestApp, kind: &str) {
        self.0.run_job(t, kind).await;
    }

    /// Tasks knows the settings as they are now.
    pub async fn knows_the_settings(&self, t: &TestApp) {
        self.0.knows_the_settings(t).await;
    }
}
