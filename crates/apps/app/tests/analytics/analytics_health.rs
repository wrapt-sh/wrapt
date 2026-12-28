//! Ingestion health and tracking health (DT6b I4, PA-FR-48 and PA-FR-55) through the
//! assembled app with the lane Postgres and ClickHouse.
//!
//! * The edge pipeline is driven with refused, consent-dropped and personal-data-stripped
//!   messages, its counters are flushed into `analytics.ingest_counters`, and
//!   `GET /api/v1/analytics/health` returns the same counts.
//! * The tracking-health job: a key event under 30 % of its baseline raises one event and one
//!   Inbox item for its owner, is debounced, and respects the cooldown; a violation rate over
//!   5 % raises too.
//!
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*`; the tests skip without them
//! (and fail under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use crate::fixtures;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use fixtures::{consent, page, track};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use support::analytics_world::{at, event as base_event};
use support::{MAYA, TOM, TestApp, config, grant_platform_roles, load_fixture_people};
use tower::ServiceExt as _;
use wrapt_analytics_api::{
    CreateProperty, EventStatus, NewEventDefinition, PropertyKind, RegistryService,
};
use wrapt_analytics_ingest::rows::EventRow;
use wrapt_analytics_ingest::rows::enums::SCHEMA_VIOLATION;
use wrapt_app::ProcessRole;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_collect::batch::Ingestor;
use wrapt_collect::clock::Clock as EdgeClock;
use wrapt_collect::config::BatchConfig;
use wrapt_collect::counters::Flusher;
use wrapt_collect::sinks::clickhouse::ClickHouseSink;
use wrapt_collect::sinks::{ArchiveBucket, ArchiveStore, SinkError};
use wrapt_collect::{EdgeState, HttpSettings, Readiness, ScriptFiles, edge_router};
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_testkit::TestDb;

const NAMESPACE: &str = "shop.example";
const NOW: &str = "2026-10-27T10:03:00Z";
const BROWSER_KEY: &str = "hxk_example";
static NEXT: AtomicU64 = AtomicU64::new(1);

struct World {
    t: TestApp,
    ch: (TestClickHouse, wrapt_clickhouse::ClickHouse, String),
    property: u16,
}

async fn world(name: &str) -> Option<World> {
    let ch = TestClickHouse::require(name)?;
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let clock = wrapt_testkit::manual_clock();
    clock.set(at(NOW));
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let cfg = config(&test, &[]);
    ch.ensure_dict_user().await;
    let dbs = ch.databases(&[
        "analytics",
        "dim",
        "revenue_raw",
        "revenue_dict",
        "revenue_api",
        "experiments",
    ]);
    let handle = ch.handle(dbs.clone());
    let overrides = wrapt_app::Overrides {
        db: Some(support::app_pool(&test).await),
        clock: Some(dyn_clock),
        clickhouse: Some(handle.clone()),
        ..wrapt_app::Overrides::default()
    };
    let app = Box::pin(wrapt_app::build_with(cfg, ProcessRole::Server, overrides))
        .await
        .unwrap();
    for spec in &app.clickhouse_schemas {
        wrapt_clickhouse::migrate::run(&handle, spec, handle.databases(), &ch.lock())
            .await
            .unwrap();
    }
    let db = dbs.get("analytics").unwrap().to_owned();
    let t = TestApp { test, app, clock };
    let sync_cx = Ctx::system("health-test", t.clock.clone());
    t.app
        .jobs
        .sync(&t.app.platform.db, &sync_cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &sync_cx)
        .await
        .unwrap();
    load_fixture_people(&t).await;
    let mut world = World {
        t,
        ch: (ch, handle, db),
        property: 0,
    };
    let body: CreateProperty = serde_json::from_value(json!({
        "slug": "shop", "name": "Fictional shop", "kind": "web", "namespace": NAMESPACE,
        "hosts": [{"host": "www.shop.example"}],
    }))
    .unwrap();
    let created = world.service().create(&world.admin(), body).await.unwrap();
    assert_eq!(created.property.kind, PropertyKind::Web);
    world.property = created.property.id;
    Some(world)
}

impl World {
    fn deps(&self) -> wrapt_analytics::AnalyticsDeps {
        let p = &self.t.app.platform;
        wrapt_analytics::AnalyticsDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            events: p.events.clone(),
            identity: p.identity.clone(),
            settings: p.settings.clone(),
            clock: p.clock.clone(),
            clickhouse: Some(self.ch.1.clone()),
            archive: None,
            jobs: p.late_jobs.clone(),
        }
    }

    fn service(&self) -> wrapt_analytics::Service {
        wrapt_analytics::service(self.deps())
    }

    fn admin(&self) -> Ctx {
        let clock: Arc<dyn Clock> = self.t.clock.clone();
        Ctx::builder(
            Actor::User { user_id: MAYA },
            Principal::new(MAYA, Role::Admin, PrincipalKind::Session),
            clock,
        )
        .build()
        .unwrap()
    }

    async fn run(&self) -> wrapt_analytics::HealthReport {
        let cx = Ctx::system("health-test", self.t.clock.clone());
        wrapt_analytics::run_tracking_health(&self.deps(), &cx)
            .await
            .unwrap()
    }

    async fn key_event(&self, name: &str) {
        self.service()
            .create_definition(
                &self.admin(),
                NewEventDefinition {
                    namespace: NAMESPACE.into(),
                    name: name.into(),
                    description: String::new(),
                    status: Some(EventStatus::Active),
                    owner: Some(TOM.as_uuid().to_string()),
                    source: Default::default(),
                    task: None,
                    properties: Vec::new(),
                },
            )
            .await
            .unwrap();
    }

    /// `count` events named `event`, one every 30 s from `start`; `violations` of them stamped
    /// `violation`.
    async fn events(&self, event: &str, start: &str, count: u64, violations: u64) {
        let begin = at(start);
        let rows: Vec<EventRow> = (0..count)
            .map(|i| {
                let n = NEXT.fetch_add(1, Ordering::Relaxed);
                let when = begin
                    .as_jiff()
                    .checked_add(jiff::SignedDuration::from_secs(
                        i64::try_from(i).unwrap() * 30,
                    ))
                    .unwrap()
                    .to_string();
                let mut e = base_event(u128::from(n), self.property, u128::from(n), &when, 1);
                e.event = event.into();
                e.namespace = NAMESPACE.into();
                if i < violations {
                    e.schema_status = SCHEMA_VIOLATION;
                }
                e
            })
            .collect();
        let (_, handle, db) = &self.ch;
        let client = handle.insert_client().with_database(db);
        let mut insert = client.insert::<EventRow>("events").await.unwrap();
        for e in &rows {
            insert.write(e).await.unwrap();
        }
        insert.end().await.unwrap();
    }

    async fn usual(&self, event: &str, days: [&str; 4], time: &str, per_week: u64) {
        for day in days {
            self.events(event, &format!("{day}T{time}Z"), per_week, 0)
                .await;
        }
    }

    async fn usual_tuesdays(&self, event: &str, per_week: u64) {
        self.usual(
            event,
            ["2026-10-20", "2026-10-13", "2026-10-06", "2026-09-29"],
            "08:30:00",
            per_week,
        )
        .await;
    }

    async fn scalar(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn degraded_events(&self) -> i64 {
        self.scalar(
            "SELECT count(*) FROM events.outbox WHERE type = 'product.tracking.health_degraded'",
        )
        .await
    }

    async fn items_of_owner(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM shell.inbox_item \
             WHERE type_id = 'product.tracking_degraded' AND recipient_id = $1",
        )
        .bind(TOM.as_uuid())
        .fetch_one(self.t.test.admin())
        .await
        .unwrap()
    }

    async fn drain(&self) {
        wrapt_testkit::events::drain(&self.t.app.platform.events, self.t.test.db())
            .await
            .unwrap();
    }
}

// ------------------------------------------------------------------------------ tracking health

#[tokio::test]
async fn a_key_event_that_drops_raises_one_event_and_one_inbox_item_for_its_owner() {
    let Some(w) = Box::pin(world("health_job_drop")).await else {
        return;
    };
    w.key_event("signup_completed").await;
    // 40 in the same two hours of each of the four previous Tuesdays; none this Tuesday.
    w.usual_tuesdays("signup_completed", 40).await;

    let first = w.run().await;
    assert_eq!((first.checked, first.raised), (1, 1), "{first:?}");
    assert_eq!(w.degraded_events().await, 1);
    let (kind, observed, expected): (String, i64, f64) = sqlx::query_as(
        "SELECT kind, observed, expected FROM analytics.tracking_alert WHERE resolved_at IS NULL",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!((kind.as_str(), observed), ("volume", 0));
    assert!((expected - 40.0).abs() < f64::EPSILON);
    let payload: Value = sqlx::query_scalar(
        "SELECT payload FROM events.outbox WHERE type = 'product.tracking.health_degraded'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(payload["event"], "signup_completed");
    assert_eq!(payload["namespace"], NAMESPACE);
    assert_eq!(payload["kind"], "volume");
    assert_eq!(payload["recipients"][0], TOM.as_uuid().to_string());
    w.drain().await;
    assert_eq!(w.items_of_owner().await, 1);

    // Still low a quarter of an hour later: nothing new.
    w.t.clock.advance(jiff::SignedDuration::from_mins(15));
    let second = w.run().await;
    assert_eq!((second.raised, second.resolved), (0, 0), "{second:?}");
    assert_eq!(w.degraded_events().await, 1);
}

#[tokio::test]
async fn recovery_resolves_and_the_cooldown_holds_a_quick_return_back_for_a_day() {
    let Some(w) = Box::pin(world("health_job_cooldown")).await else {
        return;
    };
    w.key_event("signup_completed").await;
    w.usual_tuesdays("signup_completed", 40).await;
    assert_eq!(w.run().await.raised, 1);

    // Recovery: this Tuesday's hours fill up.
    w.events("signup_completed", "2026-10-27T09:00:00Z", 60, 0)
        .await;
    w.t.clock.advance(jiff::SignedDuration::from_mins(15));
    let recovered = w.run().await;
    assert_eq!(
        (recovered.raised, recovered.resolved),
        (0, 1),
        "{recovered:?}"
    );

    // A return to the low level within the day (simulated by re-reading a quiet window: the
    // alert is resolved, the event is degraded again) is not raised again.
    sqlx::query("UPDATE analytics.tracking_alert SET resolved_at = $1")
        .bind(at("2026-10-27T10:00:00Z"))
        .execute(w.t.test.admin())
        .await
        .unwrap();
    // Wednesday 25 hours after the first raise: the window is empty, and the Wednesdays before
    // had events.
    for time in ["08:00:00", "10:00:00"] {
        w.usual(
            "signup_completed",
            ["2026-10-21", "2026-10-14", "2026-10-07", "2026-09-30"],
            time,
            40,
        )
        .await;
    }
    w.t.clock.set(at("2026-10-28T09:00:00Z"));
    let within = w.run().await;
    assert_eq!(within.raised, 0, "{within:?}");
    assert_eq!(within.cooled_down, 1);
    assert_eq!(w.degraded_events().await, 1);

    w.t.clock.set(at("2026-10-28T11:05:00Z"));
    let after = w.run().await;
    assert_eq!(after.raised, 1, "{after:?}");
    assert_eq!(w.degraded_events().await, 2);
}

#[tokio::test]
async fn a_violation_rate_over_five_percent_raises_for_the_owner() {
    let Some(w) = Box::pin(world("health_job_violations")).await else {
        return;
    };
    w.key_event("plan_selected").await;
    // 40 messages in this Tuesday's window, 6 of them (15 %) violate the definition.
    w.events("plan_selected", "2026-10-27T08:30:00Z", 40, 6)
        .await;
    let report = w.run().await;
    assert_eq!(report.raised, 1, "{report:?}");
    let kind: String =
        sqlx::query_scalar("SELECT kind FROM analytics.tracking_alert WHERE resolved_at IS NULL")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(kind, "violations");
    w.drain().await;
    assert_eq!(w.items_of_owner().await, 1);
}

#[tokio::test]
async fn an_event_without_an_owner_or_a_definition_is_not_judged() {
    let Some(w) = Box::pin(world("health_job_unowned")).await else {
        return;
    };
    w.usual_tuesdays("unplanned_thing", 40).await;
    let report = w.run().await;
    assert_eq!((report.checked, report.raised), (0, 0));
}

// ------------------------------------------------------------------------- ingestion health

struct NullStore;

#[async_trait]
impl ArchiveStore for NullStore {
    async fn put(&self, _: ArchiveBucket, _: &str, _: Vec<u8>) -> Result<(), SinkError> {
        Ok(())
    }
}

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

async fn browser(app: &axum::Router, country: &str, messages: &[Value]) -> StatusCode {
    let body =
        json!({"writeKey": BROWSER_KEY, "sentAt": "2026-10-27T10:00:00Z", "batch": messages});
    let response = app
        .clone()
        .oneshot(
            Request::post("/v1/e")
                .header("content-type", "text/plain")
                .header("cloudfront-viewer-country", country)
                .header("user-agent", fixtures::UA)
                .header("origin", "https://www.shop.example")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    response.status()
}

#[tokio::test]
async fn the_health_endpoint_returns_what_the_edge_counted() {
    let Some(w) = Box::pin(world("health_endpoint")).await else {
        return;
    };
    let clock = EdgeClock::starting_at(NOW.parse().unwrap());
    let ingestor = Arc::new(Ingestor::start(
        BatchConfig {
            sink_timeout_secs: 5,
            shutdown_grace_secs: 5,
            ..BatchConfig::default()
        },
        "collect-0",
        clock,
        Arc::new(ClickHouseSink::new(&w.ch.1, &w.ch.2)),
        Arc::new(NullStore),
    ));
    let readiness = Readiness::new();
    readiness.set_ready();
    let handle = wrapt_collect::snapshot::SnapshotHandle::default();
    let mut snap = fixtures::snapshot();
    snap.properties[0].id = w.property;
    snap.properties[0].namespace = NAMESPACE.into();
    snap.properties[0].write_key_hashes = vec![sha256_hex("hxs_example_write_key")];
    handle.set(snap);
    let edge = edge_router(EdgeState {
        readiness,
        snapshot: handle,
        pipeline: fixtures::pipeline_arc(true).clone(),
        ingestor: ingestor.clone(),
        clock,
        settings: Arc::new(HttpSettings {
            country_header: "CloudFront-Viewer-Country".into(),
            region_header: "CloudFront-Viewer-Country-Region".into(),
            trust_country_header: true,
            trust_forwarded_host: false,
            way: wrapt_collect::Way::Edge,
        }),
        policy: None,
        scripts: Arc::new(ScriptFiles::default()),
    });

    // Accepted, personal data removed, and one refused message.
    let mut tracked = track(2, "signup", consent("granted"));
    tracked["properties"] = json!({"note": "mail maya@mail.shop.example now"});
    let mut refused = track(3, "x", consent("granted"));
    refused.as_object_mut().unwrap().remove("event");
    assert_eq!(
        browser(
            &edge,
            "US",
            &[page(1, consent("granted")), tracked, refused]
        )
        .await,
        StatusCode::ACCEPTED
    );
    // Dropped for missing consent.
    browser(&edge, "DE", &[page(4, consent("unknown"))]).await;

    let mut flusher = Flusher::new(
        Arc::new(ClickHouseSink::new(&w.ch.1, &w.ch.2)),
        ingestor.pod(),
        clock,
    );
    assert_eq!(flusher.flush(ingestor.stats()).await, 0);

    let app = support::http_app(&w.t);
    let cookie = support::sign_in(&app, MAYA).await;
    let res = support::send(
        &app,
        support::get_with(
            &format!("/api/v1/analytics/health?namespace={NAMESPACE}&hours=1"),
            &cookie,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let health = support::body_json(res).await;
    // The same figures as the edge's own counters.
    let own = ingestor.stats().totals().remove(&w.property).unwrap();
    assert_eq!(health["received"], own.received);
    assert_eq!(health["accepted"], own.accepted);
    assert_eq!((own.received, own.accepted), (4, 3));
    assert_eq!(
        health["rejected"],
        json!([{"reason": "missing_event", "count": 1}])
    );
    assert_eq!(
        health["dropped"],
        json!([{"reason": "consent_not_granted", "count": 1}])
    );
    assert_eq!(
        health["pii_removals"],
        json!([{"reason": "email", "count": 1}])
    );
    assert_eq!(health["namespace"], NAMESPACE);
    assert_eq!(health["hours"], 1);

    // A second flush adds nothing, so a second read is the same.
    assert_eq!(flusher.flush(ingestor.stats()).await, 0);
    let res = support::send(
        &app,
        support::get_with(
            &format!("/api/v1/analytics/health?namespace={NAMESPACE}&hours=1"),
            &cookie,
        ),
        None,
    )
    .await;
    assert_eq!(support::body_json(res).await["received"], 4);

    // Members may not read it; an unknown namespace is 404; hours out of range is 422.
    let tom = support::sign_in(&app, TOM).await;
    let res = support::send(
        &app,
        support::get_with(
            &format!("/api/v1/analytics/health?namespace={NAMESPACE}"),
            &tom,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    let res = support::send(
        &app,
        support::get_with(
            "/api/v1/analytics/health?namespace=nowhere.example",
            &cookie,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let res = support::send(
        &app,
        support::get_with(
            &format!("/api/v1/analytics/health?namespace={NAMESPACE}&hours=0"),
            &cookie,
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    ingestor.shutdown().await;
}
