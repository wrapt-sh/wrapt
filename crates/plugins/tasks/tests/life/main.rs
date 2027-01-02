//! The life of Tasks as an installed plugin, on a server without plugins: installing, working,
//! restarting, stopping without a word, updating, going back, moving, removing and purging.
//!
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CORE_ONLY=1`, `git`, `ssh-keygen` and, for the
//! updates, the Postgres tools in `WRAPT_TEST_PG_BIN`.

// A server with all plugins compiled in has Tasks already.
#![cfg(not(feature = "bundled-plugins"))]
// The helpers are those of the example plugin, and not every one is needed here.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stderr,
    clippy::too_many_lines
)]

#[path = "../../../../services/plugins/impl/tests/support/market.rs"]
mod market;
#[path = "../../../counters/tests/life/packages.rs"]
mod packages;
#[path = "../plugin/mod.rs"]
mod plugin;
#[path = "../../../counters/tests/life/target.rs"]
mod target;
#[path = "../../../counters/tests/life/world.rs"]
mod world;

mod away;
mod journey;
mod update;
mod work;

use reqwest::Method;
use serde_json::{Value, json};

use crate::world::{Who, World};

impl World {
    /// Makes a task and gives its key.
    async fn task(&self, who: Who, title: &str) -> String {
        // Somebody with all projects has to name one as soon as Wrapt keeps projects apart, and it
        // may start to do that at any restart.
        let wish = json!({"title": title, "project": "default"});
        let (status, task) = self.call_as(who, Method::POST, "/tasks", wish).await;
        assert_eq!(status, 201, "{task}\n{}", self.log());
        task["key"].as_str().unwrap().to_owned()
    }

    /// The title of a task, `None` while there is no answer.
    async fn title(&self, key: &str) -> Option<String> {
        let (status, task) = self
            .call(Method::GET, &format!("/tasks/{key}"), Value::Null)
            .await;
        (status == 200).then(|| task["title"].as_str().unwrap().to_owned())
    }

    /// What Wrapt says about a record: its state.
    async fn state_of(&self, key: &str) -> String {
        let found = self.get(&format!("/refs:resolve?refs={key}")).await;
        found["items"][0]["state"].as_str().unwrap().to_owned()
    }

    async fn count(&self, sql: &str) -> i64 {
        self.one(sql).await
    }
}
