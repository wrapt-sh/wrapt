//! Tracking health (DT5b B7, WEB-FR-57) through the assembled app with the lane Postgres and
//! ClickHouse: a goal or key event far below its same-weekday baseline raises one anomaly event
//! and one Inbox item per administrator; the debounce, the recovery and the quiet subject.
//!
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*`; the tests skip without them
//! (and fail under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;
use support::analytics_world::{at, event as base_event};
use support::{MAYA, TestApp, config, grant_platform_roles, load_fixture_people};
use wrapt_analytics_ingest::rows::EventRow;
use wrapt_app::ProcessRole;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::actor::Actor;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_testkit::TestDb;
use wrapt_web::{HealthReport, TrackingDeps, run_tracking_health};
use wrapt_web_api::{CreateGoal, EventDefinition, GoalDefinition, GoalKind, PathDefinition};

const PROPERTY: &str = "acme-web";
static NEXT: AtomicU64 = AtomicU64::new(1);

struct World {
    t: TestApp,
    ch: (TestClickHouse, wrapt_clickhouse::ClickHouse, String),
}

async fn world(name: &str) -> Option<World> {
    let ch = TestClickHouse::require(name)?;
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let clock = wrapt_testkit::manual_clock();
    clock.set(at("2026-10-27T10:30:00Z"));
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
    let sync_cx = Ctx::system("tracking-health-test", t.clock.clone());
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
    let world = World {
        t,
        ch: (ch, handle, db),
    };
    let body = serde_json::from_value(json!({
        "slug": PROPERTY, "name": "Fictional site", "kind": "web", "namespace": "acme.example",
        "hosts": [{"host": "www.acme.example"}],
    }))
    .unwrap();
    wrapt_analytics::service(analytics_deps(&world))
        .create(&world.admin(), body)
        .await
        .unwrap();
    Some(world)
}

fn analytics_deps(w: &World) -> wrapt_analytics::AnalyticsDeps {
    let p = &w.t.app.platform;
    wrapt_analytics::AnalyticsDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        clickhouse: Some(w.ch.1.clone()),
        archive: None,
        jobs: p.late_jobs.clone(),
    }
}

impl World {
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

    fn deps(&self) -> TrackingDeps {
        let p = &self.t.app.platform;
        let analytics = Arc::new(wrapt_analytics::service(analytics_deps(self)));
        TrackingDeps {
            web: wrapt_web::WebDeps {
                db: p.db.clone(),
                settings: p.settings.clone(),
                events: p.events.clone(),
                properties: analytics.clone(),
                query: analytics.clone(),
                catalog: analytics.clone(),
                catalog_reads: analytics,
                jobs: p.late_jobs.clone(),
                ..wrapt_app::modules::web::deps(p)
            },
            identity: p.identity.clone(),
        }
    }

    async fn run(&self) -> HealthReport {
        run_tracking_health(&self.deps(), self.t.clock.clone())
            .await
            .unwrap()
    }

    async fn goal(&self, slug: &str, kind: GoalKind, definition: GoalDefinition) {
        wrapt_web::service(self.deps().web)
            .create_goal(
                &self.admin(),
                PROPERTY,
                CreateGoal {
                    slug: slug.into(),
                    name: format!("Goal {slug}"),
                    description: String::new(),
                    kind,
                    definition,
                },
            )
            .await
            .unwrap();
    }

    /// `count` events named `event` on `/pricing`, spread over the half hour after `start`.
    async fn events(&self, event: &str, start: &str, count: u64) {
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
                let mut e = base_event(u128::from(n), 1, u128::from(n), &when, 1);
                e.event = event.into();
                e.namespace = "acme.example".into();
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

    /// `per_week` events at `time` (UTC) on each of the four Tuesdays before 2026-10-27. (The
    /// query layer caches a response for a minute, so a test that runs the job again moves to
    /// other hours instead of rerunning a window.)
    async fn usual_tuesdays_at(&self, event: &str, time: &str, per_week: u64) {
        for day in ["2026-10-20", "2026-10-13", "2026-10-06", "2026-09-29"] {
            self.events(event, &format!("{day}T{time}Z"), per_week)
                .await;
        }
    }

    async fn usual_tuesdays(&self, event: &str, per_week: u64) {
        self.usual_tuesdays_at(event, "08:30:00", per_week).await;
    }

    async fn open_alerts(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM web.tracking_alert WHERE resolved_at IS NULL")
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn all_alerts(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM web.tracking_alert")
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn anomaly_events(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM events.outbox WHERE type = 'web.tracking.anomaly_detected'",
        )
        .fetch_one(self.t.test.admin())
        .await
        .unwrap()
    }

    async fn drain(&self) {
        wrapt_testkit::events::drain(&self.t.app.platform.events, self.t.test.db())
            .await
            .unwrap();
    }

    async fn items_of(&self, user: uuid::Uuid) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM shell.inbox_item \
             WHERE type_id = 'web.tracking_anomaly' AND recipient_id = $1",
        )
        .bind(user)
        .fetch_one(self.t.test.admin())
        .await
        .unwrap()
    }
}

fn pricing() -> GoalDefinition {
    GoalDefinition::Path(PathDefinition {
        pattern: "/pricing".into(),
    })
}

#[tokio::test]
async fn a_goal_that_drops_to_zero_raises_one_event_and_one_inbox_item_and_is_debounced() {
    let Some(w) = Box::pin(world("tracking_health_drop")).await else {
        return;
    };
    w.goal("viewed_pricing", GoalKind::Path, pricing()).await;
    // 24 pageviews on /pricing in the same two hours of each of the four previous Tuesdays; the
    // pageviews are also the key event `$pageview`. This Tuesday's two hours are empty.
    w.usual_tuesdays("$pageview", 24).await;

    let first = w.run().await;
    assert_eq!(first.raised, 2, "{first:?}");
    assert_eq!(w.open_alerts().await, 2);
    assert_eq!(w.anomaly_events().await, 2);
    let (kind, slug, current, baseline): (String, String, i64, f64) = sqlx::query_as(
        "SELECT subject_kind, subject_slug, current_count, baseline FROM web.tracking_alert \
         WHERE subject_kind = 'goal'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        (kind.as_str(), slug.as_str(), current),
        ("goal", "viewed_pricing", 0)
    );
    assert!((baseline - 24.0).abs() < f64::EPSILON);
    let payload: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM events.outbox WHERE type = 'web.tracking.anomaly_detected' \
         AND payload->>'subject_kind' = 'goal'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(payload["property"], PROPERTY);
    assert_eq!(payload["subject"], "viewed_pricing");
    assert_eq!(payload["subject_name"], "Goal viewed_pricing");
    assert_eq!(payload["window_start"], "2026-10-27T08:00:00Z");
    assert_eq!(payload["window_end"], "2026-10-27T10:00:00Z");

    // The administrators get one Inbox item per anomaly.
    w.drain().await;
    assert_eq!(w.items_of(MAYA.as_uuid()).await, 2);
    // Each item carries its property, so "Open events" opens that website.
    let sources: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT source_ref FROM shell.inbox_item WHERE type_id = 'web.tracking_anomaly'",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(sources.len(), 2);
    assert!(
        sources
            .iter()
            .all(|s| s.as_deref() == Some(&format!("property:{PROPERTY}")[..])),
        "{sources:?}"
    );

    // A second run while it is still low raises nothing.
    w.t.clock.advance(jiff::SignedDuration::from_mins(10));
    let second = w.run().await;
    assert_eq!(second.raised, 0, "{second:?}");
    assert_eq!(second.resolved, 0);
    assert_eq!(w.anomaly_events().await, 2);
    w.drain().await;
    assert_eq!(w.items_of(MAYA.as_uuid()).await, 2);
    assert_eq!(w.all_alerts().await, 2);
}

#[tokio::test]
async fn recovery_resolves_the_state_and_a_later_drop_raises_again() {
    let Some(w) = Box::pin(world("tracking_health_recovery")).await else {
        return;
    };
    w.goal("viewed_pricing", GoalKind::Path, pricing()).await;
    w.usual_tuesdays("$pageview", 24).await;
    w.usual_tuesdays_at("$pageview", "10:15:00", 24).await;
    assert_eq!(w.run().await.raised, 2);

    // An hour later (the window is 09:00 to 11:00) traffic is back: 20 of the usual 24.
    w.events("$pageview", "2026-10-27T10:30:00Z", 20).await;
    w.t.clock.set(at("2026-10-27T11:30:00Z"));
    let back = w.run().await;
    assert_eq!(back.raised, 0);
    assert_eq!(back.resolved, 2, "{back:?}");
    assert_eq!(w.open_alerts().await, 0);

    // A week later the window is 10:00 to 12:00 and empty again: the baseline is
    // (20 + 24 * 3) / 4 = 23.
    w.t.clock.set(at("2026-11-03T12:30:00Z"));
    let again = w.run().await;
    assert_eq!(again.raised, 2, "{again:?}");
    assert_eq!(w.open_alerts().await, 2);
    assert_eq!(w.all_alerts().await, 4, "the resolved rows are history");
    assert_eq!(w.anomaly_events().await, 4);
}

#[tokio::test]
async fn a_quiet_subject_never_alerts_and_a_goal_below_the_line_is_judged_alone() {
    let Some(w) = Box::pin(world("tracking_health_quiet")).await else {
        return;
    };
    w.goal(
        "rare_click",
        GoalKind::Event,
        GoalDefinition::Event(EventDefinition {
            event: "rare_click".into(),
            filters: Vec::new(),
        }),
    )
    .await;
    // Baseline 4 per window (under the minimum of 20): silence is not an anomaly.
    w.usual_tuesdays("rare_click", 4).await;
    // The signup event is busy but healthy: 30 now against 30 usual.
    w.usual_tuesdays("signup_completed", 30).await;
    w.events("signup_completed", "2026-10-27T08:30:00Z", 30)
        .await;
    let report = w.run().await;
    assert_eq!(report.raised, 0, "{report:?}");
    // goal rare_click, $pageview and signup_completed were judged.
    assert_eq!(report.checked, 3);
    assert_eq!(w.all_alerts().await, 0);
    assert_eq!(w.anomaly_events().await, 0);
    let _ = ErrorCode::Internal;
}
