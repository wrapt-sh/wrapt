//! Goal metrics (DT5b B4, reviews M4 and M7): `web.goal_metrics_sync` through the real analytics
//! catalog. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::json;
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, build_on, config, grant_platform_roles, http_app,
    load_fixture_people, send,
};
use uuid::Uuid;
use wrapt_analytics::{AnalyticsDeps, service as analytics_service};
use wrapt_analytics_api::{CatalogService, ListMetrics, MetricStatus, MetricUnit};
use wrapt_app::ProcessRole;
use wrapt_core::principal::{Principal, PrincipalKind, Role, SYSTEM_USER_ID};
use wrapt_core::time::Clock;
use wrapt_core::{Actor, Ctx};
use wrapt_testkit::TestDb;
use wrapt_web::{SyncReport, WebDeps, service as web_service, sync_goal_metrics};
use wrapt_web_api::{
    CreateGoal, CreateVirtualEvent, EventDefinition, GoalDefinition, GoalKind, PathDefinition,
    RuleField, UpdateGoal, UpdateVirtualEvent, VirtualEventBase, VirtualEventDefinition,
    VirtualEventRule,
};

struct World {
    t: TestApp,
    analytics: Arc<wrapt_analytics::Service>,
}

async fn world() -> World {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut cfg = config(&test, &[]);
    cfg.http.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    // The prefix table and the queues are filled by startup in the real app.
    let system = Ctx::system("web.goal_metrics.tests", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &system)
        .await
        .unwrap();
    t.app
        .jobs
        .sync(t.test.db(), &system, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    let p = &t.app.platform;
    let analytics = Arc::new(analytics_service(AnalyticsDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        clickhouse: None,
        archive: None,
        jobs: p.late_jobs.clone(),
    }));
    let w = World { t, analytics };
    w.create_property("shop").await;
    w
}

impl World {
    async fn create_property(&self, slug: &str) {
        let app = http_app(&self.t);
        let mut start = wrapt_identity::StartSession::new(MAYA, wrapt_identity::SignInMethod::Dev);
        start.auth_time = Some(self.t.clock.now());
        let session = self
            .t
            .app
            .platform
            .identity
            .start_session(start)
            .await
            .unwrap();
        let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
        let csrf = authenticate(&self.t, &cookie).await.csrf_token.unwrap();
        let body = json!({"slug": slug, "name": "Fictional shop", "kind": "web",
            "hosts": [{"host": format!("www.{slug}.example")}], "internal_networks": ["192.0.2.0/24"]});
        let request = Request::builder()
            .method("POST")
            .uri("/api/v1/analytics/properties")
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, APP_ORIGIN)
            .header("x-csrf-token", csrf)
            .header("idempotency-key", Uuid::now_v7().to_string())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let response = send(&app, request, None).await;
        assert_eq!(response.status().as_u16(), 201);
    }

    fn deps(&self) -> WebDeps {
        let p = &self.t.app.platform;
        WebDeps {
            db: p.db.clone(),
            settings: p.settings.clone(),
            events: p.events.clone(),
            properties: self.analytics.clone(),
            query: self.analytics.clone(),
            catalog: self.analytics.clone(),
            catalog_reads: self.analytics.clone(),
            jobs: p.late_jobs.clone(),
            ..wrapt_app::modules::web::deps(p)
        }
    }

    fn catalog(&self) -> Arc<dyn CatalogService> {
        self.analytics.clone()
    }

    fn service(&self) -> wrapt_web::Service {
        web_service(self.deps())
    }

    fn cx(&self, kind: PrincipalKind) -> Ctx {
        let principal = Principal::new(TOM, Role::Member, kind);
        let clock: Arc<dyn Clock> = self.t.clock.clone();
        Ctx::builder(Actor::User { user_id: TOM }, principal, clock)
            .build()
            .unwrap()
    }

    fn system(&self) -> Ctx {
        Ctx::system("web-goal-metrics-test", self.t.clock.clone())
    }

    async fn sync(&self) -> SyncReport {
        sync_goal_metrics(&self.deps(), self.t.clock.clone(), None)
            .await
            .unwrap()
    }

    async fn mapping(&self, goal: &str) -> Vec<(String, String, i64, String)> {
        sqlx::query_as(
            "SELECT m.unit, m.metric_key, m.metric_version, m.match_hash FROM web.goal_metric m \
             JOIN web.goal g ON g.id = m.goal_id WHERE g.slug = $1 ORDER BY m.unit",
        )
        .bind(goal)
        .fetch_all(self.t.test.admin())
        .await
        .unwrap()
    }

    async fn metric_slugs(&self) -> Vec<String> {
        let list = self
            .catalog()
            .list(
                &self.system(),
                ListMetrics {
                    q: Some("web_shop".to_owned()),
                    namespace: Some("shop".to_owned()),
                    limit: Some(100),
                    ..ListMetrics::default()
                },
            )
            .await
            .unwrap();
        let mut slugs: Vec<String> = list.items.into_iter().map(|m| m.slug).collect();
        slugs.sort();
        slugs
    }

    /// Inserts a path goal the way a DT5a database holds it: a row, no mapping, no event.
    async fn legacy_path_goal(&self, slug: &str, pattern: &str) {
        let property: i16 = sqlx::query_scalar("SELECT 1::smallint")
            .fetch_one(self.t.test.admin())
            .await
            .unwrap();
        let _ = property;
        let id: i16 = self
            .deps()
            .properties
            .property(&self.system(), "shop")
            .await
            .unwrap()
            .id
            .try_into()
            .unwrap();
        sqlx::query(
            "INSERT INTO web.goal (id, property_id, slug, name, kind, definition, version, \
             created_at, updated_at, created_by, created_via, updated_by, updated_via) \
             VALUES ($1, $2, $3, $4, 'path', $5, 1, now(), now(), $6, '{}', $6, '{}')",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(slug)
        .bind(format!("Reached {slug}"))
        .bind(json!({"pattern": pattern}))
        .bind(TOM.as_uuid())
        .execute(self.t.test.admin())
        .await
        .unwrap();
    }
}

fn event_goal(slug: &str, event: &str, path: &str) -> CreateGoal {
    CreateGoal {
        slug: slug.to_owned(),
        name: format!("Goal {slug}"),
        description: String::new(),
        kind: GoalKind::Event,
        definition: GoalDefinition::Event(EventDefinition {
            event: event.to_owned(),
            filters: vec![wrapt_analytics_api::MatchFilter {
                field: "path".to_owned(),
                op: wrapt_analytics_api::MatchOp::Eq,
                value: path.to_owned(),
            }],
        }),
    }
}

fn rule(value: &str) -> VirtualEventRule {
    VirtualEventRule {
        field: RuleField::DataTrack,
        op: wrapt_analytics_api::MatchOp::Eq,
        value: value.to_owned(),
    }
}

#[tokio::test]
async fn goals_from_before_dt5b_get_both_metrics_on_the_first_run_and_reruns_change_nothing() {
    let w = world().await;
    w.legacy_path_goal("pricing", "/pricing").await;
    let report = w.sync().await;
    assert_eq!(
        report,
        SyncReport {
            created: 2,
            ..SyncReport::default()
        }
    );
    assert_eq!(
        w.metric_slugs().await,
        [
            "web_shop_pricing_per_session",
            "web_shop_pricing_per_visitor"
        ]
    );
    let rows = w.mapping("pricing").await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, "session");
    assert_eq!(rows[1].0, "visitor");
    for (unit, key, version, hash) in &rows {
        assert_eq!(*version, 1);
        assert_eq!(hash.len(), 64);
        let view = w.catalog().get(&w.system(), key).await.unwrap();
        assert_eq!(view.status, MetricStatus::Draft);
        assert_eq!(view.namespace, "shop");
        assert_eq!(
            view.owner_id,
            Some(TOM.as_uuid()),
            "owned by the goal's creator"
        );
        assert_eq!(
            view.spec.unit,
            if unit == "session" {
                MetricUnit::Session
            } else {
                MetricUnit::Visitor
            }
        );
        assert_eq!(view.name, format!("Reached pricing per {unit}"));
        let numerator = view.spec.numerator.as_ref().unwrap();
        assert_eq!(numerator.event.names(), ["$pageview"]);
        assert_eq!(numerator.filters[0].field, "path");
        assert_eq!(numerator.filters[0].value, Some(json!("/pricing")));
        let versions = w.catalog().versions(&w.system(), key).await.unwrap();
        assert_eq!(versions[0].created_by, Some(SYSTEM_USER_ID.as_uuid()));
    }
    // A rerun changes nothing: no new versions, nothing created.
    let again = w.sync().await;
    assert_eq!(
        again,
        SyncReport {
            unchanged: 2,
            ..SyncReport::default()
        }
    );
    assert_eq!(w.mapping("pricing").await, rows);
    for (_, key, _, _) in &rows {
        assert_eq!(
            w.catalog().versions(&w.system(), key).await.unwrap().len(),
            1
        );
    }
}

#[tokio::test]
async fn editing_a_goals_filter_creates_version_two_and_updates_the_mapping() {
    let w = world().await;
    let svc = w.service();
    let cx = w.cx(PrincipalKind::Session);
    svc.create_goal(
        &cx,
        "shop",
        event_goal("signup", "signup_completed", "/join"),
    )
    .await
    .unwrap();
    w.sync().await;
    let before = w.mapping("signup").await;
    svc.update_goal(
        &cx,
        "shop",
        "signup",
        UpdateGoal {
            definition: Some(event_goal("signup", "signup_completed", "/welcome").definition),
            ..UpdateGoal::default()
        },
        None,
    )
    .await
    .unwrap();
    // A rename alone changes no computation: nothing new.
    svc.update_goal(
        &cx,
        "shop",
        "signup",
        UpdateGoal {
            name: Some("Signed up".to_owned()),
            ..UpdateGoal::default()
        },
        None,
    )
    .await
    .unwrap();
    let report = w.sync().await;
    assert_eq!(
        report,
        SyncReport {
            versioned: 2,
            ..SyncReport::default()
        }
    );
    let after = w.mapping("signup").await;
    for (b, a) in before.iter().zip(&after) {
        assert_eq!((&a.0, &a.1), (&b.0, &b.1));
        assert_eq!(a.2, 2);
        assert_ne!(a.3, b.3);
        let view = w.catalog().get(&w.system(), &a.1).await.unwrap();
        assert_eq!(view.current_version, 2);
        let numerator = view.spec.numerator.unwrap();
        assert_eq!(numerator.event.names(), ["signup_completed"]);
        assert_eq!(numerator.filters[0].value, Some(json!("/welcome")));
    }
    assert_eq!(w.metric_slugs().await.len(), 2, "no duplicates");
}

#[tokio::test]
async fn editing_the_virtual_events_rule_creates_version_two_for_its_goals() {
    let w = world().await;
    let svc = w.service();
    let cx = w.cx(PrincipalKind::Session);
    svc.create_virtual_event(
        &cx,
        "shop",
        CreateVirtualEvent {
            slug: "cta".to_owned(),
            name: "CTA".to_owned(),
            description: String::new(),
            event: VirtualEventBase::Click,
            rules: vec![rule("cta")],
        },
    )
    .await
    .unwrap();
    svc.create_goal(
        &cx,
        "shop",
        CreateGoal {
            slug: "cta_click".to_owned(),
            name: "CTA click".to_owned(),
            description: String::new(),
            kind: GoalKind::VirtualEvent,
            definition: GoalDefinition::VirtualEvent(VirtualEventDefinition {
                virtual_event: "cta".to_owned(),
            }),
        },
    )
    .await
    .unwrap();
    w.sync().await;
    let before = w.mapping("cta_click").await;
    assert_eq!(before.len(), 2);
    svc.update_virtual_event(
        &cx,
        "shop",
        "cta",
        UpdateVirtualEvent {
            rules: Some(vec![rule("cta-hero")]),
            ..UpdateVirtualEvent::default()
        },
        None,
    )
    .await
    .unwrap();
    let report = w.sync().await;
    assert_eq!(report.versioned, 2, "{report:?}");
    let after = w.mapping("cta_click").await;
    for (b, a) in before.iter().zip(&after) {
        assert_eq!(a.2, 2);
        assert_ne!(a.3, b.3);
        let view = w.catalog().get(&w.system(), &a.1).await.unwrap();
        let numerator = view.spec.numerator.unwrap();
        assert_eq!(numerator.event.names(), ["$click"]);
        assert_eq!(numerator.filters[0].field, "properties.data_track");
        assert_eq!(numerator.filters[0].value, Some(json!("cta-hero")));
    }
}

#[tokio::test]
async fn a_run_interrupted_after_creating_the_metric_adopts_it() {
    let w = world().await;
    w.legacy_path_goal("docs", "/docs/*").await;
    // The interrupted run: the visitor metric was created, its mapping never was.
    let property = w
        .deps()
        .properties
        .property(&w.system(), "shop")
        .await
        .unwrap();
    let goal = w
        .service()
        .get_goal(&w.cx(PrincipalKind::Session), "shop", "docs")
        .await
        .unwrap();
    let spec = wrapt_web::goal_metric_spec(
        "shop",
        &property.namespace,
        &goal,
        TOM.as_uuid(),
        wrapt_web::GoalMetricUnit::Visitor,
    );
    assert_eq!(spec.slug, "web_shop_docs_per_visitor");
    let made = CatalogService::create(
        &*w.analytics,
        &w.system(),
        wrapt_analytics_api::CreateMetric {
            spec: Some(spec),
            yaml: None,
        },
    )
    .await
    .unwrap();
    assert!(w.mapping("docs").await.is_empty());
    let report = w.sync().await;
    assert_eq!(
        report,
        SyncReport {
            adopted: 1,
            created: 1,
            ..SyncReport::default()
        }
    );
    let rows = w.mapping("docs").await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].1, made.key, "the existing metric is adopted");
    assert_eq!(rows[1].2, 1);
    assert_eq!(w.metric_slugs().await.len(), 2, "no duplicate");
}

#[tokio::test]
async fn archiving_a_goal_leaves_its_metrics_and_mapping() {
    let w = world().await;
    let svc = w.service();
    let cx = w.cx(PrincipalKind::Session);
    svc.create_goal(&cx, "shop", event_goal("trial", "trial_started", "/trial"))
        .await
        .unwrap();
    w.sync().await;
    let rows = w.mapping("trial").await;
    svc.archive_goal(&cx, "shop", "trial", None).await.unwrap();
    let report = w.sync().await;
    assert_eq!(
        report,
        SyncReport::default(),
        "archived goals are not visited"
    );
    assert_eq!(w.mapping("trial").await, rows);
    assert_eq!(w.metric_slugs().await.len(), 2);
    for (_, key, _, _) in &rows {
        w.catalog().get(&w.system(), key).await.unwrap();
    }
}

#[tokio::test]
async fn a_goal_event_enqueues_the_sync_job_and_the_job_never_runs_as_the_requester() {
    let w = world().await;
    let svc = w.service();
    // Even a goal whose creator is an ordinary member ends with system-made metrics.
    svc.create_goal(
        &w.cx(PrincipalKind::Session),
        "shop",
        event_goal("pay", "paid", "/pay"),
    )
    .await
    .unwrap();
    // The consumer of the goal event queues the sync job for the goal's property.
    let outcome = wrapt_testkit::events::drain(&w.t.app.platform.events, w.t.test.db())
        .await
        .unwrap();
    let queued: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT args FROM jobs.job WHERE kind = $1")
            .bind(wrapt_web::GOAL_METRICS_KIND)
            .fetch_all(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(queued, [json!({"property": "shop"})], "{outcome:?}");
    w.sync().await;
    let rows = w.mapping("pay").await;
    assert_eq!(rows.len(), 2);
    for (_, key, _, _) in rows {
        let versions = w.catalog().versions(&w.system(), &key).await.unwrap();
        assert_eq!(versions[0].created_by, Some(SYSTEM_USER_ID.as_uuid()));
    }
    // Agents cannot write goals in DT5a, and the catalog refuses them too: the sync is the
    // only writer of goal metrics.
    let agent = w.cx(PrincipalKind::Agent);
    assert!(
        svc.create_goal(&agent, "shop", event_goal("bot", "x", "/x"))
            .await
            .is_err()
    );
    let _ = PathDefinition {
        pattern: String::new(),
    };
}

/// DT5b review M2: the nightly run fans out one job per property with the ordering key the
/// event-triggered jobs use, so the jobs platform never runs two syncs of one property at once
/// (an older snapshot could otherwise overwrite a newer catalog definition, and the newer run's
/// stored hash would hide the damage from later repairs).
#[tokio::test]
async fn the_nightly_run_queues_one_ordered_job_per_property() {
    use wrapt_jobs::JobDraft;
    use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

    let w = world().await;
    w.create_property("blog").await;
    let svc = w.service();
    for property in ["shop", "blog"] {
        svc.create_goal(
            &w.cx(PrincipalKind::Session),
            property,
            event_goal("pay", "paid", "/pay"),
        )
        .await
        .unwrap();
    }
    // The goal events' own jobs are not under test: remove them, then run the nightly job.
    wrapt_testkit::events::drain(&w.t.app.platform.events, w.t.test.db())
        .await
        .unwrap();
    sqlx::query("DELETE FROM jobs.job WHERE kind = $1")
        .bind(wrapt_web::GOAL_METRICS_KIND)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let jobs = w.t.app.platform.late_jobs.get().unwrap();
    let cx = w.system();
    let mut tx = wrapt_db::Tx::begin(w.t.test.db(), wrapt_web::SCHEMA, &cx)
        .await
        .unwrap();
    jobs.enqueue(
        &mut tx,
        JobDraft::new(wrapt_web::GOAL_METRICS_KIND, &json!({})),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    drain_until_idle(&w.t.app.jobs, w.t.test.db(), DrainOptions::new())
        .await
        .unwrap();
    let rows: Vec<(serde_json::Value, Option<String>)> = sqlx::query_as(
        "SELECT args, ordering_key FROM jobs.job WHERE kind = $1 ORDER BY args::text",
    )
    .bind(wrapt_web::GOAL_METRICS_KIND)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        rows,
        [
            (json!({}), None),
            (
                json!({"property": "blog"}),
                Some("web-goal-metrics:blog".to_owned())
            ),
            (
                json!({"property": "shop"}),
                Some("web-goal-metrics:shop".to_owned())
            ),
        ]
    );
    // The per-property jobs did the work: both properties have their mappings.
    assert_eq!(w.mapping("pay").await.len(), 4);
}

#[tokio::test]
async fn a_goal_metric_sync_completes_on_a_web_pool_of_one_connection() {
    let w = world().await;
    w.legacy_path_goal("pricing", "/pricing").await;
    // The Web pool has a single connection: the fence hold and the mapping write share it.
    let pool = wrapt_db::Db::pool_options(1, std::time::Duration::from_secs(3))
        .connect_with(w.t.test.connect_options())
        .await
        .unwrap();
    let mut deps = w.deps();
    deps.db = wrapt_db::Db::from_pool(pool, w.t.test.db().statement_timeout());
    let report = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        sync_goal_metrics(&deps, w.t.clock.clone(), None),
    )
    .await
    .expect("the sync stalled")
    .unwrap();
    assert_eq!(report.created, 2);
    assert_eq!(w.mapping("pricing").await.len(), 2);
}
