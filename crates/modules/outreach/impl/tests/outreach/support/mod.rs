//! Fictional callers and real module wiring for Outreach integration tests.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::time::ManualClock;
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphRegistry, OutboxSink};
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
use wrapt_testkit::{TestDb, manual_clock};

pub mod apply_fx;
pub mod projects;

pub fn user(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(
        0x0192_0000_0000_7000_8000_0000_0000_0000 + n,
    ))
}

pub struct Fx {
    pub test: TestDb,
    pub events: Events,
    pub graph: Graph,
    pub settings: Settings,
    pub clock: Arc<ManualClock>,
}

impl Fx {
    pub async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        let clock = manual_clock();
        let events = Events::builder()
            .module(wrapt_graph::events::module_events())
            .build()
            .unwrap();
        let graph = Graph::with_sink(
            GraphRegistry::builder()
                .module(wrapt_outreach::module_graph())
                .build()
                .unwrap(),
            Arc::new(OutboxSink::new(events.clone())),
        );
        let cx = Ctx::system("outreach.tests", clock.clone());
        graph.sync_registry(test.db(), &cx).await.unwrap();
        let settings = Settings::new(
            test.db().clone(),
            clock.clone(),
            SettingsRegistry::build(
                wrapt_outreach::settings()
                    .into_iter()
                    .map(|s| ("outreach".into(), s))
                    .collect(),
            )
            .unwrap(),
            SettingsConfig::default(),
        );
        Self {
            test,
            events,
            graph,
            settings,
            clock,
        }
    }
}
