//! The query service on real Postgres and ClickHouse (plan DT4 A10, D13 to D16): metric series
//! (certified and pinned versions, segments, compare, `explain`), authorization by source, the
//! agent pool, ad hoc queries, experiment evaluation, `compile_unit_values` and the event
//! catalog. Series and sums are compared with the compilers run directly on the same golden
//! fixture. Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*` (the tests skip
//! without ClickHouse and fail under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::fixture;
use crate::revenue_fixture;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_analytics::compile::funnel::{
    FunnelInput, FunnelRow, SAME_MS_NOTE, compile_funnel, shape_funnel,
};
use wrapt_analytics::compile::metric::{MetricInput, MetricRow, compile_metric, shape_series};
use wrapt_analytics::compile::retention::{
    RetentionInput, RetentionRow, ReturnSelector, compile_retention, shape_retention,
};
use wrapt_analytics::compile::trend::{
    TrendInput, TrendRow, compare_range, compile_trend, shape_trend,
};
use wrapt_analytics::compile::unit_values::{
    ArmDayRow, ArmSumsRow, ArmUnitsRow, CountRow, EvaluateInput, UnitValueRow, UnitValuesInput,
    compile_evaluate, compile_unit_values, raw_exposure_source, shape_arms, shape_diagnostics,
    shape_units_without_data,
};
use wrapt_analytics::compile::{Compiled, Dbs, exec_rows};
use wrapt_analytics::exec::{Executor, Limits};
use wrapt_analytics::revenue::RevenueWatermark;
use wrapt_analytics::{
    AnalyticsDeps, Service, module_events, module_graph, run_metric_daily_backfill,
    run_metric_daily_nightly, run_metric_daily_today, run_sessions, service, service_with_executor,
};
use wrapt_analytics_api::{
    AccountDirectory, AccountUsage, AdHocQuery, AdHocResult, AnalyticsError, Cap, CatalogService,
    Compare, Covariate, CreateMetric, EvaluateRequest, ExposureWindow, MetricQueryRequest,
    MetricRef, MetricSpec, QueryService, SpecDuration, TimeRange, UnitType, UsagePublisher, Window,
    WindowFrom,
};
use wrapt_core::actor::{AgentInfo, AgentKind};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, DataClass, DataClassSet, Principal, PrincipalKind, Role, ScopeSet,
};
use wrapt_core::time::ManualClock;
use wrapt_core::{Actor, Ctx, Timestamp};
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphRegistry, OutboxSink};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
use wrapt_testkit::{TestDb, manual_clock};

use crate::reference;

use fixture::{Env, Fixture, NS_TOUCAN, build};

const FROM: &str = "2026-08-03T00:00:00Z";
const TO: &str = "2026-10-12T00:00:00Z";

fn ts(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn user(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(
        0x0192_0000_0000_7000_8000_0000_0000_0000 + n,
    ))
}
fn member(n: u128) -> Principal {
    Principal::new(user(n), Role::Member, PrincipalKind::Session)
}
fn guest(n: u128) -> Principal {
    Principal::new(user(n), Role::Guest, PrincipalKind::Session)
}
fn revenue_member(n: u128) -> Principal {
    member(n).with_data_classes(DataClassSet::from_iter([DataClass::Revenue]))
}
fn token(n: u128, scopes: &[&str]) -> Principal {
    let scopes: ScopeSet = serde_json::from_value(json!(scopes)).unwrap();
    Principal::new(user(n), Role::Member, PrincipalKind::Pat).with_scopes(scopes)
}

struct Fx {
    test: TestDb,
    clock: Arc<ManualClock>,
    svc: Service,
    env: Env,
    fx: Fixture,
    dbs: Dbs,
    deps: AnalyticsDeps,
}

async fn identity(test: &TestDb, clock: Arc<ManualClock>) -> Identity {
    let mut config = IdentityConfig::new("https://wrapt.example".parse().unwrap());
    config.workspace_domains = vec!["wrapt.example".to_owned()];
    let identity = Identity::new(
        IdentityDeps {
            db: test.db().clone(),
            clock,
            sink: Arc::new(TracingSink),
            membership: Vec::new(),
        },
        config,
        &RuntimeEnv {
            env_name: "development".into(),
            listen_addrs: vec!["127.0.0.1:0".parse().unwrap()],
            in_container: false,
        },
    )
    .unwrap();
    let emails: Vec<String> = (1..=9).map(|n| format!("user{n}@wrapt.example")).collect();
    let handles: Vec<String> = (1..=9).map(|n| format!("@user{n}")).collect();
    let seeds: Vec<_> = (1..=9)
        .map(|n| SeedUser {
            id: user(n),
            email: &emails[usize::try_from(n - 1).unwrap()],
            handle: &handles[usize::try_from(n - 1).unwrap()],
            display_name: "Fictional person",
            role: if n == 3 { Role::Guest } else { Role::Member },
        })
        .collect();
    identity.seed_users(&seeds).await.unwrap();
    identity
}

impl Fx {
    async fn new(name: &str) -> Option<Self> {
        Self::with_executor(name, None).await
    }

    /// As [`Fx::new`], with the schema and the properties but no fixture rows: for a test that
    /// inserts what it checks. The sessions job then rebuilds that day, not the fixture's ten
    /// weeks, each a statement of its own.
    async fn without_rows(name: &str) -> Option<Self> {
        let env = Env::new(name).await?;
        Self::over(env, build(), None).await
    }

    async fn with_executor(name: &str, limits: Option<Limits>) -> Option<Self> {
        let env = Env::new(name).await?;
        let fx = build();
        env.load(&fx).await;
        Self::over(env, fx, limits).await
    }

    async fn over(env: Env, fx: Fixture, limits: Option<Limits>) -> Option<Self> {
        let dbs = env.compile_dbs();
        let test = TestDb::new().await.unwrap();
        let clock = manual_clock();
        let identity = identity(&test, clock.clone()).await;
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
        let deps = AnalyticsDeps {
            db: test.db().clone(),
            settings,
            clock: clock.clone(),
            graph,
            events,
            identity,
            clickhouse: Some(env.handle.clone()),
            archive: None,
            jobs: wrapt_jobs::LateJobs::new(),
        };
        let svc = match limits {
            Some(limits) => service_with_executor(
                deps.clone(),
                Arc::new(Executor::with_limits(Some(env.handle.clone()), limits)),
            ),
            None => service(deps.clone()),
        };
        let this = Self {
            test,
            clock,
            svc,
            env,
            fx,
            dbs,
            deps,
        };
        this.properties().await;
        Some(this)
    }

    /// The properties of the fixture namespaces, complete up to a few minutes before "now".
    async fn properties(&self) {
        for (id, slug, namespace) in [
            (1_i16, "web", "toucan"),
            (2, "quince-app", "quince"),
            (3, "pinned", "pin"),
            (4, "funnels", "fun"),
            (5, "retention", "ret"),
        ] {
            sqlx::query(
                "INSERT INTO analytics.property
                     (id, slug, name, kind, namespace, timezone, version, created_at, updated_at,
                      project_id)
                 OVERRIDING SYSTEM VALUE
                 VALUES ($1, $2, 'Fictional property', 'web', $3, 'UTC', 1,
                         '2026-07-01T00:00:00Z', '2026-07-01T00:00:00Z', '01930000-0000-7000-8000-00000000de01')",
            )
            .bind(id)
            .bind(slug)
            .bind(namespace)
            .execute(self.test.admin())
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO analytics.reconcile_state (id, last_success_started_at)
             VALUES (true, $1::text::timestamptz)",
        )
        .bind("2026-10-20T13:00:00Z")
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    fn cx(&self, principal: Principal) -> Ctx {
        Ctx::builder(
            Actor::User {
                user_id: principal.user_id,
            },
            principal,
            self.clock.clone(),
        )
        .build()
        .unwrap()
    }

    fn agent_cx(&self, scopes: &[&str]) -> Ctx {
        let info = AgentInfo {
            kind: AgentKind::Thread,
            reference: "TH-1".parse().unwrap(),
            grant_id: GrantId::new(),
            provider: "codex".to_owned(),
        };
        let scopes: ScopeSet = serde_json::from_value(json!(scopes)).unwrap();
        let principal = Principal::new(user(1), Role::Member, PrincipalKind::Agent)
            .with_scopes(scopes)
            .with_agent(AgentScope::new(
                info.grant_id,
                info.reference.clone(),
                "2030-01-01T00:00:00Z".parse().unwrap(),
            ));
        Ctx::builder(
            Actor::Agent {
                user_id: user(1),
                agent: info,
            },
            principal,
            self.clock.clone(),
        )
        .build()
        .unwrap()
    }

    async fn create(&self, who: Principal, spec: Value) -> wrapt_analytics_api::MetricView {
        CatalogService::create(
            &self.svc,
            &self.cx(who),
            CreateMetric {
                spec: Some(serde_json::from_value(spec).unwrap()),
                yaml: None,
            },
        )
        .await
        .unwrap()
    }

    async fn version(&self, who: Principal, key: &str, spec: Value) {
        let cx = self.cx(who);
        let current = CatalogService::get(&self.svc, &cx, key).await.unwrap();
        CatalogService::new_version(
            &self.svc,
            &cx,
            key,
            wrapt_analytics_api::NewMetricVersion {
                spec: Some(serde_json::from_value(spec).unwrap()),
                yaml: None,
            },
            current.version,
        )
        .await
        .unwrap();
    }

    /// Marks a version certified without the two-person flow (the catalog tests cover that).
    async fn certify_directly(&self, key: &str, version: i32) {
        sqlx::query(
            "UPDATE analytics.metric SET certified_version = $2, status = 'certified' WHERE key = $1",
        )
        .bind(key)
        .bind(version)
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    fn range() -> TimeRange {
        TimeRange::Between {
            from: ts(FROM),
            to: ts(TO),
        }
    }
}

fn spec_of(extra: Value) -> Value {
    let mut base = json!({
        "slug": "m_test", "name": "Test", "source": "product", "namespace": "toucan",
        "type": "count", "unit": "account", "grain": "week", "event": "purchase",
    });
    let Value::Object(map) = extra else { panic!() };
    for (k, v) in map {
        base[k] = v;
    }
    base
}

fn request(range: TimeRange) -> MetricQueryRequest {
    MetricQueryRequest {
        version: None,
        range,
        grain: None,
        segments: vec![],
        filters: vec![],
        compare: None,
        timezone: None,
        explain: false,
    }
}

/// The series the compiler and ClickHouse give for `spec` directly.
async fn direct_series(
    fx: &Fx,
    spec: &MetricSpec,
    segments: &[String],
    from: &str,
    to: &str,
    data_through: Timestamp,
) -> Vec<wrapt_analytics_api::Series> {
    direct_in(
        fx,
        spec,
        segments,
        spec.grain,
        "UTC",
        from,
        to,
        data_through,
    )
    .await
}

/// [`direct_series`] with a grain and a time zone.
#[allow(clippy::too_many_arguments)]
async fn direct_in(
    fx: &Fx,
    spec: &MetricSpec,
    segments: &[String],
    grain: wrapt_analytics_api::Grain,
    timezone: &str,
    from: &str,
    to: &str,
    data_through: Timestamp,
) -> Vec<wrapt_analytics_api::Series> {
    let input = MetricInput {
        spec,
        dbs: &fx.dbs,
        property_ids: fx.fx.property_ids(&spec.namespace),
        property_slugs: fx.fx.property_slugs(),
        segments,
        filters: &[],
        grain,
        timezone,
        from: ts(from),
        to: ts(to),
    };
    let compiled = compile_metric(&input).unwrap();
    let rows: Vec<MetricRow> = exec_rows(&fx.env.handle, &compiled.compiled, &[])
        .await
        .unwrap();
    shape_series(&compiled.shape, &rows, data_through).series
}

fn spec_from(value: Value) -> MetricSpec {
    serde_json::from_value(value).unwrap()
}

// ---------------------------------------------------------------------------------------------
// Metric series.

#[tokio::test]
async fn a_certified_metric_serves_the_certified_version_and_a_pin_serves_that_one() {
    let Some(fx) = Fx::new("qs_certified").await else {
        return;
    };
    let v1 = spec_of(json!({}));
    let v2 = spec_of(json!({"event": "signup"}));
    fx.create(member(1), v1.clone()).await;
    fx.version(member(1), "MET-1", v2.clone()).await;
    fx.certify_directly("MET-1", 1).await;
    let cx = fx.cx(member(2));
    let through = ts("2026-10-20T12:58:00Z");

    let default = QueryService::query_metric(&fx.svc, &cx, "MET-1", request(Fx::range()))
        .await
        .unwrap();
    assert_eq!(default.meta.version, Some(1));
    assert_eq!(
        default.series,
        direct_series(&fx, &spec_from(v1.clone()), &[], FROM, TO, through).await
    );

    let mut pinned = request(Fx::range());
    pinned.version = Some(2);
    let pinned = QueryService::query_metric(&fx.svc, &cx, "MET-1", pinned)
        .await
        .unwrap();
    assert_eq!(pinned.meta.version, Some(2));
    assert_eq!(
        pinned.series,
        direct_series(&fx, &spec_from(v2), &[], FROM, TO, through).await
    );
    assert_ne!(default.series, pinned.series, "the two versions differ");

    let mut missing = request(Fx::range());
    missing.version = Some(9);
    let err = QueryService::query_metric(&fx.svc, &cx, "MET-1", missing)
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::NotFound);
    let err = QueryService::query_metric(&fx.svc, &cx, "MET-99", request(Fx::range()))
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::NotFound);

    // A draft serves its current version.
    fx.create(
        member(1),
        spec_of(json!({"slug": "m_draft", "event": "signup"})),
    )
    .await;
    let draft = QueryService::query_metric(&fx.svc, &cx, "MET-2", request(Fx::range()))
        .await
        .unwrap();
    assert_eq!(draft.meta.version, Some(1));
}

#[tokio::test]
async fn segments_compare_and_the_meta_round_trip() {
    let Some(fx) = Fx::new("qs_segments").await else {
        return;
    };
    let spec = spec_of(json!({"type": "unique", "event": ["purchase", "signup"]}));
    let view = fx.create(member(1), spec.clone()).await;
    let cx = fx.cx(member(2));
    let from = "2026-09-14T00:00:00Z";
    let to = "2026-10-12T00:00:00Z";
    let mut req = request(TimeRange::Between {
        from: ts(from),
        to: ts(to),
    });
    req.segments = vec!["account.plan".to_owned()];
    req.compare = Some(Compare::PreviousPeriod);
    let got = QueryService::query_metric(&fx.svc, &cx, "MET-1", req.clone())
        .await
        .unwrap();
    let through = ts("2026-10-20T12:58:00Z");
    let parsed = spec_from(spec);
    let segs = vec!["account.plan".to_owned()];
    assert_eq!(
        got.series,
        direct_series(&fx, &parsed, &segs, from, to, through).await
    );
    let (cfrom, cto) = compare_range(ts(from), ts(to), Compare::PreviousPeriod).unwrap();
    assert_eq!(
        got.compare.unwrap(),
        direct_series(
            &fx,
            &parsed,
            &segs,
            &cfrom.to_string(),
            &cto.to_string(),
            through
        )
        .await
    );
    assert!(got.series.len() >= 2, "a series per plan");

    let meta = got.meta;
    assert_eq!(meta.version, Some(1));
    assert_eq!(meta.freshness, through);
    assert!(!meta.sampled);
    let id: Uuid = meta.query_id.parse().unwrap();
    assert_eq!(id.get_version_num(), 7);
    assert_eq!(meta.unit, Some(wrapt_analytics_api::MetricUnit::Account));
    assert_eq!(
        meta.direction,
        Some(wrapt_analytics_api::Direction::Increase)
    );
    assert_eq!(meta.data_class, None);
    assert!(!meta.deprecated && !meta.estimate);
    assert_eq!(meta.description, view.sentence);
    assert_eq!(meta.sql, None, "no explain, no SQL");
    assert!(meta.definition_changes.is_empty());

    // A second identical request is a cache hit: the same answer.
    let again = QueryService::query_metric(&fx.svc, &cx, "MET-1", req)
        .await
        .unwrap();
    assert_eq!(again.series, got.series);
    assert_eq!(again.meta.query_id, meta.query_id, "the cached response");
}

#[tokio::test]
async fn definition_changes_name_the_versions_made_inside_the_range() {
    let Some(fx) = Fx::new("qs_changes").await else {
        return;
    };
    fx.create(member(1), spec_of(json!({}))).await;
    fx.clock.advance(jiff::SignedDuration::from_secs(3600));
    fx.version(member(1), "MET-1", spec_of(json!({"event": "signup"})))
        .await;
    // Ranges end at the minute, so look from a few minutes later.
    fx.clock.advance(jiff::SignedDuration::from_secs(300));
    let cx = fx.cx(member(2));
    let now = cx.now();
    let mut req = request(TimeRange::Between {
        from: ts(FROM),
        to: ts(TO),
    });
    req.version = Some(2);
    let none = QueryService::query_metric(&fx.svc, &cx, "MET-1", req)
        .await
        .unwrap();
    assert!(
        none.meta.definition_changes.is_empty(),
        "v2 is after the range"
    );
    let mut req = request(TimeRange::Last {
        last: "30d".parse::<SpecDuration>().unwrap(),
    });
    req.version = Some(2);
    let some = QueryService::query_metric(&fx.svc, &cx, "MET-1", req)
        .await
        .unwrap();
    assert_eq!(some.meta.definition_changes.len(), 1);
    assert_eq!(some.meta.definition_changes[0].version, 2);
    assert!(some.meta.definition_changes[0].at <= now);
}

#[tokio::test]
async fn explain_returns_the_sql_only_to_callers_who_may_read_the_metric() {
    let Some(fx) = Fx::new("qs_explain").await else {
        return;
    };
    fx.create(member(1), spec_of(json!({}))).await;
    let mut req = request(Fx::range());
    req.explain = true;
    let reader = QueryService::query_metric(
        &fx.svc,
        &fx.cx(token(2, &["product:read"])),
        "MET-1",
        req.clone(),
    )
    .await
    .unwrap();
    let sql = reader.meta.sql.expect("explain returns the SQL");
    assert!(sql.contains("events"), "{sql}");
    // Without the scope there is no answer at all, so no SQL.
    let err = QueryService::query_metric(&fx.svc, &fx.cx(token(2, &["tasks:read"])), "MET-1", req)
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::Forbidden);

    // A revenue metric: without the class the caller is refused before anything is compiled.
    let mrr = json!({
        "slug": "new_mrr", "name": "New MRR", "source": "revenue", "namespace": "toucan",
        "type": "sum", "unit": "account",
        "fact": {"view": "facts", "column": "mrr_delta_cents", "time": "event_ts",
                 "filters": [{"field": "kind", "op": "eq", "value": "new"}]},
    });
    fx.create(revenue_member(1), mrr).await;
    let mut req = request(Fx::range());
    req.explain = true;
    let err = QueryService::query_metric(&fx.svc, &fx.cx(member(2)), "MET-2", req)
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::Forbidden);
}

#[tokio::test]
async fn revenue_metrics_need_the_class_and_then_wait_for_the_revenue_build() {
    let Some(fx) = Fx::new("qs_revenue").await else {
        return;
    };
    let mrr = json!({
        "slug": "new_mrr", "name": "New MRR", "source": "revenue", "namespace": "toucan",
        "type": "sum", "unit": "account",
        "fact": {"view": "facts", "column": "mrr_delta_cents", "time": "event_ts",
                 "filters": [{"field": "kind", "op": "eq", "value": "new"}]},
    });
    fx.create(revenue_member(1), mrr).await;
    let without =
        QueryService::query_metric(&fx.svc, &fx.cx(member(2)), "MET-1", request(Fx::range()))
            .await
            .unwrap_err();
    assert_eq!(without, AnalyticsError::Forbidden);
    let with = QueryService::query_metric(
        &fx.svc,
        &fx.cx(revenue_member(2)),
        "MET-1",
        request(Fx::range()),
    )
    .await
    .unwrap_err();
    assert_eq!(with, AnalyticsError::RevenueUnavailable);
    // A token with revenue:read but without the class is refused as well.
    let scoped = token(2, &["revenue:read"]);
    let err = QueryService::query_metric(&fx.svc, &fx.cx(scoped), "MET-1", request(Fx::range()))
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::Forbidden);
}

#[tokio::test]
async fn a_web_metric_reads_with_web_read_only_and_guests_are_refused() {
    let Some(fx) = Fx::new("qs_web").await else {
        return;
    };
    fx.create(
        member(1),
        spec_of(json!({"slug": "web_views", "source": "web", "event": "$pageview"})),
    )
    .await;
    fx.create(member(1), spec_of(json!({"slug": "prod_buys"})))
        .await;
    let web_only = fx.cx(token(2, &["web:read"]));
    let ok = QueryService::query_metric(&fx.svc, &web_only, "MET-1", request(Fx::range()))
        .await
        .unwrap();
    assert_eq!(ok.meta.version, Some(1));
    let err = QueryService::query_metric(&fx.svc, &web_only, "MET-2", request(Fx::range()))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        AnalyticsError::Forbidden,
        "web:read does not read product metrics"
    );
    for key in ["MET-1", "MET-2"] {
        let err = QueryService::query_metric(&fx.svc, &fx.cx(guest(3)), key, request(Fx::range()))
            .await
            .unwrap_err();
        assert_eq!(err, AnalyticsError::Forbidden, "{key}");
    }
}

#[tokio::test]
async fn an_agent_goes_through_the_agent_pool() {
    // An agent pool with no slots and a short wait: an agent is busy, a member is not.
    let limits = Limits {
        agent_slots: 0,
        wait: Duration::from_millis(200),
        ..Limits::default()
    };
    let Some(fx) = Fx::with_executor("qs_agent_pool", Some(limits)).await else {
        return;
    };
    fx.create(member(1), spec_of(json!({}))).await;
    let agent = fx.agent_cx(&["product:read"]);
    let err = QueryService::query_metric(&fx.svc, &agent, "MET-1", request(Fx::range()))
        .await
        .unwrap_err();
    assert!(matches!(err, AnalyticsError::Busy { .. }), "{err:?}");
    QueryService::query_metric(&fx.svc, &fx.cx(member(2)), "MET-1", request(Fx::range()))
        .await
        .unwrap();
    // An agent without product:read is refused before it asks for a slot.
    let blind = fx.agent_cx(&["tasks:read"]);
    let err = QueryService::query_metric(&fx.svc, &blind, "MET-1", request(Fx::range()))
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::Forbidden);
}

// ---------------------------------------------------------------------------------------------
// Ad hoc queries.

fn adhoc(value: Value) -> AdHocQuery {
    serde_json::from_value(value).unwrap()
}

#[tokio::test]
async fn ad_hoc_trend_and_breakdown_equal_the_compilers() {
    let Some(fx) = Fx::new("qs_adhoc_trend").await else {
        return;
    };
    let cx = fx.cx(member(1));
    let body = json!({
        "kind": "trend",
        "series": [{"id": "A", "event": "purchase", "measure": {"type": "count"}}],
        "grain": "week",
        "range": {"from": "2026-09-14T00:00:00Z", "to": TO},
        "filters": [{"field": "namespace", "op": "eq", "value": "toucan"}],
        "compare": "previous_period",
        "explain": true,
    });
    let AdHocResult::Trend {
        series,
        compare,
        meta,
    } = QueryService::query(&fx.svc, &cx, adhoc(body.clone()))
        .await
        .unwrap()
    else {
        panic!("a trend")
    };
    let AdHocQuery::Trend(query) = adhoc(body) else {
        unreachable!()
    };
    let through = ts("2026-10-20T12:58:00Z");
    let run = |from: Timestamp, to: Timestamp| {
        let compiled = compile_trend(&TrendInput {
            query: &query,
            dbs: &fx.dbs,
            namespace: NS_TOUCAN,
            property_ids: fx.fx.property_ids(NS_TOUCAN),
            property_slugs: fx.fx.property_slugs(),
            timezone: "UTC",
            from,
            to,
        })
        .unwrap();
        let handle = fx.env.handle.clone();
        async move {
            let rows: Vec<TrendRow> = exec_rows(&handle, &compiled.compiled, &[]).await.unwrap();
            shape_trend(&compiled.shape, &rows, through)
        }
    };
    assert_eq!(series, run(ts("2026-09-14T00:00:00Z"), ts(TO)).await);
    let (cfrom, cto) =
        compare_range(ts("2026-09-14T00:00:00Z"), ts(TO), Compare::PreviousPeriod).unwrap();
    assert_eq!(compare.unwrap(), run(cfrom, cto).await);
    assert_eq!(meta.version, None);
    assert_eq!(meta.freshness, through);
    assert_eq!(meta.duplicate_rate, None);
    assert!(meta.sql.is_some(), "explain");

    // A breakdown.
    let body = json!({
        "kind": "breakdown",
        "measure": {"id": "A", "event": "purchase", "measure": {"type": "count"}},
        "fields": ["account.plan"], "range": {"from": FROM, "to": TO},
        "filters": [{"field": "namespace", "op": "eq", "value": "toucan"}],
    });
    let AdHocResult::Breakdown { rows, .. } = QueryService::query(&fx.svc, &cx, adhoc(body))
        .await
        .unwrap()
    else {
        panic!("a breakdown")
    };
    assert!(!rows.is_empty());
    assert!(rows.iter().all(|r| r.values.contains_key("account.plan")));
}

#[tokio::test]
async fn ad_hoc_funnels_note_same_millisecond_ties_and_retention_resolves_a_metric() {
    let Some(fx) = Fx::new("qs_adhoc_funnel").await else {
        return;
    };
    let cx = fx.cx(member(1));
    let body = json!({
        "kind": "funnel",
        "steps": [{"event": "signup"}, {"event": "purchase"}], "window": "14d",
        "unit": "user", "order": "ordered",
        "range": {"from": FROM, "to": TO},
        "filters": [{"field": "namespace", "op": "eq", "value": "toucan"}],
    });
    let AdHocResult::Funnel { funnels, meta, .. } =
        QueryService::query(&fx.svc, &cx, adhoc(body.clone()))
            .await
            .unwrap()
    else {
        panic!("a funnel")
    };
    assert_eq!(meta.notes, vec![SAME_MS_NOTE.to_owned()]);
    let AdHocQuery::Funnel(query) = adhoc(body) else {
        unreachable!()
    };
    let compiled = compile_funnel(&FunnelInput {
        query: &query,
        dbs: &fx.dbs,
        namespace: NS_TOUCAN,
        property_ids: fx.fx.property_ids(NS_TOUCAN),
        property_slugs: fx.fx.property_slugs(),
        from: ts(FROM),
        to: ts(TO),
    })
    .unwrap();
    let rows: Vec<FunnelRow> = exec_rows(&fx.env.handle, &compiled.compiled, &[])
        .await
        .unwrap();
    assert_eq!(funnels, shape_funnel(&compiled.shape, &rows));

    // Retention whose return event is a metric.
    fx.create(
        member(1),
        spec_of(json!({"type": "unique", "event": "purchase"})),
    )
    .await;
    let body = json!({
        "kind": "retention",
        "cohort": "signup", "return": {"metric": "MET-1"},
        "period": "week", "periods": 3, "mode": "bounded", "unit": "user",
        "range": {"from": FROM, "to": TO},
        "filters": [{"field": "namespace", "op": "eq", "value": "toucan"}],
    });
    let AdHocResult::Retention { cohorts, meta } =
        QueryService::query(&fx.svc, &cx, adhoc(body.clone()))
            .await
            .unwrap()
    else {
        panic!("retention")
    };
    assert!(meta.notes.is_empty());
    let AdHocQuery::Retention(query) = adhoc(body) else {
        unreachable!()
    };
    let compiled = compile_retention(&RetentionInput {
        query: &query,
        ret: ReturnSelector::Events {
            event: wrapt_analytics_api::EventSelector::Name("purchase".into()),
            filters: vec![],
        },
        dbs: &fx.dbs,
        namespace: NS_TOUCAN,
        property_ids: fx.fx.property_ids(NS_TOUCAN),
        property_slugs: fx.fx.property_slugs(),
        timezone: "UTC",
        from: ts(FROM),
        to: ts(TO),
        data_through: ts("2026-10-20T12:58:00Z"),
    })
    .unwrap();
    let rows: Vec<RetentionRow> = exec_rows(&fx.env.handle, &compiled.compiled, &[])
        .await
        .unwrap();
    assert_eq!(
        cohorts,
        shape_retention(&compiled.shape, &rows, ts("2026-10-20T12:58:00Z"))
    );
    // A metric that is not a count or unique cannot be a return event.
    fx.create(
        member(1),
        spec_of(json!({"slug": "m_sum", "type": "sum", "property": "properties.amount"})),
    )
    .await;
    let bad = json!({
        "kind": "retention", "cohort": "signup", "return": {"metric": "MET-2"},
        "period": "week", "periods": 3, "mode": "bounded", "unit": "user",
        "range": {"from": FROM, "to": TO},
        "filters": [{"field": "namespace", "op": "eq", "value": "toucan"}],
    });
    let err = QueryService::query(&fx.svc, &cx, adhoc(bad))
        .await
        .unwrap_err();
    assert!(matches!(err, AnalyticsError::Invalid(_)), "{err:?}");
}

#[tokio::test]
async fn ad_hoc_queries_need_a_namespace_and_the_right_scope() {
    let Some(fx) = Fx::new("qs_adhoc_auth").await else {
        return;
    };
    let body = json!({
        "kind": "trend", "series": [{"id": "A", "event": "purchase", "measure": {"type": "count"}}],
        "grain": "week", "range": {"from": FROM, "to": TO},
    });
    // Five namespaces exist and the query names none.
    let err = QueryService::query(&fx.svc, &fx.cx(member(1)), adhoc(body.clone()))
        .await
        .unwrap_err();
    let AnalyticsError::Invalid(errors) = err else {
        panic!("{err:?}")
    };
    assert_eq!(errors[0].code, "namespace_required");
    // A property filter names the namespace too.
    let mut by_property = body.clone();
    by_property["filters"] = json!([{"field": "property", "op": "eq", "value": "web"}]);
    QueryService::query(&fx.svc, &fx.cx(member(1)), adhoc(by_property))
        .await
        .unwrap();
    let mut named = body.clone();
    named["filters"] = json!([{"field": "namespace", "op": "eq", "value": "toucan"}]);
    for (who, allowed) in [
        (token(2, &["product:read"]), true),
        (token(2, &["web:read"]), true),
        (token(2, &["ab:read"]), false),
        (guest(3), false),
    ] {
        let r = QueryService::query(&fx.svc, &fx.cx(who.clone()), adhoc(named.clone())).await;
        assert_eq!(r.is_ok(), allowed, "{:?} {:?}", who.kind, who.scopes);
        if !allowed {
            assert_eq!(r.unwrap_err(), AnalyticsError::Forbidden);
        }
    }
}

#[tokio::test]
async fn an_explicit_namespace_resolves_ad_hoc_queries() {
    let Some(fx) = Fx::new("qs_adhoc_explicit_ns").await else {
        return;
    };
    let body = json!({
        "kind": "trend", "series": [{"id": "A", "event": "purchase", "measure": {"type": "count"}}],
        "grain": "week", "range": {"from": FROM, "to": TO},
    });
    // The explicit field alone resolves a query that has no filters.
    let mut explicit = body.clone();
    explicit["namespace"] = json!("toucan");
    let with_field = QueryService::query(&fx.svc, &fx.cx(member(1)), adhoc(explicit.clone()))
        .await
        .unwrap();
    // It reads the same data as the filter form.
    let mut filtered = body.clone();
    filtered["filters"] = json!([{"field": "namespace", "op": "eq", "value": "toucan"}]);
    let with_filter = QueryService::query(&fx.svc, &fx.cx(member(1)), adhoc(filtered))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&with_field).unwrap()["series"],
        serde_json::to_value(&with_filter).unwrap()["series"]
    );
    // An unknown namespace is refused at /namespace.
    let mut unknown = body.clone();
    unknown["namespace"] = json!("nope");
    let AnalyticsError::Invalid(errors) =
        QueryService::query(&fx.svc, &fx.cx(member(1)), adhoc(unknown))
            .await
            .unwrap_err()
    else {
        panic!("invalid")
    };
    assert_eq!(errors[0].pointer, "/namespace");
    // A property filter from another namespace conflicts with the field.
    let mut conflict = explicit.clone();
    conflict["filters"] = json!([{"field": "property", "op": "eq", "value": "quince-app"}]);
    let AnalyticsError::Invalid(errors) =
        QueryService::query(&fx.svc, &fx.cx(member(1)), adhoc(conflict))
            .await
            .unwrap_err()
    else {
        panic!("invalid")
    };
    assert_eq!(errors[0].pointer, "/namespace");
    // A property filter from the same namespace agrees with it.
    let mut agree = body.clone();
    agree["namespace"] = json!("toucan");
    agree["filters"] = json!([{"field": "property", "op": "eq", "value": "web"}]);
    QueryService::query(&fx.svc, &fx.cx(member(1)), adhoc(agree))
        .await
        .unwrap();
}

// ---------------------------------------------------------------------------------------------
// Experiments.

const AB1: &str = "AB-1";

fn experiment_spec(extra: Value) -> Value {
    spec_of(json!({
        "experiment": {"window": {"from": "exposure", "length": "14d"}},
    }))
    .as_object()
    .map(|m| {
        let mut m = m.clone();
        if let Value::Object(e) = extra {
            for (k, v) in e {
                m.insert(k, v);
            }
        }
        Value::Object(m)
    })
    .unwrap()
}

async fn direct_evaluate(
    fx: &Fx,
    spec: &MetricSpec,
    req: &EvaluateRequest,
    data_through: Timestamp,
) -> (
    Vec<wrapt_analytics_api::ArmSums>,
    wrapt_analytics_api::Diagnostics,
    Vec<wrapt_analytics_api::ArmUnits>,
) {
    let source = raw_exposure_source(
        &fx.dbs,
        AB1,
        req.phase,
        req.unit_type,
        wrapt_analytics::compile::floor_minute(req.as_of),
    );
    let experiment = spec.experiment.unwrap();
    let input = EvaluateInput {
        values: UnitValuesInput {
            spec,
            dbs: &fx.dbs,
            unit_type: req.unit_type,
            exposures: &source,
            window: ExposureWindow {
                window: experiment.window,
                require_full_window: experiment.require_full_window,
            },
            pre_window: req.covariate.map(|c| c.pre_period),
            data_through,
            property_ids: fx.fx.property_ids(&spec.namespace),
            property_slugs: fx.fx.property_slugs(),
        },
        cap: req.cap,
    };
    let c = compile_evaluate(&input).unwrap();
    let h = &fx.env.handle;
    let arms: Vec<ArmSumsRow> = exec_rows(h, &c.arms, &[]).await.unwrap();
    let days: Vec<ArmDayRow> = exec_rows(h, &c.exposures_per_day, &[]).await.unwrap();
    let cross: Vec<CountRow> = exec_rows(h, &c.crossovers, &[]).await.unwrap();
    let without: Vec<ArmUnitsRow> = exec_rows(h, &c.units_without_data, &[]).await.unwrap();
    (
        shape_arms(&arms, c.ratio, c.cuped),
        shape_diagnostics(&days, cross[0].units),
        shape_units_without_data(&without),
    )
}

#[tokio::test]
async fn evaluate_equals_compile_evaluate_run_directly() {
    let Some(fx) = Fx::new("qs_evaluate").await else {
        return;
    };
    fx.create(member(1), experiment_spec(json!({"slug": "buys"})))
        .await;
    fx.create(
        member(1),
        experiment_spec(json!({"slug": "spend", "type": "mean", "property": "properties.amount"})),
    )
    .await;
    let cx = fx.cx(member(2));
    let as_of = ts("2026-10-12T00:00:30Z");
    let through = ts("2026-10-12T00:00:00Z");

    let req = EvaluateRequest {
        metrics: vec![
            MetricRef {
                key: "MET-1".into(),
                version: 1,
            },
            MetricRef {
                key: "MET-2".into(),
                version: 1,
            },
        ],
        phase: 1,
        unit_type: UnitType::Account,
        as_of,
        cap: None,
        covariate: None,
    };
    let got = QueryService::evaluate(&fx.svc, &cx, AB1, req.clone())
        .await
        .unwrap();
    assert_eq!(got.data_through, through, "as_of caps the watermark");
    let specs = [
        spec_from(experiment_spec(json!({"slug": "buys"}))),
        spec_from(experiment_spec(
            json!({"slug": "spend", "type": "mean", "property": "properties.amount"}),
        )),
    ];
    for (i, spec) in specs.iter().enumerate() {
        let (arms, diagnostics, without) = direct_evaluate(&fx, spec, &req, through).await;
        assert_eq!(got.metrics[i].metric, req.metrics[i]);
        assert_eq!(got.metrics[i].arms, arms, "metric {i}");
        assert_eq!(got.metrics[i].units_without_data, without, "metric {i}");
        if i == 0 {
            assert_eq!(got.diagnostics, diagnostics);
        }
    }
    assert!(!got.metrics[0].arms.is_empty(), "the fixture has exposures");

    // A cap and a covariate.
    let mut capped = req.clone();
    capped.metrics.truncate(1);
    capped.cap = Some(Cap::Percentile(99.0));
    capped.covariate = Some(Covariate {
        pre_period: "7d".parse().unwrap(),
    });
    let got = QueryService::evaluate(&fx.svc, &cx, AB1, capped.clone())
        .await
        .unwrap();
    let (arms, _, _) = direct_evaluate(&fx, &specs[0], &capped, through).await;
    assert_eq!(got.metrics[0].arms, arms);
    assert!(
        got.metrics[0].arms[0].sum_x.is_some(),
        "CUPED sums are present"
    );
}

#[tokio::test]
async fn units_without_data_are_reported_per_metric_and_match_the_oracle() {
    let Some(fx) = Fx::new("qs_evaluate_without").await else {
        return;
    };
    fx.create(member(1), experiment_spec(json!({"slug": "buys"})))
        .await;
    fx.create(
        member(1),
        experiment_spec(json!({"slug": "sessions", "event": "import_started"})),
    )
    .await;
    let as_of = ts("2026-10-12T00:00:30Z");
    let through_ms = ts("2026-10-12T00:00:00Z").as_jiff().as_millisecond();
    let req = EvaluateRequest {
        metrics: vec![
            MetricRef {
                key: "MET-1".into(),
                version: 1,
            },
            MetricRef {
                key: "MET-2".into(),
                version: 1,
            },
        ],
        phase: 1,
        unit_type: UnitType::Account,
        as_of,
        cap: None,
        covariate: None,
    };
    let got = QueryService::evaluate(&fx.svc, &fx.cx(member(2)), AB1, req.clone())
        .await
        .unwrap();
    let specs = [
        spec_from(experiment_spec(json!({"slug": "buys"}))),
        spec_from(experiment_spec(
            json!({"slug": "sessions", "event": "import_started"}),
        )),
    ];
    let mut seen = Vec::new();
    for (i, spec) in specs.iter().enumerate() {
        let experiment = spec.experiment.unwrap();
        let want = reference::unit_values(
            &fx.fx,
            &reference::UvRef {
                spec,
                experiment_key: AB1,
                phase: 1,
                unit_type: "account",
                offset_minutes: 0,
                length_minutes: experiment.window.length.as_minutes(),
                require_full_window: experiment.require_full_window,
                pre_minutes: None,
                data_through_ms: through_ms,
            },
        );
        let expected: std::collections::BTreeMap<String, u64> = want
            .units_without_data
            .iter()
            .filter(|(_, n)| **n > 0)
            .map(|(a, n)| (a.clone(), *n))
            .collect();
        let have: std::collections::BTreeMap<String, u64> = got.metrics[i]
            .units_without_data
            .iter()
            .map(|a| (a.arm.clone(), a.units))
            .collect();
        assert_eq!(have, expected, "metric {i}");
        seen.push(have);
    }
    assert_ne!(
        seen[0], seen[1],
        "the two metrics lack data for different units"
    );
}

#[tokio::test]
async fn evaluate_authorization_and_validation() {
    let Some(fx) = Fx::new("qs_evaluate_auth").await else {
        return;
    };
    fx.create(member(1), experiment_spec(json!({"slug": "buys"})))
        .await;
    fx.create(member(1), spec_of(json!({"slug": "no_window"})))
        .await;
    let req = |key: &str| EvaluateRequest {
        metrics: vec![MetricRef {
            key: key.into(),
            version: 1,
        }],
        phase: 1,
        unit_type: UnitType::Account,
        as_of: ts("2026-10-12T00:00:00Z"),
        cap: None,
        covariate: None,
    };
    // ab:read alone is not enough for a product metric: the metric's own scope is needed too.
    let err = QueryService::evaluate(&fx.svc, &fx.cx(token(2, &["ab:read"])), AB1, req("MET-1"))
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::Forbidden);
    // ab:read plus product:read, and product:read alone, work.
    for scopes in [&["ab:read", "product:read"][..], &["product:read"][..]] {
        QueryService::evaluate(&fx.svc, &fx.cx(token(2, scopes)), AB1, req("MET-1"))
            .await
            .unwrap();
    }
    // A scope that reads neither is refused, and so is a guest.
    for who in [token(2, &["web:read"]), guest(3)] {
        let err = QueryService::evaluate(&fx.svc, &fx.cx(who), AB1, req("MET-1"))
            .await
            .unwrap_err();
        assert_eq!(err, AnalyticsError::Forbidden);
    }
    // A metric without an experiment window cannot be evaluated; an unknown version is missing.
    let err = QueryService::evaluate(&fx.svc, &fx.cx(member(2)), AB1, req("MET-2"))
        .await
        .unwrap_err();
    assert!(matches!(err, AnalyticsError::Invalid(_)), "{err:?}");
    let mut missing = req("MET-1");
    missing.metrics[0].version = 5;
    let err = QueryService::evaluate(&fx.svc, &fx.cx(member(2)), AB1, missing)
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::NotFound);
    let mut none = req("MET-1");
    none.metrics.clear();
    let err = QueryService::evaluate(&fx.svc, &fx.cx(member(2)), AB1, none)
        .await
        .unwrap_err();
    assert!(matches!(err, AnalyticsError::Invalid(_)), "{err:?}");
}

#[tokio::test]
async fn compile_unit_values_returns_sql_whose_rows_equal_the_compilers() {
    let Some(fx) = Fx::new("qs_unit_values").await else {
        return;
    };
    fx.create(member(1), experiment_spec(json!({"slug": "buys"})))
        .await;
    let spec = spec_from(experiment_spec(json!({"slug": "buys"})));
    let source = raw_exposure_source(
        &fx.dbs,
        AB1,
        1,
        UnitType::Account,
        ts("2026-10-20T12:58:00Z"),
    );
    let window = ExposureWindow {
        window: Window {
            from: WindowFrom::Exposure,
            offset: None,
            length: "14d".parse().unwrap(),
        },
        require_full_window: false,
    };
    let cx = fx.cx(member(2));
    let got = QueryService::compile_unit_values(
        &fx.svc,
        &cx,
        MetricRef {
            key: "MET-1".into(),
            version: 1,
        },
        UnitType::Account,
        source.clone(),
        window,
        Some("7d".parse().unwrap()),
    )
    .await
    .unwrap();
    // The metric's property and the exposures' property are both complete to now - 2 minutes.
    assert_eq!(got.data_through, ts("2026-10-20T12:58:00Z"));
    let direct = compile_unit_values(&UnitValuesInput {
        spec: &spec,
        dbs: &fx.dbs,
        unit_type: UnitType::Account,
        exposures: &source,
        window,
        pre_window: Some("7d".parse().unwrap()),
        data_through: got.data_through,
        property_ids: fx.fx.property_ids(NS_TOUCAN),
        property_slugs: fx.fx.property_slugs(),
    })
    .unwrap();
    assert_eq!(got.sql, direct.sql);
    assert_eq!(got.columns, direct.columns);
    let run = |c: &wrapt_analytics_api::CompiledUnitValues| Compiled {
        sql: c.sql.clone(),
        params: c.params.clone(),
    };
    let mut a: Vec<UnitValueRow> = exec_rows(&fx.env.handle, &run(&got), &[]).await.unwrap();
    let mut b: Vec<UnitValueRow> = exec_rows(&fx.env.handle, &run(&direct), &[]).await.unwrap();
    let key = |r: &UnitValueRow| (r.namespace.clone(), r.unit_id.clone());
    a.sort_by_key(key);
    b.sort_by_key(key);
    assert_eq!(a, b);
    assert!(!a.is_empty());

    // Read access is still checked for user principals; system callers pass.
    for who in [guest(3), token(2, &["web:read"])] {
        let err = QueryService::compile_unit_values(
            &fx.svc,
            &fx.cx(who),
            MetricRef {
                key: "MET-1".into(),
                version: 1,
            },
            UnitType::Account,
            source.clone(),
            window,
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(err, AnalyticsError::Forbidden);
    }
    let system = Ctx::system("stats-engine", fx.clock.clone());
    QueryService::compile_unit_values(
        &fx.svc,
        &system,
        MetricRef {
            key: "MET-1".into(),
            version: 1,
        },
        UnitType::Account,
        source,
        window,
        None,
    )
    .await
    .unwrap();
}

// ---------------------------------------------------------------------------------------------
// The event catalog.

#[tokio::test]
async fn the_event_catalog_lists_events_seen_in_the_last_seven_days() {
    let Some(fx) = Fx::new("qs_seen").await else {
        return;
    };
    let day = 86_400_000_i64;
    let now_ms = fx.cx(member(1)).now().as_jiff().as_millisecond();
    let events: Vec<_> = [
        ("seen_recently", now_ms - 2 * day),
        ("seen_recently", now_ms - day),
        ("seen_recently", now_ms - day + 1000),
        ("seen_long_ago", now_ms - 9 * day),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (name, at))| Env::bare_event(500 + i as u128, "toucan", 1, name, at))
    .collect();
    fx.env.insert_events(&events).await;
    let cx = fx.cx(member(1));
    let seen = fx.svc.seen_events(&cx, Some("toucan"), None).await.unwrap();
    // The golden fixture has purchases inside the window too.
    assert!(seen.iter().any(|e| e.event == "purchase"), "{seen:?}");
    assert!(seen.iter().all(|e| e.event != "seen_long_ago"), "{seen:?}");
    let e = seen.iter().find(|e| e.event == "seen_recently").unwrap();
    assert_eq!(e.count, 3);
    assert_eq!(e.first_seen.as_jiff().as_millisecond(), now_ms - 2 * day);
    assert_eq!(e.last_seen.as_jiff().as_millisecond(), now_ms - day + 1000);
    // Narrowed by property.
    let web = fx.svc.seen_events(&cx, None, Some("web")).await.unwrap();
    assert!(web.iter().any(|e| e.event == "seen_recently"));
    assert!(
        fx.svc
            .seen_events(&cx, None, Some("quince-app"))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        fx.svc
            .seen_events(&cx, Some("quince"), None)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        fx.svc
            .seen_events(&cx, None, Some("nope"))
            .await
            .unwrap_err(),
        AnalyticsError::NotFound
    );
    // Authorization is that of ad hoc queries.
    assert!(
        fx.svc
            .seen_events(&fx.cx(token(2, &["web:read"])), None, None)
            .await
            .is_ok()
    );
    assert_eq!(
        fx.svc
            .seen_events(&fx.cx(token(2, &["ab:read"])), None, None)
            .await
            .unwrap_err(),
        AnalyticsError::Forbidden
    );
    assert_eq!(
        fx.svc
            .seen_events(&fx.cx(guest(3)), None, None)
            .await
            .unwrap_err(),
        AnalyticsError::Forbidden
    );
}

/// DT4a review M2: a historical evaluation sees the exposures made before its `as_of` only.
#[tokio::test]
async fn evaluation_ignores_exposures_after_as_of() {
    let Some(fx) = Fx::new("qs_evaluate_as_of").await else {
        return;
    };
    fx.create(member(1), experiment_spec(json!({"slug": "buys"})))
        .await;
    let exposure = |n: u128, variation: (&str, u8), unit: &str, at: &str| {
        let ms = ts(at).as_jiff().as_millisecond();
        let mut e = Env::bare_event(
            900_000 + n,
            NS_TOUCAN,
            fixture::PROP_TOUCAN,
            "experiment_exposure",
            ms,
        );
        e.raw_props = Some(fixture::exposure_props(
            AB1,
            "0190a5c0-0000-7000-8000-0000000000a1",
            variation,
            ("account", unit),
            "browser",
        ));
        e
    };
    let control = ("control", 0);
    let treatment = ("treatment", 1);
    // `as-of-b` is a control unit before the evaluation's as_of.
    fx.env
        .insert_events(&[exposure(1, control, "as-of-b", "2026-10-05T10:00:00Z")])
        .await;
    let req = |as_of: &str| EvaluateRequest {
        metrics: vec![MetricRef {
            key: "MET-1".into(),
            version: 1,
        }],
        phase: 1,
        unit_type: UnitType::Account,
        as_of: ts(as_of),
        cap: None,
        covariate: None,
    };
    let cx = fx.cx(member(2));
    let before = QueryService::evaluate(&fx.svc, &cx, AB1, req("2026-10-12T00:00:30Z"))
        .await
        .unwrap();

    // Later: a new treatment unit, and `as-of-b` is exposed to the other arm.
    fx.env
        .insert_events(&[
            exposure(2, treatment, "as-of-a", "2026-10-13T10:00:00Z"),
            exposure(3, treatment, "as-of-b", "2026-10-13T11:00:00Z"),
        ])
        .await;
    let after = QueryService::evaluate(&fx.svc, &cx, AB1, req("2026-10-12T00:01:30Z"))
        .await
        .unwrap();
    assert_eq!(
        after.metrics[0].arms, before.metrics[0].arms,
        "later exposures change nothing"
    );
    assert_eq!(after.diagnostics, before.diagnostics);
    assert_eq!(
        after.metrics[0].units_without_data,
        before.metrics[0].units_without_data
    );
}

// ---------------------------------------------------------------------------------------------
// Precomputed values (plan DT4 B1, D19, reviews M3 to M5).

const DAY_MS: i64 = 86_400_000;

impl Fx {
    fn job_cx(&self) -> Ctx {
        Ctx::system("analytics.tests", self.clock.clone())
    }

    fn set_now(&self, text: &str) {
        self.clock.set(ts(text));
    }

    async fn nightly(&self) -> wrapt_analytics::PrecomputeReport {
        run_metric_daily_nightly(&self.deps, &self.job_cx())
            .await
            .unwrap()
    }

    async fn today(&self) -> wrapt_analytics::PrecomputeReport {
        run_metric_daily_today(&self.deps, &self.job_cx())
            .await
            .unwrap()
    }

    async fn backfill(&self, key: &str, version: u32) -> wrapt_analytics::PrecomputeReport {
        run_metric_daily_backfill(&self.deps, &self.job_cx(), key, version)
            .await
            .unwrap()
    }

    /// Certifies a version without the two-person flow and sets the precomputed segments.
    async fn certify_with(&self, key: &str, version: i32, segments: &[&str]) {
        self.certify_directly(key, version).await;
        self.set_segments(key, segments).await;
    }

    async fn set_segments(&self, key: &str, segments: &[&str]) {
        let segments: Vec<String> = segments.iter().map(|s| (*s).to_owned()).collect();
        sqlx::query("UPDATE analytics.metric SET precompute_segments = $2 WHERE key = $1")
            .bind(key)
            .bind(&segments)
            .execute(self.test.admin())
            .await
            .unwrap();
    }

    async fn ch_all<T>(&self, sql: &str) -> Vec<T>
    where
        T: clickhouse::Row + clickhouse::RowOwned + clickhouse::RowRead,
    {
        self.env
            .handle
            .client()
            .query_raw(sql)
            .fetch_all::<T>()
            .await
            .unwrap()
    }

    /// Stored rows as `(segment_key, segment_value, date, numerator)`.
    async fn stored(&self, key: &str, version: u32) -> Vec<(String, String, String, f64)> {
        self.ch_all(&format!(
            "SELECT segment_key, segment_value, toString(date), numerator
               FROM {}.metric_daily FINAL
              WHERE metric_key = '{key}' AND metric_version = {version}
              ORDER BY segment_key, segment_value, date",
            self.dbs.analytics
        ))
        .await
    }

    /// Writes a generation of one total or segment value of one bucket, with its marker.
    #[allow(clippy::too_many_arguments)]
    async fn forge(
        &self,
        key: &str,
        version: u32,
        segment_key: &str,
        value: &str,
        date: &str,
        numerator: f64,
        computed: &str,
    ) {
        let ms = ts(computed).as_jiff().as_millisecond();
        let db = &self.dbs.analytics;
        for (k, v, n) in [
            (segment_key.to_owned(), value, numerator),
            (format!("{segment_key}#gen"), "", 0.0),
        ] {
            self.env
                .handle
                .execute(&format!(
                    "INSERT INTO {db}.metric_daily VALUES ('{key}', {version}, '{date}', '{k}', \
                     '{v}', {n}, 0, 1, fromUnixTimestamp64Milli({ms}, 'UTC'))"
                ))
                .await
                .unwrap();
        }
    }

    fn week_count() -> Value {
        spec_of(json!({"slug": "m_week"}))
    }
}

fn numbers(series: &[wrapt_analytics_api::Series]) -> Vec<Vec<(String, Option<f64>)>> {
    series
        .iter()
        .map(|s| {
            s.points
                .iter()
                .map(|p| (p.t.to_string(), p.value.map(|v| (v * 1e6).round() / 1e6)))
                .collect()
        })
        .collect()
}

async fn query(
    fx: &Fx,
    key: &str,
    range: (&str, &str),
    segments: &[&str],
    grain: Option<wrapt_analytics_api::Grain>,
    timezone: Option<&str>,
) -> wrapt_analytics_api::MetricQueryResponse {
    let mut req = request(TimeRange::Between {
        from: ts(range.0),
        to: ts(range.1),
    });
    req.segments = segments.iter().map(|s| (*s).to_owned()).collect();
    req.grain = grain;
    req.timezone = timezone.map(str::to_owned);
    QueryService::query_metric(&fx.svc, &fx.cx(member(2)), key, req)
        .await
        .unwrap()
}

#[tokio::test]
async fn precompute_writes_the_total_and_the_segments_of_certified_metrics_only() {
    let Some(fx) = Fx::new("pre_certified_only").await else {
        return;
    };
    fx.create(member(1), Fx::week_count()).await;
    fx.create(member(1), spec_of(json!({"slug": "m_draft"})))
        .await;
    fx.create(member(1), spec_of(json!({"slug": "m_old"})))
        .await;
    fx.certify_with("MET-1", 1, &["country", "account.plan"])
        .await;
    fx.certify_with("MET-3", 1, &[]).await;
    sqlx::query("UPDATE analytics.metric SET status = 'deprecated' WHERE key = 'MET-3'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.set_now("2026-10-14T12:00:00Z");
    let report = fx.nightly().await;
    assert_eq!(report.metrics, 1, "only the certified MET-1: {report:?}");
    assert_eq!(report.generations, 3, "the total and two segments");

    let keys: Vec<(String, String, u64)> = fx
        .ch_all(&format!(
            "SELECT metric_key, segment_key, count() FROM {}.metric_daily
              GROUP BY metric_key, segment_key ORDER BY metric_key, segment_key",
            fx.dbs.analytics
        ))
        .await;
    let names: Vec<(&str, &str)> = keys
        .iter()
        .map(|(m, k, _)| (m.as_str(), k.as_str()))
        .collect();
    assert_eq!(
        names,
        [
            ("MET-1", ""),
            ("MET-1", "#gen"),
            ("MET-1", "account.plan"),
            ("MET-1", "account.plan#gen"),
            ("MET-1", "country"),
            ("MET-1", "country#gen"),
        ],
        "no row for the draft or the deprecated metric"
    );
    // The total of the week of 5 October equals the raw count.
    let direct = direct_series(
        &fx,
        &spec_from(Fx::week_count()),
        &[],
        "2026-10-05T00:00:00Z",
        "2026-10-19T00:00:00Z",
        ts("2026-10-20T12:58:00Z"),
    )
    .await;
    let total: Vec<f64> = fx
        .stored("MET-1", 1)
        .await
        .into_iter()
        .filter(|(k, ..)| k.is_empty())
        .map(|(.., n)| n)
        .collect();
    let raw: Vec<f64> = direct[0].points.iter().filter_map(|p| p.value).collect();
    assert_eq!(total, raw);
}

#[tokio::test]
async fn the_nightly_horizon_is_the_longest_window_plus_seven_days() {
    let Some(fx) = Fx::new("pre_horizon").await else {
        return;
    };
    fx.create(member(1), spec_of(json!({"slug": "m_week"})))
        .await;
    fx.create(member(1), spec_of(json!({"slug": "m_day", "grain": "day"})))
        .await;
    let conversion = json!({
        "slug": "m_conv", "name": "Conversion", "source": "product", "namespace": "toucan",
        "type": "conversion", "unit": "account", "grain": "week",
        "population": {"anchor": {"event": "signup"}},
        "outcome": {"event": "purchase"},
        "window": {"from": "anchor", "length": "14d"},
    });
    fx.create(member(1), conversion).await;
    for key in ["MET-1", "MET-2", "MET-3"] {
        fx.certify_with(key, 1, &[]).await;
    }
    fx.set_now("2026-10-14T12:00:00Z");
    fx.nightly().await;
    let dates = |rows: Vec<(String, String, String, f64)>| -> Vec<String> {
        rows.into_iter()
            .filter(|(k, ..)| k == "#gen")
            .map(|(.., d, _)| d)
            .collect()
    };
    assert_eq!(
        dates(fx.stored("MET-1", 1).await),
        ["2026-10-05", "2026-10-12"],
        "7 days back from 14 October, to the week of the 5th"
    );
    assert_eq!(
        dates(fx.stored("MET-2", 1).await),
        [
            "2026-10-07",
            "2026-10-08",
            "2026-10-09",
            "2026-10-10",
            "2026-10-11",
            "2026-10-12",
            "2026-10-13",
            "2026-10-14"
        ],
    );
    assert_eq!(
        dates(fx.stored("MET-3", 1).await),
        ["2026-09-21", "2026-09-28", "2026-10-05", "2026-10-12"],
        "a 14-day window plus 7 days is 21 days back: 23 September, the week of the 21st"
    );
    // The "today" job recomputes yesterday and today only.
    fx.set_now("2026-10-14T12:20:00Z");
    fx.today().await;
    let after = dates(fx.stored("MET-2", 1).await);
    assert_eq!(after.len(), 8, "the same days, rewritten");
}

#[tokio::test]
async fn a_newly_certified_metric_reads_raw_beyond_the_refresh_horizon() {
    let Some(fx) = Fx::new("pre_new_metric").await else {
        return;
    };
    fx.create(member(1), Fx::week_count()).await;
    fx.certify_with("MET-1", 1, &[]).await;
    fx.set_now("2026-10-14T12:00:00Z");
    fx.nightly().await;
    // Values without a marker (an unfinished or foreign write) are not read; a newer
    // generation with its marker inside the horizon is.
    fx.env
        .handle
        .execute(&format!(
            "INSERT INTO {}.metric_daily VALUES ('MET-1', 1, '2026-08-03', '', '', 777, 0, 1,
              fromUnixTimestamp64Milli({}, 'UTC'))",
            fx.dbs.analytics,
            ts("2026-10-14T12:00:00Z").as_jiff().as_millisecond()
        ))
        .await
        .unwrap();
    fx.forge(
        "MET-1",
        1,
        "",
        "",
        "2026-10-05",
        888.0,
        "2026-10-14T13:00:00Z",
    )
    .await;
    fx.set_now("2026-10-20T13:06:11Z");
    let got = query(&fx, "MET-1", (FROM, TO), &[], None, None).await;
    let raw = direct_series(
        &fx,
        &spec_from(Fx::week_count()),
        &[],
        FROM,
        TO,
        ts("2026-10-20T12:58:00Z"),
    )
    .await;
    let mut expected = numbers(&raw);
    let fifth = expected[0]
        .iter()
        .position(|(t, _)| t.starts_with("2026-10-05"))
        .unwrap();
    expected[0][fifth].1 = Some(888.0);
    assert_eq!(numbers(&got.series), expected);
    assert_ne!(raw[0].points[0].value, Some(777.0));
}

#[tokio::test]
async fn a_non_utc_zone_and_a_partial_first_bucket_read_raw() {
    let Some(fx) = Fx::new("pre_zone_partial").await else {
        return;
    };
    fx.create(member(1), Fx::week_count()).await;
    fx.certify_with("MET-1", 1, &[]).await;
    fx.backfill("MET-1", 1).await;
    // A generation no raw query can give, in a week fully inside every range below.
    fx.forge(
        "MET-1",
        1,
        "",
        "",
        "2026-09-14",
        999.0,
        "2026-10-20T14:00:00Z",
    )
    .await;
    fx.set_now("2026-10-20T15:00:00Z");
    let spec = spec_from(Fx::week_count());
    let through = ts("2026-10-20T12:58:00Z");
    let week = wrapt_analytics_api::Grain::Week;

    // UTC: the stored generation is read.
    let utc = query(&fx, "MET-1", (FROM, TO), &[], None, None).await;
    let at = |series: &[wrapt_analytics_api::Series], day: &str| {
        series[0]
            .points
            .iter()
            .find(|p| p.t.to_string().starts_with(day))
            .and_then(|p| p.value)
    };
    assert_eq!(at(&utc.series, "2026-09-14"), Some(999.0));

    // Berlin: weeks start at a different instant, so everything is computed from raw events.
    let berlin = query(&fx, "MET-1", (FROM, TO), &[], None, Some("Europe/Berlin")).await;
    let raw = direct_in(&fx, &spec, &[], week, "Europe/Berlin", FROM, TO, through).await;
    assert_eq!(berlin.series, raw);
    assert!(
        berlin.series[0]
            .points
            .iter()
            .all(|p| p.value != Some(999.0)),
        "the stored value is not used in another zone"
    );

    // A range that starts inside a week: that first bucket is partial and read raw, the full
    // buckets after it come from the store.
    let from = "2026-09-09T00:00:00Z";
    let partial = query(&fx, "MET-1", (from, TO), &[], None, None).await;
    let raw = direct_series(&fx, &spec, &[], from, TO, through).await;
    assert_eq!(partial.series[0].points[0], raw[0].points[0]);
    assert_eq!(at(&partial.series, "2026-09-07"), at(&raw, "2026-09-07"));
    assert_eq!(at(&partial.series, "2026-09-14"), Some(999.0));
    let _ = raw;
}

#[tokio::test]
async fn a_segment_value_that_vanished_in_a_later_run_is_not_read() {
    let Some(fx) = Fx::new("pre_vanished").await else {
        return;
    };
    fx.create(member(1), Fx::week_count()).await;
    fx.certify_with("MET-1", 1, &["country"]).await;
    let mut event = Env::bare_event(1, NS_TOUCAN, 1, "purchase", 1_791_244_800_000);
    event.account_id = "acct-zz".to_owned();
    event.country = "ZZ".to_owned();
    // 2026-10-06T00:00:00Z
    fx.env.insert_events(&[event]).await;

    fx.set_now("2026-10-14T12:00:00Z");
    fx.nightly().await;
    let zz =
        |rows: &[(String, String, String, f64)]| rows.iter().filter(|(_, v, ..)| v == "ZZ").count();
    assert_eq!(zz(&fx.stored("MET-1", 1).await), 1, "run 1 wrote the value");

    // The account moves to another country: the events of ZZ are gone in run 2.
    for sql in [
        format!("SYSTEM START MERGES {}.events", fx.dbs.analytics),
        format!(
            "DELETE FROM {}.events WHERE country = 'ZZ'",
            fx.dbs.analytics
        ),
    ] {
        fx.env.handle.execute(&sql).await.unwrap();
    }
    fx.set_now("2026-10-14T15:00:00Z");
    fx.nightly().await;
    assert_eq!(
        zz(&fx.stored("MET-1", 1).await),
        1,
        "the old row is still in the table; only compaction removes it"
    );

    fx.set_now("2026-10-20T13:06:11Z");
    let got = query(
        &fx,
        "MET-1",
        ("2026-10-05T00:00:00Z", "2026-10-12T00:00:00Z"),
        &["country"],
        None,
        None,
    )
    .await;
    assert!(
        got.series
            .iter()
            .all(|s| s.segment.get("country").map(String::as_str) != Some("ZZ")),
        "the vanished value is not read: {:?}",
        got.series.iter().map(|s| &s.segment).collect::<Vec<_>>()
    );
    let raw = direct_series(
        &fx,
        &spec_from(Fx::week_count()),
        &["country".to_owned()],
        "2026-10-05T00:00:00Z",
        "2026-10-12T00:00:00Z",
        ts("2026-10-20T12:58:00Z"),
    )
    .await;
    assert_eq!(got.series, raw);
}

#[tokio::test]
async fn an_interrupted_refresh_cannot_erase_the_last_usable_generation() {
    let Some(fx) = Fx::new("pre_interrupted").await else {
        return;
    };
    fx.create(member(1), Fx::week_count()).await;
    fx.certify_with("MET-1", 1, &[]).await;
    let mut event = Env::bare_event(1, NS_TOUCAN, 1, "purchase", 1_791_244_800_000);
    event.account_id = "acct-one".to_owned();
    // 2026-10-06T00:00:00Z
    fx.env.insert_events(&[event]).await;
    fx.set_now("2026-10-14T12:00:00Z");
    fx.nightly().await;

    // A later refresh wrote its values and failed before its marker.
    let db = &fx.dbs.analytics;
    let newer = ts("2026-10-14T15:00:00Z").as_jiff().as_millisecond();
    fx.env
        .handle
        .execute(&format!(
            "INSERT INTO {db}.metric_daily VALUES ('MET-1', 1, '2026-10-05', '', '', 999, 0, 7, \
             fromUnixTimestamp64Milli({newer}, 'UTC'))"
        ))
        .await
        .unwrap();
    fx.env
        .handle
        .execute(&format!("OPTIMIZE TABLE {db}.metric_daily FINAL"))
        .await
        .unwrap();

    fx.set_now("2026-10-20T13:06:11Z");
    let got = query(
        &fx,
        "MET-1",
        ("2026-10-05T00:00:00Z", "2026-10-12T00:00:00Z"),
        &[],
        None,
        None,
    )
    .await;
    let raw = direct_series(
        &fx,
        &spec_from(Fx::week_count()),
        &[],
        "2026-10-05T00:00:00Z",
        "2026-10-12T00:00:00Z",
        ts("2026-10-20T12:58:00Z"),
    )
    .await;
    assert_ne!(raw[0].points[0].value, Some(999.0));
    assert!(raw[0].points[0].value.is_some_and(|v| v > 0.0));
    assert_eq!(got.series, raw, "the unpublished generation is not read");
}

#[tokio::test]
async fn the_read_path_equals_the_raw_path_on_the_golden_fixture() {
    use wrapt_analytics_api::Grain::{Day, Month, Week};
    let Some(fx) = Fx::new("pre_golden").await else {
        return;
    };
    let conversion = json!({
        "slug": "m_conv", "name": "Conversion", "source": "product", "namespace": "toucan",
        "type": "conversion", "unit": "account", "grain": "week",
        "population": {"anchor": {"event": "signup"}},
        "outcome": {"event": "purchase"},
        "window": {"from": "anchor", "length": "14d"},
    });
    let specs = [
        spec_of(json!({"slug": "m_count"})),
        spec_of(
            json!({"slug": "m_sum", "type": "sum", "unit": "user", "property": "properties.amount"}),
        ),
        spec_of(json!({"slug": "m_day_count", "grain": "day"})),
        spec_of(
            json!({"slug": "m_day_sum", "grain": "day", "type": "sum", "property": "properties.amount"}),
        ),
        spec_of(json!({"slug": "m_day_unique", "grain": "day", "type": "unique"})),
        spec_of(json!({
            "slug": "m_day_ratio", "grain": "day", "type": "ratio", "event": null,
            "numerator": {"type": "sum", "event": "purchase", "property": "properties.amount"},
            "denominator": {"type": "count", "event": "signup"},
        })),
        conversion,
    ];
    for spec in &specs {
        fx.create(member(1), spec.clone()).await;
    }
    let cases: [(&str, &[&str], Option<wrapt_analytics_api::Grain>); 12] = [
        ("MET-1", &[], None),
        ("MET-1", &["account.plan"], None),
        ("MET-2", &["country"], None),
        ("MET-3", &[], Some(Day)),
        ("MET-3", &[], Some(Week)),
        ("MET-4", &[], Some(Month)),
        ("MET-4", &["country"], Some(Week)),
        ("MET-5", &[], Some(Week)),
        ("MET-5", &[], Some(Day)),
        ("MET-6", &[], Some(Week)),
        ("MET-7", &[], None),
        ("MET-7", &["country"], None),
    ];
    for n in 1..=7 {
        fx.certify_with(&format!("MET-{n}"), 1, &["account.plan", "country"])
            .await;
        fx.backfill(&format!("MET-{n}"), 1).await;
    }
    fx.set_now("2026-10-20T15:00:00Z");
    let through = ts("2026-10-20T12:58:00Z");
    for (key, segments, grain) in cases {
        let n: usize = key[4..].parse().unwrap();
        let spec = spec_from(specs[n - 1].clone());
        let segs: Vec<String> = segments.iter().map(|s| (*s).to_owned()).collect();
        let grain = grain.unwrap_or(spec.grain);
        let got = query(&fx, key, (FROM, TO), segments, Some(grain), None).await;
        let raw = direct_in(&fx, &spec, &segs, grain, "UTC", FROM, TO, through).await;
        // A bucket summed from days has no unit count (D19).
        let rolled = grain != spec.grain;
        let strip = |mut series: Vec<wrapt_analytics_api::Series>| {
            if rolled {
                for p in series.iter_mut().flat_map(|s| s.points.iter_mut()) {
                    p.units = None;
                }
            }
            numbers(&series)
        };
        assert_eq!(
            strip(got.series.clone()),
            strip(raw.clone()),
            "{key} {segments:?} {grain:?}"
        );
        if !rolled {
            assert_eq!(got.series, raw, "{key} {segments:?}: exact");
        }
        if rolled && key != "MET-5" {
            assert!(
                got.series[0].points.iter().any(|p| p.units.is_none()),
                "{key}: rolled-up buckets carry no units"
            );
        }
    }
    let rows: Vec<(String, u64)> = fx
        .ch_all(&format!(
            "SELECT metric_key, count() FROM {}.metric_daily GROUP BY metric_key ORDER BY metric_key",
            fx.dbs.analytics
        ))
        .await;
    assert_eq!(rows.len(), 7, "every metric has stored rows: {rows:?}");
}

#[tokio::test]
async fn weeks_and_months_are_summed_from_days_for_count_and_sum() {
    use wrapt_analytics_api::Grain::Week;
    let Some(fx) = Fx::new("pre_rollup").await else {
        return;
    };
    fx.create(
        member(1),
        spec_of(json!({"slug": "m_day_count", "grain": "day"})),
    )
    .await;
    fx.create(
        member(1),
        spec_of(json!({"slug": "m_day_sum", "grain": "day", "type": "sum", "property": "properties.amount"})),
    )
    .await;
    for key in ["MET-1", "MET-2"] {
        fx.certify_with(key, 1, &[]).await;
        fx.backfill(key, 1).await;
    }
    // One day of the week of 7 September is rewritten to a value only the store can give.
    for key in ["MET-1", "MET-2"] {
        fx.forge(key, 1, "", "", "2026-09-08", 1000.0, "2026-10-20T14:00:00Z")
            .await;
    }
    fx.set_now("2026-10-20T15:00:00Z");
    let through = ts("2026-10-20T12:58:00Z");
    for (key, n) in [("MET-1", 0), ("MET-2", 1)] {
        let spec = spec_from(spec_of(if n == 0 {
            json!({"slug": "m_day_count", "grain": "day"})
        } else {
            json!({"slug": "m_day_sum", "grain": "day", "type": "sum", "property": "properties.amount"})
        }));
        let days = direct_in(
            &fx,
            &spec,
            &[],
            wrapt_analytics_api::Grain::Day,
            "UTC",
            "2026-09-07T00:00:00Z",
            "2026-09-14T00:00:00Z",
            through,
        )
        .await;
        let others: f64 = days[0]
            .points
            .iter()
            .filter(|p| !p.t.to_string().starts_with("2026-09-08"))
            .filter_map(|p| p.value)
            .sum();
        let got = query(
            &fx,
            key,
            ("2026-09-07T00:00:00Z", "2026-09-14T00:00:00Z"),
            &[],
            Some(Week),
            None,
        )
        .await;
        let point = &got.series[0].points[0];
        assert_eq!(
            point.value,
            Some(others + 1000.0),
            "{key}: summed from the days"
        );
        assert_eq!(point.units, None);
    }
}

#[tokio::test]
async fn a_ratio_of_unique_counts_is_not_summed_from_days() {
    use wrapt_analytics_api::Grain::{Day, Week};
    let Some(fx) = Fx::new("pre_ratio").await else {
        return;
    };
    let at = |day: i64, hour: i64| 1_788_220_800_000 + day * DAY_MS + hour * 3_600_000;
    // 2026-09-01 is day 0: account A visits and buys; the next day A buys again and B visits.
    let mut events = Vec::new();
    for (n, (name, account, day)) in [
        ("m3_visit", "acct-a", 0),
        ("m3_buy", "acct-a", 0),
        ("m3_visit", "acct-a", 1),
        ("m3_visit", "acct-b", 1),
        ("m3_buy", "acct-a", 1),
    ]
    .into_iter()
    .enumerate()
    {
        let mut ev = Env::bare_event(
            100 + u128::try_from(n).unwrap(),
            NS_TOUCAN,
            1,
            name,
            at(day, 9),
        );
        ev.account_id = account.to_owned();
        events.push(ev);
    }
    fx.env.insert_events(&events).await;
    fx.create(
        member(1),
        json!({
            "slug": "m3_rate", "name": "Buyers per visitor", "source": "product",
            "namespace": "toucan", "type": "ratio", "unit": "account", "grain": "day",
            "numerator": {"type": "unique", "event": "m3_buy"},
            "denominator": {"type": "unique", "event": "m3_visit"},
        }),
    )
    .await;
    fx.certify_with("MET-1", 1, &[]).await;
    fx.backfill("MET-1", 1).await;
    fx.set_now("2026-10-20T15:00:00Z");
    let range = ("2026-08-31T00:00:00Z", "2026-09-07T00:00:00Z");

    let days = query(&fx, "MET-1", range, &[], Some(Day), None).await;
    let value = |day: &str, series: &wrapt_analytics_api::MetricQueryResponse| {
        series.series[0]
            .points
            .iter()
            .find(|p| p.t.to_string().starts_with(day))
            .map(|p| (p.numerator, p.denominator, p.value))
    };
    assert_eq!(
        value("2026-09-01", &days),
        Some((Some(1.0), Some(1.0), Some(1.0)))
    );
    assert_eq!(
        value("2026-09-02", &days),
        Some((Some(1.0), Some(2.0), Some(0.5)))
    );

    // The week has one buyer and two visitors: 1/2, not the 2/3 a sum of days would give.
    let week = query(&fx, "MET-1", range, &[], Some(Week), None).await;
    assert_eq!(
        value("2026-08-31", &week),
        Some((Some(1.0), Some(2.0), Some(0.5)))
    );
}

#[tokio::test]
async fn the_tail_after_the_last_refresh_comes_from_raw_events() {
    let Some(fx) = Fx::new("pre_tail").await else {
        return;
    };
    fx.create(member(1), Fx::week_count()).await;
    fx.certify_with("MET-1", 1, &[]).await;
    fx.set_now("2026-10-14T12:00:00Z");
    fx.nightly().await;
    fx.forge(
        "MET-1",
        1,
        "",
        "",
        "2026-10-05",
        888.0,
        "2026-10-14T13:00:00Z",
    )
    .await;
    // An event after the last refresh, in the week that is still open.
    let mut late = Env::bare_event(7, NS_TOUCAN, 1, "purchase", 1_791_885_600_000);
    late.account_id = "acct-late".to_owned();
    // 2026-10-13T10:00:00Z
    fx.env.insert_events(&[late]).await;
    fx.set_now("2026-10-14T14:00:00Z");
    let got = query(
        &fx,
        "MET-1",
        ("2026-10-05T00:00:00Z", "2026-10-19T00:00:00Z"),
        &[],
        None,
        None,
    )
    .await;
    let raw = direct_series(
        &fx,
        &spec_from(Fx::week_count()),
        &[],
        "2026-10-05T00:00:00Z",
        "2026-10-19T00:00:00Z",
        ts("2026-10-20T12:58:00Z"),
    )
    .await;
    let points = &got.series[0].points;
    assert_eq!(
        points[0].value,
        Some(888.0),
        "the closed week is read from the store"
    );
    assert_eq!(
        (points[1].value, points[1].units),
        (raw[0].points[1].value, raw[0].points[1].units),
        "the open week is computed from raw events"
    );
    let written = fx
        .stored("MET-1", 1)
        .await
        .iter()
        .find(|(k, _, d, _)| k.is_empty() && d == "2026-10-12")
        .map(|(.., n)| *n);
    assert_eq!(
        written.map(|n| n + 1.0),
        points[1].value,
        "the stored value predates the late event"
    );
}

#[tokio::test]
async fn a_precompute_segments_change_takes_effect_on_the_next_run() {
    let Some(fx) = Fx::new("pre_segments_change").await else {
        return;
    };
    fx.create(member(1), Fx::week_count()).await;
    fx.certify_with("MET-1", 1, &["country"]).await;
    fx.set_now("2026-10-14T12:00:00Z");
    fx.nightly().await;
    let keys = |rows: Vec<(String, String, String, f64)>| -> Vec<String> {
        let mut keys: Vec<String> = rows.into_iter().map(|(k, ..)| k).collect();
        keys.dedup();
        keys
    };
    assert_eq!(
        keys(fx.stored("MET-1", 1).await),
        ["", "#gen", "country", "country#gen"]
    );

    fx.set_segments("MET-1", &["device_type"]).await;
    // Before the next run the new field has no markers: it is read raw and still right.
    fx.set_now("2026-10-20T13:06:11Z");
    let before = query(&fx, "MET-1", (FROM, TO), &["device_type"], None, None).await;
    let raw = direct_series(
        &fx,
        &spec_from(Fx::week_count()),
        &["device_type".to_owned()],
        FROM,
        TO,
        ts("2026-10-20T12:58:00Z"),
    )
    .await;
    assert_eq!(before.series, raw);

    fx.set_now("2026-10-20T14:00:00Z");
    let report = fx.nightly().await;
    assert_eq!(report.generations, 2);
    let after = keys(fx.stored("MET-1", 1).await);
    assert!(after.contains(&"device_type".to_owned()), "{after:?}");
    assert!(after.contains(&"device_type#gen".to_owned()), "{after:?}");
}

// ---------------------------------------------------------------------------------------------
// Revenue-source metrics (plan DT4 B2, D20).

/// A Revenue build watermark fixed by the test.
struct FixedWatermark(Option<Timestamp>);

#[async_trait::async_trait]
impl RevenueWatermark for FixedWatermark {
    async fn data_through(&self, _cx: &Ctx) -> Result<Option<Timestamp>, AnalyticsError> {
        Ok(self.0)
    }
}

fn with_watermark(fx: &Fx, at: Option<Timestamp>) -> Service {
    fx.svc
        .clone()
        .with_revenue_watermark(Arc::new(FixedWatermark(at)))
}

fn new_mrr_json(extra: Value) -> Value {
    let mut base = json!({
        "slug": "new_mrr", "name": "New MRR", "source": "revenue", "namespace": "toucan",
        "type": "sum", "unit": "account", "grain": "week",
        "fact": {"view": "facts", "column": "mrr_delta_cents", "time": "event_ts",
                 "filters": [{"field": "kind", "op": "eq", "value": "new"}]},
        "experiment": {"window": {"from": "exposure", "length": "14d"}},
    });
    let Value::Object(map) = extra else { panic!() };
    for (k, v) in map {
        base[k] = v;
    }
    base
}

async fn revenue_world(name: &str) -> Option<Fx> {
    let fx = Fx::new(name).await?;
    let day = |d: i64| fixture::BASE_MS + d * fixture::DAY_MS + 12 * 3_600_000;
    fx.env
        .load_revenue(
            &[
                revenue_fixture::fact("toucan:acme-1", day(16), "new", 5000, 5000),
                revenue_fixture::fact("toucan:acme-2", day(20), "new", 7000, 7000),
                revenue_fixture::fact("toucan:acme-1", day(200), "new", 900, 5900),
            ],
            &[],
        )
        .await;
    fx.create(revenue_member(1), new_mrr_json(json!({}))).await;
    Some(fx)
}

#[tokio::test]
async fn revenue_metrics_stay_unavailable_when_the_provider_has_no_build_yet() {
    let Some(fx) = revenue_world("qs_rev_nobuild").await else {
        return;
    };
    let svc = with_watermark(&fx, None);
    let cx = fx.cx(revenue_member(2));
    let err = QueryService::query_metric(&svc, &cx, "MET-1", request(Fx::range()))
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::RevenueUnavailable);
    let source = raw_exposure_source(
        &fx.dbs,
        AB1,
        1,
        UnitType::Account,
        ts("2026-10-12T00:00:00Z"),
    );
    let window = ExposureWindow {
        window: Window {
            from: WindowFrom::Exposure,
            offset: None,
            length: "14d".parse().unwrap(),
        },
        require_full_window: false,
    };
    let err = QueryService::compile_unit_values(
        &svc,
        &cx,
        MetricRef {
            key: "MET-1".into(),
            version: 1,
        },
        UnitType::Account,
        source,
        window,
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(err, AnalyticsError::RevenueUnavailable);
    let req = EvaluateRequest {
        metrics: vec![MetricRef {
            key: "MET-1".into(),
            version: 1,
        }],
        phase: 1,
        unit_type: UnitType::Account,
        as_of: ts("2026-10-12T00:00:00Z"),
        cap: None,
        covariate: None,
    };
    let err = QueryService::evaluate(&svc, &cx, AB1, req)
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::RevenueUnavailable);
}

#[tokio::test]
async fn revenue_series_run_with_a_provider_and_report_its_watermark() {
    let Some(fx) = revenue_world("qs_rev_series").await else {
        return;
    };
    let cx = fx.cx(revenue_member(2));
    // The property watermark is now - 2 minutes; an older Revenue build bounds `freshness`.
    let older = ts("2026-09-01T00:00:00Z");
    let svc = with_watermark(&fx, Some(older));
    let got = QueryService::query_metric(&svc, &cx, "MET-1", request(Fx::range()))
        .await
        .unwrap();
    assert_eq!(got.meta.freshness, older);
    assert_eq!(got.meta.data_class.as_deref(), Some("revenue"));
    let total: f64 = got.series[0].points.iter().filter_map(|p| p.value).sum();
    assert!((total - 12_000.0).abs() < 1e-9, "{total}");
    // A newer Revenue build leaves the property watermark in charge.
    let newer = ts("2026-10-20T13:00:00Z");
    let svc = with_watermark(&fx, Some(newer));
    let got = QueryService::query_metric(&svc, &cx, "MET-1", request(Fx::range()))
        .await
        .unwrap();
    assert_eq!(got.meta.freshness, ts("2026-10-20T12:58:00Z"));
}

#[tokio::test]
async fn revenue_evaluation_and_unit_values_include_the_revenue_watermark() {
    let Some(fx) = revenue_world("qs_rev_evaluate").await else {
        return;
    };
    let cx = fx.cx(revenue_member(2));
    let older = ts("2026-09-01T00:00:00Z");
    let svc = with_watermark(&fx, Some(older));
    let req = EvaluateRequest {
        metrics: vec![MetricRef {
            key: "MET-1".into(),
            version: 1,
        }],
        phase: 1,
        unit_type: UnitType::Account,
        as_of: ts("2026-10-12T00:00:30Z"),
        cap: None,
        covariate: None,
    };
    let got = QueryService::evaluate(&svc, &cx, AB1, req.clone())
        .await
        .unwrap();
    assert_eq!(
        got.data_through, older,
        "the Revenue build bounds data_through"
    );
    let sums: std::collections::BTreeMap<&str, f64> = got.metrics[0]
        .arms
        .iter()
        .map(|a| (a.arm.as_str(), a.sum))
        .collect();
    // acme-1 (control) 5000 inside its 14 days; its fact on day 200 is outside; acme-2
    // (treatment) 7000; acme-3 crossed arms and is left out.
    assert_eq!(sums["control"], 5000.0);
    assert_eq!(sums["treatment"], 7000.0);
    assert_eq!(
        got.diagnostics.mixed_arm_accounts, None,
        "account units have none"
    );

    let source = raw_exposure_source(
        &fx.dbs,
        AB1,
        1,
        UnitType::Account,
        ts("2026-10-12T00:00:00Z"),
    );
    let window = ExposureWindow {
        window: Window {
            from: WindowFrom::Exposure,
            offset: None,
            length: "14d".parse().unwrap(),
        },
        require_full_window: false,
    };
    let compiled = QueryService::compile_unit_values(
        &svc,
        &cx,
        MetricRef {
            key: "MET-1".into(),
            version: 1,
        },
        UnitType::Account,
        source,
        window,
        None,
    )
    .await
    .unwrap();
    assert_eq!(compiled.data_through, older);
    let run = Compiled {
        sql: compiled.sql,
        params: compiled.params,
    };
    let rows: Vec<UnitValueRow> = exec_rows(&fx.env.handle, &run, &[]).await.unwrap();
    let value = |unit: &str| rows.iter().find(|r| r.unit_id == unit).unwrap().value;
    assert_eq!(value("acme-1"), 5000.0);
    assert_eq!(value("acme-2"), 7000.0);
}

// ---------------------------------------------------------------------------------------------
// DT4b B3: web_stats, sessions, live and funnel drop-offs through the service.

fn pii_member(n: u128) -> Principal {
    member(n).with_data_classes(DataClassSet::from_iter([DataClass::AnalyticsPii]))
}

fn invalid_at(err: AnalyticsError) -> (String, String) {
    let AnalyticsError::Invalid(errors) = err else {
        panic!("invalid: {err:?}")
    };
    (errors[0].pointer.clone(), errors[0].code.clone())
}

#[tokio::test]
async fn live_ids_need_the_pii_class_and_the_feed_is_not_cached() {
    let Some(fx) = Fx::new("qs_live_pii").await else {
        return;
    };
    // The manual clock reads 2026-10-20T13:06:11Z.
    let now = ts("2026-10-20T13:06:11Z").as_jiff().as_millisecond();
    let live_event = |n: u128, ago_minutes: i64, anon: &str| {
        let mut e = Env::bare_event(
            7_000_000 + n,
            NS_TOUCAN,
            fixture::PROP_TOUCAN,
            "$pageview",
            now - ago_minutes * 60_000,
        );
        e.anonymous_id = anon.to_owned();
        e.account_id = "acme-live".to_owned();
        e.person_id = fixture::pid(77);
        e.user_id = "usr-live".to_owned();
        e.path = "/live".to_owned();
        e.source_web = true;
        e
    };
    fx.env
        .insert_events(&[live_event(1, 10, "anon-live")])
        .await;
    let body = json!({"kind": "live", "limit": 5,
        "filters": [{"field": "namespace", "op": "eq", "value": "toucan"}]});
    let run = |who: Principal| {
        let fx = &fx;
        let body = body.clone();
        async move {
            let AdHocResult::Live {
                events,
                cursor,
                meta,
            } = QueryService::query(&fx.svc, &fx.cx(who), adhoc(body))
                .await
                .unwrap()
            else {
                panic!("live")
            };
            (events, cursor, meta)
        }
    };

    let (events, cursor, meta) = run(member(1)).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].path, "/live");
    assert!(cursor.is_some());
    assert_eq!(meta.data_class, None);
    let json = serde_json::to_value(&events[0]).unwrap();
    for key in ["visitor_id", "person_id", "user_id", "account_id"] {
        assert!(json.get(key).is_none(), "{key} without the class");
    }

    let (events, _, meta) = run(pii_member(1)).await;
    assert_eq!(events[0].visitor_id.as_deref(), Some("anon-live"));
    assert_eq!(events[0].account_id.as_deref(), Some("acme-live"));
    assert_eq!(events[0].user_id.as_deref(), Some("usr-live"));
    assert!(events[0].person_id.is_some());
    assert_eq!(meta.data_class.as_deref(), Some("analytics.pii"));

    // A newer event shows at once, for the same query: the feed is never cached.
    fx.env
        .insert_events(&[live_event(2, 5, "anon-live-2")])
        .await;
    let (events, _, _) = run(member(1)).await;
    assert_eq!(events.len(), 2);
    let (events, _, _) = run(pii_member(1)).await;
    assert_eq!(events.len(), 2);

    // After the first answer's cursor only the newer event comes back.
    let mut after = body.clone();
    after["after"] = json!(run(member(1)).await.1.unwrap());
    let AdHocResult::Live { events, .. } =
        QueryService::query(&fx.svc, &fx.cx(member(1)), adhoc(after))
            .await
            .unwrap()
    else {
        panic!("live")
    };
    assert!(events.is_empty());

    // Validation and guests.
    let mut too_many = body.clone();
    too_many["limit"] = json!(101);
    let err = QueryService::query(&fx.svc, &fx.cx(member(1)), adhoc(too_many))
        .await
        .unwrap_err();
    assert_eq!(invalid_at(err), ("/limit".into(), "invalid_limit".into()));
    let err = QueryService::query(&fx.svc, &fx.cx(guest(3)), adhoc(body))
        .await
        .unwrap_err();
    assert_eq!(err, AnalyticsError::Forbidden);
}

#[tokio::test]
async fn funnel_dropoffs_gate_person_ids_and_validate_their_inputs() {
    let Some(fx) = Fx::new("qs_dropoff").await else {
        return;
    };
    let funnel = |unit: &str, dropoff: Value| {
        json!({
            "kind": "funnel",
            "steps": [{"event": "signup"}, {"event": "purchase"}], "window": "14d",
            "unit": unit, "order": "ordered",
            "range": {"from": FROM, "to": TO},
            "filters": [{"field": "namespace", "op": "eq", "value": "toucan"}],
            "dropoff": dropoff,
        })
    };
    let run = |who: Principal, body: Value| {
        let fx = &fx;
        async move {
            let AdHocResult::Funnel {
                funnels,
                dropoff,
                meta,
            } = QueryService::query(&fx.svc, &fx.cx(who), adhoc(body))
                .await
                .unwrap()
            else {
                panic!("funnel")
            };
            (funnels, dropoff.unwrap(), meta)
        }
    };
    // People: ids only with the class; the total is there either way.
    let body = funnel("user", json!({"step": 1, "limit": 3}));
    let (funnels, without, meta) = run(member(1), body.clone()).await;
    let steps = &funnels[0].steps;
    assert_eq!(without.total, steps[0].count - steps[1].count);
    assert!(without.total > 3, "the fixture drops more than the limit");
    assert!(without.units.is_empty());
    assert_eq!(meta.data_class, None);
    let (_, with, meta) = run(pii_member(1), body).await;
    assert_eq!(with.total, without.total);
    assert_eq!(with.units.len(), 3);
    assert!(with.units.iter().all(|u| !u.unit.is_empty()));
    assert!(with.units.iter().any(|u| u.user_id.is_some()));
    assert_eq!(meta.data_class.as_deref(), Some("analytics.pii"));

    // Accounts carry no class.
    let body = funnel("account", json!({"step": 1, "limit": 100}));
    let (funnels, accounts, meta) = run(member(1), body).await;
    let steps = &funnels[0].steps;
    assert_eq!(accounts.total, steps[0].count - steps[1].count);
    assert_eq!(accounts.units.len() as u64, accounts.total.min(100));
    assert!(accounts.units.iter().all(|u| u.user_id.is_none()));
    assert_eq!(meta.data_class, None);

    // Validation.
    for (dropoff, expected) in [
        (
            json!({"step": 1, "limit": 101}),
            ("/dropoff/limit", "invalid_limit"),
        ),
        (json!({"step": 2}), ("/dropoff/step", "invalid_step")),
        (json!({"step": 0}), ("/dropoff/step", "invalid_step")),
    ] {
        let err = QueryService::query(
            &fx.svc,
            &fx.cx(pii_member(1)),
            adhoc(funnel("user", dropoff)),
        )
        .await
        .unwrap_err();
        assert_eq!(invalid_at(err), (expected.0.into(), expected.1.into()));
    }
}

/// A pageview of the test's web property on 2026-10-13, after the fixture's last day.
fn web_pageview(n: u128, minute: i64, environment: &str) -> fixture::Ev {
    // 2026-10-13T10:00:00Z
    let mut e = Env::bare_event(
        0x500 + n,
        NS_TOUCAN,
        1,
        "$pageview",
        1_791_885_600_000 + minute * 60_000,
    );
    e.environment = environment.to_owned();
    e.source_web = true;
    e.path = "/pricing".to_owned();
    e
}

#[tokio::test]
async fn web_reports_count_the_sessions_of_production_events_only() {
    let Some(fx) = Fx::without_rows("qs_web_sessions_env").await else {
        return;
    };
    let mut events = Vec::new();
    let mut n = 0;
    let mut add = |env: &str, minute: i64, session: &str, hash: u64| {
        n += 1;
        let mut e = web_pageview(n, minute, env);
        if hash == 0 {
            e.anonymous_id = format!("v-{session}");
            e.session_id = session.to_owned();
        } else {
            e.cookieless = true;
            e.visitor_hash = hash;
        }
        events.push(e);
    };
    // Cookie sessions: two production sessions (three pageviews), one staging session.
    add("production", 0, "s-prod-1", 0);
    add("production", 1, "s-prod-1", 0);
    add("production", 5, "s-prod-2", 0);
    add("staging", 2, "s-stage-1", 0);
    add("staging", 3, "s-stage-1", 0);
    // Cookieless sessions: one production, one staging.
    add("production", 10, "", 1_111);
    add("staging", 12, "", 2_222);
    fx.env.insert_events(&events).await;
    run_sessions(&fx.deps, &fx.job_cx()).await.unwrap();
    let written: Vec<String> = fx
        .ch_all(&format!(
            "SELECT concat(session_key, ' ', toString(start), ' ', id_mode) FROM {}.sessions FINAL \
             WHERE is_deleted = 0 AND start >= '2026-10-13 00:00:00' AND start < '2026-10-14 00:00:00'",
            fx.dbs.analytics
        ))
        .await;
    assert_eq!(
        written.len(),
        5,
        "the job sessionizes every environment: {written:?}"
    );

    let range = json!({"from": "2026-10-13T00:00:00Z", "to": "2026-10-14T00:00:00Z"});
    let filters = json!([{"field": "namespace", "op": "eq", "value": "toucan"}]);
    let AdHocResult::WebStats { series, top, .. } = QueryService::query(
        &fx.svc,
        &fx.cx(member(1)),
        adhoc(json!({
            "kind": "web_stats", "grain": "day", "range": range, "filters": filters,
        })),
    )
    .await
    .unwrap() else {
        panic!("web_stats")
    };
    let pageviews: u64 = series.iter().map(|p| p.pageviews).sum();
    let sessions: u64 = series.iter().map(|p| p.sessions).sum();
    assert_eq!(pageviews, 4, "pageviews already exclude staging");
    assert_eq!(sessions, 3, "so do sessions");
    for list in top.iter().filter(|t| t.dimension != "page") {
        let counted: u64 = list.rows.iter().map(|r| r.sessions).sum();
        assert_eq!(counted, 3, "top list {}", list.dimension);
    }

    let AdHocResult::Sessions { rows, .. } = QueryService::query(
        &fx.svc,
        &fx.cx(member(1)),
        adhoc(json!({
            "kind": "sessions", "dimension": "channel", "range": range, "filters": filters,
        })),
    )
    .await
    .unwrap() else {
        panic!("sessions")
    };
    assert_eq!(rows.iter().map(|r| r.sessions).sum::<u64>(), 3);
}

#[tokio::test]
async fn web_stats_and_sessions_answer_with_an_empty_sessions_table() {
    let Some(fx) = Fx::new("qs_web_empty").await else {
        return;
    };
    let body = json!({
        "kind": "web_stats", "grain": "week",
        "range": {"from": FROM, "to": TO}, "explain": true,
        "filters": [{"field": "namespace", "op": "eq", "value": "toucan"}],
    });
    let AdHocResult::WebStats { series, top, meta } =
        QueryService::query(&fx.svc, &fx.cx(member(1)), adhoc(body.clone()))
            .await
            .unwrap()
    else {
        panic!("web_stats")
    };
    // Pageviews exist in the fixture; there are no sessions yet.
    assert!(series.iter().map(|p| p.pageviews).sum::<u64>() > 0);
    assert!(
        series
            .iter()
            .all(|p| p.sessions == 0 && p.bounce_rate.is_none())
    );
    assert!(series.iter().all(|p| p.engaged_time_ms.is_none()));
    let dims: Vec<&str> = top.iter().map(|t| t.dimension.as_str()).collect();
    assert_eq!(dims, ["channel", "page", "country", "referrer", "device"]);
    assert!(top[0].rows.is_empty(), "no sessions, no channels");
    assert!(!top[1].rows.is_empty(), "pages come from the events");
    assert!(meta.sql.unwrap().contains("sessions"));

    let sessions = json!({
        "kind": "sessions", "dimension": "channel",
        "range": {"from": FROM, "to": TO},
        "filters": [{"field": "namespace", "op": "eq", "value": "toucan"}],
    });
    let AdHocResult::Sessions { rows, .. } =
        QueryService::query(&fx.svc, &fx.cx(member(1)), adhoc(sessions))
            .await
            .unwrap()
    else {
        panic!("sessions")
    };
    assert!(rows.is_empty());

    // Validation errors name their pointers.
    for (patch, expected) in [
        (
            json!({"dimensions": ["planet"]}),
            ("/dimensions/0", "unknown_dimension"),
        ),
        (json!({"top": 101}), ("/top", "invalid_limit")),
    ] {
        let mut bad = body.clone();
        for (k, v) in patch.as_object().unwrap() {
            bad[k] = v.clone();
        }
        let err = QueryService::query(&fx.svc, &fx.cx(member(1)), adhoc(bad))
            .await
            .unwrap_err();
        assert_eq!(invalid_at(err), (expected.0.into(), expected.1.into()));
    }
    let err = QueryService::query(
        &fx.svc,
        &fx.cx(member(1)),
        adhoc(
            json!({"kind": "sessions", "dimension": "planet", "range": {"from": FROM, "to": TO},
            "filters": [{"field": "namespace", "op": "eq", "value": "toucan"}]}),
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(
        invalid_at(err),
        ("/dimension".into(), "unknown_dimension".into())
    );
}

#[tokio::test]
async fn funnel_dropoffs_carry_names_and_person_names_need_pii() {
    let Some(fx) = Fx::new("qs_dropoff_names").await else {
        return;
    };
    let funnel = |unit: &str, limit: u32| {
        adhoc(json!({
            "kind": "funnel",
            "steps": [{"event": "view"}, {"event": "signup"}], "window": "60m",
            "unit": unit, "order": "ordered",
            "range": {"from": FROM, "to": TO},
            "filters": [{"field": "namespace", "op": "eq", "value": "fun"}],
            "dropoff": {"step": 1, "limit": limit},
        }))
    };
    let units = |who: Principal, query: AdHocQuery| {
        let fx = &fx;
        async move {
            let AdHocResult::Funnel { dropoff, .. } =
                QueryService::query(&fx.svc, &fx.cx(who), query)
                    .await
                    .unwrap()
            else {
                panic!("funnel")
            };
            dropoff.unwrap().units
        }
    };

    // Accounts: the name of the identity graph's account, for everyone; none where it has none.
    let learned = units(member(1), funnel("account", 99)).await;
    assert!(!learned.is_empty(), "the fixture drops accounts at step 1");
    assert!(
        learned.iter().all(|u| u.name.is_none()),
        "no stored names yet"
    );
    for (i, u) in learned.iter().enumerate() {
        sqlx::query(
            "INSERT INTO analytics.account (namespace, account_id, name, seq, created_at, updated_at)
             VALUES ('fun', $1, $2, nextval('analytics.identity_seq'), now(), now())",
        )
        .bind(&u.unit)
        .bind(format!("Fictional workspace {i}"))
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let named = units(member(1), funnel("account", 100)).await;
    assert_eq!(named.len(), learned.len());
    for (i, u) in named.iter().enumerate() {
        assert_eq!(
            u.name.as_deref(),
            Some(format!("Fictional workspace {i}").as_str())
        );
    }

    // People: names and emails only with the class; without it the list is empty.
    let learned = units(pii_member(1), funnel("user", 99)).await;
    assert!(learned.len() >= 2, "the fixture drops people at step 1");
    for (i, u) in learned.iter().enumerate().take(2) {
        let (name, email) = if i == 0 {
            (Some("Fictional Person"), Some("person@acme.example"))
        } else {
            (None, Some("nameless@acme.example"))
        };
        sqlx::query(
            "INSERT INTO analytics.person
                 (person_id, namespace, user_id, email, name, first_seen, seq, created_at, updated_at)
             VALUES ($1::uuid, 'fun', $2, $3, $4, now(), nextval('analytics.identity_seq'), now(), now())",
        )
        .bind(&u.unit)
        .bind(format!("u-{i}"))
        .bind(email)
        .bind(name)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let with = units(pii_member(1), funnel("user", 100)).await;
    assert_eq!(with[0].name.as_deref(), Some("Fictional Person"));
    assert_eq!(with[1].name.as_deref(), Some("nameless@acme.example"));
    assert!(with.iter().skip(2).all(|u| u.name.is_none()));
    let without = units(member(1), funnel("user", 100)).await;
    assert!(
        without.is_empty(),
        "no list, so no names, without the class"
    );
}

#[tokio::test]
async fn the_account_directory_lists_accounts_with_companies_and_gates_revenue() {
    let Some(fx) = Fx::new("qs_account_dir").await else {
        return;
    };
    let day = |d: i64| fixture::BASE_MS + d * fixture::DAY_MS + 12 * 3_600_000;
    fx.env
        .load_revenue(
            &[
                revenue_fixture::fact("toucan:acme-1", day(16), "new", 5000, 5000),
                revenue_fixture::fact("toucan:acme-1", day(200), "expansion", 900, 5900),
            ],
            &[revenue_fixture::summary("toucan:acme-1", day(16), 5000)],
        )
        .await;
    for (id, name) in [
        ("acme-1", Some("Acme One")),
        ("acme-3", None),
        ("zed", Some("Zed")),
    ] {
        sqlx::query(
            "INSERT INTO analytics.account (namespace, account_id, name, seq, created_at, updated_at)
             VALUES ('toucan', $1, $2, nextval('analytics.identity_seq'), now(), now())",
        )
        .bind(id)
        .bind(name)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let cx = fx.cx(member(1));
    let all = AccountDirectory::accounts(&fx.svc, &cx, Some("toucan"), None, 100)
        .await
        .unwrap();
    // By name, else key (the collation decides how "Acme One" and "acme-3" compare).
    assert_eq!(all.last().unwrap().account_id, "zed");
    let mut keys: Vec<_> = all.iter().map(|a| a.account_id.as_str()).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["acme-1", "acme-3", "zed"]);
    let company = |id: &str| all.iter().find(|a| a.account_id == id).unwrap().company_id;
    assert!(
        company("acme-1").is_some(),
        "acme-1 is linked in dim.account_company"
    );
    assert!(company("zed").is_none());
    let found = AccountDirectory::accounts(&fx.svc, &cx, None, Some("one"), 100)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    let one = AccountDirectory::account(&fx.svc, &cx, "toucan", "acme-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(one.name.as_deref(), Some("Acme One"));
    assert!(
        AccountDirectory::account(&fx.svc, &cx, "toucan", "nope")
            .await
            .unwrap()
            .is_none()
    );

    // Revenue: needs dc:revenue; the plan and currency are the last movement's.
    let asked = [
        ("toucan".to_owned(), "acme-1".to_owned()),
        ("toucan".to_owned(), "zed".to_owned()),
    ];
    assert!(matches!(
        AccountDirectory::account_revenue(&fx.svc, &cx, &asked).await,
        Err(AnalyticsError::Forbidden)
    ));
    let rows = AccountDirectory::account_revenue(&fx.svc, &fx.cx(revenue_member(1)), &asked)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].account_id, "acme-1");
    assert_eq!(rows[0].mrr_cents, 5000);
    assert_eq!(rows[0].plan.as_deref(), Some("pro"));
    assert_eq!(rows[0].currency, "usd");
    assert_eq!(rows[0].status, "paying");
}

#[tokio::test]
async fn the_daily_usage_is_published_once_per_day_by_the_system_only() {
    let Some(fx) = Fx::new("qs_usage_publish").await else {
        return;
    };
    sqlx::query(
        "INSERT INTO analytics.account (namespace, account_id, name, seq, created_at, updated_at)
         VALUES ('toucan', 'acme-1', 'Acme One', nextval('analytics.identity_seq'), now(), now())",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let day: wrapt_core::Date = "2026-10-12".parse().unwrap();
    let rows = vec![
        AccountUsage {
            namespace: "toucan".into(),
            account_id: "acme-1".into(),
            active_users_7d: 5,
        },
        AccountUsage {
            namespace: "toucan".into(),
            account_id: "acme-9".into(),
            active_users_7d: 2,
        },
    ];
    let system = Ctx::system("usage.test", fx.clock.clone());
    // A person cannot publish.
    assert!(matches!(
        UsagePublisher::publish_usage(&fx.svc, &fx.cx(member(1)), day, rows.clone()).await,
        Err(AnalyticsError::Forbidden)
    ));
    let first = UsagePublisher::publish_usage(&fx.svc, &system, day, rows.clone())
        .await
        .unwrap();
    assert_eq!((first.emitted, first.skipped), (2, false));
    let again = UsagePublisher::publish_usage(&fx.svc, &system, day, rows)
        .await
        .unwrap();
    assert_eq!((again.emitted, again.skipped), (0, true));
    let payloads: Vec<(serde_json::Value,)> = sqlx::query_as(
        "SELECT payload FROM events.outbox WHERE type = 'product.account.usage_summarized'
          ORDER BY payload->>'account_id'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        payloads.len(),
        2,
        "one event per account, none for the second run"
    );
    assert_eq!(
        payloads[0].0,
        json!({"namespace": "toucan", "account_id": "acme-1", "name": "Acme One",
               "date": "2026-10-12", "active_users_7d": 5})
    );
    assert_eq!(payloads[1].0["name"], serde_json::Value::Null);
}
