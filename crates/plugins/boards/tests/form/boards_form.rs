//! The form in which these tests meet Boards: here the server installs it from a package and runs
//! its program. The same module in the tests of `wrapt-app` has Boards compiled in.

use serde_json::Value;

pub use crate::server::database;

use crate::program;
use crate::server::Installed;
use crate::support::TestApp;

pub struct Boards(Installed);

/// The engine that has the open boards. It runs as long as the program does.
pub struct Engine;

impl Engine {
    pub async fn stop(self) {}
}

impl Boards {
    /// Makes Boards ready in the server `t`, which knows its people already.
    pub async fn start(t: &TestApp) -> Self {
        Self(Installed::start(t, program::follow, program::script, |_| {}).await)
    }

    /// The API with the routes of Boards.
    pub fn document(&self, t: &TestApp) -> Value {
        self.0.document(t)
    }

    pub async fn engine(&self, _: &TestApp) -> Engine {
        Engine
    }

    /// Everybody has read every event, and nobody had a problem with one.
    pub async fn drain(&self, t: &TestApp) {
        self.0.drain(t).await;
    }

    /// Boards knows the settings as they are now.
    pub async fn knows_the_settings(&self, t: &TestApp) {
        self.0.knows_the_settings(t).await;
    }
}
