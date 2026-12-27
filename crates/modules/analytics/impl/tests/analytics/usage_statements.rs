//! The daily usage publication costs the same statements for two and for fifty accounts, and it
//! places each event in the project of its namespace (lowest property id wins). Postgres only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_analytics::{AnalyticsDeps, module_events, module_graph, service};
use wrapt_analytics_api::{AccountUsage, UsagePublisher};
use wrapt_core::Ctx;
use wrapt_core::time::ManualClock;
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphRegistry, OutboxSink};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, TracingSink};
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
use wrapt_testkit::{TestDb, manual_clock, statements};

struct Fx {
    test: TestDb,
    clock: Arc<ManualClock>,
    svc: wrapt_analytics::Service,
}

impl Fx {
    async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        let clock = manual_clock();
        let identity = Identity::new(
            IdentityDeps {
                db: test.db().clone(),
                clock: clock.clone(),
                sink: Arc::new(TracingSink),
                membership: Vec::new(),
            },
            IdentityConfig::new("https://wrapt.example".parse().unwrap()),
            &RuntimeEnv {
                env_name: "development".into(),
                listen_addrs: vec!["127.0.0.1:0".parse().unwrap()],
                in_container: false,
            },
        )
        .unwrap();
        let events = Events::builder()
            .module(wrapt_graph::events::module_events())
            .module(module_events())
            .module(wrapt_analytics::account_module_events())
            .build()
            .unwrap();
        let graph = Graph::with_sink(
            GraphRegistry::builder()
                .module(module_graph())
                .build()
                .unwrap(),
            Arc::new(OutboxSink::new(events.clone())),
        );
        let cx = Ctx::system("analytics.tests", clock.clone());
        graph.sync_registry(test.db(), &cx).await.unwrap();
        let settings = Settings::new(
            test.db().clone(),
            clock.clone(),
            SettingsRegistry::build(
                wrapt_analytics::settings()
                    .into_iter()
                    .map(|s| ("analytics".into(), s))
                    .collect(),
            )
            .unwrap(),
            SettingsConfig::default(),
        );
        let svc = service(AnalyticsDeps {
            db: test.db().clone(),
            settings,
            clock: clock.clone(),
            graph,
            events,
            identity,
            clickhouse: None,
            archive: None,
            jobs: wrapt_jobs::LateJobs::new(),
        });
        Self { test, clock, svc }
    }

    async fn property(&self, id: i16, namespace: &str, project: Option<Uuid>) {
        sqlx::query(
            "INSERT INTO analytics.property
                 (id, slug, name, kind, namespace, timezone, version, created_at, updated_at,
                  project_id)
             OVERRIDING SYSTEM VALUE
             VALUES ($1, $2, 'Fictional property', 'web', $3, 'UTC', 1, now(), now(), $4)",
        )
        .bind(id)
        .bind(format!("p{id}"))
        .bind(namespace)
        .bind(project)
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    async fn publish(&self, day: &str, accounts: usize) -> (usize, Vec<String>) {
        let rows: Vec<AccountUsage> = (0..accounts)
            .map(|n| AccountUsage {
                namespace: format!("ns{}", n % 7),
                account_id: format!("acct-{n}"),
                active_users_7d: u32::try_from(n).unwrap(),
            })
            .collect();
        let system = Ctx::system("usage.test", self.clock.clone());
        let capture = statements::capture();
        let done = self
            .svc
            .publish_usage(&system, day.parse().unwrap(), rows)
            .await
            .unwrap();
        (done.emitted, capture.finish())
    }
}

#[tokio::test]
async fn publication_costs_the_same_statements_for_two_and_fifty_accounts() {
    let fx = Fx::new().await;
    fx.publish("2026-10-10", 2).await; // warm the pool
    let (few, few_log) = fx.publish("2026-10-11", 2).await;
    let (many, many_log) = fx.publish("2026-10-12", 50).await;
    assert_eq!((few, many), (2, 50));
    assert_eq!(few_log.len(), many_log.len(), "statements");
    // The namespace projects come from one lookup, not one per account.
    let lookups = |log: &[String]| {
        log.iter()
            .filter(|s| s.contains("analytics.property"))
            .count()
    };
    assert_eq!(lookups(&many_log), 1, "{many_log:#?}");
    assert_eq!(lookups(&few_log), 1);
}

#[tokio::test]
async fn each_event_is_placed_in_the_lowest_property_project_of_its_namespace() {
    let fx = Fx::new().await;
    let (first, second) = (Uuid::from_u128(0xa1), Uuid::from_u128(0xb2));
    for (id, slug) in [(first, "first"), (second, "second")] {
        sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
            .bind(id)
            .bind(slug)
            .execute(fx.test.admin())
            .await
            .unwrap();
    }
    // The lowest property id of a namespace wins; ns2 has no property and stays unplaced.
    fx.property(2, "ns0", Some(first)).await;
    fx.property(3, "ns0", Some(second)).await;
    fx.property(4, "ns1", Some(second)).await;
    fx.property(5, "ns1", Some(first)).await;
    let (emitted, _) = fx.publish("2026-10-12", 3).await;
    assert_eq!(emitted, 3);
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT payload->>'account_id', acl FROM events.outbox
          WHERE type = 'product.account.usage_summarized' ORDER BY payload->>'account_id'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let project = |n: usize| rows[n].1["project_id"].clone();
    assert_eq!(rows[0].0, "acct-0");
    assert_eq!(project(0), json!(first.to_string()), "{:?}", rows[0]);
    assert_eq!(project(1), json!(second.to_string()), "{:?}", rows[1]);
    assert_eq!(project(2), Value::Null, "{:?}", rows[2]);
}
